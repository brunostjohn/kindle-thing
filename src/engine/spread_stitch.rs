//! Double-page spread auto-stitching for split manga & comic scans.
//!
//! Many digital/scanned manga volumes split 2-page action spreads into two separate portrait
//! pages. This module inspects the inner-edge seam between consecutive portrait pages using
//! luminance continuity, normalized cross-correlation, non-uniform content activity (so blank
//! white borders or solid paper margins are NEVER falsely stitched!), and color/chroma match,
//! then stitches genuine pairs horizontally respecting RTL (second-left, first-right) vs LTR
//! (first-left, second-right) reading order.

use crate::engine::filters::{resize_gray_fast, resize_rgb_fast};
use image::{GrayImage, RgbImage};
use pic_scale::ResamplingFunction;

/// Seam-continuity analysis result for two adjacent pages in reading order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpreadSeamAnalysis {
    pub should_stitch: bool,
    /// Combined confidence score in `0.0..=1.0`.
    pub confidence: f32,
    /// Normalized edge-pixel agreement (`1.0 - mad / 255.0`).
    pub edge_similarity: f32,
    /// Pearson correlation across the vertical luminance profile along the seam (`-1.0..=1.0`).
    pub profile_correlation: f32,
    /// Fraction of vertical seam rows carrying active ink/artwork (not uniform paper margin).
    pub active_seam_fraction: f32,
}

impl Default for SpreadSeamAnalysis {
    fn default() -> Self {
        Self {
            should_stitch: false,
            confidence: 0.0,
            edge_similarity: 0.0,
            profile_correlation: 0.0,
            active_seam_fraction: 0.0,
        }
    }
}

/// Returns `true` when both pages are portrait-ish pages of compatible dimensions eligible
/// for horizontal double-page stitching (never already-wide spreads or tall webtoon strips).
pub fn pages_have_compatible_spread_geometry(w1: u32, h1: u32, w2: u32, h2: u32) -> bool {
    if w1 < 128 || h1 < 128 || w2 < 128 || h2 < 128 {
        return false;
    }
    let aspect1 = w1 as f32 / h1 as f32;
    let aspect2 = w2 as f32 / h2 as f32;
    // Reject already-wide landscape spreads (>= 1.05) and ultra-tall webtoon strips (< 0.42).
    if !(0.42..=1.05).contains(&aspect1) || !(0.42..=1.05).contains(&aspect2) {
        return false;
    }
    // Heights must agree within 8%, and widths within 15%.
    let max_h = h1.max(h2) as f32;
    let min_h = h1.min(h2) as f32;
    if (max_h - min_h) / max_h > 0.08 {
        return false;
    }
    let max_w = w1.max(w2) as f32;
    let min_w = w1.min(w2) as f32;
    if (max_w - min_w) / max_w > 0.15 {
        return false;
    }
    true
}

#[inline]
fn rgb_to_luma_u8(r: u8, g: u8, b: u8) -> u8 {
    if r == g && g == b {
        r
    } else {
        ((77u16 * u16::from(r) + 150u16 * u16::from(g) + 29u16 * u16::from(b) + 128) >> 8) as u8
    }
}

/// Extract a vertical seam profile along the inner edge of an RGB image, averaging `band`
/// inner columns right against the seam (`inset` 0 for exact digital splits, or 1 to tolerate
/// a 1 px scanner trim line) and downsampling vertically to `samples` rows.
fn sample_rgb_edge_profile(
    img: &RgbImage,
    right_edge: bool,
    samples: usize,
    inset: usize,
) -> (Vec<f32>, Vec<[f32; 3]>, f32, f32) {
    let (w, h) = img.dimensions();
    let raw = img.as_raw();
    let stride = (w as usize) * 3;
    let band = (w / 350).clamp(2, 3) as usize;
    let inset = inset.min((w as usize).saturating_sub(band + 1));
    let cols: Vec<usize> = if right_edge {
        let start = (w as usize).saturating_sub(inset + band);
        let end = (w as usize).saturating_sub(inset).max(start + 1);
        (start..end).collect()
    } else {
        let start = inset.min((w as usize).saturating_sub(1));
        let end = (start + band).min(w as usize).max(start + 1);
        (start..end).collect()
    };

    // Also measure a slightly deeper interior strip (10..16 px in) to detect vertical white/black
    // gutters separating panel frames from the page edge.
    let inner_start = (w / 60).clamp(4, 14) as usize;
    let inner_cols: Vec<usize> = if right_edge {
        let s = (w as usize).saturating_sub(inner_start + 3);
        let e = (s + 3).min(w as usize);
        (s..e).collect()
    } else {
        let s = inner_start.min((w as usize).saturating_sub(1));
        let e = (s + 3).min(w as usize);
        (s..e).collect()
    };

    let mut luma_prof = Vec::with_capacity(samples);
    let mut rgb_prof = Vec::with_capacity(samples);
    let mut margin_rows = 0usize;
    let mut border_jump_sum = 0.0f32;

    // Trim top/bottom 4% to ignore running page numbers / crop marks.
    let y_min = ((h as usize) * 4) / 100;
    let y_max = ((h as usize) * 96) / 100;
    let y_span = y_max.saturating_sub(y_min).max(1);

    for s in 0..samples {
        let y = y_min + (s * y_span) / samples;
        let row_off = y.min(h as usize - 1) * stride;
        let mut r_sum = 0.0f32;
        let mut g_sum = 0.0f32;
        let mut b_sum = 0.0f32;
        let mut y_sum = 0.0f32;
        for &x in &cols {
            let idx = row_off + x * 3;
            let (r, g, b) = (raw[idx], raw[idx + 1], raw[idx + 2]);
            r_sum += f32::from(r);
            g_sum += f32::from(g);
            b_sum += f32::from(b);
            y_sum += f32::from(rgb_to_luma_u8(r, g, b));
        }
        let inv = 1.0 / cols.len() as f32;
        let y_avg = y_sum * inv;
        luma_prof.push(y_avg);
        rgb_prof.push([r_sum * inv, g_sum * inv, b_sum * inv]);

        // Plain bright white paper edge (>= 240) indicates a gutter margin row.
        if y_avg >= 240.0 {
            margin_rows += 1;
        }

        let mut inner_y = 0.0f32;
        for &x in &inner_cols {
            let idx = row_off + x * 3;
            inner_y += f32::from(rgb_to_luma_u8(raw[idx], raw[idx + 1], raw[idx + 2]));
        }
        inner_y /= inner_cols.len().max(1) as f32;
        border_jump_sum += (y_avg - inner_y).abs();
    }

    let white_margin_frac = margin_rows as f32 / samples.max(1) as f32;
    let mean_edge_to_inner_diff = border_jump_sum / samples.max(1) as f32;
    (
        luma_prof,
        rgb_prof,
        white_margin_frac,
        mean_edge_to_inner_diff,
    )
}

fn sample_luma_edge_profile(
    img: &GrayImage,
    right_edge: bool,
    samples: usize,
    inset: usize,
) -> (Vec<f32>, f32, f32) {
    let (w, h) = img.dimensions();
    let raw = img.as_raw();
    let stride = w as usize;
    let band = (w / 350).clamp(2, 3) as usize;
    let inset = inset.min((w as usize).saturating_sub(band + 1));
    let cols: Vec<usize> = if right_edge {
        let start = (w as usize).saturating_sub(inset + band);
        let end = (w as usize).saturating_sub(inset).max(start + 1);
        (start..end).collect()
    } else {
        let start = inset.min((w as usize).saturating_sub(1));
        let end = (start + band).min(w as usize).max(start + 1);
        (start..end).collect()
    };

    let inner_start = (w / 60).clamp(4, 14) as usize;
    let inner_cols: Vec<usize> = if right_edge {
        let s = (w as usize).saturating_sub(inner_start + 3);
        let e = (s + 3).min(w as usize);
        (s..e).collect()
    } else {
        let s = inner_start.min((w as usize).saturating_sub(1));
        let e = (s + 3).min(w as usize);
        (s..e).collect()
    };

    let mut luma_prof = Vec::with_capacity(samples);
    let mut margin_rows = 0usize;
    let mut border_jump_sum = 0.0f32;

    let y_min = ((h as usize) * 4) / 100;
    let y_max = ((h as usize) * 96) / 100;
    let y_span = y_max.saturating_sub(y_min).max(1);

    for s in 0..samples {
        let y = y_min + (s * y_span) / samples;
        let row_off = y.min(h as usize - 1) * stride;
        let mut y_sum = 0.0f32;
        for &x in &cols {
            y_sum += f32::from(raw[row_off + x]);
        }
        let y_avg = y_sum / cols.len() as f32;
        luma_prof.push(y_avg);
        if y_avg >= 240.0 {
            margin_rows += 1;
        }
        let mut inner_y = 0.0f32;
        for &x in &inner_cols {
            inner_y += f32::from(raw[row_off + x]);
        }
        inner_y /= inner_cols.len().max(1) as f32;
        border_jump_sum += (y_avg - inner_y).abs();
    }

    let white_margin_frac = margin_rows as f32 / samples.max(1) as f32;
    let mean_edge_to_inner_diff = border_jump_sum / samples.max(1) as f32;
    (luma_prof, white_margin_frac, mean_edge_to_inner_diff)
}

#[allow(clippy::too_many_arguments)]
fn evaluate_seam_profiles(
    left_luma: &[f32],
    right_luma: &[f32],
    left_rgb: Option<&[[f32; 3]]>,
    right_rgb: Option<&[[f32; 3]]>,
    left_white_frac: f32,
    right_white_frac: f32,
    left_edge_jump: f32,
    right_edge_jump: f32,
) -> SpreadSeamAnalysis {
    let n = left_luma.len().min(right_luma.len());
    if n < 32 {
        return SpreadSeamAnalysis::default();
    }

    // Reject normal bordered pages where either inner edge is mostly blank white margin.
    let active_left = 1.0 - left_white_frac;
    let active_right = 1.0 - right_white_frac;
    let active_seam_fraction = active_left.min(active_right);
    if active_seam_fraction < 0.35 {
        return SpreadSeamAnalysis {
            should_stitch: false,
            active_seam_fraction,
            ..Default::default()
        };
    }

    // Compute mean, variance, MAD, and Pearson correlation across the seam.
    let inv_n = 1.0 / n as f32;
    let mean_l = left_luma[..n].iter().sum::<f32>() * inv_n;
    let mean_r = right_luma[..n].iter().sum::<f32>() * inv_n;

    let mut var_l = 0.0f32;
    let mut var_r = 0.0f32;
    let mut cov = 0.0f32;
    let mut mad_sum = 0.0f32;
    let mut vertical_grad_l = 0.0f32;
    let mut vertical_grad_r = 0.0f32;
    let mut close_rows = 0usize;

    for i in 0..n {
        let dl = left_luma[i] - mean_l;
        let dr = right_luma[i] - mean_r;
        var_l += dl * dl;
        var_r += dr * dr;
        cov += dl * dr;
        let diff = (left_luma[i] - right_luma[i]).abs();
        mad_sum += diff;
        if diff <= 22.0 {
            close_rows += 1;
        }
        if i > 0 {
            vertical_grad_l += (left_luma[i] - left_luma[i - 1]).abs();
            vertical_grad_r += (right_luma[i] - right_luma[i - 1]).abs();
        }
    }

    let std_l = (var_l * inv_n).sqrt();
    let std_r = (var_r * inv_n).sqrt();
    let mad = mad_sum * inv_n;
    let edge_similarity = (1.0 - mad / 255.0).clamp(0.0, 1.0);
    let close_row_frac = close_rows as f32 * inv_n;

    // Require genuine visual structure along the seam (prevents stitching two solid-black
    // blank pages or two uniformly tinted chapter divider pages!).
    let avg_vgrad = 0.5 * (vertical_grad_l + vertical_grad_r) / (n - 1) as f32;
    if std_l < 14.0 || std_r < 14.0 || avg_vgrad < 1.2 {
        return SpreadSeamAnalysis {
            should_stitch: false,
            confidence: 0.0,
            edge_similarity,
            profile_correlation: 0.0,
            active_seam_fraction,
        };
    }

    let corr = (cov / (var_l.sqrt() * var_r.sqrt()).max(1e-6)).clamp(-1.0, 1.0);

    // Optional RGB color agreement along the seam (rejects mismatched color pages that happen
    // to share a similar luminance profile).
    let color_sim = if let (Some(l_rgb), Some(r_rgb)) = (left_rgb, right_rgb) {
        let mut cdiff = 0.0f32;
        for i in 0..n {
            cdiff += (l_rgb[i][0] - r_rgb[i][0]).abs()
                + (l_rgb[i][1] - r_rgb[i][1]).abs()
                + (l_rgb[i][2] - r_rgb[i][2]).abs();
        }
        (1.0 - (cdiff / (3.0 * 255.0 * n as f32))).clamp(0.0, 1.0)
    } else {
        edge_similarity
    };

    // Check seam smoothness relative to natural intra-page texture: on a genuine spread, the
    // cross-seam difference (`mad`) is comparable to (or smaller than) the edge-to-interior step.
    let intra_step = 0.5 * (left_edge_jump + right_edge_jump);
    let seam_continuity_bonus = if mad <= intra_step * 1.45 + 10.0 {
        1.0
    } else {
        0.55
    };

    // High-precision decision gate:
    // - Strong vertical profile correlation across the seam (`corr >= 0.72`)
    // - Low luminance & color discrepancy (`mad <= 26.0`, `color_sim >= 0.88`)
    // - Most rows agree closely (`close_row_frac >= 0.65`)
    // - Substantial ink across the seam (`active_seam_fraction >= 0.35`)
    let confidence =
        (0.45 * corr.max(0.0) + 0.25 * edge_similarity + 0.15 * color_sim + 0.15 * close_row_frac)
            * seam_continuity_bonus;

    let should_stitch = corr >= 0.72
        && mad <= 26.0
        && color_sim >= 0.88
        && close_row_frac >= 0.65
        && active_seam_fraction >= 0.35
        && confidence >= 0.78;

    SpreadSeamAnalysis {
        should_stitch,
        confidence: confidence.clamp(0.0, 1.0),
        edge_similarity,
        profile_correlation: corr,
        active_seam_fraction,
    }
}

/// Analyze whether two consecutive RGB pages in reading order (`first`, `second`) form a split
/// double-page spread.
///
/// - When `rtl == true` (manga): `first` sits on the **RIGHT** and `second` sits on the **LEFT**,
///   so the shared seam is `second`'s right edge touching `first`'s left edge.
/// - When `rtl == false` (western comics): `first` sits on the **LEFT** and `second` sits on the
///   **RIGHT**, so the shared seam is `first`'s right edge touching `second`'s left edge.
pub fn analyze_spread_seam_rgb(
    first: &RgbImage,
    second: &RgbImage,
    rtl: bool,
) -> SpreadSeamAnalysis {
    let (w1, h1) = first.dimensions();
    let (w2, h2) = second.dimensions();
    if !pages_have_compatible_spread_geometry(w1, h1, w2, h2) {
        return SpreadSeamAnalysis::default();
    }
    let (left_img, right_img) = if rtl {
        (second, first)
    } else {
        (first, second)
    };
    const SAMPLES: usize = 256;
    let (l_luma, l_rgb, l_white, l_jump) = sample_rgb_edge_profile(left_img, true, SAMPLES, 0);
    let (r_luma, r_rgb, r_white, r_jump) = sample_rgb_edge_profile(right_img, false, SAMPLES, 0);
    let direct = evaluate_seam_profiles(
        &l_luma,
        &r_luma,
        Some(&l_rgb),
        Some(&r_rgb),
        l_white,
        r_white,
        l_jump,
        r_jump,
    );
    if direct.should_stitch {
        return direct;
    }
    // Retry with 1 px inset to tolerate a 1 px white/black scanner trim along the cut edge.
    let (l_luma1, l_rgb1, l_white1, l_jump1) = sample_rgb_edge_profile(left_img, true, SAMPLES, 1);
    let (r_luma1, r_rgb1, r_white1, r_jump1) =
        sample_rgb_edge_profile(right_img, false, SAMPLES, 1);
    let inset1 = evaluate_seam_profiles(
        &l_luma1,
        &r_luma1,
        Some(&l_rgb1),
        Some(&r_rgb1),
        l_white1,
        r_white1,
        l_jump1,
        r_jump1,
    );
    if inset1.should_stitch && inset1.confidence > direct.confidence {
        inset1
    } else {
        direct
    }
}

/// Analyze whether two consecutive 8-bit grayscale pages in reading order form a split spread.
pub fn analyze_spread_seam_luma(
    first: &GrayImage,
    second: &GrayImage,
    rtl: bool,
) -> SpreadSeamAnalysis {
    let (w1, h1) = first.dimensions();
    let (w2, h2) = second.dimensions();
    if !pages_have_compatible_spread_geometry(w1, h1, w2, h2) {
        return SpreadSeamAnalysis::default();
    }
    let (left_img, right_img) = if rtl {
        (second, first)
    } else {
        (first, second)
    };
    const SAMPLES: usize = 256;
    let (l_luma, l_white, l_jump) = sample_luma_edge_profile(left_img, true, SAMPLES, 0);
    let (r_luma, r_white, r_jump) = sample_luma_edge_profile(right_img, false, SAMPLES, 0);
    let direct = evaluate_seam_profiles(
        &l_luma, &r_luma, None, None, l_white, r_white, l_jump, r_jump,
    );
    if direct.should_stitch {
        return direct;
    }
    let (l_luma1, l_white1, l_jump1) = sample_luma_edge_profile(left_img, true, SAMPLES, 1);
    let (r_luma1, r_white1, r_jump1) = sample_luma_edge_profile(right_img, false, SAMPLES, 1);
    let inset1 = evaluate_seam_profiles(
        &l_luma1, &r_luma1, None, None, l_white1, r_white1, l_jump1, r_jump1,
    );
    if inset1.should_stitch && inset1.confidence > direct.confidence {
        inset1
    } else {
        direct
    }
}

/// Horizontally stitch two consecutive RGB pages into a single seamless double-page spread,
/// ordering `(second, first)` for RTL manga and `(first, second)` for LTR comics.
/// If heights differ slightly (within tolerance), the shorter page is smoothly scaled to match.
pub fn stitch_spread_halves_rgb(first: &RgbImage, second: &RgbImage, rtl: bool) -> RgbImage {
    let (left, right) = if rtl {
        (second, first)
    } else {
        (first, second)
    };
    let target_h = left.height().max(right.height()).max(1);
    let left_owned;
    let left_ref = if left.height() == target_h {
        left
    } else {
        let new_w =
            ((left.width() as f64 * target_h as f64 / left.height() as f64).round() as u32).max(1);
        left_owned = resize_rgb_fast(left, new_w, target_h, ResamplingFunction::CatmullRom);
        &left_owned
    };
    let right_owned;
    let right_ref = if right.height() == target_h {
        right
    } else {
        let new_w = ((right.width() as f64 * target_h as f64 / right.height() as f64).round()
            as u32)
            .max(1);
        right_owned = resize_rgb_fast(right, new_w, target_h, ResamplingFunction::CatmullRom);
        &right_owned
    };

    let lw = left_ref.width() as usize;
    let rw = right_ref.width() as usize;
    let out_w = (lw + rw) as u32;
    let mut out = vec![0u8; (out_w as usize) * (target_h as usize) * 3];
    let l_raw = left_ref.as_raw();
    let r_raw = right_ref.as_raw();
    let l_stride = lw * 3;
    let r_stride = rw * 3;
    let out_stride = (lw + rw) * 3;

    for y in 0..target_h as usize {
        let dst = y * out_stride;
        out[dst..dst + l_stride].copy_from_slice(&l_raw[y * l_stride..(y + 1) * l_stride]);
        out[dst + l_stride..dst + out_stride]
            .copy_from_slice(&r_raw[y * r_stride..(y + 1) * r_stride]);
    }
    RgbImage::from_raw(out_w, target_h, out).expect("stitched RGB buffer matches dimensions")
}

/// Horizontally stitch two consecutive 8-bit grayscale pages into a single double-page spread.
pub fn stitch_spread_halves_luma(first: &GrayImage, second: &GrayImage, rtl: bool) -> GrayImage {
    let (left, right) = if rtl {
        (second, first)
    } else {
        (first, second)
    };
    let target_h = left.height().max(right.height()).max(1);
    let left_owned;
    let left_ref = if left.height() == target_h {
        left
    } else {
        let new_w =
            ((left.width() as f64 * target_h as f64 / left.height() as f64).round() as u32).max(1);
        left_owned = resize_gray_fast(left, new_w, target_h, ResamplingFunction::CatmullRom);
        &left_owned
    };
    let right_owned;
    let right_ref = if right.height() == target_h {
        right
    } else {
        let new_w = ((right.width() as f64 * target_h as f64 / right.height() as f64).round()
            as u32)
            .max(1);
        right_owned = resize_gray_fast(right, new_w, target_h, ResamplingFunction::CatmullRom);
        &right_owned
    };

    let lw = left_ref.width() as usize;
    let rw = right_ref.width() as usize;
    let out_w = (lw + rw) as u32;
    let mut out = vec![0u8; (out_w as usize) * (target_h as usize)];
    let l_raw = left_ref.as_raw();
    let r_raw = right_ref.as_raw();
    let out_stride = lw + rw;

    for y in 0..target_h as usize {
        let dst = y * out_stride;
        out[dst..dst + lw].copy_from_slice(&l_raw[y * lw..(y + 1) * lw]);
        out[dst + lw..dst + out_stride].copy_from_slice(&r_raw[y * rw..(y + 1) * rw]);
    }
    GrayImage::from_raw(out_w, target_h, out).expect("stitched Gray buffer matches dimensions")
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Luma, Rgb};

    fn make_synthetic_spread(w: u32, h: u32) -> RgbImage {
        RgbImage::from_fn(w, h, |x, y| {
            // Diagonal bold manga-style speed bands + rich gradient crossing the exact centerline
            let band = (((x as i32 * 3 + y as i32 * 5) / 28) % 5) as u8;
            let wave = ((y as f32 / h as f32) * std::f32::consts::TAU * 3.0).sin();
            let base = if band == 0 {
                30u8
            } else if band == 2 {
                185u8
            } else {
                ((110.0 + 70.0 * wave).clamp(20.0, 220.0)) as u8
            };
            let tint_r = ((x as f32 / w as f32) * 40.0) as u8;
            Rgb([
                base.saturating_add(tint_r / 2),
                base,
                base.saturating_sub(tint_r / 3),
            ])
        })
    }

    fn make_bordered_page(w: u32, h: u32, seed: u32) -> RgbImage {
        RgbImage::from_fn(w, h, |x, y| {
            let margin_x = w / 16;
            let margin_y = h / 16;
            if x < margin_x || x >= w - margin_x || y < margin_y || y >= h - margin_y {
                Rgb([252, 252, 252])
            } else {
                let v = (((x * 7 + y * 11 + seed * 53) % 180) + 30) as u8;
                Rgb([v, v, v])
            }
        })
    }

    #[test]
    fn detects_and_stitches_rtl_manga_spread_and_ltr_comic_spread() {
        let spread = make_synthetic_spread(1000, 720);
        let left_half = image::imageops::crop_imm(&spread, 0, 0, 500, 720).to_image();
        let right_half = image::imageops::crop_imm(&spread, 500, 0, 500, 720).to_image();

        // RTL manga reading order: page N is right_half, page N+1 is left_half
        let rtl_analysis = analyze_spread_seam_rgb(&right_half, &left_half, true);
        assert!(
            rtl_analysis.should_stitch,
            "expected RTL split spread to match: {rtl_analysis:?}"
        );
        assert!(rtl_analysis.confidence >= 0.85);

        let stitched_rtl = stitch_spread_halves_rgb(&right_half, &left_half, true);
        assert_eq!(stitched_rtl.dimensions(), (1000, 720));
        assert_eq!(stitched_rtl.as_raw(), spread.as_raw());

        // LTR western comic reading order: page N is left_half, page N+1 is right_half
        let ltr_analysis = analyze_spread_seam_rgb(&left_half, &right_half, false);
        assert!(
            ltr_analysis.should_stitch,
            "expected LTR split spread to match: {ltr_analysis:?}"
        );
        let stitched_ltr = stitch_spread_halves_rgb(&left_half, &right_half, false);
        assert_eq!(stitched_ltr.as_raw(), spread.as_raw());

        // Wrong reading order (outer edges touching instead of inner seam) should NOT stitch!
        let wrong_order = analyze_spread_seam_rgb(&left_half, &right_half, true);
        assert!(
            !wrong_order.should_stitch,
            "reversed outer edges must not falsely stitch: {wrong_order:?}"
        );
    }

    #[test]
    fn never_falsely_stitches_normal_white_bordered_or_solid_pages() {
        let p1 = make_bordered_page(500, 720, 1);
        let p2 = make_bordered_page(500, 720, 2);
        let res = analyze_spread_seam_rgb(&p1, &p2, true);
        assert!(
            !res.should_stitch,
            "normal white-bordered manga pages must never stitch: {res:?}"
        );

        let solid_black_1 = GrayImage::from_pixel(500, 720, Luma([12]));
        let solid_black_2 = GrayImage::from_pixel(500, 720, Luma([12]));
        let res_black = analyze_spread_seam_luma(&solid_black_1, &solid_black_2, true);
        assert!(
            !res_black.should_stitch,
            "two solid black pages must not falsely stitch: {res_black:?}"
        );
    }

    #[test]
    fn rejects_incompatible_geometry_and_handles_slight_height_difference() {
        // Already-wide spread cannot be stitched again
        assert!(!pages_have_compatible_spread_geometry(1400, 900, 500, 900));
        // Tall webtoon strip cannot be stitched
        assert!(!pages_have_compatible_spread_geometry(400, 1800, 400, 1800));
        // Slight 3% height variance stitches cleanly to max height
        let a = RgbImage::from_pixel(500, 700, Rgb([100, 100, 100]));
        let b = RgbImage::from_pixel(500, 720, Rgb([100, 100, 100]));
        let stitched = stitch_spread_halves_rgb(&a, &b, false);
        assert_eq!(stitched.height(), 720);
        assert!(stitched.width() >= 1000);
    }
}
