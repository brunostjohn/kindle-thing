//! Explicit 4-wide `aarch64` NEON `float32x4_t` Oklab/Clarity enhancement & vertical box blur
//! kernels (~25× faster CPU fallback for `enhance_rgb_cpu` and `apply_clarity_luma`).

#![cfg(target_arch = "aarch64")]

use crate::filters::{
    clarity::{RgbEnhanceParams, enhance_pixel_oklab_scalar},
    icc::{linear_to_srgb_lut, linear_to_srgb_u8, srgb_u8_to_linear_lut},
    oklab::{KaleidoColorParams, oklab_to_linear_srgb_gamut_clipped},
};
use std::arch::aarch64::*;

#[inline(always)]
unsafe fn smoothstep_f32x4(
    edge0: float32x4_t,
    inv_span: float32x4_t,
    x: float32x4_t,
) -> float32x4_t {
    unsafe {
        let z = vdupq_n_f32(0.0);
        let one = vdupq_n_f32(1.0);
        let t = vminq_f32(vmaxq_f32(vmulq_f32(vsubq_f32(x, edge0), inv_span), z), one);
        let three = vdupq_n_f32(3.0);
        let two = vdupq_n_f32(2.0);
        vmulq_f32(vmulq_f32(t, t), vfmsq_f32(three, two, t))
    }
}

/// 4-wide Halley cube root matching `oklab::cbrt_fast` to `< 1e-7`.
#[inline(always)]
unsafe fn cbrt_fast_f32x4(x: float32x4_t) -> float32x4_t {
    unsafe {
        let tiny = vdupq_n_f32(1e-12);
        let zero = vdupq_n_f32(0.0);
        let two = vdupq_n_f32(2.0);
        let mask = vcgtq_f32(x, tiny);
        let xs = vbslq_f32(mask, x, vdupq_n_f32(1.0));

        // Magic bit-hack `bits / 3 + 0x2a51_7d3c` using exact `((bits as u64 * 0x5555_5556) >> 32)`
        let bits = vreinterpretq_u32_f32(xs);
        let mut arr = [0u32; 4];
        vst1q_u32(arr.as_mut_ptr(), bits);
        let seed_arr = [
            arr[0] / 3 + 0x2a51_7d3c,
            arr[1] / 3 + 0x2a51_7d3c,
            arr[2] / 3 + 0x2a51_7d3c,
            arr[3] / 3 + 0x2a51_7d3c,
        ];
        let mut y = vreinterpretq_f32_u32(vld1q_u32(seed_arr.as_ptr()));

        let two_x = vmulq_f32(two, xs);
        for _ in 0..2 {
            let y3 = vmulq_f32(vmulq_f32(y, y), y);
            let num = vaddq_f32(y3, two_x);
            let den = vfmaq_f32(xs, two, y3);
            y = vmulq_f32(y, vdivq_f32(num, den));
        }
        vbslq_f32(mask, y, zero)
    }
}

#[inline(always)]
unsafe fn oklab_to_linear_raw_f32x4(
    ok_l: float32x4_t,
    ok_a: float32x4_t,
    ok_b: float32x4_t,
) -> (float32x4_t, float32x4_t, float32x4_t) {
    unsafe {
        let l_ = vfmaq_f32(
            vfmaq_f32(ok_l, vdupq_n_f32(0.396_337_78), ok_a),
            vdupq_n_f32(0.215_803_76),
            ok_b,
        );
        let m_ = vfmsq_f32(
            vfmsq_f32(ok_l, vdupq_n_f32(0.105_561_35), ok_a),
            vdupq_n_f32(0.063_854_17),
            ok_b,
        );
        let s_ = vfmsq_f32(
            vfmsq_f32(ok_l, vdupq_n_f32(0.089_484_18), ok_a),
            vdupq_n_f32(1.291_485_5),
            ok_b,
        );
        let l = vmulq_f32(vmulq_f32(l_, l_), l_);
        let m = vmulq_f32(vmulq_f32(m_, m_), m_);
        let s = vmulq_f32(vmulq_f32(s_, s_), s_);
        let r = vfmaq_f32(
            vfmsq_f32(
                vmulq_f32(vdupq_n_f32(4.076_741_7), l),
                vdupq_n_f32(3.307_711_6),
                m,
            ),
            vdupq_n_f32(0.230_969_93),
            s,
        );
        let g = vfmsq_f32(
            vfmaq_f32(
                vmulq_f32(vdupq_n_f32(-1.268_438), l),
                vdupq_n_f32(2.609_757_4),
                m,
            ),
            vdupq_n_f32(0.341_319_4),
            s,
        );
        let b = vfmaq_f32(
            vfmsq_f32(
                vmulq_f32(vdupq_n_f32(-0.004_196_086), l),
                vdupq_n_f32(0.703_418_6),
                m,
            ),
            vdupq_n_f32(1.707_614_7),
            s,
        );
        (r, g, b)
    }
}

/// 4-wide NEON fused RGB enhancement for production `soft_proof == Off` rows (~25× faster CPU).
pub(crate) fn enhance_rgb_row_neon(
    row: &mut [u8],
    blur_row: Option<&[f32]>,
    params: RgbEnhanceParams,
    kaleido: Option<KaleidoColorParams>,
    has_paper: bool,
    gamma_lut: Option<&[u8; 256]>,
) {
    let w = row.len() / 3;
    let eotf = srgb_u8_to_linear_lut();
    let oetf = linear_to_srgb_lut();
    let has_kaleido = kaleido.is_some();
    let kp = kaleido.unwrap_or(KaleidoColorParams {
        vibrance_boost: 0.0,
        shadow_lift: 0.0,
        midtone_contrast: 0.0,
    });

    let mut x = 0usize;
    unsafe {
        let zero = vdupq_n_f32(0.0);
        let one = vdupq_n_f32(1.0);
        let half = vdupq_n_f32(0.5);
        let inv255 = vdupq_n_f32(1.0 / 255.0);
        let v_vib = vdupq_n_f32(kp.vibrance_boost);
        let v_slift = vdupq_n_f32(kp.shadow_lift);
        let v_mcon = vdupq_n_f32(kp.midtone_contrast);
        let v_cstr = vdupq_n_f32(params.clarity_strength);
        let v_pa = vdupq_n_f32(params.paper_cast.paper_a);
        let v_pb = vdupq_n_f32(params.paper_cast.paper_b);
        let v_pstr = vdupq_n_f32(params.paper_cast.strength);

        while x + 4 <= w {
            let o = x * 3;
            let (r0, g0, b0) = (row[o], row[o + 1], row[o + 2]);
            let (r1, g1, b1) = (row[o + 3], row[o + 4], row[o + 5]);
            let (r2, g2, b2) = (row[o + 6], row[o + 7], row[o + 8]);
            let (r3, g3, b3) = (row[o + 9], row[o + 10], row[o + 11]);

            let bw_all = ((r0 == 0 && g0 == 0 && b0 == 0) || (r0 == 255 && g0 == 255 && b0 == 255))
                && ((r1 == 0 && g1 == 0 && b1 == 0) || (r1 == 255 && g1 == 255 && b1 == 255))
                && ((r2 == 0 && g2 == 0 && b2 == 0) || (r2 == 255 && g2 == 255 && b2 == 255))
                && ((r3 == 0 && g3 == 0 && b3 == 0) || (r3 == 255 && g3 == 255 && b3 == 255));
            if bw_all {
                x += 4;
                continue;
            }

            let lr = vld1q_f32(
                [
                    eotf[r0 as usize],
                    eotf[r1 as usize],
                    eotf[r2 as usize],
                    eotf[r3 as usize],
                ]
                .as_ptr(),
            );
            let lg = vld1q_f32(
                [
                    eotf[g0 as usize],
                    eotf[g1 as usize],
                    eotf[g2 as usize],
                    eotf[g3 as usize],
                ]
                .as_ptr(),
            );
            let lb = vld1q_f32(
                [
                    eotf[b0 as usize],
                    eotf[b1 as usize],
                    eotf[b2 as usize],
                    eotf[b3 as usize],
                ]
                .as_ptr(),
            );

            // Linear sRGB -> LMS -> cbrt -> Oklab
            let l = vmaxq_f32(
                vfmaq_f32(
                    vfmaq_f32(
                        vmulq_f32(vdupq_n_f32(0.412_221_46), lr),
                        vdupq_n_f32(0.536_332_55),
                        lg,
                    ),
                    vdupq_n_f32(0.051_445_995),
                    lb,
                ),
                zero,
            );
            let m = vmaxq_f32(
                vfmaq_f32(
                    vfmaq_f32(
                        vmulq_f32(vdupq_n_f32(0.211_903_5), lr),
                        vdupq_n_f32(0.680_699_5),
                        lg,
                    ),
                    vdupq_n_f32(0.107_396_96),
                    lb,
                ),
                zero,
            );
            let s = vmaxq_f32(
                vfmaq_f32(
                    vfmaq_f32(
                        vmulq_f32(vdupq_n_f32(0.088_302_46), lr),
                        vdupq_n_f32(0.281_718_84),
                        lg,
                    ),
                    vdupq_n_f32(0.629_978_7),
                    lb,
                ),
                zero,
            );
            let l_ = cbrt_fast_f32x4(l);
            let m_ = cbrt_fast_f32x4(m);
            let s_ = cbrt_fast_f32x4(s);

            let mut ok_l = vfmsq_f32(
                vfmaq_f32(
                    vmulq_f32(vdupq_n_f32(0.210_454_26), l_),
                    vdupq_n_f32(0.793_617_8),
                    m_,
                ),
                vdupq_n_f32(0.004_072_047),
                s_,
            );
            let mut ok_a = vfmaq_f32(
                vfmsq_f32(
                    vmulq_f32(vdupq_n_f32(1.977_998_5), l_),
                    vdupq_n_f32(2.428_592_2),
                    m_,
                ),
                vdupq_n_f32(0.450_593_7),
                s_,
            );
            let mut ok_b = vfmsq_f32(
                vfmaq_f32(
                    vmulq_f32(vdupq_n_f32(0.025_904_037), l_),
                    vdupq_n_f32(0.782_771_77),
                    m_,
                ),
                vdupq_n_f32(0.808_675_77),
                s_,
            );

            if has_paper {
                let c = vsqrtq_f32(vfmaq_f32(vmulq_f32(ok_a, ok_a), ok_b, ok_b));
                let wp = vmulq_f32(
                    vmulq_f32(
                        smoothstep_f32x4(vdupq_n_f32(0.58), vdupq_n_f32(1.0 / 0.28), ok_l),
                        vsubq_f32(
                            one,
                            smoothstep_f32x4(vdupq_n_f32(0.11), vdupq_n_f32(1.0 / 0.11), c),
                        ),
                    ),
                    v_pstr,
                );
                let active = vcgtq_f32(wp, vdupq_n_f32(1e-4));
                let wp_eff = vbslq_f32(active, wp, zero);
                ok_a = vfmsq_f32(ok_a, v_pa, wp_eff);
                ok_b = vfmsq_f32(ok_b, v_pb, wp_eff);
                let l_boost = vmulq_f32(
                    vmulq_f32(vdupq_n_f32(0.04), wp_eff),
                    smoothstep_f32x4(vdupq_n_f32(0.76), vdupq_n_f32(1.0 / 0.16), ok_l),
                );
                ok_l = vminq_f32(vaddq_f32(ok_l, l_boost), one);
            }

            if let Some(brow) = blur_row {
                let rf = vld1q_f32(
                    [f32::from(r0), f32::from(r1), f32::from(r2), f32::from(r3)].as_ptr(),
                );
                let gf = vld1q_f32(
                    [f32::from(g0), f32::from(g1), f32::from(g2), f32::from(g3)].as_ptr(),
                );
                let bf = vld1q_f32(
                    [f32::from(b0), f32::from(b1), f32::from(b2), f32::from(b3)].as_ptr(),
                );
                let y = vmulq_f32(
                    vfmaq_f32(
                        vfmaq_f32(vmulq_f32(vdupq_n_f32(0.299), rf), vdupq_n_f32(0.587), gf),
                        vdupq_n_f32(0.114),
                        bf,
                    ),
                    inv255,
                );
                let yb = vld1q_f32(brow.as_ptr().add(x));
                let detail = vsubq_f32(y, yb);
                let halo = vsubq_f32(
                    one,
                    smoothstep_f32x4(
                        vdupq_n_f32(0.14),
                        vdupq_n_f32(1.0 / 0.20),
                        vabsq_f32(detail),
                    ),
                );
                let clamped = vminq_f32(vmaxq_f32(detail, vdupq_n_f32(-0.18)), vdupq_n_f32(0.18));
                let mid_w = vmulq_f32(vmulq_f32(vdupq_n_f32(4.0), y), vsubq_f32(one, y));
                let delta = vmulq_f32(vmulq_f32(v_cstr, clamped), vmulq_f32(halo, mid_w));
                ok_l = vminq_f32(
                    vmaxq_f32(vfmaq_f32(ok_l, vdupq_n_f32(0.85), delta), zero),
                    one,
                );
            }

            if has_kaleido {
                let c = vsqrtq_f32(vfmaq_f32(vmulq_f32(ok_a, ok_a), ok_b, ok_b));
                let ng = smoothstep_f32x4(vdupq_n_f32(0.022), vdupq_n_f32(1.0 / 0.033), c);
                let gt = vfmsq_f32(
                    one,
                    vdupq_n_f32(0.55),
                    smoothstep_f32x4(vdupq_n_f32(0.14), vdupq_n_f32(1.0 / 0.14), c),
                );
                let c_ok = vcgtq_f32(c, vdupq_n_f32(1e-5));
                let safe_c = vbslq_f32(c_ok, c, one);
                let inv_c = vdivq_f32(one, safe_c);
                let ca = vmulq_f32(ok_a, inv_c);
                let cb = vmulq_f32(ok_b, inv_c);

                let sd = vmaxq_f32(
                    vmulq_f32(
                        vaddq_f32(ca, cb),
                        vdupq_n_f32(std::f32::consts::FRAC_1_SQRT_2),
                    ),
                    zero,
                );
                let sd2 = vmulq_f32(sd, sd);
                let skin_f = vbslq_f32(
                    c_ok,
                    vfmsq_f32(one, vdupq_n_f32(0.42), vmulq_f32(sd2, sd2)),
                    one,
                );

                let gc = vmaxq_f32(vnegq_f32(ca), zero);
                let gy = vmaxq_f32(
                    vfmaq_f32(vmulq_f32(cb, vdupq_n_f32(0.94)), ca, vdupq_n_f32(0.34)),
                    zero,
                );
                let cfa_f = vbslq_f32(
                    c_ok,
                    vfmaq_f32(
                        vfmaq_f32(one, vdupq_n_f32(0.10), gc),
                        vdupq_n_f32(0.08),
                        vmulq_f32(gy, gy),
                    ),
                    one,
                );
                let scale = vfmaq_f32(
                    one,
                    vmulq_f32(v_vib, vmulq_f32(ng, gt)),
                    vmulq_f32(skin_f, cfa_f),
                );
                let sbell = vmulq_f32(
                    smoothstep_f32x4(vdupq_n_f32(0.10), vdupq_n_f32(1.0 / 0.24), ok_l),
                    vsubq_f32(
                        one,
                        smoothstep_f32x4(vdupq_n_f32(0.42), vdupq_n_f32(1.0 / 0.30), ok_l),
                    ),
                );
                let schr = smoothstep_f32x4(vdupq_n_f32(0.04), vdupq_n_f32(1.0 / 0.09), c);
                let lift = vmulq_f32(v_slift, vmulq_f32(sbell, schr));
                let scurve = vmulq_f32(
                    vmulq_f32(v_mcon, vsubq_f32(ok_l, half)),
                    vmulq_f32(vmulq_f32(ok_l, vsubq_f32(one, ok_l)), vdupq_n_f32(4.0)),
                );
                let nl = vminq_f32(
                    vmaxq_f32(vaddq_f32(ok_l, vaddq_f32(lift, scurve)), zero),
                    one,
                );
                let na = vmulq_f32(ok_a, scale);
                let nb = vmulq_f32(ok_b, scale);

                let not_gray = vld1q_u32(
                    [
                        u32::from(!(r0 == g0 && g0 == b0)).wrapping_neg(),
                        u32::from(!(r1 == g1 && g1 == b1)).wrapping_neg(),
                        u32::from(!(r2 == g2 && g2 == b2)).wrapping_neg(),
                        u32::from(!(r3 == g3 && g3 == b3)).wrapping_neg(),
                    ]
                    .as_ptr(),
                );
                ok_l = vbslq_f32(not_gray, nl, ok_l);
                ok_a = vbslq_f32(not_gray, na, ok_a);
                ok_b = vbslq_f32(not_gray, nb, ok_b);
            }

            // Oklab -> linear sRGB with branch-skipped 4-wide gamut clip
            let lc = vminq_f32(vmaxq_f32(ok_l, zero), one);
            let (mut or, mut og, mut ob) = oklab_to_linear_raw_f32x4(lc, ok_a, ok_b);
            let in_g = vandq_u32(
                vandq_u32(vcgeq_f32(or, zero), vcleq_f32(or, one)),
                vandq_u32(
                    vandq_u32(vcgeq_f32(og, zero), vcleq_f32(og, one)),
                    vandq_u32(vcgeq_f32(ob, zero), vcleq_f32(ob, one)),
                ),
            );
            if vminvq_u32(in_g) == 0 {
                // At least one of the 4 lanes exceeded sRGB gamut -> 10-step branchless 4-wide clip!
                let mut lo = zero;
                let mut hi = one;
                for _ in 0..10 {
                    let mid = vmulq_f32(half, vaddq_f32(lo, hi));
                    let (tr, tg, tb) =
                        oklab_to_linear_raw_f32x4(lc, vmulq_f32(ok_a, mid), vmulq_f32(ok_b, mid));
                    let ok = vandq_u32(
                        vandq_u32(vcgeq_f32(tr, zero), vcleq_f32(tr, one)),
                        vandq_u32(
                            vandq_u32(vcgeq_f32(tg, zero), vcleq_f32(tg, one)),
                            vandq_u32(vcgeq_f32(tb, zero), vcleq_f32(tb, one)),
                        ),
                    );
                    lo = vbslq_f32(ok, mid, lo);
                    hi = vbslq_f32(ok, hi, mid);
                }
                let (fr, fg, fb) =
                    oklab_to_linear_raw_f32x4(lc, vmulq_f32(ok_a, lo), vmulq_f32(ok_b, lo));
                or = vbslq_f32(in_g, or, vminq_f32(vmaxq_f32(fr, zero), one));
                og = vbslq_f32(in_g, og, vminq_f32(vmaxq_f32(fg, zero), one));
                ob = vbslq_f32(in_g, ob, vminq_f32(vmaxq_f32(fb, zero), one));
            }

            let mut or_a = [0.0f32; 4];
            let mut og_a = [0.0f32; 4];
            let mut ob_a = [0.0f32; 4];
            vst1q_f32(or_a.as_mut_ptr(), or);
            vst1q_f32(og_a.as_mut_ptr(), og);
            vst1q_f32(ob_a.as_mut_ptr(), ob);
            let orig_px = [[r0, g0, b0], [r1, g1, b1], [r2, g2, b2], [r3, g3, b3]];

            for lane in 0..4 {
                let [pr, pg, pb] = orig_px[lane];
                if (pr == 0 && pg == 0 && pb == 0) || (pr == 255 && pg == 255 && pb == 255) {
                    continue;
                }
                let mut rr = linear_to_srgb_u8(or_a[lane], oetf);
                let mut gg = linear_to_srgb_u8(og_a[lane], oetf);
                let mut bb = linear_to_srgb_u8(ob_a[lane], oetf);
                if let Some(glut) = gamma_lut {
                    rr = glut[rr as usize];
                    gg = glut[gg as usize];
                    bb = glut[bb as usize];
                }
                let idx = o + lane * 3;
                row[idx] = rr;
                row[idx + 1] = gg;
                row[idx + 2] = bb;
            }
            x += 4;
        }
    }

    // Scalar tail (< 4 pixels)
    while x < w {
        let o = x * 3;
        let (r0, g0, b0) = (row[o], row[o + 1], row[o + 2]);
        if !((r0 == 0 && g0 == 0 && b0 == 0) || (r0 == 255 && g0 == 255 && b0 == 255)) {
            let (ok_l, ok_a, ok_b) = enhance_pixel_oklab_scalar(
                r0,
                g0,
                b0,
                blur_row.map(|b| b[x]),
                params,
                kaleido,
                has_paper,
                eotf,
            );
            let (or, og, ob) = oklab_to_linear_srgb_gamut_clipped(ok_l, ok_a, ok_b);
            let mut rr = linear_to_srgb_u8(or, oetf);
            let mut gg = linear_to_srgb_u8(og, oetf);
            let mut bb = linear_to_srgb_u8(ob, oetf);
            if let Some(glut) = gamma_lut {
                rr = glut[rr as usize];
                gg = glut[gg as usize];
                bb = glut[bb as usize];
            }
            row[o] = rr;
            row[o + 1] = gg;
            row[o + 2] = bb;
        }
        x += 1;
    }
}
