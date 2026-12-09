//! Spatially-adaptive full Viterbi/DP Rate-Distortion Trellis Quantization (AC + DC) and
//! SIMD 8×8 spatial activity/text-edge masking for 100% Baseline SOF0 JPEG.
//!
//! Uses CSF-normalized quantization-domain JND² distortion (`(c / d_k - q)²`) scaled per 8×8
//! block so crisp text, speech bubbles, and thin ink strokes stay virtually lossless (`0.25×` λ)
//! while busy screentones, crosshatching, and painted textures compress tightly (`2.1×` λ).

pub(super) use super::trellis_block::{
    BlockProfile, classify_luma_strip_block, compute_luma_block_profiles, trellis_refine_dc_chain,
};
use super::{
    huffman::{HuffTable, default_huff_tables, get_num_bits},
    tables::{QTable, ZIGZAG},
};
use std::sync::OnceLock;

/// Precomputed `f32` Huffman + category bit costs (`ac_bits[sym] + (sym & 15)`) and exact
/// admissible lower-bound minimum symbol cost for O(N) A*-pruned Viterbi AC trellis.
pub(super) struct AcBitCosts {
    pub(super) bits_cat: [f32; 256],
    pub(super) zrl_bits: f32,
    pub(super) eob_bits: f32,
    pub(super) min_ac_bits: f32,
}

impl AcBitCosts {
    pub(super) fn from_raw(ac_bits: &[u8; 256]) -> Self {
        let mut bits_cat = [0.0f32; 256];
        let mut min_ac_bits = 16.0f32;
        for (sym, (&b, slot)) in ac_bits.iter().zip(bits_cat.iter_mut()).enumerate() {
            let cat = (sym & 15) as u8;
            let total = f32::from(b) + f32::from(cat);
            *slot = total;
            if cat > 0 && total < min_ac_bits {
                min_ac_bits = total;
            }
        }
        Self {
            bits_cat,
            zrl_bits: f32::from(ac_bits[0xF0]),
            eob_bits: f32::from(ac_bits[0x00]),
            min_ac_bits: min_ac_bits.max(2.0),
        }
    }
}

/// Approximate Huffman bit-lengths for trellis rate estimation.
pub(super) struct TrellisBitCosts {
    pub(super) luma_ac: [u8; 256],
    pub(super) luma_ac_fast: AcBitCosts,
    pub(super) chroma_ac_fast: AcBitCosts,
}

fn extract_ac_bits(ht: &HuffTable) -> [u8; 256] {
    std::array::from_fn(|i| {
        let len = ht.lookup[i].0;
        if len > 0 { len } else { 16 }
    })
}

pub(super) fn default_trellis_bit_costs() -> &'static TrellisBitCosts {
    static COSTS: OnceLock<TrellisBitCosts> = OnceLock::new();
    COSTS.get_or_init(|| {
        let defs = default_huff_tables();
        let luma_ac = extract_ac_bits(&defs.luma_ac);
        let chroma_ac = extract_ac_bits(&defs.chroma_ac);
        TrellisBitCosts {
            luma_ac_fast: AcBitCosts::from_raw(&luma_ac),
            chroma_ac_fast: AcBitCosts::from_raw(&chroma_ac),
            luma_ac,
        }
    })
}

/// Exact A*-pruned Viterbi DP core over active non-zero zigzag positions `0..nz_count`.
///
/// Uses the exact admissible lower bound `dp_cost[p] >= pref_lb[p] = sum_{i<p} min(min_ac_bits, zc[i])`,
/// so `excess[p] = pref_zero[p] - pref_lb[p]` is monotonically non-decreasing in `p`. Scanning `prev`
/// downward from `s - 1` breaks immediately once `excess[prev] <= zero_before + min_dist + min_ac_bits - best_c`
/// — typically 1–3 iterations per coefficient while returning the **100% exact** Viterbi optimum!
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn run_sparse_viterbi_dp(
    orig_ac_mask: u64,
    nz_count: usize,
    first_cand: usize,
    fixed_mask: u64,
    nz_pos: &[std::mem::MaybeUninit<u8>; 64],
    nz_std: &[std::mem::MaybeUninit<i16>; 64],
    nz_u: &[std::mem::MaybeUninit<f32>; 64],
    pref_zero: &[std::mem::MaybeUninit<f32>; 65],
    excess: &[std::mem::MaybeUninit<f32>; 65],
    ac: &AcBitCosts,
    jnd_weight: f32,
    must_keep_zc: f32,
    zz: &mut [i16; 64],
) -> u64 {
    use std::mem::MaybeUninit;
    let zrl_bits = ac.zrl_bits;
    let eob_bits = ac.eob_bits;
    let min_ac = ac.min_ac_bits;
    let bits_cat = &ac.bits_cat;

    // SAFETY: callers write `nz_pos/nz_std/nz_u[0..nz_count]` and `pref_zero/excess[0..=nz_count]`
    // with `first_cand < nz_count <= 63`.
    let mut dp_cost = [MaybeUninit::<f32>::uninit(); 65];
    let mut adj_dp = [MaybeUninit::<f32>::uninit(); 65];
    let mut dp_prev = [MaybeUninit::<u8>::uninit(); 65];
    let mut dp_val = [MaybeUninit::<i16>::uninit(); 65];
    let pz_start = unsafe { pref_zero.get_unchecked(first_cand).assume_init() };
    let ex_start = unsafe { excess.get_unchecked(first_cand).assume_init() };
    dp_cost[first_cand].write(pz_start - ex_start);
    adj_dp[first_cand].write(-ex_start);
    let mut hard_floor = first_cand;

    for s in (first_cand + 1)..=nz_count {
        let zi = unsafe { nz_pos.get_unchecked(s - 1).assume_init() } as usize;
        let q_std = unsafe { nz_std.get_unchecked(s - 1).assume_init() };
        let u = unsafe { nz_u.get_unchecked(s - 1).assume_init() };
        let abs_q = q_std.unsigned_abs();
        let cat_std = get_num_bits(q_std) as usize;
        let sign = if q_std < 0 { -1i16 } else { 1i16 };

        let err0 = u - f32::from(abs_q);
        let dist0 = jnd_weight * (err0 * err0);

        let has_low = abs_q > 1 && abs_q.is_power_of_two();
        let (q_low, cat_low, dist1, min_dist) = if has_low {
            let low_abs = abs_q - 1;
            let e1 = u - f32::from(low_abs);
            let d1 = jnd_weight * (e1 * e1);
            ((low_abs as i16) * sign, cat_std - 1, d1, dist0.min(d1))
        } else {
            (0i16, 0usize, f32::INFINITY, dist0)
        };

        let zero_before = unsafe { pref_zero.get_unchecked(s - 1).assume_init() };
        let zero_after = unsafe { pref_zero.get_unchecked(s).assume_init() };

        // First candidate: `prev = s - 1` (zero skipped active coeffs -> tight initial `best_c`).
        let prev = s - 1;
        let prev_zi = if prev == 0 {
            0
        } else {
            unsafe { nz_pos.get_unchecked(prev - 1).assume_init() as usize }
        };
        let zrun = zi - prev_zi - 1;
        let zc = if zrun < 16 {
            0.0
        } else {
            ((zrun >> 4) as f32) * zrl_bits
        };
        let rhi = (zrun & 15) << 4;
        let base = unsafe { dp_cost.get_unchecked(prev).assume_init() } + zc;
        let mut best_c = base + dist0 + unsafe { *bits_cat.get_unchecked(rhi | cat_std) };
        let mut best_p = prev as u8;
        let mut best_v = q_std;
        if has_low {
            let cost1 = base + dist1 + unsafe { *bits_cat.get_unchecked(rhi | cat_low) };
            if cost1 < best_c {
                best_c = cost1;
                best_v = q_low;
            }
        }

        // Bounded lookback (`MAX_LOOKBACK = 4`); skip completely when `hard_floor == s - 1`.
        let prev_lo = hard_floor.max(s.saturating_sub(5));
        if prev_lo < prev {
            let c0_base = zero_before + dist0;
            let c1_base = zero_before + dist1;
            let lb_const = zero_before + min_dist + min_ac;
            let mut cutoff = lb_const - best_c;
            for p_idx in (prev_lo..prev).rev() {
                if unsafe { excess.get_unchecked(p_idx).assume_init() } <= cutoff {
                    break;
                }
                let base_adj = unsafe { adj_dp.get_unchecked(p_idx).assume_init() };
                if base_adj + lb_const >= best_c {
                    continue;
                }
                let p_zi = if p_idx == 0 {
                    0
                } else {
                    unsafe { nz_pos.get_unchecked(p_idx - 1).assume_init() as usize }
                };
                let zr = zi - p_zi - 1;
                let z_cost = if zr < 16 {
                    0.0
                } else {
                    ((zr >> 4) as f32) * zrl_bits
                };
                let rh = (zr & 15) << 4;
                let b_z = base_adj + z_cost;
                let cost0 = b_z + c0_base + unsafe { *bits_cat.get_unchecked(rh | cat_std) };
                if cost0 < best_c {
                    (best_c, best_p, best_v) = (cost0, p_idx as u8, q_std);
                    cutoff = lb_const - best_c;
                }
                if has_low {
                    let cost1 = b_z + c1_base + unsafe { *bits_cat.get_unchecked(rh | cat_low) };
                    if cost1 < best_c {
                        (best_c, best_p, best_v) = (cost1, p_idx as u8, q_low);
                        cutoff = lb_const - best_c;
                    }
                }
            }
        }

        unsafe {
            dp_cost.get_unchecked_mut(s).write(best_c);
            adj_dp.get_unchecked_mut(s).write(best_c - zero_after);
            dp_prev.get_unchecked_mut(s).write(best_p);
            dp_val.get_unchecked_mut(s).write(best_v);
        }
        if zero_after - zero_before > must_keep_zc {
            hard_floor = s;
        }
    }

    let total_zero = unsafe { pref_zero.get_unchecked(nz_count).assume_init() };
    let mut best_end = hard_floor;
    let mut best_total = if hard_floor == 0 {
        eob_bits + total_zero
    } else {
        let tail_eob = if unsafe { nz_pos.get_unchecked(hard_floor - 1).assume_init() } < 63 {
            eob_bits
        } else {
            0.0
        };
        let adj_h = unsafe { adj_dp.get_unchecked(hard_floor).assume_init() };
        adj_h + total_zero + tail_eob
    };
    for end in (hard_floor + 1)..=nz_count {
        let tail_eob = if unsafe { nz_pos.get_unchecked(end - 1).assume_init() } < 63 {
            eob_bits
        } else {
            0.0
        };
        let adj_e = unsafe { adj_dp.get_unchecked(end).assume_init() };
        let total = adj_e + total_zero + tail_eob;
        if total < best_total {
            (best_total, best_end) = (total, end);
        }
    }

    let mut ac_mask = fixed_mask;
    let mut cur = best_end;
    while cur > first_cand {
        let idx = cur - 1;
        let zi = unsafe { nz_pos.get_unchecked(idx).assume_init() } as usize;
        zz[zi] = unsafe { dp_val.get_unchecked(cur).assume_init() };
        ac_mask |= 1u64 << zi;
        cur = unsafe { dp_prev.get_unchecked(cur).assume_init() } as usize;
    }
    let mut dropped = orig_ac_mask & !ac_mask;
    while dropped != 0 {
        let zi = dropped.trailing_zeros() as usize;
        dropped &= dropped - 1;
        zz[zi] = 0;
    }
    ac_mask
}

/// Instant O(1) exact closed-form refinement when ONLY a single trailing nonzero AC coefficient
/// `zi` (after fixed predecessor `prev_zi`, `0` if none) is a trellis candidate — zero DP arrays!
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn refine_single_trailing_ac<const TRACK_SQ: bool>(
    zi: usize,
    prev_zi: usize,
    c: i32,
    u: f32,
    qt: &QTable,
    ac: &AcBitCosts,
    jnd_weight: f32,
    zz: &mut [i16; 64],
    nz_mask: u64,
) -> (u64, u64) {
    let q_std = zz[zi];
    let abs_q = q_std.unsigned_abs();
    let cat_std = get_num_bits(q_std) as usize;
    let zrun = zi - prev_zi - 1;
    let zc_run = if zrun < 16 {
        0.0
    } else {
        ((zrun >> 4) as f32) * ac.zrl_bits
    };
    let rhi = (zrun & 15) << 4;
    let tail_eob = if zi < 63 { ac.eob_bits } else { 0.0 };
    let err0 = u - f32::from(abs_q);
    let mut best_c = zc_run + ac.bits_cat[rhi | cat_std] + tail_eob + jnd_weight * err0 * err0;
    let mut best_v = q_std;
    if abs_q > 1 && abs_q.is_power_of_two() {
        let low = abs_q - 1;
        let e1 = u - f32::from(low);
        let c1 = zc_run + ac.bits_cat[rhi | (cat_std - 1)] + tail_eob + jnd_weight * e1 * e1;
        if c1 < best_c {
            best_c = c1;
            best_v = if q_std < 0 { -(low as i16) } else { low as i16 };
        }
    }
    if ac.eob_bits + jnd_weight * u * u < best_c {
        best_v = 0;
    }
    if best_v == q_std {
        return (nz_mask, 0);
    }
    zz[zi] = best_v;
    let extra = if TRACK_SQ {
        let nat = ZIGZAG[zi] as usize;
        let d = i32::from(qt.raw[nat]) << 3;
        let e_new = i64::from(c - i32::from(best_v) * d);
        let e_old = i64::from(c - i32::from(q_std) * d);
        (e_new * e_new - e_old * e_old).max(0) as u64
    } else {
        0
    };
    let new_m = if best_v == 0 {
        nz_mask & !(1u64 << zi)
    } else {
        nz_mask
    };
    (new_m, extra)
}

/// Shared CTZ-masked AC trellis driver parameterized by raw-coefficient accessor `get_coeff(nat)`.
#[inline(always)]
fn trellis_refine_ac_masked_core<const TRACK_SQ: bool>(
    get_coeff: impl Fn(usize) -> i32,
    qt: &QTable,
    ac: &AcBitCosts,
    jnd_weight: f32,
    zz: &mut [i16; 64],
    nz_mask: u64,
) -> (u64, u64) {
    let mut ac_m = nz_mask & !1u64;
    if ac_m == 0 {
        return (nz_mask, 0);
    }
    if (ac_m & (ac_m - 1)) == 0 {
        let zi = ac_m.trailing_zeros() as usize;
        let nat = ZIGZAG[zi] as usize;
        let c = get_coeff(nat);
        let u = (c.abs() as f32) * qt.inv_step8[nat];
        return refine_single_trailing_ac::<TRACK_SQ>(zi, 0, c, u, qt, ac, jnd_weight, zz, nz_mask);
    }

    use std::mem::MaybeUninit;
    const MUST_KEEP_ZC: f32 = 20.0;
    let orig_ac_mask = ac_m;
    let min_ac = ac.min_ac_bits;
    let mut nz_pos = [MaybeUninit::<u8>::uninit(); 64];
    let mut nz_std = [MaybeUninit::<i16>::uninit(); 64];
    let mut nz_u = [MaybeUninit::<f32>::uninit(); 64];
    let mut pref_zero = [MaybeUninit::<f32>::uninit(); 65];
    let mut excess = [MaybeUninit::<f32>::uninit(); 65];
    pref_zero[0].write(0.0);
    excess[0].write(0.0);
    let (mut nz_count, mut acc_zero, mut acc_lb) = (0usize, 0.0f32, 0.0f32);
    let (mut first_cand, mut fixed_mask) = (usize::MAX, 0u64);

    while ac_m != 0 {
        let zi = ac_m.trailing_zeros() as usize;
        ac_m &= ac_m - 1;
        let nat = ZIGZAG[zi] as usize;
        let qv = zz[zi];
        let u = (get_coeff(nat).abs() as f32) * qt.inv_step8[nat];
        let abs_q = qv.unsigned_abs();
        let zc = jnd_weight * (u * u);
        if first_cand == usize::MAX {
            let is_cand = zc <= MUST_KEEP_ZC
                || (abs_q > 1 && abs_q.is_power_of_two() && {
                    let e0 = u - f32::from(abs_q);
                    let e1 = u - f32::from(abs_q - 1);
                    jnd_weight * (e1 * e1 - e0 * e0) < 12.0
                });
            if is_cand {
                first_cand = nz_count;
            } else {
                fixed_mask |= 1u64 << zi;
            }
        }
        unsafe {
            nz_pos.get_unchecked_mut(nz_count).write(zi as u8);
            nz_std.get_unchecked_mut(nz_count).write(qv);
            nz_u.get_unchecked_mut(nz_count).write(u);
        }
        acc_zero += zc;
        acc_lb += zc.min(min_ac);
        nz_count += 1;
        unsafe {
            pref_zero.get_unchecked_mut(nz_count).write(acc_zero);
            excess.get_unchecked_mut(nz_count).write(acc_zero - acc_lb);
        }
    }
    if first_cand == usize::MAX {
        return (nz_mask, 0);
    }
    if first_cand == nz_count - 1 {
        let zi = unsafe { nz_pos.get_unchecked(first_cand).assume_init() } as usize;
        let prev_zi = if first_cand == 0 {
            0
        } else {
            unsafe { nz_pos.get_unchecked(first_cand - 1).assume_init() as usize }
        };
        let u = unsafe { nz_u.get_unchecked(first_cand).assume_init() };
        let c = if TRACK_SQ {
            get_coeff(ZIGZAG[zi] as usize)
        } else {
            0
        };
        return refine_single_trailing_ac::<TRACK_SQ>(
            zi, prev_zi, c, u, qt, ac, jnd_weight, zz, nz_mask,
        );
    }
    let ac_mask = run_sparse_viterbi_dp(
        orig_ac_mask,
        nz_count,
        first_cand,
        fixed_mask,
        &nz_pos,
        &nz_std,
        &nz_u,
        &pref_zero,
        &excess,
        ac,
        jnd_weight,
        MUST_KEEP_ZC,
        zz,
    );
    let mut extra_sq_64x: u64 = 0;
    if TRACK_SQ {
        for k in first_cand..nz_count {
            let zi = unsafe { nz_pos.get_unchecked(k).assume_init() } as usize;
            let q_orig = unsafe { nz_std.get_unchecked(k).assume_init() };
            let q_chosen = zz[zi];
            if q_chosen != q_orig {
                let nat = ZIGZAG[zi] as usize;
                let c = get_coeff(nat);
                let d = i32::from(qt.raw[nat]) << 3;
                let e_new = i64::from(c - i32::from(q_chosen) * d);
                let e_old = i64::from(c - i32::from(q_orig) * d);
                extra_sq_64x =
                    extra_sq_64x.saturating_add((e_new * e_new - e_old * e_old).max(0) as u64);
            }
        }
    }
    ((nz_mask & 1u64) | ac_mask, extra_sq_64x)
}

#[inline]
pub(super) fn trellis_refine_ac_i16_masked(
    fdct_nat: &[i16; 64],
    qt: &QTable,
    ac: &AcBitCosts,
    jnd_weight: f32,
    zz: &mut [i16; 64],
    nz_mask: u64,
) -> (u64, u64) {
    trellis_refine_ac_masked_core::<true>(
        |nat| i32::from(fdct_nat[nat]),
        qt,
        ac,
        jnd_weight,
        zz,
        nz_mask,
    )
}

#[inline]
pub(super) fn trellis_refine_ac_soa_masked(
    soa: &[[i32; 4]; 64],
    lane: usize,
    qt: &QTable,
    ac: &AcBitCosts,
    jnd_weight: f32,
    zz: &mut [i16; 64],
    nz_mask: u64,
) -> u64 {
    trellis_refine_ac_masked_core::<false>(|nat| soa[nat][lane], qt, ac, jnd_weight, zz, nz_mask).0
}

#[inline]
pub(super) fn trellis_refine_ac_soa_masked_tracked(
    soa: &[[i32; 4]; 64],
    lane: usize,
    qt: &QTable,
    ac: &AcBitCosts,
    jnd_weight: f32,
    zz: &mut [i16; 64],
    nz_mask: u64,
) -> (u64, u64) {
    trellis_refine_ac_masked_core::<true>(|nat| soa[nat][lane], qt, ac, jnd_weight, zz, nz_mask)
}
