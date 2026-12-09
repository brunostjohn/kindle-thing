//! Exact `zune-jpeg 0.5` integer IDCT (bit-identical across scalar/NEON/AVX2).

const IDCT_SCALE_BITS: i32 = 512 + 65536 + (128 << 17);

/// Reconstruct 8×8 pixels via `zune-jpeg`'s exact integer IDCT (matching `idct_int` / `idct_neon`
/// / `idct_avx2` bit-for-bit) from a dequantized `[i32; 64]` natural-order block.
#[inline]
pub(super) fn zune_idct_1block(v: &mut [i32; 64], out: &mut [u8; 64]) {
    let mut ac_or = 0i32;
    for &c in &v[1..] {
        ac_or |= c;
    }
    if ac_or == 0 {
        let c = ((v[0].wrapping_add(4).wrapping_add(1024)) >> 3).clamp(0, 255) as u8;
        out.fill(c);
        return;
    }

    // Vertical pass
    for ptr in 0..8 {
        let ac_col = v[ptr + 8]
            | v[ptr + 16]
            | v[ptr + 24]
            | v[ptr + 32]
            | v[ptr + 40]
            | v[ptr + 48]
            | v[ptr + 56];
        if ac_col == 0 {
            let top = v[ptr];
            if top == 0 {
                continue;
            }
            let val = (top.wrapping_shl(12).wrapping_add(512)) >> 10;
            v[ptr] = val;
            v[ptr + 8] = val;
            v[ptr + 16] = val;
            v[ptr + 24] = val;
            v[ptr + 32] = val;
            v[ptr + 40] = val;
            v[ptr + 48] = val;
            v[ptr + 56] = val;
            continue;
        }
        let p2 = v[ptr + 16];
        let p3 = v[ptr + 48];
        let p1 = p2.wrapping_add(p3).wrapping_mul(2217);
        let t2 = p1.wrapping_add(p3.wrapping_mul(-7567));
        let t3 = p1.wrapping_add(p2.wrapping_mul(3135));

        let p2 = v[ptr];
        let p3 = v[ptr + 32];
        let t0 = p2.wrapping_add(p3) << 12;
        let t1 = p2.wrapping_sub(p3) << 12;

        let x0 = t0.wrapping_add(t3).wrapping_add(512);
        let x3 = t0.wrapping_sub(t3).wrapping_add(512);
        let x1 = t1.wrapping_add(t2).wrapping_add(512);
        let x2 = t1.wrapping_sub(t2).wrapping_add(512);

        let mut t0 = v[ptr + 56];
        let mut t1 = v[ptr + 40];
        let mut t2 = v[ptr + 24];
        let mut t3 = v[ptr + 8];

        let p3 = t0.wrapping_add(t2);
        let p4 = t1.wrapping_add(t3);
        let p1 = t0.wrapping_add(t3);
        let p2 = t1.wrapping_add(t2);
        let p5 = p3.wrapping_add(p4).wrapping_mul(4816);

        t0 = t0.wrapping_mul(1223);
        t1 = t1.wrapping_mul(8410);
        t2 = t2.wrapping_mul(12586);
        t3 = t3.wrapping_mul(6149);

        let p1 = p5.wrapping_add(p1.wrapping_mul(-3685));
        let p2 = p5.wrapping_add(p2.wrapping_mul(-10497));
        let p3 = p3.wrapping_mul(-8034);
        let p4 = p4.wrapping_mul(-1597);

        t3 = t3.wrapping_add(p1.wrapping_add(p4));
        t2 = t2.wrapping_add(p2.wrapping_add(p3));
        t1 = t1.wrapping_add(p2.wrapping_add(p4));
        t0 = t0.wrapping_add(p1.wrapping_add(p3));

        v[ptr] = x0.wrapping_add(t3) >> 10;
        v[ptr + 8] = x1.wrapping_add(t2) >> 10;
        v[ptr + 16] = x2.wrapping_add(t1) >> 10;
        v[ptr + 24] = x3.wrapping_add(t0) >> 10;
        v[ptr + 32] = x3.wrapping_sub(t0) >> 10;
        v[ptr + 40] = x2.wrapping_sub(t1) >> 10;
        v[ptr + 48] = x1.wrapping_sub(t2) >> 10;
        v[ptr + 56] = x0.wrapping_sub(t3) >> 10;
    }

    // Horizontal pass
    for row in 0..8 {
        let i = row * 8;
        if (v[i + 1] | v[i + 2] | v[i + 3] | v[i + 4] | v[i + 5] | v[i + 6] | v[i + 7]) == 0 {
            let px =
                (v[i].wrapping_shl(12).wrapping_add(IDCT_SCALE_BITS) >> 17).clamp(0, 255) as u8;
            out[i..i + 8].fill(px);
            continue;
        }
        let p2 = v[i + 2];
        let p3 = v[i + 6];
        let p1 = p2.wrapping_add(p3).wrapping_mul(2217);
        let t2 = p1.wrapping_add(p3.wrapping_mul(-7567));
        let t3 = p1.wrapping_add(p2.wrapping_mul(3135));

        let p2 = v[i];
        let p3 = v[i + 4];
        let t0 = p2.wrapping_add(p3) << 12;
        let t1 = p2.wrapping_sub(p3) << 12;

        let x0 = t0.wrapping_add(t3).wrapping_add(IDCT_SCALE_BITS);
        let x3 = t0.wrapping_sub(t3).wrapping_add(IDCT_SCALE_BITS);
        let x1 = t1.wrapping_add(t2).wrapping_add(IDCT_SCALE_BITS);
        let x2 = t1.wrapping_sub(t2).wrapping_add(IDCT_SCALE_BITS);

        let mut t0 = v[i + 7];
        let mut t1 = v[i + 5];
        let mut t2 = v[i + 3];
        let mut t3 = v[i + 1];

        let p3 = t0.wrapping_add(t2);
        let p4 = t1.wrapping_add(t3);
        let p1 = t0.wrapping_add(t3);
        let p2 = t1.wrapping_add(t2);
        let p5 = p3.wrapping_add(p4).wrapping_mul(4816);

        t0 = t0.wrapping_mul(1223);
        t1 = t1.wrapping_mul(8410);
        t2 = t2.wrapping_mul(12586);
        t3 = t3.wrapping_mul(6149);

        let p1 = p5.wrapping_add(p1.wrapping_mul(-3685));
        let p2 = p5.wrapping_add(p2.wrapping_mul(-10497));
        let p3 = p3.wrapping_mul(-8034);
        let p4 = p4.wrapping_mul(-1597);

        t3 = t3.wrapping_add(p1.wrapping_add(p4));
        t2 = t2.wrapping_add(p2.wrapping_add(p3));
        t1 = t1.wrapping_add(p2.wrapping_add(p4));
        t0 = t0.wrapping_add(p1.wrapping_add(p3));

        out[i] = (x0.wrapping_add(t3) >> 17).clamp(0, 255) as u8;
        out[i + 1] = (x1.wrapping_add(t2) >> 17).clamp(0, 255) as u8;
        out[i + 2] = (x2.wrapping_add(t1) >> 17).clamp(0, 255) as u8;
        out[i + 3] = (x3.wrapping_add(t0) >> 17).clamp(0, 255) as u8;
        out[i + 4] = (x3.wrapping_sub(t0) >> 17).clamp(0, 255) as u8;
        out[i + 5] = (x2.wrapping_sub(t1) >> 17).clamp(0, 255) as u8;
        out[i + 6] = (x1.wrapping_sub(t2) >> 17).clamp(0, 255) as u8;
        out[i + 7] = (x0.wrapping_sub(t3) >> 17).clamp(0, 255) as u8;
    }
}

/// 4-block SoA exact `zune-jpeg` integer IDCT for full 8×8 interior blocks.
#[inline]
pub(super) fn zune_idct_4blocks_soa(
    v: &mut [[i32; 4]; 64],
    dc_only: [bool; 4],
    out: &mut [[u8; 4]; 64],
) {
    if dc_only[0] && dc_only[1] && dc_only[2] && dc_only[3] {
        let mut c = [0u8; 4];
        for l in 0..4 {
            c[l] = ((v[0][l].wrapping_add(4).wrapping_add(1024)) >> 3).clamp(0, 255) as u8;
        }
        out.fill(c);
        return;
    }

    let dc_vals = [
        ((v[0][0].wrapping_add(4).wrapping_add(1024)) >> 3).clamp(0, 255) as u8,
        ((v[0][1].wrapping_add(4).wrapping_add(1024)) >> 3).clamp(0, 255) as u8,
        ((v[0][2].wrapping_add(4).wrapping_add(1024)) >> 3).clamp(0, 255) as u8,
        ((v[0][3].wrapping_add(4).wrapping_add(1024)) >> 3).clamp(0, 255) as u8,
    ];

    // Vertical pass across all 4 blocks in SIMD lanes
    for ptr in 0..8 {
        let mut ac_col_or = 0i32;
        for row_off in [8usize, 16, 24, 32, 40, 48, 56] {
            let e = v[ptr + row_off];
            ac_col_or |= e[0] | e[1] | e[2] | e[3];
        }
        if ac_col_or == 0 {
            let top = v[ptr];
            if (top[0] | top[1] | top[2] | top[3]) == 0 {
                continue;
            }
            let val = [
                (top[0].wrapping_shl(12).wrapping_add(512)) >> 10,
                (top[1].wrapping_shl(12).wrapping_add(512)) >> 10,
                (top[2].wrapping_shl(12).wrapping_add(512)) >> 10,
                (top[3].wrapping_shl(12).wrapping_add(512)) >> 10,
            ];
            v[ptr] = val;
            v[ptr + 8] = val;
            v[ptr + 16] = val;
            v[ptr + 24] = val;
            v[ptr + 32] = val;
            v[ptr + 40] = val;
            v[ptr + 48] = val;
            v[ptr + 56] = val;
            continue;
        }
        #[allow(clippy::needless_range_loop)]
        for l in 0..4 {
            let p2 = v[ptr + 16][l];
            let p3 = v[ptr + 48][l];
            let p1 = p2.wrapping_add(p3).wrapping_mul(2217);
            let t2 = p1.wrapping_add(p3.wrapping_mul(-7567));
            let t3 = p1.wrapping_add(p2.wrapping_mul(3135));

            let p2 = v[ptr][l];
            let p3 = v[ptr + 32][l];
            let t0 = p2.wrapping_add(p3) << 12;
            let t1 = p2.wrapping_sub(p3) << 12;

            let x0 = t0.wrapping_add(t3).wrapping_add(512);
            let x3 = t0.wrapping_sub(t3).wrapping_add(512);
            let x1 = t1.wrapping_add(t2).wrapping_add(512);
            let x2 = t1.wrapping_sub(t2).wrapping_add(512);

            let mut t0 = v[ptr + 56][l];
            let mut t1 = v[ptr + 40][l];
            let mut t2 = v[ptr + 24][l];
            let mut t3 = v[ptr + 8][l];

            let p3 = t0.wrapping_add(t2);
            let p4 = t1.wrapping_add(t3);
            let p1 = t0.wrapping_add(t3);
            let p2 = t1.wrapping_add(t2);
            let p5 = p3.wrapping_add(p4).wrapping_mul(4816);

            t0 = t0.wrapping_mul(1223);
            t1 = t1.wrapping_mul(8410);
            t2 = t2.wrapping_mul(12586);
            t3 = t3.wrapping_mul(6149);

            let p1 = p5.wrapping_add(p1.wrapping_mul(-3685));
            let p2 = p5.wrapping_add(p2.wrapping_mul(-10497));
            let p3 = p3.wrapping_mul(-8034);
            let p4 = p4.wrapping_mul(-1597);

            t3 = t3.wrapping_add(p1.wrapping_add(p4));
            t2 = t2.wrapping_add(p2.wrapping_add(p3));
            t1 = t1.wrapping_add(p2.wrapping_add(p4));
            t0 = t0.wrapping_add(p1.wrapping_add(p3));

            v[ptr][l] = x0.wrapping_add(t3) >> 10;
            v[ptr + 8][l] = x1.wrapping_add(t2) >> 10;
            v[ptr + 16][l] = x2.wrapping_add(t1) >> 10;
            v[ptr + 24][l] = x3.wrapping_add(t0) >> 10;
            v[ptr + 32][l] = x3.wrapping_sub(t0) >> 10;
            v[ptr + 40][l] = x2.wrapping_sub(t1) >> 10;
            v[ptr + 48][l] = x1.wrapping_sub(t2) >> 10;
            v[ptr + 56][l] = x0.wrapping_sub(t3) >> 10;
        }
    }

    // Horizontal pass
    for row in 0..8 {
        let i = row * 8;
        let mut ac_row_or = 0i32;
        for col_off in 1..8usize {
            let e = v[i + col_off];
            ac_row_or |= e[0] | e[1] | e[2] | e[3];
        }
        if ac_row_or == 0 {
            let d = v[i];
            let px = [
                (d[0].wrapping_shl(12).wrapping_add(IDCT_SCALE_BITS) >> 17).clamp(0, 255) as u8,
                (d[1].wrapping_shl(12).wrapping_add(IDCT_SCALE_BITS) >> 17).clamp(0, 255) as u8,
                (d[2].wrapping_shl(12).wrapping_add(IDCT_SCALE_BITS) >> 17).clamp(0, 255) as u8,
                (d[3].wrapping_shl(12).wrapping_add(IDCT_SCALE_BITS) >> 17).clamp(0, 255) as u8,
            ];
            out[i] = px;
            out[i + 1] = px;
            out[i + 2] = px;
            out[i + 3] = px;
            out[i + 4] = px;
            out[i + 5] = px;
            out[i + 6] = px;
            out[i + 7] = px;
            continue;
        }
        for l in 0..4 {
            let p2 = v[i + 2][l];
            let p3 = v[i + 6][l];
            let p1 = p2.wrapping_add(p3).wrapping_mul(2217);
            let t2 = p1.wrapping_add(p3.wrapping_mul(-7567));
            let t3 = p1.wrapping_add(p2.wrapping_mul(3135));

            let p2 = v[i][l];
            let p3 = v[i + 4][l];
            let t0 = p2.wrapping_add(p3) << 12;
            let t1 = p2.wrapping_sub(p3) << 12;

            let x0 = t0.wrapping_add(t3).wrapping_add(IDCT_SCALE_BITS);
            let x3 = t0.wrapping_sub(t3).wrapping_add(IDCT_SCALE_BITS);
            let x1 = t1.wrapping_add(t2).wrapping_add(IDCT_SCALE_BITS);
            let x2 = t1.wrapping_sub(t2).wrapping_add(IDCT_SCALE_BITS);

            let mut t0 = v[i + 7][l];
            let mut t1 = v[i + 5][l];
            let mut t2 = v[i + 3][l];
            let mut t3 = v[i + 1][l];

            let p3 = t0.wrapping_add(t2);
            let p4 = t1.wrapping_add(t3);
            let p1 = t0.wrapping_add(t3);
            let p2 = t1.wrapping_add(t2);
            let p5 = p3.wrapping_add(p4).wrapping_mul(4816);

            t0 = t0.wrapping_mul(1223);
            t1 = t1.wrapping_mul(8410);
            t2 = t2.wrapping_mul(12586);
            t3 = t3.wrapping_mul(6149);

            let p1 = p5.wrapping_add(p1.wrapping_mul(-3685));
            let p2 = p5.wrapping_add(p2.wrapping_mul(-10497));
            let p3 = p3.wrapping_mul(-8034);
            let p4 = p4.wrapping_mul(-1597);

            t3 = t3.wrapping_add(p1.wrapping_add(p4));
            t2 = t2.wrapping_add(p2.wrapping_add(p3));
            t1 = t1.wrapping_add(p2.wrapping_add(p4));
            t0 = t0.wrapping_add(p1.wrapping_add(p3));

            out[i][l] = (x0.wrapping_add(t3) >> 17).clamp(0, 255) as u8;
            out[i + 1][l] = (x1.wrapping_add(t2) >> 17).clamp(0, 255) as u8;
            out[i + 2][l] = (x2.wrapping_add(t1) >> 17).clamp(0, 255) as u8;
            out[i + 3][l] = (x3.wrapping_add(t0) >> 17).clamp(0, 255) as u8;
            out[i + 4][l] = (x3.wrapping_sub(t0) >> 17).clamp(0, 255) as u8;
            out[i + 5][l] = (x2.wrapping_sub(t1) >> 17).clamp(0, 255) as u8;
            out[i + 6][l] = (x1.wrapping_sub(t2) >> 17).clamp(0, 255) as u8;
            out[i + 7][l] = (x0.wrapping_sub(t3) >> 17).clamp(0, 255) as u8;
        }
    }

    // Preserve exact `idct_int_1x1` rounding for any individual lane whose AC coeffs were all zero.
    for l in 0..4 {
        if dc_only[l] {
            let c = dc_vals[l];
            for row in out.iter_mut() {
                row[l] = c;
            }
        }
    }
}

/// Bit-exact 4-block NEON quantize + dequantize (`deq[k][lane] = quant(b_lane[k]) * qt.raw[k]`)
/// with 4×4 register transpose and per-lane AC non-zero OR masks.
#[inline(always)]
pub(super) fn dequant_4blocks_soa_fast(
    b0: &[i16; 64],
    b1: &[i16; 64],
    b2: &[i16; 64],
    b3: &[i16; 64],
    qt: &super::tables::QTable,
    deq: &mut [[i32; 4]; 64],
) -> [i32; 4] {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let mut ac_or = vdupq_n_s32(0);
        let q4 = |c: int32x4_t, corr: int32x4_t, recip: int32x4_t, step: int32x4_t| -> int32x4_t {
            let prod = vshrq_n_s32::<15>(vmulq_s32(vaddq_s32(vabsq_s32(c), corr), recip));
            let sign = vshrq_n_s32::<31>(c);
            vmulq_s32(vsubq_s32(veorq_s32(prod, sign), sign), step)
        };
        for k in (0..64usize).step_by(8) {
            let r8 = vmovl_u8(vld1_u8(qt.raw.as_ptr().add(k)));
            let v0 = vld1q_s16(b0.as_ptr().add(k));
            let v1 = vld1q_s16(b1.as_ptr().add(k));
            let v2 = vld1q_s16(b2.as_ptr().add(k));
            let v3 = vld1q_s16(b3.as_ptr().add(k));
            for half in 0..2usize {
                let kh = k + half * 4;
                let corr = vld1q_s32(qt.corr.as_ptr().add(kh));
                let recip = vld1q_s32(qt.recip.as_ptr().add(kh));
                let step = vreinterpretq_s32_u32(vmovl_u16(if half == 0 {
                    vget_low_u16(r8)
                } else {
                    vget_high_u16(r8)
                }));
                let (c0, c1, c2, c3) = if half == 0 {
                    (
                        vmovl_s16(vget_low_s16(v0)),
                        vmovl_s16(vget_low_s16(v1)),
                        vmovl_s16(vget_low_s16(v2)),
                        vmovl_s16(vget_low_s16(v3)),
                    )
                } else {
                    (
                        vmovl_s16(vget_high_s16(v0)),
                        vmovl_s16(vget_high_s16(v1)),
                        vmovl_s16(vget_high_s16(v2)),
                        vmovl_s16(vget_high_s16(v3)),
                    )
                };
                let (d0, d1, d2, d3) = (
                    q4(c0, corr, recip, step),
                    q4(c1, corr, recip, step),
                    q4(c2, corr, recip, step),
                    q4(c3, corr, recip, step),
                );
                let (t0, t1) = (vzip1q_s32(d0, d2), vzip2q_s32(d0, d2));
                let (t2, t3) = (vzip1q_s32(d1, d3), vzip2q_s32(d1, d3));
                let (o0, o1) = (vzip1q_s32(t0, t2), vzip2q_s32(t0, t2));
                let (o2, o3) = (vzip1q_s32(t1, t3), vzip2q_s32(t1, t3));
                vst1q_s32(deq.get_unchecked_mut(kh).as_mut_ptr(), o0);
                vst1q_s32(deq.get_unchecked_mut(kh + 1).as_mut_ptr(), o1);
                vst1q_s32(deq.get_unchecked_mut(kh + 2).as_mut_ptr(), o2);
                vst1q_s32(deq.get_unchecked_mut(kh + 3).as_mut_ptr(), o3);
                ac_or = vorrq_s32(ac_or, vorrq_s32(o1, vorrq_s32(o2, o3)));
                if kh > 0 {
                    ac_or = vorrq_s32(ac_or, o0);
                }
            }
        }
        let mut out = [0i32; 4];
        vst1q_s32(out.as_mut_ptr(), ac_or);
        out
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut ac_or = [0i32; 4];
        for k in 0..64 {
            let (rec, cor, step) = (qt.recip[k], qt.corr[k], i32::from(qt.raw[k]));
            let q0 = i32::from(super::tables::quantize_coeff(i32::from(b0[k]), rec, cor)) * step;
            let q1 = i32::from(super::tables::quantize_coeff(i32::from(b1[k]), rec, cor)) * step;
            let q2 = i32::from(super::tables::quantize_coeff(i32::from(b2[k]), rec, cor)) * step;
            let q3 = i32::from(super::tables::quantize_coeff(i32::from(b3[k]), rec, cor)) * step;
            deq[k] = [q0, q1, q2, q3];
            if k > 0 {
                ac_or[0] |= q0;
                ac_or[1] |= q1;
                ac_or[2] |= q2;
                ac_or[3] |= q3;
            }
        }
        ac_or
    }
}
