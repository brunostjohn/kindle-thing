//! Fast bit-exact baseline RGB JPEG encoder (`F_2_2` & `F_1_1`, non-optimized Huffman).

use super::{
    fdct::{fdct_1block, fdct_4blocks_soa},
    huffman::{FastBitWriter, default_huff_tables, write_dht, write_jfif_and_sof},
    luma_psnr::load_luma_block_interior,
    tables::{ZIGZAG, chroma_qtable, luma_qtable, quantize_coeff, quantize_zigzag_tracked},
};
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
fn rgb_to_y(r: u8, g: u8, b: u8) -> u8 {
    ((19595 * i32::from(r) + 38470 * i32::from(g) + 7471 * i32::from(b) + 0x7FFF) >> 16) as u8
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
        enc.encode(rgb, w16, h16, jpeg_encoder::ColorType::Rgb)?;
        return Ok(buf);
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
    // SOS (3 components: id=0 -> 0x00, id=1 -> 0x11, id=2 -> 0x11)
    out.extend_from_slice(&[
        0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x00, 0x00, 0x01, 0x11, 0x02, 0x11, 0x00, 0x3F, 0x00,
    ]);

    let mut bw = FastBitWriter::new(&mut out);
    let mut prev_dc = [0i16; 3];
    let mut zz = [0i16; 64];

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
                // Convert one 16-row MCU strip directly: Y on every pixel, Cb/Cr only on even (2x, 2y).
                for r in 0..16 {
                    let sy = (my * 16 + r).min(h - 1);
                    let src_row = &rgb[sy * w * 3..(sy + 1) * w * 3];
                    let y_row = &mut y_strip[r * buf_w..(r + 1) * buf_w];
                    if r & 1 == 0 {
                        let cr_off = (r >> 1) * half_w;
                        let cb_row = &mut cb_strip[cr_off..cr_off + half_w];
                        let cr_row = &mut cr_strip[cr_off..cr_off + half_w];
                        let pairs = w / 2;
                        let (src_pairs, _) = src_row[..pairs * 6].as_chunks::<6>();
                        let (y_pairs, _) = y_row[..pairs * 2].as_chunks_mut::<2>();
                        for (((px2, yp), cbp), crp) in src_pairs
                            .iter()
                            .zip(y_pairs.iter_mut())
                            .zip(cb_row[..pairs].iter_mut())
                            .zip(cr_row[..pairs].iter_mut())
                        {
                            let (y0, cb0, cr0) = rgb_to_ycbcr(px2[0], px2[1], px2[2]);
                            yp[0] = y0;
                            *cbp = cb0;
                            *crp = cr0;
                            yp[1] = rgb_to_y(px2[3], px2[4], px2[5]);
                        }
                        if w & 1 != 0 {
                            let p0 = (w - 1) * 3;
                            let (y0, cb0, cr0) =
                                rgb_to_ycbcr(src_row[p0], src_row[p0 + 1], src_row[p0 + 2]);
                            y_row[w - 1] = y0;
                            cb_row[pairs] = cb0;
                            cr_row[pairs] = cr0;
                        }
                        // Pad right edge to multiple of 16 (matching `jpeg-encoder` pixel repetition)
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
                        for (y_dst, px) in
                            y_row[..w].iter_mut().zip(src_row.as_chunks::<3>().0.iter())
                        {
                            *y_dst = rgb_to_y(px[0], px[1], px[2]);
                        }
                        if w < buf_w {
                            let last_y = y_row[w - 1];
                            y_row[w..buf_w].fill(last_y);
                        }
                    }
                }

                // Encode pairs of 16×16 MCUs together so the 4 chroma blocks (Cb0, Cr0, Cb1, Cr1)
                // execute in a single 4-block SoA SIMD FDCT alongside each MCU's 4-block Y FDCT.
                let mut mx = 0usize;
                while mx + 1 < mcu_cols {
                    let cx0 = mx * 8;
                    let mut c_soa = [[0i32; 4]; 64];
                    for r in 0..8 {
                        let cb_r = &cb_strip[r * half_w + cx0..];
                        let cr_r = &cr_strip[r * half_w + cx0..];
                        let o = r * 8;
                        for c in 0..8 {
                            c_soa[o + c] = [
                                i32::from(cb_r[c]) - 128,
                                i32::from(cr_r[c]) - 128,
                                i32::from(cb_r[8 + c]) - 128,
                                i32::from(cr_r[8 + c]) - 128,
                            ];
                        }
                    }
                    fdct_4blocks_soa(&mut c_soa);

                    for pair_i in 0..2usize {
                        let bx0 = (mx + pair_i) * 16;
                        let mut y_soa = [[0i32; 4]; 64];
                        for r in 0..8 {
                            let row_top = &y_strip[r * buf_w + bx0..];
                            let row_bot = &y_strip[(r + 8) * buf_w + bx0..];
                            let o = r * 8;
                            for c in 0..8 {
                                y_soa[o + c] = [
                                    i32::from(row_top[c]) - 128,
                                    i32::from(row_top[8 + c]) - 128,
                                    i32::from(row_bot[c]) - 128,
                                    i32::from(row_bot[8 + c]) - 128,
                                ];
                            }
                        }
                        fdct_4blocks_soa(&mut y_soa);
                        #[allow(clippy::needless_range_loop)]
                        for l in 0..4 {
                            zz[0] = quantize_coeff(y_soa[0][l], qt_luma.recip[0], qt_luma.corr[0]);
                            let mut lnz = 0u8;
                            for zi in 1..64usize {
                                let idx = ZIGZAG[zi] as usize;
                                let qv = quantize_coeff(
                                    y_soa[idx][l],
                                    qt_luma.recip[idx],
                                    qt_luma.corr[idx],
                                );
                                zz[zi] = qv;
                                if qv != 0 {
                                    lnz = zi as u8;
                                }
                            }
                            prev_dc[0] = bw.write_block_bounded(
                                &zz,
                                lnz,
                                prev_dc[0],
                                &defs.luma_dc,
                                &defs.luma_ac,
                            );
                        }

                        let cb_lane = pair_i * 2;
                        let cr_lane = cb_lane + 1;
                        for (comp, lane) in [(1usize, cb_lane), (2usize, cr_lane)] {
                            zz[0] = quantize_coeff(
                                c_soa[0][lane],
                                qt_chroma.recip[0],
                                qt_chroma.corr[0],
                            );
                            let mut lnz = 0u8;
                            for zi in 1..64usize {
                                let idx = ZIGZAG[zi] as usize;
                                let qv = quantize_coeff(
                                    c_soa[idx][lane],
                                    qt_chroma.recip[idx],
                                    qt_chroma.corr[idx],
                                );
                                zz[zi] = qv;
                                if qv != 0 {
                                    lnz = zi as u8;
                                }
                            }
                            prev_dc[comp] = bw.write_block_bounded(
                                &zz,
                                lnz,
                                prev_dc[comp],
                                &defs.chroma_dc,
                                &defs.chroma_ac,
                            );
                        }
                    }
                    mx += 2;
                }

                if mx < mcu_cols {
                    let bx0 = mx * 16;
                    let mut y_soa = [[0i32; 4]; 64];
                    for r in 0..8 {
                        let row_top = &y_strip[r * buf_w + bx0..];
                        let row_bot = &y_strip[(r + 8) * buf_w + bx0..];
                        let o = r * 8;
                        for c in 0..8 {
                            y_soa[o + c] = [
                                i32::from(row_top[c]) - 128,
                                i32::from(row_top[8 + c]) - 128,
                                i32::from(row_bot[c]) - 128,
                                i32::from(row_bot[8 + c]) - 128,
                            ];
                        }
                    }
                    fdct_4blocks_soa(&mut y_soa);
                    #[allow(clippy::needless_range_loop)]
                    for l in 0..4 {
                        zz[0] = quantize_coeff(y_soa[0][l], qt_luma.recip[0], qt_luma.corr[0]);
                        let mut lnz = 0u8;
                        for zi in 1..64usize {
                            let idx = ZIGZAG[zi] as usize;
                            let qv = quantize_coeff(
                                y_soa[idx][l],
                                qt_luma.recip[idx],
                                qt_luma.corr[idx],
                            );
                            zz[zi] = qv;
                            if qv != 0 {
                                lnz = zi as u8;
                            }
                        }
                        prev_dc[0] = bw.write_block_bounded(
                            &zz,
                            lnz,
                            prev_dc[0],
                            &defs.luma_dc,
                            &defs.luma_ac,
                        );
                    }

                    let cx0 = mx * 8;
                    let mut cb_blk = load_luma_block_interior(cb_strip, half_w, cx0, 0);
                    fdct_1block(&mut cb_blk);
                    let lnz_cb = quantize_zigzag_tracked(&cb_blk, qt_chroma, &mut zz);
                    prev_dc[1] = bw.write_block_bounded(
                        &zz,
                        lnz_cb,
                        prev_dc[1],
                        &defs.chroma_dc,
                        &defs.chroma_ac,
                    );

                    let mut cr_blk = load_luma_block_interior(cr_strip, half_w, cx0, 0);
                    fdct_1block(&mut cr_blk);
                    let lnz_cr = quantize_zigzag_tracked(&cr_blk, qt_chroma, &mut zz);
                    prev_dc[2] = bw.write_block_bounded(
                        &zz,
                        lnz_cr,
                        prev_dc[2],
                        &defs.chroma_dc,
                        &defs.chroma_ac,
                    );
                }
            }
        } else {
            // 4:4:4 (`F_1_1`)
            let mcu_cols = w.div_ceil(8);
            let mcu_rows = h.div_ceil(8);
            let buf_w = mcu_cols * 8;
            y_strip.resize(buf_w * 8, 0);
            cb_strip.resize(buf_w * 8, 0);
            cr_strip.resize(buf_w * 8, 0);

            for my in 0..mcu_rows {
                for r in 0..8 {
                    let sy = (my * 8 + r).min(h - 1);
                    let src_row = &rgb[sy * w * 3..(sy + 1) * w * 3];
                    let off = r * buf_w;
                    let y_row = &mut y_strip[off..off + buf_w];
                    let cb_row = &mut cb_strip[off..off + buf_w];
                    let cr_row = &mut cr_strip[off..off + buf_w];
                    for (x, px) in src_row.as_chunks::<3>().0.iter().enumerate() {
                        let (y, cb, cr) = rgb_to_ycbcr(px[0], px[1], px[2]);
                        y_row[x] = y;
                        cb_row[x] = cb;
                        cr_row[x] = cr;
                    }
                    let ly = y_row[w - 1];
                    let lcb = cb_row[w - 1];
                    let lcr = cr_row[w - 1];
                    y_row[w..buf_w].fill(ly);
                    cb_row[w..buf_w].fill(lcb);
                    cr_row[w..buf_w].fill(lcr);
                }

                for mx in 0..mcu_cols {
                    let bx = mx * 8;
                    let mut soa = [[0i32; 4]; 64];
                    for r in 0..8 {
                        let off = r * buf_w + bx;
                        let o = r * 8;
                        for c in 0..8 {
                            soa[o + c] = [
                                i32::from(y_strip[off + c]) - 128,
                                i32::from(cb_strip[off + c]) - 128,
                                i32::from(cr_strip[off + c]) - 128,
                                0,
                            ];
                        }
                    }
                    fdct_4blocks_soa(&mut soa);

                    zz[0] = quantize_coeff(soa[0][0], qt_luma.recip[0], qt_luma.corr[0]);
                    let mut lnz = 0u8;
                    for zi in 1..64usize {
                        let idx = ZIGZAG[zi] as usize;
                        let qv = quantize_coeff(soa[idx][0], qt_luma.recip[idx], qt_luma.corr[idx]);
                        zz[zi] = qv;
                        if qv != 0 {
                            lnz = zi as u8;
                        }
                    }
                    prev_dc[0] =
                        bw.write_block_bounded(&zz, lnz, prev_dc[0], &defs.luma_dc, &defs.luma_ac);

                    zz[0] = quantize_coeff(soa[0][1], qt_chroma.recip[0], qt_chroma.corr[0]);
                    let mut lnz_cb = 0u8;
                    for zi in 1..64usize {
                        let idx = ZIGZAG[zi] as usize;
                        let qv =
                            quantize_coeff(soa[idx][1], qt_chroma.recip[idx], qt_chroma.corr[idx]);
                        zz[zi] = qv;
                        if qv != 0 {
                            lnz_cb = zi as u8;
                        }
                    }
                    prev_dc[1] = bw.write_block_bounded(
                        &zz,
                        lnz_cb,
                        prev_dc[1],
                        &defs.chroma_dc,
                        &defs.chroma_ac,
                    );

                    zz[0] = quantize_coeff(soa[0][2], qt_chroma.recip[0], qt_chroma.corr[0]);
                    let mut lnz_cr = 0u8;
                    for zi in 1..64usize {
                        let idx = ZIGZAG[zi] as usize;
                        let qv =
                            quantize_coeff(soa[idx][2], qt_chroma.recip[idx], qt_chroma.corr[idx]);
                        zz[zi] = qv;
                        if qv != 0 {
                            lnz_cr = zi as u8;
                        }
                    }
                    prev_dc[2] = bw.write_block_bounded(
                        &zz,
                        lnz_cr,
                        prev_dc[2],
                        &defs.chroma_dc,
                        &defs.chroma_ac,
                    );
                }
            }
        }
    });

    bw.finalize();
    out.extend_from_slice(&[0xFF, 0xD9]);
    Ok(out)
}
