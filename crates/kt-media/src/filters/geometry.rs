//! Double-page spread transforms (Keep / Split / Rotate / Both with content-aware center-seam
//! finding) and vertical webtoon strip slicing.

use image::{GrayImage, RgbImage, imageops};
use kt_core::settings::SpreadMode;

/// Find the lowest-energy vertical gutter seam within `[47%, 53%]` of spread width so off-center
/// scans never slice speech bubbles or panel borders at exact `w / 2`.
fn find_best_split_x<const CH: usize>(raw: &[u8], w: u32, h: u32) -> u32 {
    let mid = w / 2;
    let lo = ((w * 47) / 100).max(2);
    let hi = ((w * 53) / 100).min(w.saturating_sub(3));
    if hi <= lo || h < 32 {
        return mid;
    }
    let stride = (w as usize) * CH;
    let y_step = ((h as usize) / 256).max(1);
    let mut best_x = mid;
    let mut best_cost = u64::MAX;

    for x in lo..=hi {
        let mut cross_energy = 0u64;
        let mut col_var = 0u64;
        let mut content_pen = 0u64;
        let mut prev_v: Option<u8> = None;
        let x_u = x as usize;
        for y in (0..h as usize).step_by(y_step) {
            let row = &raw[y * stride..(y + 1) * stride];
            let luma_at = |col: usize| -> (u8, u8) {
                if CH == 1 {
                    (row[col], 0)
                } else {
                    let o = col * 3;
                    let (r, g, b) = (row[o], row[o + 1], row[o + 2]);
                    let l = ((77u32 * r as u32 + 150 * g as u32 + 29 * b as u32 + 128) >> 8) as u8;
                    let ch = r.max(g).max(b) - r.min(g).min(b);
                    (l, ch)
                }
            };
            let (lc, ch) = luma_at(x_u);
            let (ll, _) = luma_at(x_u - 1);
            let (lr, _) = luma_at(x_u + 1);
            cross_energy += u64::from(lc.abs_diff(ll)) + u64::from(lc.abs_diff(lr));
            if !(ch <= 24 && (lc >= 232 || lc <= 24)) {
                content_pen += 32;
            }
            if let Some(pv) = prev_v {
                col_var += u64::from(lc.abs_diff(pv));
            }
            prev_v = Some(lc);
        }
        // Small center-distance tie-breaker keeps exact `w/2` on uniform/symmetric digital spreads.
        let dist_pen = u64::from(x.abs_diff(mid)) * 12;
        let cost = cross_energy * 2 + col_var + content_pen + dist_pen;
        if cost < best_cost {
            best_cost = cost;
            best_x = x;
        }
    }
    best_x
}

fn split_raw_halves<const CH: usize>(raw: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, Vec<u8>, u32) {
    let mid = find_best_split_x::<CH>(raw, w, h);
    let left_w = mid;
    let right_w = w - mid;
    let left_stride = (left_w as usize) * CH;
    let right_stride = (right_w as usize) * CH;
    let full_stride = (w as usize) * CH;
    let mut left_buf = Vec::with_capacity(left_stride * (h as usize));
    let mut right_buf = Vec::with_capacity(right_stride * (h as usize));
    for row in raw.chunks_exact(full_stride) {
        left_buf.extend_from_slice(&row[..left_stride]);
        right_buf.extend_from_slice(&row[left_stride..]);
    }
    (left_buf, left_w, right_buf, right_w)
}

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
            let (left_buf, left_w, right_buf, right_w) = split_raw_halves::<3>(rgb.as_raw(), w, h);
            let left =
                RgbImage::from_raw(left_w, h, left_buf).expect("valid left split dimensions");
            let right =
                RgbImage::from_raw(right_w, h, right_buf).expect("valid right split dimensions");
            if direction == "rtl" {
                (vec![right, left], true)
            } else {
                (vec![left, right], true)
            }
        }
        SpreadMode::Both => {
            let rotated = imageops::rotate90(&rgb);
            let (left_buf, left_w, right_buf, right_w) = split_raw_halves::<3>(rgb.as_raw(), w, h);
            let left =
                RgbImage::from_raw(left_w, h, left_buf).expect("valid left split dimensions");
            let right =
                RgbImage::from_raw(right_w, h, right_buf).expect("valid right split dimensions");
            if direction == "rtl" {
                (vec![rotated, right, left], true)
            } else {
                (vec![rotated, left, right], true)
            }
        }
    }
}

/// 1-channel grayscale variant of [`apply_spread_mode`] for native `GrayImage` pipelines.
pub fn apply_spread_mode_luma(
    gray: GrayImage,
    mode: SpreadMode,
    direction: &str,
) -> (Vec<GrayImage>, bool) {
    let (w, h) = gray.dimensions();
    if mode == SpreadMode::Keep || w < 128 || h == 0 || (w as f32) / (h as f32) < 1.25 {
        return (vec![gray], false);
    }
    match mode {
        SpreadMode::Keep => (vec![gray], false),
        SpreadMode::Rotate => (vec![imageops::rotate90(&gray)], true),
        SpreadMode::Split => {
            let (left_buf, left_w, right_buf, right_w) = split_raw_halves::<1>(gray.as_raw(), w, h);
            let left =
                GrayImage::from_raw(left_w, h, left_buf).expect("valid left split dimensions");
            let right =
                GrayImage::from_raw(right_w, h, right_buf).expect("valid right split dimensions");
            if direction == "rtl" {
                (vec![right, left], true)
            } else {
                (vec![left, right], true)
            }
        }
        SpreadMode::Both => {
            let rotated = imageops::rotate90(&gray);
            let (left_buf, left_w, right_buf, right_w) = split_raw_halves::<1>(gray.as_raw(), w, h);
            let left =
                GrayImage::from_raw(left_w, h, left_buf).expect("valid left split dimensions");
            let right =
                GrayImage::from_raw(right_w, h, right_buf).expect("valid right split dimensions");
            if direction == "rtl" {
                (vec![rotated, right, left], true)
            } else {
                (vec![rotated, left, right], true)
            }
        }
    }
}

fn row_color_spread(rgb: &RgbImage, y: u32) -> u32 {
    let w = rgb.width() as usize;
    let step = (w / 128).max(1);
    let raw = rgb.as_raw();
    let row = &raw[(y as usize) * w * 3..(y as usize + 1) * w * 3];
    let mut min_r = 255u32;
    let mut max_r = 0u32;
    let mut min_g = 255u32;
    let mut max_g = 0u32;
    let mut min_b = 255u32;
    let mut max_b = 0u32;
    let mut x = 0usize;
    while x < w {
        let off = x * 3;
        let r = row[off] as u32;
        let g = row[off + 1] as u32;
        let b = row[off + 2] as u32;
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

fn row_luma_spread(gray: &GrayImage, y: u32) -> u32 {
    let w = gray.width() as usize;
    let step = (w / 128).max(1);
    let raw = gray.as_raw();
    let row = &raw[(y as usize) * w..(y as usize + 1) * w];
    let mut min_y = 255u32;
    let mut max_y = 0u32;
    let mut x = 0usize;
    while x < w {
        let v = row[x] as u32;
        min_y = min_y.min(v);
        max_y = max_y.max(v);
        x += step;
    }
    // Scale by 3 to match RGB's (max_r - min_r) + (max_g - min_g) + (max_b - min_b) <= 24 threshold.
    (max_y - min_y) * 3
}

fn compute_webtoon_cut_ranges(
    w: u32,
    h: u32,
    mut row_spread: impl FnMut(u32) -> u32,
) -> Vec<(u32, u32)> {
    let target_h = ((w as f32) * 1.45).round().clamp(128.0, 60_000.0) as u32;
    let min_h = ((target_h as f32) * 0.55).round().max(64.0) as u32;
    let max_h = ((target_h as f32) * 1.25).round().min(65_000.0) as u32;

    let mut ranges = Vec::new();
    let mut y = 0u32;
    while y < h {
        let remaining = h - y;
        if remaining <= max_h {
            ranges.push((y, remaining));
            break;
        }

        let search_start = y.saturating_add(min_h).min(h - 1);
        let search_end = y.saturating_add(max_h).min(h - 1);
        let ideal = y.saturating_add(target_h).min(search_end);

        // Find contiguous uniform-gutter runs (row_spread <= 24) and also track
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
            let spread = row_spread(row);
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
        ranges.push((y, cut_y - y));
        y = cut_y;
    }
    ranges
}

/// Slice tall vertical webtoon/manhwa strips (`height / width >= 2.0`) at horizontal
/// panel gutter breaks into e-reader-friendly pages (~1 : 1.45 aspect ratio).
pub fn slice_webtoon_strip(rgb: RgbImage) -> (Vec<RgbImage>, bool) {
    let (w, h) = rgb.dimensions();
    if w < 64 || h == 0 || (h as f32) / (w as f32) < 2.0 {
        return (vec![rgb], false);
    }

    let ranges = compute_webtoon_cut_ranges(w, h, |row| row_color_spread(&rgb, row));
    if ranges.len() <= 1 {
        return (vec![rgb], false);
    }

    // Consume `raw` bottom-to-top via `split_off` so peak RAM stays ~1x instead of 2x
    // and each slice is a single contiguous memcpy.
    let row_stride = (w as usize) * 3;
    let mut raw = rgb.into_raw();
    let mut slices = Vec::with_capacity(ranges.len());
    for &(y0, sh) in ranges.iter().rev() {
        let chunk = if y0 == 0 {
            let mut top = std::mem::take(&mut raw);
            top.truncate((sh as usize) * row_stride);
            top.shrink_to_fit();
            top
        } else {
            raw.split_off((y0 as usize) * row_stride)
        };
        slices.push(RgbImage::from_raw(w, sh, chunk).expect("valid webtoon slice dimensions"));
    }
    slices.reverse();

    let sliced = slices.len() > 1;
    (slices, sliced)
}

/// 1-channel grayscale variant of [`slice_webtoon_strip`] for native `GrayImage` pipelines.
pub fn slice_webtoon_strip_luma(gray: GrayImage) -> (Vec<GrayImage>, bool) {
    let (w, h) = gray.dimensions();
    if w < 64 || h == 0 || (h as f32) / (w as f32) < 2.0 {
        return (vec![gray], false);
    }

    let ranges = compute_webtoon_cut_ranges(w, h, |row| row_luma_spread(&gray, row));
    if ranges.len() <= 1 {
        return (vec![gray], false);
    }

    let row_stride = w as usize;
    let mut raw = gray.into_raw();
    let mut slices = Vec::with_capacity(ranges.len());
    for &(y0, sh) in ranges.iter().rev() {
        let chunk = if y0 == 0 {
            let mut top = std::mem::take(&mut raw);
            top.truncate((sh as usize) * row_stride);
            top.shrink_to_fit();
            top
        } else {
            raw.split_off((y0 as usize) * row_stride)
        };
        slices.push(GrayImage::from_raw(w, sh, chunk).expect("valid webtoon slice dimensions"));
    }
    slices.reverse();

    let sliced = slices.len() > 1;
    (slices, sliced)
}
