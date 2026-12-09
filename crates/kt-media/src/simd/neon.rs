//! Explicit `aarch64` NEON SIMD kernels (100% bit-exact with `scalar.rs`).

#![cfg(target_arch = "aarch64")]

use super::scalar::{rgb_to_y_px, rgb_to_ycbcr_px};
use std::arch::aarch64::*;

/// 16-pixel-per-iteration NEON `rgb_to_luma`: `((77*r + 150*g + 29*b + 128) >> 8) as u8`.
pub(crate) fn rgb_to_luma_neon(rgb: &[u8], dst: &mut [u8]) {
    let n = dst.len().min(rgb.len() / 3);
    let mut i = 0usize;
    // SAFETY: NEON is mandatory on aarch64; bounds checked (`i + 16 <= n`).
    unsafe {
        let w_r = vdup_n_u8(77);
        let w_g = vdup_n_u8(150);
        let w_b = vdup_n_u8(29);
        while i + 16 <= n {
            let px = vld3q_u8(rgb.as_ptr().add(i * 3));
            let lo = vmlal_u8(
                vmlal_u8(vmull_u8(vget_low_u8(px.0), w_r), vget_low_u8(px.1), w_g),
                vget_low_u8(px.2),
                w_b,
            );
            let hi = vmlal_u8(
                vmlal_u8(vmull_u8(vget_high_u8(px.0), w_r), vget_high_u8(px.1), w_g),
                vget_high_u8(px.2),
                w_b,
            );
            let y_lo = vrshrn_n_u16::<8>(lo);
            let y_hi = vrshrn_n_u16::<8>(hi);
            vst1q_u8(dst.as_mut_ptr().add(i), vcombine_u8(y_lo, y_hi));
            i += 16;
        }
    }
    while i < n {
        let o = i * 3;
        dst[i] = ((77u16 * u16::from(rgb[o])
            + 150 * u16::from(rgb[o + 1])
            + 29 * u16::from(rgb[o + 2])
            + 128)
            >> 8) as u8;
        i += 1;
    }
}

#[inline(always)]
unsafe fn y_u16x8_exact(
    r: uint16x8_t,
    g: uint16x8_t,
    b: uint16x8_t,
    c_r: uint16x4_t,
    c_g: uint16x4_t,
    c_b: uint16x4_t,
    bias: uint32x4_t,
) -> uint8x8_t {
    unsafe {
        let lo = vaddq_u32(
            vmlal_u16(
                vmlal_u16(vmull_u16(vget_low_u16(r), c_r), vget_low_u16(g), c_g),
                vget_low_u16(b),
                c_b,
            ),
            bias,
        );
        let hi = vaddq_u32(
            vmlal_u16(
                vmlal_u16(vmull_u16(vget_high_u16(r), c_r), vget_high_u16(g), c_g),
                vget_high_u16(b),
                c_b,
            ),
            bias,
        );
        vmovn_u16(vcombine_u16(vshrn_n_u32::<16>(lo), vshrn_n_u32::<16>(hi)))
    }
}

#[inline(always)]
unsafe fn cbcr_u16x8_exact(r: uint16x8_t, g: uint16x8_t, b: uint16x8_t) -> (uint8x8_t, uint8x8_t) {
    unsafe {
        let bias = vdupq_n_u32((128u32 << 16) + 0x7FFF);
        let cb_r = vdup_n_u16(11059);
        let cb_g = vdup_n_u16(21709);
        let cr_g = vdup_n_u16(27439);
        let cr_b = vdup_n_u16(5329);

        let r_lo = vget_low_u16(r);
        let r_hi = vget_high_u16(r);
        let g_lo = vget_low_u16(g);
        let g_hi = vget_high_u16(g);
        let b_lo = vget_low_u16(b);
        let b_hi = vget_high_u16(b);

        let cb_pos_lo = vaddq_u32(vshll_n_u16::<15>(b_lo), bias);
        let cb_neg_lo = vmlal_u16(vmull_u16(r_lo, cb_r), g_lo, cb_g);
        let cb_lo = vshrn_n_u32::<16>(vsubq_u32(cb_pos_lo, cb_neg_lo));

        let cb_pos_hi = vaddq_u32(vshll_n_u16::<15>(b_hi), bias);
        let cb_neg_hi = vmlal_u16(vmull_u16(r_hi, cb_r), g_hi, cb_g);
        let cb_hi = vshrn_n_u32::<16>(vsubq_u32(cb_pos_hi, cb_neg_hi));

        let cr_pos_lo = vaddq_u32(vshll_n_u16::<15>(r_lo), bias);
        let cr_neg_lo = vmlal_u16(vmull_u16(g_lo, cr_g), b_lo, cr_b);
        let cr_lo = vshrn_n_u32::<16>(vsubq_u32(cr_pos_lo, cr_neg_lo));

        let cr_pos_hi = vaddq_u32(vshll_n_u16::<15>(r_hi), bias);
        let cr_neg_hi = vmlal_u16(vmull_u16(g_hi, cr_g), b_hi, cr_b);
        let cr_hi = vshrn_n_u32::<16>(vsubq_u32(cr_pos_hi, cr_neg_hi));

        (
            vmovn_u16(vcombine_u16(cb_lo, cb_hi)),
            vmovn_u16(vcombine_u16(cr_lo, cr_hi)),
        )
    }
}

/// Bit-exact NEON `rgb_to_y` matching `jpeg-encoder 0.7` (`19595/38470/7471 + 0x7FFF >> 16`).
pub(crate) fn rgb_to_y_row_neon(rgb: &[u8], y_out: &mut [u8]) {
    let n = y_out.len().min(rgb.len() / 3);
    let mut i = 0usize;
    unsafe {
        let c_r = vdup_n_u16(19595);
        let c_g = vdup_n_u16(38470);
        let c_b = vdup_n_u16(7471);
        let bias = vdupq_n_u32(0x7FFF);
        while i + 16 <= n {
            let px = vld3q_u8(rgb.as_ptr().add(i * 3));
            let y_lo = y_u16x8_exact(
                vmovl_u8(vget_low_u8(px.0)),
                vmovl_u8(vget_low_u8(px.1)),
                vmovl_u8(vget_low_u8(px.2)),
                c_r,
                c_g,
                c_b,
                bias,
            );
            let y_hi = y_u16x8_exact(
                vmovl_u8(vget_high_u8(px.0)),
                vmovl_u8(vget_high_u8(px.1)),
                vmovl_u8(vget_high_u8(px.2)),
                c_r,
                c_g,
                c_b,
                bias,
            );
            vst1q_u8(y_out.as_mut_ptr().add(i), vcombine_u8(y_lo, y_hi));
            i += 16;
        }
    }
    while i < n {
        let o = i * 3;
        y_out[i] = rgb_to_y_px(rgb[o], rgb[o + 1], rgb[o + 2]);
        i += 1;
    }
}

/// Bit-exact NEON 4:4:4 `rgb_to_ycbcr` (16 pixels per iteration).
pub(crate) fn rgb_to_ycbcr_444_neon(
    rgb: &[u8],
    y_out: &mut [u8],
    cb_out: &mut [u8],
    cr_out: &mut [u8],
) {
    let n = y_out
        .len()
        .min(cb_out.len())
        .min(cr_out.len())
        .min(rgb.len() / 3);
    let mut i = 0usize;
    unsafe {
        let c_r = vdup_n_u16(19595);
        let c_g = vdup_n_u16(38470);
        let c_b = vdup_n_u16(7471);
        let bias = vdupq_n_u32(0x7FFF);
        while i + 16 <= n {
            let px = vld3q_u8(rgb.as_ptr().add(i * 3));
            let r_lo = vmovl_u8(vget_low_u8(px.0));
            let g_lo = vmovl_u8(vget_low_u8(px.1));
            let b_lo = vmovl_u8(vget_low_u8(px.2));
            let r_hi = vmovl_u8(vget_high_u8(px.0));
            let g_hi = vmovl_u8(vget_high_u8(px.1));
            let b_hi = vmovl_u8(vget_high_u8(px.2));

            let y_lo = y_u16x8_exact(r_lo, g_lo, b_lo, c_r, c_g, c_b, bias);
            let y_hi = y_u16x8_exact(r_hi, g_hi, b_hi, c_r, c_g, c_b, bias);
            let (cb_lo, cr_lo) = cbcr_u16x8_exact(r_lo, g_lo, b_lo);
            let (cb_hi, cr_hi) = cbcr_u16x8_exact(r_hi, g_hi, b_hi);

            vst1q_u8(y_out.as_mut_ptr().add(i), vcombine_u8(y_lo, y_hi));
            vst1q_u8(cb_out.as_mut_ptr().add(i), vcombine_u8(cb_lo, cb_hi));
            vst1q_u8(cr_out.as_mut_ptr().add(i), vcombine_u8(cr_lo, cr_hi));
            i += 16;
        }
    }
    while i < n {
        let o = i * 3;
        let (y, cb, cr) = rgb_to_ycbcr_px(rgb[o], rgb[o + 1], rgb[o + 2]);
        y_out[i] = y;
        cb_out[i] = cb;
        cr_out[i] = cr;
        i += 1;
    }
}

/// Bit-exact NEON 4:2:0 even-row `rgb_to_ycbcr` (32 pixels -> 32 Y + 16 Cb + 16 Cr per iteration!).
pub(crate) fn rgb_to_ycbcr_420_even_neon(
    rgb: &[u8],
    y_out: &mut [u8],
    cb_out: &mut [u8],
    cr_out: &mut [u8],
) {
    let pairs = cb_out
        .len()
        .min(cr_out.len())
        .min(y_out.len() / 2)
        .min(rgb.len() / 6);
    let mut p = 0usize;
    unsafe {
        let c_r = vdup_n_u16(19595);
        let c_g = vdup_n_u16(38470);
        let c_b = vdup_n_u16(7471);
        let bias = vdupq_n_u32(0x7FFF);
        while p + 16 <= pairs {
            let px0 = vld3q_u8(rgb.as_ptr().add(p * 6));
            let px1 = vld3q_u8(rgb.as_ptr().add(p * 6 + 48));

            let y0_lo = y_u16x8_exact(
                vmovl_u8(vget_low_u8(px0.0)),
                vmovl_u8(vget_low_u8(px0.1)),
                vmovl_u8(vget_low_u8(px0.2)),
                c_r,
                c_g,
                c_b,
                bias,
            );
            let y0_hi = y_u16x8_exact(
                vmovl_u8(vget_high_u8(px0.0)),
                vmovl_u8(vget_high_u8(px0.1)),
                vmovl_u8(vget_high_u8(px0.2)),
                c_r,
                c_g,
                c_b,
                bias,
            );
            let y1_lo = y_u16x8_exact(
                vmovl_u8(vget_low_u8(px1.0)),
                vmovl_u8(vget_low_u8(px1.1)),
                vmovl_u8(vget_low_u8(px1.2)),
                c_r,
                c_g,
                c_b,
                bias,
            );
            let y1_hi = y_u16x8_exact(
                vmovl_u8(vget_high_u8(px1.0)),
                vmovl_u8(vget_high_u8(px1.1)),
                vmovl_u8(vget_high_u8(px1.2)),
                c_r,
                c_g,
                c_b,
                bias,
            );
            vst1q_u8(y_out.as_mut_ptr().add(p * 2), vcombine_u8(y0_lo, y0_hi));
            vst1q_u8(
                y_out.as_mut_ptr().add(p * 2 + 16),
                vcombine_u8(y1_lo, y1_hi),
            );

            // Extract even-indexed pixels (0, 2, 4, ..., 30) in 3 single-cycle NEON instructions.
            let er = vuzp1q_u8(px0.0, px1.0);
            let eg = vuzp1q_u8(px0.1, px1.1);
            let eb = vuzp1q_u8(px0.2, px1.2);
            let (cb_lo, cr_lo) = cbcr_u16x8_exact(
                vmovl_u8(vget_low_u8(er)),
                vmovl_u8(vget_low_u8(eg)),
                vmovl_u8(vget_low_u8(eb)),
            );
            let (cb_hi, cr_hi) = cbcr_u16x8_exact(
                vmovl_u8(vget_high_u8(er)),
                vmovl_u8(vget_high_u8(eg)),
                vmovl_u8(vget_high_u8(eb)),
            );
            vst1q_u8(cb_out.as_mut_ptr().add(p), vcombine_u8(cb_lo, cb_hi));
            vst1q_u8(cr_out.as_mut_ptr().add(p), vcombine_u8(cr_lo, cr_hi));
            p += 16;
        }
    }
    while p < pairs {
        let o = p * 6;
        let (y0, cb0, cr0) = rgb_to_ycbcr_px(rgb[o], rgb[o + 1], rgb[o + 2]);
        y_out[p * 2] = y0;
        cb_out[p] = cb0;
        cr_out[p] = cr0;
        y_out[p * 2 + 1] = rgb_to_y_px(rgb[o + 3], rgb[o + 4], rgb[o + 5]);
        p += 1;
    }
}

/// 16-pixel-per-iteration NEON Pass-1 stats for `is_bw_page_for_model`.
pub(crate) fn is_bw_pass1_neon(rgb: &[u8]) -> (u64, u64, u64, u8) {
    let n = rgb.len() / 3;
    let mut sum_r: u64 = 0;
    let mut sum_g: u64 = 0;
    let mut sum_b: u64 = 0;
    let mut max_c: u8;
    let mut i = 0usize;
    unsafe {
        let mut vmax_c = vdupq_n_u8(0);
        while i + 16 <= n {
            let chunk_end = (i + 4096).min(n & !15);
            let mut acc_r = vdupq_n_u32(0);
            let mut acc_g = vdupq_n_u32(0);
            let mut acc_b = vdupq_n_u32(0);
            while i + 16 <= chunk_end {
                let px = vld3q_u8(rgb.as_ptr().add(i * 3));
                acc_r = vpadalq_u16(acc_r, vpaddlq_u8(px.0));
                acc_g = vpadalq_u16(acc_g, vpaddlq_u8(px.1));
                acc_b = vpadalq_u16(acc_b, vpaddlq_u8(px.2));
                let hi = vmaxq_u8(vmaxq_u8(px.0, px.1), px.2);
                let lo = vminq_u8(vminq_u8(px.0, px.1), px.2);
                vmax_c = vmaxq_u8(vmax_c, vsubq_u8(hi, lo));
                i += 16;
            }
            sum_r += u64::from(vaddvq_u32(acc_r));
            sum_g += u64::from(vaddvq_u32(acc_g));
            sum_b += u64::from(vaddvq_u32(acc_b));
        }
        max_c = vmaxvq_u8(vmax_c);
    }
    while i < n {
        let o = i * 3;
        let (r, g, b) = (rgb[o], rgb[o + 1], rgb[o + 2]);
        sum_r += u64::from(r);
        sum_g += u64::from(g);
        sum_b += u64::from(b);
        max_c = max_c.max(r.max(g).max(b) - r.min(g).min(b));
        i += 1;
    }
    (sum_r, sum_g, sum_b, max_c)
}
