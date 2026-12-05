use crate::settings::SpreadMode;
use image::{Rgb, RgbImage, imageops};
use std::{f32::consts::PI, sync::OnceLock};

// ============================================================================
// Double-Page Spread Handling (Keep / Split / Rotate)
// ============================================================================

/// Detect wide landscape spreads (`width / height >= 1.25`) and apply the user's
/// `SpreadMode`. Returns `(output_pages, transformed)`.
pub fn apply_spread_mode(
    rgb: RgbImage,
    mode: SpreadMode,
    direction: &str,
) -> (Vec<RgbImage>, bool) {
    let (w, h) = rgb.dimensions();
    if mode == SpreadMode::Keep || w < 128 || h == 0 || (w as f32) / (h as f32) < 1.25 {
        return (vec![rgb], false);
    }
    match mode {
        SpreadMode::Keep => (vec![rgb], false),
        SpreadMode::Rotate => (vec![imageops::rotate90(&rgb)], true),
        SpreadMode::Split => {
            let mid = w / 2;
            let left = imageops::crop_imm(&rgb, 0, 0, mid, h).to_image();
            let right = imageops::crop_imm(&rgb, mid, 0, w - mid, h).to_image();
            if direction == "rtl" {
                (vec![right, left], true)
            } else {
                (vec![left, right], true)
            }
        }
    }
}

// ============================================================================
// Webtoon / Vertical Strip Slicing
// ============================================================================

fn row_color_spread(rgb: &RgbImage, y: u32) -> u32 {
    let w = rgb.width();
    let step = (w / 128).max(1);
    let mut min_r = 255u32;
    let mut max_r = 0u32;
    let mut min_g = 255u32;
    let mut max_g = 0u32;
    let mut min_b = 255u32;
    let mut max_b = 0u32;
    let mut x = 0u32;
    while x < w {
        let [r, g, b] = rgb.get_pixel(x, y).0;
        let (r, g, b) = (r as u32, g as u32, b as u32);
        min_r = min_r.min(r);
        max_r = max_r.max(r);
        min_g = min_g.min(g);
        max_g = max_g.max(g);
        min_b = min_b.min(b);
        max_b = max_b.max(b);
        x += step;
    }
    (max_r - min_r) + (max_g - min_g) + (max_b - min_b)
}

/// Slice tall vertical webtoon/manhwa strips (`height / width >= 2.0`) at horizontal
/// panel gutter breaks into e-reader-friendly pages (~1 : 1.45 aspect ratio).
pub fn slice_webtoon_strip(rgb: RgbImage) -> (Vec<RgbImage>, bool) {
    let (w, h) = rgb.dimensions();
    if w < 64 || h == 0 || (h as f32) / (w as f32) < 2.0 {
        return (vec![rgb], false);
    }

    let target_h = ((w as f32) * 1.45).round().clamp(128.0, 60_000.0) as u32;
    let min_h = ((target_h as f32) * 0.55).round().max(64.0) as u32;
    let max_h = ((target_h as f32) * 1.25).round().min(65_000.0) as u32;

    let mut slices = Vec::new();
    let mut y = 0u32;
    while y < h {
        let remaining = h - y;
        if remaining <= max_h {
            slices.push(imageops::crop_imm(&rgb, 0, y, w, remaining).to_image());
            break;
        }

        let search_start = y.saturating_add(min_h).min(h - 1);
        let search_end = y.saturating_add(max_h).min(h - 1);
        let ideal = y.saturating_add(target_h).min(search_end);

        // Find contiguous uniform-gutter runs (row_color_spread <= 24) and also track
        // the lowest-variance fallback row in case a full-bleed scene has no gutter.
        let mut best_gutter: Option<(u32, u32)> = None; // (distance_to_ideal, cut_y)
        let mut best_fallback: (u32, u32, u32) = (u32::MAX, u32::MAX, ideal); // (spread, dist, y)
        let mut run_start: Option<u32> = None;

        let finish_run = |start: u32, end: u32, best: &mut Option<(u32, u32)>| {
            let mid = start + (end - start) / 2;
            let dist = mid.abs_diff(ideal);
            if best.is_none_or(|(best_dist, _)| dist < best_dist) {
                *best = Some((dist, mid));
            }
        };

        for row in search_start..=search_end {
            let spread = row_color_spread(&rgb, row);
            let dist = row.abs_diff(ideal);
            if (spread, dist) < (best_fallback.0, best_fallback.1) {
                best_fallback = (spread, dist, row);
            }
            if spread <= 24 {
                if run_start.is_none() {
                    run_start = Some(row);
                }
            } else if let Some(start) = run_start.take() {
                finish_run(start, row - 1, &mut best_gutter);
            }
        }
        if let Some(start) = run_start {
            finish_run(start, search_end, &mut best_gutter);
        }

        let cut_y = best_gutter
            .map(|(_, cut)| cut)
            .unwrap_or(best_fallback.2)
            .max(y + 1);
        slices.push(imageops::crop_imm(&rgb, 0, y, w, cut_y - y).to_image());
        y = cut_y;
    }

    let sliced = slices.len() > 1;
    (slices, sliced)
}

// ============================================================================
// Automatic Outer Margin Cropping
// ============================================================================

#[inline]
fn pixel_luma_chroma(p: Rgb<u8>) -> (u8, u8) {
    let [r, g, b] = p.0;
    let luma = ((77u32 * r as u32 + 150 * g as u32 + 29 * b as u32 + 128) >> 8) as u8;
    let chroma = r.max(g).max(b) - r.min(g).min(b);
    (luma, chroma)
}

/// Conservatively trim uniform white or black outer margins while protecting artwork,
/// dust specks, and mostly blank pages. Returns `(image, cropped)`.
pub fn crop_page_margins(rgb: RgbImage) -> (RgbImage, bool) {
    let (w, h) = rgb.dimensions();
    if w < 64 || h < 64 {
        return (rgb, false);
    }

    let corners = [
        pixel_luma_chroma(*rgb.get_pixel(0, 0)),
        pixel_luma_chroma(*rgb.get_pixel(w - 1, 0)),
        pixel_luma_chroma(*rgb.get_pixel(0, h - 1)),
        pixel_luma_chroma(*rgb.get_pixel(w - 1, h - 1)),
    ];
    let light_corners = corners
        .iter()
        .filter(|&&(l, c)| l >= 228 && c <= 24)
        .count();
    let dark_corners = corners.iter().filter(|&&(l, c)| l <= 28 && c <= 24).count();

    let is_light = if light_corners >= 3 {
        true
    } else if dark_corners >= 3 {
        false
    } else {
        return (rgb, false);
    };

    let is_margin = |p: Rgb<u8>| -> bool {
        let (l, c) = pixel_luma_chroma(p);
        if c > 28 {
            return false;
        }
        if is_light { l >= 224 } else { l <= 32 }
    };

    let row_is_margin = |y: u32| -> bool {
        let mut outliers = 0u32;
        let max_outliers = (w * 8) / 1000; // <= 0.8% scanner dust tolerance
        for x in 0..w {
            if !is_margin(*rgb.get_pixel(x, y)) {
                outliers += 1;
                if outliers > max_outliers {
                    return false;
                }
            }
        }
        true
    };

    let mut top = 0u32;
    while top < h && row_is_margin(top) {
        top += 1;
    }
    if top >= h {
        return (rgb, false);
    }

    let mut bottom = h - 1;
    while bottom > top && row_is_margin(bottom) {
        bottom -= 1;
    }

    let col_h = bottom - top + 1;
    let col_is_margin = |x: u32| -> bool {
        let mut outliers = 0u32;
        let max_outliers = (col_h * 8) / 1000;
        for y in top..=bottom {
            if !is_margin(*rgb.get_pixel(x, y)) {
                outliers += 1;
                if outliers > max_outliers {
                    return false;
                }
            }
        }
        true
    };

    let mut left = 0u32;
    while left < w && col_is_margin(left) {
        left += 1;
    }
    if left >= w {
        return (rgb, false);
    }

    let mut right = w - 1;
    while right > left && col_is_margin(right) {
        right -= 1;
    }

    // Add 2px breathing pad so panel ink never gets shaved
    let pad = 2u32;
    let x0 = left.saturating_sub(pad);
    let y0 = top.saturating_sub(pad);
    let x1 = (right + pad).min(w - 1);
    let y1 = (bottom + pad).min(h - 1);
    let nw = x1 - x0 + 1;
    let nh = y1 - y0 + 1;

    // Guard: keep at least 40% of page area (protects minimal/blank splash pages)
    // and skip negligible trims (< 2% saved on both axes).
    let orig_area = (w as u64) * (h as u64);
    let new_area = (nw as u64) * (nh as u64);
    if nw < 64
        || nh < 64
        || new_area * 100 < orig_area * 40
        || (nw * 100 > w * 98 && nh * 100 > h * 98)
    {
        return (rgb, false);
    }

    (imageops::crop_imm(&rgb, x0, y0, nw, nh).to_image(), true)
}

// ============================================================================
// Kaleido 3 / Colorsoft "Rainbow Eraser" (Tiled 2D Radix-2 FFT Diagonal Filter)
// ============================================================================

const FFT_TILE: usize = 256;
const FFT_HALO: usize = 32;
const FFT_STRIDE: usize = FFT_TILE - 2 * FFT_HALO; // 192px valid interior per tile

#[derive(Clone, Copy, Default)]
struct Complex {
    re: f32,
    im: f32,
}

impl Complex {
    #[inline]
    fn new(re: f32, im: f32) -> Self {
        Self { re, im }
    }

    #[inline]
    fn add(self, o: Self) -> Self {
        Self {
            re: self.re + o.re,
            im: self.im + o.im,
        }
    }

    #[inline]
    fn sub(self, o: Self) -> Self {
        Self {
            re: self.re - o.re,
            im: self.im - o.im,
        }
    }

    #[inline]
    fn mul(self, o: Self) -> Self {
        Self {
            re: self.re * o.re - self.im * o.im,
            im: self.re * o.im + self.im * o.re,
        }
    }
}

fn bit_reverse_table() -> &'static [u8; FFT_TILE] {
    static TABLE: OnceLock<[u8; FFT_TILE]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u8; FFT_TILE];
        for (i, slot) in t.iter_mut().enumerate() {
            *slot = (i as u8).reverse_bits();
        }
        t
    })
}

/// Precomputed smooth diagonal frequency attenuation mask matching KCC's Kaleido 3
/// rainbow-artifact suppressor: attenuates high-frequency components (`r >= 0.30`
/// cycles/pixel) near the 45° / 135° / 225° / 315° color-filter-array diagonals by 90%,
/// while keeping horizontal/vertical lines, text, and low frequencies untouched.
fn rainbow_mask() -> &'static [f32; FFT_TILE * FFT_TILE] {
    static MASK: OnceLock<Box<[f32; FFT_TILE * FFT_TILE]>> = OnceLock::new();
    MASK.get_or_init(|| {
        let mut mask = vec![1.0f32; FFT_TILE * FFT_TILE].into_boxed_slice();
        let n = FFT_TILE as f32;
        for ky in 0..FFT_TILE {
            let fy = if ky <= FFT_TILE / 2 {
                ky as f32 / n
            } else {
                (ky as i32 - FFT_TILE as i32) as f32 / n
            };
            for kx in 0..FFT_TILE {
                let fx = if kx <= FFT_TILE / 2 {
                    kx as f32 / n
                } else {
                    (kx as i32 - FFT_TILE as i32) as f32 / n
                };
                let r = (fx * fx + fy * fy).sqrt();
                if r <= 0.27 {
                    continue;
                }
                let deg = fy.atan2(fx).to_degrees().rem_euclid(360.0);
                let rem = (deg - 45.0).rem_euclid(90.0);
                let angle_dist = rem.min(90.0 - rem);
                if angle_dist >= 13.0 {
                    continue;
                }

                let rw = if r >= 0.30 {
                    1.0
                } else {
                    0.5 * (1.0 - (PI * (r - 0.27) / 0.03).cos())
                };
                let aw = if angle_dist <= 10.0 {
                    1.0
                } else {
                    0.5 * (1.0 + (PI * (angle_dist - 10.0) / 3.0).cos())
                };
                mask[ky * FFT_TILE + kx] = 1.0 - 0.90 * (rw * aw);
            }
        }
        mask.try_into().unwrap()
    })
}

fn fft_1d(buf: &mut [Complex], inverse: bool) {
    debug_assert_eq!(buf.len(), FFT_TILE);
    let rev = bit_reverse_table();
    for (i, &rev_i) in rev.iter().enumerate() {
        let j = rev_i as usize;
        if i < j {
            buf.swap(i, j);
        }
    }

    let sign = if inverse { 1.0f32 } else { -1.0f32 };
    let mut len = 2usize;
    while len <= FFT_TILE {
        let half = len / 2;
        let angle = sign * 2.0 * PI / (len as f32);
        let wlen = Complex::new(angle.cos(), angle.sin());
        for start in (0..FFT_TILE).step_by(len) {
            let mut w = Complex::new(1.0, 0.0);
            for k in 0..half {
                let u = buf[start + k];
                let v = buf[start + k + half].mul(w);
                buf[start + k] = u.add(v);
                buf[start + k + half] = u.sub(v);
                w = w.mul(wlen);
            }
        }
        len <<= 1;
    }

    if inverse {
        let inv = 1.0 / (FFT_TILE as f32);
        for c in buf.iter_mut() {
            c.re *= inv;
            c.im *= inv;
        }
    }
}

fn transpose_tile(tile: &mut [Complex]) {
    for y in 0..FFT_TILE {
        for x in (y + 1)..FFT_TILE {
            tile.swap(y * FFT_TILE + x, x * FFT_TILE + y);
        }
    }
}

#[inline]
fn mirror_coord(mut v: isize, len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let last = (len - 1) as isize;
    while v < 0 || v > last {
        if v < 0 {
            v = -v;
        }
        if v > last {
            v = 2 * last - v;
        }
    }
    v as usize
}

fn filter_luma_plane(src: &[f32], width: usize, height: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; width * height];
    let mask = rainbow_mask();
    let mut tile = vec![Complex::default(); FFT_TILE * FFT_TILE];

    let mut y0 = 0usize;
    while y0 < height {
        let bh = (height - y0).min(FFT_STRIDE);
        let mut x0 = 0usize;
        while x0 < width {
            let bw = (width - x0).min(FFT_STRIDE);

            // Fill 256×256 tile with 32px mirror-padded halo
            for ty in 0..FFT_TILE {
                let sy = mirror_coord(y0 as isize + ty as isize - FFT_HALO as isize, height);
                let src_row = sy * width;
                let dst_row = ty * FFT_TILE;
                for tx in 0..FFT_TILE {
                    let sx = mirror_coord(x0 as isize + tx as isize - FFT_HALO as isize, width);
                    tile[dst_row + tx] = Complex::new(src[src_row + sx], 0.0);
                }
            }

            // Forward 2D FFT
            for row in tile.as_chunks_mut::<FFT_TILE>().0 {
                fft_1d(row, false);
            }
            transpose_tile(&mut tile);
            for row in tile.as_chunks_mut::<FFT_TILE>().0 {
                fft_1d(row, false);
            }

            // Attenuate diagonal Kaleido 3 CFA interference frequencies
            // Note: tile is currently transposed (kx, ky), and mask is symmetric across transpose.
            for (c, &gain) in tile.iter_mut().zip(mask.iter()) {
                c.re *= gain;
                c.im *= gain;
            }

            // Inverse 2D FFT
            for row in tile.as_chunks_mut::<FFT_TILE>().0 {
                fft_1d(row, true);
            }
            transpose_tile(&mut tile);
            for row in tile.as_chunks_mut::<FFT_TILE>().0 {
                fft_1d(row, true);
            }

            // Write back central valid region (overlap-save)
            for dy in 0..bh {
                let src_row = (dy + FFT_HALO) * FFT_TILE + FFT_HALO;
                let dst_row = (y0 + dy) * width + x0;
                for dx in 0..bw {
                    out[dst_row + dx] = tile[src_row + dx].re.clamp(0.0, 255.0);
                }
            }

            x0 += FFT_STRIDE;
        }
        y0 += FFT_STRIDE;
    }

    out
}

/// Suppress Kaleido 3 / Colorsoft rainbow moiré artifacts on an 8-bit grayscale page.
pub fn erase_rainbow_luma(luma: &mut [u8], width: u32, height: u32) {
    let (w, h) = (width as usize, height as usize);
    if w < 8 || h < 8 || luma.len() != w * h {
        return;
    }
    let src: Vec<f32> = luma.iter().map(|&v| v as f32).collect();
    let filtered = filter_luma_plane(&src, w, h);
    for (dst, val) in luma.iter_mut().zip(filtered) {
        *dst = val.round().clamp(0.0, 255.0) as u8;
    }
}

/// Suppress Kaleido 3 / Colorsoft rainbow moiré artifacts on a color RGB page by
/// filtering only the BT.601 luminance channel (leaving chroma U/V untouched).
pub fn erase_rainbow_rgb(rgb: &mut RgbImage) {
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    if w < 8 || h < 8 {
        return;
    }
    let raw: &mut [u8] = rgb.as_mut();
    let mut y_plane = Vec::with_capacity(w * h);
    for px in raw.as_chunks::<3>().0 {
        let y = 0.299 * px[0] as f32 + 0.587 * px[1] as f32 + 0.114 * px[2] as f32;
        y_plane.push(y);
    }
    let filtered = filter_luma_plane(&y_plane, w, h);
    for (i, px) in raw.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        let delta = filtered[i] - y_plane[i];
        px[0] = (px[0] as f32 + delta).round().clamp(0.0, 255.0) as u8;
        px[1] = (px[1] as f32 + delta).round().clamp(0.0, 255.0) as u8;
        px[2] = (px[2] as f32 + delta).round().clamp(0.0, 255.0) as u8;
    }
}
