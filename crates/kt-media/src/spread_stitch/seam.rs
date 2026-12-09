//! Edge-profile extraction and statistical seam continuity evaluation for double-page spreads.

use super::SpreadSeamAnalysis;
use image::{GrayImage, RgbImage};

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
pub(super) fn sample_rgb_edge_profile(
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

pub(super) fn sample_luma_edge_profile(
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
pub(super) fn evaluate_seam_profiles(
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
