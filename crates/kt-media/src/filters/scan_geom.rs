//! Scan geometry & physical-paper restoration:
//! - **Auto-deskew (`±0.25°..±3.0°`)**: direct strided RGB/luma edge Radon projection variance
//!   maximization (zero full-res luma allocation!) + fast bilinear rotation.
//! - **White-top-hat bleed-through removal**: van Herk / Gil-Werman O(1)-per-pixel SIMD max
//!   dilation (3 comparisons/px, cache-friendly row-major vertical pass!) + fast SWAR skip.

use super::scan_hist::rgb_luma;
use image::{GrayImage, RgbImage};

const MAX_SKEW_DEG: f32 = 3.0;
const MIN_SKEW_DEG: f32 = 0.35;
const COARSE_STEP_DEG: f32 = 0.25;
const FINE_STEP_DEG: f32 = 0.05;
const DETECT_MAX_DIM: usize = 420;

/// Sub-pixel linear-splatted Postl Radon energy (`sum bins[i]^2`) for one edge axis.
fn splat_axis_energy(pts: &[(f32, f32)], a: f32, b: f32, bins: &mut [f32]) -> f64 {
    bins.fill(0.0);
    let len = bins.len();
    let off = len as f32 * 0.5;
    for &(px, py) in pts {
        let proj = px * a + py * b + off;
        let idx = proj.floor() as isize;
        if idx >= 0 && (idx as usize) + 1 < len {
            let frac = proj - idx as f32;
            let u = idx as usize;
            bins[u] += 1.0 - frac;
            bins[u + 1] += frac;
        }
    }
    bins.iter().map(|&v| f64::from(v) * f64::from(v)).sum()
}

/// Core skew detector operating on an already-downsampled `sw × sh` luma grid (`<= 420 px`).
/// Uses sub-pixel linear-splatted Postl Radon energy on BOTH near-horizontal (`gy >= 2*gx`) and
/// near-vertical (`gx >= 2*gy`) edges to avoid `±0.25°` integer-binning aliasing false positives.
fn detect_skew_angle_small(small: &[u8], sw: usize, sh: usize) -> Option<f32> {
    if sw < 64 || sh < 64 {
        return None;
    }

    let (cx, cy) = (sw as f32 * 0.5, sh as f32 * 0.5);
    let mut h_pts: Vec<(f32, f32)> = Vec::with_capacity(sw * sh / 16);
    let mut v_pts: Vec<(f32, f32)> = Vec::with_capacity(sw * sh / 16);
    for y in 2..sh - 2 {
        let (up, mid, dn) = (
            &small[(y - 1) * sw..],
            &small[y * sw..],
            &small[(y + 1) * sw..],
        );
        for x in 2..sw - 2 {
            let gy = (i16::from(dn[x]) - i16::from(up[x])).abs();
            let gx = (i16::from(mid[x + 1]) - i16::from(mid[x - 1])).abs();
            if gy >= 48 && gy >= gx * 2 {
                h_pts.push((x as f32 - cx, y as f32 - cy));
            } else if gx >= 48 && gx >= gy * 2 {
                v_pts.push((x as f32 - cx, y as f32 - cy));
            }
        }
    }
    if h_pts.len() + v_pts.len() < 120 {
        return None;
    }

    let mut h_bins = vec![0.0f32; sh + 64];
    let mut v_bins = vec![0.0f32; sw + 64];
    let mut score_angle = |deg: f32| -> (f64, f64) {
        let (sin_a, cos_a) = deg.to_radians().sin_cos();
        (
            splat_axis_energy(&h_pts, -sin_a, cos_a, &mut h_bins),
            splat_axis_energy(&v_pts, cos_a, sin_a, &mut v_bins),
        )
    };

    let (z_h, z_v) = score_angle(0.0);
    let zero_score = z_h + z_v;
    if zero_score <= 1.0 {
        return None;
    }

    let (mut best_deg, mut best_score, mut best_axes) = (0.0f32, zero_score, (z_h, z_v));
    let steps = (MAX_SKEW_DEG / COARSE_STEP_DEG).round() as i32;
    for k in -steps..=steps {
        if k == 0 {
            continue;
        }
        let deg = k as f32 * COARSE_STEP_DEG;
        let (eh, ev) = score_angle(deg);
        if eh + ev > best_score {
            (best_deg, best_score, best_axes) = (deg, eh + ev, (eh, ev));
        }
    }

    let coarse_peak = best_deg;
    let fine_steps = (COARSE_STEP_DEG / FINE_STEP_DEG).round() as i32;
    for k in -fine_steps..=fine_steps {
        let deg = (coarse_peak + k as f32 * FINE_STEP_DEG).clamp(-MAX_SKEW_DEG, MAX_SKEW_DEG);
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

/// van Herk / Gil-Werman O(1)-per-pixel branchless horizontal max dilation reusing caller buffers.
fn dilate_1d_rows_vh(
    src: &[u8],
    dst: &mut [u8],
    fwd: &mut Vec<u8>,
    bwd: &mut Vec<u8>,
    w: usize,
    h: usize,
    radius: usize,
) {
    let k = 2 * radius + 1;
    fwd.resize(w, 0);
    bwd.resize(w, 0);
    for y in 0..h {
        let srow = &src[y * w..(y + 1) * w];
        let drow = &mut dst[y * w..(y + 1) * w];
        let mut bx = 0usize;
        while bx < w {
            let end = (bx + k).min(w);
            let mut m = 0u8;
            for x in bx..end {
                m = m.max(srow[x]);
                fwd[x] = m;
            }
            let mut m = 0u8;
            for x in (bx..end).rev() {
                m = m.max(srow[x]);
                bwd[x] = m;
            }
            bx = end;
        }
        for (x, slot) in drow.iter_mut().enumerate().take(w) {
            *slot = bwd[x.saturating_sub(radius)].max(fwd[(x + radius).min(w - 1)]);
        }
    }
}

/// Row-major van Herk vertical max dilation reusing caller-provided `fwd`/`bwd` scratch buffers.
fn dilate_1d_cols_vh(
    src: &[u8],
    dst: &mut [u8],
    fwd: &mut Vec<u8>,
    bwd: &mut Vec<u8>,
    w: usize,
    h: usize,
    radius: usize,
) {
    let k = 2 * radius + 1;
    let n = w * h;
    fwd.resize(n, 0);
    bwd.resize(n, 0);
    let mut by = 0usize;
    while by < h {
        let end = (by + k).min(h);
        fwd[by * w..(by + 1) * w].copy_from_slice(&src[by * w..(by + 1) * w]);
        for y in (by + 1)..end {
            let (prev_all, cur_all) = fwd.split_at_mut(y * w);
            let prev = &prev_all[(y - 1) * w..];
            let cur = &mut cur_all[..w];
            let srow = &src[y * w..(y + 1) * w];
            for ((d, &p), &s) in cur.iter_mut().zip(prev.iter()).zip(srow.iter()) {
                *d = p.max(s);
            }
        }
        bwd[(end - 1) * w..end * w].copy_from_slice(&src[(end - 1) * w..end * w]);
        for y in (by..end - 1).rev() {
            let (cur_all, next_all) = bwd.split_at_mut((y + 1) * w);
            let cur = &mut cur_all[y * w..(y + 1) * w];
            let next = &next_all[..w];
            let srow = &src[y * w..(y + 1) * w];
            for ((d, &n), &s) in cur.iter_mut().zip(next.iter()).zip(srow.iter()) {
                *d = n.max(s);
            }
        }
        by = end;
    }
    for y in 0..h {
        let t = y.saturating_sub(radius);
        let b = (y + radius).min(h - 1);
        let bt = &bwd[t * w..(t + 1) * w];
        let fb = &fwd[b * w..(b + 1) * w];
        let drow = &mut dst[y * w..(y + 1) * w];
        for ((d, &a), &c) in drow.iter_mut().zip(bt.iter()).zip(fb.iter()) {
            *d = a.max(c);
        }
    }
}

thread_local! {
    // [pooled, tmp, fwd, bwd, src_ring]
    static BLEED_SCRATCH: std::cell::RefCell<[Vec<u8>; 5]> =
        const { std::cell::RefCell::new([Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()]) };
}

/// Remove faint physical-scan bleed-through (`205..=244`) on white-paper monochrome pages.
/// Reuses thread-local half-res dilation scratch + a flat `5 * w` L1-resident ring buffer
/// (eliminating ~12 MB of heap allocations per page).
pub fn remove_bleed_through_luma(luma: &mut [u8], width: u32, height: u32) -> bool {
    let (w, h) = (width as usize, height as usize);
    if w < 64 || h < 64 || luma.len() != w.saturating_mul(h) {
        return false;
    }

    let (white_cnt, ghost_cnt) = crate::simd::bleed_prescan_simd(luma);
    if white_cnt * 5 < luma.len() || ghost_cnt * 100 < luma.len() {
        return false;
    }

    BLEED_SCRATCH.with(|cell| {
        let mut s = cell.borrow_mut();
        let [pooled, tmp, fwd, bwd, src_ring] = &mut *s;

        let hw = w.div_ceil(2);
        let hh = h.div_ceil(2);
        let hn = hw * hh;
        pooled.resize(hn, 0);
        tmp.resize(hn, 0);
        for hy in 0..hh {
            let y0 = hy * 2;
            let y1 = (y0 + 1).min(h - 1);
            let r0 = &luma[y0 * w..(y0 + 1) * w];
            let r1 = &luma[y1 * w..(y1 + 1) * w];
            let dst = &mut pooled[hy * hw..(hy + 1) * hw];
            crate::simd::pool_max_2x2_row_simd(r0, r1, dst);
        }
        dilate_1d_rows_vh(pooled, tmp, fwd, bwd, hw, hh, 9);
        dilate_1d_cols_vh(tmp, pooled, fwd, bwd, hw, hh, 9);

        src_ring.resize(5 * w, 0);
        for r in 0..5.min(h) {
            src_ring[r * w..(r + 1) * w].copy_from_slice(&luma[r * w..(r + 1) * w]);
        }

        let mut modified = false;
        for y in 2..h - 2 {
            if y > 2 {
                let nr = y + 2;
                let slot = (nr % 5) * w;
                src_ring[slot..slot + w].copy_from_slice(&luma[nr * w..(nr + 1) * w]);
            }
            let s_rows = [
                &src_ring[((y - 2) % 5) * w..((y - 2) % 5 + 1) * w],
                &src_ring[((y - 1) % 5) * w..((y - 1) % 5 + 1) * w],
                &src_ring[(y % 5) * w..(y % 5 + 1) * w],
                &src_ring[((y + 1) % 5) * w..((y + 1) % 5 + 1) * w],
                &src_ring[((y + 2) % 5) * w..((y + 2) % 5 + 1) * w],
            ];
            let (r_up, r_mid, r_dn) = (s_rows[1], s_rows[2], s_rows[3]);
            let bg_row = &pooled[(y >> 1) * hw..];
            let dst_row = &mut luma[y * w..(y + 1) * w];

            let mut x = 2usize;
            while x < w - 2 {
                if x + 16 <= w - 2 {
                    let chunk: &[u8; 16] = r_mid[x..x + 16].try_into().unwrap();
                    if !crate::simd::bleed_has_candidate_16_simd(chunk) {
                        x += 16;
                        continue;
                    }
                }
                let x_end = (x + 16).min(w - 2);
                for cx in x..x_end {
                    let v = r_mid[cx];
                    if !(205..=244).contains(&v) || bg_row[cx >> 1] < 246 {
                        continue;
                    }
                    let gx = r_mid[cx + 1].abs_diff(r_mid[cx - 1]);
                    let gy = r_dn[cx].abs_diff(r_up[cx]);
                    if gx.max(gy) > 22 {
                        continue;
                    }
                    if s_rows
                        .iter()
                        .any(|r| r[cx - 2..=cx + 2].iter().any(|&nb| nb <= 165))
                    {
                        continue;
                    }
                    let cleaned = if v >= 224 {
                        255
                    } else {
                        let t = (u16::from(v - 205) * 255) / 19;
                        let lifted = u16::from(v) + ((255 - u16::from(v)) * t) / 255;
                        lifted.min(255) as u8
                    };
                    if cleaned != v {
                        dst_row[cx] = cleaned;
                        modified = true;
                    }
                }
                x = x_end;
            }
        }
        if pooled.capacity() > 4 * 1024 * 1024 {
            for b in [pooled, tmp, fwd, bwd] {
                b.clear();
                b.shrink_to(1024 * 1024);
            }
        }
        modified
    })
}
