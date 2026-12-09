//! Cover art border trimming, Kaleido 3 Oklab/Clarity enhancement, and crisp 4:4:4 encoding.

use super::{encode::encode_opaque_jpeg_rgb_444, types::fit_dimensions};
use crate::filters::{RgbEnhanceParams, enhance_rgb_fast, resize_rgb_linear_fast, sharpen_rgb};
use anyhow::Result;
use image::{RgbImage, imageops};
use kt_core::settings::ColorProfile;
use pic_scale::ResamplingFunction;

/// Trim thin uniform scanner/white/black borders (`2px..=6%` per edge) from scraped cover art,
/// strictly preserving minimalist white/dark covers and intentional frames by requiring a sharp
/// artwork boundary immediately inside the trimmed strip.
pub fn trim_cover_borders(rgb: &RgbImage) -> (RgbImage, bool) {
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    if w < 120 || h < 120 {
        return (rgb.clone(), false);
    }
    let raw = rgb.as_raw();
    let stride = w * 3;

    let is_neutral_border_color = |c: [u8; 3]| -> bool {
        let mx = c[0].max(c[1]).max(c[2]);
        let mn = c[0].min(c[1]).min(c[2]);
        if mx - mn > 18 {
            return false;
        }
        let y = (77u16 * u16::from(c[0]) + 150u16 * u16::from(c[1]) + 29u16 * u16::from(c[2])) >> 8;
        y >= 232 || y <= 20
    };

    let row_match_frac = |y: usize, ref_c: [u8; 3]| -> u32 {
        let row = &raw[y * stride..(y + 1) * stride];
        let mut hits = 0u32;
        for px in row.as_chunks::<3>().0 {
            if px[0].abs_diff(ref_c[0]) <= 14
                && px[1].abs_diff(ref_c[1]) <= 14
                && px[2].abs_diff(ref_c[2]) <= 14
            {
                hits += 1;
            }
        }
        (hits * 100) / (w as u32).max(1)
    };

    let col_match_frac = |x: usize, ref_c: [u8; 3]| -> u32 {
        let mut hits = 0u32;
        let off = x * 3;
        for y in 0..h {
            let p = &raw[y * stride + off..y * stride + off + 3];
            if p[0].abs_diff(ref_c[0]) <= 14
                && p[1].abs_diff(ref_c[1]) <= 14
                && p[2].abs_diff(ref_c[2]) <= 14
            {
                hits += 1;
            }
        }
        (hits * 100) / (h as u32).max(1)
    };

    let max_x_trim = ((w * 6) / 100).min(48);
    let max_y_trim = ((h * 6) / 100).min(48);

    // Top edge
    let top_ref = [
        raw[stride / 2 - (stride / 2) % 3],
        raw[stride / 2 - (stride / 2) % 3 + 1],
        raw[stride / 2 - (stride / 2) % 3 + 2],
    ];
    let mut top = 0usize;
    if is_neutral_border_color(top_ref) {
        while top < max_y_trim && row_match_frac(top, top_ref) >= 96 {
            top += 1;
        }
        if top < 2 || top == max_y_trim || (top + 3 < h && row_match_frac(top + 3, top_ref) > 25) {
            top = 0;
        }
    }

    // Bottom edge
    let bot_base = (h - 1) * stride + (w / 2) * 3;
    let bot_ref = [raw[bot_base], raw[bot_base + 1], raw[bot_base + 2]];
    let mut bottom = 0usize;
    if is_neutral_border_color(bot_ref) {
        while bottom < max_y_trim && row_match_frac(h - 1 - bottom, bot_ref) >= 96 {
            bottom += 1;
        }
        if bottom < 2
            || bottom == max_y_trim
            || (h > bottom + 4 && row_match_frac(h - 1 - bottom - 3, bot_ref) > 25)
        {
            bottom = 0;
        }
    }

    // Left edge
    let left_base = (h / 2) * stride;
    let left_ref = [raw[left_base], raw[left_base + 1], raw[left_base + 2]];
    let mut left = 0usize;
    if is_neutral_border_color(left_ref) {
        while left < max_x_trim && col_match_frac(left, left_ref) >= 96 {
            left += 1;
        }
        if left < 2
            || left == max_x_trim
            || (left + 3 < w && col_match_frac(left + 3, left_ref) > 25)
        {
            left = 0;
        }
    }

    // Right edge
    let right_base = (h / 2) * stride + (w - 1) * 3;
    let right_ref = [raw[right_base], raw[right_base + 1], raw[right_base + 2]];
    let mut right = 0usize;
    if is_neutral_border_color(right_ref) {
        while right < max_x_trim && col_match_frac(w - 1 - right, right_ref) >= 96 {
            right += 1;
        }
        if right < 2
            || right == max_x_trim
            || (w > right + 4 && col_match_frac(w - 1 - right - 3, right_ref) > 25)
        {
            right = 0;
        }
    }

    if top == 0 && bottom == 0 && left == 0 && right == 0 {
        return (rgb.clone(), false);
    }
    let nw = w.saturating_sub(left + right);
    let nh = h.saturating_sub(top + bottom);
    if nw < 64 || nh < 64 {
        return (rgb.clone(), false);
    }
    let cropped = imageops::crop_imm(rgb, left as u32, top as u32, nw as u32, nh as u32).to_image();
    (cropped, true)
}

/// Apply Kaleido 3 color enhancement + mid-radius Clarity onto a cover `RgbImage` in-place.
pub fn enhance_cover_rgb(rgb: &mut RgbImage, color_profile: ColorProfile, local_contrast: bool) {
    let params = RgbEnhanceParams {
        color_profile,
        clarity_strength: if local_contrast { 0.34 } else { 0.0 },
        ..RgbEnhanceParams::default()
    };
    enhance_rgb_fast(rgb, params);
}

/// Resize an already-decoded cover `RgbImage` in gamma-correct linear light (`Lanczos3`),
/// apply optional Kaleido 3 color + Clarity enhancement and subtle post-resize unsharp crispness,
/// and encode as a crisp `4:4:4` chroma baseline JPEG (zero colored-typography chroma bleed).
pub fn encode_cover_thumbnail_enhanced_from_rgb(
    rgb: &RgbImage,
    max_w: u32,
    max_h: u32,
    quality: u8,
    color_profile: ColorProfile,
    local_contrast: bool,
) -> Result<Vec<u8>> {
    let (w, h) = rgb.dimensions();
    if w <= max_w && h <= max_h && color_profile == ColorProfile::Standard && !local_contrast {
        return encode_opaque_jpeg_rgb_444(rgb, quality);
    }
    let (mut work, was_downscaled) = if w > max_w || h > max_h {
        let (tw, th) = fit_dimensions(w, h, max_w, max_h);
        (
            resize_rgb_linear_fast(rgb, tw, th, ResamplingFunction::Lanczos3),
            true,
        )
    } else {
        (rgb.clone(), false)
    };
    enhance_cover_rgb(&mut work, color_profile, local_contrast);
    if was_downscaled {
        sharpen_rgb(&mut work, 0.24);
    }
    encode_opaque_jpeg_rgb_444(&work, quality)
}

/// Enhance raw cover bytes (ICC → sRGB, optional thin scanner-border trim, linear Lanczos3 fit
/// inside `1200×1800`, Kaleido 3 Oklab Vivid/Hyper + Clarity, subtle post-resize sharpen, and
/// crisp `4:4:4` baseline JPEG output) for embedding into EPUB/PDF/DOCX/Comic KFX books.
pub fn enhance_embedded_cover_bytes(
    raw: &[u8],
    color_profile: ColorProfile,
    local_contrast: bool,
) -> Result<(Vec<u8>, u32, u32)> {
    let decoded = super::covers::decode_cover_to_rgb(raw)?;
    let (mut work, _) = trim_cover_borders(&decoded);
    let was_downscaled = if work.width() > 1200 || work.height() > 1800 {
        let (tw, th) = fit_dimensions(work.width(), work.height(), 1200, 1800);
        work = resize_rgb_linear_fast(&work, tw, th, ResamplingFunction::Lanczos3);
        true
    } else {
        false
    };
    enhance_cover_rgb(&mut work, color_profile, local_contrast);
    if was_downscaled {
        sharpen_rgb(&mut work, 0.24);
    }
    let (w, h) = work.dimensions();
    let jpeg = encode_opaque_jpeg_rgb_444(&work, 90)?;
    Ok((jpeg, w, h))
}
