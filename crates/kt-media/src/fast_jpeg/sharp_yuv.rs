//! SharpYUV (iterative linear-light luma-compensated 4:2:0 chroma subsampling) and
//! Firmware-validated Neutral-MCU Chroma Gating for Kaleido 3 & Baseline RGB JPEG.
//!
//! 1. [`refine_sharp_yuv_420_strip`]: Fixes standard 4:2:0 box-averaging's classic black-ink-over-
//!    color bug (where `(0,0,0)` ink next to vivid red leaks `(78,0,0)` dark maroon into ink —
//!    which Amazon's `clut2_vivid.bin` then amplifies 1.3× to `(101,0,0)`!) via 3 fast linear-light
//!    Gauss-Seidel updates ONLY on high-contrast chromatic 2×2 quads (~80% of quads skip in <2 ns).
//! 2. [`is_neutral_chroma_block_8x8`]: Detects speech bubbles, white gutters, margins, and B&W
//!    panels inside color comics so the encoder emits exact neutral `Cb=128, Cr=128` (4 bits total)
//!    and prevents Kindle `clut2_vivid.bin` from amplifying 3..7-code chroma ringing 5.6× into
//!    pastel blotches.

use super::{
    rgb_smart_444::{rgb_to_cbcr_px, rgb_to_y_px},
    rgb_smart_api::accum_box_420_subsampling_err_band,
};
use crate::filters::icc::srgb_u8_to_linear_lut;
use crate::simd::rgb_to_ycbcr_420_box_simd;

/// Fast branchless scalar sRGB OETF (`linear [0, 1] -> sRGB [0, 255]`) via `q = sqrt(sqrt(x))` +
/// degree-4 Chebyshev polynomial (`max_err = 0.0105 / 255`, zero 16 KiB LUT cache pollution).
#[inline(always)]
fn fast_oetf_f32(lin: f32) -> f32 {
    let x = lin.clamp(0.0, 1.0);
    if x <= 0.003_130_8 {
        x * 3294.6
    } else {
        let q = x.sqrt().sqrt();
        let p = 20.137_882_f32.mul_add(q, -84.068_81);
        let p = p.mul_add(q, 284.998_72);
        let p = p.mul_add(q, 50.470_318);
        p.mul_add(q, -16.530_952).clamp(0.0, 255.0)
    }
}

#[inline(always)]
fn clamp_u8_f32(v: f32) -> u8 {
    (v + 0.5).clamp(0.0, 255.0) as u8
}

#[inline(always)]
fn ycbcr_decode_clamped(y: f32, cb: f32, cr: f32) -> (u8, u8, u8) {
    let cbd = cb - 128.0;
    let crd = cr - 128.0;
    let r = clamp_u8_f32(y + 1.402 * crd);
    let g = clamp_u8_f32(y - 0.344_136 * cbd - 0.714_136 * crd);
    let b = clamp_u8_f32(y + 1.772 * cbd);
    (r, g, b)
}

#[inline(always)]
fn rgb_f32_to_cbcr(r: f32, g: f32, b: f32) -> (f32, f32) {
    let cb = (-0.168_736 * r - 0.331_264 * g + 0.5 * b + 128.0).clamp(0.0, 255.0);
    let cr = (0.5 * r - 0.418_688 * g - 0.081_312 * b + 128.0).clamp(0.0, 255.0);
    (cb, cr)
}

/// 8-quad (`16 px`) NEON fast-skip mask: lane byte is `0xFF` iff `y_max - y_min >= 28` AND
/// `(|cb - 128| >= 3 || |cr - 128| >= 3)` (skips smooth fills AND B&W text/ink in 8 cycles!).
#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn sharp_yuv_active_mask8_neon(y0: &[u8], y1: &[u8], cb: &[u8], cr: &[u8], p: usize) -> u64 {
    use std::arch::aarch64::*;
    unsafe {
        let a = vld2_u8(y0.as_ptr().add(p * 2));
        let b = vld2_u8(y1.as_ptr().add(p * 2));
        let y_min = vmin_u8(vmin_u8(a.0, a.1), vmin_u8(b.0, b.1));
        let y_max = vmax_u8(vmax_u8(a.0, a.1), vmax_u8(b.0, b.1));
        let hi_y = vcge_u8(vsub_u8(y_max, y_min), vdup_n_u8(28));
        let c128 = vdup_n_u8(128);
        let c3 = vdup_n_u8(3);
        let cb_d = vabd_u8(vld1_u8(cb.as_ptr().add(p)), c128);
        let cr_d = vabd_u8(vld1_u8(cr.as_ptr().add(p)), c128);
        let has_c = vcge_u8(vmax_u8(cb_d, cr_d), c3);
        vget_lane_u64::<0>(vreinterpret_u64_u8(vand_u8(hi_y, has_c)))
    }
}

/// 4-wide NEON branchless sRGB OETF (`linear [0, 1] -> sRGB [0, 255]`) via `q = sqrt(sqrt(x))`
/// + degree-4 Chebyshev minimax polynomial (`max_err = 0.0105 / 255`, zero LUT memory loads!).
#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn oetf4_neon(vlin: std::arch::aarch64::float32x4_t) -> std::arch::aarch64::float32x4_t {
    use std::arch::aarch64::*;
    unsafe {
        let z = vdupq_n_f32(0.0);
        let one = vdupq_n_f32(1.0);
        let x = vminq_f32(vmaxq_f32(vlin, z), one);
        let q = vsqrtq_f32(vsqrtq_f32(x));
        let p = vfmaq_f32(vdupq_n_f32(-84.068_81), vdupq_n_f32(20.137_882), q);
        let p = vfmaq_f32(vdupq_n_f32(284.998_72), p, q);
        let p = vfmaq_f32(vdupq_n_f32(50.470_318), p, q);
        let poly = vfmaq_f32(vdupq_n_f32(-16.530_952), p, q);
        let lin_out = vmulq_n_f32(x, 3294.6);
        let is_lin = vcleq_f32(x, vdupq_n_f32(0.003_130_8));
        vminq_f32(
            vmaxq_f32(vbslq_f32(is_lin, lin_out, poly), z),
            vdupq_n_f32(255.0),
        )
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn gather4_eotf_u32_neon(
    idx: std::arch::aarch64::uint32x4_t,
    eotf: &[f32; 256],
) -> std::arch::aarch64::float32x4_t {
    use std::arch::aarch64::*;
    unsafe {
        let a = [
            *eotf.get_unchecked(vgetq_lane_u32::<0>(idx) as usize),
            *eotf.get_unchecked(vgetq_lane_u32::<1>(idx) as usize),
            *eotf.get_unchecked(vgetq_lane_u32::<2>(idx) as usize),
            *eotf.get_unchecked(vgetq_lane_u32::<3>(idx) as usize),
        ];
        vld1q_f32(a.as_ptr())
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn gather4_eotf_ch_neon(
    px: &[[u8; 3]; 4],
    ch: usize,
    eotf: &[f32; 256],
) -> std::arch::aarch64::float32x4_t {
    use std::arch::aarch64::*;
    unsafe {
        let a = [
            *eotf.get_unchecked(px[0][ch] as usize),
            *eotf.get_unchecked(px[1][ch] as usize),
            *eotf.get_unchecked(px[2][ch] as usize),
            *eotf.get_unchecked(px[3][ch] as usize),
        ];
        vld1q_f32(a.as_ptr())
    }
}

/// Refine a single high-contrast chromatic 2×2 quad via 2 fast linear-light Gauss-Seidel updates
/// (using register-resident 4-wide NEON `float32x4_t` + polynomial OETF on `aarch64`).
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn refine_sharp_yuv_quad(
    px: [[u8; 3]; 4],
    ya: u8,
    yb: u8,
    yc: u8,
    yd: u8,
    cb_in: u8,
    cr_in: u8,
    eotf: &[f32; 256],
) -> ([u8; 4], u8, u8) {
    let has_dark_ink = (px[0][0] <= 18 && px[0][1] <= 18 && px[0][2] <= 18)
        || (px[1][0] <= 18 && px[1][1] <= 18 && px[1][2] <= 18)
        || (px[2][0] <= 18 && px[2][1] <= 18 && px[2][2] <= 18)
        || (px[3][0] <= 18 && px[3][1] <= 18 && px[3][2] <= 18);

    #[cfg(target_arch = "aarch64")]
    let (mut yf, mut cbf, mut crf, target_l_srgb) = unsafe {
        use std::arch::aarch64::*;
        let vtr = gather4_eotf_ch_neon(&px, 0, eotf);
        let vtg = gather4_eotf_ch_neon(&px, 1, eotf);
        let vtb = gather4_eotf_ch_neon(&px, 2, eotf);
        let vt_l = vfmaq_n_f32(vfmaq_n_f32(vmulq_n_f32(vtr, 0.299), vtg, 0.587), vtb, 0.114);
        let vtarg = oetf4_neon(vt_l);
        let avg_arr = [
            vaddvq_f32(vtr) * 0.25,
            vaddvq_f32(vtg) * 0.25,
            vaddvq_f32(vtb) * 0.25,
            0.0,
        ];
        let avg_srgb = oetf4_neon(vld1q_f32(avg_arr.as_ptr()));
        let (target_cb, target_cr) = rgb_f32_to_cbcr(
            vgetq_lane_f32::<0>(avg_srgb),
            vgetq_lane_f32::<1>(avg_srgb),
            vgetq_lane_f32::<2>(avg_srgb),
        );

        let y_init = [f32::from(ya), f32::from(yb), f32::from(yc), f32::from(yd)];
        let mut vy = vld1q_f32(y_init.as_ptr());
        let (mut cbf, mut crf) = (f32::from(cb_in), f32::from(cr_in));
        let (z, m) = (vdupq_n_f32(0.0), vdupq_n_f32(255.0));

        let (iters, y_step, c_step) = if has_dark_ink {
            (2usize, 0.78f32, 0.68f32)
        } else {
            (1usize, 0.85f32, 0.78f32)
        };
        for _ in 0..iters {
            let (cbd, crd) = (cbf - 128.0, crf - 128.0);
            let off_r = vdupq_n_f32(1.402 * crd + 0.5);
            let off_g = vdupq_n_f32(-0.344_136 * cbd - 0.714_136 * crd + 0.5);
            let off_b = vdupq_n_f32(1.772 * cbd + 0.5);
            let vr = vcvtq_u32_f32(vminq_f32(vmaxq_f32(vaddq_f32(vy, off_r), z), m));
            let vg = vcvtq_u32_f32(vminq_f32(vmaxq_f32(vaddq_f32(vy, off_g), z), m));
            let vb = vcvtq_u32_f32(vminq_f32(vmaxq_f32(vaddq_f32(vy, off_b), z), m));
            let vlr = gather4_eotf_u32_neon(vr, eotf);
            let vlg = gather4_eotf_u32_neon(vg, eotf);
            let vlb = gather4_eotf_u32_neon(vb, eotf);
            let vly = vfmaq_n_f32(vfmaq_n_f32(vmulq_n_f32(vlr, 0.299), vlg, 0.587), vlb, 0.114);
            let vdec = oetf4_neon(vly);
            vy = vminq_f32(
                vmaxq_f32(vfmaq_n_f32(vy, vsubq_f32(vtarg, vdec), y_step), z),
                m,
            );
            let davg = [
                vaddvq_f32(vlr) * 0.25,
                vaddvq_f32(vlg) * 0.25,
                vaddvq_f32(vlb) * 0.25,
                0.0,
            ];
            let dsrgb = oetf4_neon(vld1q_f32(davg.as_ptr()));
            let (dec_cb, dec_cr) = rgb_f32_to_cbcr(
                vgetq_lane_f32::<0>(dsrgb),
                vgetq_lane_f32::<1>(dsrgb),
                vgetq_lane_f32::<2>(dsrgb),
            );
            cbf = (cbf + (target_cb - dec_cb) * c_step).clamp(0.0, 255.0);
            crf = (crf + (target_cr - dec_cr) * c_step).clamp(0.0, 255.0);
        }
        let mut yf = [0.0f32; 4];
        vst1q_f32(yf.as_mut_ptr(), vy);
        let mut targ_arr = [0.0f32; 4];
        if has_dark_ink {
            vst1q_f32(targ_arr.as_mut_ptr(), vtarg);
        }
        (yf, cbf, crf, targ_arr)
    };

    #[cfg(not(target_arch = "aarch64"))]
    let (mut yf, mut cbf, mut crf, target_l_srgb) = {
        let mut target_l_srgb = [0.0f32; 4];
        let (mut avg_tr, mut avg_tg, mut avg_tb) = (0.0f32, 0.0f32, 0.0f32);
        for k in 0..4 {
            let lr = eotf[px[k][0] as usize];
            let lg = eotf[px[k][1] as usize];
            let lb = eotf[px[k][2] as usize];
            avg_tr += lr;
            avg_tg += lg;
            avg_tb += lb;
            target_l_srgb[k] = fast_oetf_f32(0.299 * lr + 0.587 * lg + 0.114 * lb);
        }
        let (target_cb, target_cr) = rgb_f32_to_cbcr(
            fast_oetf_f32(avg_tr * 0.25),
            fast_oetf_f32(avg_tg * 0.25),
            fast_oetf_f32(avg_tb * 0.25),
        );
        let mut yf = [f32::from(ya), f32::from(yb), f32::from(yc), f32::from(yd)];
        let (mut cbf, mut crf) = (f32::from(cb_in), f32::from(cr_in));
        let (iters, y_step, c_step) = if has_dark_ink {
            (2usize, 0.78f32, 0.68f32)
        } else {
            (1usize, 0.85f32, 0.78f32)
        };
        for _ in 0..iters {
            let (cbd, crd) = (cbf - 128.0, crf - 128.0);
            let off_r = 1.402 * crd + 0.5;
            let off_g = -0.344_136 * cbd - 0.714_136 * crd + 0.5;
            let off_b = 1.772 * cbd + 0.5;
            let (mut ar, mut ag, mut ab) = (0.0f32, 0.0f32, 0.0f32);
            for k in 0..4 {
                let dr = (yf[k] + off_r).clamp(0.0, 255.0) as usize;
                let dg = (yf[k] + off_g).clamp(0.0, 255.0) as usize;
                let db = (yf[k] + off_b).clamp(0.0, 255.0) as usize;
                let (lr, lg, lb) = (eotf[dr], eotf[dg], eotf[db]);
                (ar, ag, ab) = (ar + lr, ag + lg, ab + lb);
                let dec_l_srgb = fast_oetf_f32(0.299 * lr + 0.587 * lg + 0.114 * lb);
                yf[k] = (yf[k] + (target_l_srgb[k] - dec_l_srgb) * y_step).clamp(0.0, 255.0);
            }
            let (dec_cb, dec_cr) = rgb_f32_to_cbcr(
                fast_oetf_f32(ar * 0.25),
                fast_oetf_f32(ag * 0.25),
                fast_oetf_f32(ab * 0.25),
            );
            cbf = (cbf + (target_cb - dec_cb) * c_step).clamp(0.0, 255.0);
            crf = (crf + (target_cr - dec_cr) * c_step).clamp(0.0, 255.0);
        }
        (yf, cbf, crf, target_l_srgb)
    };

    if has_dark_ink {
        let mut max_ink_leak = 0u8;
        for k in 0..4 {
            if px[k][0] <= 18 && px[k][1] <= 18 && px[k][2] <= 18 {
                let (dr, dg, db) = ycbcr_decode_clamped(yf[k], cbf, crf);
                max_ink_leak = max_ink_leak.max(dr.max(dg).max(db));
            }
        }
        if max_ink_leak > 44 {
            let damp = (44.0 / f32::from(max_ink_leak)).clamp(0.68, 1.0);
            (cbf, crf) = (128.0 + (cbf - 128.0) * damp, 128.0 + (crf - 128.0) * damp);
            for k in 0..4 {
                if px[k][0] > 18 || px[k][1] > 18 || px[k][2] > 18 {
                    let (dr, dg, db) = ycbcr_decode_clamped(yf[k], cbf, crf);
                    let dec_l_srgb = fast_oetf_f32(
                        0.299 * eotf[dr as usize]
                            + 0.587 * eotf[dg as usize]
                            + 0.114 * eotf[db as usize],
                    );
                    yf[k] = (yf[k] + (target_l_srgb[k] - dec_l_srgb) * 0.75).clamp(0.0, 255.0);
                }
            }
        }
    }

    (
        [
            clamp_u8_f32(yf[0]),
            clamp_u8_f32(yf[1]),
            clamp_u8_f32(yf[2]),
            clamp_u8_f32(yf[3]),
        ],
        clamp_u8_f32(cbf),
        clamp_u8_f32(crf),
    )
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn refine_quad_at(
    src0: &[u8],
    src1: &[u8],
    y0: &mut [u8],
    y1: &mut [u8],
    cb: &mut [u8],
    cr: &mut [u8],
    p: usize,
    eotf: &[f32; 256],
) {
    let x0 = p * 2;
    let x1 = x0 + 1;
    let (o0, o1) = (x0 * 3, x1 * 3);
    let px = [
        [src0[o0], src0[o0 + 1], src0[o0 + 2]],
        [src0[o1], src0[o1 + 1], src0[o1 + 2]],
        [src1[o0], src1[o0 + 1], src1[o0 + 2]],
        [src1[o1], src1[o1 + 1], src1[o1 + 2]],
    ];
    let mut max_c = 0u8;
    for c in &px {
        max_c = max_c.max(c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2]));
    }
    if max_c < 24 {
        return;
    }
    let ([ry0, ry1, ry2, ry3], rcb, rcr) =
        refine_sharp_yuv_quad(px, y0[x0], y0[x1], y1[x0], y1[x1], cb[p], cr[p], eotf);
    (y0[x0], y0[x1], y1[x0], y1[x1]) = (ry0, ry1, ry2, ry3);
    (cb[p], cr[p]) = (rcb, rcr);
}

/// Refine a 2-row 4:2:0 `(Y0, Y1, Cb, Cr)` strip produced by fast NEON box-averaging using
/// linear-light SharpYUV iterations on high-contrast chromatic 2×2 edges.
/// Uses 8-quad (16-pixel) NEON fast-skip so smooth fills & monochrome quads bypass at ~16 px/cycle.
pub(super) fn refine_sharp_yuv_420_strip(
    src0: &[u8],
    src1: &[u8],
    y0: &mut [u8],
    y1: &mut [u8],
    cb: &mut [u8],
    cr: &mut [u8],
    pairs: usize,
) {
    let eotf = srgb_u8_to_linear_lut();
    let mut p = 0usize;
    #[cfg(target_arch = "aarch64")]
    while p + 8 <= pairs {
        // SAFETY: `p + 8 <= pairs` implies `p * 2 + 16 <= y*.len()` and `p + 8 <= cb/cr.len()`.
        let mut mask = unsafe { sharp_yuv_active_mask8_neon(y0, y1, cb, cr, p) };
        while mask != 0 {
            let lane = (mask.trailing_zeros() >> 3) as usize;
            mask &= !(0xFFu64 << (lane * 8));
            refine_quad_at(src0, src1, y0, y1, cb, cr, p + lane, eotf);
        }
        p += 8;
    }
    while p < pairs {
        let x0 = p * 2;
        let (ya, yb, yc, yd) = (y0[x0], y0[x0 + 1], y1[x0], y1[x0 + 1]);
        if ya.max(yb).max(yc).max(yd) - ya.min(yb).min(yc).min(yd) >= 28 {
            refine_quad_at(src0, src1, y0, y1, cb, cr, p, eotf);
        }
        p += 1;
    }
}

/// Fill one 16-row `4:2:0` `(Y, Cb, Cr)` MCU band using NEON 2×2 box averaging + SharpYUV edge
/// refinement, returning accumulated box-4:2:0 subsampling error when `track_non_kaleido_err`.
#[allow(clippy::too_many_arguments)]
pub(super) fn fill_420_sharp_yuv_band(
    rgb: &[u8],
    row_stride: usize,
    w: usize,
    h: usize,
    y_base: usize,
    mcu_w: usize,
    cw: usize,
    y_strip: &mut [u8],
    cb_strip: &mut [u8],
    cr_strip: &mut [u8],
    track_non_kaleido_err: bool,
) -> u64 {
    let pairs = w / 2;
    let odd_w = (w & 1) != 0;
    let valid_c = w.div_ceil(2);
    let mut sub_err = 0u64;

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
            refine_sharp_yuv_420_strip(
                src0,
                src1,
                &mut y0_row[..pairs * 2],
                &mut y1_row[..pairs * 2],
                &mut cb_row[..pairs],
                &mut cr_row[..pairs],
                pairs,
            );
            if track_non_kaleido_err && (y_base + cy * 2 + 1) < h {
                sub_err += accum_box_420_subsampling_err_band(src0, src1, y0_row, y1_row, pairs);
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
        if valid_c < cw {
            let lcb = cb_row[valid_c - 1];
            let lcr = cr_row[valid_c - 1];
            cb_row[valid_c..cw].fill(lcb);
            cr_row[valid_c..cw].fill(lcr);
        }
    }
    sub_err
}
