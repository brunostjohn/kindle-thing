//! Cross-platform SIMD dispatch + bit-exact portable scalar fallbacks for next-gen
//! compression kernels (PNG `Average` filter, custom 2-bit palette packing, 2×2 box-averaged
//! 4:2:0 RGB->YCbCr, and 8×8 luma spatial activity profiling).

use super::scalar::{rgb_to_y_px, rgb_to_ycbcr_px};

/// Bit-exact PNG `Average` scanline filter (`filter=3`) + signed-byte SAD score.
#[inline]
pub(crate) fn png_filter_avg_row_simd(cur: &[u8], prev: &[u8], out_avg: &mut [u8]) -> u64 {
    #[cfg(target_arch = "aarch64")]
    {
        super::neon_compress::png_filter_avg_row_neon(cur, prev, out_avg)
    }
    #[cfg(target_arch = "x86_64")]
    {
        super::x86::png_filter_avg_row_x86(cur, prev, out_avg)
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        png_filter_avg_row_scalar(cur, prev, out_avg)
    }
}

pub(crate) fn png_filter_avg_row_scalar(cur: &[u8], prev: &[u8], out_avg: &mut [u8]) -> u64 {
    let mut score = 0u64;
    let mut left = 0u8;
    for x in 0..cur.len() {
        let pred = ((u16::from(left) + u16::from(prev[x])) >> 1) as u8;
        let d = cur[x].wrapping_sub(pred);
        out_avg[x] = d;
        score += u64::from((d as i8).unsigned_abs());
        left = cur[x];
    }
    score
}

/// Bit-exact custom-threshold 2-bit MSB-first packer (`thresholds = [t0, t1, t2]`).
#[inline]
pub(crate) fn quantize_2bit_thresh_row_simd(
    row: &[u8],
    thresholds: [u8; 3],
    dst_packed: &mut [u8],
) {
    #[cfg(target_arch = "aarch64")]
    {
        super::neon_compress::quantize_2bit_thresh_row_neon(row, thresholds, dst_packed);
    }
    #[cfg(target_arch = "x86_64")]
    {
        super::x86::quantize_2bit_thresh_row_x86(row, thresholds, dst_packed);
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        quantize_2bit_thresh_row_scalar(row, thresholds, dst_packed);
    }
}

pub(crate) fn quantize_2bit_thresh_row_scalar(
    row: &[u8],
    thresholds: [u8; 3],
    dst_packed: &mut [u8],
) {
    let row_bytes = row.len().div_ceil(4);
    dst_packed[..row_bytes].fill(0);
    for (x, &v) in row.iter().enumerate() {
        let q = u8::from(v >= thresholds[0])
            + u8::from(v >= thresholds[1])
            + u8::from(v >= thresholds[2]);
        dst_packed[x >> 2] |= q << (6 - ((x & 3) * 2));
    }
}

/// Bit-exact 2×2 box-averaged 4:2:0 RGB -> (Y0, Y1, half-res Cb, half-res Cr).
#[inline]
pub(crate) fn rgb_to_ycbcr_420_box_simd(
    rgb0: &[u8],
    rgb1: &[u8],
    y0: &mut [u8],
    y1: &mut [u8],
    cb_out: &mut [u8],
    cr_out: &mut [u8],
) {
    #[cfg(target_arch = "aarch64")]
    {
        super::neon_compress::rgb_to_ycbcr_420_box_neon(rgb0, rgb1, y0, y1, cb_out, cr_out);
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        rgb_to_ycbcr_420_box_scalar(rgb0, rgb1, y0, y1, cb_out, cr_out);
    }
}

pub(crate) fn rgb_to_ycbcr_420_box_scalar(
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
    for p in 0..pairs {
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
    }
}

/// Fast 8×8 interior luma block spatial activity profiler:
/// returns `(min_v, max_v, total_hv_grad_sum, bimodal_extreme_count)`.
#[inline(always)]
pub(crate) fn luma_block_activity_8x8_simd(
    luma: &[u8],
    stride: usize,
    bx: usize,
    by: usize,
) -> (u8, u8, u32, u8) {
    #[cfg(target_arch = "aarch64")]
    {
        super::neon_compress::luma_block_activity_8x8_neon(luma, stride, bx, by)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        luma_block_activity_8x8_scalar(luma, stride, bx, by)
    }
}

pub(crate) fn luma_block_activity_8x8_scalar(
    luma: &[u8],
    stride: usize,
    bx: usize,
    by: usize,
) -> (u8, u8, u32, u8) {
    let mut mn = 255u8;
    let mut mx = 0u8;
    for r in 0..8 {
        let row = &luma[(by + r) * stride + bx..(by + r) * stride + bx + 8];
        for &v in row {
            mn = mn.min(v);
            mx = mx.max(v);
        }
    }
    if mn == mx {
        return (mn, mx, 0, 64);
    }
    let lo_lim = mn.saturating_add(24);
    let hi_lim = mx.saturating_sub(24);
    let mut grad_sum = 0u32;
    let mut extreme_count = 0u8;
    for r in 0..8 {
        let row = &luma[(by + r) * stride + bx..(by + r) * stride + bx + 8];
        for c in 0..8 {
            let v = row[c];
            if v <= lo_lim || v >= hi_lim {
                extreme_count += 1;
            }
            if c < 7 {
                grad_sum += u32::from(v.abs_diff(row[c + 1]));
            }
        }
        if r < 7 {
            let next = &luma[(by + r + 1) * stride + bx..(by + r + 1) * stride + bx + 8];
            for c in 0..8 {
                grad_sum += u32::from(row[c].abs_diff(next[c]));
            }
        }
    }
    (mn, mx, grad_sum, extreme_count)
}
