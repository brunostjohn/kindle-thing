//! Double-page spread auto-stitching for split manga & comic scans.
//!
//! Many digital/scanned manga volumes split 2-page action spreads into two separate portrait
//! pages. This module inspects the inner-edge seam between consecutive portrait pages using
//! luminance continuity, normalized cross-correlation, non-uniform content activity (so blank
//! white borders or solid paper margins are NEVER falsely stitched!), and color/chroma match,
//! then stitches genuine pairs horizontally respecting RTL (second-left, first-right) vs LTR
//! (first-left, second-right) reading order.

mod seam;
#[cfg(test)]
mod tests;

use crate::filters::{resize_gray_fast, resize_rgb_fast};
use image::{GrayImage, RgbImage};
use pic_scale::ResamplingFunction;
use seam::{evaluate_seam_profiles, sample_luma_edge_profile, sample_rgb_edge_profile};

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
    (max_w - min_w) / max_w <= 0.15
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
