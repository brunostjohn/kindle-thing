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
