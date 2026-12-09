//! Next-gen Smart Baseline RGB JPEG encoder (`4:2:0` 2×2 box-averaged & `4:4:4`):
//! - NEON/SIMD 2×2 box-averaged 4:2:0 chroma subsampling (eliminates 1px chroma shift & cuts
//!   subsampling error in half vs nearest-neighbor)
//! - Psychovisual Comic/E-Ink `DQT` (`psycho_luma_qtable` & `psycho_chroma_qtable`)
//! - SIMD 8×8 spatial text/edge masking + full Viterbi DP AC Trellis on Y, Cb, and Cr
//! - Exact 2-pass optimal Huffman tables (`luma_dc/ac`, `chroma_dc/ac`)
//! - Kaleido 3 CFA-aware mode (150 PPI chroma / 300 PPI luma) + zero-copy strided HDV tiles.

use super::{
    adaptive_dqt::{refine_rgb_420_dc_and_recount, snap_mcu_flat_y_subblocks},
    fdct::fdct_4blocks_soa,
    rgb_simd::{load_4rows_to_soa, quantize_4blocks_soa},
    rgb_smart_444::{
        SmartHuffFreqs, compute_smart_rgb_psnr, count_block_huff_masked,
        encode_smart_rgb_444_blocks, soa_lane_parseval_sq_64x, write_smart_rgb_huff_jpeg,
    },
    sharp_yuv::{SmartRgbCfg, SmartRgbScratch, fill_420_sharp_yuv_band, is_neutral_chroma_mcu},
    tables::{
        kaleido_chroma_qtable, kaleido_luma_qtable, psycho_chroma_qtable, psycho_luma_qtable,
        quantize_coeff,
    },
    trellis::{
        BlockProfile, classify_luma_strip_block, default_trellis_bit_costs,
        trellis_refine_ac_soa_masked,
    },
};
use anyhow::{Context, Result};
use jpeg_encoder::SamplingFactor;
use kt_core::settings::SmartCompressionProfile;
use std::cell::RefCell;

thread_local! {
    static SMART_RGB_SCRATCH: RefCell<SmartRgbScratch> = const { RefCell::new(SmartRgbScratch::new()) };
}

/// Core 2-pass optimal Huffman + SharpYUV + Neutral-MCU Chroma Gate + spatially-adaptive Viterbi
/// DP AC/DC Trellis RGB Baseline JPEG encoder.
fn encode_smart_rgb_core(
    rgb: &[u8],
    row_stride: usize,
    width: u32,
    height: u32,
    cfg: SmartRgbCfg,
) -> Result<(Vec<u8>, f64)> {
    let SmartRgbCfg {
        q_luma,
        q_chroma,
        sampling,
        jnd_y: base_jnd_y,
        jnd_c: base_jnd_c,
        kaleido_3,
        neutral_thresh,
        flat_y_thresh,
        track_psnr,
    } = cfg;
    let w16 = u16::try_from(width).context("Image width exceeds JPEG maximum (65535)")?;
    let h16 = u16::try_from(height).context("Image height exceeds JPEG maximum (65535)")?;
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 {
        anyhow::bail!("Cannot encode empty RGB image");
    }

    let qt_y = if kaleido_3 {
        kaleido_luma_qtable(q_luma)
    } else {
        psycho_luma_qtable(q_luma)
    };
    let qt_c = if kaleido_3 {
        kaleido_chroma_qtable(q_chroma)
    } else {
        psycho_chroma_qtable(q_chroma)
    };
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
            dc_raw,
            dc_skip,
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
            dc_raw.resize(total_blocks, 0);
            dc_skip.resize(total_blocks, true);

            let mut prev_y_dc = 0i16;
            let mut prev_cb_dc = 0i16;
            let mut prev_cr_dc = 0i16;
            let mut blk_idx = 0usize;

            for mcu_y in 0..mcu_rows {
                let y_base = mcu_y * 16;
                sub_err_rgb += fill_420_sharp_yuv_band(
                    rgb,
                    row_stride,
                    w,
                    h,
                    y_base,
                    mcu_w,
                    cw,
                    y_strip,
                    cb_strip,
                    cr_strip,
                    track_psnr && !kaleido_3,
                );

                // Process 2 MCUs per step so BOTH Y (4 blocks/MCU) and Cb/Cr (4 blocks/2 MCUs)
                // run on 4-wide NEON `fdct_4blocks_soa` + NEON `quantize_4blocks_soa`!
                let mut mcu_x = 0usize;
                while mcu_x < mcu_cols {
                    let has_pair = mcu_x + 1 < mcu_cols;
                    let cx0 = mcu_x * 8;
                    let cx1 = if has_pair { (mcu_x + 1) * 8 } else { cx0 };

                    let n0 = neutral_thresh > 0
                        && is_neutral_chroma_mcu(cb_strip, cr_strip, cx0, cw, neutral_thresh);
                    let n1 = !has_pair
                        || (neutral_thresh > 0
                            && is_neutral_chroma_mcu(cb_strip, cr_strip, cx1, cw, neutral_thresh));
                    let mut c_soa = [[0i32; 4]; 64];
                    let mut c_zz = [[0i16; 64]; 4];
                    let mut c_masks = [0u64; 4];
                    if !(n0 && n1) {
                        // Batch [Cb0, Cr0, Cb1, Cr1] on 4-wide NEON FDCT + NEON quantize!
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
                        let (cm, _) = quantize_4blocks_soa::<false>(&c_soa, qt_c, &mut c_zz);
                        c_masks = cm;
                    }

                    let batch_len = if has_pair { 2 } else { 1 };
                    for sub in 0..batch_len {
                        let mx = mcu_x + sub;
                        let x0 = mx * 16;
                        let is_neutral = if sub == 0 { n0 } else { n1 };
                        let mut profs = [
                            classify_luma_strip_block(y_strip, mcu_w, x0, 0),
                            classify_luma_strip_block(y_strip, mcu_w, x0 + 8, 0),
                            classify_luma_strip_block(y_strip, mcu_w, x0, 8),
                            classify_luma_strip_block(y_strip, mcu_w, x0 + 8, 8),
                        ];
                        let sub_xy = [(x0, 0usize), (x0 + 8, 0), (x0, 8), (x0 + 8, 8)];
                        let snapped = snap_mcu_flat_y_subblocks(
                            y_strip,
                            mcu_w,
                            x0,
                            flat_y_thresh,
                            &mut profs,
                        );
                        let all_y_const = profs.iter().all(|p| *p == BlockProfile::CONSTANT);
                        let mut min_c_lambda = u16::MAX;
                        if all_y_const {
                            for (lane, (sx, sy)) in sub_xy.into_iter().enumerate() {
                                min_c_lambda = min_c_lambda.min(profs[lane].lambda_q8);
                                let v = snapped[lane].unwrap_or(y_strip[sy * mcu_w + sx]);
                                let raw_d = (i32::from(v) - 128) * 64;
                                let dc = quantize_coeff(raw_d, qt_y.recip[0], qt_y.corr[0]);
                                zz_blocks[blk_idx] = [0i16; 64];
                                zz_blocks[blk_idx][0] = dc;
                                nz_masks[blk_idx] = u64::from(dc != 0);
                                dc_raw[blk_idx] = raw_d as i16;
                                dc_skip[blk_idx] = true;
                                if track_psnr {
                                    let e = i64::from(raw_d)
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
                                let m = if let Some(v) = snapped[lane] {
                                    let raw_d = (i32::from(v) - 128) * 64;
                                    let dc = quantize_coeff(raw_d, qt_y.recip[0], qt_y.corr[0]);
                                    y_zz[lane] = [0i16; 64];
                                    y_zz[lane][0] = dc;
                                    y_soa[0][lane] = raw_d;
                                    u64::from(dc != 0)
                                } else if *prof != BlockProfile::CONSTANT
                                    && (y_masks[lane] & !1u64) != 0
                                {
                                    let jw =
                                        base_jnd_y * (256.0 / f32::from(prof.lambda_q8.max(32)));
                                    trellis_refine_ac_soa_masked(
                                        &y_soa,
                                        lane,
                                        qt_y,
                                        &costs.luma_ac,
                                        jw,
                                        &mut y_zz[lane],
                                        y_masks[lane],
                                    )
                                } else {
                                    y_masks[lane]
                                };
                                zz_blocks[blk_idx] = y_zz[lane];
                                nz_masks[blk_idx] = m;
                                dc_raw[blk_idx] = y_soa[0][lane] as i16;
                                dc_skip[blk_idx] = prof.is_text_edge || prof.lambda_q8 < 192;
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

                        // Chroma Cb & Cr: neutral MCUs emit exact 0 (4 bits total, zero FW Vivid stain).
                        let jw_c = base_jnd_c * (256.0 / f32::from(min_c_lambda.clamp(96, 540)));
                        for (c_off, prev_dc) in [(0usize, &mut prev_cb_dc), (1, &mut prev_cr_dc)] {
                            if is_neutral {
                                zz_blocks[blk_idx] = [0i16; 64];
                                nz_masks[blk_idx] = 0;
                                dc_raw[blk_idx] = 0;
                                dc_skip[blk_idx] = true;
                            } else {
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
                                dc_raw[blk_idx] = c_soa[0][lane] as i16;
                                dc_skip[blk_idx] = c_zz[lane][0] == 0 && (m & !1u64) == 0;
                                if track_psnr {
                                    c_quant_err_64x +=
                                        soa_lane_parseval_sq_64x(&c_soa, lane, &c_zz[lane], qt_c);
                                }
                            }
                            count_block_huff_masked(
                                &zz_blocks[blk_idx],
                                nz_masks[blk_idx],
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
            refine_rgb_420_dc_and_recount(
                dc_raw, dc_skip, zz_blocks, qt_y, qt_c, costs, base_jnd_y, base_jnd_c, &mut freqs,
            );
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

/// Smart color interior JPEG encoder with SharpYUV 4:2:0, psychovisual DQT,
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
    let stride = (width as usize).saturating_mul(3);
    let (q_sub, qc_sub, jy, jc, guard_db, nth, fy) = match profile {
        SmartCompressionProfile::Default => (4u8, 9u8, 18.0f32, 13.5f32, 31.8f64, 1u8, 4u8),
        SmartCompressionProfile::Crisp => (0u8, 5u8, 24.0f32, 18.5f32, 33.5f64, 1u8, 2u8),
        SmartCompressionProfile::Compact => (10u8, 15u8, 13.0f32, 9.5f32, 29.8f64, 2u8, 6u8),
    };
    let q = quality.saturating_sub(q_sub).clamp(68, 92);
    let run = |cfg| encode_smart_rgb_core(rgb, stride, width, height, cfg);
    let f420 = SamplingFactor::F_2_2;
    let f444 = SamplingFactor::F_1_1;
    if kaleido_3 {
        let qc = q.saturating_sub(qc_sub).clamp(46, 86);
        let (bytes, psnr) = run(SmartRgbCfg::new(q, qc, f420, jy, jc, true, nth, fy, true))?;
        if psnr >= guard_db {
            return Ok((bytes, psnr));
        }
        return run(SmartRgbCfg::new(
            q.max(88),
            q.max(84),
            f444,
            32.0,
            26.0,
            true,
            0,
            0,
            true,
        ));
    }
    let (b420, p420) = run(SmartRgbCfg::new(
        q,
        q,
        f420,
        jy + 2.0,
        jc + 3.0,
        false,
        nth.min(2),
        fy.min(2),
        true,
    ))?;
    if p420 >= guard_db {
        return Ok((b420, p420));
    }
    let (b444, p444) = run(SmartRgbCfg::new(
        q.max(88),
        q.max(88),
        f444,
        32.0,
        28.0,
        false,
        0,
        0,
        true,
    ))?;
    if p444 >= (guard_db - 0.5) {
        return Ok((b444, p444));
    }
    run(SmartRgbCfg::new(
        98, 98, f444, 64.0, 64.0, false, 0, 0, true,
    ))
}

/// Crispness-preserving Smart `4:4:4` RGB JPEG encoder for covers & lockscreen thumbnails.
pub fn encode_smart_rgb_jpeg_444(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>> {
    let cfg = SmartRgbCfg::new(
        quality,
        quality,
        SamplingFactor::F_1_1,
        36.0,
        32.0,
        false,
        0,
        0,
        false,
    );
    Ok(encode_smart_rgb_core(rgb, (width as usize).saturating_mul(3), width, height, cfg)?.0)
}

/// Zero-copy strided Smart RGB JPEG encoder for HDV 512×512 tiles & SD fallbacks.
pub fn encode_smart_rgb_jpeg_strided(
    rgb: &[u8],
    row_stride: usize,
    width: u32,
    height: u32,
    quality: u8,
) -> Result<Vec<u8>> {
    let qc = quality.saturating_sub(9).clamp(56, 84);
    let cfg = SmartRgbCfg::new(
        quality,
        qc,
        SamplingFactor::F_2_2,
        20.0,
        14.0,
        true,
        1,
        4,
        false,
    );
    Ok(encode_smart_rgb_core(rgb, row_stride, width, height, cfg)?.0)
}
