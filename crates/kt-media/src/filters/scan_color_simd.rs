//! Hardware `aarch64` NEON interior scan-color histogram & dark/light RGB accumulator.

#![cfg(target_arch = "aarch64")]

use super::scan_hist::color_tone_value;

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) unsafe fn accum_interior_neon(
    center: &[[u8; 3]],
    hist0: &mut [u32; 256],
    hist1: &mut [u32; 256],
    hist2: &mut [u32; 256],
    hist3: &mut [u32; 256],
    tone_delta: &mut [i64; 256],
    dark_sum: &mut [u64; 3],
    dark_count: &mut u64,
    light_sum: &mut [u64; 3],
    light_count: &mut u64,
    chroma_ge_20: &mut u64,
) -> usize {
    use std::arch::aarch64::*;
    let n = center.len();
    let ptr = center.as_ptr() as *const u8;
    let mut i = 0usize;
    unsafe {
        let (c77, c150, c29) = (vdup_n_u8(77), vdup_n_u8(150), vdup_n_u8(29));
        let c128 = vdupq_n_u16(128);
        let (c20, c76, c180, one) = (
            vdupq_n_u8(20),
            vdupq_n_u8(76),
            vdupq_n_u8(180),
            vdupq_n_u8(1),
        );
        let mut c20_acc = vdupq_n_u32(0);
        let mut dc_acc = vdupq_n_u32(0);
        let mut lc_acc = vdupq_n_u32(0);
        let (mut dr_acc, mut dg_acc, mut db_acc) = (vdupq_n_u32(0), vdupq_n_u32(0), vdupq_n_u32(0));
        let (mut lr_acc, mut lg_acc, mut lb_acc) = (vdupq_n_u32(0), vdupq_n_u32(0), vdupq_n_u32(0));
        let (mut c20_sub, mut dc_sub, mut lc_sub) = (vdupq_n_u8(0), vdupq_n_u8(0), vdupq_n_u8(0));
        let mut steps = 0usize;
        while i + 16 <= n {
            let rgb = vld3q_u8(ptr.add(i * 3));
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
            c20_sub = vaddq_u8(c20_sub, vandq_u8(vcgeq_u8(chroma, c20), one));

            let dark_m = vcleq_u8(luma, c76);
            dc_sub = vaddq_u8(dc_sub, vandq_u8(dark_m, one));
            dr_acc = vpadalq_u16(dr_acc, vpaddlq_u8(vandq_u8(rgb.0, dark_m)));
            dg_acc = vpadalq_u16(dg_acc, vpaddlq_u8(vandq_u8(rgb.1, dark_m)));
            db_acc = vpadalq_u16(db_acc, vpaddlq_u8(vandq_u8(rgb.2, dark_m)));
            let dsat = vandq_u8(dark_m, vcgtq_u8(chroma, c20));
            if vmaxvq_u8(dsat) != 0 {
                const BITS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
                let bm = vandq_u8(dsat, vld1q_u8(BITS.as_ptr()));
                let mut m = u16::from(vaddv_u8(vget_low_u8(bm)))
                    | (u16::from(vaddv_u8(vget_high_u8(bm))) << 8);
                let (mut lv, mut mv, mut cv) = ([0u8; 16], [0u8; 16], [0u8; 16]);
                vst1q_u8(lv.as_mut_ptr(), luma);
                vst1q_u8(mv.as_mut_ptr(), mx);
                vst1q_u8(cv.as_mut_ptr(), chroma);
                while m != 0 {
                    let k = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let t = color_tone_value(lv[k], mv[k], cv[k]);
                    tone_delta[t as usize] += 1;
                    tone_delta[lv[k] as usize] -= 1;
                }
            }

            let light_m = vcgeq_u8(luma, c180);
            lc_sub = vaddq_u8(lc_sub, vandq_u8(light_m, one));
            lr_acc = vpadalq_u16(lr_acc, vpaddlq_u8(vandq_u8(rgb.0, light_m)));
            lg_acc = vpadalq_u16(lg_acc, vpaddlq_u8(vandq_u8(rgb.1, light_m)));
            lb_acc = vpadalq_u16(lb_acc, vpaddlq_u8(vandq_u8(rgb.2, light_m)));

            steps += 1;
            if steps == 255 {
                c20_acc = vpadalq_u16(c20_acc, vpaddlq_u8(c20_sub));
                dc_acc = vpadalq_u16(dc_acc, vpaddlq_u8(dc_sub));
                lc_acc = vpadalq_u16(lc_acc, vpaddlq_u8(lc_sub));
                (c20_sub, dc_sub, lc_sub) = (vdupq_n_u8(0), vdupq_n_u8(0), vdupq_n_u8(0));
                steps = 0;
            }

            let mut lv = [0u8; 16];
            vst1q_u8(lv.as_mut_ptr(), luma);
            for c in lv.as_chunks::<4>().0 {
                hist0[c[0] as usize] += 1;
                hist1[c[1] as usize] += 1;
                hist2[c[2] as usize] += 1;
                hist3[c[3] as usize] += 1;
            }
            i += 16;
        }
        if steps > 0 {
            c20_acc = vpadalq_u16(c20_acc, vpaddlq_u8(c20_sub));
            dc_acc = vpadalq_u16(dc_acc, vpaddlq_u8(dc_sub));
            lc_acc = vpadalq_u16(lc_acc, vpaddlq_u8(lc_sub));
        }
        *chroma_ge_20 += u64::from(vaddvq_u32(c20_acc));
        *dark_count += u64::from(vaddvq_u32(dc_acc));
        *light_count += u64::from(vaddvq_u32(lc_acc));
        dark_sum[0] += u64::from(vaddvq_u32(dr_acc));
        dark_sum[1] += u64::from(vaddvq_u32(dg_acc));
        dark_sum[2] += u64::from(vaddvq_u32(db_acc));
        light_sum[0] += u64::from(vaddvq_u32(lr_acc));
        light_sum[1] += u64::from(vaddvq_u32(lg_acc));
        light_sum[2] += u64::from(vaddvq_u32(lb_acc));
    }
    i
}
