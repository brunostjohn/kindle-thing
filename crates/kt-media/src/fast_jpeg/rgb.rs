//! Fast bit-exact baseline RGB JPEG encoder (`F_2_2` & `F_1_1`, non-optimized Huffman) with
//! hardware SIMD RGB->YCbCr, NEON 4-block SoA load/FDCT/quantize, CTZ bitmask Huffman coding,
//! zero-copy strided tile encoding, and an inline Parseval + 4:2:0 PSNR lower-bound oracle.

use super::{
    fdct::fdct_4blocks_soa,
    huffman::{FastBitWriter, default_huff_tables, write_dht, write_jfif_and_sof},
    rgb_simd::{
        accum_420_subsample_err_band, encode_420_y_quad, encode_single_plane_block,
        load_4rows_to_soa, load_444_plane_soa, quantize_4blocks_soa,
    },
    tables::{chroma_qtable, luma_qtable},
};
use crate::simd::{rgb_to_y_row_simd, rgb_to_ycbcr_420_even_simd, rgb_to_ycbcr_444_simd};
use anyhow::{Context, Result};
use jpeg_encoder::SamplingFactor;
use std::cell::RefCell;

struct RgbStripScratch {
    y_strip: Vec<u8>,
    cb_strip: Vec<u8>,
    cr_strip: Vec<u8>,
}

thread_local! {
    static RGB_STRIP_SCRATCH: RefCell<RgbStripScratch> = const {
        RefCell::new(RgbStripScratch {
            y_strip: Vec::new(),
            cb_strip: Vec::new(),
            cr_strip: Vec::new(),
        })
    };
}

#[inline(always)]
fn rgb_to_ycbcr(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let r = i32::from(r);
    let g = i32::from(g);
    let b = i32::from(b);
    let y = (19595 * r + 38470 * g + 7471 * b + 0x7FFF) >> 16;
    let cb = (-11059 * r - 21709 * g + 32768 * b + (128 << 16) + 0x7FFF) >> 16;
    let cr = (32768 * r - 27439 * g - 5329 * b + (128 << 16) + 0x7FFF) >> 16;
    (y as u8, cb as u8, cr as u8)
}

/// Fast bit-exact baseline RGB JPEG encoder matching `jpeg-encoder 0.7` (`ColorType::Rgb`,
/// `optimize_huffman_tables = false`, `ChromaSubsamplingMethod::Nearest`, `F_2_2` or `F_1_1`).
pub fn encode_rgb_jpeg_fast(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    sampling: SamplingFactor,
) -> Result<Vec<u8>> {
    let row_stride = (width as usize).saturating_mul(3);
    let (out, _) =
        encode_rgb_jpeg_core::<false>(rgb, row_stride, width, height, quality, sampling)?;
    Ok(out)
}

/// Zero-copy strided variant of [`encode_rgb_jpeg_fast`] for encoding sub-rectangles (e.g. HDV
/// tiles) straight out of a larger `RgbImage` without copying tile pixels into a scratch buffer.
pub fn encode_rgb_jpeg_strided_fast(
    rgb: &[u8],
    row_stride: usize,
    width: u32,
    height: u32,
    quality: u8,
    sampling: SamplingFactor,
) -> Result<Vec<u8>> {
    let (out, _) =
        encode_rgb_jpeg_core::<false>(rgb, row_stride, width, height, quality, sampling)?;
    Ok(out)
}

/// Encode 4:2:0 baseline RGB JPEG AND return a mathematically conservative lower-bound PSNR
/// (using exact 4:2:0 chroma subsampling MSE + exact Parseval DCT quantization MSE).
pub fn encode_rgb_jpeg_420_with_psnr_bound(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<(Vec<u8>, Option<f64>)> {
    let row_stride = (width as usize).saturating_mul(3);
    encode_rgb_jpeg_core::<true>(
        rgb,
        row_stride,
        width,
        height,
        quality,
        SamplingFactor::F_2_2,
    )
}

/// Encode 4:4:4 baseline RGB JPEG AND return a mathematically conservative lower-bound PSNR
/// (using exact Parseval DCT quantization MSE with zero chroma subsampling loss).
pub fn encode_rgb_jpeg_444_with_psnr_bound(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<(Vec<u8>, Option<f64>)> {
    let row_stride = (width as usize).saturating_mul(3);
    encode_rgb_jpeg_core::<true>(
        rgb,
        row_stride,
        width,
        height,
        quality,
        SamplingFactor::F_1_1,
    )
}

fn encode_rgb_jpeg_core<const TRACK_PSNR: bool>(
    rgb: &[u8],
    row_stride: usize,
    width: u32,
    height: u32,
    quality: u8,
    sampling: SamplingFactor,
) -> Result<(Vec<u8>, Option<f64>)> {
    let w16 = u16::try_from(width).context("Image width exceeds JPEG maximum (65535)")?;
    let h16 = u16::try_from(height).context("Image height exceeds JPEG maximum (65535)")?;
    let w = width as usize;
    let h = height as usize;

    let is_420 = matches!(sampling, SamplingFactor::F_2_2 | SamplingFactor::R_4_2_0);
    let is_444 = matches!(sampling, SamplingFactor::F_1_1 | SamplingFactor::R_4_4_4);
    if !is_420 && !is_444 {
        let est = (w.saturating_mul(h) / 4).clamp(4096, 4 * 1024 * 1024);
        let mut buf = Vec::with_capacity(est);
        let mut enc = jpeg_encoder::Encoder::new(&mut buf, quality);
        enc.set_sampling_factor(sampling);
        enc.set_optimized_huffman_tables(false);
        if row_stride == w * 3 {
            enc.encode(rgb, w16, h16, jpeg_encoder::ColorType::Rgb)?;
        } else {
            let mut packed = Vec::with_capacity(w * h * 3);
            for y in 0..h {
                packed.extend_from_slice(&rgb[y * row_stride..y * row_stride + w * 3]);
            }
            enc.encode(&packed, w16, h16, jpeg_encoder::ColorType::Rgb)?;
        }
        return Ok((buf, None));
    }

    let qt_luma = luma_qtable(quality);
    let qt_chroma = chroma_qtable(quality);
    let defs = default_huff_tables();

    let est = (w.saturating_mul(h) / 4).clamp(4096, 4 * 1024 * 1024);
    let mut out = Vec::with_capacity(est);
    let y_hv = if is_420 { 0x22u8 } else { 0x11u8 };
    write_jfif_and_sof(
        &mut out,
        w16,
        h16,
        &[(0, y_hv, 0), (1, 0x11, 1), (2, 0x11, 1)],
        qt_luma,
        qt_chroma,
    );
    write_dht(&mut out, 0x00, &defs.luma_dc);
    write_dht(&mut out, 0x10, &defs.luma_ac);
    write_dht(&mut out, 0x01, &defs.chroma_dc);
    write_dht(&mut out, 0x11, &defs.chroma_ac);
    out.extend_from_slice(&[
        0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x00, 0x00, 0x01, 0x11, 0x02, 0x11, 0x00, 0x3F, 0x00,
    ]);

    let mut bw = FastBitWriter::new(&mut out);
    let mut prev_dc = [0i16; 3];
    let mut zz4 = [[0i16; 64]; 4];
    let mut c_zz4 = [[0i16; 64]; 4];
    let mut zz1 = [0i16; 64];

    let mut y_qsq_64x: u64 = 0;
    let mut cb_qsq_64x: u64 = 0;
    let mut cr_qsq_64x: u64 = 0;
    let mut sub_sq: u64 = 0;

    RGB_STRIP_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let RgbStripScratch {
            y_strip,
            cb_strip,
            cr_strip,
        } = &mut *scratch;

        if is_420 {
            let mcu_cols = w.div_ceil(16);
            let mcu_rows = h.div_ceil(16);
            let buf_w = mcu_cols * 16;
            let half_w = buf_w / 2;
            y_strip.resize(buf_w * 16, 0);
            cb_strip.resize(half_w * 8, 0);
            cr_strip.resize(half_w * 8, 0);

            for my in 0..mcu_rows {
                let pairs = w / 2;
                for r in 0..16 {
                    let sy = (my * 16 + r).min(h - 1);
                    let src_row = &rgb[sy * row_stride..sy * row_stride + w * 3];
                    let y_row = &mut y_strip[r * buf_w..(r + 1) * buf_w];
                    if r & 1 == 0 {
                        let cr_off = (r >> 1) * half_w;
                        let cb_row = &mut cb_strip[cr_off..cr_off + half_w];
                        let cr_row = &mut cr_strip[cr_off..cr_off + half_w];
                        rgb_to_ycbcr_420_even_simd(
                            src_row,
                            &mut y_row[..pairs * 2],
                            &mut cb_row[..pairs],
                            &mut cr_row[..pairs],
                        );
                        if w & 1 != 0 {
                            let p0 = (w - 1) * 3;
                            let (y0, cb0, cr0) =
                                rgb_to_ycbcr(src_row[p0], src_row[p0 + 1], src_row[p0 + 2]);
                            y_row[w - 1] = y0;
                            cb_row[pairs] = cb0;
                            cr_row[pairs] = cr0;
                        }
                        if w < buf_w {
                            let last_p = (w - 1) * 3;
                            let (last_y, last_cb, last_cr) = rgb_to_ycbcr(
                                src_row[last_p],
                                src_row[last_p + 1],
                                src_row[last_p + 2],
                            );
                            y_row[w..buf_w].fill(last_y);
                            let first_pad_c = w.div_ceil(2);
                            cb_row[first_pad_c..half_w].fill(last_cb);
                            cr_row[first_pad_c..half_w].fill(last_cr);
                        }
                    } else {
                        rgb_to_y_row_simd(src_row, &mut y_row[..w]);
                        if w < buf_w {
                            let last_y = y_row[w - 1];
                            y_row[w..buf_w].fill(last_y);
                        }
                        if TRACK_PSNR {
                            let sy0 = my * 16 + r - 1;
                            let sy1 = my * 16 + r;
                            if sy1 < h && pairs > 0 {
                                let src0 = &rgb[sy0 * row_stride..sy0 * row_stride + w * 3];
                                let y0_s = &y_strip[(r - 1) * buf_w..(r - 1) * buf_w + w];
                                let y1_s = &y_strip[r * buf_w..r * buf_w + w];
                                sub_sq +=
                                    accum_420_subsample_err_band(src0, src_row, y0_s, y1_s, pairs);
                            }
                        }
                    }
                }

                let mut mx = 0usize;
                while mx + 1 < mcu_cols {
                    let cx0 = mx * 8;
                    let mut c_soa = [[0i32; 4]; 64];
                    for r in 0..8 {
                        let cb_r = &cb_strip[r * half_w + cx0..];
                        let cr_r = &cr_strip[r * half_w + cx0..];
                        load_4rows_to_soa(
                            cb_r,
                            cr_r,
                            &cb_r[8..],
                            &cr_r[8..],
                            &mut c_soa[r * 8..r * 8 + 8],
                        );
                    }
                    fdct_4blocks_soa(&mut c_soa);
                    let (c_masks, c_errs) =
                        quantize_4blocks_soa::<TRACK_PSNR>(&c_soa, qt_chroma, &mut c_zz4);
                    cb_qsq_64x += c_errs[0] + c_errs[2];
                    cr_qsq_64x += c_errs[1] + c_errs[3];

                    for pair_i in 0..2usize {
                        y_qsq_64x += encode_420_y_quad::<TRACK_PSNR>(
                            y_strip,
                            buf_w,
                            (mx + pair_i) * 16,
                            qt_luma,
                            &mut zz4,
                            &mut bw,
                            &mut prev_dc[0],
                            defs,
                        );
                        let cb_lane = pair_i * 2;
                        prev_dc[1] = bw.write_block_masked(
                            &c_zz4[cb_lane],
                            c_masks[cb_lane],
                            prev_dc[1],
                            &defs.chroma_dc,
                            &defs.chroma_ac,
                        );
                        prev_dc[2] = bw.write_block_masked(
                            &c_zz4[cb_lane + 1],
                            c_masks[cb_lane + 1],
                            prev_dc[2],
                            &defs.chroma_dc,
                            &defs.chroma_ac,
                        );
                    }
                    mx += 2;
                }

                if mx < mcu_cols {
                    y_qsq_64x += encode_420_y_quad::<TRACK_PSNR>(
                        y_strip,
                        buf_w,
                        mx * 16,
                        qt_luma,
                        &mut zz4,
                        &mut bw,
                        &mut prev_dc[0],
                        defs,
                    );
                    let cx0 = mx * 8;
                    cb_qsq_64x += encode_single_plane_block::<TRACK_PSNR>(
                        cb_strip,
                        half_w,
                        cx0,
                        qt_chroma,
                        &mut zz1,
                        &mut bw,
                        &mut prev_dc[1],
                        &defs.chroma_dc,
                        &defs.chroma_ac,
                    );
                    cr_qsq_64x += encode_single_plane_block::<TRACK_PSNR>(
                        cr_strip,
                        half_w,
                        cx0,
                        qt_chroma,
                        &mut zz1,
                        &mut bw,
                        &mut prev_dc[2],
                        &defs.chroma_dc,
                        &defs.chroma_ac,
                    );
                }
            }
        } else {
            let mcu_cols = w.div_ceil(8);
            let mcu_rows = h.div_ceil(8);
            let buf_w = mcu_cols * 8;
            y_strip.resize(buf_w * 8, 0);
            cb_strip.resize(buf_w * 8, 0);
            cr_strip.resize(buf_w * 8, 0);

            for my in 0..mcu_rows {
                for r in 0..8 {
                    let sy = (my * 8 + r).min(h - 1);
                    let src_row = &rgb[sy * row_stride..sy * row_stride + w * 3];
                    let off = r * buf_w;
                    let y_row = &mut y_strip[off..off + buf_w];
                    let cb_row = &mut cb_strip[off..off + buf_w];
                    let cr_row = &mut cr_strip[off..off + buf_w];
                    rgb_to_ycbcr_444_simd(
                        src_row,
                        &mut y_row[..w],
                        &mut cb_row[..w],
                        &mut cr_row[..w],
                    );
                    if w < buf_w {
                        let (ly, lcb, lcr) = (y_row[w - 1], cb_row[w - 1], cr_row[w - 1]);
                        y_row[w..buf_w].fill(ly);
                        cb_row[w..buf_w].fill(lcb);
                        cr_row[w..buf_w].fill(lcr);
                    }
                }

                let mut mx = 0usize;
                let mut cb_zz4 = [[0i16; 64]; 4];
                while mx + 4 <= mcu_cols {
                    let bx = mx * 8;
                    let mut y_soa = load_444_plane_soa(y_strip, buf_w, bx);
                    let mut cb_soa = load_444_plane_soa(cb_strip, buf_w, bx);
                    let mut cr_soa = load_444_plane_soa(cr_strip, buf_w, bx);
                    fdct_4blocks_soa(&mut y_soa);
                    fdct_4blocks_soa(&mut cb_soa);
                    fdct_4blocks_soa(&mut cr_soa);
                    let (y_masks, y_errs) =
                        quantize_4blocks_soa::<TRACK_PSNR>(&y_soa, qt_luma, &mut zz4);
                    let (cb_masks, cb_errs) =
                        quantize_4blocks_soa::<TRACK_PSNR>(&cb_soa, qt_chroma, &mut cb_zz4);
                    let (cr_masks, cr_errs) =
                        quantize_4blocks_soa::<TRACK_PSNR>(&cr_soa, qt_chroma, &mut c_zz4);
                    if TRACK_PSNR {
                        y_qsq_64x += y_errs[0] + y_errs[1] + y_errs[2] + y_errs[3];
                        cb_qsq_64x += cb_errs[0] + cb_errs[1] + cb_errs[2] + cb_errs[3];
                        cr_qsq_64x += cr_errs[0] + cr_errs[1] + cr_errs[2] + cr_errs[3];
                    }
                    for l in 0..4 {
                        prev_dc[0] = bw.write_block_masked(
                            &zz4[l],
                            y_masks[l],
                            prev_dc[0],
                            &defs.luma_dc,
                            &defs.luma_ac,
                        );
                        prev_dc[1] = bw.write_block_masked(
                            &cb_zz4[l],
                            cb_masks[l],
                            prev_dc[1],
                            &defs.chroma_dc,
                            &defs.chroma_ac,
                        );
                        prev_dc[2] = bw.write_block_masked(
                            &c_zz4[l],
                            cr_masks[l],
                            prev_dc[2],
                            &defs.chroma_dc,
                            &defs.chroma_ac,
                        );
                    }
                    mx += 4;
                }
                while mx < mcu_cols {
                    let bx = mx * 8;
                    let e_y = encode_single_plane_block::<TRACK_PSNR>(
                        y_strip,
                        buf_w,
                        bx,
                        qt_luma,
                        &mut zz1,
                        &mut bw,
                        &mut prev_dc[0],
                        &defs.luma_dc,
                        &defs.luma_ac,
                    );
                    let e_cb = encode_single_plane_block::<TRACK_PSNR>(
                        cb_strip,
                        buf_w,
                        bx,
                        qt_chroma,
                        &mut zz1,
                        &mut bw,
                        &mut prev_dc[1],
                        &defs.chroma_dc,
                        &defs.chroma_ac,
                    );
                    let e_cr = encode_single_plane_block::<TRACK_PSNR>(
                        cr_strip,
                        buf_w,
                        bx,
                        qt_chroma,
                        &mut zz1,
                        &mut bw,
                        &mut prev_dc[2],
                        &defs.chroma_dc,
                        &defs.chroma_ac,
                    );
                    if TRACK_PSNR {
                        y_qsq_64x += e_y;
                        cb_qsq_64x += e_cb;
                        cr_qsq_64x += e_cr;
                    }
                    mx += 1;
                }
            }
        }
    });

    bw.finalize();
    out.extend_from_slice(&[0xFF, 0xD9]);

    let bound_psnr = if TRACK_PSNR && w >= 16 && h >= 16 {
        let total_channels = (w as f64) * (h as f64) * 3.0;
        let mse_upper = if is_420 {
            let mse_sub = (sub_sq as f64) / total_channels;
            let mse_quant = (3.0 * (y_qsq_64x as f64)
                + 13.5 * (cb_qsq_64x as f64)
                + 10.5 * (cr_qsq_64x as f64))
                / (64.0 * total_channels);
            (mse_sub.sqrt() + mse_quant.sqrt() + 0.85).powi(2)
        } else {
            // 4:4:4 has ZERO chroma subsampling error; exact YCbCr->RGB Jacobian upper bound:
            // Y: 3.0, Cb: 0.344^2+1.772^2 < 3.38, Cr: 1.402^2+0.714^2 < 2.63.
            let mse_quant = (3.0 * (y_qsq_64x as f64)
                + 3.38 * (cb_qsq_64x as f64)
                + 2.63 * (cr_qsq_64x as f64))
                / (64.0 * total_channels);
            (mse_quant.sqrt() + 0.85).powi(2)
        };
        Some(if mse_upper <= 1e-9 {
            99.0
        } else {
            10.0 * (255.0 * 255.0 / mse_upper).log10()
        })
    } else {
        None
    };

    Ok((out, bound_psnr))
}
