//! Hardware `aarch64` NEON + ARMv8 CRC32 kernels for 4-bit E-Ink quantization, PNG filtering,
//! dark-ink proximity masks, exact PSNR MSE accumulation, and hardware IEEE CRC-32.

#![cfg(target_arch = "aarch64")]

use super::scalar::{
    crc32_update_slice8, paeth_predictor_scalar, png_filter_paeth_row_scalar,
    png_filter_row_scalar, quantize_2bit_row_scalar, quantize_4bit_px_scalar,
};
use std::arch::aarch64::*;

#[inline(always)]
unsafe fn div255_u16x8(x: uint16x8_t) -> uint8x8_t {
    unsafe {
        let t = vaddq_u16(vaddq_u16(x, vdupq_n_u16(1)), vshrq_n_u16::<8>(x));
        vshrn_n_u16::<8>(t)
    }
}

/// Bit-exact 16-pixel-per-iteration NEON gradient-smart 4-bit E-Ink Carta quantizer + selective
/// blue-noise dither (only on true shading ramps, zero dither on crisp edges & flat gray fills)
/// + nibble packer (`16 u8` luma -> `8 u8` packed 4-bit PNG bytes).
pub(crate) fn quantize_4bit_row_neon(
    row: &[u8],
    row_up: &[u8],
    row_dn: &[u8],
    row_up4: &[u8],
    row_dn4: &[u8],
    bn_row: &[u8; 32],
    dst_packed: &mut [u8],
) {
    let w = row.len();
    if w < 24 {
        super::scalar::quantize_4bit_row_scalar(
            row, row_up, row_dn, row_up4, row_dn4, bn_row, dst_packed,
        );
        return;
    }
    for x in 0..4 {
        let q = quantize_4bit_px_scalar(
            row[x],
            row[x.saturating_sub(1)],
            row[(x + 1).min(w - 1)],
            row_up[x],
            row_dn[x],
            row[x.saturating_sub(4)],
            row[(x + 4).min(w - 1)],
            row_up4[x],
            row_dn4[x],
            bn_row[x & 31],
        );
        if (x & 1) == 0 {
            dst_packed[x >> 1] = q << 4;
        } else {
            dst_packed[x >> 1] |= q;
        }
    }

    let mut bn_wrap = [0u8; 48];
    bn_wrap[..32].copy_from_slice(bn_row);
    bn_wrap[32..].copy_from_slice(&bn_row[..16]);

    let mut x = 4usize;
    unsafe {
        let c10 = vdupq_n_u8(10);
        let c245 = vdupq_n_u8(245);
        let c24 = vdupq_n_u8(24);
        let c3 = vdupq_n_u8(3);
        let c0 = vdupq_n_u8(0);
        let c15 = vdupq_n_u8(15);
        let c127 = vdupq_n_u16(127);
        let c15_u8 = vdup_n_u8(15);
        let c128_s16 = vdupq_n_s16(128);
        let c17_s16 = vdupq_n_s16(17);
        let z_s16 = vdupq_n_s16(0);
        let max_s16 = vdupq_n_s16(255);

        while x + 20 <= w {
            let v = vld1q_u8(row.as_ptr().add(x));
            let vl = vld1q_u8(row.as_ptr().add(x - 1));
            let vr = vld1q_u8(row.as_ptr().add(x + 1));
            let vu = vld1q_u8(row_up.as_ptr().add(x));
            let vd = vld1q_u8(row_dn.as_ptr().add(x));

            let grad1 = vmaxq_u8(
                vmaxq_u8(vabdq_u8(v, vl), vabdq_u8(v, vr)),
                vmaxq_u8(vabdq_u8(v, vu), vabdq_u8(v, vd)),
            );
            let vl4 = vld1q_u8(row.as_ptr().add(x - 4));
            let vr4 = vld1q_u8(row.as_ptr().add(x + 4));
            let vu4 = vld1q_u8(row_up4.as_ptr().add(x));
            let vd4 = vld1q_u8(row_dn4.as_ptr().add(x));
            let wide_grad = vmaxq_u8(vabdq_u8(vl4, vr4), vabdq_u8(vu4, vd4));
            let skip_dither = vorrq_u8(vcgtq_u8(grad1, c24), vcltq_u8(wide_grad, c3));

            let bn = vld1q_u8(bn_wrap.as_ptr().add(x & 31));
            let bn_lo = vsubq_s16(vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(bn))), c128_s16);
            let bn_hi = vsubq_s16(vreinterpretq_s16_u16(vmovl_u8(vget_high_u8(bn))), c128_s16);
            let dit_lo = vshrq_n_s16::<8>(vmulq_s16(bn_lo, c17_s16));
            let dit_hi = vshrq_n_s16::<8>(vmulq_s16(bn_hi, c17_s16));

            let v_lo_s = vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(v)));
            let v_hi_s = vreinterpretq_s16_u16(vmovl_u8(vget_high_u8(v)));
            let adj_lo = vqmovun_s16(vminq_s16(
                vmaxq_s16(vaddq_s16(v_lo_s, dit_lo), z_s16),
                max_s16,
            ));
            let adj_hi = vqmovun_s16(vminq_s16(
                vmaxq_s16(vaddq_s16(v_hi_s, dit_hi), z_s16),
                max_s16,
            ));
            let eff = vbslq_u8(skip_dither, v, vcombine_u8(adj_lo, adj_hi));

            let q_lo = div255_u16x8(vaddq_u16(vmull_u8(vget_low_u8(eff), c15_u8), c127));
            let q_hi = div255_u16x8(vaddq_u16(vmull_u8(vget_high_u8(eff), c15_u8), c127));
            let mut q = vcombine_u8(q_lo, q_hi);
            q = vbslq_u8(vcleq_u8(v, c10), c0, q);
            q = vbslq_u8(vcgeq_u8(v, c245), c15, q);

            let even = vuzp1q_u8(q, q);
            let odd = vuzp2q_u8(q, q);
            let packed = vorr_u8(vshl_n_u8::<4>(vget_low_u8(even)), vget_low_u8(odd));
            vst1_u8(dst_packed.as_mut_ptr().add(x >> 1), packed);
            x += 16;
        }
    }
    while x < w {
        let q = quantize_4bit_px_scalar(
            row[x],
            row[x - 1],
            row[(x + 1).min(w - 1)],
            row_up[x],
            row_dn[x],
            row[x.saturating_sub(4)],
            row[(x + 4).min(w - 1)],
            row_up4[x],
            row_dn4[x],
            bn_row[x & 31],
        );
        if (x & 1) == 0 {
            dst_packed[x >> 1] = q << 4;
        } else {
            dst_packed[x >> 1] |= q;
        }
        x += 1;
    }
}

/// Bit-exact 16-pixel-per-iteration NEON 2-bit AA Grayscale PNG packer (`16 u8 -> 4 packed bytes`).
pub(crate) fn quantize_2bit_row_neon(row: &[u8], dst_packed: &mut [u8]) {
    let w = row.len();
    if w < 16 {
        quantize_2bit_row_scalar(row, dst_packed);
        return;
    }
    let mut x = 0usize;
    unsafe {
        let c43 = vdupq_n_u8(43);
        let c128 = vdupq_n_u8(128);
        let c213 = vdupq_n_u8(213);
        let one = vdupq_n_u8(1);
        while x + 16 <= w {
            let v = vld1q_u8(row.as_ptr().add(x));
            let m1 = vandq_u8(vcgeq_u8(v, c43), one);
            let m2 = vandq_u8(vcgeq_u8(v, c128), one);
            let m3 = vandq_u8(vcgeq_u8(v, c213), one);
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
        let q = ((u16::from(row[x]) * 3 + 127) / 255) as u8;
        dst_packed[x >> 2] |= q << (6 - ((x & 3) * 2));
        x += 1;
    }
}

#[inline(always)]
unsafe fn paeth_u8x8_neon(a: uint8x8_t, b: uint8x8_t, c: uint8x8_t) -> uint8x8_t {
    unsafe {
        let va = vreinterpretq_s16_u16(vmovl_u8(a));
        let vb = vreinterpretq_s16_u16(vmovl_u8(b));
        let vc = vreinterpretq_s16_u16(vmovl_u8(c));
        let dbc = vsubq_s16(vb, vc);
        let dac = vsubq_s16(va, vc);
        let pa = vabsq_s16(dbc);
        let pb = vabsq_s16(dac);
        let pc = vabsq_s16(vaddq_s16(dac, dbc));
        let use_a = vandq_u16(vcleq_s16(pa, pb), vcleq_s16(pa, pc));
        let use_b = vcleq_s16(pb, pc);
        let bc = vbslq_s16(use_b, vb, vc);
        let pred = vbslq_s16(use_a, va, bc);
        vmovn_u16(vreinterpretq_u16_s16(pred))
    }
}

/// Bit-exact 16-byte-per-iteration NEON PNG Paeth scanline filter (`filter=4`) + exact SAD score.
pub(crate) fn png_filter_paeth_row_neon(cur: &[u8], prev: &[u8], out_paeth: &mut [u8]) -> u64 {
    let n = cur.len();
    if n < 32 {
        return png_filter_paeth_row_scalar(cur, prev, out_paeth);
    }
    let d0 = cur[0].wrapping_sub(paeth_predictor_scalar(0, prev[0], 0));
    out_paeth[0] = d0;
    let mut score = u64::from((d0 as i8).unsigned_abs());
    let mut x = 1usize;
    unsafe {
        let zero = vdupq_n_u8(0);
        let mut acc = vdupq_n_u32(0);
        while x + 16 <= n {
            let vcur = vld1q_u8(cur.as_ptr().add(x));
            let va = vld1q_u8(cur.as_ptr().add(x - 1));
            let vb = vld1q_u8(prev.as_ptr().add(x));
            let vc = vld1q_u8(prev.as_ptr().add(x - 1));
            let p_lo = paeth_u8x8_neon(vget_low_u8(va), vget_low_u8(vb), vget_low_u8(vc));
            let p_hi = paeth_u8x8_neon(vget_high_u8(va), vget_high_u8(vb), vget_high_u8(vc));
            let vd = vsubq_u8(vcur, vcombine_u8(p_lo, p_hi));
            vst1q_u8(out_paeth.as_mut_ptr().add(x), vd);
            let abs_d = vminq_u8(vd, vsubq_u8(zero, vd));
            acc = vpadalq_u16(acc, vpaddlq_u8(abs_d));
            x += 16;
        }
        score += u64::from(vaddvq_u32(acc));
    }
    let mut a = cur[x - 1];
    let mut c = prev[x - 1];
    while x < n {
        let b = prev[x];
        let d = cur[x].wrapping_sub(paeth_predictor_scalar(a, b, c));
        out_paeth[x] = d;
        score += u64::from((d as i8).unsigned_abs());
        a = cur[x];
        c = b;
        x += 1;
    }
    score
}

/// 16-byte-per-iteration NEON PNG scanline filter (`None` / `Sub` / `Up`) + exact SAD scores.
pub(crate) fn png_filter_row_neon(
    cur: &[u8],
    prev: &[u8],
    out_sub: &mut [u8],
    out_up: &mut [u8],
) -> (u64, u64, u64) {
    let n = cur.len();
    if n < 32 {
        return png_filter_row_scalar(cur, prev, out_sub, out_up);
    }
    let mut score_none = 0u64;
    let mut score_sub = 0u64;
    let mut score_up = 0u64;

    let b0 = cur[0];
    let u0 = b0.wrapping_sub(prev[0]);
    out_sub[0] = b0;
    out_up[0] = u0;
    score_none += u64::from((b0 as i8).unsigned_abs());
    score_sub += u64::from((b0 as i8).unsigned_abs());
    score_up += u64::from((u0 as i8).unsigned_abs());

    let mut x = 1usize;
    unsafe {
        let zero = vdupq_n_u8(0);
        let mut acc_n = vdupq_n_u32(0);
        let mut acc_s = vdupq_n_u32(0);
        let mut acc_u = vdupq_n_u32(0);
        while x + 16 <= n {
            let vc = vld1q_u8(cur.as_ptr().add(x));
            let vl = vld1q_u8(cur.as_ptr().add(x - 1));
            let vp = vld1q_u8(prev.as_ptr().add(x));

            let vs = vsubq_u8(vc, vl);
            let vu = vsubq_u8(vc, vp);
            vst1q_u8(out_sub.as_mut_ptr().add(x), vs);
            vst1q_u8(out_up.as_mut_ptr().add(x), vu);

            let abs_n = vminq_u8(vc, vsubq_u8(zero, vc));
            let abs_s = vminq_u8(vs, vsubq_u8(zero, vs));
            let abs_u = vminq_u8(vu, vsubq_u8(zero, vu));
            acc_n = vpadalq_u16(acc_n, vpaddlq_u8(abs_n));
            acc_s = vpadalq_u16(acc_s, vpaddlq_u8(abs_s));
            acc_u = vpadalq_u16(acc_u, vpaddlq_u8(abs_u));
            x += 16;
        }
        score_none += u64::from(vaddvq_u32(acc_n));
        score_sub += u64::from(vaddvq_u32(acc_s));
        score_up += u64::from(vaddvq_u32(acc_u));
    }
    let mut left = cur[x - 1];
    while x < n {
        let b = cur[x];
        let s = b.wrapping_sub(left);
        let u = b.wrapping_sub(prev[x]);
        out_sub[x] = s;
        out_up[x] = u;
        left = b;
        score_none += u64::from((b as i8).unsigned_abs());
        score_sub += u64::from((s as i8).unsigned_abs());
        score_up += u64::from((u as i8).unsigned_abs());
        x += 1;
    }
    (score_none, score_sub, score_up)
}

/// 16-pixel-per-iteration NEON horizontal 5-px dark-ink proximity mask (`px <= 95`).
pub(crate) fn dark_mask_row_neon(row: &[u8], dst: &mut [u8]) {
    let w = row.len();
    if w < 24 {
        super::scalar::dark_mask_row_scalar(row, dst);
        return;
    }
    unsafe {
        let c95 = vdupq_n_u8(95);
        let one = vdupq_n_u8(1);
        let mut x = 2usize;
        while x + 16 <= w - 2 {
            let m0 = vcleq_u8(vld1q_u8(row.as_ptr().add(x - 2)), c95);
            let m1 = vcleq_u8(vld1q_u8(row.as_ptr().add(x - 1)), c95);
            let m2 = vcleq_u8(vld1q_u8(row.as_ptr().add(x)), c95);
            let m3 = vcleq_u8(vld1q_u8(row.as_ptr().add(x + 1)), c95);
            let m4 = vcleq_u8(vld1q_u8(row.as_ptr().add(x + 2)), c95);
            let any = vorrq_u8(vorrq_u8(vorrq_u8(m0, m1), vorrq_u8(m2, m3)), m4);
            vst1q_u8(dst.as_mut_ptr().add(x), vandq_u8(any, one));
            x += 16;
        }
        for &idx in &[0usize, 1] {
            let lo = idx.saturating_sub(2);
            let hi = (idx + 2).min(w - 1);
            dst[idx] = u8::from(row[lo..=hi].iter().any(|&v| v <= 95));
        }
        for (idx, slot) in dst.iter_mut().enumerate().take(w).skip(x) {
            let lo = idx.saturating_sub(2);
            let hi = (idx + 2).min(w - 1);
            *slot = u8::from(row[lo..=hi].iter().any(|&v| v <= 95));
        }
    }
}

/// 16-byte-per-iteration NEON squared-error accumulator for exact PSNR.
pub(crate) fn mse_sq_sum_u8_neon(a: &[u8], b: &[u8]) -> u64 {
    let n = a.len().min(b.len());
    let mut total = 0u64;
    let mut i = 0usize;
    unsafe {
        while i + 16 <= n {
            let end = (i + 32_768).min(n & !15);
            let mut acc = vdupq_n_u32(0);
            while i + 16 <= end {
                let va = vld1q_u8(a.as_ptr().add(i));
                let vb = vld1q_u8(b.as_ptr().add(i));
                let d = vabdq_u8(va, vb);
                let lo = vmull_u8(vget_low_u8(d), vget_low_u8(d));
                let hi = vmull_u8(vget_high_u8(d), vget_high_u8(d));
                acc = vpadalq_u16(acc, lo);
                acc = vpadalq_u16(acc, hi);
                i += 16;
            }
            total += u64::from(vaddvq_u32(acc));
        }
    }
    while i < n {
        let d = a[i].abs_diff(b[i]) as u64;
        total += d * d;
        i += 1;
    }
    total
}

/// Hardware ARMv8 CRC-32 (`__crc32d` / `__crc32b`) when available, else slice-by-8.
pub(crate) fn crc32_update_neon(crc: u32, data: &[u8]) -> u32 {
    if std::arch::is_aarch64_feature_detected!("crc") {
        // SAFETY: `crc` feature verified at runtime above.
        unsafe { crc32_hw_aarch64(crc, data) }
    } else {
        crc32_update_slice8(crc, data)
    }
}

#[target_feature(enable = "crc")]
unsafe fn crc32_hw_aarch64(mut crc: u32, data: &[u8]) -> u32 {
    let (chunks, rem) = data.as_chunks::<8>();
    for c in chunks {
        crc = __crc32d(crc, u64::from_le_bytes(*c));
    }
    for &b in rem {
        crc = __crc32b(crc, b);
    }
    crc
}

/// 4-wide NEON row-step for `box_blur_v_f32`: `acc[x] += add[x] - sub[x]; dst[x] = acc[x] * inv`.
pub(crate) fn box_blur_v_step_neon(
    acc: &mut [f32],
    add_row: &[f32],
    sub_row: &[f32],
    dst_row: &mut [f32],
    inv_win: f32,
) {
    let w = acc.len();
    let mut x = 0usize;
    unsafe {
        let v_inv = vdupq_n_f32(inv_win);
        while x + 8 <= w {
            let a0 = vld1q_f32(acc.as_ptr().add(x));
            let a1 = vld1q_f32(acc.as_ptr().add(x + 4));
            let d0 = vsubq_f32(
                vld1q_f32(add_row.as_ptr().add(x)),
                vld1q_f32(sub_row.as_ptr().add(x)),
            );
            let d1 = vsubq_f32(
                vld1q_f32(add_row.as_ptr().add(x + 4)),
                vld1q_f32(sub_row.as_ptr().add(x + 4)),
            );
            let n0 = vaddq_f32(a0, d0);
            let n1 = vaddq_f32(a1, d1);
            vst1q_f32(acc.as_mut_ptr().add(x), n0);
            vst1q_f32(acc.as_mut_ptr().add(x + 4), n1);
            vst1q_f32(dst_row.as_mut_ptr().add(x), vmulq_f32(n0, v_inv));
            vst1q_f32(dst_row.as_mut_ptr().add(x + 4), vmulq_f32(n1, v_inv));
            x += 8;
        }
    }
    while x < w {
        acc[x] += add_row[x] - sub_row[x];
        dst_row[x] = acc[x] * inv_win;
        x += 1;
    }
}
