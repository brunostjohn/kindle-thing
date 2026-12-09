//! Spatially-adaptive full Viterbi/DP Rate-Distortion Trellis Quantization (AC + DC) and
//! SIMD 8×8 spatial activity/text-edge masking for 100% Baseline SOF0 JPEG.
//!
//! Uses CSF-normalized quantization-domain JND² distortion (`(c / d_k - q)²`) scaled per 8×8
//! block so crisp text, speech bubbles, and thin ink strokes stay virtually lossless (`0.25×` λ)
//! while busy screentones, crosshatching, and painted textures compress tightly (`2.1×` λ).

use super::{
    huffman::{HuffTable, default_huff_tables, get_num_bits},
    tables::{QTable, ZIGZAG, quantize_coeff},
};
use crate::simd::luma_block_activity_8x8_simd;
use std::sync::OnceLock;

/// Per-8×8-block spatial masking & perceptual quality weight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BlockProfile {
    /// Trellis rate-distortion aggressiveness in Q8 (`256 = 1.0×`, `64 = 0.25×` ultra-crisp text,
    /// `540 = 2.1×` busy texture). Higher = more aggressive compression.
    pub(super) lambda_q8: u16,
    /// Perceptual quality weight in Q4 (`16 = 1.0×`, `48 = 3.0×` text/ink, `8 = 0.5×` busy texture).
    pub(super) weight_q4: u8,
    /// True on high-contrast clean-background text/ink strokes (blocks DC nudges).
    pub(super) is_text_edge: bool,
}

impl BlockProfile {
    pub(super) const CONSTANT: Self = Self {
        lambda_q8: 128,
        weight_q4: 16,
        is_text_edge: false,
    };
    pub(super) const SMOOTH: Self = Self {
        lambda_q8: 144,
        weight_q4: 24,
        is_text_edge: false,
    };
    pub(super) const TEXT_EDGE: Self = Self {
        lambda_q8: 64,
        weight_q4: 48,
        is_text_edge: true,
    };
    pub(super) const NORMAL: Self = Self {
        lambda_q8: 256,
        weight_q4: 16,
        is_text_edge: false,
    };
    pub(super) const BUSY_TEXTURE: Self = Self {
        lambda_q8: 540,
        weight_q4: 8,
        is_text_edge: false,
    };
}

/// Classify one 8×8 block from `(min, max, hv_grad_sum, bimodal_extreme_count)`.
#[inline(always)]
pub(super) fn classify_block_stats(
    mn: u8,
    mx: u8,
    grad_sum: u32,
    extreme_count: u8,
) -> BlockProfile {
    let range = mx - mn;
    if range == 0 {
        return BlockProfile::CONSTANT;
    }
    if range < 26 {
        return BlockProfile::SMOOTH;
    }
    if range >= 75 && (mx >= 200 || mn <= 50) && extreme_count >= 42 && grad_sum <= 3800 {
        return BlockProfile::TEXT_EDGE;
    }
    if grad_sum >= 2400 && (extreme_count < 42 || grad_sum >= 4200) {
        return BlockProfile::BUSY_TEXTURE;
    }
    BlockProfile::NORMAL
}

/// Compute per-8×8-block spatial activity profiles across an entire luma plane using SIMD.
pub(super) fn compute_luma_block_profiles(
    luma: &[u8],
    w: usize,
    h: usize,
    const_vals: &[i16],
    out_profiles: &mut Vec<BlockProfile>,
) {
    let bw = w.div_ceil(8);
    let bh = h.div_ceil(8);
    out_profiles.resize(bw * bh, BlockProfile::NORMAL);

    let full_bw = w / 8;
    let full_bh = h / 8;
    for by_i in 0..bh {
        let by = by_i * 8;
        let row_base = by_i * bw;
        let y_full = by_i < full_bh;
        for bx_i in 0..bw {
            let idx = row_base + bx_i;
            if const_vals.get(idx).copied().unwrap_or(-1) >= 0 {
                out_profiles[idx] = BlockProfile::CONSTANT;
                continue;
            }
            if y_full && bx_i < full_bw {
                let (mn, mx, grad, ext) = luma_block_activity_8x8_simd(luma, w, bx_i * 8, by);
                out_profiles[idx] = classify_block_stats(mn, mx, grad, ext);
            } else {
                out_profiles[idx] = BlockProfile::NORMAL;
            }
        }
    }
}

/// Classify an 8×8 luma strip block using NEON/SIMD without allocating a full-image Y buffer.
#[inline(always)]
pub(super) fn classify_luma_strip_block(
    y_strip: &[u8],
    stride: usize,
    bx: usize,
    by: usize,
) -> BlockProfile {
    let (mn, mx, grad, ext) = luma_block_activity_8x8_simd(y_strip, stride, bx, by);
    classify_block_stats(mn, mx, grad, ext)
}

/// Approximate Huffman bit-lengths for trellis rate estimation.
pub(super) struct TrellisBitCosts {
    pub(super) luma_dc: [u8; 16],
    pub(super) luma_ac: [u8; 256],
    pub(super) chroma_ac: [u8; 256],
}

fn extract_ac_bits(ht: &HuffTable) -> [u8; 256] {
    std::array::from_fn(|i| {
        let len = ht.lookup[i].0;
        if len > 0 { len } else { 16 }
    })
}

fn extract_dc_bits(ht: &HuffTable) -> [u8; 16] {
    std::array::from_fn(|i| {
        let len = ht.lookup[i].0;
        if len > 0 { len } else { 12 }
    })
}

pub(super) fn default_trellis_bit_costs() -> &'static TrellisBitCosts {
    static COSTS: OnceLock<TrellisBitCosts> = OnceLock::new();
    COSTS.get_or_init(|| {
        let defs = default_huff_tables();
        TrellisBitCosts {
            luma_dc: extract_dc_bits(&defs.luma_dc),
            luma_ac: extract_ac_bits(&defs.luma_ac),
            chroma_ac: extract_ac_bits(&defs.chroma_ac),
        }
    })
}

/// Shared O(N) exact-pruned Viterbi DP core over active non-zero zigzag positions `0..nz_count`.
/// Writes chosen non-zero values into `zz`, zeroes pruned active positions, and returns
/// `(last_nz, new_ac_mask)`.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn run_sparse_viterbi_dp(
    nz_count: usize,
    nz_pos: &[u8; 64],
    nz_std: &[i16; 64],
    nz_u: &[f32; 64],
    pref_zero_jnd: &[f32; 64],
    ac_bits: &[u8; 256],
    jnd_weight: f32,
    must_keep_u2: f32,
    zz: &mut [i16; 64],
) -> (u8, u64) {
    let zrl_bits = f32::from(ac_bits[0xF0]);
    let eob_bits = f32::from(ac_bits[0x00]);
    let mut dp_cost = [f32::INFINITY; 65];
    let mut dp_prev = [0u8; 65];
    let mut dp_val = [0i16; 65];
    dp_cost[0] = 0.0;
    let mut hard_floor = 0usize;

    for s in 1..=nz_count {
        let zi = nz_pos[s - 1] as usize;
        let q_std = nz_std[s - 1];
        let u = nz_u[s - 1];
        let abs_q = q_std.unsigned_abs();
        let cat_std = get_num_bits(q_std);
        let sign = if q_std < 0 { -1i16 } else { 1i16 };

        let err0 = u - f32::from(abs_q);
        let dist0 = jnd_weight * (err0 * err0);

        // Only exact powers of two (`2, 4, 8, 16...`) can drop a bit category via a 1-step change.
        let has_low = abs_q > 1 && abs_q.is_power_of_two();
        let (q_low, cat_low, dist1) = if has_low {
            let low_abs = abs_q - 1;
            let e1 = u - f32::from(low_abs);
            ((low_abs as i16) * sign, cat_std - 1, jnd_weight * (e1 * e1))
        } else {
            (0i16, 0u8, f32::INFINITY)
        };

        let zero_before_s = if s >= 2 { pref_zero_jnd[s - 2] } else { 0.0 };
        let mut best_c = f32::INFINITY;
        let mut best_p = hard_floor as u8;
        let mut best_v = q_std;

        for prev in (hard_floor..s).rev() {
            let prev_zero = if prev == 0 {
                0.0
            } else {
                pref_zero_jnd[prev - 1]
            };
            let skip_pen = jnd_weight * (zero_before_s - prev_zero);
            if skip_pen >= best_c {
                break;
            }
            let base = dp_cost[prev] + skip_pen;
            if base >= best_c {
                continue;
            }
            let prev_zi = if prev == 0 {
                0usize
            } else {
                nz_pos[prev - 1] as usize
            };
            let zrun = zi - prev_zi - 1;
            let zrl_cost = ((zrun >> 4) as f32) * zrl_bits;
            let run_hi = (zrun & 15) << 4;

            let rate0 =
                zrl_cost + f32::from(ac_bits[run_hi | (cat_std as usize)]) + f32::from(cat_std);
            let cost0 = base + dist0 + rate0;
            if cost0 < best_c {
                best_c = cost0;
                best_p = prev as u8;
                best_v = q_std;
            }
            if has_low {
                let rate1 =
                    zrl_cost + f32::from(ac_bits[run_hi | (cat_low as usize)]) + f32::from(cat_low);
                let cost1 = base + dist1 + rate1;
                if cost1 < best_c {
                    best_c = cost1;
                    best_p = prev as u8;
                    best_v = q_low;
                }
            }
        }

        dp_cost[s] = best_c;
        dp_prev[s] = best_p;
        dp_val[s] = best_v;
        if u * u > must_keep_u2 {
            hard_floor = s;
        }
    }

    let total_zero_jnd = pref_zero_jnd[nz_count - 1];
    let mut best_end = hard_floor;
    let mut best_total = if hard_floor == 0 {
        eob_bits + jnd_weight * total_zero_jnd
    } else {
        let end_zi = nz_pos[hard_floor - 1] as usize;
        let tail_eob = if end_zi < 63 { eob_bits } else { 0.0 };
        dp_cost[hard_floor]
            + tail_eob
            + jnd_weight * (total_zero_jnd - pref_zero_jnd[hard_floor - 1])
    };
    for end in (hard_floor + 1)..=nz_count {
        let end_zi = nz_pos[end - 1] as usize;
        let tail_eob = if end_zi < 63 { eob_bits } else { 0.0 };
        let total =
            dp_cost[end] + tail_eob + jnd_weight * (total_zero_jnd - pref_zero_jnd[end - 1]);
        if total < best_total {
            best_total = total;
            best_end = end;
        }
    }

    let mut chosen = [false; 64];
    let mut ac_mask = 0u64;
    let mut cur = best_end;
    while cur > 0 {
        let idx = cur - 1;
        chosen[idx] = true;
        let zi = nz_pos[idx] as usize;
        zz[zi] = dp_val[cur];
        ac_mask |= 1u64 << zi;
        cur = dp_prev[cur] as usize;
    }
    for k in 0..nz_count {
        if !chosen[k] {
            zz[nz_pos[k] as usize] = 0;
        }
    }
    let last_nz = if best_end > 0 {
        nz_pos[best_end - 1]
    } else {
        0
    };
    (last_nz, ac_mask)
}

/// Full Viterbi/DP Rate-Distortion AC Trellis Quantizer from a raw natural-order `[i16; 64]` FDCT
/// block. Returns `(last_nz, extra_parseval_sq_64x)`.
#[inline]
pub(super) fn trellis_quantize_ac_block(
    fdct_nat: &[i16; 64],
    qt: &QTable,
    ac_bits: &[u8; 256],
    jnd_weight: f32,
    zz: &mut [i16; 64],
) -> (u8, u64) {
    zz[0] = quantize_coeff(i32::from(fdct_nat[0]), qt.recip[0], qt.corr[0]);
    let must_keep_u2 = (44.0 / jnd_weight.max(1e-3)) + 0.25;
    let mut nz_pos = [0u8; 64];
    let mut nz_std = [0i16; 64];
    let mut nz_u = [0.0f32; 64];
    let mut pref_zero_jnd = [0.0f32; 64];
    let mut nz_count = 0usize;
    let mut acc_zero = 0.0f32;
    let mut any_candidate = false;

    for zi in 1..64usize {
        let nat = ZIGZAG[zi] as usize;
        let c = i32::from(fdct_nat[nat]);
        let qv = quantize_coeff(c, qt.recip[nat], qt.corr[nat]);
        zz[zi] = qv;
        if qv != 0 {
            let u = (c.abs() as f32) * qt.inv_step8[nat];
            let abs_q = qv.unsigned_abs();
            let u2 = u * u;
            if u2 <= must_keep_u2
                || (abs_q > 1 && abs_q.is_power_of_two() && (u - f32::from(abs_q - 1)) < 0.78)
            {
                any_candidate = true;
            }
            nz_pos[nz_count] = zi as u8;
            nz_std[nz_count] = qv;
            nz_u[nz_count] = u;
            acc_zero += u2;
            pref_zero_jnd[nz_count] = acc_zero;
            nz_count += 1;
        }
    }
    if nz_count == 0 {
        return (0, 0);
    }
    if !any_candidate {
        return (nz_pos[nz_count - 1], 0);
    }

    let (last_nz, _) = run_sparse_viterbi_dp(
        nz_count,
        &nz_pos,
        &nz_std,
        &nz_u,
        &pref_zero_jnd,
        ac_bits,
        jnd_weight,
        must_keep_u2,
        zz,
    );

    let mut extra_sq_64x: u64 = 0;
    for k in 0..nz_count {
        let zi = nz_pos[k] as usize;
        let q_chosen = zz[zi];
        let q_orig = nz_std[k];
        if q_chosen != q_orig {
            let nat = ZIGZAG[zi] as usize;
            let c = i32::from(fdct_nat[nat]);
            let d = i32::from(qt.raw[nat]) << 3;
            let e_new = i64::from(c - i32::from(q_chosen) * d);
            let e_old = i64::from(c - i32::from(q_orig) * d);
            let delta = (e_new * e_new - e_old * e_old).max(0) as u64;
            extra_sq_64x = extra_sq_64x.saturating_add(delta);
        }
    }
    (last_nz, extra_sq_64x)
}

/// Ultra-fast CTZ-masked Viterbi DP AC Trellis operating directly on a NEON-prequantized block
/// `(zz, nz_mask)` and a 4-block SoA FDCT lane (`soa[nat][lane]`). Returns updated `nz_mask`.
#[inline]
pub(super) fn trellis_refine_ac_soa_masked(
    soa: &[[i32; 4]; 64],
    lane: usize,
    qt: &QTable,
    ac_bits: &[u8; 256],
    jnd_weight: f32,
    zz: &mut [i16; 64],
    nz_mask: u64,
) -> u64 {
    let mut ac_m = nz_mask & !1u64;
    if ac_m == 0 {
        return nz_mask;
    }
    let must_keep_u2 = (44.0 / jnd_weight.max(1e-3)) + 0.25;
    let mut nz_pos = [0u8; 64];
    let mut nz_std = [0i16; 64];
    let mut nz_u = [0.0f32; 64];
    let mut pref_zero_jnd = [0.0f32; 64];
    let mut nz_count = 0usize;
    let mut acc_zero = 0.0f32;
    let mut any_candidate = false;

    while ac_m != 0 {
        let zi = ac_m.trailing_zeros() as usize;
        ac_m &= ac_m - 1;
        let nat = ZIGZAG[zi] as usize;
        let qv = zz[zi];
        let u = (soa[nat][lane].abs() as f32) * qt.inv_step8[nat];
        let abs_q = qv.unsigned_abs();
        let u2 = u * u;
        if u2 <= must_keep_u2
            || (abs_q > 1 && abs_q.is_power_of_two() && (u - f32::from(abs_q - 1)) < 0.78)
        {
            any_candidate = true;
        }
        nz_pos[nz_count] = zi as u8;
        nz_std[nz_count] = qv;
        nz_u[nz_count] = u;
        acc_zero += u2;
        pref_zero_jnd[nz_count] = acc_zero;
        nz_count += 1;
    }
    if !any_candidate {
        return nz_mask;
    }
    let (_, ac_mask) = run_sparse_viterbi_dp(
        nz_count,
        &nz_pos,
        &nz_std,
        &nz_u,
        &pref_zero_jnd,
        ac_bits,
        jnd_weight,
        must_keep_u2,
        zz,
    );
    (nz_mask & 1u64) | ac_mask
}

/// Fast 1D DC trellis refinement across blocks in scan order (skips text-edge blocks).
pub(super) fn trellis_refine_dc_chain(
    fdct_dc: &[i16],
    profiles: &[BlockProfile],
    zz_blocks: &mut [[i16; 64]],
    qt: &QTable,
    dc_bits: &[u8; 16],
    base_jnd_weight: f32,
) {
    let n = zz_blocks.len();
    if n < 2 {
        return;
    }
    let d0 = i32::from(qt.raw[0]) << 3;
    let inv_d0 = qt.inv_step8[0];
    let dc_cost = |diff: i16| -> f32 {
        let cat = get_num_bits(diff).min(15);
        f32::from(dc_bits[cat as usize]) + f32::from(cat)
    };

    let mut prev_dc = 0i16;
    for b in 0..n {
        let cur_dc = zz_blocks[b][0];
        let prof = profiles.get(b).copied().unwrap_or(BlockProfile::NORMAL);
        if !prof.is_text_edge && prof.lambda_q8 >= 192 {
            let raw = i32::from(fdct_dc[b]);
            let err = raw - i32::from(cur_dc) * d0;
            if err.abs() * 100 >= d0 * 32 {
                let step = if err > 0 { 1i16 } else { -1i16 };
                let cand_dc = cur_dc.saturating_add(step);
                let u_old = (err as f32) * inv_d0;
                let u_new = ((raw - i32::from(cand_dc) * d0) as f32) * inv_d0;
                let delta_jnd = (u_new * u_new - u_old * u_old).max(0.0);
                let jw = base_jnd_weight * (256.0 / f32::from(prof.lambda_q8.max(32)));

                let old_rate = dc_cost(cur_dc - prev_dc)
                    + if b + 1 < n {
                        dc_cost(zz_blocks[b + 1][0] - cur_dc)
                    } else {
                        0.0
                    };
                let new_rate = dc_cost(cand_dc - prev_dc)
                    + if b + 1 < n {
                        dc_cost(zz_blocks[b + 1][0] - cand_dc)
                    } else {
                        0.0
                    };
                if new_rate + jw * delta_jnd + 0.25 < old_rate {
                    zz_blocks[b][0] = cand_dc;
                }
            }
        }
        prev_dc = zz_blocks[b][0];
    }
}
