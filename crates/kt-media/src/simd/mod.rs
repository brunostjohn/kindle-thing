//! Cross-platform hardware SIMD dispatch (`aarch64` NEON, `x86_64` SSE2/AVX2, portable scalar).

pub(crate) mod compress;
#[cfg(target_arch = "aarch64")]
mod neon;
#[cfg(target_arch = "aarch64")]
mod neon_compress;
#[cfg(target_arch = "aarch64")]
mod neon_manga;
#[cfg(target_arch = "aarch64")]
mod neon_misc;
#[cfg(target_arch = "aarch64")]
mod neon_oklab;
pub(crate) mod scalar;
#[cfg(test)]
mod tests;
#[cfg(target_arch = "x86_64")]
mod x86;

pub(crate) use compress::{
    luma_block_activity_8x8_simd, png_filter_avg_row_simd, quantize_2bit_thresh_row_simd,
    rgb_to_ycbcr_420_box_simd,
};

/// Exact BT.601 RGB -> 8-bit luma `((77*r + 150*g + 29*b + 128) >> 8)`.
#[inline]
pub(crate) fn rgb_to_luma_simd(rgb: &[u8], dst: &mut [u8]) {
    #[cfg(target_arch = "aarch64")]
    {
        neon::rgb_to_luma_neon(rgb, dst);
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        scalar::rgb_to_luma_scalar(rgb, dst);
    }
}

/// Bit-exact `jpeg-encoder 0.7` RGB -> Y row conversion.
#[inline]
pub(crate) fn rgb_to_y_row_simd(rgb: &[u8], y_out: &mut [u8]) {
    #[cfg(target_arch = "aarch64")]
    {
        neon::rgb_to_y_row_neon(rgb, y_out);
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        scalar::rgb_to_y_row_scalar(rgb, y_out);
    }
}

/// Bit-exact `jpeg-encoder 0.7` 4:4:4 RGB -> (Y, Cb, Cr) row conversion.
#[inline]
pub(crate) fn rgb_to_ycbcr_444_simd(
    rgb: &[u8],
    y_out: &mut [u8],
    cb_out: &mut [u8],
    cr_out: &mut [u8],
) {
    #[cfg(target_arch = "aarch64")]
    {
        neon::rgb_to_ycbcr_444_neon(rgb, y_out, cb_out, cr_out);
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        scalar::rgb_to_ycbcr_444_scalar(rgb, y_out, cb_out, cr_out);
    }
}

/// Bit-exact `jpeg-encoder 0.7` 4:2:0 even-row RGB -> (Y, half-res Cb, half-res Cr).
#[inline]
pub(crate) fn rgb_to_ycbcr_420_even_simd(
    rgb: &[u8],
    y_out: &mut [u8],
    cb_out: &mut [u8],
    cr_out: &mut [u8],
) {
    #[cfg(target_arch = "aarch64")]
    {
        neon::rgb_to_ycbcr_420_even_neon(rgb, y_out, cb_out, cr_out);
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        scalar::rgb_to_ycbcr_420_even_scalar(rgb, y_out, cb_out, cr_out);
    }
}

/// Pass-1 RGB channel sums + max raw chroma for `is_bw_page_for_model`.
#[inline]
pub(crate) fn is_bw_pass1_simd(rgb: &[u8]) -> (u64, u64, u64, u8) {
    #[cfg(target_arch = "aarch64")]
    {
        neon::is_bw_pass1_neon(rgb)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        scalar::is_bw_pass1_scalar(rgb)
    }
}

/// Bit-exact gradient-smart 4-bit E-Ink Carta row quantizer + selective blue-noise dither
/// + nibble packer.
#[inline]
pub(crate) fn quantize_4bit_row_simd(
    row: &[u8],
    row_up: &[u8],
    row_dn: &[u8],
    row_up4: &[u8],
    row_dn4: &[u8],
    bn_row: &[u8; 32],
    dst_packed: &mut [u8],
) {
    #[cfg(target_arch = "aarch64")]
    {
        neon_misc::quantize_4bit_row_neon(
            row, row_up, row_dn, row_up4, row_dn4, bn_row, dst_packed,
        );
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        scalar::quantize_4bit_row_scalar(row, row_up, row_dn, row_up4, row_dn4, bn_row, dst_packed);
    }
}

/// Bit-exact 2-bit anti-aliased Grayscale PNG packer (`0, 85, 170, 255`, 4 px/byte MSB-first).
#[inline]
pub(crate) fn quantize_2bit_row_simd(row: &[u8], dst_packed: &mut [u8]) {
    #[cfg(target_arch = "aarch64")]
    {
        neon_misc::quantize_2bit_row_neon(row, dst_packed);
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        scalar::quantize_2bit_row_scalar(row, dst_packed);
    }
}

/// Bit-exact PNG scanline filter (`None` / `Sub` / `Up`) + exact SAD scores.
#[inline]
pub(crate) fn png_filter_row_simd(
    cur: &[u8],
    prev: &[u8],
    out_sub: &mut [u8],
    out_up: &mut [u8],
) -> (u64, u64, u64) {
    #[cfg(target_arch = "aarch64")]
    {
        neon_misc::png_filter_row_neon(cur, prev, out_sub, out_up)
    }
    #[cfg(target_arch = "x86_64")]
    {
        x86::png_filter_row_x86(cur, prev, out_sub, out_up)
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        scalar::png_filter_row_scalar(cur, prev, out_sub, out_up)
    }
}

/// Bit-exact PNG `Paeth` scanline filter (`filter=4`) + exact signed-byte SAD score.
#[inline]
pub(crate) fn png_filter_paeth_row_simd(cur: &[u8], prev: &[u8], out_paeth: &mut [u8]) -> u64 {
    #[cfg(target_arch = "aarch64")]
    {
        neon_misc::png_filter_paeth_row_neon(cur, prev, out_paeth)
    }
    #[cfg(target_arch = "x86_64")]
    {
        x86::png_filter_paeth_row_x86(cur, prev, out_paeth)
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        scalar::png_filter_paeth_row_scalar(cur, prev, out_paeth)
    }
}

/// Horizontal ±2px dark-ink proximity mask (`px <= 95`).
#[inline]
pub(crate) fn dark_mask_row_simd(row: &[u8], dst: &mut [u8]) {
    #[cfg(target_arch = "aarch64")]
    {
        neon_misc::dark_mask_row_neon(row, dst);
    }
    #[cfg(target_arch = "x86_64")]
    {
        x86::dark_mask_row_x86(row, dst);
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        scalar::dark_mask_row_scalar(row, dst);
    }
}

/// Exact `u64` sum of squared byte differences.
#[inline]
pub(crate) fn mse_sq_sum_u8_simd(a: &[u8], b: &[u8]) -> u64 {
    #[cfg(target_arch = "aarch64")]
    {
        neon_misc::mse_sq_sum_u8_neon(a, b)
    }
    #[cfg(target_arch = "x86_64")]
    {
        x86::mse_sq_sum_u8_x86(a, b)
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        scalar::mse_sq_sum_u8_scalar(a, b)
    }
}

/// Fast IEEE CRC-32 (ARMv8 hardware `__crc32d` or portable slice-by-8).
#[inline]
pub(crate) fn crc32_ieee_fast(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    #[cfg(target_arch = "aarch64")]
    {
        let c = neon_misc::crc32_update_neon(0xFFFF_FFFF, chunk_type);
        !neon_misc::crc32_update_neon(c, data)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let c = scalar::crc32_update_slice8(0xFFFF_FFFF, chunk_type);
        !scalar::crc32_update_slice8(c, data)
    }
}

/// SIMD vertical box-blur row update (`acc += add - sub; dst = acc * inv_win`).
#[inline]
pub(crate) fn box_blur_v_step_simd(
    acc: &mut [f32],
    add_row: &[f32],
    sub_row: &[f32],
    dst_row: &mut [f32],
    inv_win: f32,
) {
    #[cfg(target_arch = "aarch64")]
    {
        neon_misc::box_blur_v_step_neon(acc, add_row, sub_row, dst_row, inv_win);
    }
    #[cfg(target_arch = "x86_64")]
    {
        x86::box_blur_v_step_x86(acc, add_row, sub_row, dst_row, inv_win);
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        for x in 0..acc.len() {
            acc[x] += add_row[x] - sub_row[x];
            dst_row[x] = acc[x] * inv_win;
        }
    }
}

/// 4-wide NEON fused RGB enhancement row (returns `true` if handled on SIMD).
#[cfg(target_arch = "aarch64")]
pub(crate) fn enhance_rgb_row_simd(
    row: &mut [u8],
    blur_row: Option<&[f32]>,
    params: crate::filters::clarity::RgbEnhanceParams,
    kaleido: Option<crate::filters::oklab::KaleidoColorParams>,
    has_paper: bool,
    gamma_lut: Option<&[u8; 256]>,
) -> bool {
    neon_oklab::enhance_rgb_row_neon(row, blur_row, params, kaleido, has_paper, gamma_lut);
    true
}

#[cfg(not(target_arch = "aarch64"))]
pub(crate) fn enhance_rgb_row_simd(
    _row: &mut [u8],
    _blur_row: Option<&[f32]>,
    _params: crate::filters::clarity::RgbEnhanceParams,
    _kaleido: Option<crate::filters::oklab::KaleidoColorParams>,
    _has_paper: bool,
    _gamma_lut: Option<&[u8; 256]>,
) -> bool {
    false
}

/// Fast 8×8 screentone tile reject: `true` iff `max - min < 22 || mean < 36 || mean > 234`.
#[inline(always)]
pub(crate) fn score_tile_8x8_fast_reject_simd(luma: &[u8], w: usize, x0: usize, y0: usize) -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        neon_manga::score_tile_8x8_fast_reject_neon(luma, w, x0, y0)
    }
    #[cfg(target_arch = "x86_64")]
    {
        x86::score_tile_8x8_fast_reject_x86(luma, w, x0, y0)
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        let (mut mn, mut mx, mut sum) = (255u8, 0u8, 0u32);
        for r in 0..8 {
            for &v in &luma[(y0 + r) * w + x0..(y0 + r) * w + x0 + 8] {
                mn = mn.min(v);
                mx = mx.max(v);
                sum += u32::from(v);
            }
        }
        mx - mn < 22 || !(36..=234).contains(&(sum >> 6))
    }
}

/// 2×2 max-pooling of two rows (`r0`, `r1`) into half-width `dst`.
#[inline]
pub(crate) fn pool_max_2x2_row_simd(r0: &[u8], r1: &[u8], dst: &mut [u8]) {
    #[cfg(target_arch = "aarch64")]
    {
        neon_manga::pool_max_2x2_row_neon(r0, r1, dst);
    }
    #[cfg(target_arch = "x86_64")]
    {
        x86::pool_max_2x2_row_x86(r0, r1, dst);
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        let w = r0.len();
        for (hx, slot) in dst.iter_mut().enumerate() {
            let x0 = hx * 2;
            let x1 = (x0 + 1).min(w - 1);
            *slot = r0[x0].max(r0[x1]).max(r1[x0]).max(r1[x1]);
        }
    }
}

/// Count `(v >= 248, 205 <= v <= 244)` for bleed-through gating.
#[inline]
pub(crate) fn bleed_prescan_simd(luma: &[u8]) -> (usize, usize) {
    #[cfg(target_arch = "aarch64")]
    {
        neon_manga::bleed_prescan_neon(luma)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let (mut w_cnt, mut g_cnt) = (0usize, 0usize);
        for &v in luma {
            if v >= 248 {
                w_cnt += 1;
            } else if (205..=244).contains(&v) {
                g_cnt += 1;
            }
        }
        (w_cnt, g_cnt)
    }
}

/// Fast 16-byte predicate: `true` iff any byte in `chunk` lies in `205..=244`.
#[inline(always)]
pub(crate) fn bleed_has_candidate_16_simd(chunk: &[u8; 16]) -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        neon_manga::bleed_has_candidate_16_neon(chunk)
    }
    #[cfg(target_arch = "x86_64")]
    {
        x86::bleed_has_candidate_16_x86(chunk)
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        chunk.iter().any(|&v| (205..=244).contains(&v))
    }
}

/// Hardware SIMD E-Ink ink curve prescan + fast-skip LUT apply.
pub(crate) fn apply_eink_ink_curve_simd(luma: &mut [u8], lut: &[u8; 256]) -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        neon_manga::apply_eink_ink_curve_neon(luma, lut)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        if luma.is_empty() {
            return false;
        }
        let (mut w_cnt, mut k_cnt) = (0usize, 0usize);
        for &v in luma.iter() {
            if v >= 240 {
                w_cnt += 1;
            } else if v <= 28 {
                k_cnt += 1;
            }
        }
        if w_cnt * 20 < luma.len() * 3 || k_cnt * 100 < luma.len() {
            return false;
        }
        let mut changed = false;
        for px in luma.iter_mut() {
            let next = lut[*px as usize];
            if next != *px {
                *px = next;
                changed = true;
            }
        }
        changed
    }
}

/// Hardware SIMD prescan `(bright_white >= 246, has_dark <= 95)` for speech-bubble denoise.
#[inline]
pub(crate) fn speech_bubble_prescan_simd(luma: &[u8]) -> (usize, bool) {
    #[cfg(target_arch = "aarch64")]
    {
        neon_manga::speech_bubble_prescan_neon(luma)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut white_cnt = 0usize;
        let mut has_dark = false;
        for &v in luma.iter() {
            if v >= 246 {
                white_cnt += 1;
            } else if v <= 95 {
                has_dark = true;
            }
        }
        (white_cnt, has_dark)
    }
}

/// Returns `true` iff all 16 bytes across 5 dark-mask rows at `x` are zero.
#[inline(always)]
pub(crate) fn dark_ring_empty_16_simd(
    d0: &[u8],
    d1: &[u8],
    d2: &[u8],
    d3: &[u8],
    d4: &[u8],
    x: usize,
) -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        neon_manga::dark_ring_empty_16_neon(d0, d1, d2, d3, d4, x)
    }
    #[cfg(target_arch = "x86_64")]
    {
        x86::dark_ring_empty_16_x86(d0, d1, d2, d3, d4, x)
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        for off in [0usize, 8usize] {
            let p = x + off;
            let w0 = u64::from_ne_bytes(d0[p..p + 8].try_into().unwrap());
            let w1 = u64::from_ne_bytes(d1[p..p + 8].try_into().unwrap());
            let w2 = u64::from_ne_bytes(d2[p..p + 8].try_into().unwrap());
            let w3 = u64::from_ne_bytes(d3[p..p + 8].try_into().unwrap());
            let w4 = u64::from_ne_bytes(d4[p..p + 8].try_into().unwrap());
            if (w0 | w1 | w2 | w3 | w4) != 0 {
                return false;
            }
        }
        true
    }
}

/// Hardware SIMD RGB margin row checker matching `crop.rs` exact thresholds.
#[inline]
pub(crate) fn row_is_margin_rgb_simd(row: &[u8], is_light: bool, max_outliers: u32) -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        neon_manga::row_is_margin_rgb_neon(row, is_light, max_outliers)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut outliers = 0u32;
        for px in row.as_chunks::<3>().0 {
            let (r, g, b) = (px[0], px[1], px[2]);
            let chroma = r.max(g).max(b) - r.min(g).min(b);
            let luma = ((77u32 * r as u32 + 150 * g as u32 + 29 * b as u32 + 128) >> 8) as u8;
            let ok = chroma <= 28 && if is_light { luma >= 224 } else { luma <= 32 };
            if !ok {
                outliers += 1;
                if outliers > max_outliers {
                    return false;
                }
            }
        }
        true
    }
}

/// Hardware SIMD grayscale margin row checker matching `crop.rs` exact thresholds.
#[inline]
pub(crate) fn row_is_margin_luma_simd(row: &[u8], is_light: bool, max_outliers: u32) -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        neon_manga::row_is_margin_luma_neon(row, is_light, max_outliers)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut outliers = 0u32;
        for &v in row {
            let ok = if is_light { v >= 224 } else { v <= 32 };
            if !ok {
                outliers += 1;
                if outliers > max_outliers {
                    return false;
                }
            }
        }
        true
    }
}
