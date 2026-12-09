//! Crispness-preserving Smart Grayscale JPEG encoder (`encode_smart_luma_jpeg_fast`) and
//! smart grayscale HDV tile encoder (`encode_smart_luma_tile_jpeg`).
//!
//! Combines:
//! 1. Custom Psychovisual Comic/E-Ink `DQT` (`psycho_luma_qtable`)
//! 2. SIMD 8×8 Spatial Activity & Text-Edge Masking (3× tighter on lettering/speech bubbles,
//!    2.1× freer on busy screentones/crosshatching)
//! 3. Text/Edge-Weighted exact `zune-jpeg` IDCT quality search
//! 4. Full Spatially-Adaptive Viterbi/DP Rate-Distortion AC Trellis + DC Trellis
//! 5. Exact 2-pass optimal Huffman tables (100% standard Baseline SOF0 JPEG).

use super::{
    adaptive_dqt::{
        PageSpectrum, collapse_flat_carta_blocks, empirical_jnd_scale, huff_ac_bit_costs,
        huff_dc_bit_costs,
    },
    huffman::{FastBitWriter, HuffTable, get_num_bits, write_dht, write_jfif_and_sof},
    luma_encode::estimate_psycho_q_from_fdct,
    luma_psnr::{
        LUMA_FAST_SCRATCH, LumaFastScratch, compute_all_luma_fdct, eval_luma_weighted_sq_from_fdct,
        max_sq_for_psnr, psnr_from_sq_sum,
    },
    tables::{QTable, psycho_chroma_qtable, psycho_luma_qtable, quantize_coeff},
    trellis::{
        BlockProfile, compute_luma_block_profiles, default_trellis_bit_costs,
        trellis_quantize_ac_block, trellis_refine_dc_chain,
    },
};
use anyhow::{Context, Result};
use kt_core::settings::SmartCompressionProfile;
use std::cell::RefCell;

#[derive(Clone, Copy)]
struct SmartLumaProfileParams {
    target_db: f64,
    edge_target_db: f64,
    post_floor_db: f64,
    hard_floor_db: f64,
    q_min: u8,
    q_max: u8,
    base_jnd: f32,
}

const fn luma_profile_params(profile: SmartCompressionProfile) -> SmartLumaProfileParams {
    match profile {
        SmartCompressionProfile::Default => SmartLumaProfileParams {
            target_db: 31.8,
            edge_target_db: 33.0,
            post_floor_db: 29.0,
            hard_floor_db: 28.5,
            q_min: 42,
            q_max: 86,
            base_jnd: 16.0,
        },
        SmartCompressionProfile::Crisp => SmartLumaProfileParams {
            target_db: 34.4,
            edge_target_db: 35.0,
            post_floor_db: 34.05,
            hard_floor_db: 33.0,
            q_min: 52,
            q_max: 86,
            base_jnd: 22.0,
        },
        SmartCompressionProfile::Compact => SmartLumaProfileParams {
            target_db: 29.2,
            edge_target_db: 30.8,
            post_floor_db: 25.5,
            hard_floor_db: 25.0,
            q_min: 32,
            q_max: 86,
            base_jnd: 11.0,
        },
    }
}

struct SmartLumaAuxScratch {
    profiles: Vec<BlockProfile>,
    dc_raw: Vec<i16>,
}

thread_local! {
    static SMART_LUMA_AUX: RefCell<SmartLumaAuxScratch> = const {
        RefCell::new(SmartLumaAuxScratch {
            profiles: Vec::new(),
            dc_raw: Vec::new(),
        })
    };
}

/// Compute total weighted pixel mass (`sum(block_pixels * weight_q4)`).
fn total_weighted_mass_q4(w: usize, h: usize, profiles: &[BlockProfile]) -> u64 {
    let bw = w.div_ceil(8);
    let bh = h.div_ceil(8);
    let mut mass: u64 = 0;
    for by_i in 0..bh {
        let valid_h = (h - by_i * 8).min(8) as u64;
        let row_base = by_i * bw;
        for bx_i in 0..bw {
            let valid_w = (w - bx_i * 8).min(8) as u64;
            mass += valid_h * valid_w * u64::from(profiles[row_base + bx_i].weight_q4);
        }
    }
    mass
}

fn max_wsq_q4_for_psnr(weight_mass_q4: u64, target_db: f64) -> u64 {
    if weight_mass_q4 == 0 {
        return 0;
    }
    let max_mse = (255.0 * 255.0) / 10.0f64.powf(target_db / 10.0);
    ((weight_mass_q4 as f64) * max_mse).ceil() as u64 + 1
}

/// Edge/text-weighted psychovisual quality search tuned per `SmartCompressionProfile`.
fn find_smart_psycho_luma_quality(
    luma: &[u8],
    w: usize,
    h: usize,
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    profiles: &[BlockProfile],
    p: SmartLumaProfileParams,
) -> Option<(u8, u64, u64)> {
    let count = luma.len();
    let wmass = total_weighted_mass_q4(w, h, profiles);
    let max_sq_target = max_sq_for_psnr(count, p.target_db);
    let max_wsq_target = max_wsq_q4_for_psnr(wmass, p.edge_target_db);
    let max_sq_floor = max_sq_for_psnr(count, p.hard_floor_db);

    let eval_q = |q: u8, m_sq: u64, m_wsq: u64| -> (u64, u64) {
        eval_luma_weighted_sq_from_fdct(
            luma,
            w,
            h,
            fdct_blocks,
            const_vals,
            profiles,
            psycho_luma_qtable(q),
            m_sq,
            m_wsq,
        )
    };
    let passes = |sq: u64, wsq: u64| sq <= max_sq_target && wsq <= max_wsq_target;
    let q_est =
        estimate_psycho_q_from_fdct(luma, w, h, fdct_blocks, const_vals, p.q_min, p.target_db)
            .clamp(p.q_min, p.q_max);
    let (est_sq, est_wsq) = eval_q(q_est, max_sq_target, max_wsq_target);

    let mut best_q: Option<(u8, u64)> = None;
    if passes(est_sq, est_wsq) {
        best_q = Some((q_est, est_sq));
        let mut lo: u8 = p.q_min;
        let mut hi: u8 = q_est.saturating_sub(1);
        for _ in 0..2 {
            if hi < lo {
                break;
            }
            let (sq, wsq) = eval_q(hi, max_sq_target, max_wsq_target);
            if passes(sq, wsq) {
                best_q = Some((hi, sq));
                hi = hi.saturating_sub(1);
            } else {
                lo = hi + 1;
                break;
            }
        }
        while lo <= hi {
            let mid = lo + (hi - lo) / 2;
            let (sq, wsq) = eval_q(mid, max_sq_target, max_wsq_target);
            if passes(sq, wsq) {
                best_q = Some((mid, sq));
                hi = mid.saturating_sub(1);
            } else {
                lo = mid + 1;
            }
        }
    } else {
        let mut lo: u8 = q_est.saturating_add(1);
        let mut hi: u8 = p.q_max;
        for _ in 0..2 {
            if lo > hi {
                break;
            }
            let (sq, wsq) = eval_q(lo, max_sq_target, max_wsq_target);
            if passes(sq, wsq) {
                best_q = Some((lo, sq));
                hi = lo.saturating_sub(1);
                break;
            }
            lo = lo.saturating_add(1);
        }
        while lo <= hi {
            let mid = lo + (hi - lo) / 2;
            let (sq, wsq) = eval_q(mid, max_sq_target, max_wsq_target);
            if passes(sq, wsq) {
                best_q = Some((mid, sq));
                hi = mid.saturating_sub(1);
            } else {
                lo = mid + 1;
            }
        }
    }

    if let Some((q, sq)) = best_q {
        return Some((q, sq, max_sq_target));
    }

    for q in [p.q_max.max(82), 88u8, 92, 96, 100] {
        let (sq, _) = eval_q(q, max_sq_floor, u64::MAX);
        if psnr_from_sq_sum(sq, count) >= p.hard_floor_db {
            return Some((q, sq, max_sq_floor));
        }
    }
    None
}

fn count_luma_huff_tables(
    zz_blocks: &[[i16; 64]],
    last_nz_vec: &[u8],
) -> (HuffTable, HuffTable, [u32; 257]) {
    let mut dc_freq = [0u32; 257];
    dc_freq[256] = 1;
    let mut ac_freq = [0u32; 257];
    ac_freq[256] = 1;
    let mut prev_dc = 0i16;
    for (zz, &lnz) in zz_blocks.iter().zip(last_nz_vec.iter()) {
        let dc = zz[0];
        dc_freq[get_num_bits(dc - prev_dc) as usize] += 1;
        prev_dc = dc;
        if lnz == 0 {
            ac_freq[0] += 1;
            continue;
        }
        let mut zero_run = 0u8;
        for &val in &zz[1..=(lnz as usize)] {
            if val == 0 {
                zero_run += 1;
            } else {
                while zero_run > 15 {
                    ac_freq[0xF0] += 1;
                    zero_run -= 16;
                }
                ac_freq[((zero_run << 4) | get_num_bits(val)) as usize] += 1;
                zero_run = 0;
            }
        }
        if lnz < 63 {
            ac_freq[0] += 1;
        }
    }
    (
        HuffTable::new_optimized(dc_freq),
        HuffTable::new_optimized(ac_freq),
        ac_freq,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_luma_trellis_pass(
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    profiles: &[BlockProfile],
    dc_raw: &mut [i16],
    zz_blocks: &mut [[i16; 64]],
    last_nz_vec: &mut [u8],
    qt_luma: &QTable,
    ac_bits: &[u8; 256],
    dc_bits: &[u8; 16],
    base_jnd_weight: f32,
    budget_64x: u64,
    skip_trivial: bool,
) -> u64 {
    let dc_recip = qt_luma.recip[0];
    let dc_corr = qt_luma.corr[0];
    let mut used_extra_sq: u64 = 0;
    for i in 0..fdct_blocks.len() {
        let fdct_blk = &fdct_blocks[i];
        dc_raw[i] = fdct_blk[0];
        if const_vals[i] >= 0 {
            zz_blocks[i] = [0i16; 64];
            zz_blocks[i][0] = quantize_coeff(i32::from(fdct_blk[0]), dc_recip, dc_corr);
            last_nz_vec[i] = 0;
            continue;
        }
        if skip_trivial && last_nz_vec[i] <= 5 {
            continue;
        }
        let prof = profiles.get(i).copied().unwrap_or(BlockProfile::NORMAL);
        let jw = if used_extra_sq >= budget_64x {
            base_jnd_weight * 6.0
        } else {
            base_jnd_weight * (256.0 / f32::from(prof.lambda_q8.max(32)))
        };
        let (lnz, delta_64x) =
            trellis_quantize_ac_block(fdct_blk, qt_luma, ac_bits, jw, &mut zz_blocks[i]);
        last_nz_vec[i] = lnz;
        used_extra_sq = used_extra_sq.saturating_add(delta_64x);
    }
    if used_extra_sq < budget_64x {
        trellis_refine_dc_chain(
            dc_raw,
            profiles,
            zz_blocks,
            qt_luma,
            dc_bits,
            base_jnd_weight * 1.4,
        );
    }
    used_extra_sq
}

/// Run 2-pass Empirical-Huffman Coupled Viterbi DP AC/DC Trellis + optimal Huffman emit.
#[allow(clippy::too_many_arguments)]
fn write_trellis_luma_jpeg(
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    profiles: &[BlockProfile],
    dc_raw: &mut Vec<i16>,
    zz_blocks: &mut Vec<[i16; 64]>,
    last_nz_vec: &mut Vec<u8>,
    width: u16,
    height: u16,
    qt_luma: &QTable,
    qt_chroma: &QTable,
    base_jnd_weight: f32,
    extra_sq_budget: u64,
) -> (Vec<u8>, u64) {
    let costs = default_trellis_bit_costs();
    let n = fdct_blocks.len();
    zz_blocks.resize(n, [0i16; 64]);
    last_nz_vec.resize(n, 0);
    dc_raw.resize(n, 0);
    let budget_64x = extra_sq_budget.saturating_mul(64);

    // Pass 1: Trellis against default Annex-K bit costs -> build page's empirical Huffman tables.
    let _ = run_luma_trellis_pass(
        fdct_blocks,
        const_vals,
        profiles,
        dc_raw,
        zz_blocks,
        last_nz_vec,
        qt_luma,
        &costs.luma_ac,
        &costs.luma_dc,
        base_jnd_weight,
        budget_64x,
        false,
    );
    let (dc_p1, ac_p1, ac_freq_p1) = count_luma_huff_tables(zz_blocks, last_nz_vec);

    // Pass 1.5: Re-run trellis on active blocks (`lnz > 1`) coupled to THIS page's exact empirical
    // Huffman bit lengths, with Lagrange `jnd_weight` scaled by exact code-length ratio so the
    // perceptual distortion point stays locked while shifting bits off rare long symbols!
    let emp_ac = huff_ac_bit_costs(&ac_p1);
    let emp_dc = huff_dc_bit_costs(&dc_p1);
    let emp_scale = empirical_jnd_scale(&ac_freq_p1, &costs.luma_ac, &emp_ac);
    let used_extra_sq = run_luma_trellis_pass(
        fdct_blocks,
        const_vals,
        profiles,
        dc_raw,
        zz_blocks,
        last_nz_vec,
        qt_luma,
        &emp_ac,
        &emp_dc,
        base_jnd_weight * emp_scale,
        budget_64x,
        true,
    );
    let (dc_table, ac_table, _) = count_luma_huff_tables(zz_blocks, last_nz_vec);

    // Pass 2: Emit 100% Baseline SOF0 JPEG with page-adapted DQT + empirical optimal Huffman.
    let est = ((usize::from(width) * usize::from(height)) / 6).clamp(4096, 2 * 1024 * 1024);
    let mut out = Vec::with_capacity(est);
    write_jfif_and_sof(&mut out, width, height, &[(0, 0x11, 0)], qt_luma, qt_chroma);
    write_dht(&mut out, 0x00, &dc_table);
    write_dht(&mut out, 0x10, &ac_table);
    out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x00, 0x00, 0x00, 0x3F, 0x00]);

    let mut bw = FastBitWriter::new(&mut out);
    let mut prev_dc = 0i16;
    for (zz, &lnz) in zz_blocks.iter().zip(last_nz_vec.iter()) {
        prev_dc = bw.write_block_bounded(zz, lnz, prev_dc, &dc_table, &ac_table);
    }
    bw.finalize();
    out.extend_from_slice(&[0xFF, 0xD9]);
    (out, used_extra_sq.div_ceil(64))
}

/// Crispness-preserving Smart Grayscale JPEG encoder using the default balanced profile.
pub fn encode_smart_luma_jpeg_fast(
    luma: &[u8],
    width: u32,
    height: u32,
) -> Result<Option<(Vec<u8>, f64)>> {
    encode_smart_luma_jpeg_with_profile(luma, width, height, SmartCompressionProfile::Default)
}

/// Smart Grayscale JPEG encoder tuned per `SmartCompressionProfile` (`Default`/`Crisp`/`Compact`):
/// Psychovisual `DQT` + SIMD 8×8 spatial text/edge masking + edge-weighted exact IDCT quality
/// search + full spatially-adaptive Viterbi DP AC/DC Trellis + 2-pass optimal Huffman tables.
pub fn encode_smart_luma_jpeg_with_profile(
    luma: &[u8],
    width: u32,
    height: u32,
    profile: SmartCompressionProfile,
) -> Result<Option<(Vec<u8>, f64)>> {
    let p = luma_profile_params(profile);
    let w16 = u16::try_from(width).context("Image width exceeds JPEG maximum (65535)")?;
    let h16 = u16::try_from(height).context("Image height exceeds JPEG maximum (65535)")?;
    let w = width as usize;
    let h = height as usize;
    let count = luma.len();

    Ok(LUMA_FAST_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let LumaFastScratch {
            fdct_blocks,
            const_vals,
            zz_blocks,
            last_nz,
        } = &mut *scratch;
        compute_all_luma_fdct(luma, w, h, fdct_blocks, const_vals);

        SMART_LUMA_AUX.with(|aux_cell| {
            let mut aux = aux_cell.borrow_mut();
            let SmartLumaAuxScratch { profiles, dc_raw } = &mut *aux;
            compute_luma_block_profiles(luma, w, h, const_vals, profiles);
            let _flat_sq =
                collapse_flat_carta_blocks(luma, w, h, fdct_blocks, const_vals, profiles, profile);
            let spectrum = PageSpectrum::from_luma_fdct(fdct_blocks, const_vals);

            let (q, exact_sq, _) =
                find_smart_psycho_luma_quality(luma, w, h, fdct_blocks, const_vals, profiles, p)?;
            let qt_luma = spectrum.adapt_qtable(psycho_luma_qtable(q), profile);

            let floor_db = if psnr_from_sq_sum(exact_sq, count) >= p.post_floor_db {
                p.post_floor_db
            } else {
                p.hard_floor_db
            };
            let max_sq_after = max_sq_for_psnr(count, floor_db);
            let extra_budget = max_sq_after.saturating_sub(exact_sq);

            let qt_chroma = psycho_chroma_qtable(q);
            let (bytes, extra_sq) = write_trellis_luma_jpeg(
                fdct_blocks,
                const_vals,
                profiles,
                dc_raw,
                zz_blocks,
                last_nz,
                w16,
                h16,
                &qt_luma,
                qt_chroma,
                p.base_jnd,
                extra_budget,
            );
            let final_psnr = psnr_from_sq_sum(exact_sq.saturating_add(extra_sq), count);
            Some((bytes, final_psnr))
        })
    }))
}
