//! Fast sampled quality estimation & split-parity exact IDCT quality search for grayscale JPEG.

use super::{
    idct::zune_idct_1block,
    luma_psnr::{eval_luma_weighted_sq_from_fdct, max_sq_for_psnr, psnr_from_sq_sum},
    tables::{luma_qtable, psycho_luma_qtable, quantize_coeff},
    trellis::BlockProfile,
};
use kt_core::settings::SmartCompressionProfile;

#[derive(Clone, Copy)]
pub(super) struct SmartLumaProfileParams {
    pub(super) target_db: f64,
    pub(super) edge_target_db: f64,
    pub(super) post_floor_db: f64,
    pub(super) hard_floor_db: f64,
    pub(super) q_min: u8,
    pub(super) q_max: u8,
    pub(super) base_jnd: f32,
}

pub(super) const fn luma_profile_params(
    profile: SmartCompressionProfile,
) -> SmartLumaProfileParams {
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

/// Fast sampled exact-`zune_idct_1block` quality predictor operating directly on already-computed
/// `fdct` blocks (samples up to 384 interior 8×8 blocks in ~0.08 ms).
pub(super) fn estimate_q_from_fdct(
    luma: &[u8],
    w: usize,
    h: usize,
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
) -> u8 {
    estimate_q_core(
        luma,
        w,
        h,
        fdct_blocks,
        const_vals,
        None,
        false,
        58,
        84,
        34.5,
        0.0,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn estimate_psycho_q_from_fdct(
    luma: &[u8],
    w: usize,
    h: usize,
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    profiles: &[BlockProfile],
    q_lo: u8,
    target_db: f64,
    edge_target_db: f64,
) -> u8 {
    estimate_q_core(
        luma,
        w,
        h,
        fdct_blocks,
        const_vals,
        Some(profiles),
        true,
        q_lo,
        86,
        target_db,
        edge_target_db,
    )
}

#[allow(clippy::too_many_arguments)]
fn estimate_q_core(
    luma: &[u8],
    w: usize,
    h: usize,
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    profiles: Option<&[BlockProfile]>,
    use_psycho: bool,
    q_lo: u8,
    q_hi: u8,
    target_db: f64,
    edge_target_db: f64,
) -> u8 {
    let bw = w.div_ceil(8);
    let full_bw = w / 8;
    let full_bh = h / 8;
    let n_full = full_bw * full_bh;
    if n_full == 0 {
        return 71;
    }
    const TARGET_SAMPLES: usize = 384;
    let step = (n_full / TARGET_SAMPLES).max(1);
    let mut lo = q_lo;
    let mut hi = q_hi;
    let mut est = q_hi;

    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let qt = if use_psycho {
            psycho_luma_qtable(mid)
        } else {
            luma_qtable(mid)
        };
        let (dc_recip, dc_corr, dc_step) = (qt.recip[0], qt.corr[0], i32::from(qt.raw[0]));

        let (mut sq_err, mut wsq_err, mut wmass_q4) = (0u64, 0u64, 0u64);
        let (mut sampled, mut idx) = (0usize, 0usize);
        while idx < n_full && sampled < TARGET_SAMPLES {
            let by_i = idx / full_bw;
            let bx_i = idx % full_bw;
            let b_idx = by_i * bw + bx_i;
            let cv = const_vals[b_idx];
            let blk = &fdct_blocks[b_idx];
            let b_sq = if cv >= 0 {
                let dc = ((i32::from(quantize_coeff(i32::from(blk[0]), dc_recip, dc_corr))
                    * dc_step
                    + 1028)
                    >> 3)
                    .clamp(0, 255) as u8;
                let d = (cv as u8).abs_diff(dc) as u64;
                64 * d * d
            } else {
                let mut deq = [0i32; 64];
                for k in 0..64 {
                    deq[k] = i32::from(quantize_coeff(i32::from(blk[k]), qt.recip[k], qt.corr[k]))
                        * i32::from(qt.raw[k]);
                }
                let mut rec_px = [0u8; 64];
                zune_idct_1block(&mut deq, &mut rec_px);
                let (bx, by) = (bx_i * 8, by_i * 8);
                let mut acc = 0u32;
                for r in 0..8 {
                    let src_row = &luma[(by + r) * w + bx..(by + r) * w + bx + 8];
                    let rec_row = &rec_px[r * 8..r * 8 + 8];
                    for c in 0..8 {
                        let d = src_row[c].abs_diff(rec_row[c]) as u32;
                        acc += d * d;
                    }
                }
                u64::from(acc)
            };
            sq_err += b_sq;
            if let Some(profs) = profiles {
                let wt = u64::from(profs[b_idx].weight_q4);
                wsq_err += b_sq * wt;
                wmass_q4 += 64 * wt;
            }
            sampled += 1;
            idx += step;
        }
        let psnr_ok = psnr_from_sq_sum(sq_err, sampled * 64) >= target_db;
        let edge_ok = if profiles.is_some() && wmass_q4 > 0 {
            psnr_from_sq_sum(wsq_err, wmass_q4 as usize) >= edge_target_db
        } else {
            true
        };
        if psnr_ok && edge_ok {
            est = mid;
            hi = mid.saturating_sub(1);
        } else {
            lo = mid + 1;
        }
    }
    est
}

fn strided_mass_q4(w: usize, h: usize, profiles: &[BlockProfile], row_step: usize) -> (usize, u64) {
    let bw = w.div_ceil(8);
    let bh = h.div_ceil(8);
    let mut px = 0usize;
    let mut mass = 0u64;
    for by_i in (0..bh).step_by(row_step.max(1)) {
        let valid_h = (h - by_i * 8).min(8);
        let row_base = by_i * bw;
        px += valid_h * w;
        for bx_i in 0..bw {
            let valid_w = (w - bx_i * 8).min(8) as u64;
            mass += (valid_h as u64) * valid_w * u64::from(profiles[row_base + bx_i].weight_q4);
        }
    }
    (px, mass)
}

fn max_wsq_q4_for_psnr(weight_mass_q4: u64, target_db: f64) -> u64 {
    if weight_mass_q4 == 0 {
        return 0;
    }
    let max_mse = (255.0 * 255.0) / 10.0f64.powf(target_db / 10.0);
    ((weight_mass_q4 as f64) * max_mse).ceil() as u64 + 1
}

#[inline]
fn jpeg_q_scale(q: u8) -> f64 {
    if q < 50 {
        5000.0 / f64::from(q.max(1))
    } else {
        (200.0 - 2.0 * f64::from(q)).max(1.0)
    }
}

#[inline]
fn scale_to_jpeg_q(s: f64) -> u8 {
    if s > 100.0 {
        (5000.0 / s).round().clamp(1.0, 49.0) as u8
    } else {
        ((200.0 - s) * 0.5).round().clamp(50.0, 100.0) as u8
    }
}

/// Edge/text-weighted psychovisual quality search tuned per `SmartCompressionProfile`.
/// Searches using fast 2×-strided exact IDCT even rows + log-MSE secant jump, then confirms
/// by evaluating ONLY the complementary odd rows and adding (100% exact full-page IDCT PSNR!).
pub(super) fn find_smart_psycho_luma_quality(
    luma: &[u8],
    w: usize,
    h: usize,
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    profiles: &[BlockProfile],
    p: SmartLumaProfileParams,
) -> Option<(u8, u64, u64)> {
    let count = luma.len();
    let (_, wmass) = strided_mass_q4(w, h, profiles, 1);
    let max_sq_target = max_sq_for_psnr(count, p.target_db);
    let max_wsq_target = max_wsq_q4_for_psnr(wmass, p.edge_target_db);
    let max_sq_floor = max_sq_for_psnr(count, p.hard_floor_db);

    let use_strided = h >= 256;
    let search_step = if use_strided { 2 } else { 1 };
    let (s_count, s_wmass) = if use_strided {
        strided_mass_q4(w, h, profiles, 2)
    } else {
        (count, wmass)
    };
    let s_max_sq = max_sq_for_psnr(s_count, p.target_db);
    let s_max_wsq = max_wsq_q4_for_psnr(s_wmass, p.edge_target_db);

    let eval_s = |q: u8, m_sq: u64, m_wsq: u64, start: usize, step: usize| -> (u64, u64) {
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
            start,
            step,
        )
    };
    let passes_s = |sq: u64, wsq: u64| sq <= s_max_sq && wsq <= s_max_wsq;
    let passes_exact = |sq: u64, wsq: u64| sq <= max_sq_target && wsq <= max_wsq_target;

    let q_est = estimate_psycho_q_from_fdct(
        luma,
        w,
        h,
        fdct_blocks,
        const_vals,
        profiles,
        p.q_min,
        p.target_db,
        p.edge_target_db,
    )
    .clamp(p.q_min, p.q_max);
    let (est_sq, est_wsq) = eval_s(q_est, s_max_sq, s_max_wsq, 0, search_step);

    let mut cand_q: Option<(u8, u64, u64)> = None;
    if passes_s(est_sq, est_wsq) {
        cand_q = Some((q_est, est_sq, est_wsq));
        let (mut lo, mut hi) = (p.q_min, q_est.saturating_sub(1));
        let ratio =
            (est_sq as f64 / s_max_sq.max(1) as f64).max(est_wsq as f64 / s_max_wsq.max(1) as f64);
        if ratio < 0.88 && hi > lo + 1 {
            let q_jump =
                scale_to_jpeg_q(jpeg_q_scale(q_est) / ratio.max(0.05).powf(0.55)).clamp(lo, hi);
            let (sq, wsq) = eval_s(q_jump, s_max_sq, s_max_wsq, 0, search_step);
            if passes_s(sq, wsq) {
                cand_q = Some((q_jump, sq, wsq));
                hi = q_jump.saturating_sub(1);
            } else {
                lo = q_jump + 1;
            }
        }
        // Step down 1–2 from `hi` FIRST: `q_est` (or `q_jump`) is typically within 0–2 points of
        // the exact minimum passing `q`, avoiding 5–6 wasted binary-search probes from `q_min`.
        for _ in 0..2 {
            if lo > hi {
                break;
            }
            let (sq, wsq) = eval_s(hi, s_max_sq, s_max_wsq, 0, search_step);
            if passes_s(sq, wsq) {
                cand_q = Some((hi, sq, wsq));
                hi = hi.saturating_sub(1);
            } else {
                lo = hi.saturating_add(1);
                break;
            }
        }
        while lo <= hi {
            let mid = lo + (hi - lo) / 2;
            let (sq, wsq) = eval_s(mid, s_max_sq, s_max_wsq, 0, search_step);
            if passes_s(sq, wsq) {
                cand_q = Some((mid, sq, wsq));
                hi = mid.saturating_sub(1);
            } else {
                lo = mid + 1;
            }
        }
    } else {
        let (mut lo, mut hi) = (q_est.saturating_add(1), p.q_max);
        for _ in 0..2 {
            if lo > hi {
                break;
            }
            let (sq, wsq) = eval_s(lo, s_max_sq, s_max_wsq, 0, search_step);
            if passes_s(sq, wsq) {
                cand_q = Some((lo, sq, wsq));
                hi = lo.saturating_sub(1);
                break;
            }
            lo = lo.saturating_add(1);
        }
        while lo <= hi {
            let mid = lo + (hi - lo) / 2;
            let (sq, wsq) = eval_s(mid, s_max_sq, s_max_wsq, 0, search_step);
            if passes_s(sq, wsq) {
                cand_q = Some((mid, sq, wsq));
                hi = mid.saturating_sub(1);
            } else {
                lo = mid + 1;
            }
        }
    }

    if let Some((mut q, ev_sq, ev_wsq)) = cand_q {
        if use_strided {
            let (odd_sq, odd_wsq) = eval_s(
                q,
                max_sq_target.saturating_sub(ev_sq),
                max_wsq_target.saturating_sub(ev_wsq),
                1,
                2,
            );
            let (mut ex_sq, ex_wsq) =
                (ev_sq.saturating_add(odd_sq), ev_wsq.saturating_add(odd_wsq));
            if passes_exact(ex_sq, ex_wsq) {
                let ratio = (ex_sq as f64 / max_sq_target.max(1) as f64)
                    .max(ex_wsq as f64 / max_wsq_target.max(1) as f64);
                if ratio < 0.94 && q > p.q_min {
                    let (sq_dn, wsq_dn) = eval_s(q - 1, max_sq_target, max_wsq_target, 0, 1);
                    if passes_exact(sq_dn, wsq_dn) {
                        (q, ex_sq) = (q - 1, sq_dn);
                    }
                }
                return Some((q, ex_sq, max_sq_target));
            }
            for step_q in (q.saturating_add(1))..=p.q_max {
                let (sq_up, wsq_up) = eval_s(step_q, max_sq_target, max_wsq_target, 0, 1);
                if passes_exact(sq_up, wsq_up) {
                    return Some((step_q, sq_up, max_sq_target));
                }
            }
        } else {
            return Some((q, ev_sq, max_sq_target));
        }
    }

    for q in [p.q_max.max(82), 88u8, 92, 96, 100] {
        let (sq, _) = eval_s(q, max_sq_floor, u64::MAX, 0, 1);
        if psnr_from_sq_sum(sq, count) >= p.hard_floor_db {
            return Some((q, sq, max_sq_floor));
        }
    }
    None
}
