//! Hardware SIMD (`aarch64` NEON + portable fallback) kernels for `fast_jpeg` RGB encoding:
//! - 4-block SoA block loading (`u8 -> i32 - 128` transposed into `[[i32; 4]; 64]`)
//! - 4-block simultaneous quantization + zigzag + `u64` non-zero bitmask + exact Parseval MSE
//! - 4:2:0 nearest-neighbor chroma subsampling error accumulator.

use super::tables::{QTable, ZIGZAG, quantize_coeff};

/// Load 4 contiguous 8-byte row segments from `(r0, r1, r2, r3)` as `i32 - 128` into `soa[o..o+8]`.
#[inline(always)]
pub(super) fn load_4rows_to_soa(r0: &[u8], r1: &[u8], r2: &[u8], r3: &[u8], dst: &mut [[i32; 4]]) {
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: `r0..r3` have >= 8 bytes and `dst` has >= 8 elements (verified by caller).
        unsafe { load_4rows_to_soa_neon(r0, r1, r2, r3, dst) };
    }
    #[cfg(not(target_arch = "aarch64"))]
    for c in 0..8 {
        dst[c] = [
            i32::from(r0[c]) - 128,
            i32::from(r1[c]) - 128,
            i32::from(r2[c]) - 128,
            i32::from(r3[c]) - 128,
        ];
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn load_4rows_to_soa_neon(r0: &[u8], r1: &[u8], r2: &[u8], r3: &[u8], dst: &mut [[i32; 4]]) {
    use std::arch::aarch64::*;
    unsafe {
        let bias = vdupq_n_s32(128);
        let a = vmovl_u8(vld1_u8(r0.as_ptr()));
        let b = vmovl_u8(vld1_u8(r1.as_ptr()));
        let c = vmovl_u8(vld1_u8(r2.as_ptr()));
        let d = vmovl_u8(vld1_u8(r3.as_ptr()));

        let a_lo = vsubq_s32(vreinterpretq_s32_u32(vmovl_u16(vget_low_u16(a))), bias);
        let b_lo = vsubq_s32(vreinterpretq_s32_u32(vmovl_u16(vget_low_u16(b))), bias);
        let c_lo = vsubq_s32(vreinterpretq_s32_u32(vmovl_u16(vget_low_u16(c))), bias);
        let d_lo = vsubq_s32(vreinterpretq_s32_u32(vmovl_u16(vget_low_u16(d))), bias);

        // 4x4 transpose of (a_lo, b_lo, c_lo, d_lo) -> dst[0..4]
        let t0 = vzip1q_s32(a_lo, c_lo);
        let t1 = vzip2q_s32(a_lo, c_lo);
        let t2 = vzip1q_s32(b_lo, d_lo);
        let t3 = vzip2q_s32(b_lo, d_lo);
        vst1q_s32(dst[0].as_mut_ptr(), vzip1q_s32(t0, t2));
        vst1q_s32(dst[1].as_mut_ptr(), vzip2q_s32(t0, t2));
        vst1q_s32(dst[2].as_mut_ptr(), vzip1q_s32(t1, t3));
        vst1q_s32(dst[3].as_mut_ptr(), vzip2q_s32(t1, t3));

        let a_hi = vsubq_s32(vreinterpretq_s32_u32(vmovl_u16(vget_high_u16(a))), bias);
        let b_hi = vsubq_s32(vreinterpretq_s32_u32(vmovl_u16(vget_high_u16(b))), bias);
        let c_hi = vsubq_s32(vreinterpretq_s32_u32(vmovl_u16(vget_high_u16(c))), bias);
        let d_hi = vsubq_s32(vreinterpretq_s32_u32(vmovl_u16(vget_high_u16(d))), bias);

        let u0 = vzip1q_s32(a_hi, c_hi);
        let u1 = vzip2q_s32(a_hi, c_hi);
        let u2 = vzip1q_s32(b_hi, d_hi);
        let u3 = vzip2q_s32(b_hi, d_hi);
        vst1q_s32(dst[4].as_mut_ptr(), vzip1q_s32(u0, u2));
        vst1q_s32(dst[5].as_mut_ptr(), vzip2q_s32(u0, u2));
        vst1q_s32(dst[6].as_mut_ptr(), vzip1q_s32(u1, u3));
        vst1q_s32(dst[7].as_mut_ptr(), vzip2q_s32(u1, u3));
    }
}

/// Quantize all 4 blocks of a 4-block SoA FDCT simultaneously in zigzag order, returning
/// `(nz_masks, parseval_sq_err_64x_per_lane)`. Bit-exact to `jpeg-encoder 0.7`!
#[inline(always)]
pub(super) fn quantize_4blocks_soa<const TRACK_ERR: bool>(
    soa: &[[i32; 4]; 64],
    qt: &QTable,
    zz: &mut [[i16; 64]; 4],
) -> ([u64; 4], [u64; 4]) {
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: `aarch64` always supports NEON; all arrays have fixed length 64/4.
        unsafe { quantize_4blocks_soa_neon::<TRACK_ERR>(soa, qt, zz) }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut masks = [0u64; 4];
        let mut errs = [0u64; 4];
        for zi in 0..64usize {
            let idx = ZIGZAG[zi] as usize;
            let recip = qt.recip[idx];
            let corr = qt.corr[idx];
            let step8 = i32::from(qt.raw[idx]) << 3;
            let bit = 1u64 << zi;
            let vals = soa[idx];
            for l in 0..4 {
                let qv = quantize_coeff(vals[l], recip, corr);
                zz[l][zi] = qv;
                if qv != 0 {
                    masks[l] |= bit;
                }
                if TRACK_ERR {
                    let e = vals[l] - i32::from(qv) * step8;
                    errs[l] += (e as i64 * e as i64) as u64;
                }
            }
        }
        (masks, errs)
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn quantize_4blocks_soa_neon<const TRACK_ERR: bool>(
    soa: &[[i32; 4]; 64],
    qt: &QTable,
    zz: &mut [[i16; 64]; 4],
) -> ([u64; 4], [u64; 4]) {
    use std::arch::aarch64::*;
    let mut masks = [0u64; 4];
    unsafe {
        let mut err_lo = vdupq_n_s64(0);
        let mut err_hi = vdupq_n_s64(0);
        for zi in 0..64usize {
            let idx = *ZIGZAG.get_unchecked(zi) as usize;
            let c = vld1q_s32(soa.get_unchecked(idx).as_ptr());
            let abs_c = vabsq_s32(c);
            let corr = vdupq_n_s32(*qt.corr.get_unchecked(idx));
            let recip = vdupq_n_s32(*qt.recip.get_unchecked(idx));
            let prod = vshrq_n_s32::<15>(vmulq_s32(vaddq_s32(abs_c, corr), recip));
            if zi > 0 && vmaxvq_u32(vreinterpretq_u32_s32(prod)) == 0 {
                if TRACK_ERR {
                    let c_lo = vget_low_s32(c);
                    let c_hi = vget_high_s32(c);
                    err_lo = vmlal_s32(err_lo, c_lo, c_lo);
                    err_hi = vmlal_s32(err_hi, c_hi, c_hi);
                }
                continue;
            }
            let sign = vshrq_n_s32::<31>(c);
            let q = vsubq_s32(veorq_s32(prod, sign), sign);

            let q0 = vgetq_lane_s32::<0>(q) as i16;
            let q1 = vgetq_lane_s32::<1>(q) as i16;
            let q2 = vgetq_lane_s32::<2>(q) as i16;
            let q3 = vgetq_lane_s32::<3>(q) as i16;
            *zz[0].get_unchecked_mut(zi) = q0;
            *zz[1].get_unchecked_mut(zi) = q1;
            *zz[2].get_unchecked_mut(zi) = q2;
            *zz[3].get_unchecked_mut(zi) = q3;

            let bit = 1u64 << zi;
            masks[0] |= u64::from(q0 != 0).wrapping_neg() & bit;
            masks[1] |= u64::from(q1 != 0).wrapping_neg() & bit;
            masks[2] |= u64::from(q2 != 0).wrapping_neg() & bit;
            masks[3] |= u64::from(q3 != 0).wrapping_neg() & bit;

            if TRACK_ERR {
                let step8 = vdupq_n_s32(i32::from(*qt.raw.get_unchecked(idx)) << 3);
                let e = vsubq_s32(c, vmulq_s32(q, step8));
                let e_lo = vget_low_s32(e);
                let e_hi = vget_high_s32(e);
                err_lo = vmlal_s32(err_lo, e_lo, e_lo);
                err_hi = vmlal_s32(err_hi, e_hi, e_hi);
            }
        }
        let errs = if TRACK_ERR {
            [
                vgetq_lane_s64::<0>(err_lo) as u64,
                vgetq_lane_s64::<1>(err_lo) as u64,
                vgetq_lane_s64::<0>(err_hi) as u64,
                vgetq_lane_s64::<1>(err_hi) as u64,
            ]
        } else {
            [0u64; 4]
        };
        (masks, errs)
    }
}

/// Quantize a single 8×8 natural-order FDCT block in zigzag order, returning `(nz_mask, err_64x)`.
#[inline(always)]
pub(super) fn quantize_1block_masked<const TRACK_ERR: bool>(
    fdct_nat: &[i16; 64],
    qt: &QTable,
    out_zz: &mut [i16; 64],
) -> (u64, u64) {
    let mut nz_mask = 0u64;
    let mut err_sq = 0u64;
    for zi in 0..64usize {
        let idx = ZIGZAG[zi] as usize;
        let c = i32::from(fdct_nat[idx]);
        let qv = quantize_coeff(c, qt.recip[idx], qt.corr[idx]);
        out_zz[zi] = qv;
        if qv != 0 {
            nz_mask |= 1u64 << zi;
        }
        if TRACK_ERR {
            let e = c - i32::from(qv) * (i32::from(qt.raw[idx]) << 3);
            err_sq += (e as i64 * e as i64) as u64;
        }
    }
    (nz_mask, err_sq)
}

/// Accumulate exact 4:2:0 nearest-neighbor chroma subsampling RGB squared error on one 2-row band
/// (`row0` even, `row1` odd) using the identity `Δc = (c00 - y00) - (c - y)`.
#[inline]
pub(super) fn accum_420_subsample_err_band(
    src0: &[u8],
    src1: &[u8],
    y0: &[u8],
    y1: &[u8],
    pairs: usize,
) -> u64 {
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: `aarch64` always supports NEON; slice bounds verified inside.
        unsafe { accum_420_subsample_err_band_neon(src0, src1, y0, y1, pairs) }
    }
    #[cfg(not(target_arch = "aarch64"))]
    accum_420_subsample_err_band_scalar(src0, src1, y0, y1, 0, pairs)
}

#[inline]
fn accum_420_subsample_err_band_scalar(
    src0: &[u8],
    src1: &[u8],
    y0: &[u8],
    y1: &[u8],
    start: usize,
    pairs: usize,
) -> u64 {
    let mut sq = 0u64;
    for p in start..pairs {
        let x0 = p * 2;
        let o0 = x0 * 3;
        let anchor_y = i32::from(y0[x0]);
        let dr0 = i32::from(src0[o0]) - anchor_y;
        let dg0 = i32::from(src0[o0 + 1]) - anchor_y;
        let db0 = i32::from(src0[o0 + 2]) - anchor_y;

        let o1 = o0 + 3;
        let y10 = i32::from(y0[x0 + 1]);
        let er = dr0 - (i32::from(src0[o1]) - y10);
        let eg = dg0 - (i32::from(src0[o1 + 1]) - y10);
        let eb = db0 - (i32::from(src0[o1 + 2]) - y10);
        sq += (er * er + eg * eg + eb * eb) as u64;

        let y01 = i32::from(y1[x0]);
        let er = dr0 - (i32::from(src1[o0]) - y01);
        let eg = dg0 - (i32::from(src1[o0 + 1]) - y01);
        let eb = db0 - (i32::from(src1[o0 + 2]) - y01);
        sq += (er * er + eg * eg + eb * eb) as u64;

        let y11 = i32::from(y1[x0 + 1]);
        let er = dr0 - (i32::from(src1[o1]) - y11);
        let eg = dg0 - (i32::from(src1[o1 + 1]) - y11);
        let eb = db0 - (i32::from(src1[o1 + 2]) - y11);
        sq += (er * er + eg * eg + eb * eb) as u64;
    }
    sq
}

#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn accum_420_subsample_err_band_neon(
    src0: &[u8],
    src1: &[u8],
    y0: &[u8],
    y1: &[u8],
    pairs: usize,
) -> u64 {
    use std::arch::aarch64::*;
    let mut total: u64 = 0;
    let mut p = 0usize;
    unsafe {
        let mut acc = vdupq_n_u32(0);
        let mut iters_since_flush = 0u32;
        let sq_add = |acc: &mut uint32x4_t, d: int16x8_t| {
            let ad = vreinterpretq_s16_u16(vreinterpretq_u16_s16(vabsq_s16(d)));
            let lo = vget_low_s16(ad);
            let hi = vget_high_s16(ad);
            *acc = vaddq_u32(*acc, vreinterpretq_u32_s32(vmull_s16(lo, lo)));
            *acc = vaddq_u32(*acc, vreinterpretq_u32_s32(vmull_s16(hi, hi)));
        };
        while p + 8 <= pairs {
            let x = p * 2;
            let o = x * 3;
            let rgb0 = vld3q_u8(src0.as_ptr().add(o));
            let rgb1 = vld3q_u8(src1.as_ptr().add(o));
            let yv0 = vld2_u8(y0.as_ptr().add(x));
            let yv1 = vld2_u8(y1.as_ptr().add(x));
            let y00 = vreinterpretq_s16_u16(vmovl_u8(yv0.0));
            let y10 = vreinterpretq_s16_u16(vmovl_u8(yv0.1));
            let y01 = vreinterpretq_s16_u16(vmovl_u8(yv1.0));
            let y11 = vreinterpretq_s16_u16(vmovl_u8(yv1.1));

            for (ch0, ch1) in [(rgb0.0, rgb1.0), (rgb0.1, rgb1.1), (rgb0.2, rgb1.2)] {
                let p0 = vuzpq_u8(ch0, ch0);
                let c00 = vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(p0.0)));
                let c10 = vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(p0.1)));
                let p1 = vuzpq_u8(ch1, ch1);
                let c01 = vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(p1.0)));
                let c11 = vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(p1.1)));

                let anchor = vsubq_s16(c00, y00);
                sq_add(&mut acc, vsubq_s16(anchor, vsubq_s16(c10, y10)));
                sq_add(&mut acc, vsubq_s16(anchor, vsubq_s16(c01, y01)));
                sq_add(&mut acc, vsubq_s16(anchor, vsubq_s16(c11, y11)));
            }

            p += 8;
            iters_since_flush += 1;
            if iters_since_flush >= 256 {
                total += vaddlvq_u32(acc);
                acc = vdupq_n_u32(0);
                iters_since_flush = 0;
            }
        }
        total += vaddlvq_u32(acc);
    }
    if p < pairs {
        total += accum_420_subsample_err_band_scalar(src0, src1, y0, y1, p, pairs);
    }
    total
}

/// Fast ~0.05 ms strided + exact NEON 4:2:0 chroma-subsampling precheck: returns `true` iff
/// 4:2:0 subsampling alone already incurs `> 26.5 dB` worst-case nearest-neighbor error (guaranteed
/// `< 32.5 dB` even after fancy bilinear upsampling), letting sharp digital comics jump straight
/// to single-pass 4:4:4 without wasting a 4:2:0 encode + re-decode.
pub fn chroma_420_subsampling_too_lossy(rgb: &[u8], width: u32, height: u32) -> bool {
    let (w, h) = (width as usize, height as usize);
    let pairs = w / 2;
    let row_pairs = h / 2;
    if pairs < 8 || row_pairs < 8 || rgb.len() < w * h * 3 {
        return false;
    }
    let row_stride = w * 3;
    let mut y0 = vec![0u8; w];
    let mut y1 = vec![0u8; w];

    let step = (row_pairs / 64).max(1);
    let mut sample_sq: u64 = 0;
    let mut sampled_bands: u64 = 0;
    for ry in (0..row_pairs).step_by(step) {
        let s0 = &rgb[(ry * 2) * row_stride..(ry * 2 + 1) * row_stride];
        let s1 = &rgb[(ry * 2 + 1) * row_stride..(ry * 2 + 2) * row_stride];
        crate::simd::rgb_to_y_row_simd(s0, &mut y0);
        crate::simd::rgb_to_y_row_simd(s1, &mut y1);
        sample_sq += accum_420_subsample_err_band(s0, s1, &y0, &y1, pairs);
        sampled_bands += 1;
    }
    let sample_ch = sampled_bands * (pairs as u64) * 2 * 2 * 3;
    if sample_ch == 0 || (sample_sq as f64 / sample_ch as f64) < 95.0 {
        return false;
    }

    let mut total_sq: u64 = 0;
    for ry in 0..row_pairs {
        let s0 = &rgb[(ry * 2) * row_stride..(ry * 2 + 1) * row_stride];
        let s1 = &rgb[(ry * 2 + 1) * row_stride..(ry * 2 + 2) * row_stride];
        crate::simd::rgb_to_y_row_simd(s0, &mut y0);
        crate::simd::rgb_to_y_row_simd(s1, &mut y1);
        total_sq += accum_420_subsample_err_band(s0, s1, &y0, &y1, pairs);
    }
    let total_ch = (w as f64) * (h as f64) * 3.0;
    (total_sq as f64) / total_ch > 146.0
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn encode_420_y_quad<const TRACK_PSNR: bool>(
    y_strip: &[u8],
    buf_w: usize,
    bx0: usize,
    qt_luma: &QTable,
    zz4: &mut [[i16; 64]; 4],
    bw: &mut super::huffman::FastBitWriter<'_>,
    prev_dc: &mut i16,
    defs: &super::huffman::DefaultHuffTables,
) -> u64 {
    let mut y_soa = [[0i32; 4]; 64];
    for r in 0..8 {
        let row_top = &y_strip[r * buf_w + bx0..];
        let row_bot = &y_strip[(r + 8) * buf_w + bx0..];
        load_4rows_to_soa(
            row_top,
            &row_top[8..],
            row_bot,
            &row_bot[8..],
            &mut y_soa[r * 8..r * 8 + 8],
        );
    }
    super::fdct::fdct_4blocks_soa(&mut y_soa);
    let (y_masks, y_errs) = quantize_4blocks_soa::<TRACK_PSNR>(&y_soa, qt_luma, zz4);
    for l in 0..4 {
        *prev_dc =
            bw.write_block_masked(&zz4[l], y_masks[l], *prev_dc, &defs.luma_dc, &defs.luma_ac);
    }
    y_errs[0] + y_errs[1] + y_errs[2] + y_errs[3]
}

#[inline(always)]
pub(super) fn load_444_plane_soa(plane: &[u8], buf_w: usize, bx: usize) -> [[i32; 4]; 64] {
    let mut soa = [[0i32; 4]; 64];
    for r in 0..8 {
        let row = &plane[r * buf_w + bx..];
        load_4rows_to_soa(
            row,
            &row[8..],
            &row[16..],
            &row[24..],
            &mut soa[r * 8..r * 8 + 8],
        );
    }
    soa
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn encode_single_plane_block<const TRACK_PSNR: bool>(
    plane: &[u8],
    stride: usize,
    x0: usize,
    qt: &QTable,
    zz1: &mut [i16; 64],
    bw: &mut super::huffman::FastBitWriter<'_>,
    prev_dc: &mut i16,
    dc_tbl: &super::huffman::HuffTable,
    ac_tbl: &super::huffman::HuffTable,
) -> u64 {
    let mut blk = super::luma_psnr::load_luma_block_interior(plane, stride, x0, 0);
    super::fdct::fdct_1block(&mut blk);
    let (mask, err) = quantize_1block_masked::<TRACK_PSNR>(&blk, qt, zz1);
    *prev_dc = bw.write_block_masked(zz1, mask, *prev_dc, dc_tbl, ac_tbl);
    err
}
