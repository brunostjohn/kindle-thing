//! Hardware `aarch64` NEON kernels for next-gen comic compression:
//! - PNG `Average` (`filter=3`) row filter (`vhaddq_u8`, 16 bytes/iter)
//! - Custom-threshold 2-bit `PLTE` row quantizer & packer (16 px -> 4 bytes/iter)
//! - 2×2 box-averaged 4:2:0 RGB -> (Y0, Y1, Cb, Cr) converter (32×2 px/iter)
//! - 8×8 luma spatial activity & bimodal text-edge classifier (`vabd_u8` / `vminv_u8` / `vmaxv_u8`)

#![cfg(target_arch = "aarch64")]

use super::{
    compress::{
        luma_block_activity_8x8_scalar, png_filter_avg_row_scalar, quantize_2bit_thresh_row_scalar,
        rgb_to_ycbcr_420_box_scalar,
    },
    scalar::{rgb_to_y_px, rgb_to_ycbcr_px},
};
use std::arch::aarch64::*;

/// Bit-exact 16-byte/iter NEON PNG `Average` (`filter=3`) row filter + signed-byte SAD score.
pub(crate) fn png_filter_avg_row_neon(cur: &[u8], prev: &[u8], out_avg: &mut [u8]) -> u64 {
    let n = cur.len();
    if n < 32 {
        return png_filter_avg_row_scalar(cur, prev, out_avg);
    }
    let d0 = cur[0].wrapping_sub(prev[0] >> 1);
    out_avg[0] = d0;
    let mut score = u64::from((d0 as i8).unsigned_abs());
    let mut x = 1usize;
    // SAFETY: NEON is mandatory on aarch64; bounds checked (`x >= 1 && x + 16 <= n`).
    unsafe {
        let zero = vdupq_n_u8(0);
        let mut acc = vdupq_n_u32(0);
        while x + 16 <= n {
            let vc = vld1q_u8(cur.as_ptr().add(x));
            let va = vld1q_u8(cur.as_ptr().add(x - 1));
            let vb = vld1q_u8(prev.as_ptr().add(x));
            // `vhaddq_u8` computes exact `floor((a + b) / 2)` for all 16 lanes in 1 cycle.
            let pred = vhaddq_u8(va, vb);
            let vd = vsubq_u8(vc, pred);
            vst1q_u8(out_avg.as_mut_ptr().add(x), vd);
            let abs_d = vminq_u8(vd, vsubq_u8(zero, vd));
            acc = vpadalq_u16(acc, vpaddlq_u8(abs_d));
            x += 16;
        }
        score += u64::from(vaddvq_u32(acc));
    }
    let mut left = cur[x - 1];
    while x < n {
        let pred = ((u16::from(left) + u16::from(prev[x])) >> 1) as u8;
        let d = cur[x].wrapping_sub(pred);
        out_avg[x] = d;
        score += u64::from((d as i8).unsigned_abs());
        left = cur[x];
        x += 1;
    }
    score
}

/// Bit-exact 16-px/iter NEON 2-bit custom-threshold packer (`16 u8 -> 4 MSB-first packed bytes`).
pub(crate) fn quantize_2bit_thresh_row_neon(
    row: &[u8],
    thresholds: [u8; 3],
    dst_packed: &mut [u8],
) {
    let w = row.len();
    if w < 16 {
        quantize_2bit_thresh_row_scalar(row, thresholds, dst_packed);
        return;
    }
    let mut x = 0usize;
    // SAFETY: NEON is mandatory on aarch64; bounds checked (`x + 16 <= w`).
    unsafe {
        let t0 = vdupq_n_u8(thresholds[0]);
        let t1 = vdupq_n_u8(thresholds[1]);
        let t2 = vdupq_n_u8(thresholds[2]);
        let one = vdupq_n_u8(1);
        while x + 16 <= w {
            let v = vld1q_u8(row.as_ptr().add(x));
            let m1 = vandq_u8(vcgeq_u8(v, t0), one);
            let m2 = vandq_u8(vcgeq_u8(v, t1), one);
            let m3 = vandq_u8(vcgeq_u8(v, t2), one);
            let q = vaddq_u8(vaddq_u8(m1, m2), m3);
            let even = vuzp1q_u8(q, q);
            let odd = vuzp2q_u8(q, q);
            let pair = vorrq_u8(vshlq_n_u8::<2>(even), odd);
            let q_hi = vuzp1q_u8(pair, pair);
            let q_lo = vuzp2q_u8(pair, pair);
            let packed = vorrq_u8(vshlq_n_u8::<4>(q_hi), q_lo);
            let word = vgetq_lane_u32::<0>(vreinterpretq_u32_u8(packed));
            dst_packed[x >> 2..(x >> 2) + 4].copy_from_slice(&word.to_ne_bytes());
            x += 16;
        }
    }
    let tail_byte = x >> 2;
    let total_bytes = w.div_ceil(4);
    if tail_byte < total_bytes {
        dst_packed[tail_byte..total_bytes].fill(0);
    }
    while x < w {
        let v = row[x];
        let q = u8::from(v >= thresholds[0])
            + u8::from(v >= thresholds[1])
            + u8::from(v >= thresholds[2]);
        dst_packed[x >> 2] |= q << (6 - ((x & 3) * 2));
        x += 1;
    }
}

#[inline(always)]
unsafe fn y_u16x8_box(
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
unsafe fn cbcr_u16x8_box(r: uint16x8_t, g: uint16x8_t, b: uint16x8_t) -> (uint8x8_t, uint8x8_t) {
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

        let cb_lo = vshrn_n_u32::<16>(vsubq_u32(
            vaddq_u32(vshll_n_u16::<15>(b_lo), bias),
            vmlal_u16(vmull_u16(r_lo, cb_r), g_lo, cb_g),
        ));
        let cb_hi = vshrn_n_u32::<16>(vsubq_u32(
            vaddq_u32(vshll_n_u16::<15>(b_hi), bias),
            vmlal_u16(vmull_u16(r_hi, cb_r), g_hi, cb_g),
        ));
        let cr_lo = vshrn_n_u32::<16>(vsubq_u32(
            vaddq_u32(vshll_n_u16::<15>(r_lo), bias),
            vmlal_u16(vmull_u16(g_lo, cr_g), b_lo, cr_b),
        ));
        let cr_hi = vshrn_n_u32::<16>(vsubq_u32(
            vaddq_u32(vshll_n_u16::<15>(r_hi), bias),
            vmlal_u16(vmull_u16(g_hi, cr_g), b_hi, cr_b),
        ));

        (
            vmovn_u16(vcombine_u16(cb_lo, cb_hi)),
            vmovn_u16(vcombine_u16(cr_lo, cr_hi)),
        )
    }
}

/// Bit-exact 16×2-pixel/iter NEON 2×2 box-averaged 4:2:0 RGB -> (Y0, Y1, half-res Cb, half-res Cr).
pub(crate) fn rgb_to_ycbcr_420_box_neon(
    rgb0: &[u8],
    rgb1: &[u8],
    y0: &mut [u8],
    y1: &mut [u8],
    cb_out: &mut [u8],
    cr_out: &mut [u8],
) {
    let pairs = cb_out
        .len()
        .min(cr_out.len())
        .min(y0.len() / 2)
        .min(y1.len() / 2)
        .min(rgb0.len() / 6)
        .min(rgb1.len() / 6);
    if pairs < 8 {
        rgb_to_ycbcr_420_box_scalar(rgb0, rgb1, y0, y1, cb_out, cr_out);
        return;
    }
    let mut p = 0usize;
    // SAFETY: NEON is mandatory on aarch64; bounds checked (`p + 8 <= pairs`, 16 px = 48 RGB bytes).
    unsafe {
        let c_r = vdup_n_u16(19595);
        let c_g = vdup_n_u16(38470);
        let c_b = vdup_n_u16(7471);
        let bias = vdupq_n_u32(0x7FFF);
        let two = vdupq_n_u16(2);
        while p + 8 <= pairs {
            let o = p * 6;
            let a = vld3q_u8(rgb0.as_ptr().add(o));
            let b = vld3q_u8(rgb1.as_ptr().add(o));

            let ya_lo = y_u16x8_box(
                vmovl_u8(vget_low_u8(a.0)),
                vmovl_u8(vget_low_u8(a.1)),
                vmovl_u8(vget_low_u8(a.2)),
                c_r,
                c_g,
                c_b,
                bias,
            );
            let ya_hi = y_u16x8_box(
                vmovl_u8(vget_high_u8(a.0)),
                vmovl_u8(vget_high_u8(a.1)),
                vmovl_u8(vget_high_u8(a.2)),
                c_r,
                c_g,
                c_b,
                bias,
            );
            let yb_lo = y_u16x8_box(
                vmovl_u8(vget_low_u8(b.0)),
                vmovl_u8(vget_low_u8(b.1)),
                vmovl_u8(vget_low_u8(b.2)),
                c_r,
                c_g,
                c_b,
                bias,
            );
            let yb_hi = y_u16x8_box(
                vmovl_u8(vget_high_u8(b.0)),
                vmovl_u8(vget_high_u8(b.1)),
                vmovl_u8(vget_high_u8(b.2)),
                c_r,
                c_g,
                c_b,
                bias,
            );
            vst1q_u8(y0.as_mut_ptr().add(p * 2), vcombine_u8(ya_lo, ya_hi));
            vst1q_u8(y1.as_mut_ptr().add(p * 2), vcombine_u8(yb_lo, yb_hi));

            // Pairwise horizontal sum (`vpaddlq_u8`) + vertical sum + `(sum + 2) >> 2` -> 8 box averages!
            let r_avg =
                vshrq_n_u16::<2>(vaddq_u16(vaddq_u16(vpaddlq_u8(a.0), vpaddlq_u8(b.0)), two));
            let g_avg =
                vshrq_n_u16::<2>(vaddq_u16(vaddq_u16(vpaddlq_u8(a.1), vpaddlq_u8(b.1)), two));
            let b_avg =
                vshrq_n_u16::<2>(vaddq_u16(vaddq_u16(vpaddlq_u8(a.2), vpaddlq_u8(b.2)), two));
            let (cb8, cr8) = cbcr_u16x8_box(r_avg, g_avg, b_avg);
            vst1_u8(cb_out.as_mut_ptr().add(p), cb8);
            vst1_u8(cr_out.as_mut_ptr().add(p), cr8);
            p += 8;
        }
    }
    while p < pairs {
        let o0 = p * 6;
        let o1 = o0 + 3;
        y0[p * 2] = rgb_to_y_px(rgb0[o0], rgb0[o0 + 1], rgb0[o0 + 2]);
        y0[p * 2 + 1] = rgb_to_y_px(rgb0[o1], rgb0[o1 + 1], rgb0[o1 + 2]);
        y1[p * 2] = rgb_to_y_px(rgb1[o0], rgb1[o0 + 1], rgb1[o0 + 2]);
        y1[p * 2 + 1] = rgb_to_y_px(rgb1[o1], rgb1[o1 + 1], rgb1[o1 + 2]);
        let r = ((u16::from(rgb0[o0])
            + u16::from(rgb0[o1])
            + u16::from(rgb1[o0])
            + u16::from(rgb1[o1])
            + 2)
            >> 2) as u8;
        let g = ((u16::from(rgb0[o0 + 1])
            + u16::from(rgb0[o1 + 1])
            + u16::from(rgb1[o0 + 1])
            + u16::from(rgb1[o1 + 1])
            + 2)
            >> 2) as u8;
        let b = ((u16::from(rgb0[o0 + 2])
            + u16::from(rgb0[o1 + 2])
            + u16::from(rgb1[o0 + 2])
            + u16::from(rgb1[o1 + 2])
            + 2)
            >> 2) as u8;
        let (_, cb, cr) = rgb_to_ycbcr_px(r, g, b);
        cb_out[p] = cb;
        cr_out[p] = cr;
        p += 1;
    }
}

/// Fast NEON 8×8 interior luma block spatial activity profiler:
/// returns `(min_v, max_v, total_hv_grad_sum, bimodal_extreme_count)`.
#[inline(always)]
pub(crate) fn luma_block_activity_8x8_neon(
    luma: &[u8],
    stride: usize,
    bx: usize,
    by: usize,
) -> (u8, u8, u32, u8) {
    let base = by * stride + bx;
    if base + 7 * stride + 8 > luma.len() {
        return luma_block_activity_8x8_scalar(luma, stride, bx, by);
    }
    // SAFETY: bounds verified above (`base + 7*stride + 8 <= luma.len()`).
    unsafe {
        let p = luma.as_ptr().add(base);
        let r0 = vld1_u8(p);
        let r1 = vld1_u8(p.add(stride));
        let r2 = vld1_u8(p.add(stride * 2));
        let r3 = vld1_u8(p.add(stride * 3));
        let r4 = vld1_u8(p.add(stride * 4));
        let r5 = vld1_u8(p.add(stride * 5));
        let r6 = vld1_u8(p.add(stride * 6));
        let r7 = vld1_u8(p.add(stride * 7));

        let q01 = vcombine_u8(r0, r1);
        let q23 = vcombine_u8(r2, r3);
        let q45 = vcombine_u8(r4, r5);
        let q67 = vcombine_u8(r6, r7);

        let mn = vminvq_u8(vminq_u8(vminq_u8(q01, q23), vminq_u8(q45, q67)));
        let mx = vmaxvq_u8(vmaxq_u8(vmaxq_u8(q01, q23), vmaxq_u8(q45, q67)));

        if mx == mn {
            return (mn, mx, 0, 64);
        }

        // Vertical gradients: 7 row pairs (56 differences)
        let mut g_acc = vpaddlq_u8(vabdq_u8(vcombine_u8(r0, r1), vcombine_u8(r1, r2)));
        g_acc = vpadalq_u8(g_acc, vabdq_u8(vcombine_u8(r2, r3), vcombine_u8(r3, r4)));
        g_acc = vpadalq_u8(g_acc, vabdq_u8(vcombine_u8(r4, r5), vcombine_u8(r5, r6)));
        let vg67 = vabdl_u8(r6, r7);
        g_acc = vaddq_u16(g_acc, vg67);

        // Horizontal gradients: shift each 8-byte row by 1 byte (`vext_u8(..., r, 1)`) -> 7 diffs/row
        let mask7 = vcreate_u8(0x00FF_FFFF_FFFF_FFFF);
        for r in [r0, r1, r2, r3, r4, r5, r6, r7] {
            let shifted = vext_u8::<1>(r, r);
            let hdiff = vand_u8(vabd_u8(r, shifted), mask7);
            g_acc = vaddq_u16(g_acc, vmovl_u8(hdiff));
        }
        let grad_sum = vaddlvq_u16(g_acc);

        // Bimodal cleanliness: count pixels within 24 of `mn` OR within 24 of `mx`.
        let lo_lim = vdupq_n_u8(mn.saturating_add(24));
        let hi_lim = vdupq_n_u8(mx.saturating_sub(24));
        let one = vdupq_n_u8(1);
        let mut ext = vandq_u8(vorrq_u8(vcleq_u8(q01, lo_lim), vcgeq_u8(q01, hi_lim)), one);
        ext = vaddq_u8(
            ext,
            vandq_u8(vorrq_u8(vcleq_u8(q23, lo_lim), vcgeq_u8(q23, hi_lim)), one),
        );
        ext = vaddq_u8(
            ext,
            vandq_u8(vorrq_u8(vcleq_u8(q45, lo_lim), vcgeq_u8(q45, hi_lim)), one),
        );
        ext = vaddq_u8(
            ext,
            vandq_u8(vorrq_u8(vcleq_u8(q67, lo_lim), vcgeq_u8(q67, hi_lim)), one),
        );
        let extreme_count = vaddvq_u8(ext);

        (mn, mx, grad_sum, extreme_count)
    }
}
