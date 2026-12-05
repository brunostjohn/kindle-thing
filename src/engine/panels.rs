use image::{DynamicImage, GenericImageView as _, imageops::FilterType};
use std::collections::VecDeque;

const MAX_WORKING_DIM: u32 = 640;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl PanelRect {
    pub const fn right(self) -> u32 {
        self.x.saturating_add(self.width)
    }

    pub const fn bottom(self) -> u32 {
        self.y.saturating_add(self.height)
    }

    pub const fn area(self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    fn intersection_area(self, other: Self) -> u64 {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 || y1 <= y0 {
            0
        } else {
            ((x1 - x0) as u64) * ((y1 - y0) as u64)
        }
    }

    fn union(self, other: Self) -> Self {
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Self {
            x: x0,
            y: y0,
            width: x1.saturating_sub(x0),
            height: y1.saturating_sub(y0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DetectedPanel {
    pub ordinal: u32,
    pub rect: PanelRect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PagePanelAnalysis {
    pub page_width: u32,
    pub page_height: u32,
    pub panels: Vec<DetectedPanel>,
    pub backdrop_argb: u32,
    pub backdrop_opacity_pct: u8,
}

fn sample_backdrop_from_luma(luma: &[u8], gw: usize, gh: usize) -> (u32, u8) {
    if gw == 0 || gh == 0 {
        return (0xFF00_0000, 92);
    }
    let band_x = ((gw as f32) * 0.03).ceil().max(1.0) as usize;
    let band_y = ((gh as f32) * 0.03).ceil().max(1.0) as usize;
    let mut hist = [0u32; 256];
    let mut count = 0u32;
    for y in 0..gh {
        let row = &luma[y * gw..(y + 1) * gw];
        if y < band_y || y >= gh.saturating_sub(band_y) {
            for &v in row {
                hist[v as usize] += 1;
            }
            count += gw as u32;
        } else {
            let left_end = band_x.min(gw);
            for &v in &row[..left_end] {
                hist[v as usize] += 1;
            }
            let right_start = gw.saturating_sub(band_x).max(left_end);
            for &v in &row[right_start..] {
                hist[v as usize] += 1;
            }
            count += (left_end + (gw - right_start)) as u32;
        }
    }
    let median = histogram_percentile(&hist, count, 50);
    if median >= 200 {
        (0xFFFF_FFFF, 92)
    } else if median <= 55 {
        (0xFF00_0000, 92)
    } else {
        (0xFF14_1414, 88)
    }
}

/// Sample the outer 3% perimeter ring of a comic/manga page to choose a matching Guided View
/// backdrop color (white/light gutter -> white mask, black/dark gutter -> black mask).
pub fn sample_backdrop_argb(img: &DynamicImage) -> (u32, u8) {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return (0xFF00_0000, 92);
    }
    if w.max(h) > 256 {
        let small = img.resize(256, 256, FilterType::Nearest).into_luma8();
        sample_backdrop_from_luma(
            small.as_raw(),
            small.width() as usize,
            small.height() as usize,
        )
    } else if let Some(gray) = img.as_luma8() {
        sample_backdrop_from_luma(gray.as_raw(), gray.width() as usize, gray.height() as usize)
    } else {
        let gray = img.to_luma8();
        sample_backdrop_from_luma(gray.as_raw(), gray.width() as usize, gray.height() as usize)
    }
}

/// Detect comic/manga panels from raw encoded image bytes (JPEG/PNG/WebP/GIF).
pub fn detect_panels_from_bytes(bytes: &[u8], rtl: bool) -> Option<PagePanelAnalysis> {
    let img = image::load_from_memory(bytes).ok()?;
    Some(detect_panels_from_image(&img, rtl))
}

/// Pure-Rust hybrid panel detector combining Kindle Create's classical Sobel, morphological close,
/// and connected-components contour pass with recursive XY gutter-projection splitting (for
/// borderless manga and speech-bubble-bridged gutters) and recursive XY-tree LTR/RTL reading-order
/// sorting.
pub fn detect_panels_from_image(img: &DynamicImage, rtl: bool) -> PagePanelAnalysis {
    let (page_w, page_h) = img.dimensions();
    if page_w < 64 || page_h < 64 {
        let (backdrop_argb, backdrop_opacity_pct) = sample_backdrop_argb(img);
        return PagePanelAnalysis {
            page_width: page_w,
            page_height: page_h,
            panels: Vec::new(),
            backdrop_argb,
            backdrop_opacity_pct,
        };
    }

    // Resize ONCE and reuse the same grayscale working buffer for both backdrop sampling and panel detection.
    let owned_gray;
    let gray_ref: &image::GrayImage = if page_w.max(page_h) > MAX_WORKING_DIM {
        owned_gray = img
            .resize(MAX_WORKING_DIM, MAX_WORKING_DIM, FilterType::Triangle)
            .into_luma8();
        &owned_gray
    } else if let Some(luma) = img.as_luma8() {
        luma
    } else {
        owned_gray = img.to_luma8();
        &owned_gray
    };
    let (w, h) = (gray_ref.width() as usize, gray_ref.height() as usize);
    let luma = gray_ref.as_raw();
    let (backdrop_argb, backdrop_opacity_pct) = sample_backdrop_from_luma(luma, w, h);

    // 1. Estimate gutter luminance & perimeter uniformity from outer 2% border ring
    let (bg_luma, border_uniformity) = estimate_border_luma(luma, w, h);
    let has_uniform_gutter = border_uniformity >= 0.45 || bg_luma >= 210 || bg_luma <= 45;

    // 2. Separable 5-tap Gaussian blur [1, 4, 6, 4, 1] / 16
    let blurred = gaussian_blur_5(luma, w, h);

    // 3. 3x3 Sobel gradient magnitude |Gx| + |Gy|
    let (grad, grad_thresh) = sobel_magnitude_and_threshold(&blurred, w, h);

    // 4. Dual foreground mask: strong edge OR (when a real margin/gutter exists) clearly distinct from gutter
    let mut fg = vec![0u8; w * h];
    for i in 0..(w * h) {
        let diff = (luma[i] as i16 - bg_luma as i16).unsigned_abs();
        if grad[i] >= grad_thresh || (has_uniform_gutter && diff >= 24) {
            fg[i] = 1;
        }
    }

    // 5. O(W*H) separable morphological close (dilate -> erode) to bridge small border breaks
    let close_radius = (w.min(h) / 140).clamp(2, 5);
    let closed = morph_close(&fg, w, h, close_radius);

    // 6. Exterior flood fill from canvas boundary to fill interior holes cleanly
    let filled = fill_interior_holes(&closed, w, h);

    // 7. Connected components extraction
    let raw_boxes = extract_connected_boxes(&filled, w, h);

    // 8. Filter noise blobs and apply recursive XY gutter projection to oversized blobs
    let page_area = (w * h) as u64;
    let min_w = ((w as f64) * 0.08).round().max(12.0) as u32;
    let min_h = ((h as f64) * 0.06).round().max(12.0) as u32;
    let min_area = (page_area as f64 * 0.012).round() as u64;

    let mut candidates: Vec<PanelRect> = raw_boxes
        .into_iter()
        .filter(|b| b.width >= min_w && b.height >= min_h && b.area() >= min_area)
        .collect();

    let whole = PanelRect {
        x: 0,
        y: 0,
        width: w as u32,
        height: h as u32,
    };

    let mut split_results: Vec<PanelRect> = Vec::new();
    if candidates.len() <= 1 {
        // Fallback / borderless manga / touching frame pass on the whole page or single box
        let seed = candidates.first().copied().unwrap_or(whole);
        recursive_xy_split(seed, &fg, &grad, w, h, min_w, min_h, 0, &mut split_results);
    } else {
        for rect in candidates.drain(..) {
            if rect.area() * 100 > page_area * 35 {
                let mut sub = Vec::new();
                recursive_xy_split(rect, &fg, &grad, w, h, min_w, min_h, 0, &mut sub);
                if sub.len() > 1 {
                    split_results.extend(sub);
                } else {
                    split_results.push(rect);
                }
            } else {
                split_results.push(rect);
            }
        }
    }

    // 9. Suppress contained boxes & merge high-overlap duplicates
    let mut cleaned = suppress_and_merge(split_results, min_w, min_h, min_area);

    // 10. A genuine multi-panel Guided View page has >= 2 panels; single-panel covers and
    //     full-bleed splashes fall back cleanly to full-page / Virtual Panels view.
    if cleaned.len() < 2 {
        return PagePanelAnalysis {
            page_width: page_w,
            page_height: page_h,
            panels: Vec::new(),
            backdrop_argb,
            backdrop_opacity_pct,
        };
    }

    // 11. Scale back to original page resolution with subtle breathing padding
    let sx = page_w as f64 / w as f64;
    let sy = page_h as f64 / h as f64;
    let pad_x = ((page_w as f64) * 0.012).round() as u32;
    let pad_y = ((page_h as f64) * 0.012).round() as u32;
    let mut full_rects: Vec<PanelRect> = cleaned
        .drain(..)
        .map(|r| {
            let x0 = ((r.x as f64) * sx).floor() as u32;
            let y0 = ((r.y as f64) * sy).floor() as u32;
            let x1 = (((r.right() as f64) * sx).ceil() as u32).min(page_w);
            let y1 = (((r.bottom() as f64) * sy).ceil() as u32).min(page_h);
            let px0 = x0.saturating_sub(pad_x);
            let py0 = y0.saturating_sub(pad_y);
            let px1 = x1.saturating_add(pad_x).min(page_w);
            let py1 = y1.saturating_add(pad_y).min(page_h);
            PanelRect {
                x: px0,
                y: py0,
                width: px1.saturating_sub(px0).max(1),
                height: py1.saturating_sub(py0).max(1),
            }
        })
        .collect();

    // Cap to 16 panels max for sane Guided View UX
    if full_rects.len() > 16 {
        full_rects.sort_by_key(|r| std::cmp::Reverse(r.area()));
        full_rects.truncate(16);
    }

    // 12. Sort in true comic/manga reading order via recursive XY-tree partitioning
    sort_panels_reading_order(&mut full_rects, rtl);

    let panels = full_rects
        .into_iter()
        .enumerate()
        .map(|(i, rect)| DetectedPanel {
            ordinal: (i + 1) as u32,
            rect,
        })
        .collect();

    PagePanelAnalysis {
        page_width: page_w,
        page_height: page_h,
        panels,
        backdrop_argb,
        backdrop_opacity_pct,
    }
}

/// Sort panel rectangles in reading order using recursive XY-tree partitioning:
/// - Horizontal cuts partition top-to-bottom bands.
/// - Vertical cuts partition columns left-to-right (`!rtl`) or right-to-left (`rtl`).
pub fn sort_panels_reading_order(rects: &mut [PanelRect], rtl: bool) {
    if rects.len() <= 1 {
        return;
    }
    let sorted = xy_tree_order(rects, rtl, 0);
    rects.copy_from_slice(&sorted);
}

fn xy_tree_order(rects: &[PanelRect], rtl: bool, depth: usize) -> Vec<PanelRect> {
    if rects.len() <= 1 {
        return rects.to_vec();
    }
    if depth >= 12 {
        return fallback_row_sort(rects, rtl);
    }

    // Try horizontal band split first (top-to-bottom reading rows)
    if let Some((upper, lower)) = try_horizontal_partition(rects) {
        let mut out = xy_tree_order(&upper, rtl, depth + 1);
        out.extend(xy_tree_order(&lower, rtl, depth + 1));
        return out;
    }

    // Otherwise try vertical column split (RTL: right column first; LTR: left column first)
    if let Some((left, right)) = try_vertical_partition(rects) {
        return if rtl {
            let mut out = xy_tree_order(&right, rtl, depth + 1);
            out.extend(xy_tree_order(&left, rtl, depth + 1));
            out
        } else {
            let mut out = xy_tree_order(&left, rtl, depth + 1);
            out.extend(xy_tree_order(&right, rtl, depth + 1));
            out
        };
    }

    fallback_row_sort(rects, rtl)
}

fn try_horizontal_partition(rects: &[PanelRect]) -> Option<(Vec<PanelRect>, Vec<PanelRect>)> {
    let mut by_top: Vec<PanelRect> = rects.to_vec();
    by_top.sort_by_key(|r| (r.y, r.x));

    // Sweep cut lines after each box's bottom edge
    let mut best_cut: Option<(i64, usize)> = None;
    for split_idx in 1..by_top.len() {
        let upper_max_bottom = by_top[..split_idx]
            .iter()
            .map(|r| r.bottom())
            .max()
            .unwrap_or(0);
        let lower_min_top = by_top[split_idx..]
            .iter()
            .map(|r| r.y)
            .min()
            .unwrap_or(u32::MAX);
        // Allow small vertical overlap tolerance (up to 25% of the shorter boundary panel)
        let min_h = by_top[..split_idx]
            .iter()
            .chain(by_top[split_idx..].iter())
            .map(|r| r.height)
            .min()
            .unwrap_or(1);
        let tol = (min_h / 4) as i64;
        let gap = lower_min_top as i64 - upper_max_bottom as i64;
        if gap >= -tol {
            // Verify every upper panel's center is above every lower panel's center
            let max_upper_cy = by_top[..split_idx]
                .iter()
                .map(|r| r.y + r.height / 2)
                .max()
                .unwrap_or(0);
            let min_lower_cy = by_top[split_idx..]
                .iter()
                .map(|r| r.y + r.height / 2)
                .min()
                .unwrap_or(u32::MAX);
            if max_upper_cy < min_lower_cy && best_cut.is_none_or(|(best_gap, _)| gap > best_gap) {
                best_cut = Some((gap, split_idx));
            }
        }
    }

    let (_, idx) = best_cut?;
    Some((by_top[..idx].to_vec(), by_top[idx..].to_vec()))
}

fn try_vertical_partition(rects: &[PanelRect]) -> Option<(Vec<PanelRect>, Vec<PanelRect>)> {
    let mut by_left: Vec<PanelRect> = rects.to_vec();
    by_left.sort_by_key(|r| (r.x, r.y));

    let mut best_cut: Option<(i64, usize)> = None;
    for split_idx in 1..by_left.len() {
        let left_max_right = by_left[..split_idx]
            .iter()
            .map(|r| r.right())
            .max()
            .unwrap_or(0);
        let right_min_left = by_left[split_idx..]
            .iter()
            .map(|r| r.x)
            .min()
            .unwrap_or(u32::MAX);
        let min_w = by_left[..split_idx]
            .iter()
            .chain(by_left[split_idx..].iter())
            .map(|r| r.width)
            .min()
            .unwrap_or(1);
        let tol = (min_w / 4) as i64;
        let gap = right_min_left as i64 - left_max_right as i64;
        if gap >= -tol {
            let max_left_cx = by_left[..split_idx]
                .iter()
                .map(|r| r.x + r.width / 2)
                .max()
                .unwrap_or(0);
            let min_right_cx = by_left[split_idx..]
                .iter()
                .map(|r| r.x + r.width / 2)
                .min()
                .unwrap_or(u32::MAX);
            if max_left_cx < min_right_cx && best_cut.is_none_or(|(best_gap, _)| gap > best_gap) {
                best_cut = Some((gap, split_idx));
            }
        }
    }

    let (_, idx) = best_cut?;
    Some((by_left[..idx].to_vec(), by_left[idx..].to_vec()))
}

fn fallback_row_sort(rects: &[PanelRect], rtl: bool) -> Vec<PanelRect> {
    let mut out = rects.to_vec();
    let bucket = out.iter().map(|r| r.height).min().unwrap_or(32).max(16) / 2;
    let bucket = bucket.max(8);
    out.sort_by(|a, b| {
        let ra = a.y / bucket;
        let rb = b.y / bucket;
        if ra != rb {
            return ra.cmp(&rb);
        }
        if rtl {
            b.right().cmp(&a.right())
        } else {
            a.x.cmp(&b.x)
        }
    });
    out
}

fn histogram_percentile(hist: &[u32; 256], total: u32, pct: u32) -> u8 {
    if total == 0 {
        return 255;
    }
    let target = (total as u64 * pct as u64) / 100;
    let mut acc = 0u64;
    for (v, &c) in hist.iter().enumerate() {
        acc += c as u64;
        if acc >= target {
            return v as u8;
        }
    }
    255
}

fn estimate_border_luma(luma: &[u8], w: usize, h: usize) -> (u8, f32) {
    let bx = (w / 50).max(2);
    let by = (h / 50).max(2);
    let mut hist = [0u32; 256];
    let mut total = 0u32;
    for y in 0..h {
        let in_y = y < by || y >= h.saturating_sub(by);
        let row = y * w;
        for x in 0..w {
            if in_y || x < bx || x >= w.saturating_sub(bx) {
                hist[luma[row + x] as usize] += 1;
                total += 1;
            }
        }
    }
    let median = histogram_percentile(&hist, total, 50);
    let lo = median.saturating_sub(18) as usize;
    let hi = median.saturating_add(18) as usize;
    let uniform: u32 = hist[lo..=hi].iter().sum();
    (median, uniform as f32 / total.max(1) as f32)
}

fn gaussian_blur_5(src: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut tmp = vec![0u8; w * h];
    for y in 0..h {
        let srow = &src[y * w..(y + 1) * w];
        let drow = &mut tmp[y * w..(y + 1) * w];
        if w >= 5 {
            for x in 0..2usize {
                let sum = srow[x.saturating_sub(2)] as u32
                    + 4 * srow[x.saturating_sub(1)] as u32
                    + 6 * srow[x] as u32
                    + 4 * srow[x + 1] as u32
                    + srow[x + 2] as u32;
                drow[x] = ((sum + 8) >> 4) as u8;
            }
            for x in 2..w - 2 {
                let sum = srow[x - 2] as u32
                    + 4 * srow[x - 1] as u32
                    + 6 * srow[x] as u32
                    + 4 * srow[x + 1] as u32
                    + srow[x + 2] as u32;
                drow[x] = ((sum + 8) >> 4) as u8;
            }
            for x in (w - 2)..w {
                let sum = srow[x - 2] as u32
                    + 4 * srow[x - 1] as u32
                    + 6 * srow[x] as u32
                    + 4 * srow[(x + 1).min(w - 1)] as u32
                    + srow[(x + 2).min(w - 1)] as u32;
                drow[x] = ((sum + 8) >> 4) as u8;
            }
        } else {
            for x in 0..w {
                let sum = srow[x.saturating_sub(2)] as u32
                    + 4 * srow[x.saturating_sub(1)] as u32
                    + 6 * srow[x] as u32
                    + 4 * srow[(x + 1).min(w - 1)] as u32
                    + srow[(x + 2).min(w - 1)] as u32;
                drow[x] = ((sum + 8) >> 4) as u8;
            }
        }
    }
    let mut dst = vec![0u8; w * h];
    for y in 0..h {
        let r_m2 = &tmp[y.saturating_sub(2) * w..(y.saturating_sub(2) + 1) * w];
        let r_m1 = &tmp[y.saturating_sub(1) * w..(y.saturating_sub(1) + 1) * w];
        let r_0 = &tmp[y * w..(y + 1) * w];
        let r_p1 = &tmp[(y + 1).min(h - 1) * w..((y + 1).min(h - 1) + 1) * w];
        let r_p2 = &tmp[(y + 2).min(h - 1) * w..((y + 2).min(h - 1) + 1) * w];
        let drow = &mut dst[y * w..(y + 1) * w];
        for x in 0..w {
            let sum = r_m2[x] as u32
                + 4 * r_m1[x] as u32
                + 6 * r_0[x] as u32
                + 4 * r_p1[x] as u32
                + r_p2[x] as u32;
            drow[x] = ((sum + 8) >> 4) as u8;
        }
    }
    dst
}

fn sobel_magnitude_and_threshold(src: &[u8], w: usize, h: usize) -> (Vec<u16>, u16) {
    let mut grad = vec![0u16; w * h];
    let mut hist = [0u32; 256];
    let mut count = 0u32;
    for y in 1..h.saturating_sub(1) {
        let r0 = (y - 1) * w;
        let r1 = y * w;
        let r2 = (y + 1) * w;
        for x in 1..w.saturating_sub(1) {
            let tl = src[r0 + x - 1] as i32;
            let tc = src[r0 + x] as i32;
            let tr = src[r0 + x + 1] as i32;
            let ml = src[r1 + x - 1] as i32;
            let mr = src[r1 + x + 1] as i32;
            let bl = src[r2 + x - 1] as i32;
            let bc = src[r2 + x] as i32;
            let br = src[r2 + x + 1] as i32;
            let gx = -tl + tr - 2 * ml + 2 * mr - bl + br;
            let gy = -tl - 2 * tc - tr + bl + 2 * bc + br;
            let mag = (gx.abs() + gy.abs()).min(1020) as u16;
            grad[r1 + x] = mag;
            hist[(mag >> 2).min(255) as usize] += 1;
            count += 1;
        }
    }
    let p80 = (histogram_percentile(&hist, count, 80) as u16) << 2;
    let thresh = p80.clamp(36, 140);
    (grad, thresh)
}

/// O(W*H) separable morphological close = dilate(radius) followed by erode(radius),
/// reusing two ping-pong buffers and performing the vertical pass in cache-friendly row-major order.
fn morph_close(mask: &[u8], w: usize, h: usize, radius: usize) -> Vec<u8> {
    let mut tmp = vec![0u8; w * h];
    let mut dilated = vec![0u8; w * h];
    let mut prefix = vec![0u32; w + 1];
    let mut col_sum = vec![0u32; w];

    morph_1d_separable_into(
        mask,
        &mut tmp,
        &mut dilated,
        &mut prefix,
        &mut col_sum,
        w,
        h,
        radius,
        true,
    );
    let mut closed = vec![0u8; w * h];
    morph_1d_separable_into(
        &dilated,
        &mut tmp,
        &mut closed,
        &mut prefix,
        &mut col_sum,
        w,
        h,
        radius,
        false,
    );
    closed
}

#[allow(clippy::too_many_arguments)]
fn morph_1d_separable_into(
    mask: &[u8],
    tmp: &mut [u8],
    out: &mut [u8],
    prefix: &mut [u32],
    col_sum: &mut [u32],
    w: usize,
    h: usize,
    radius: usize,
    dilate: bool,
) {
    // Horizontal pass via prefix sum
    for y in 0..h {
        let srow = &mask[y * w..(y + 1) * w];
        let trow = &mut tmp[y * w..(y + 1) * w];
        prefix[0] = 0;
        let mut acc = 0u32;
        for x in 0..w {
            acc += srow[x] as u32;
            prefix[x + 1] = acc;
        }
        if dilate {
            for (x, out) in trow.iter_mut().enumerate().take(w) {
                let l = x.saturating_sub(radius);
                let r = (x + radius + 1).min(w);
                *out = u8::from(prefix[r] - prefix[l] > 0);
            }
        } else {
            for (x, out) in trow.iter_mut().enumerate().take(w) {
                let l = x.saturating_sub(radius);
                let r = (x + radius + 1).min(w);
                let span = (r - l) as u32;
                *out = u8::from(prefix[r] - prefix[l] == span);
            }
        }
    }

    // Vertical pass in row-major order via running sliding-window column sums (sequential cache access)
    col_sum.fill(0);
    let init_end = (radius + 1).min(h);
    for y in 0..init_end {
        let trow = &tmp[y * w..(y + 1) * w];
        for x in 0..w {
            col_sum[x] += trow[x] as u32;
        }
    }
    for y in 0..h {
        let t = y.saturating_sub(radius);
        let b = (y + radius + 1).min(h);
        let span = (b - t) as u32;
        let orow = &mut out[y * w..(y + 1) * w];
        if dilate {
            for x in 0..w {
                orow[x] = u8::from(col_sum[x] > 0);
            }
        } else {
            for x in 0..w {
                orow[x] = u8::from(col_sum[x] == span);
            }
        }
        // Slide vertical window down by 1 row for next iteration (y + 1)
        if y + 1 < h {
            if y >= radius {
                let old_row = &tmp[(y - radius) * w..(y - radius + 1) * w];
                for x in 0..w {
                    col_sum[x] -= old_row[x] as u32;
                }
            }
            let add_y = y + radius + 1;
            if add_y < h {
                let new_row = &tmp[add_y * w..(add_y + 1) * w];
                for x in 0..w {
                    col_sum[x] += new_row[x] as u32;
                }
            }
        }
    }
}

/// Flood-fill background pixels reachable from the canvas perimeter; everything else is solid panel.
fn fill_interior_holes(mask: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut exterior = vec![0u8; w * h];
    let mut queue = VecDeque::new();
    for x in 0..w {
        if mask[x] == 0 {
            exterior[x] = 1;
            queue.push_back((x, 0usize));
        }
        let bot = (h - 1) * w + x;
        if mask[bot] == 0 && exterior[bot] == 0 {
            exterior[bot] = 1;
            queue.push_back((x, h - 1));
        }
    }
    for y in 1..h.saturating_sub(1) {
        let left = y * w;
        if mask[left] == 0 && exterior[left] == 0 {
            exterior[left] = 1;
            queue.push_back((0usize, y));
        }
        let right = y * w + (w - 1);
        if mask[right] == 0 && exterior[right] == 0 {
            exterior[right] = 1;
            queue.push_back((w - 1, y));
        }
    }
    while let Some((cx, cy)) = queue.pop_front() {
        let neighbors = [
            (cx.wrapping_sub(1), cy),
            (cx + 1, cy),
            (cx, cy.wrapping_sub(1)),
            (cx, cy + 1),
        ];
        for (nx, ny) in neighbors {
            if nx < w && ny < h {
                let idx = ny * w + nx;
                if mask[idx] == 0 && exterior[idx] == 0 {
                    exterior[idx] = 1;
                    queue.push_back((nx, ny));
                }
            }
        }
    }
    for e in &mut exterior {
        *e = u8::from(*e == 0);
    }
    exterior
}

fn extract_connected_boxes(mask: &[u8], w: usize, h: usize) -> Vec<PanelRect> {
    let mut visited = vec![0u8; w * h];
    let mut queue = VecDeque::new();
    let mut boxes = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let start = y * w + x;
            if mask[start] == 0 || visited[start] != 0 {
                continue;
            }
            visited[start] = 1;
            queue.push_back((x, y));
            let (mut min_x, mut max_x) = (x, x);
            let (mut min_y, mut max_y) = (y, y);
            while let Some((cx, cy)) = queue.pop_front() {
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);
                for dy in -1isize..=1 {
                    let ny = cy as isize + dy;
                    if ny < 0 || ny >= h as isize {
                        continue;
                    }
                    let nyu = ny as usize;
                    for dx in -1isize..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = cx as isize + dx;
                        if nx < 0 || nx >= w as isize {
                            continue;
                        }
                        let nxu = nx as usize;
                        let nidx = nyu * w + nxu;
                        if mask[nidx] != 0 && visited[nidx] == 0 {
                            visited[nidx] = 1;
                            queue.push_back((nxu, nyu));
                        }
                    }
                }
            }
            boxes.push(PanelRect {
                x: min_x as u32,
                y: min_y as u32,
                width: (max_x - min_x + 1) as u32,
                height: (max_y - min_y + 1) as u32,
            });
        }
    }
    boxes
}

#[allow(clippy::too_many_arguments)]
fn recursive_xy_split(
    region: PanelRect,
    fg: &[u8],
    grad: &[u16],
    w: usize,
    h: usize,
    min_w: u32,
    min_h: u32,
    depth: usize,
    out: &mut Vec<PanelRect>,
) {
    let tight = tighten_to_foreground(region, fg, w, h);
    if tight.width < min_w || tight.height < min_h {
        return;
    }
    if depth >= 5 || out.len() >= 16 {
        out.push(tight);
        return;
    }

    let h_cut = find_best_gutter_cut(tight, fg, grad, w, true, min_h);
    let v_cut = find_best_gutter_cut(tight, fg, grad, w, false, min_w);

    let chosen = match (h_cut, v_cut) {
        (Some(hc), Some(vc)) => {
            if hc.score >= vc.score {
                Some((true, hc))
            } else {
                Some((false, vc))
            }
        }
        (Some(hc), None) => Some((true, hc)),
        (None, Some(vc)) => Some((false, vc)),
        (None, None) => None,
    };

    if let Some((is_horizontal, cut)) = chosen {
        let (a, b) = if is_horizontal {
            let a = PanelRect {
                x: tight.x,
                y: tight.y,
                width: tight.width,
                height: cut.start.saturating_sub(tight.y),
            };
            let b = PanelRect {
                x: tight.x,
                y: cut.end,
                width: tight.width,
                height: tight.bottom().saturating_sub(cut.end),
            };
            (a, b)
        } else {
            let a = PanelRect {
                x: tight.x,
                y: tight.y,
                width: cut.start.saturating_sub(tight.x),
                height: tight.height,
            };
            let b = PanelRect {
                x: cut.end,
                y: tight.y,
                width: tight.right().saturating_sub(cut.end),
                height: tight.height,
            };
            (a, b)
        };
        recursive_xy_split(a, fg, grad, w, h, min_w, min_h, depth + 1, out);
        recursive_xy_split(b, fg, grad, w, h, min_w, min_h, depth + 1, out);
    } else {
        out.push(tight);
    }
}

#[derive(Clone, Copy)]
struct GutterCut {
    start: u32,
    end: u32,
    score: f64,
}

fn find_best_gutter_cut(
    region: PanelRect,
    fg: &[u8],
    grad: &[u16],
    w: usize,
    horizontal: bool,
    min_side: u32,
) -> Option<GutterCut> {
    let x0 = region.x as usize;
    let y0 = region.y as usize;
    let rw = region.width as usize;
    let rh = region.height as usize;
    let len = if horizontal { rh } else { rw };
    let cross = if horizontal { rw } else { rh };
    if len < (min_side as usize) * 2 + 2 || cross == 0 {
        return None;
    }

    let mut density = vec![0.0f64; len];
    for (i, slot) in density.iter_mut().enumerate() {
        let mut fg_hits = 0u32;
        let mut grad_sum = 0u32;
        if horizontal {
            let row = (y0 + i) * w;
            for dx in 0..rw {
                let idx = row + x0 + dx;
                fg_hits += fg[idx] as u32;
                grad_sum += grad[idx] as u32;
            }
        } else {
            let col = x0 + i;
            for dy in 0..rh {
                let idx = (y0 + dy) * w + col;
                fg_hits += fg[idx] as u32;
                grad_sum += grad[idx] as u32;
            }
        }
        let fg_ratio = fg_hits as f64 / cross as f64;
        let grad_norm = (grad_sum as f64 / cross as f64) / 255.0;
        *slot = fg_ratio.max(grad_norm * 0.8);
    }

    // Allow up to ~12% ink crossing the gutter (speech bubbles / bleeding action lines)
    let gutter_thresh = 0.12;
    let min_band = (len / 160).max(2);
    let margin = min_side as usize;
    let mut best: Option<GutterCut> = None;
    let mut i = margin;
    while i + margin < len {
        if density[i] <= gutter_thresh {
            let start = i;
            let mut sum = 0.0;
            while i + margin < len && density[i] <= gutter_thresh {
                sum += density[i];
                i += 1;
            }
            let band_len = i - start;
            if band_len >= min_band {
                let mean_d = sum / band_len as f64;
                let cleanliness = (gutter_thresh - mean_d).max(0.01);
                let score = (band_len as f64) * cleanliness * (if horizontal { 1.15 } else { 1.0 });
                let abs_start = (if horizontal { y0 } else { x0 } + start) as u32;
                let abs_end = (if horizontal { y0 } else { x0 } + i) as u32;
                if best.is_none_or(|b| score > b.score) {
                    best = Some(GutterCut {
                        start: abs_start,
                        end: abs_end,
                        score,
                    });
                }
            }
        } else {
            i += 1;
        }
    }
    best
}

fn tighten_to_foreground(region: PanelRect, fg: &[u8], w: usize, h: usize) -> PanelRect {
    let x0 = (region.x as usize).min(w);
    let y0 = (region.y as usize).min(h);
    let x1 = (region.right() as usize).min(w);
    let y1 = (region.bottom() as usize).min(h);
    let (mut min_x, mut max_x) = (x1, x0);
    let (mut min_y, mut max_y) = (y1, y0);
    let mut found = false;
    for y in y0..y1 {
        let row = y * w;
        for x in x0..x1 {
            if fg[row + x] != 0 {
                found = true;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    if !found {
        return PanelRect {
            x: region.x,
            y: region.y,
            width: 0,
            height: 0,
        };
    }
    PanelRect {
        x: min_x as u32,
        y: min_y as u32,
        width: (max_x - min_x + 1) as u32,
        height: (max_y - min_y + 1) as u32,
    }
}

fn suppress_and_merge(
    mut rects: Vec<PanelRect>,
    min_w: u32,
    min_h: u32,
    min_area: u64,
) -> Vec<PanelRect> {
    rects.retain(|r| r.width >= min_w && r.height >= min_h && r.area() >= min_area);
    // Drop boxes heavily contained inside another larger box
    rects.sort_by_key(|r| std::cmp::Reverse(r.area()));
    let mut kept: Vec<PanelRect> = Vec::new();
    'outer: for r in rects {
        for existing in &mut kept {
            let inter = r.intersection_area(*existing);
            if inter == 0 {
                continue;
            }
            let r_area = r.area().max(1);
            let e_area = existing.area().max(1);
            if inter * 100 >= r_area * 88 {
                continue 'outer;
            }
            let union_area = r_area + e_area - inter;
            if inter * 100 >= union_area * 65 {
                *existing = existing.union(r);
                continue 'outer;
            }
        }
        kept.push(r);
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    fn draw_panel(
        img: &mut RgbImage,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        border: Rgb<u8>,
        fill: Rgb<u8>,
    ) {
        for py in y..(y + h).min(img.height()) {
            for px in x..(x + w).min(img.width()) {
                let on_edge = px < x + 4 || px + 4 >= x + w || py < y + 4 || py + 4 >= y + h;
                img.put_pixel(px, py, if on_edge { border } else { fill });
            }
        }
    }

    #[test]
    fn detects_four_panel_western_comic_in_ltr_order() {
        let mut img = RgbImage::from_pixel(800, 1200, Rgb([252, 252, 252]));
        let black = Rgb([15, 15, 15]);
        let art = Rgb([110, 130, 160]);
        draw_panel(&mut img, 40, 40, 340, 530, black, art);
        draw_panel(&mut img, 420, 40, 340, 530, black, art);
        draw_panel(&mut img, 40, 620, 340, 530, black, art);
        draw_panel(&mut img, 420, 620, 340, 530, black, art);

        let analysis = detect_panels_from_image(&DynamicImage::ImageRgb8(img), false);
        assert_eq!(analysis.backdrop_argb, 0xFFFF_FFFF);
        assert_eq!(analysis.panels.len(), 4);
        // LTR reading order: TL -> TR -> BL -> BR
        assert!(analysis.panels[0].rect.x < analysis.panels[1].rect.x);
        assert!(analysis.panels[0].rect.y < analysis.panels[2].rect.y);
        assert!(analysis.panels[2].rect.x < analysis.panels[3].rect.x);
        assert_eq!(
            analysis
                .panels
                .iter()
                .map(|p| p.ordinal)
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
    }

    #[test]
    fn detects_irregular_rtl_manga_layout_with_xy_tree_order() {
        let mut img = RgbImage::from_pixel(800, 1200, Rgb([250, 250, 250]));
        let ink = Rgb([20, 20, 20]);
        let tone = Rgb([130, 130, 130]);
        // Top full-width banner (panel 1)
        draw_panel(&mut img, 40, 40, 720, 320, ink, tone);
        // Right column stacked: top-right (panel 2), bottom-right (panel 3)
        draw_panel(&mut img, 430, 410, 330, 350, ink, tone);
        draw_panel(&mut img, 430, 810, 330, 340, ink, tone);
        // Left column tall panel (panel 4)
        draw_panel(&mut img, 40, 410, 340, 740, ink, tone);

        let analysis = detect_panels_from_image(&DynamicImage::ImageRgb8(img), true);
        assert_eq!(analysis.panels.len(), 4);
        // 1 = top banner, 2 = top-right, 3 = bottom-right, 4 = left tall
        assert!(analysis.panels[0].rect.width > 600);
        assert!(analysis.panels[1].rect.x > 350 && analysis.panels[1].rect.y < 600);
        assert!(analysis.panels[2].rect.x > 350 && analysis.panels[2].rect.y > 700);
        assert!(analysis.panels[3].rect.x < 100 && analysis.panels[3].rect.height > 600);
    }

    #[test]
    fn detects_dark_gutter_comic_and_dark_backdrop() {
        let mut img = RgbImage::from_pixel(800, 1000, Rgb([10, 10, 10]));
        let white = Rgb([240, 240, 240]);
        let art = Rgb([190, 160, 120]);
        draw_panel(&mut img, 50, 50, 700, 410, white, art);
        draw_panel(&mut img, 50, 520, 700, 410, white, art);

        let analysis = detect_panels_from_image(&DynamicImage::ImageRgb8(img), false);
        assert_eq!(analysis.backdrop_argb, 0xFF00_0000);
        assert_eq!(analysis.panels.len(), 2);
        assert!(analysis.panels[0].rect.y < analysis.panels[1].rect.y);
    }

    #[test]
    fn splits_borderless_panels_with_speech_bubble_bridge() {
        let mut img = RgbImage::from_pixel(800, 1000, Rgb([255, 255, 255]));
        let fill_a = Rgb([120, 120, 120]);
        let fill_b = Rgb([90, 100, 140]);
        // Two borderless panels separated by a white horizontal gutter
        for y in 60..460 {
            for x in 50..750 {
                img.put_pixel(x, y, fill_a);
            }
        }
        for y in 520..920 {
            for x in 50..750 {
                img.put_pixel(x, y, fill_b);
            }
        }
        // Small narrow speech-bubble tail bridging the gutter (~4% width)
        for y in 455..525 {
            for x in 385..410 {
                img.put_pixel(x, y, Rgb([30, 30, 30]));
            }
        }

        let analysis = detect_panels_from_image(&DynamicImage::ImageRgb8(img), false);
        assert_eq!(analysis.panels.len(), 2);
        assert!(analysis.panels[0].rect.y < analysis.panels[1].rect.y);
    }

    #[test]
    fn full_bleed_splash_returns_no_redundant_single_panel() {
        let img = RgbImage::from_fn(800, 1200, |x, y| {
            let r = (30 + (x * 160 / 800)) as u8;
            let g = (40 + (y * 140 / 1200)) as u8;
            let dx = x as i32 - 400;
            let dy = y as i32 - 600;
            let b = if dx * dx + dy * dy < 220 * 220 {
                180
            } else {
                90
            };
            Rgb([r, g, b])
        });
        let analysis = detect_panels_from_image(&DynamicImage::ImageRgb8(img), false);
        assert!(analysis.panels.is_empty());
    }

    #[test]
    fn detects_six_panel_noisy_scanned_manga_and_handles_tiny_images() {
        // Off-white paper scan tone with deterministic pseudo-noise + 6 RTL panels (3 rows x 2 cols)
        let mut img = RgbImage::from_fn(900, 1300, |x, y| {
            let n = (((x.wrapping_mul(31) ^ y.wrapping_mul(17)) & 7) as i16) - 3;
            let v = (242 + n).clamp(0, 255) as u8;
            Rgb([v, v, v.saturating_sub(4)])
        });
        let ink = Rgb([20, 20, 22]);
        let tone = Rgb([175, 172, 168]);
        let boxes = [
            (470, 50, 380, 360),  // 1: top-right
            (50, 50, 380, 360),   // 2: top-left
            (470, 460, 380, 360), // 3: mid-right
            (50, 460, 380, 360),  // 4: mid-left
            (470, 870, 380, 360), // 5: bot-right
            (50, 870, 380, 360),  // 6: bot-left
        ];
        for &(x, y, w, h) in &boxes {
            draw_panel(&mut img, x, y, w, h, ink, tone);
        }
        // Round-trip through JPEG to simulate real comic scan artifacts
        let jpg = crate::engine::images::encode_opaque_jpeg_rgb(&img, 80).unwrap();
        let analysis = detect_panels_from_bytes(&jpg, true).expect("decoded JPEG");
        assert_eq!(analysis.panels.len(), 6);
        // Verify RTL reading order: top-right -> top-left -> mid-right -> mid-left -> bot-right -> bot-left
        assert!(analysis.panels[0].rect.x > analysis.panels[1].rect.x);
        assert!(analysis.panels[1].rect.y < analysis.panels[2].rect.y);
        assert!(analysis.panels[2].rect.x > analysis.panels[3].rect.x);
        assert!(analysis.panels[3].rect.y < analysis.panels[4].rect.y);
        assert!(analysis.panels[4].rect.x > analysis.panels[5].rect.x);

        // Tiny image (<64px) and blank white page must never panic and must return empty panels
        let tiny = RgbImage::from_pixel(32, 32, Rgb([255, 255, 255]));
        assert!(
            detect_panels_from_image(&DynamicImage::ImageRgb8(tiny), false)
                .panels
                .is_empty()
        );
        let blank = RgbImage::from_pixel(600, 900, Rgb([255, 255, 255]));
        assert!(
            detect_panels_from_image(&DynamicImage::ImageRgb8(blank), true)
                .panels
                .is_empty()
        );
    }
}
