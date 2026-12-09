//! Next-gen Smart Baseline RGB JPEG encoder (`4:2:0` 2×2 box-averaged & `4:4:4`):
//! - NEON/SIMD 2×2 box-averaged 4:2:0 chroma subsampling (eliminates 1px chroma shift & cuts
//!   subsampling error in half vs nearest-neighbor)
//! - Psychovisual Comic/E-Ink `DQT` (`psycho_luma_qtable` & `psycho_chroma_qtable`)
//! - SIMD 8×8 spatial text/edge masking + full Viterbi DP AC Trellis on Y, Cb, and Cr
//! - Exact 2-pass optimal Huffman tables (`luma_dc/ac`, `chroma_dc/ac`)
//! - Kaleido 3 CFA-aware mode (150 PPI chroma / 300 PPI luma) + zero-copy strided HDV tiles.

use super::{
    fdct::fdct_4blocks_soa,
    rgb_simd::{load_4rows_to_soa, quantize_4blocks_soa},
    rgb_smart_444::{
        SmartHuffFreqs, accum_box_420_subsampling_err_band, compute_smart_rgb_psnr,
        count_block_huff_masked, encode_smart_rgb_444_blocks, rgb_to_cbcr_px, rgb_to_y_px,
        soa_lane_parseval_sq_64x, write_smart_rgb_huff_jpeg,
    },
    tables::{psycho_chroma_qtable, psycho_luma_qtable, quantize_coeff},
    trellis::{
        BlockProfile, classify_luma_strip_block, default_trellis_bit_costs,
        trellis_refine_ac_soa_masked,
    },
};
use crate::simd::rgb_to_ycbcr_420_box_simd;
use anyhow::{Context, Result};
use jpeg_encoder::SamplingFactor;
use kt_core::settings::SmartCompressionProfile;
use std::cell::RefCell;

struct SmartRgbScratch {
    y_strip: Vec<u8>,
    cb_strip: Vec<u8>,
    cr_strip: Vec<u8>,
    zz_blocks: Vec<[i16; 64]>,
    nz_masks: Vec<u64>,
}

thread_local! {
    static SMART_RGB_SCRATCH: RefCell<SmartRgbScratch> = const {
        RefCell::new(SmartRgbScratch {
            y_strip: Vec::new(),
            cb_strip: Vec::new(),
            cr_strip: Vec::new(),
            zz_blocks: Vec::new(),
            nz_masks: Vec::new(),
        })
    };
}

/// Core 2-pass optimal Huffman + spatially-adaptive Viterbi DP Trellis RGB Baseline JPEG encoder.
/// Returns `(jpeg_bytes, conservative_psnr_db)` (when `track_psnr` is true; else `99.0`).
#[allow(clippy::too_many_arguments)]
fn encode_smart_rgb_core(
    rgb: &[u8],
    row_stride: usize,
    width: u32,
    height: u32,
    q_luma: u8,
    q_chroma: u8,
    sampling: SamplingFactor,
    base_jnd_y: f32,
    base_jnd_c: f32,
    kaleido_3: bool,
    track_psnr: bool,
) -> Result<(Vec<u8>, f64)> {
    let w16 = u16::try_from(width).context("Image width exceeds JPEG maximum (65535)")?;
    let h16 = u16::try_from(height).context("Image height exceeds JPEG maximum (65535)")?;
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 {
        anyhow::bail!("Cannot encode empty RGB image");
    }

    let qt_y = psycho_luma_qtable(q_luma);
    let qt_c = psycho_chroma_qtable(q_chroma);
    let costs = default_trellis_bit_costs();
    let is_420 = sampling == SamplingFactor::F_2_2;

    Ok(SMART_RGB_SCRATCH.with(|cell| {
        let mut s = cell.borrow_mut();
        let SmartRgbScratch {
            y_strip,
            cb_strip,
            cr_strip,
            zz_blocks,
            nz_masks,
        } = &mut *s;

        let mut freqs = SmartHuffFreqs::new();
        let mut sub_err_rgb: u64 = 0;
        let mut y_quant_err_64x: u64 = 0;
        let mut c_quant_err_64x: u64 = 0;

        if is_420 {
            let mcu_cols = w.div_ceil(16);
            let mcu_rows = h.div_ceil(16);
            let mcu_w = mcu_cols * 16;
            let cw = mcu_cols * 8;
            let total_blocks = mcu_cols * mcu_rows * 6;
            y_strip.resize(16 * mcu_w, 0);
            cb_strip.resize(8 * cw, 0);
            cr_strip.resize(8 * cw, 0);
            zz_blocks.resize(total_blocks, [0i16; 64]);
            nz_masks.resize(total_blocks, 0);

            let pairs = w / 2;
            let odd_w = (w & 1) != 0;
            let mut prev_y_dc = 0i16;
            let mut prev_cb_dc = 0i16;
            let mut prev_cr_dc = 0i16;
            let mut blk_idx = 0usize;

            for mcu_y in 0..mcu_rows {
                let y_base = mcu_y * 16;
                for cy in 0..8usize {
                    let sy0 = (y_base + cy * 2).min(h - 1);
                    let sy1 = (y_base + cy * 2 + 1).min(h - 1);
                    let src0 = &rgb[sy0 * row_stride..sy0 * row_stride + w * 3];
                    let src1 = &rgb[sy1 * row_stride..sy1 * row_stride + w * 3];
                    let y0_off = cy * 2 * mcu_w;
                    let y1_off = (cy * 2 + 1) * mcu_w;
                    let c_off = cy * cw;

                    let (y0_part, y1_part) = y_strip[y0_off..y1_off + mcu_w].split_at_mut(mcu_w);
                    let y0_row = &mut y0_part[..mcu_w];
                    let y1_row = &mut y1_part[..mcu_w];
                    let cb_row = &mut cb_strip[c_off..c_off + cw];
                    let cr_row = &mut cr_strip[c_off..c_off + cw];

                    if pairs > 0 {
                        rgb_to_ycbcr_420_box_simd(
                            src0,
                            src1,
                            &mut y0_row[..pairs * 2],
                            &mut y1_row[..pairs * 2],
                            &mut cb_row[..pairs],
                            &mut cr_row[..pairs],
                        );
                        if track_psnr && !kaleido_3 && (y_base + cy * 2 + 1) < h {
                            sub_err_rgb += accum_box_420_subsampling_err_band(
                                src0, src1, y0_row, y1_row, pairs,
                            );
                        }
                    }
                    if odd_w {
                        let o = (w - 1) * 3;
                        y0_row[w - 1] = rgb_to_y_px(src0[o], src0[o + 1], src0[o + 2]);
                        y1_row[w - 1] = rgb_to_y_px(src1[o], src1[o + 1], src1[o + 2]);
                        let r = ((u16::from(src0[o]) + u16::from(src1[o]) + 1) >> 1) as u8;
                        let g = ((u16::from(src0[o + 1]) + u16::from(src1[o + 1]) + 1) >> 1) as u8;
                        let b = ((u16::from(src0[o + 2]) + u16::from(src1[o + 2]) + 1) >> 1) as u8;
                        let (cb, cr) = rgb_to_cbcr_px(r, g, b);
                        cb_row[pairs] = cb;
                        cr_row[pairs] = cr;
                    }
                    if w < mcu_w {
                        let ly0 = y0_row[w - 1];
                        let ly1 = y1_row[w - 1];
                        y0_row[w..mcu_w].fill(ly0);
                        y1_row[w..mcu_w].fill(ly1);
                    }
                    let valid_c = w.div_ceil(2);
                    if valid_c < cw {
                        let lcb = cb_row[valid_c - 1];
                        let lcr = cr_row[valid_c - 1];
                        cb_row[valid_c..cw].fill(lcb);
                        cr_row[valid_c..cw].fill(lcr);
                    }
                }

                // Process 2 MCUs per step so BOTH Y (4 blocks/MCU) and Cb/Cr (4 blocks/2 MCUs)
                // run on 4-wide NEON `fdct_4blocks_soa` + NEON `quantize_4blocks_soa`!
                let mut mcu_x = 0usize;
                while mcu_x < mcu_cols {
                    let has_pair = mcu_x + 1 < mcu_cols;
                    let cx0 = mcu_x * 8;
                    let cx1 = if has_pair { (mcu_x + 1) * 8 } else { cx0 };

                    // Batch [Cb0, Cr0, Cb1, Cr1] on 4-wide NEON FDCT + NEON quantize!
                    let mut c_soa = [[0i32; 4]; 64];
                    for r in 0..8 {
                        let o0 = r * cw + cx0;
                        let o1 = r * cw + cx1;
                        load_4rows_to_soa(
                            &cb_strip[o0..o0 + 8],
                            &cr_strip[o0..o0 + 8],
                            &cb_strip[o1..o1 + 8],
                            &cr_strip[o1..o1 + 8],
                            &mut c_soa[r * 8..(r + 1) * 8],
                        );
                    }
                    fdct_4blocks_soa(&mut c_soa);
                    let mut c_zz = [[0i16; 64]; 4];
                    let (c_masks, _) = quantize_4blocks_soa::<false>(&c_soa, qt_c, &mut c_zz);

                    let batch_len = if has_pair { 2 } else { 1 };
                    for sub in 0..batch_len {
                        let mx = mcu_x + sub;
                        let x0 = mx * 16;
                        let profs = [
                            classify_luma_strip_block(y_strip, mcu_w, x0, 0),
                            classify_luma_strip_block(y_strip, mcu_w, x0 + 8, 0),
                            classify_luma_strip_block(y_strip, mcu_w, x0, 8),
                            classify_luma_strip_block(y_strip, mcu_w, x0 + 8, 8),
                        ];
                        let all_y_const = profs.iter().all(|p| *p == BlockProfile::CONSTANT);
                        let mut min_c_lambda = u16::MAX;
                        if all_y_const {
                            let const_offs = [x0, x0 + 8, 8 * mcu_w + x0, 8 * mcu_w + x0 + 8];
                            for (lane, prof) in profs.iter().enumerate() {
                                min_c_lambda = min_c_lambda.min(prof.lambda_q8);
                                let dc_raw = (i32::from(y_strip[const_offs[lane]]) - 128) * 64;
                                let dc = quantize_coeff(dc_raw, qt_y.recip[0], qt_y.corr[0]);
                                zz_blocks[blk_idx][0] = dc;
                                nz_masks[blk_idx] = u64::from(dc != 0);
                                if track_psnr {
                                    let e = i64::from(dc_raw)
                                        - i64::from(dc) * i64::from(i32::from(qt_y.raw[0]) << 3);
                                    y_quant_err_64x += (e * e) as u64;
                                }
                                count_block_huff_masked(
                                    &zz_blocks[blk_idx],
                                    nz_masks[blk_idx],
                                    &mut prev_y_dc,
                                    &mut freqs.y_dc,
                                    &mut freqs.y_ac,
                                );
                                blk_idx += 1;
                            }
                        } else {
                            let mut y_soa = [[0i32; 4]; 64];
                            for r in 0..8 {
                                let r_top = r * mcu_w + x0;
                                let r_bot = (r + 8) * mcu_w + x0;
                                load_4rows_to_soa(
                                    &y_strip[r_top..r_top + 8],
                                    &y_strip[r_top + 8..r_top + 16],
                                    &y_strip[r_bot..r_bot + 8],
                                    &y_strip[r_bot + 8..r_bot + 16],
                                    &mut y_soa[r * 8..(r + 1) * 8],
                                );
                            }
                            fdct_4blocks_soa(&mut y_soa);
                            let mut y_zz = [[0i16; 64]; 4];
                            let (y_masks, _) =
                                quantize_4blocks_soa::<false>(&y_soa, qt_y, &mut y_zz);
                            for (lane, prof) in profs.iter().enumerate() {
                                min_c_lambda = min_c_lambda.min(prof.lambda_q8);
                                let mut m = y_masks[lane];
                                if *prof != BlockProfile::CONSTANT && (m & !1u64) != 0 {
                                    let jw =
                                        base_jnd_y * (256.0 / f32::from(prof.lambda_q8.max(32)));
                                    m = trellis_refine_ac_soa_masked(
                                        &y_soa,
                                        lane,
                                        qt_y,
                                        &costs.luma_ac,
                                        jw,
                                        &mut y_zz[lane],
                                        m,
                                    );
                                }
                                zz_blocks[blk_idx] = y_zz[lane];
                                nz_masks[blk_idx] = m;
                                if track_psnr {
                                    y_quant_err_64x +=
                                        soa_lane_parseval_sq_64x(&y_soa, lane, &y_zz[lane], qt_y);
                                }
                                count_block_huff_masked(
                                    &zz_blocks[blk_idx],
                                    m,
                                    &mut prev_y_dc,
                                    &mut freqs.y_dc,
                                    &mut freqs.y_ac,
                                );
                                blk_idx += 1;
                            }
                        }

                        // Chroma Cb & Cr from the NEON-prequantized batch
                        let jw_c = base_jnd_c * (256.0 / f32::from(min_c_lambda.clamp(96, 540)));
                        for (c_off, prev_dc) in [(0usize, &mut prev_cb_dc), (1, &mut prev_cr_dc)] {
                            let lane = sub * 2 + c_off;
                            let m = trellis_refine_ac_soa_masked(
                                &c_soa,
                                lane,
                                qt_c,
                                &costs.chroma_ac,
                                jw_c,
                                &mut c_zz[lane],
                                c_masks[lane],
                            );
                            zz_blocks[blk_idx] = c_zz[lane];
                            nz_masks[blk_idx] = m;
                            if track_psnr {
                                c_quant_err_64x +=
                                    soa_lane_parseval_sq_64x(&c_soa, lane, &c_zz[lane], qt_c);
                            }
                            count_block_huff_masked(
                                &zz_blocks[blk_idx],
                                m,
                                prev_dc,
                                &mut freqs.c_dc,
                                &mut freqs.c_ac,
                            );
                            blk_idx += 1;
                        }
                    }
                    mcu_x += batch_len;
                }
            }
        } else {
            let (ye, ce) = encode_smart_rgb_444_blocks(
                rgb, row_stride, w, h, qt_y, qt_c, costs, base_jnd_y, base_jnd_c, track_psnr,
                y_strip, cb_strip, cr_strip, zz_blocks, nz_masks, &mut freqs,
            );
            y_quant_err_64x = ye;
            c_quant_err_64x = ce;
        }

        let out =
            write_smart_rgb_huff_jpeg(w16, h16, is_420, qt_y, qt_c, freqs, zz_blocks, nz_masks);

        if zz_blocks.capacity() > 200_000 {
            zz_blocks.clear();
            zz_blocks.shrink_to(65_536);
            nz_masks.clear();
            nz_masks.shrink_to(65_536);
        }

        let psnr = if track_psnr {
            compute_smart_rgb_psnr(
                w,
                h,
                is_420,
                kaleido_3,
                sub_err_rgb,
                y_quant_err_64x,
                c_quant_err_64x,
            )
        } else {
            99.0
        };

        (out, psnr)
    }))
}

/// Smart color interior JPEG encoder with 2×2 box-averaged 4:2:0, psychovisual DQT,
/// spatially-adaptive Viterbi DP Trellis, 2-pass optimal Huffman, and Kaleido 3 CFA mode.
pub fn encode_smart_rgb_jpeg_with_guard(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    kaleido_3: bool,
) -> Result<(Vec<u8>, f64)> {
    encode_smart_rgb_jpeg_with_profile(
        rgb,
        width,
        height,
        quality,
        kaleido_3,
        SmartCompressionProfile::Default,
    )
}

/// Profile-aware smart color interior JPEG encoder (`Default` / `Crisp` / `Compact`).
pub fn encode_smart_rgb_jpeg_with_profile(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    kaleido_3: bool,
    profile: SmartCompressionProfile,
) -> Result<(Vec<u8>, f64)> {
    let row_stride = (width as usize).saturating_mul(3);
    let (q_sub, jnd_y, jnd_c, guard_db) = match profile {
        SmartCompressionProfile::Default => (4u8, 18.0f32, 15.0f32, 31.8f64),
        SmartCompressionProfile::Crisp => (0u8, 24.0f32, 20.0f32, 33.5f64),
        SmartCompressionProfile::Compact => (10u8, 13.0f32, 10.5f32, 29.8f64),
    };
    let q_eff = quality.saturating_sub(q_sub).clamp(68, 92);
    let run = |qy, qc, sf, jy, jc| {
        encode_smart_rgb_core(
            rgb, row_stride, width, height, qy, qc, sf, jy, jc, kaleido_3, true,
        )
    };
    if kaleido_3 {
        let q_c = q_eff.saturating_sub(5).clamp(62, 86);
        let (bytes, psnr) = run(q_eff, q_c, SamplingFactor::F_2_2, jnd_y, jnd_c)?;
        if psnr >= guard_db {
            return Ok((bytes, psnr));
        }
        return run(
            q_eff.max(88),
            q_eff.max(84),
            SamplingFactor::F_1_1,
            32.0,
            26.0,
        );
    }

    let (bytes_420, bound_420) = run(
        q_eff,
        q_eff,
        SamplingFactor::F_2_2,
        jnd_y + 2.0,
        jnd_c + 3.0,
    )?;
    if bound_420 >= guard_db {
        return Ok((bytes_420, bound_420));
    }
    let (bytes_444, bound_444) = run(
        q_eff.max(88),
        q_eff.max(88),
        SamplingFactor::F_1_1,
        32.0,
        28.0,
    )?;
    if bound_444 >= (guard_db - 0.5) {
        return Ok((bytes_444, bound_444));
    }
    run(98, 98, SamplingFactor::F_1_1, 64.0, 64.0)
}

/// Crispness-preserving Smart `4:4:4` RGB JPEG encoder for covers & lockscreen thumbnails
/// (psychovisual DQT + tight spatially-adaptive trellis + 2-pass optimal Huffman).
pub fn encode_smart_rgb_jpeg_444(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>> {
    let row_stride = (width as usize).saturating_mul(3);
    let (bytes, _) = encode_smart_rgb_core(
        rgb,
        row_stride,
        width,
        height,
        quality,
        quality,
        SamplingFactor::F_1_1,
        36.0,
        32.0,
        false,
        false,
    )?;
    Ok(bytes)
}

/// Zero-copy strided Smart RGB JPEG encoder for HDV 512×512 tiles & SD fallbacks
/// (2×2 box-averaged 4:2:0 + psychovisual DQT + spatially-adaptive trellis + 2-pass optimal Huffman).
pub fn encode_smart_rgb_jpeg_strided(
    rgb: &[u8],
    row_stride: usize,
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>> {
    let q_c = quality.saturating_sub(4).clamp(70, 88);
    let (bytes, _) = encode_smart_rgb_core(
        rgb,
        row_stride,
        width,
        height,
        quality,
        q_c,
        SamplingFactor::F_2_2,
        24.0,
        20.0,
        true,
        false,
    )?;
    Ok(bytes)
}
