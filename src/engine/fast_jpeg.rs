//! Pure-Rust, zero-`unsafe`, SIMD-friendly & GPU-accelerated JPEG encoder and exact `zune-jpeg`
//! PSNR oracle that is **100% bit-for-bit identical** to `jpeg-encoder 0.7` + `zune-jpeg 0.5`.
//!
//! Why this exists:
//! 1. `encode_adaptive_luma_jpeg` previously ran 3–7 full scalar `jpeg-encoder` encodes +
//!    `zune-jpeg` decodes per monochrome comic/manga page (69% of total CPU time on 196p manga)
//!    just to pick the lowest `q in 58..=84` with PSNR >= 34.5 dB, throwing all probe bitstreams
//!    away. Because Huffman coding is strictly lossless, running the exact integer FDCT **once**
//!    (on GPU via `wgpu` WGSL or 8-block SoA SIMD on CPU) and evaluating `quantize(q) ->
//!    zune-jpeg idct_int -> u64 sq_sum` directly yields the **exact same `sq_sum: u64`**, winning
//!    `q`, and `psnr: f64` with zero Huffman encode/decode probes.
//! 2. `jpeg-encoder 0.7` has no ARM64/NEON backend and copies images byte-by-byte via `Vec::push`
//!    and counts Huffman bit lengths with a bit-by-bit `while` loop. Our 8-block SoA integer FDCT
//!    + `leading_zeros` Huffman histogram + direct 64-bit bit-buffer writer emits the **exact same
//!      JPEG byte stream** while auto-vectorizing cleanly to NEON/AVX2.

use anyhow::{Context, Result};
use jpeg_encoder::SamplingFactor;
use std::cell::RefCell;
use std::sync::OnceLock;

/// Standard Annex K luminance quantization table (natural 8×8 order).
const ANNEX_K_LUMA: [u16; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
    92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];

/// Standard Annex K chrominance quantization table (natural 8×8 order).
const ANNEX_K_CHROMA: [u16; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

/// ITU-T T.81 Figure A.6 zig-zag scan order (maps zigzag index -> natural 8×8 index).
const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

// Default Annex K.3 Huffman tables matching `jpeg-encoder 0.7`.
const DEFAULT_LUMA_DC_LENGTHS: [u8; 16] = [
    0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];
const DEFAULT_LUMA_DC_VALUES: [u8; 12] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B,
];
const DEFAULT_CHROMA_DC_LENGTHS: [u8; 16] = [
    0x00, 0x03, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
];
const DEFAULT_CHROMA_DC_VALUES: [u8; 12] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B,
];
const DEFAULT_LUMA_AC_LENGTHS: [u8; 16] = [
    0x00, 0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05, 0x05, 0x04, 0x04, 0x00, 0x00, 0x01, 0x7D,
];
const DEFAULT_LUMA_AC_VALUES: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7,
    0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5,
    0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2,
    0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA,
];
const DEFAULT_CHROMA_AC_LENGTHS: [u8; 16] = [
    0x00, 0x02, 0x01, 0x02, 0x04, 0x04, 0x03, 0x04, 0x07, 0x05, 0x04, 0x04, 0x00, 0x01, 0x02, 0x77,
];
const DEFAULT_CHROMA_AC_VALUES: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0,
    0x15, 0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26,
    0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5,
    0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3,
    0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA,
    0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA,
];

const QUANT_SHIFT: u32 = 15;

#[derive(Clone, Copy)]
pub(crate) struct QTable {
    /// Raw 8-bit quantization step in natural 8×8 order (also written to DQT in zigzag order).
    pub(crate) raw: [u8; 64],
    /// Exact `jpeg-encoder 0.7` integer reciprocals (natural 8×8 order).
    pub(crate) recip: [i32; 64],
    /// Exact `jpeg-encoder 0.7` rounding corrections (natural 8×8 order).
    pub(crate) corr: [i32; 64],
}

fn compute_reciprocal(divisor: u32) -> (i32, i32) {
    if divisor <= 1 {
        return (1, 0);
    }
    let mut recip = (1u32 << QUANT_SHIFT) / divisor;
    let frac = (1u32 << QUANT_SHIFT) % divisor;
    let mut corr = divisor / 2;
    if frac != 0 {
        if frac <= corr {
            corr += 1;
        } else {
            recip += 1;
        }
    }
    (recip as i32, corr as i32)
}

fn build_qtable(base: &[u16; 64], quality: u8) -> QTable {
    let q = quality.clamp(1, 100) as u32;
    let scale = if q < 50 { 5000 / q } else { 200 - q * 2 };
    let mut raw = [1u8; 64];
    let mut recip = [0i32; 64];
    let mut corr = [0i32; 64];
    for i in 0..64 {
        let v = ((base[i] as u32 * scale + 50) / 100).clamp(1, 255);
        raw[i] = v as u8;
        let (r, c) = compute_reciprocal(v << 3);
        recip[i] = r;
        corr[i] = c;
    }
    QTable { raw, recip, corr }
}

pub(crate) fn luma_qtable(quality: u8) -> &'static QTable {
    static TABLES: OnceLock<Box<[QTable; 101]>> = OnceLock::new();
    let all = TABLES.get_or_init(|| {
        let mut v = Vec::with_capacity(101);
        for q in 0..=100u8 {
            v.push(build_qtable(&ANNEX_K_LUMA, q));
        }
        v.into_boxed_slice().try_into().ok().unwrap()
    });
    &all[quality.clamp(1, 100) as usize]
}

fn chroma_qtable(quality: u8) -> &'static QTable {
    static TABLES: OnceLock<Box<[QTable; 101]>> = OnceLock::new();
    let all = TABLES.get_or_init(|| {
        let mut v = Vec::with_capacity(101);
        for q in 0..=100u8 {
            v.push(build_qtable(&ANNEX_K_CHROMA, q));
        }
        v.into_boxed_slice().try_into().ok().unwrap()
    });
    &all[quality.clamp(1, 100) as usize]
}

// ============================================================================
// Exact `jpeg-encoder 0.7` Loeffler-Ligtenberg-Moschytz Integer FDCT
// ============================================================================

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
fn fdct_1block(block: &mut [i16; 64]) {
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
fn fdct_4blocks_soa(s: &mut [[i32; 4]; 64]) {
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

#[inline(always)]
fn quantize_coeff(val: i32, recip: i32, corr: i32) -> i16 {
    let abs_v = val.abs();
    let prod = ((abs_v + corr) * recip) >> QUANT_SHIFT;
    let sign_mask = val >> 31;
    ((prod ^ sign_mask) - sign_mask) as i16
}

#[inline]
fn quantize_zigzag_tracked(fdct_nat: &[i16; 64], qt: &QTable, out_zz: &mut [i16; 64]) -> u8 {
    out_zz[0] = quantize_coeff(i32::from(fdct_nat[0]), qt.recip[0], qt.corr[0]);
    let mut last_nz = 0u8;
    for zi in 1..64usize {
        let idx = ZIGZAG[zi] as usize;
        let qv = quantize_coeff(i32::from(fdct_nat[idx]), qt.recip[idx], qt.corr[idx]);
        out_zz[zi] = qv;
        if qv != 0 {
            last_nz = zi as u8;
        }
    }
    last_nz
}

// ============================================================================
// Exact `zune-jpeg 0.5` Integer IDCT (bit-identical across scalar/NEON/AVX2)
// ============================================================================

const IDCT_SCALE_BITS: i32 = 512 + 65536 + (128 << 17);

/// Reconstruct 8×8 pixels via `zune-jpeg`'s exact integer IDCT (matching `idct_int` / `idct_neon`
/// / `idct_avx2` bit-for-bit) from a dequantized `[i32; 64]` natural-order block.
#[inline]
fn zune_idct_1block(v: &mut [i32; 64], out: &mut [u8; 64]) {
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
fn zune_idct_4blocks_soa(v: &mut [[i32; 4]; 64], dc_only: [bool; 4], out: &mut [[u8; 4]; 64]) {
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

// ============================================================================
// Exact Huffman Table Builder & Fast 64-Bit JPEG Bitstream Writer
// ============================================================================

#[derive(Clone)]
struct HuffTable {
    lookup: [(u8, u16); 256],
    lengths: [u8; 16],
    values: Vec<u8>,
}

fn create_huff_lookup(lengths: &[u8; 16], values: &[u8]) -> [(u8, u16); 256] {
    let mut sizes = [0u8; 256];
    let mut k = 0usize;
    for (i, &len) in lengths.iter().enumerate() {
        for _ in 0..len {
            sizes[k] = (i + 1) as u8;
            k += 1;
        }
    }
    let mut codes = [0u16; 256];
    let mut current_code = 0u16;
    let mut current_size = sizes[0];
    for (&size, code) in sizes.iter().take_while(|&&s| s != 0).zip(codes.iter_mut()) {
        if current_size != size {
            current_code <<= (size - current_size) as usize;
            current_size = size;
        }
        *code = current_code;
        current_code += 1;
    }
    let mut lookup = [(0u8, 0u16); 256];
    for (i, &v) in values.iter().enumerate() {
        lookup[v as usize] = (sizes[i], codes[i]);
    }
    lookup
}

impl HuffTable {
    fn from_parts(lengths: &[u8; 16], values: &[u8]) -> Self {
        Self {
            lookup: create_huff_lookup(lengths, values),
            lengths: *lengths,
            values: values.to_vec(),
        }
    }

    /// Exact ITU-T T.81 Section K.2 optimized Huffman table builder matching `jpeg-encoder 0.7`.
    fn new_optimized(mut freq: [u32; 257]) -> Self {
        let mut others = [-1i32; 257];
        let mut codesize = [0usize; 257];

        loop {
            let mut v1 = None;
            let mut v1_min = u32::MAX;
            for (i, &f) in freq.iter().enumerate() {
                if f > 0 && f <= v1_min {
                    v1_min = f;
                    v1 = Some(i);
                }
            }
            let Some(mut v1) = v1 else { break };

            let mut v2 = None;
            let mut v2_min = u32::MAX;
            for (i, &f) in freq.iter().enumerate() {
                if f > 0 && f <= v2_min && i != v1 {
                    v2_min = f;
                    v2 = Some(i);
                }
            }
            let Some(mut v2) = v2 else { break };

            freq[v1] += freq[v2];
            freq[v2] = 0;

            codesize[v1] += 1;
            while others[v1] >= 0 {
                v1 = others[v1] as usize;
                codesize[v1] += 1;
            }
            others[v1] = v2 as i32;

            codesize[v2] += 1;
            while others[v2] >= 0 {
                v2 = others[v2] as usize;
                codesize[v2] += 1;
            }
        }

        let mut bits = [0u8; 33];
        for &size in &codesize {
            if size > 0 {
                bits[size] += 1;
            }
        }

        let mut i = 32usize;
        while i > 16 {
            while bits[i] > 0 {
                let mut j = i - 2;
                while bits[j] == 0 {
                    j -= 1;
                }
                bits[i] -= 2;
                bits[i - 1] += 1;
                bits[j + 1] += 2;
                bits[j] -= 1;
            }
            i -= 1;
        }
        while bits[i] == 0 {
            i -= 1;
        }
        bits[i] -= 1;

        let mut huffval = [0u8; 256];
        let mut k = 0usize;
        for len in 1..=32 {
            for (sym, &cs) in codesize[..256].iter().enumerate() {
                if cs == len {
                    huffval[k] = sym as u8;
                    k += 1;
                }
            }
        }

        let mut lengths = [0u8; 16];
        lengths.copy_from_slice(&bits[1..17]);
        let values = huffval[..k].to_vec();
        let lookup = create_huff_lookup(&lengths, &values);
        Self {
            lookup,
            lengths,
            values,
        }
    }
}

struct DefaultHuffTables {
    luma_dc: HuffTable,
    luma_ac: HuffTable,
    chroma_dc: HuffTable,
    chroma_ac: HuffTable,
}

fn default_huff_tables() -> &'static DefaultHuffTables {
    static TABLES: OnceLock<DefaultHuffTables> = OnceLock::new();
    TABLES.get_or_init(|| DefaultHuffTables {
        luma_dc: HuffTable::from_parts(&DEFAULT_LUMA_DC_LENGTHS, &DEFAULT_LUMA_DC_VALUES),
        luma_ac: HuffTable::from_parts(&DEFAULT_LUMA_AC_LENGTHS, &DEFAULT_LUMA_AC_VALUES),
        chroma_dc: HuffTable::from_parts(&DEFAULT_CHROMA_DC_LENGTHS, &DEFAULT_CHROMA_DC_VALUES),
        chroma_ac: HuffTable::from_parts(&DEFAULT_CHROMA_AC_LENGTHS, &DEFAULT_CHROMA_AC_VALUES),
    })
}

#[inline(always)]
fn get_num_bits(value: i16) -> u8 {
    let a = value.unsigned_abs();
    (15 - ((a << 1) | 1).leading_zeros()) as u8
}

#[inline(always)]
fn get_code(value: i16) -> (u8, u16) {
    let temp = value - (value.is_negative() as i16);
    let a = value.unsigned_abs();
    let num_bits = (15 - ((a << 1) | 1).leading_zeros()) as u16;
    let coeff = (temp as u16) & ((1u16 << num_bits) - 1);
    (num_bits as u8, coeff)
}

struct FastBitWriter<'a> {
    out: &'a mut Vec<u8>,
    bit_buf: u64,
    free_bits: i8,
}

impl<'a> FastBitWriter<'a> {
    #[inline]
    fn new(out: &'a mut Vec<u8>) -> Self {
        Self {
            out,
            bit_buf: 0,
            free_bits: 64,
        }
    }

    #[inline(always)]
    fn flush_full_word(&mut self) {
        // SWAR check for any 0xFF byte inside `bit_buf`.
        let w = self.bit_buf;
        if (w & 0x8080_8080_8080_8080 & !(w.wrapping_add(0x0101_0101_0101_0101))) != 0 {
            for b in w.to_be_bytes() {
                self.out.push(b);
                if b == 0xFF {
                    self.out.push(0x00);
                }
            }
        } else {
            self.out.extend_from_slice(&w.to_be_bytes());
        }
    }

    #[inline(always)]
    fn write_bits(&mut self, value: u32, size: u8) {
        let size = size as i8;
        let value = value as u64;
        let free = self.free_bits - size;
        if free < 0 {
            self.bit_buf = (self.bit_buf << (size + free)) | (value >> -free);
            self.flush_full_word();
            self.bit_buf = value;
            self.free_bits = free + 64;
        } else {
            self.free_bits = free;
            self.bit_buf = (self.bit_buf << size) | value;
        }
    }

    #[inline(always)]
    fn write_block_bounded(
        &mut self,
        zz: &[i16; 64],
        last_nz: u8,
        prev_dc: i16,
        dc: &HuffTable,
        ac: &HuffTable,
    ) -> i16 {
        let dc_val = zz[0];
        let diff = dc_val - prev_dc;
        let (dc_sz, dc_bits) = get_code(diff);
        let (h_len, h_code) = dc.lookup[dc_sz as usize];
        self.write_bits(((h_code as u32) << dc_sz) | (dc_bits as u32), dc_sz + h_len);

        if last_nz == 0 {
            let (eob_len, eob_code) = ac.lookup[0x00];
            self.write_bits(eob_code as u32, eob_len);
            return dc_val;
        }

        let mut zero_run = 0u8;
        let (zrl_len, zrl_code) = ac.lookup[0xF0];
        for &val in &zz[1..=(last_nz as usize)] {
            if val == 0 {
                zero_run += 1;
            } else {
                while zero_run > 15 {
                    self.write_bits(zrl_code as u32, zrl_len);
                    zero_run -= 16;
                }
                let (sz, bits) = get_code(val);
                let sym = (zero_run << 4) | sz;
                let (a_len, a_code) = ac.lookup[sym as usize];
                self.write_bits(((a_code as u32) << sz) | (bits as u32), sz + a_len);
                zero_run = 0;
            }
        }
        if last_nz < 63 {
            let (eob_len, eob_code) = ac.lookup[0x00];
            self.write_bits(eob_code as u32, eob_len);
        }
        dc_val
    }

    fn finalize(&mut self) {
        self.write_bits(0x7F, 7);
        while self.free_bits <= 56 {
            let b = ((self.bit_buf >> (56 - self.free_bits)) & 0xFF) as u8;
            self.out.push(b);
            if b == 0xFF {
                self.out.push(0x00);
            }
            self.free_bits += 8;
        }
        self.bit_buf = 0;
        self.free_bits = 64;
    }
}

fn write_jfif_and_sof(
    out: &mut Vec<u8>,
    width: u16,
    height: u16,
    components: &[(u8, u8, u8)], // (id, hv_sampling, qtable)
    q_luma: &QTable,
    q_chroma: &QTable,
) {
    // SOI + JFIF APP0 (1:1 aspect ratio, exact `jpeg-encoder 0.7` bytes)
    out.extend_from_slice(&[
        0xFF, 0xD8, // SOI
        0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x02, 0x00, 0x00, 0x01, 0x00,
        0x01, 0x00, 0x00,
    ]);

    // SOF0 (Baseline DCT)
    let sof_len = 8 + (components.len() as u16) * 3;
    out.push(0xFF);
    out.push(0xC0);
    out.extend_from_slice(&sof_len.to_be_bytes());
    out.push(8);
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&width.to_be_bytes());
    out.push(components.len() as u8);
    for &(id, hv, qt) in components {
        out.push(id);
        out.push(hv);
        out.push(qt);
    }

    // DQT 0 (luma) + DQT 1 (chroma) — `jpeg-encoder` always emits both even for Luma
    for (dest, qt) in [(0u8, q_luma), (1u8, q_chroma)] {
        out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, dest]);
        for &z in &ZIGZAG {
            out.push(qt.raw[z as usize]);
        }
    }
}

fn write_dht(out: &mut Vec<u8>, class_dest: u8, table: &HuffTable) {
    let len = (19 + table.values.len()) as u16;
    out.push(0xFF);
    out.push(0xC4);
    out.extend_from_slice(&len.to_be_bytes());
    out.push(class_dest);
    out.extend_from_slice(&table.lengths);
    out.extend_from_slice(&table.values);
}

// ============================================================================
// Block Loaders & Scratch Buffers
// ============================================================================

#[inline]
fn load_luma_block_interior(luma: &[u8], stride: usize, bx: usize, by: usize) -> [i16; 64] {
    let mut blk = [0i16; 64];
    for r in 0..8 {
        let row = &luma[(by + r) * stride + bx..(by + r) * stride + bx + 8];
        let o = r * 8;
        for c in 0..8 {
            blk[o + c] = i16::from(row[c]) - 128;
        }
    }
    blk
}

#[inline]
fn load_luma_block_clamped(luma: &[u8], w: usize, h: usize, bx: usize, by: usize) -> [i16; 64] {
    let mut blk = [0i16; 64];
    for r in 0..8 {
        let sy = (by + r).min(h - 1);
        let row = &luma[sy * w..(sy + 1) * w];
        let o = r * 8;
        for c in 0..8 {
            let sx = (bx + c).min(w - 1);
            blk[o + c] = i16::from(row[sx]) - 128;
        }
    }
    blk
}

/// Branchless 8×`u64` SWAR test checking whether all 64 pixels in an interior 8×8 block share
/// the exact same luma byte `v`. Constant blocks have exact `fdct[0] = (v - 128) * 64` and all
/// 63 AC coefficients strictly `0`, letting FDCT, IDCT, PSNR, and Huffman skip 98% of their work.
#[inline(always)]
fn interior_block_const_val(luma: &[u8], stride: usize, bx: usize, by: usize) -> i16 {
    let base = by * stride + bx;
    let first = luma[base];
    let splat = u64::from_ne_bytes([first; 8]);
    let mut diff = 0u64;
    for r in 0..8 {
        let off = base + r * stride;
        let word = u64::from_ne_bytes(luma[off..off + 8].try_into().unwrap());
        diff |= word ^ splat;
    }
    if diff == 0 { i16::from(first) } else { -1 }
}

struct LumaFastScratch {
    fdct_blocks: Vec<[i16; 64]>,
    const_vals: Vec<i16>,
    zz_blocks: Vec<[i16; 64]>,
    last_nz: Vec<u8>,
}

struct RgbStripScratch {
    y_strip: Vec<u8>,
    cb_strip: Vec<u8>,
    cr_strip: Vec<u8>,
}

thread_local! {
    static LUMA_FAST_SCRATCH: RefCell<LumaFastScratch> = const {
        RefCell::new(LumaFastScratch {
            fdct_blocks: Vec::new(),
            const_vals: Vec::new(),
            zz_blocks: Vec::new(),
            last_nz: Vec::new(),
        })
    };
    static RGB_STRIP_SCRATCH: RefCell<RgbStripScratch> = const {
        RefCell::new(RgbStripScratch {
            y_strip: Vec::new(),
            cb_strip: Vec::new(),
            cr_strip: Vec::new(),
        })
    };
}

/// Compute exact `jpeg-encoder` FDCT for every 8×8 block of a grayscale image into `out_fdct`,
/// skipping FDCT completely on constant 8×8 interior blocks (`out_const[b] >= 0`).
fn compute_all_luma_fdct(
    luma: &[u8],
    w: usize,
    h: usize,
    out_fdct: &mut Vec<[i16; 64]>,
    out_const: &mut Vec<i16>,
) {
    let bw = w.div_ceil(8);
    let bh = h.div_ceil(8);
    let total = bw * bh;
    out_fdct.resize(total, [0i16; 64]);
    out_const.resize(total, -1);

    let full_bw = w / 8;
    let full_bh = h / 8;

    for by_i in 0..bh {
        let by = by_i * 8;
        let row_base = by_i * bw;
        let y_full = by_i < full_bh;

        let mut bx_i = 0usize;
        if y_full {
            while bx_i + 4 <= full_bw {
                let base_x = bx_i * 8;
                let c0 = interior_block_const_val(luma, w, base_x, by);
                let c1 = interior_block_const_val(luma, w, base_x + 8, by);
                let c2 = interior_block_const_val(luma, w, base_x + 16, by);
                let c3 = interior_block_const_val(luma, w, base_x + 24, by);
                out_const[row_base + bx_i] = c0;
                out_const[row_base + bx_i + 1] = c1;
                out_const[row_base + bx_i + 2] = c2;
                out_const[row_base + bx_i + 3] = c3;

                if (c0 | c1 | c2 | c3) >= 0 {
                    // All 4 blocks are constant: exact FDCT DC = (v - 128) * 64, all AC = 0!
                    let vals = [c0, c1, c2, c3];
                    for (l, &v) in vals.iter().enumerate() {
                        let dst = &mut out_fdct[row_base + bx_i + l];
                        dst.fill(0);
                        dst[0] = (v - 128) * 64;
                    }
                    bx_i += 4;
                    continue;
                }

                let mut soa = [[0i32; 4]; 64];
                for r in 0..8 {
                    let row = &luma[(by + r) * w..];
                    let o = r * 8;
                    for c in 0..8 {
                        soa[o + c] = [
                            i32::from(row[base_x + c]) - 128,
                            i32::from(row[base_x + 8 + c]) - 128,
                            i32::from(row[base_x + 16 + c]) - 128,
                            i32::from(row[base_x + 24 + c]) - 128,
                        ];
                    }
                }
                fdct_4blocks_soa(&mut soa);
                for l in 0..4 {
                    let dst = &mut out_fdct[row_base + bx_i + l];
                    for k in 0..64 {
                        dst[k] = soa[k][l] as i16;
                    }
                }
                bx_i += 4;
            }
        }

        while bx_i < bw {
            if y_full && bx_i < full_bw {
                let cv = interior_block_const_val(luma, w, bx_i * 8, by);
                out_const[row_base + bx_i] = cv;
                if cv >= 0 {
                    let dst = &mut out_fdct[row_base + bx_i];
                    dst.fill(0);
                    dst[0] = (cv - 128) * 64;
                    bx_i += 1;
                    continue;
                }
                let mut blk = load_luma_block_interior(luma, w, bx_i * 8, by);
                fdct_1block(&mut blk);
                out_fdct[row_base + bx_i] = blk;
            } else {
                out_const[row_base + bx_i] = -1;
                let mut blk = load_luma_block_clamped(luma, w, h, bx_i * 8, by);
                fdct_1block(&mut blk);
                out_fdct[row_base + bx_i] = blk;
            }
            bx_i += 1;
        }
    }
}

/// Conservative upper bound on `sq_sum` above which `psnr_from_sq_sum(sq, count) < target_db`
/// is mathematically guaranteed. Passing this as `max_sq` lets failing quality probes exit early
/// while returning the 100% exact `sq_sum` for every quality that meets or exceeds `target_db`.
#[inline]
fn max_sq_for_psnr(count: usize, target_db: f64) -> u64 {
    if count == 0 {
        return 0;
    }
    let max_mse = (255.0 * 255.0) / 10.0f64.powf(target_db / 10.0);
    ((count as f64) * max_mse).ceil() as u64 + 1
}

/// Evaluate the **exact** `zune-jpeg` decoded squared-error sum (`u64`) for a given quality `q`
/// from precomputed `fdct_blocks` (zero Huffman encode, zero Huffman decode, bit-exact `sq_sum`),
/// aborting early if `total_sq` strictly exceeds `max_sq`.
fn eval_luma_sq_sum_from_fdct(
    luma: &[u8],
    w: usize,
    h: usize,
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    q: u8,
    max_sq: u64,
) -> u64 {
    let qt = luma_qtable(q);
    let dc_recip = qt.recip[0];
    let dc_corr = qt.corr[0];
    let dc_step = i32::from(qt.raw[0]);
    let bw = w.div_ceil(8);
    let bh = h.div_ceil(8);
    let full_bw = w / 8;
    let full_bh = h / 8;

    let mut total_sq: u64 = 0;

    for by_i in 0..bh {
        let by = by_i * 8;
        let row_base = by_i * bw;
        let y_full = by_i < full_bh;
        let mut row_sq: u32 = 0;
        let mut bx_i = 0usize;

        if y_full {
            while bx_i + 4 <= full_bw {
                let c0 = const_vals[row_base + bx_i];
                let c1 = const_vals[row_base + bx_i + 1];
                let c2 = const_vals[row_base + bx_i + 2];
                let c3 = const_vals[row_base + bx_i + 3];
                let b0 = &fdct_blocks[row_base + bx_i];
                let b1 = &fdct_blocks[row_base + bx_i + 1];
                let b2 = &fdct_blocks[row_base + bx_i + 2];
                let b3 = &fdct_blocks[row_base + bx_i + 3];

                if (c0 | c1 | c2 | c3) >= 0 {
                    let dc0 = ((i32::from(quantize_coeff(i32::from(b0[0]), dc_recip, dc_corr))
                        * dc_step
                        + 1028)
                        >> 3)
                        .clamp(0, 255) as u8;
                    let dc1 = ((i32::from(quantize_coeff(i32::from(b1[0]), dc_recip, dc_corr))
                        * dc_step
                        + 1028)
                        >> 3)
                        .clamp(0, 255) as u8;
                    let dc2 = ((i32::from(quantize_coeff(i32::from(b2[0]), dc_recip, dc_corr))
                        * dc_step
                        + 1028)
                        >> 3)
                        .clamp(0, 255) as u8;
                    let dc3 = ((i32::from(quantize_coeff(i32::from(b3[0]), dc_recip, dc_corr))
                        * dc_step
                        + 1028)
                        >> 3)
                        .clamp(0, 255) as u8;
                    let d0 = (c0 as u8).abs_diff(dc0) as u32;
                    let d1 = (c1 as u8).abs_diff(dc1) as u32;
                    let d2 = (c2 as u8).abs_diff(dc2) as u32;
                    let d3 = (c3 as u8).abs_diff(dc3) as u32;
                    row_sq += 64 * (d0 * d0 + d1 * d1 + d2 * d2 + d3 * d3);
                    bx_i += 4;
                    continue;
                }

                let mut deq = [[0i32; 4]; 64];
                let mut ac_or = [0i32; 4];
                for k in 0..64 {
                    let rec = qt.recip[k];
                    let cor = qt.corr[k];
                    let step = i32::from(qt.raw[k]);
                    let q0 = i32::from(quantize_coeff(i32::from(b0[k]), rec, cor)) * step;
                    let q1 = i32::from(quantize_coeff(i32::from(b1[k]), rec, cor)) * step;
                    let q2 = i32::from(quantize_coeff(i32::from(b2[k]), rec, cor)) * step;
                    let q3 = i32::from(quantize_coeff(i32::from(b3[k]), rec, cor)) * step;
                    deq[k] = [q0, q1, q2, q3];
                    if k > 0 {
                        ac_or[0] |= q0;
                        ac_or[1] |= q1;
                        ac_or[2] |= q2;
                        ac_or[3] |= q3;
                    }
                }

                let base_x = bx_i * 8;
                if (ac_or[0] | ac_or[1] | ac_or[2] | ac_or[3]) == 0 {
                    let dc0 = ((deq[0][0].wrapping_add(1028)) >> 3).clamp(0, 255) as u8;
                    let dc1 = ((deq[0][1].wrapping_add(1028)) >> 3).clamp(0, 255) as u8;
                    let dc2 = ((deq[0][2].wrapping_add(1028)) >> 3).clamp(0, 255) as u8;
                    let dc3 = ((deq[0][3].wrapping_add(1028)) >> 3).clamp(0, 255) as u8;
                    for r in 0..8 {
                        let src_row = &luma[(by + r) * w + base_x..];
                        for c in 0..8 {
                            let d0 = src_row[c].abs_diff(dc0) as u32;
                            let d1 = src_row[8 + c].abs_diff(dc1) as u32;
                            let d2 = src_row[16 + c].abs_diff(dc2) as u32;
                            let d3 = src_row[24 + c].abs_diff(dc3) as u32;
                            row_sq += d0 * d0 + d1 * d1 + d2 * d2 + d3 * d3;
                        }
                    }
                    bx_i += 4;
                    continue;
                }

                let mut rec_px = [[0u8; 4]; 64];
                zune_idct_4blocks_soa(
                    &mut deq,
                    [ac_or[0] == 0, ac_or[1] == 0, ac_or[2] == 0, ac_or[3] == 0],
                    &mut rec_px,
                );

                for r in 0..8 {
                    let src_row = &luma[(by + r) * w + base_x..];
                    let o = r * 8;
                    for c in 0..8 {
                        let d0 = src_row[c].abs_diff(rec_px[o + c][0]) as u32;
                        let d1 = src_row[8 + c].abs_diff(rec_px[o + c][1]) as u32;
                        let d2 = src_row[16 + c].abs_diff(rec_px[o + c][2]) as u32;
                        let d3 = src_row[24 + c].abs_diff(rec_px[o + c][3]) as u32;
                        row_sq += d0 * d0 + d1 * d1 + d2 * d2 + d3 * d3;
                    }
                }
                bx_i += 4;
            }
        }

        while bx_i < bw {
            let cv = const_vals[row_base + bx_i];
            let blk = &fdct_blocks[row_base + bx_i];
            if cv >= 0 {
                let dc = ((i32::from(quantize_coeff(i32::from(blk[0]), dc_recip, dc_corr))
                    * dc_step
                    + 1028)
                    >> 3)
                    .clamp(0, 255) as u8;
                let d = (cv as u8).abs_diff(dc) as u32;
                row_sq += 64 * d * d;
                bx_i += 1;
                continue;
            }
            let mut deq = [0i32; 64];
            for k in 0..64 {
                let qv = quantize_coeff(i32::from(blk[k]), qt.recip[k], qt.corr[k]);
                deq[k] = i32::from(qv) * i32::from(qt.raw[k]);
            }
            let mut rec_px = [0u8; 64];
            zune_idct_1block(&mut deq, &mut rec_px);

            let bx = bx_i * 8;
            let valid_h = (h - by).min(8);
            let valid_w = (w - bx).min(8);
            for r in 0..valid_h {
                let src_row = &luma[(by + r) * w + bx..(by + r) * w + bx + valid_w];
                let rec_row = &rec_px[r * 8..r * 8 + valid_w];
                for (&a, &b) in src_row.iter().zip(rec_row.iter()) {
                    let d = a.abs_diff(b) as u32;
                    row_sq += d * d;
                }
            }
            bx_i += 1;
        }
        total_sq += u64::from(row_sq);
        if total_sq > max_sq {
            return total_sq;
        }
    }

    total_sq
}

#[inline]
fn psnr_from_sq_sum(sq_sum: u64, count: usize) -> f64 {
    if count == 0 || sq_sum == 0 {
        return 99.0;
    }
    let mse = sq_sum as f64 / count as f64;
    10.0 * (255.0 * 255.0 / mse).log10()
}

/// Write a grayscale JPEG from precomputed natural-order FDCT blocks, matching `jpeg-encoder 0.7`
/// bit-for-bit (`ColorType::Luma`, `SamplingFactor::F_1_1`).
#[allow(clippy::too_many_arguments)]
fn write_luma_jpeg_from_fdct(
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
    zz_blocks: &mut Vec<[i16; 64]>,
    last_nz_vec: &mut Vec<u8>,
    width: u16,
    height: u16,
    quality: u8,
    optimize_huffman: bool,
) -> Vec<u8> {
    let qt_luma = luma_qtable(quality);
    let qt_chroma = chroma_qtable(quality);
    let dc_recip = qt_luma.recip[0];
    let dc_corr = qt_luma.corr[0];
    let est = ((usize::from(width) * usize::from(height)) / 5).clamp(4096, 2 * 1024 * 1024);
    let mut out = Vec::with_capacity(est);

    if optimize_huffman {
        zz_blocks.resize(fdct_blocks.len(), [0i16; 64]);
        last_nz_vec.resize(fdct_blocks.len(), 0);
        let mut dc_freq = [0u32; 257];
        dc_freq[256] = 1;
        let mut ac_freq = [0u32; 257];
        ac_freq[256] = 1;
        let mut prev_dc = 0i16;

        for (((fdct_blk, &cv), zz), lnz_slot) in fdct_blocks
            .iter()
            .zip(const_vals.iter())
            .zip(zz_blocks.iter_mut())
            .zip(last_nz_vec.iter_mut())
        {
            if cv >= 0 {
                let dc = quantize_coeff(i32::from(fdct_blk[0]), dc_recip, dc_corr);
                zz[0] = dc;
                *lnz_slot = 0;
                let diff = dc - prev_dc;
                dc_freq[get_num_bits(diff) as usize] += 1;
                prev_dc = dc;
                ac_freq[0] += 1;
                continue;
            }

            let lnz = quantize_zigzag_tracked(fdct_blk, qt_luma, zz);
            *lnz_slot = lnz;

            let dc = zz[0];
            let diff = dc - prev_dc;
            dc_freq[get_num_bits(diff) as usize] += 1;
            prev_dc = dc;

            if lnz == 0 {
                ac_freq[0] += 1;
                continue;
            }
            let mut zero_run = 0u8;
            for &val in &zz[1..=(lnz as usize)] {
                if val == 0 {
                    zero_run += 1;
                } else {
                    while zero_run > 15 {
                        ac_freq[0xF0] += 1;
                        zero_run -= 16;
                    }
                    let sym = (zero_run << 4) | get_num_bits(val);
                    ac_freq[sym as usize] += 1;
                    zero_run = 0;
                }
            }
            if lnz < 63 {
                ac_freq[0] += 1;
            }
        }

        let dc_table = HuffTable::new_optimized(dc_freq);
        let ac_table = HuffTable::new_optimized(ac_freq);

        write_jfif_and_sof(&mut out, width, height, &[(0, 0x11, 0)], qt_luma, qt_chroma);
        write_dht(&mut out, 0x00, &dc_table);
        write_dht(&mut out, 0x10, &ac_table);
        // SOS (1 component, id=0, dc=0, ac=0)
        out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x00, 0x00, 0x00, 0x3F, 0x00]);

        let mut bw = FastBitWriter::new(&mut out);
        let mut prev_dc = 0i16;
        for (zz, &lnz) in zz_blocks.iter().zip(last_nz_vec.iter()) {
            prev_dc = bw.write_block_bounded(zz, lnz, prev_dc, &dc_table, &ac_table);
        }
        bw.finalize();
        out.extend_from_slice(&[0xFF, 0xD9]);
        return out;
    }

    let defs = default_huff_tables();
    write_jfif_and_sof(&mut out, width, height, &[(0, 0x11, 0)], qt_luma, qt_chroma);
    write_dht(&mut out, 0x00, &defs.luma_dc);
    write_dht(&mut out, 0x10, &defs.luma_ac);
    out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x00, 0x00, 0x00, 0x3F, 0x00]);

    let mut bw = FastBitWriter::new(&mut out);
    let mut prev_dc = 0i16;
    let mut zz = [0i16; 64];
    for (fdct_blk, &cv) in fdct_blocks.iter().zip(const_vals.iter()) {
        let lnz = if cv >= 0 {
            zz[0] = quantize_coeff(i32::from(fdct_blk[0]), dc_recip, dc_corr);
            0
        } else {
            quantize_zigzag_tracked(fdct_blk, qt_luma, &mut zz)
        };
        prev_dc = bw.write_block_bounded(&zz, lnz, prev_dc, &defs.luma_dc, &defs.luma_ac);
    }
    bw.finalize();
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

/// Fast bit-exact grayscale JPEG encoder matching `jpeg-encoder 0.7` (`ColorType::Luma`, `F_1_1`).
pub(crate) fn encode_luma_jpeg_fast(
    luma: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    optimize_huffman: bool,
) -> Result<Vec<u8>> {
    let w16 = u16::try_from(width).context("Image width exceeds JPEG maximum (65535)")?;
    let h16 = u16::try_from(height).context("Image height exceeds JPEG maximum (65535)")?;
    let w = width as usize;
    let h = height as usize;
    Ok(LUMA_FAST_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let LumaFastScratch {
            fdct_blocks,
            const_vals,
            zz_blocks,
            last_nz,
        } = &mut *scratch;
        compute_all_luma_fdct(luma, w, h, fdct_blocks, const_vals);
        write_luma_jpeg_from_fdct(
            fdct_blocks,
            const_vals,
            zz_blocks,
            last_nz,
            w16,
            h16,
            quality,
            optimize_huffman,
        )
    }))
}

/// Fast bit-exact single-quality grayscale JPEG encoder with `>= 33.0 dB` PSNR guard (matching
/// `encode_luma_jpeg_with_guard_into` bit-for-bit, with zero throwaway JPEG decodes).
pub(crate) fn encode_luma_jpeg_with_guard_fast(
    luma: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    is_constant: bool,
) -> Result<Option<(Vec<u8>, f64)>> {
    let w16 = u16::try_from(width).context("Image width exceeds JPEG maximum (65535)")?;
    let h16 = u16::try_from(height).context("Image height exceeds JPEG maximum (65535)")?;
    let w = width as usize;
    let h = height as usize;
    let optimize = !is_constant;
    let max_sq_33 = max_sq_for_psnr(luma.len(), 33.0);

    Ok(LUMA_FAST_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let LumaFastScratch {
            fdct_blocks,
            const_vals,
            zz_blocks,
            last_nz,
        } = &mut *scratch;
        compute_all_luma_fdct(luma, w, h, fdct_blocks, const_vals);

        let sq =
            eval_luma_sq_sum_from_fdct(luma, w, h, fdct_blocks, const_vals, quality, max_sq_33);
        let psnr = psnr_from_sq_sum(sq, luma.len());
        if psnr >= 33.0 {
            let bytes = write_luma_jpeg_from_fdct(
                fdct_blocks,
                const_vals,
                zz_blocks,
                last_nz,
                w16,
                h16,
                quality,
                optimize,
            );
            return Some((bytes, psnr));
        }
        let sq100 = eval_luma_sq_sum_from_fdct(luma, w, h, fdct_blocks, const_vals, 100, max_sq_33);
        let psnr100 = psnr_from_sq_sum(sq100, luma.len());
        if psnr100 < 33.0 {
            return None;
        }
        let bytes = write_luma_jpeg_from_fdct(
            fdct_blocks,
            const_vals,
            zz_blocks,
            last_nz,
            w16,
            h16,
            100,
            optimize,
        );
        Some((bytes, psnr100))
    }))
}

/// Zero-Huffman adaptive grayscale JPEG encoder:
/// Computes exact integer FDCT ONCE (with O(1) constant-block skipping), binary-searches the exact
/// minimum quality `q` using 4-block SoA exact `zune-jpeg` integer IDCT + early-exit squared-error
/// pruning, then encodes the winning `q` directly from the cached FDCT blocks with `last_nz`
/// bounded Huffman passes (zero second FDCT, zero throwaway encodes, zero throwaway decodes!).
///
/// Output JPEG bytes and PSNR score are **100% bit-for-bit identical** to the legacy probe loop.
pub(crate) fn encode_adaptive_luma_jpeg_fast(
    luma: &[u8],
    width: u32,
    height: u32,
) -> Result<Option<(Vec<u8>, f64)>> {
    let w16 = u16::try_from(width).context("Image width exceeds JPEG maximum (65535)")?;
    let h16 = u16::try_from(height).context("Image height exceeds JPEG maximum (65535)")?;
    let w = width as usize;
    let h = height as usize;
    let count = luma.len();
    let max_sq_345 = max_sq_for_psnr(count, 34.5);
    let max_sq_330 = max_sq_for_psnr(count, 33.0);

    // Single-FDCT CPU path with constant-block skip + early-exit 4-block SoA IDCT + zero-re-FDCT
    // bounded Huffman encode. Leaves 100% of the Metal/Vulkan/DX12 GPU queue free for the 10x+
    // GPU-accelerated 2D Radix-4 FFT rainbow eraser without command-queue contention.
    Ok(LUMA_FAST_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let LumaFastScratch {
            fdct_blocks,
            const_vals,
            zz_blocks,
            last_nz,
        } = &mut *scratch;
        compute_all_luma_fdct(luma, w, h, fdct_blocks, const_vals);

        // Sampled exact-IDCT quality predictor (~0.08 ms) so full-page verification almost always
        // finishes in 1 passing probe + 1 early-exiting failing probe (the 2-probe lower bound).
        let q_est = estimate_q_from_fdct(luma, w, h, fdct_blocks, const_vals);
        let est_score = psnr_from_sq_sum(
            eval_luma_sq_sum_from_fdct(luma, w, h, fdct_blocks, const_vals, q_est, max_sq_345),
            count,
        );
        let mut best_q: Option<(u8, f64)> = None;

        if est_score >= 34.5 {
            best_q = Some((q_est, est_score));
            let mut lo: u8 = 58;
            let mut hi: u8 = q_est.saturating_sub(1);
            for _ in 0..2 {
                if hi < lo {
                    break;
                }
                let s = psnr_from_sq_sum(
                    eval_luma_sq_sum_from_fdct(luma, w, h, fdct_blocks, const_vals, hi, max_sq_345),
                    count,
                );
                if s >= 34.5 {
                    best_q = Some((hi, s));
                    hi = hi.saturating_sub(1);
                } else {
                    lo = hi + 1;
                    break;
                }
            }
            while lo <= hi {
                let mid = lo + (hi - lo) / 2;
                let s = psnr_from_sq_sum(
                    eval_luma_sq_sum_from_fdct(
                        luma,
                        w,
                        h,
                        fdct_blocks,
                        const_vals,
                        mid,
                        max_sq_345,
                    ),
                    count,
                );
                if s >= 34.5 {
                    best_q = Some((mid, s));
                    hi = mid.saturating_sub(1);
                } else {
                    lo = mid + 1;
                }
            }
        } else {
            let mut lo: u8 = q_est.saturating_add(1);
            let mut hi: u8 = 84;
            for _ in 0..2 {
                if lo > hi {
                    break;
                }
                let s = psnr_from_sq_sum(
                    eval_luma_sq_sum_from_fdct(luma, w, h, fdct_blocks, const_vals, lo, max_sq_345),
                    count,
                );
                if s >= 34.5 {
                    best_q = Some((lo, s));
                    hi = lo.saturating_sub(1);
                    break;
                }
                lo = lo.saturating_add(1);
            }
            while lo <= hi {
                let mid = lo + (hi - lo) / 2;
                let s = psnr_from_sq_sum(
                    eval_luma_sq_sum_from_fdct(
                        luma,
                        w,
                        h,
                        fdct_blocks,
                        const_vals,
                        mid,
                        max_sq_345,
                    ),
                    count,
                );
                if s >= 34.5 {
                    best_q = Some((mid, s));
                    hi = mid.saturating_sub(1);
                } else {
                    lo = mid + 1;
                }
            }
        }

        if let Some((q, score)) = best_q {
            let bytes = write_luma_jpeg_from_fdct(
                fdct_blocks,
                const_vals,
                zz_blocks,
                last_nz,
                w16,
                h16,
                q,
                true,
            );
            return Some((bytes, score));
        }

        for q in [86u8, 90, 95, 100] {
            let s = psnr_from_sq_sum(
                eval_luma_sq_sum_from_fdct(luma, w, h, fdct_blocks, const_vals, q, max_sq_330),
                count,
            );
            if s >= 33.0 {
                let bytes = write_luma_jpeg_from_fdct(
                    fdct_blocks,
                    const_vals,
                    zz_blocks,
                    last_nz,
                    w16,
                    h16,
                    q,
                    true,
                );
                return Some((bytes, s));
            }
        }
        None
    }))
}

/// Fast sampled exact-`zune_idct_1block` quality predictor operating directly on already-computed
/// `fdct` blocks (O(1) on constant blocks; exact integer IDCT + `[0, 255]` clamping on active
/// blocks). Samples up to 384 evenly spaced interior 8×8 blocks (~0.08 ms), typically hitting
/// the exact full-page `q*` or `q* ± 1` so full-page verification needs only ~2 probes.
fn estimate_q_from_fdct(
    luma: &[u8],
    w: usize,
    h: usize,
    fdct_blocks: &[[i16; 64]],
    const_vals: &[i16],
) -> u8 {
    let bw = w.div_ceil(8);
    let full_bw = w / 8;
    let full_bh = h / 8;
    let n_full = full_bw * full_bh;
    if n_full == 0 {
        return 71;
    }
    const TARGET_SAMPLES: usize = 384;
    let step = (n_full / TARGET_SAMPLES).max(1);
    let mut lo: u8 = 58;
    let mut hi: u8 = 84;
    let mut est: u8 = 84;

    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let qt = luma_qtable(mid);
        let dc_recip = qt.recip[0];
        let dc_corr = qt.corr[0];
        let dc_step = i32::from(qt.raw[0]);

        let mut sq_err = 0u64;
        let mut sampled = 0usize;
        let mut idx = 0usize;
        while idx < n_full && sampled < TARGET_SAMPLES {
            let by_i = idx / full_bw;
            let bx_i = idx % full_bw;
            let b_idx = by_i * bw + bx_i;
            let cv = const_vals[b_idx];
            let blk = &fdct_blocks[b_idx];
            if cv >= 0 {
                let dc = ((i32::from(quantize_coeff(i32::from(blk[0]), dc_recip, dc_corr))
                    * dc_step
                    + 1028)
                    >> 3)
                    .clamp(0, 255) as u8;
                let d = (cv as u8).abs_diff(dc) as u64;
                sq_err += 64 * d * d;
            } else {
                let mut deq = [0i32; 64];
                for k in 0..64 {
                    deq[k] = i32::from(quantize_coeff(i32::from(blk[k]), qt.recip[k], qt.corr[k]))
                        * i32::from(qt.raw[k]);
                }
                let mut rec_px = [0u8; 64];
                zune_idct_1block(&mut deq, &mut rec_px);
                let bx = bx_i * 8;
                let by = by_i * 8;
                let mut b_sq = 0u32;
                for r in 0..8 {
                    let src_row = &luma[(by + r) * w + bx..(by + r) * w + bx + 8];
                    let rec_row = &rec_px[r * 8..r * 8 + 8];
                    for c in 0..8 {
                        let d = src_row[c].abs_diff(rec_row[c]) as u32;
                        b_sq += d * d;
                    }
                }
                sq_err += u64::from(b_sq);
            }
            sampled += 1;
            idx += step;
        }
        let psnr = psnr_from_sq_sum(sq_err, sampled * 64);
        if psnr >= 34.5 {
            est = mid;
            hi = mid - 1;
        } else {
            lo = mid + 1;
        }
    }
    est
}

// ============================================================================
// Fast Bit-Exact RGB Baseline JPEG Encoder (`F_2_2` & `F_1_1`, non-optimized)
// ============================================================================

#[inline(always)]
fn rgb_to_y(r: u8, g: u8, b: u8) -> u8 {
    ((19595 * i32::from(r) + 38470 * i32::from(g) + 7471 * i32::from(b) + 0x7FFF) >> 16) as u8
}

#[inline(always)]
fn rgb_to_ycbcr(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let r = i32::from(r);
    let g = i32::from(g);
    let b = i32::from(b);
    let y = (19595 * r + 38470 * g + 7471 * b + 0x7FFF) >> 16;
    let cb = (-11059 * r - 21709 * g + 32768 * b + (128 << 16) + 0x7FFF) >> 16;
    let cr = (32768 * r - 27439 * g - 5329 * b + (128 << 16) + 0x7FFF) >> 16;
    (y as u8, cb as u8, cr as u8)
}

/// Fast bit-exact baseline RGB JPEG encoder matching `jpeg-encoder 0.7` (`ColorType::Rgb`,
/// `optimize_huffman_tables = false`, `ChromaSubsamplingMethod::Nearest`, `F_2_2` or `F_1_1`).
pub(crate) fn encode_rgb_jpeg_fast(
    rgb: &[u8],
    width: u32,
    height: u32,
    quality: u8,
    sampling: SamplingFactor,
) -> Result<Vec<u8>> {
    let w16 = u16::try_from(width).context("Image width exceeds JPEG maximum (65535)")?;
    let h16 = u16::try_from(height).context("Image height exceeds JPEG maximum (65535)")?;
    let w = width as usize;
    let h = height as usize;

    let is_420 = matches!(sampling, SamplingFactor::F_2_2 | SamplingFactor::R_4_2_0);
    let is_444 = matches!(sampling, SamplingFactor::F_1_1 | SamplingFactor::R_4_4_4);
    if !is_420 && !is_444 {
        let est = (w.saturating_mul(h) / 4).clamp(4096, 4 * 1024 * 1024);
        let mut buf = Vec::with_capacity(est);
        let mut enc = jpeg_encoder::Encoder::new(&mut buf, quality);
        enc.set_sampling_factor(sampling);
        enc.set_optimized_huffman_tables(false);
        enc.encode(rgb, w16, h16, jpeg_encoder::ColorType::Rgb)?;
        return Ok(buf);
    }

    let qt_luma = luma_qtable(quality);
    let qt_chroma = chroma_qtable(quality);
    let defs = default_huff_tables();

    let est = (w.saturating_mul(h) / 4).clamp(4096, 4 * 1024 * 1024);
    let mut out = Vec::with_capacity(est);
    let y_hv = if is_420 { 0x22u8 } else { 0x11u8 };
    write_jfif_and_sof(
        &mut out,
        w16,
        h16,
        &[(0, y_hv, 0), (1, 0x11, 1), (2, 0x11, 1)],
        qt_luma,
        qt_chroma,
    );
    write_dht(&mut out, 0x00, &defs.luma_dc);
    write_dht(&mut out, 0x10, &defs.luma_ac);
    write_dht(&mut out, 0x01, &defs.chroma_dc);
    write_dht(&mut out, 0x11, &defs.chroma_ac);
    // SOS (3 components: id=0 -> 0x00, id=1 -> 0x11, id=2 -> 0x11)
    out.extend_from_slice(&[
        0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x00, 0x00, 0x01, 0x11, 0x02, 0x11, 0x00, 0x3F, 0x00,
    ]);

    let mut bw = FastBitWriter::new(&mut out);
    let mut prev_dc = [0i16; 3];
    let mut zz = [0i16; 64];

    RGB_STRIP_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let RgbStripScratch {
            y_strip,
            cb_strip,
            cr_strip,
        } = &mut *scratch;

        if is_420 {
            let mcu_cols = w.div_ceil(16);
            let mcu_rows = h.div_ceil(16);
            let buf_w = mcu_cols * 16;
            let half_w = buf_w / 2;
            y_strip.resize(buf_w * 16, 0);
            cb_strip.resize(half_w * 8, 0);
            cr_strip.resize(half_w * 8, 0);

            for my in 0..mcu_rows {
                // Convert one 16-row MCU strip directly: Y on every pixel, Cb/Cr only on even (2x, 2y).
                for r in 0..16 {
                    let sy = (my * 16 + r).min(h - 1);
                    let src_row = &rgb[sy * w * 3..(sy + 1) * w * 3];
                    let y_row = &mut y_strip[r * buf_w..(r + 1) * buf_w];
                    if r & 1 == 0 {
                        let cr_off = (r >> 1) * half_w;
                        let cb_row = &mut cb_strip[cr_off..cr_off + half_w];
                        let cr_row = &mut cr_strip[cr_off..cr_off + half_w];
                        let pairs = w / 2;
                        let (src_pairs, _) = src_row[..pairs * 6].as_chunks::<6>();
                        let (y_pairs, _) = y_row[..pairs * 2].as_chunks_mut::<2>();
                        for (((px2, yp), cbp), crp) in src_pairs
                            .iter()
                            .zip(y_pairs.iter_mut())
                            .zip(cb_row[..pairs].iter_mut())
                            .zip(cr_row[..pairs].iter_mut())
                        {
                            let (y0, cb0, cr0) = rgb_to_ycbcr(px2[0], px2[1], px2[2]);
                            yp[0] = y0;
                            *cbp = cb0;
                            *crp = cr0;
                            yp[1] = rgb_to_y(px2[3], px2[4], px2[5]);
                        }
                        if w & 1 != 0 {
                            let p0 = (w - 1) * 3;
                            let (y0, cb0, cr0) =
                                rgb_to_ycbcr(src_row[p0], src_row[p0 + 1], src_row[p0 + 2]);
                            y_row[w - 1] = y0;
                            cb_row[pairs] = cb0;
                            cr_row[pairs] = cr0;
                        }
                        // Pad right edge to multiple of 16 (matching `jpeg-encoder` pixel repetition)
                        if w < buf_w {
                            let last_p = (w - 1) * 3;
                            let (last_y, last_cb, last_cr) = rgb_to_ycbcr(
                                src_row[last_p],
                                src_row[last_p + 1],
                                src_row[last_p + 2],
                            );
                            y_row[w..buf_w].fill(last_y);
                            let first_pad_c = w.div_ceil(2);
                            cb_row[first_pad_c..half_w].fill(last_cb);
                            cr_row[first_pad_c..half_w].fill(last_cr);
                        }
                    } else {
                        for (y_dst, px) in
                            y_row[..w].iter_mut().zip(src_row.as_chunks::<3>().0.iter())
                        {
                            *y_dst = rgb_to_y(px[0], px[1], px[2]);
                        }
                        if w < buf_w {
                            let last_y = y_row[w - 1];
                            y_row[w..buf_w].fill(last_y);
                        }
                    }
                }

                // Encode pairs of 16×16 MCUs together so the 4 chroma blocks (Cb0, Cr0, Cb1, Cr1)
                // execute in a single 4-block SoA SIMD FDCT alongside each MCU's 4-block Y FDCT.
                let mut mx = 0usize;
                while mx + 1 < mcu_cols {
                    let cx0 = mx * 8;
                    let mut c_soa = [[0i32; 4]; 64];
                    for r in 0..8 {
                        let cb_r = &cb_strip[r * half_w + cx0..];
                        let cr_r = &cr_strip[r * half_w + cx0..];
                        let o = r * 8;
                        for c in 0..8 {
                            c_soa[o + c] = [
                                i32::from(cb_r[c]) - 128,
                                i32::from(cr_r[c]) - 128,
                                i32::from(cb_r[8 + c]) - 128,
                                i32::from(cr_r[8 + c]) - 128,
                            ];
                        }
                    }
                    fdct_4blocks_soa(&mut c_soa);

                    for pair_i in 0..2usize {
                        let bx0 = (mx + pair_i) * 16;
                        let mut y_soa = [[0i32; 4]; 64];
                        for r in 0..8 {
                            let row_top = &y_strip[r * buf_w + bx0..];
                            let row_bot = &y_strip[(r + 8) * buf_w + bx0..];
                            let o = r * 8;
                            for c in 0..8 {
                                y_soa[o + c] = [
                                    i32::from(row_top[c]) - 128,
                                    i32::from(row_top[8 + c]) - 128,
                                    i32::from(row_bot[c]) - 128,
                                    i32::from(row_bot[8 + c]) - 128,
                                ];
                            }
                        }
                        fdct_4blocks_soa(&mut y_soa);
                        #[allow(clippy::needless_range_loop)]
                        for l in 0..4 {
                            zz[0] = quantize_coeff(y_soa[0][l], qt_luma.recip[0], qt_luma.corr[0]);
                            let mut lnz = 0u8;
                            for zi in 1..64usize {
                                let idx = ZIGZAG[zi] as usize;
                                let qv = quantize_coeff(
                                    y_soa[idx][l],
                                    qt_luma.recip[idx],
                                    qt_luma.corr[idx],
                                );
                                zz[zi] = qv;
                                if qv != 0 {
                                    lnz = zi as u8;
                                }
                            }
                            prev_dc[0] = bw.write_block_bounded(
                                &zz,
                                lnz,
                                prev_dc[0],
                                &defs.luma_dc,
                                &defs.luma_ac,
                            );
                        }

                        let cb_lane = pair_i * 2;
                        let cr_lane = cb_lane + 1;
                        for (comp, lane) in [(1usize, cb_lane), (2usize, cr_lane)] {
                            zz[0] = quantize_coeff(
                                c_soa[0][lane],
                                qt_chroma.recip[0],
                                qt_chroma.corr[0],
                            );
                            let mut lnz = 0u8;
                            for zi in 1..64usize {
                                let idx = ZIGZAG[zi] as usize;
                                let qv = quantize_coeff(
                                    c_soa[idx][lane],
                                    qt_chroma.recip[idx],
                                    qt_chroma.corr[idx],
                                );
                                zz[zi] = qv;
                                if qv != 0 {
                                    lnz = zi as u8;
                                }
                            }
                            prev_dc[comp] = bw.write_block_bounded(
                                &zz,
                                lnz,
                                prev_dc[comp],
                                &defs.chroma_dc,
                                &defs.chroma_ac,
                            );
                        }
                    }
                    mx += 2;
                }

                if mx < mcu_cols {
                    let bx0 = mx * 16;
                    let mut y_soa = [[0i32; 4]; 64];
                    for r in 0..8 {
                        let row_top = &y_strip[r * buf_w + bx0..];
                        let row_bot = &y_strip[(r + 8) * buf_w + bx0..];
                        let o = r * 8;
                        for c in 0..8 {
                            y_soa[o + c] = [
                                i32::from(row_top[c]) - 128,
                                i32::from(row_top[8 + c]) - 128,
                                i32::from(row_bot[c]) - 128,
                                i32::from(row_bot[8 + c]) - 128,
                            ];
                        }
                    }
                    fdct_4blocks_soa(&mut y_soa);
                    #[allow(clippy::needless_range_loop)]
                    for l in 0..4 {
                        zz[0] = quantize_coeff(y_soa[0][l], qt_luma.recip[0], qt_luma.corr[0]);
                        let mut lnz = 0u8;
                        for zi in 1..64usize {
                            let idx = ZIGZAG[zi] as usize;
                            let qv = quantize_coeff(
                                y_soa[idx][l],
                                qt_luma.recip[idx],
                                qt_luma.corr[idx],
                            );
                            zz[zi] = qv;
                            if qv != 0 {
                                lnz = zi as u8;
                            }
                        }
                        prev_dc[0] = bw.write_block_bounded(
                            &zz,
                            lnz,
                            prev_dc[0],
                            &defs.luma_dc,
                            &defs.luma_ac,
                        );
                    }

                    let cx0 = mx * 8;
                    let mut cb_blk = load_luma_block_interior(cb_strip, half_w, cx0, 0);
                    fdct_1block(&mut cb_blk);
                    let lnz_cb = quantize_zigzag_tracked(&cb_blk, qt_chroma, &mut zz);
                    prev_dc[1] = bw.write_block_bounded(
                        &zz,
                        lnz_cb,
                        prev_dc[1],
                        &defs.chroma_dc,
                        &defs.chroma_ac,
                    );

                    let mut cr_blk = load_luma_block_interior(cr_strip, half_w, cx0, 0);
                    fdct_1block(&mut cr_blk);
                    let lnz_cr = quantize_zigzag_tracked(&cr_blk, qt_chroma, &mut zz);
                    prev_dc[2] = bw.write_block_bounded(
                        &zz,
                        lnz_cr,
                        prev_dc[2],
                        &defs.chroma_dc,
                        &defs.chroma_ac,
                    );
                }
            }
        } else {
            // 4:4:4 (`F_1_1`)
            let mcu_cols = w.div_ceil(8);
            let mcu_rows = h.div_ceil(8);
            let buf_w = mcu_cols * 8;
            y_strip.resize(buf_w * 8, 0);
            cb_strip.resize(buf_w * 8, 0);
            cr_strip.resize(buf_w * 8, 0);

            for my in 0..mcu_rows {
                for r in 0..8 {
                    let sy = (my * 8 + r).min(h - 1);
                    let src_row = &rgb[sy * w * 3..(sy + 1) * w * 3];
                    let off = r * buf_w;
                    let y_row = &mut y_strip[off..off + buf_w];
                    let cb_row = &mut cb_strip[off..off + buf_w];
                    let cr_row = &mut cr_strip[off..off + buf_w];
                    for (x, px) in src_row.as_chunks::<3>().0.iter().enumerate() {
                        let (y, cb, cr) = rgb_to_ycbcr(px[0], px[1], px[2]);
                        y_row[x] = y;
                        cb_row[x] = cb;
                        cr_row[x] = cr;
                    }
                    let ly = y_row[w - 1];
                    let lcb = cb_row[w - 1];
                    let lcr = cr_row[w - 1];
                    y_row[w..buf_w].fill(ly);
                    cb_row[w..buf_w].fill(lcb);
                    cr_row[w..buf_w].fill(lcr);
                }

                for mx in 0..mcu_cols {
                    let bx = mx * 8;
                    let mut soa = [[0i32; 4]; 64];
                    for r in 0..8 {
                        let off = r * buf_w + bx;
                        let o = r * 8;
                        for c in 0..8 {
                            soa[o + c] = [
                                i32::from(y_strip[off + c]) - 128,
                                i32::from(cb_strip[off + c]) - 128,
                                i32::from(cr_strip[off + c]) - 128,
                                0,
                            ];
                        }
                    }
                    fdct_4blocks_soa(&mut soa);

                    zz[0] = quantize_coeff(soa[0][0], qt_luma.recip[0], qt_luma.corr[0]);
                    let mut lnz = 0u8;
                    for zi in 1..64usize {
                        let idx = ZIGZAG[zi] as usize;
                        let qv = quantize_coeff(soa[idx][0], qt_luma.recip[idx], qt_luma.corr[idx]);
                        zz[zi] = qv;
                        if qv != 0 {
                            lnz = zi as u8;
                        }
                    }
                    prev_dc[0] =
                        bw.write_block_bounded(&zz, lnz, prev_dc[0], &defs.luma_dc, &defs.luma_ac);

                    zz[0] = quantize_coeff(soa[0][1], qt_chroma.recip[0], qt_chroma.corr[0]);
                    let mut lnz_cb = 0u8;
                    for zi in 1..64usize {
                        let idx = ZIGZAG[zi] as usize;
                        let qv =
                            quantize_coeff(soa[idx][1], qt_chroma.recip[idx], qt_chroma.corr[idx]);
                        zz[zi] = qv;
                        if qv != 0 {
                            lnz_cb = zi as u8;
                        }
                    }
                    prev_dc[1] = bw.write_block_bounded(
                        &zz,
                        lnz_cb,
                        prev_dc[1],
                        &defs.chroma_dc,
                        &defs.chroma_ac,
                    );

                    zz[0] = quantize_coeff(soa[0][2], qt_chroma.recip[0], qt_chroma.corr[0]);
                    let mut lnz_cr = 0u8;
                    for zi in 1..64usize {
                        let idx = ZIGZAG[zi] as usize;
                        let qv =
                            quantize_coeff(soa[idx][2], qt_chroma.recip[idx], qt_chroma.corr[idx]);
                        zz[zi] = qv;
                        if qv != 0 {
                            lnz_cr = zi as u8;
                        }
                    }
                    prev_dc[2] = bw.write_block_bounded(
                        &zz,
                        lnz_cr,
                        prev_dc[2],
                        &defs.chroma_dc,
                        &defs.chroma_ac,
                    );
                }
            }
        }
    });

    bw.finalize();
    out.extend_from_slice(&[0xFF, 0xD9]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zune_jpeg::{
        JpegDecoder,
        zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
    };

    fn make_pattern_luma(w: usize, h: usize) -> Vec<u8> {
        let mut out = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                let v = if (x / 17 + y / 23) % 5 == 0 {
                    255
                } else if (x ^ y) & 1 == 0 {
                    ((x * 13 + y * 7) % 256) as u8
                } else {
                    ((x.wrapping_mul(31) ^ y.wrapping_mul(17)) & 0xFF) as u8
                };
                out[y * w + x] = v;
            }
        }
        out
    }

    fn ref_encode_luma(luma: &[u8], w: u16, h: u16, q: u8, opt: bool) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut enc = jpeg_encoder::Encoder::new(&mut buf, q);
        enc.set_sampling_factor(SamplingFactor::F_1_1);
        enc.set_optimized_huffman_tables(opt);
        enc.encode(luma, w, h, jpeg_encoder::ColorType::Luma)
            .unwrap();
        buf
    }

    fn ref_encode_rgb(rgb: &[u8], w: u16, h: u16, q: u8, samp: SamplingFactor) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut enc = jpeg_encoder::Encoder::new(&mut buf, q);
        enc.set_sampling_factor(samp);
        enc.set_optimized_huffman_tables(false);
        enc.encode(rgb, w, h, jpeg_encoder::ColorType::Rgb).unwrap();
        buf
    }

    fn ref_zune_sq_sum(luma: &[u8], jpeg: &[u8]) -> u64 {
        let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::Luma);
        let mut dec = JpegDecoder::new_with_options(ZCursor::new(jpeg), opts);
        let decoded = dec.decode().unwrap();
        assert_eq!(decoded.len(), luma.len());
        luma.iter()
            .zip(decoded.iter())
            .map(|(&a, &b)| {
                let d = a.abs_diff(b) as u64;
                d * d
            })
            .sum()
    }

    #[test]
    fn luma_encoder_and_psnr_oracle_are_bit_identical_to_reference() {
        // Verify constant-block shortcut matches exact integer FDCT for all 256 byte values.
        for v in 0..=255u8 {
            let mut blk = [i16::from(v) - 128; 64];
            fdct_1block(&mut blk);
            assert_eq!(blk[0], (i16::from(v) - 128) * 64);
            assert!(blk[1..].iter().all(|&c| c == 0));
        }

        for &(w, h) in &[
            (1usize, 1usize),
            (7, 9),
            (16, 16),
            (33, 29),
            (106, 83),
            (128, 96),
        ] {
            let mut luma = make_pattern_luma(w, h);
            // Also inject constant 8x8 white & dark blocks to exercise the constant-block fast path
            if w >= 64 && h >= 64 {
                for y in 8..40 {
                    for x in 8..40 {
                        luma[y * w + x] = 255;
                    }
                }
            }
            let mut fdct = Vec::new();
            let mut const_vals = Vec::new();
            compute_all_luma_fdct(&luma, w, h, &mut fdct, &mut const_vals);

            for &q in &[58u8, 65, 72, 84, 90, 100] {
                for &opt in &[false, true] {
                    let ref_jpg = ref_encode_luma(&luma, w as u16, h as u16, q, opt);
                    let fast_jpg =
                        encode_luma_jpeg_fast(&luma, w as u32, h as u32, q, opt).unwrap();
                    assert_eq!(
                        fast_jpg, ref_jpg,
                        "Luma JPEG mismatch for {w}x{h} q={q} opt={opt}"
                    );
                }
                let ref_jpg = ref_encode_luma(&luma, w as u16, h as u16, q, false);
                let ref_sq = ref_zune_sq_sum(&luma, &ref_jpg);
                let fast_sq =
                    eval_luma_sq_sum_from_fdct(&luma, w, h, &fdct, &const_vals, q, u64::MAX);
                assert_eq!(fast_sq, ref_sq, "PSNR sq_sum mismatch for {w}x{h} q={q}");
            }
        }
    }

    #[test]
    fn rgb_encoder_is_bit_identical_to_reference() {
        for &(w, h) in &[
            (1usize, 1usize),
            (7, 9),
            (15, 17),
            (16, 16),
            (33, 29),
            (64, 48),
        ] {
            let mut rgb = vec![0u8; w * h * 3];
            for y in 0..h {
                for x in 0..w {
                    let i = (y * w + x) * 3;
                    rgb[i] = ((x * 7 + y * 3) % 256) as u8;
                    rgb[i + 1] = (((x * 11) ^ (y * 5)) & 0xFF) as u8;
                    rgb[i + 2] = ((x + y * 13) % 256) as u8;
                }
            }
            for &samp in &[SamplingFactor::F_2_2, SamplingFactor::F_1_1] {
                for &q in &[75u8, 88, 90, 95, 100] {
                    let ref_jpg = ref_encode_rgb(&rgb, w as u16, h as u16, q, samp);
                    let fast_jpg = encode_rgb_jpeg_fast(&rgb, w as u32, h as u32, q, samp).unwrap();
                    assert_eq!(
                        fast_jpg, ref_jpg,
                        "RGB JPEG mismatch for {w}x{h} q={q} samp={samp:?}"
                    );
                }
            }
        }
    }
}
