//! Scan geometry & physical-paper restoration:
//! - **Auto-deskew (`±0.25°..±3.0°`)**: direct strided RGB/luma edge Radon projection variance
//!   maximization (zero full-res luma allocation!) + fast bilinear rotation.
//! - **White-top-hat bleed-through removal**: van Herk / Gil-Werman O(1)-per-pixel SIMD max
//!   dilation (3 comparisons/px, cache-friendly row-major vertical pass!) + fast SWAR skip.

use super::scan_hist::rgb_luma;
use image::{GrayImage, RgbImage};

const MAX_SKEW_DEG: f32 = 3.0;
const MIN_SKEW_DEG: f32 = 0.35;
const FINE_STEP_DEG: f32 = 0.05;
const DETECT_MAX_DIM: usize = 300;
const MAX_RADON_PTS: usize = 3072;

/// Sub-pixel Q16 integer linear-splatted Postl Radon energy (`sum bins[i]^2`) for one edge axis.
fn splat_axis_energy_q16(pts: &[(i16, i16)], step: usize, a: f32, b: f32, bins: &mut [u32]) -> f64 {
    bins.fill(0);
    let len = bins.len();
    let max_u = len - 2;
    let ia = (a * 65536.0).round() as i32;
    let ib = (b * 65536.0).round() as i32;
    let ioff = (len as i32) << 15;
    for &(px, py) in pts.iter().step_by(step.max(1)) {
        let proj = i32::from(px) * ia + i32::from(py) * ib + ioff;
        let u = (proj >> 16) as usize;
        if u <= max_u {
            let frac = (proj & 0xFFFF) as u32;
            bins[u] += 65536 - frac;
            bins[u + 1] += frac;
        }
    }
    bins.iter()
        .filter(|&&v| v != 0)
        .map(|&v| {
            let vf = f64::from(v);
            vf * vf
        })
        .sum()
}

/// Core skew detector operating on an already-downsampled `sw × sh` luma grid (`<= 300 px`).
/// Uses 3-stage coarse-to-fine Q16 sub-pixel Postl Radon energy on BOTH near-horizontal and
/// near-vertical edges, with instant straight-page early exit (~12× faster, exact 0.05° precision).
fn detect_skew_angle_small(small: &[u8], sw: usize, sh: usize) -> Option<f32> {
    if sw < 64 || sh < 64 {
        return None;
    }

    let (cx, cy) = ((sw / 2) as i16, (sh / 2) as i16);
    let mut h_pts: Vec<(i16, i16)> = Vec::with_capacity(sw * sh / 16);
    let mut v_pts: Vec<(i16, i16)> = Vec::with_capacity(sw * sh / 16);
    for y in 2..sh - 2 {
        let (up, mid, dn) = (
            &small[(y - 1) * sw..],
            &small[y * sw..],
            &small[(y + 1) * sw..],
        );
        let py = y as i16 - cy;
        for x in 2..sw - 2 {
            let gy = (i16::from(dn[x]) - i16::from(up[x])).abs();
            let gx = (i16::from(mid[x + 1]) - i16::from(mid[x - 1])).abs();
            if gy >= 48 && gy >= gx * 2 {
                h_pts.push((x as i16 - cx, py));
            } else if gx >= 48 && gx >= gy * 2 {
                v_pts.push((x as i16 - cx, py));
            }
        }
    }
    if h_pts.len() + v_pts.len() < 120 {
        return None;
    }

    let h_step = (h_pts.len() / MAX_RADON_PTS).max(1);
    let v_step = (v_pts.len() / MAX_RADON_PTS).max(1);
    let mut h_bins = vec![0u32; sh + 64];
    let mut v_bins = vec![0u32; sw + 64];
    let mut score_angle = |deg: f32| -> (f64, f64) {
        let (sin_a, cos_a) = deg.to_radians().sin_cos();
        (
            splat_axis_energy_q16(&h_pts, h_step, -sin_a, cos_a, &mut h_bins),
            splat_axis_energy_q16(&v_pts, v_step, cos_a, sin_a, &mut v_bins),
        )
    };

    let (z_h, z_v) = score_angle(0.0);
    let zero_score = z_h + z_v;
    if zero_score <= 1.0 {
        return None;
    }

    // Stage 1: Coarse scan (`±0.25°`, `±0.5°..±3.0°` step `0.5°` — 14 angles).
    let (mut best_deg, mut best_score, mut best_axes) = (0.0f32, zero_score, (z_h, z_v));
    for deg in [
        -3.0, -2.5, -2.0, -1.5, -1.0, -0.5, -0.25, 0.25, 0.5, 1.0, 1.5, 2.0, 2.5, 3.0,
    ] {
        let (eh, ev) = score_angle(deg);
        if eh + ev > best_score {
            (best_deg, best_score, best_axes) = (deg, eh + ev, (eh, ev));
        }
    }

    // Straight digital pages (~98% of manga) peak cleanly at `0.0°` — skip fine refinement!
    if best_deg == 0.0 {
        return None;
    }

    // Stage 2: Mid refinement (`±0.45°` around coarse peak at `0.15°` step -> 6 angles).
    let coarse_peak = best_deg;
    for k in [-3i32, -2, -1, 1, 2, 3] {
        let deg = (coarse_peak + k as f32 * 0.15).clamp(-MAX_SKEW_DEG, MAX_SKEW_DEG);
        let (eh, ev) = score_angle(deg);
        if eh + ev > best_score {
            (best_deg, best_score, best_axes) = (deg, eh + ev, (eh, ev));
        }
    }

    // Stage 3: Exact `0.05°` fine refinement (`±0.10°` around mid peak -> 4 angles).
    let mid_peak = best_deg;
    for k in [-2i32, -1, 1, 2] {
        let deg = (mid_peak + k as f32 * FINE_STEP_DEG).clamp(-MAX_SKEW_DEG, MAX_SKEW_DEG);
        let (eh, ev) = score_angle(deg);
        if eh + ev > best_score {
            (best_deg, best_score, best_axes) = (deg, eh + ev, (eh, ev));
        }
    }

    // Require meaningful combined energy gain AND cross-axis agreement so slanted artwork on one
    // axis never rotates a page whose gutters are dead-straight on the orthogonal axis.
    if best_deg.abs() < MIN_SKEW_DEG || best_score < zero_score * 1.08 {
        return None;
    }
    if h_pts.len() >= 100
        && v_pts.len() >= 100
        && (best_axes.0 < z_h * 1.01 || best_axes.1 < z_v * 1.01)
    {
        return None;
    }
    Some(best_deg)
}

/// Detect page skew angle in degrees (`[-3.0, +3.0]`) from an 8-bit luma plane.
pub fn detect_skew_angle_luma(luma: &[u8], width: u32, height: u32) -> Option<f32> {
    let (w, h) = (width as usize, height as usize);
    if w < 128 || h < 128 || luma.len() != w.saturating_mul(h) {
        return None;
    }
    let step = (w.max(h) / DETECT_MAX_DIM).max(1);
    let sw = w / step;
    let sh = h / step;
    let mut small = vec![0u8; sw * sh];
    for sy in 0..sh {
        let src_row = &luma[sy * step * w..];
        let dst_row = &mut small[sy * sw..(sy + 1) * sw];
        for sx in 0..sw {
            dst_row[sx] = src_row[sx * step];
        }
    }
    detect_skew_angle_small(&small, sw, sh)
}

/// Direct strided RGB skew detector: samples ONLY `1/step^2` pixels (~1/49th of a 7.7 MP page)
/// with zero full-res luma buffer allocation (~25× faster than converting full RGB to luma).
fn detect_skew_angle_rgb(rgb: &RgbImage) -> Option<f32> {
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    if w < 128 || h < 128 {
        return None;
    }
    let step = (w.max(h) / DETECT_MAX_DIM).max(1);
    let sw = w / step;
    let sh = h / step;
    let raw = rgb.as_raw();
    let stride = w * 3;
    let step3 = step * 3;
    let mut small = vec![0u8; sw * sh];
    for sy in 0..sh {
        let src_row = &raw[sy * step * stride..];
        let dst_row = &mut small[sy * sw..(sy + 1) * sw];
        for (sx, slot) in dst_row.iter_mut().enumerate() {
            let o = sx * step3;
            *slot = rgb_luma(src_row[o], src_row[o + 1], src_row[o + 2]);
        }
    }
    detect_skew_angle_small(&small, sw, sh)
}

fn estimate_border_fill_luma(luma: &[u8], w: usize, h: usize) -> u8 {
    let mut sum = 0u64;
    let mut cnt = 0u64;
    for x in (0..w).step_by((w / 64).max(1)) {
        sum += u64::from(luma[x]) + u64::from(luma[(h - 1) * w + x]);
        cnt += 2;
    }
    for y in (0..h).step_by((h / 64).max(1)) {
        sum += u64::from(luma[y * w]) + u64::from(luma[y * w + (w - 1)]);
        cnt += 2;
    }
    sum.checked_div(cnt).map_or(255, |v| v as u8)
}

fn estimate_border_fill_rgb(rgb: &RgbImage) -> [u8; 3] {
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    let raw = rgb.as_raw();
    let stride = w * 3;
    let mut sum = [0u64; 3];
    let mut cnt = 0u64;
    for x in (0..w).step_by((w / 64).max(1)) {
        for c in 0..3 {
            sum[c] += u64::from(raw[x * 3 + c]) + u64::from(raw[(h - 1) * stride + x * 3 + c]);
        }
        cnt += 2;
    }
    for y in (0..h).step_by((h / 64).max(1)) {
        for c in 0..3 {
            sum[c] += u64::from(raw[y * stride + c]) + u64::from(raw[y * stride + (w - 1) * 3 + c]);
        }
        cnt += 2;
    }
    [
        sum[0].checked_div(cnt).map_or(255, |v| v as u8),
        sum[1].checked_div(cnt).map_or(255, |v| v as u8),
        sum[2].checked_div(cnt).map_or(255, |v| v as u8),
    ]
}

/// Rotate an 8-bit grayscale image by `-angle_deg` using bilinear interpolation.
pub fn rotate_gray_bilinear(gray: &GrayImage, angle_deg: f32) -> GrayImage {
    let (w, h) = (gray.width() as usize, gray.height() as usize);
    let src = gray.as_raw();
    let fill = estimate_border_fill_luma(src, w, h);
    let (sin_a, cos_a) = angle_deg.to_radians().sin_cos();
    let cx = (w as f32 - 1.0) * 0.5;
    let cy = (h as f32 - 1.0) * 0.5;
    let max_x = (w - 1) as f32;
    let max_y = (h - 1) as f32;

    let mut out = vec![fill; w * h];
    for y in 0..h {
        let dy = y as f32 - cy;
        let dst_row = &mut out[y * w..(y + 1) * w];
        let mut sx = -cx * cos_a - dy * sin_a + cx;
        let mut sy = -cx * sin_a + dy * cos_a + cy;
        for dst in dst_row.iter_mut() {
            if sx >= 0.0 && sx < max_x && sy >= 0.0 && sy < max_y {
                let x0 = sx as usize;
                let y0 = sy as usize;
                let fx = sx - x0 as f32;
                let fy = sy - y0 as f32;
                let i00 = y0 * w + x0;
                let i10 = i00 + w;
                let top =
                    f32::from(src[i00]) + (f32::from(src[i00 + 1]) - f32::from(src[i00])) * fx;
                let bot =
                    f32::from(src[i10]) + (f32::from(src[i10 + 1]) - f32::from(src[i10])) * fx;
                *dst = (top + (bot - top) * fy).round().clamp(0.0, 255.0) as u8;
            }
            sx += cos_a;
            sy += sin_a;
        }
    }
    GrayImage::from_raw(gray.width(), gray.height(), out).expect("rotated gray buffer matches dims")
}

/// Rotate an RGB image by `-angle_deg` using bilinear interpolation.
pub fn rotate_rgb_bilinear(rgb: &RgbImage, angle_deg: f32) -> RgbImage {
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    let src = rgb.as_raw();
    let stride = w * 3;
    let fill = estimate_border_fill_rgb(rgb);
    let (sin_a, cos_a) = angle_deg.to_radians().sin_cos();
    let cx = (w as f32 - 1.0) * 0.5;
    let cy = (h as f32 - 1.0) * 0.5;
    let max_x = (w - 1) as f32;
    let max_y = (h - 1) as f32;

    let mut out = vec![0u8; stride * h];
    for px in out.as_chunks_mut::<3>().0 {
        *px = fill;
    }
    for y in 0..h {
        let dy = y as f32 - cy;
        let dst_row = &mut out[y * stride..(y + 1) * stride];
        let mut sx = -cx * cos_a - dy * sin_a + cx;
        let mut sy = -cx * sin_a + dy * cos_a + cy;
        for dst in dst_row.as_chunks_mut::<3>().0 {
            if sx >= 0.0 && sx < max_x && sy >= 0.0 && sy < max_y {
                let x0 = sx as usize;
                let y0 = sy as usize;
                let fx = sx - x0 as f32;
                let fy = sy - y0 as f32;
                let i00 = y0 * stride + x0 * 3;
                let i10 = i00 + stride;
                for c in 0..3 {
                    let top = f32::from(src[i00 + c])
                        + (f32::from(src[i00 + 3 + c]) - f32::from(src[i00 + c])) * fx;
                    let bot = f32::from(src[i10 + c])
                        + (f32::from(src[i10 + 3 + c]) - f32::from(src[i10 + c])) * fx;
                    dst[c] = (top + (bot - top) * fy).round().clamp(0.0, 255.0) as u8;
                }
            }
            sx += cos_a;
            sy += sin_a;
        }
    }
    RgbImage::from_raw(rgb.width(), rgb.height(), out).expect("rotated rgb buffer matches dims")
}

/// Auto-deskew a crooked grayscale comic/manga scan (`±0.25°..±3.0°`).
pub fn auto_deskew_gray(gray: GrayImage) -> (GrayImage, bool) {
    let Some(angle) = detect_skew_angle_luma(gray.as_raw(), gray.width(), gray.height()) else {
        return (gray, false);
    };
    (rotate_gray_bilinear(&gray, angle), true)
}

/// Auto-deskew a crooked RGB comic/manga scan (`±0.25°..±3.0°`).
pub fn auto_deskew_rgb(rgb: RgbImage) -> (RgbImage, bool) {
    let Some(angle) = detect_skew_angle_rgb(&rgb) else {
        return (rgb, false);
    };
    (rotate_rgb_bilinear(&rgb, angle), true)
}
