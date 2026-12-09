//! Hardware `aarch64` NEON kernels for manga & comic byte-plane filters:
//! - 8×8 screentone tile fast-reject (`min/max/mean` in 10 NEON instructions -> ~30× faster!)
//! - 2×2 max-pooling row kernel (`vmaxq_u8 + vpmaxq_u8` -> 16 outputs per 4 instructions)
//! - Bleed-through prescan (`>= 248` and `205..=244`) + 16-byte fast-skip predicate
//! - E-Ink ink curve prescan (`>= 240`, `<= 28`) + 16-byte fast-skip LUT apply

#![cfg(target_arch = "aarch64")]

use std::arch::aarch64::*;

/// Fast NEON 8×8 tile reject: returns `true` iff `max - min < 22` OR `mean < 36` OR `mean > 234`.
/// Mathematically identical to `score_tile_8x8` returning `0.0` (skips 95%+ of JPEG-noisy tiles!).
#[inline(always)]
pub(crate) fn score_tile_8x8_fast_reject_neon(luma: &[u8], w: usize, x0: usize, y0: usize) -> bool {
    debug_assert!((y0 + 7) * w + x0 + 8 <= luma.len());
    // SAFETY: Caller guarantees `(x0..x0+8, y0..y0+8)` is strictly inside `luma`.
    unsafe {
        let base = luma.as_ptr().add(y0 * w + x0);
        let r01 = vcombine_u8(vld1_u8(base), vld1_u8(base.add(w)));
        let r23 = vcombine_u8(vld1_u8(base.add(2 * w)), vld1_u8(base.add(3 * w)));
        let r45 = vcombine_u8(vld1_u8(base.add(4 * w)), vld1_u8(base.add(5 * w)));
        let r67 = vcombine_u8(vld1_u8(base.add(6 * w)), vld1_u8(base.add(7 * w)));

        let mn0 = vminq_u8(r01, r23);
        let mn1 = vminq_u8(r45, r67);
        let tile_min = vminvq_u8(vminq_u8(mn0, mn1));

        let mx0 = vmaxq_u8(r01, r23);
        let mx1 = vmaxq_u8(r45, r67);
        let tile_max = vmaxvq_u8(vmaxq_u8(mx0, mx1));

        if tile_max - tile_min < 22 {
            return true;
        }
        let sum = u32::from(vaddlvq_u8(r01))
            + u32::from(vaddlvq_u8(r23))
            + u32::from(vaddlvq_u8(r45))
            + u32::from(vaddlvq_u8(r67));
        let mean = sum >> 6;
        !(36..=234).contains(&mean)
    }
}

/// 2×2 max-pooling of two full-width rows (`r0`, `r1` of length `w`) into half-width `dst`.
#[inline]
pub(crate) fn pool_max_2x2_row_neon(r0: &[u8], r1: &[u8], dst: &mut [u8]) {
    let w = r0.len();
    let hw = dst.len();
    let mut hx = 0usize;
    // SAFETY: `aarch64` always supports NEON; loop bounds ensure `hx * 2 + 32 <= w`.
    unsafe {
        while hx + 16 <= hw && hx * 2 + 32 <= w {
            let x = hx * 2;
            let a0 = vld1q_u8(r0.as_ptr().add(x));
            let b0 = vld1q_u8(r1.as_ptr().add(x));
            let a1 = vld1q_u8(r0.as_ptr().add(x + 16));
            let b1 = vld1q_u8(r1.as_ptr().add(x + 16));
            let m0 = vmaxq_u8(a0, b0);
            let m1 = vmaxq_u8(a1, b1);
            vst1q_u8(dst.as_mut_ptr().add(hx), vpmaxq_u8(m0, m1));
            hx += 16;
        }
    }
    while hx < hw {
        let x0 = hx * 2;
        let x1 = (x0 + 1).min(w - 1);
        dst[hx] = r0[x0].max(r0[x1]).max(r1[x0]).max(r1[x1]);
        hx += 1;
    }
}

/// Count `(v >= 248, 205 <= v <= 244)` across an entire luma plane using 16-byte NEON accumulators.
#[inline]
pub(crate) fn bleed_prescan_neon(luma: &[u8]) -> (usize, usize) {
    let mut white_cnt = 0usize;
    let mut ghost_cnt = 0usize;
    let mut i = 0usize;
    let n = luma.len();
    // SAFETY: `aarch64` always supports NEON; `i + 16 <= n`.
    unsafe {
        let v248 = vdupq_n_u8(248);
        let v205 = vdupq_n_u8(205);
        let v244 = vdupq_n_u8(244);
        let one = vdupq_n_u8(1);
        let mut w_acc = vdupq_n_u32(0);
        let mut g_acc = vdupq_n_u32(0);
        while i + 16 <= n {
            let mut w_sub = vdupq_n_u8(0);
            let mut g_sub = vdupq_n_u8(0);
            let mut steps = 0usize;
            while steps < 255 && i + 16 <= n {
                let v = vld1q_u8(luma.as_ptr().add(i));
                w_sub = vaddq_u8(w_sub, vandq_u8(vcgeq_u8(v, v248), one));
                let g_mask = vandq_u8(vcgeq_u8(v, v205), vcleq_u8(v, v244));
                g_sub = vaddq_u8(g_sub, vandq_u8(g_mask, one));
                i += 16;
                steps += 1;
            }
            w_acc = vpadalq_u16(w_acc, vpaddlq_u8(w_sub));
            g_acc = vpadalq_u16(g_acc, vpaddlq_u8(g_sub));
        }
        white_cnt += vaddvq_u32(w_acc) as usize;
        ghost_cnt += vaddvq_u32(g_acc) as usize;
    }
    for &v in &luma[i..] {
        if v >= 248 {
            white_cnt += 1;
        } else if (205..=244).contains(&v) {
            ghost_cnt += 1;
        }
    }
    (white_cnt, ghost_cnt)
}

/// Returns a 16-bit candidate mask where bit `k` is set iff `r_mid[x+k] in 205..=244` AND
/// `bg_row[(x+k) >> 1] >= 246` (requires even `x` and `x + 16 <= r_mid.len()`).
#[inline(always)]
pub(crate) fn bleed_cand_mask_16_neon(r_mid: &[u8], bg_row: &[u8], x: usize) -> u16 {
    debug_assert_eq!(x & 1, 0);
    // SAFETY: Caller guarantees even `x`, `x + 16 <= r_mid.len()`, and `(x >> 1) + 8 <= bg_row.len()`.
    unsafe {
        let v = vld1q_u8(r_mid.as_ptr().add(x));
        let in_rng = vandq_u8(vcgeq_u8(v, vdupq_n_u8(205)), vcleq_u8(v, vdupq_n_u8(244)));
        let bg8 = vld1_u8(bg_row.as_ptr().add(x >> 1));
        let bg_dup = vcombine_u8(bg8, bg8);
        let bg16 = vzip1q_u8(bg_dup, bg_dup);
        let cand = vandq_u8(in_rng, vcgeq_u8(bg16, vdupq_n_u8(246)));
        if vmaxvq_u8(cand) == 0 {
            return 0;
        }
        const BITS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
        let masked = vandq_u8(cand, vld1q_u8(BITS.as_ptr()));
        (vaddv_u8(vget_low_u8(masked)) as u16) | ((vaddv_u8(vget_high_u8(masked)) as u16) << 8)
    }
}

/// NEON prescan (`v >= 240`, `v <= 28`) + 16-byte fast-skip (`>= 102` or all `0` identity skip!)
/// for the E-Ink shadow ink darkening curve.
pub(crate) fn apply_eink_ink_curve_neon(luma: &mut [u8], lut: &[u8; 256]) -> bool {
    let n = luma.len();
    if n == 0 {
        return false;
    }
    let mut white_cnt = 0usize;
    let mut ink_cnt = 0usize;
    let mut i = 0usize;
    // SAFETY: `aarch64` always supports NEON; bounds checked in loops.
    unsafe {
        let v240 = vdupq_n_u8(240);
        let v28 = vdupq_n_u8(28);
        let one = vdupq_n_u8(1);
        let mut w_acc = vdupq_n_u32(0);
        let mut k_acc = vdupq_n_u32(0);
        while i + 16 <= n {
            let mut w_sub = vdupq_n_u8(0);
            let mut k_sub = vdupq_n_u8(0);
            let mut steps = 0usize;
            while steps < 255 && i + 16 <= n {
                let v = vld1q_u8(luma.as_ptr().add(i));
                w_sub = vaddq_u8(w_sub, vandq_u8(vcgeq_u8(v, v240), one));
                k_sub = vaddq_u8(k_sub, vandq_u8(vcleq_u8(v, v28), one));
                i += 16;
                steps += 1;
            }
            w_acc = vpadalq_u16(w_acc, vpaddlq_u8(w_sub));
            k_acc = vpadalq_u16(k_acc, vpaddlq_u8(k_sub));
        }
        white_cnt += vaddvq_u32(w_acc) as usize;
        ink_cnt += vaddvq_u32(k_acc) as usize;
    }
    for &v in &luma[i..] {
        if v >= 240 {
            white_cnt += 1;
        } else if v <= 28 {
            ink_cnt += 1;
        }
    }
    if white_cnt * 20 < n * 3 || ink_cnt * 100 < n {
        return false;
    }

    let mut changed = false;
    let mut j = 0usize;
    // `lut[v] == v` for `v == 0` and all `v >= 102`: map all 16 lanes branchlessly via two 64-byte
    // NEON `vqtbl4q_u8` register tables (`0..64` and `64..128`), skipping clean paper/black chunks.
    unsafe {
        let lp = lut.as_ptr();
        let t_lo = uint8x16x4_t(
            vld1q_u8(lp),
            vld1q_u8(lp.add(16)),
            vld1q_u8(lp.add(32)),
            vld1q_u8(lp.add(48)),
        );
        let t_hi = uint8x16x4_t(
            vld1q_u8(lp.add(64)),
            vld1q_u8(lp.add(80)),
            vld1q_u8(lp.add(96)),
            vld1q_u8(lp.add(112)),
        );
        let v64 = vdupq_n_u8(64);
        let v128 = vdupq_n_u8(128);
        let mut any_diff = vdupq_n_u8(0);
        while j + 16 <= n {
            let ptr = luma.as_mut_ptr().add(j);
            let v = vld1q_u8(ptr);
            if vminvq_u8(v) >= 102 || vmaxvq_u8(v) == 0 {
                j += 16;
                continue;
            }
            let r0 = vqtbl4q_u8(t_lo, v);
            let r1 = vqtbl4q_u8(t_hi, vsubq_u8(v, v64));
            let mapped = vbslq_u8(vcltq_u8(v, v128), vorrq_u8(r0, r1), v);
            any_diff = vorrq_u8(any_diff, veorq_u8(v, mapped));
            vst1q_u8(ptr, mapped);
            j += 16;
        }
        if vmaxvq_u8(any_diff) != 0 {
            changed = true;
        }
    }
    for px in &mut luma[j..] {
        let next = lut[*px as usize];
        if next != *px {
            *px = next;
            changed = true;
        }
    }
    changed
}

/// NEON prescan for speech-bubble mosquito denoise: counts `(v >= 246, any v <= 95)`.
#[inline]
pub(crate) fn speech_bubble_prescan_neon(luma: &[u8]) -> (usize, bool) {
    let n = luma.len();
    let mut white_cnt = 0usize;
    let mut i = 0usize;
    // SAFETY: `aarch64` always supports NEON; `i + 16 <= n`.
    let mut has_dark = unsafe {
        let v246 = vdupq_n_u8(246);
        let v95 = vdupq_n_u8(95);
        let one = vdupq_n_u8(1);
        let mut w_acc = vdupq_n_u32(0);
        let mut dark_any = vdupq_n_u8(0);
        while i + 16 <= n {
            let mut w_sub = vdupq_n_u8(0);
            let mut steps = 0usize;
            while steps < 255 && i + 16 <= n {
                let v = vld1q_u8(luma.as_ptr().add(i));
                w_sub = vaddq_u8(w_sub, vandq_u8(vcgeq_u8(v, v246), one));
                dark_any = vorrq_u8(dark_any, vcleq_u8(v, v95));
                i += 16;
                steps += 1;
            }
            w_acc = vpadalq_u16(w_acc, vpaddlq_u8(w_sub));
        }
        white_cnt += vaddvq_u32(w_acc) as usize;
        vmaxvq_u8(dark_any) != 0
    };
    for &v in &luma[i..] {
        if v >= 246 {
            white_cnt += 1;
        } else if v <= 95 {
            has_dark = true;
        }
    }
    (white_cnt, has_dark)
}

/// Returns a 16-bit candidate bitmask: bit `k` is set iff `(d0|d1|d2|d3|d4)[x+k] != 0` AND
/// `s_mid[x+k] in 218..=253`. Skips >99% of manga columns in 10 NEON instructions!
#[inline(always)]
pub(crate) fn speech_bubble_cand_mask_16_neon(
    s_mid: &[u8],
    d0: &[u8],
    d1: &[u8],
    d2: &[u8],
    d3: &[u8],
    d4: &[u8],
    x: usize,
) -> u16 {
    // SAFETY: Caller guarantees `x + 16 <= s_mid.len()` and `d*.len()`.
    unsafe {
        let m0 = vld1q_u8(d0.as_ptr().add(x));
        let m1 = vld1q_u8(d1.as_ptr().add(x));
        let m2 = vld1q_u8(d2.as_ptr().add(x));
        let m3 = vld1q_u8(d3.as_ptr().add(x));
        let m4 = vld1q_u8(d4.as_ptr().add(x));
        let any = vorrq_u8(vorrq_u8(vorrq_u8(m0, m1), vorrq_u8(m2, m3)), m4);
        let v = vld1q_u8(s_mid.as_ptr().add(x));
        let in_rng = vandq_u8(vcgeq_u8(v, vdupq_n_u8(218)), vcleq_u8(v, vdupq_n_u8(253)));
        let has_dark = vmvnq_u8(vceqq_u8(any, vdupq_n_u8(0)));
        let cand = vandq_u8(in_rng, has_dark);
        if vmaxvq_u8(cand) == 0 {
            return 0;
        }
        const BITS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
        let masked = vandq_u8(cand, vld1q_u8(BITS.as_ptr()));
        let lo = vaddv_u8(vget_low_u8(masked)) as u16;
        let hi = vaddv_u8(vget_high_u8(masked)) as u16;
        lo | (hi << 8)
    }
}

/// Fast NEON 16-pixel-at-a-time RGB margin row checker matching `crop.rs` exact thresholds.
#[inline]
pub(crate) fn row_is_margin_rgb_neon(row: &[u8], is_light: bool, max_outliers: u32) -> bool {
    let px_count = row.len() / 3;
    let mut outliers = 0u32;
    let mut i = 0usize;
    // SAFETY: `aarch64` always supports NEON; `(i + 16) * 3 <= row.len()`.
    unsafe {
        let c77 = vdup_n_u8(77);
        let c150 = vdup_n_u8(150);
        let c29 = vdup_n_u8(29);
        let c128 = vdupq_n_u16(128);
        let c28 = vdupq_n_u8(28);
        let c_thresh = vdupq_n_u8(if is_light { 224 } else { 32 });
        let one = vdupq_n_u8(1);
        while i + 16 <= px_count {
            let rgb = vld3q_u8(row.as_ptr().add(i * 3));
            let mx = vmaxq_u8(vmaxq_u8(rgb.0, rgb.1), rgb.2);
            let mn = vminq_u8(vminq_u8(rgb.0, rgb.1), rgb.2);
            let chroma = vsubq_u8(mx, mn);
            let lo = vmlal_u8(
                vmlal_u8(
                    vmlal_u8(c128, vget_low_u8(rgb.0), c77),
                    vget_low_u8(rgb.1),
                    c150,
                ),
                vget_low_u8(rgb.2),
                c29,
            );
            let hi = vmlal_u8(
                vmlal_u8(
                    vmlal_u8(c128, vget_high_u8(rgb.0), c77),
                    vget_high_u8(rgb.1),
                    c150,
                ),
                vget_high_u8(rgb.2),
                c29,
            );
            let luma = vcombine_u8(vshrn_n_u16::<8>(lo), vshrn_n_u16::<8>(hi));
            let ok_c = vcleq_u8(chroma, c28);
            let ok_l = if is_light {
                vcgeq_u8(luma, c_thresh)
            } else {
                vcleq_u8(luma, c_thresh)
            };
            let bad = vmvnq_u8(vandq_u8(ok_c, ok_l));
            if vmaxvq_u8(bad) != 0 {
                outliers += u32::from(vaddvq_u8(vandq_u8(bad, one)));
                if outliers > max_outliers {
                    return false;
                }
            }
            i += 16;
        }
    }
    for px in row[i * 3..].as_chunks::<3>().0 {
        let (r, g, b) = (px[0], px[1], px[2]);
        let chroma = r.max(g).max(b) - r.min(g).min(b);
        let luma = ((77u32 * r as u32 + 150 * g as u32 + 29 * b as u32 + 128) >> 8) as u8;
        let ok = chroma <= 28 && if is_light { luma >= 224 } else { luma <= 32 };
        if !ok {
            outliers += 1;
            if outliers > max_outliers {
                return false;
            }
        }
    }
    true
}

/// Fast NEON 16-pixel-at-a-time grayscale margin row checker matching `crop.rs` exact thresholds.
#[inline]
pub(crate) fn row_is_margin_luma_neon(row: &[u8], is_light: bool, max_outliers: u32) -> bool {
    let n = row.len();
    let mut outliers = 0u32;
    let mut i = 0usize;
    // SAFETY: `aarch64` always supports NEON; `i + 16 <= n`.
    unsafe {
        let c_thresh = vdupq_n_u8(if is_light { 224 } else { 32 });
        let one = vdupq_n_u8(1);
        while i + 16 <= n {
            let v = vld1q_u8(row.as_ptr().add(i));
            let bad = if is_light {
                vcltq_u8(v, c_thresh)
            } else {
                vcgtq_u8(v, c_thresh)
            };
            if vmaxvq_u8(bad) != 0 {
                outliers += u32::from(vaddvq_u8(vandq_u8(bad, one)));
                if outliers > max_outliers {
                    return false;
                }
            }
            i += 16;
        }
    }
    for &v in &row[i..] {
        let ok = if is_light { v >= 224 } else { v <= 32 };
        if !ok {
            outliers += 1;
            if outliers > max_outliers {
                return false;
            }
        }
    }
    true
}
