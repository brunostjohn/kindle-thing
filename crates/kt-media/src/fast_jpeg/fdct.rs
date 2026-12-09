//! Exact `jpeg-encoder 0.7` Loeffler-Ligtenberg-Moschytz integer FDCT (scalar & 4-block SoA).

const CONST_BITS: i32 = 13;
const PASS1_BITS: i32 = 2;
const FIX_0_298631336: i32 = 2446;
const FIX_0_390180644: i32 = 3196;
const FIX_0_541196100: i32 = 4433;
const FIX_0_765366865: i32 = 6270;
const FIX_0_899976223: i32 = 7373;
const FIX_1_175875602: i32 = 9633;
const FIX_1_501321110: i32 = 12299;
const FIX_1_847759065: i32 = 15137;
const FIX_1_961570560: i32 = 16069;
const FIX_2_053119869: i32 = 16819;
const FIX_2_562915447: i32 = 20995;
const FIX_3_072711026: i32 = 25172;

#[inline(always)]
fn descale(x: i32, n: i32) -> i32 {
    (x + (1 << (n - 1))) >> n
}

/// Exact single-block integer FDCT matching `jpeg_encoder::fdct::fdct` bit-for-bit.
#[inline]
pub(super) fn fdct_1block(block: &mut [i16; 64]) {
    let mut data2 = [0i32; 64];
    for y in 0..8 {
        let o = y * 8;
        let d0 = i32::from(block[o]);
        let d1 = i32::from(block[o + 1]);
        let d2 = i32::from(block[o + 2]);
        let d3 = i32::from(block[o + 3]);
        let d4 = i32::from(block[o + 4]);
        let d5 = i32::from(block[o + 5]);
        let d6 = i32::from(block[o + 6]);
        let d7 = i32::from(block[o + 7]);

        let tmp0 = d0 + d7;
        let tmp7 = d0 - d7;
        let tmp1 = d1 + d6;
        let tmp6 = d1 - d6;
        let tmp2 = d2 + d5;
        let tmp5 = d2 - d5;
        let tmp3 = d3 + d4;
        let tmp4 = d3 - d4;

        let tmp10 = tmp0 + tmp3;
        let tmp13 = tmp0 - tmp3;
        let tmp11 = tmp1 + tmp2;
        let tmp12 = tmp1 - tmp2;

        data2[o] = (tmp10 + tmp11) << PASS1_BITS;
        data2[o + 4] = (tmp10 - tmp11) << PASS1_BITS;

        let z1 = (tmp12 + tmp13) * FIX_0_541196100;
        data2[o + 2] = descale(z1 + tmp13 * FIX_0_765366865, CONST_BITS - PASS1_BITS);
        data2[o + 6] = descale(z1 + tmp12 * -FIX_1_847759065, CONST_BITS - PASS1_BITS);

        let z1 = tmp4 + tmp7;
        let z2 = tmp5 + tmp6;
        let z3 = tmp4 + tmp6;
        let z4 = tmp5 + tmp7;
        let z5 = (z3 + z4) * FIX_1_175875602;

        let tmp4 = tmp4 * FIX_0_298631336;
        let tmp5 = tmp5 * FIX_2_053119869;
        let tmp6 = tmp6 * FIX_3_072711026;
        let tmp7 = tmp7 * FIX_1_501321110;
        let z1 = z1 * -FIX_0_899976223;
        let z2 = z2 * -FIX_2_562915447;
        let z3 = z3 * -FIX_1_961570560 + z5;
        let z4 = z4 * -FIX_0_390180644 + z5;

        data2[o + 7] = descale(tmp4 + z1 + z3, CONST_BITS - PASS1_BITS);
        data2[o + 5] = descale(tmp5 + z2 + z4, CONST_BITS - PASS1_BITS);
        data2[o + 3] = descale(tmp6 + z2 + z3, CONST_BITS - PASS1_BITS);
        data2[o + 1] = descale(tmp7 + z1 + z4, CONST_BITS - PASS1_BITS);
    }

    for x in 0..8 {
        let d0 = data2[x];
        let d1 = data2[8 + x];
        let d2 = data2[16 + x];
        let d3 = data2[24 + x];
        let d4 = data2[32 + x];
        let d5 = data2[40 + x];
        let d6 = data2[48 + x];
        let d7 = data2[56 + x];

        let tmp0 = d0 + d7;
        let tmp7 = d0 - d7;
        let tmp1 = d1 + d6;
        let tmp6 = d1 - d6;
        let tmp2 = d2 + d5;
        let tmp5 = d2 - d5;
        let tmp3 = d3 + d4;
        let tmp4 = d3 - d4;

        let tmp10 = tmp0 + tmp3;
        let tmp13 = tmp0 - tmp3;
        let tmp11 = tmp1 + tmp2;
        let tmp12 = tmp1 - tmp2;

        block[x] = descale(tmp10 + tmp11, PASS1_BITS) as i16;
        block[32 + x] = descale(tmp10 - tmp11, PASS1_BITS) as i16;

        let z1 = (tmp12 + tmp13) * FIX_0_541196100;
        block[16 + x] = descale(z1 + tmp13 * FIX_0_765366865, CONST_BITS + PASS1_BITS) as i16;
        block[48 + x] = descale(z1 + tmp12 * -FIX_1_847759065, CONST_BITS + PASS1_BITS) as i16;

        let z1 = tmp4 + tmp7;
        let z2 = tmp5 + tmp6;
        let z3 = tmp4 + tmp6;
        let z4 = tmp5 + tmp7;
        let z5 = (z3 + z4) * FIX_1_175875602;

        let tmp4 = tmp4 * FIX_0_298631336;
        let tmp5 = tmp5 * FIX_2_053119869;
        let tmp6 = tmp6 * FIX_3_072711026;
        let tmp7 = tmp7 * FIX_1_501321110;
        let z1 = z1 * -FIX_0_899976223;
        let z2 = z2 * -FIX_2_562915447;
        let z3 = z3 * -FIX_1_961570560 + z5;
        let z4 = z4 * -FIX_0_390180644 + z5;

        block[56 + x] = descale(tmp4 + z1 + z3, CONST_BITS + PASS1_BITS) as i16;
        block[40 + x] = descale(tmp5 + z2 + z4, CONST_BITS + PASS1_BITS) as i16;
        block[24 + x] = descale(tmp6 + z2 + z3, CONST_BITS + PASS1_BITS) as i16;
        block[8 + x] = descale(tmp7 + z1 + z4, CONST_BITS + PASS1_BITS) as i16;
    }
}

/// Exact 4-block SoA integer FDCT: LLVM auto-vectorizes the 4-lane `i32` inner loops directly
/// into 128-bit NEON / SSE / AVX2 instructions with zero `unsafe`.
#[inline]
pub(super) fn fdct_4blocks_soa(s: &mut [[i32; 4]; 64]) {
    let mut data2 = [[0i32; 4]; 64];
    for y in 0..8 {
        let o = y * 8;
        for l in 0..4 {
            let d0 = s[o][l];
            let d1 = s[o + 1][l];
            let d2 = s[o + 2][l];
            let d3 = s[o + 3][l];
            let d4 = s[o + 4][l];
            let d5 = s[o + 5][l];
            let d6 = s[o + 6][l];
            let d7 = s[o + 7][l];

            let tmp0 = d0 + d7;
            let tmp7 = d0 - d7;
            let tmp1 = d1 + d6;
            let tmp6 = d1 - d6;
            let tmp2 = d2 + d5;
            let tmp5 = d2 - d5;
            let tmp3 = d3 + d4;
            let tmp4 = d3 - d4;

            let tmp10 = tmp0 + tmp3;
            let tmp13 = tmp0 - tmp3;
            let tmp11 = tmp1 + tmp2;
            let tmp12 = tmp1 - tmp2;

            data2[o][l] = (tmp10 + tmp11) << PASS1_BITS;
            data2[o + 4][l] = (tmp10 - tmp11) << PASS1_BITS;

            let z1 = (tmp12 + tmp13) * FIX_0_541196100;
            data2[o + 2][l] = descale(z1 + tmp13 * FIX_0_765366865, CONST_BITS - PASS1_BITS);
            data2[o + 6][l] = descale(z1 + tmp12 * -FIX_1_847759065, CONST_BITS - PASS1_BITS);

            let z1 = tmp4 + tmp7;
            let z2 = tmp5 + tmp6;
            let z3 = tmp4 + tmp6;
            let z4 = tmp5 + tmp7;
            let z5 = (z3 + z4) * FIX_1_175875602;

            let tmp4 = tmp4 * FIX_0_298631336;
            let tmp5 = tmp5 * FIX_2_053119869;
            let tmp6 = tmp6 * FIX_3_072711026;
            let tmp7 = tmp7 * FIX_1_501321110;
            let z1 = z1 * -FIX_0_899976223;
            let z2 = z2 * -FIX_2_562915447;
            let z3 = z3 * -FIX_1_961570560 + z5;
            let z4 = z4 * -FIX_0_390180644 + z5;

            data2[o + 7][l] = descale(tmp4 + z1 + z3, CONST_BITS - PASS1_BITS);
            data2[o + 5][l] = descale(tmp5 + z2 + z4, CONST_BITS - PASS1_BITS);
            data2[o + 3][l] = descale(tmp6 + z2 + z3, CONST_BITS - PASS1_BITS);
            data2[o + 1][l] = descale(tmp7 + z1 + z4, CONST_BITS - PASS1_BITS);
        }
    }

    for x in 0..8 {
        for l in 0..4 {
            let d0 = data2[x][l];
            let d1 = data2[8 + x][l];
            let d2 = data2[16 + x][l];
            let d3 = data2[24 + x][l];
            let d4 = data2[32 + x][l];
            let d5 = data2[40 + x][l];
            let d6 = data2[48 + x][l];
            let d7 = data2[56 + x][l];

            let tmp0 = d0 + d7;
            let tmp7 = d0 - d7;
            let tmp1 = d1 + d6;
            let tmp6 = d1 - d6;
            let tmp2 = d2 + d5;
            let tmp5 = d2 - d5;
            let tmp3 = d3 + d4;
            let tmp4 = d3 - d4;

            let tmp10 = tmp0 + tmp3;
            let tmp13 = tmp0 - tmp3;
            let tmp11 = tmp1 + tmp2;
            let tmp12 = tmp1 - tmp2;

            s[x][l] = descale(tmp10 + tmp11, PASS1_BITS);
            s[32 + x][l] = descale(tmp10 - tmp11, PASS1_BITS);

            let z1 = (tmp12 + tmp13) * FIX_0_541196100;
            s[16 + x][l] = descale(z1 + tmp13 * FIX_0_765366865, CONST_BITS + PASS1_BITS);
            s[48 + x][l] = descale(z1 + tmp12 * -FIX_1_847759065, CONST_BITS + PASS1_BITS);

            let z1 = tmp4 + tmp7;
            let z2 = tmp5 + tmp6;
            let z3 = tmp4 + tmp6;
            let z4 = tmp5 + tmp7;
            let z5 = (z3 + z4) * FIX_1_175875602;

            let tmp4 = tmp4 * FIX_0_298631336;
            let tmp5 = tmp5 * FIX_2_053119869;
            let tmp6 = tmp6 * FIX_3_072711026;
            let tmp7 = tmp7 * FIX_1_501321110;
            let z1 = z1 * -FIX_0_899976223;
            let z2 = z2 * -FIX_2_562915447;
            let z3 = z3 * -FIX_1_961570560 + z5;
            let z4 = z4 * -FIX_0_390180644 + z5;

            s[56 + x][l] = descale(tmp4 + z1 + z3, CONST_BITS + PASS1_BITS);
            s[40 + x][l] = descale(tmp5 + z2 + z4, CONST_BITS + PASS1_BITS);
            s[24 + x][l] = descale(tmp6 + z2 + z3, CONST_BITS + PASS1_BITS);
            s[8 + x][l] = descale(tmp7 + z1 + z4, CONST_BITS + PASS1_BITS);
        }
    }
}
