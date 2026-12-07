use image::{DynamicImage, GenericImageView as _, imageops::FilterType};
use std::cell::RefCell;

const MAX_WORKING_DIM: u32 = 640;

#[derive(Default)]
struct PanelScratch {
    blur_tmp: Vec<u8>,
    blurred: Vec<u8>,
    grad: Vec<u16>,
    fg: Vec<u8>,
    morph_tmp: Vec<u8>,
    morph_out: Vec<u8>,
    morph_prefix: Vec<u32>,
    morph_col_sum: Vec<u32>,
    exterior: Vec<u8>,
    visited: Vec<u8>,
    stack: Vec<u32>,
    sat_fg: Vec<u32>,
    sat_grad: Vec<u32>,
}

thread_local! {
    static PANEL_SCRATCH: RefCell<PanelScratch> = RefCell::new(PanelScratch::default());
    static PANEL_LUMA_CONV: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[inline]
fn fit_within_working_dim(w: u32, h: u32, max_dim: u32) -> (u32, u32) {
    if w.max(h) <= max_dim || w == 0 || h == 0 {
        return (w, h);
    }
    let ratio = (max_dim as f64 / w as f64).min(max_dim as f64 / h as f64);
    let nw = ((w as f64 * ratio).round() as u32).max(1);
    let nh = ((h as f64 * ratio).round() as u32).max(1);
    (nw, nh)
}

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

/// Detect comic/manga panels directly from a 1-channel 8-bit luma buffer (`width * height`),
/// skipping RGB conversion and downscaling 1-channel U8 directly with `pic-scale` SIMD Bilinear.
pub fn detect_panels_from_luma(
    luma: &[u8],
    width: u32,
    height: u32,
    rtl: bool,
) -> PagePanelAnalysis {
    if width == 0
        || height == 0
        || (width as usize).checked_mul(height as usize) != Some(luma.len())
    {
        return PagePanelAnalysis {
            page_width: width,
            page_height: height,
            panels: Vec::new(),
            backdrop_argb: 0xFF00_0000,
            backdrop_opacity_pct: 92,
        };
    }
    if width < 64 || height < 64 {
        let (backdrop_argb, backdrop_opacity_pct) =
            sample_backdrop_from_luma(luma, width as usize, height as usize);
        return PagePanelAnalysis {
            page_width: width,
            page_height: height,
            panels: Vec::new(),
            backdrop_argb,
            backdrop_opacity_pct,
        };
    }

    let fullres_rim = estimate_fullres_rim_luma(luma, width as usize, height as usize);
    if width.max(height) > MAX_WORKING_DIM {
        let (tw, th) = fit_within_working_dim(width, height, MAX_WORKING_DIM);
        let small = crate::engine::filters::resize_gray_slice_fast(
            luma,
            width,
            height,
            tw,
            th,
            pic_scale::ResamplingFunction::Bilinear,
        );
        detect_panels_on_working_luma(small.as_raw(), tw, th, width, height, rtl, fullres_rim)
    } else {
        detect_panels_on_working_luma(luma, width, height, width, height, rtl, fullres_rim)
    }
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

    // Convert to luma FIRST (zero-copy borrow for `ImageLuma8`) and downscale 1-channel U8 via
    // `pic-scale` SIMD Bilinear instead of resizing 3 RGB channels scalarly.
    match img {
        DynamicImage::ImageLuma8(g) => {
            let fullres_rim =
                estimate_fullres_rim_luma(g.as_raw(), page_w as usize, page_h as usize);
            if page_w.max(page_h) > MAX_WORKING_DIM {
                let (tw, th) = fit_within_working_dim(page_w, page_h, MAX_WORKING_DIM);
                let small = crate::engine::filters::resize_gray_fast(
                    g,
                    tw,
                    th,
                    pic_scale::ResamplingFunction::Bilinear,
                );
                detect_panels_on_working_luma(
                    small.as_raw(),
                    tw,
                    th,
                    page_w,
                    page_h,
                    rtl,
                    fullres_rim,
                )
            } else {
                detect_panels_on_working_luma(
                    g.as_raw(),
                    page_w,
                    page_h,
                    page_w,
                    page_h,
                    rtl,
                    fullres_rim,
                )
            }
        }
        DynamicImage::ImageRgb8(rgb) => PANEL_LUMA_CONV.with(|cell| {
            let mut luma = cell.borrow_mut();
            let n = (page_w as usize) * (page_h as usize);
            luma.resize(n, 0);
            for (dst, &[r, g, b]) in luma[..n].iter_mut().zip(rgb.as_raw().as_chunks::<3>().0) {
                *dst = ((77u16 * u16::from(r) + 150u16 * u16::from(g) + 29u16 * u16::from(b) + 128)
                    >> 8) as u8;
            }
            detect_panels_from_luma(&luma[..n], page_w, page_h, rtl)
        }),
        DynamicImage::ImageRgba8(rgba) => PANEL_LUMA_CONV.with(|cell| {
            let mut luma = cell.borrow_mut();
            let n = (page_w as usize) * (page_h as usize);
            luma.resize(n, 0);
            for (dst, &[r, g, b, _]) in luma[..n].iter_mut().zip(rgba.as_raw().as_chunks::<4>().0) {
                *dst = ((77u16 * u16::from(r) + 150u16 * u16::from(g) + 29u16 * u16::from(b) + 128)
                    >> 8) as u8;
            }
            detect_panels_from_luma(&luma[..n], page_w, page_h, rtl)
        }),
        _ => {
            let gray = img.to_luma8();
            let fullres_rim =
                estimate_fullres_rim_luma(gray.as_raw(), page_w as usize, page_h as usize);
            if page_w.max(page_h) > MAX_WORKING_DIM {
                let (tw, th) = fit_within_working_dim(page_w, page_h, MAX_WORKING_DIM);
                let small = crate::engine::filters::resize_gray_fast(
                    &gray,
                    tw,
                    th,
                    pic_scale::ResamplingFunction::Bilinear,
                );
                detect_panels_on_working_luma(
                    small.as_raw(),
                    tw,
                    th,
                    page_w,
                    page_h,
                    rtl,
                    fullres_rim,
                )
            } else {
                detect_panels_on_working_luma(
                    gray.as_raw(),
                    page_w,
                    page_h,
                    page_w,
                    page_h,
                    rtl,
                    fullres_rim,
                )
            }
        }
    }
}

fn detect_panels_on_working_luma(
    luma: &[u8],
    work_w: u32,
    work_h: u32,
    page_w: u32,
    page_h: u32,
    rtl: bool,
    fullres_rim: Option<(u8, f32, u8)>,
) -> PagePanelAnalysis {
    let (w, h) = (work_w as usize, work_h as usize);
    let n = w * h;
    let (backdrop_argb, backdrop_opacity_pct) = sample_backdrop_from_luma(luma, w, h);

    // 1. Estimate gutter luminance, perimeter uniformity & inlier noise (preferring the unblended
    //    full-resolution 1px outer rim when strongly uniform, falling back to the working 2% ring).
    let (bg_luma, border_uniformity, border_inlier_dev) =
        fullres_rim.unwrap_or_else(|| estimate_border_luma(luma, w, h));
    let has_uniform_gutter = if bg_luma >= 195 || bg_luma <= 45 {
        border_uniformity >= 0.50
    } else {
        border_uniformity >= 0.85
    };
    let diff_thresh = (border_inlier_dev as u16 * 2 + 8).clamp(10, 24);
    let gutter_deadband = (diff_thresh / 2).max(5);

    let split_results = PANEL_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let PanelScratch {
            blur_tmp,
            blurred,
            grad,
            fg,
            morph_tmp,
            morph_out,
            morph_prefix,
            morph_col_sum,
            exterior,
            visited,
            stack,
            sat_fg,
            sat_grad,
        } = &mut *scratch;

        // 2. Separable 3-tap Gaussian blur [1, 2, 1] / 4 (preserves crisp 8px-16px gutters)
        gaussian_blur_3_into(luma, w, h, blur_tmp, blurred);

        // 3. 3x3 Sobel gradient magnitude |Gx| + |Gy|
        let grad_thresh = sobel_magnitude_and_threshold_into(&blurred[..n], w, h, grad);

        // 4. Dual foreground mask: when a uniform gutter exists, gate Sobel halo out of pure
        //    gutter pixels (`diff < gutter_deadband`) so tight gutters never bloat shut.
        //    For light paper gutters (`bg_luma >= 195`), pixels brighter than an aged/yellowed
        //    outer margin (e.g. crisp white inner gutters on a cream-margined scan) are still
        //    background paper, not dark ink; symmetrically for dark gutters (`bg_luma <= 45`).
        fg.resize(n, 0);
        let fg_slice = &mut fg[..n];
        let grad_slice = &grad[..n];
        if !has_uniform_gutter {
            for (dst, &g) in fg_slice.iter_mut().zip(grad_slice.iter()) {
                *dst = u8::from(g >= grad_thresh);
            }
        } else if bg_luma >= 195 {
            let dt = diff_thresh.min(255) as u8;
            let gd = gutter_deadband.min(255) as u8;
            for ((dst, &px), &g) in fg_slice
                .iter_mut()
                .zip(luma[..n].iter())
                .zip(grad_slice.iter())
            {
                let diff = bg_luma.saturating_sub(px);
                *dst = u8::from(diff >= dt || (g >= grad_thresh && diff >= gd));
            }
        } else if bg_luma <= 45 {
            let dt = diff_thresh.min(255) as u8;
            let gd = gutter_deadband.min(255) as u8;
            for ((dst, &px), &g) in fg_slice
                .iter_mut()
                .zip(luma[..n].iter())
                .zip(grad_slice.iter())
            {
                let diff = px.saturating_sub(bg_luma);
                *dst = u8::from(diff >= dt || (g >= grad_thresh && diff >= gd));
            }
        } else {
            let dt = diff_thresh.min(255) as u8;
            let gd = gutter_deadband.min(255) as u8;
            for ((dst, &px), &g) in fg_slice
                .iter_mut()
                .zip(luma[..n].iter())
                .zip(grad_slice.iter())
            {
                let diff = px.abs_diff(bg_luma);
                *dst = u8::from(diff >= dt || (g >= grad_thresh && diff >= gd));
            }
        }

        // 5. O(W*H) separable morphological close (dilate -> erode) with a tight radius that
        //    seals hairline border breaks without bridging narrow 8px-16px panel gutters.
        let close_radius = if has_uniform_gutter { 1 } else { 2 };
        morph_close_into(
            fg_slice,
            w,
            h,
            close_radius,
            morph_tmp,
            morph_out,
            morph_prefix,
            morph_col_sum,
        );

        // 6. Exterior flood fill from canvas boundary to fill interior holes cleanly (flat u32 stack)
        fill_interior_holes_into(&morph_out[..n], w, h, exterior, stack);

        // 7. Connected components extraction (flat u32 stack)
        let raw_boxes = extract_connected_boxes_into(&exterior[..n], w, h, visited, stack);

        // 8. Filter noise blobs and apply recursive XY gutter projection to oversized or bridged blobs
        let page_area = n as u64;
        let min_w = ((w as f64) * 0.13).round().max(16.0) as u32;
        let min_h = ((h as f64) * 0.075).round().max(14.0) as u32;
        let min_area = (page_area as f64 * 0.022).round() as u64;
        let max_panels = if page_w > page_h { 14 } else { 12 };

        // Build 2D Summed-Area Tables (Integral Images) once per page for O(1) density,
        // sanity filtering, gutter-cut projections, and foreground tightening.
        let sat_w = build_sat_tables(fg_slice, grad_slice, w, h, sat_fg, sat_grad);

        let split_ctx = SplitContext {
            blurred: &blurred[..n],
            fg: fg_slice,
            grad: grad_slice,
            grad_thresh,
            sat_fg,
            sat_grad,
            sat_w,
            w,
            h,
            min_w,
            min_h,
            min_area,
            max_panels,
        };

        let min_fill_pct: u64 = if has_uniform_gutter { 30 } else { 65 };
        let mut candidates: Vec<PanelRect> = raw_boxes
            .into_iter()
            .filter_map(|(b, px_count)| {
                if is_sane_panel(b, &split_ctx) && px_count * 100 >= b.area().max(1) * min_fill_pct
                {
                    Some(b)
                } else {
                    None
                }
            })
            .collect();

        let whole = PanelRect {
            x: 0,
            y: 0,
            width: w as u32,
            height: h as u32,
        };

        let needs_split = has_uniform_gutter
            && (candidates.len() <= 1
                || candidates.iter().any(|r| r.area() * 100 > page_area * 24));

        let mut split_results: Vec<PanelRect> = Vec::new();
        if needs_split {
            if candidates.len() <= 1 {
                // Fallback / borderless manga / outer-frame-wrapped pass on whole page or single box
                let seed = candidates.first().copied().unwrap_or(whole);
                recursive_xy_split(seed, &split_ctx, 0, true, &mut split_results);
            } else {
                for rect in candidates.drain(..) {
                    if rect.area() * 100 > page_area * 52 {
                        let mut sub = Vec::new();
                        recursive_xy_split(rect, &split_ctx, 0, true, &mut sub);
                        if sub.len() > 1 {
                            split_results.extend(sub);
                        } else {
                            split_results.push(rect);
                        }
                    } else if rect.area() * 100 > page_area * 24 {
                        // Only split medium-sized components on open-wall gutters (bridged bubbles
                        // or tails); unbroken single framed panels are never touched.
                        let mut sub = Vec::new();
                        recursive_xy_split(rect, &split_ctx, 0, false, &mut sub);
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
        } else {
            split_results = candidates;
        }

        // 9. Suppress contained boxes, reject degenerate slivers & merge high-overlap duplicates
        suppress_and_merge(split_results, &split_ctx)
    });

    let mut cleaned = split_results;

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

    // 11. Scale back to original page resolution with tight framing padding clamped to the
    //     midpoint of every neighbor gutter so adjacent panel borders never bleed into zoom.
    let sx = page_w as f64 / w as f64;
    let sy = page_h as f64 / h as f64;
    let pad_x = ((page_w as f64) * 0.0025).round().min(4.0) as u32;
    let pad_y = ((page_h as f64) * 0.0025).round().min(4.0) as u32;
    let scaled_rects: Vec<PanelRect> = cleaned
        .drain(..)
        .map(|r| {
            let x0 = ((r.x as f64) * sx).floor() as u32;
            let y0 = ((r.y as f64) * sy).floor() as u32;
            let x1 = (((r.right() as f64) * sx).ceil() as u32).min(page_w);
            let y1 = (((r.bottom() as f64) * sy).ceil() as u32).min(page_h);
            PanelRect {
                x: x0,
                y: y0,
                width: x1.saturating_sub(x0).max(1),
                height: y1.saturating_sub(y0).max(1),
            }
        })
        .collect();

    let mut full_rects: Vec<PanelRect> = scaled_rects
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            let mut px0 = r.x.saturating_sub(pad_x);
            let mut py0 = r.y.saturating_sub(pad_y);
            let mut px1 = r.right().saturating_add(pad_x).min(page_w);
            let mut py1 = r.bottom().saturating_add(pad_y).min(page_h);

            for (j, other) in scaled_rects.iter().enumerate() {
                if idx == j {
                    continue;
                }
                if r.y < other.bottom() && other.y < r.bottom() {
                    if other.right() <= r.x {
                        let mid_x = (other.right() + r.x).div_ceil(2);
                        px0 = px0.max(mid_x);
                    } else if r.right() <= other.x {
                        let mid_x = (r.right() + other.x) / 2;
                        px1 = px1.min(mid_x);
                    }
                }
                if r.x < other.right() && other.x < r.right() {
                    if other.bottom() <= r.y {
                        let mid_y = (other.bottom() + r.y).div_ceil(2);
                        py0 = py0.max(mid_y);
                    } else if r.bottom() <= other.y {
                        let mid_y = (r.bottom() + other.y) / 2;
                        py1 = py1.min(mid_y);
                    }
                }
            }

            px0 = px0.min(r.x);
            py0 = py0.min(r.y);
            px1 = px1.max(r.right());
            py1 = py1.max(r.bottom());

            PanelRect {
                x: px0,
                y: py0,
                width: px1.saturating_sub(px0).max(1),
                height: py1.saturating_sub(py0).max(1),
            }
        })
        .collect();

    // Cap panel count for sane Guided View UX (12 portrait, 14 landscape spread)
    let max_panels = if page_w > page_h { 14 } else { 12 };
    if full_rects.len() > max_panels {
        full_rects.sort_by_key(|r| std::cmp::Reverse(r.area()));
        full_rects.truncate(max_panels);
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

    let h_part = try_horizontal_partition(rects);
    let v_part = try_vertical_partition(rects);

    // Prefer vertical column split first when a clear, full-height vertical gutter separates
    // multi-panel columns and is significantly wider than the horizontal row gutters (e.g.,
    // 2-column 4-koma manga strips or 2-page facing spreads with a wide spine gutter).
    let prefer_vertical = match (&h_part, &v_part) {
        (Some((h_gap, _, _)), Some((v_gap, left, right))) => {
            *h_gap > 0
                && *v_gap > *h_gap + 12
                && (*v_gap) * 100 >= (*h_gap) * 150
                && left.len() >= 2
                && right.len() >= 2
        }
        _ => false,
    };

    if !prefer_vertical && let Some((_, upper, lower)) = h_part {
        let mut out = xy_tree_order(&upper, rtl, depth + 1);
        out.extend(xy_tree_order(&lower, rtl, depth + 1));
        return out;
    }

    if let Some((_, left, right)) = v_part {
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

fn try_horizontal_partition(rects: &[PanelRect]) -> Option<(i64, Vec<PanelRect>, Vec<PanelRect>)> {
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

    let (gap, idx) = best_cut?;
    Some((gap, by_top[..idx].to_vec(), by_top[idx..].to_vec()))
}

fn try_vertical_partition(rects: &[PanelRect]) -> Option<(i64, Vec<PanelRect>, Vec<PanelRect>)> {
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

    let (gap, idx) = best_cut?;
    Some((gap, by_left[..idx].to_vec(), by_left[idx..].to_vec()))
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

fn histogram_inlier_p90_dev(hist: &[u32; 256], median: u8) -> u8 {
    let lo = median.saturating_sub(35) as usize;
    let hi = median.saturating_add(35) as usize;
    let inlier_total: u32 = hist[lo..=hi].iter().sum();
    if inlier_total == 0 {
        return 8;
    }
    let target = (inlier_total as u64 * 90) / 100;
    let mut acc = hist[median as usize] as u64;
    if acc >= target {
        return 0;
    }
    for d in 1u8..=35 {
        if let Some(below) = median.checked_sub(d) {
            acc += hist[below as usize] as u64;
        }
        if let Some(above) = median.checked_add(d) {
            acc += hist[above as usize] as u64;
        }
        if acc >= target {
            return d;
        }
    }
    35
}

/// Sample the outermost 1px perimeter rim at FULL resolution (before Bilinear downscaling can
/// blend a 2px margin-cropped gutter with an adjacent panel border!). Returns `Some((bg_luma,
/// uniformity, inlier_dev))` when the rim is strongly uniform and not trapped on an outer black
/// frame surrounding a bright-paper page.
fn estimate_fullres_rim_luma(luma: &[u8], w: usize, h: usize) -> Option<(u8, f32, u8)> {
    if w < 16 || h < 16 {
        return None;
    }
    let mut rim_hist = [0u32; 256];
    let mut rim_total = 0u32;
    let last_row = (h - 1) * w;
    for x in 0..w {
        rim_hist[luma[x] as usize] += 1;
        rim_hist[luma[last_row + x] as usize] += 1;
        rim_total += 2;
    }
    for y in 1..h - 1 {
        let row = y * w;
        rim_hist[luma[row] as usize] += 1;
        rim_hist[luma[row + w - 1] as usize] += 1;
        rim_total += 2;
    }
    let rim_med = histogram_percentile(&rim_hist, rim_total, 50);
    let lo = rim_med.saturating_sub(18) as usize;
    let hi = rim_med.saturating_add(18) as usize;
    let rim_uni = rim_hist[lo..=hi].iter().sum::<u32>() as f32 / rim_total.max(1) as f32;
    let strong_rim = ((rim_med >= 190 || rim_med <= 45) && rim_uni >= 0.78) || rim_uni >= 0.90;
    if !strong_rim {
        return None;
    }
    // Guard against a margin-cropped white page whose black outer frame touches pixel 0: if the
    // 1px rim is dark while the 2%..5% inner band is predominantly bright paper, fall back to the
    // bimodal 2% working-resolution ring estimator.
    if rim_med <= 55 {
        let bx = (w / 50).max(2);
        let by = (h / 50).max(2);
        let bx2 = ((w * 5) / 100).max(bx + 2);
        let by2 = ((h * 5) / 100).max(by + 2);
        let step = ((w.max(h)) / 320).max(1);
        let mut inner_bright = 0u64;
        let mut inner_total = 0u64;
        let mut y = by;
        while y < h.saturating_sub(by) {
            let in_y = y < by2 || y >= h.saturating_sub(by2);
            let row = y * w;
            let mut x = bx;
            while x < w.saturating_sub(bx) {
                if in_y || x < bx2 || x >= w.saturating_sub(bx2) {
                    if luma[row + x] >= 200 {
                        inner_bright += 1;
                    }
                    inner_total += 1;
                }
                x += step;
            }
            y += step;
        }
        if inner_total > 0 && inner_bright * 100 >= inner_total * 55 {
            return None;
        }
    }
    let inlier_dev = histogram_inlier_p90_dev(&rim_hist, rim_med);
    Some((rim_med, rim_uni, inlier_dev))
}

fn estimate_border_luma(luma: &[u8], w: usize, h: usize) -> (u8, f32, u8) {
    // Sample the outer 2% perimeter ring for noisy/uneven scanned borders or dark outer frames.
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

    // Guard against margin-cropped white pages that have a thick black outer page frame sitting
    // right at the canvas edge: the outer 2% ring becomes bimodal (dark frame + bright paper).
    // If median landed dark while >= 25% of the outer ring is bright paper, check the inner 2%..5%
    // perimeter band; if that inner band is predominantly bright, use the bright gutter tone.
    if median <= 55 && total > 0 {
        let bright_outer: u32 = hist[200..=255].iter().sum();
        if (bright_outer as u64) * 100 >= (total as u64) * 25 {
            let bx2 = ((w * 5) / 100).max(bx + 2);
            let by2 = ((h * 5) / 100).max(by + 2);
            let mut inner_hist = [0u32; 256];
            let mut inner_total = 0u32;
            for y in by..h.saturating_sub(by) {
                let in_y = y < by2 || y >= h.saturating_sub(by2);
                let row = y * w;
                for x in bx..w.saturating_sub(bx) {
                    if in_y || x < bx2 || x >= w.saturating_sub(bx2) {
                        inner_hist[luma[row + x] as usize] += 1;
                        inner_total += 1;
                    }
                }
            }
            if inner_total > 0 {
                let bright_inner: u32 = inner_hist[200..=255].iter().sum();
                if (bright_inner as u64) * 100 >= (inner_total as u64) * 55 {
                    let inner_med = histogram_percentile(&inner_hist, inner_total, 50);
                    let lo = inner_med.saturating_sub(18) as usize;
                    let hi = inner_med.saturating_add(18) as usize;
                    let uniform: u32 = inner_hist[lo..=hi].iter().sum();
                    let inlier_dev = histogram_inlier_p90_dev(&inner_hist, inner_med);
                    return (
                        inner_med,
                        uniform as f32 / inner_total.max(1) as f32,
                        inlier_dev,
                    );
                }
            }
        }
    }

    let lo = median.saturating_sub(18) as usize;
    let hi = median.saturating_add(18) as usize;
    let uniform: u32 = hist[lo..=hi].iter().sum();
    let inlier_dev = histogram_inlier_p90_dev(&hist, median);
    (median, uniform as f32 / total.max(1) as f32, inlier_dev)
}

fn gaussian_blur_3_into(src: &[u8], w: usize, h: usize, tmp: &mut Vec<u8>, dst: &mut Vec<u8>) {
    let n = w * h;
    tmp.resize(n, 0);
    dst.resize(n, 0);
    if w == 0 || h == 0 {
        return;
    }
    for y in 0..h {
        let srow = &src[y * w..(y + 1) * w];
        let drow = &mut tmp[y * w..(y + 1) * w];
        if w >= 3 {
            drow[0] = ((3u16 * u16::from(srow[0]) + u16::from(srow[1]) + 2) >> 2) as u8;
            for (((d, &l), &c), &r) in drow[1..w - 1]
                .iter_mut()
                .zip(srow[..w - 2].iter())
                .zip(srow[1..w - 1].iter())
                .zip(srow[2..w].iter())
            {
                *d = ((u16::from(l) + 2 * u16::from(c) + u16::from(r) + 2) >> 2) as u8;
            }
            drow[w - 1] = ((u16::from(srow[w - 2]) + 3u16 * u16::from(srow[w - 1]) + 2) >> 2) as u8;
        } else {
            drow.copy_from_slice(srow);
        }
    }
    for y in 0..h {
        let r_m1 = &tmp[y.saturating_sub(1) * w..(y.saturating_sub(1) + 1) * w];
        let r_0 = &tmp[y * w..(y + 1) * w];
        let r_p1 = &tmp[(y + 1).min(h - 1) * w..((y + 1).min(h - 1) + 1) * w];
        let drow = &mut dst[y * w..(y + 1) * w];
        for (((d, &a), &b), &c) in drow
            .iter_mut()
            .zip(r_m1.iter())
            .zip(r_0.iter())
            .zip(r_p1.iter())
        {
            *d = ((u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) >> 2) as u8;
        }
    }
}

fn sobel_magnitude_and_threshold_into(src: &[u8], w: usize, h: usize, grad: &mut Vec<u16>) -> u16 {
    let n = w * h;
    grad.resize(n, 0);
    if w <= 2 || h <= 2 {
        grad[..n].fill(0);
        return 36;
    }
    // Zero border pixels because `grad` is reused across pages via thread-local scratch.
    grad[..w].fill(0);
    grad[(h - 1) * w..n].fill(0);

    // Pass 1: pure branchless `i16` row-slice Sobel (auto-vectorizes to 8-wide NEON/AVX2).
    for y in 1..h - 1 {
        let r0 = &src[(y - 1) * w..y * w];
        let r1 = &src[y * w..(y + 1) * w];
        let r2 = &src[(y + 1) * w..(y + 2) * w];
        let grow = &mut grad[y * w..(y + 1) * w];
        grow[0] = 0;
        grow[w - 1] = 0;
        let inner = w - 2;
        let g_mid = &mut grow[1..1 + inner];
        for x in 0..inner {
            let tl = i16::from(r0[x]);
            let tc = i16::from(r0[x + 1]);
            let tr = i16::from(r0[x + 2]);
            let ml = i16::from(r1[x]);
            let mr = i16::from(r1[x + 2]);
            let bl = i16::from(r2[x]);
            let bc = i16::from(r2[x + 1]);
            let br = i16::from(r2[x + 2]);
            let gx = -tl + tr - 2 * ml + 2 * mr - bl + br;
            let gy = -tl - 2 * tc - tr + bl + 2 * bc + br;
            g_mid[x] = (gx.unsigned_abs() + gy.unsigned_abs()).min(1020);
        }
    }

    // Pass 2: 4-way unrolled histogram (breaks store-to-load forwarding stalls on flat regions).
    let mut h0 = [0u32; 256];
    let mut h1 = [0u32; 256];
    let mut h2 = [0u32; 256];
    let mut h3 = [0u32; 256];
    for y in 1..h - 1 {
        let g_mid = &grad[y * w + 1..(y + 1) * w - 1];
        let (quads, tail) = g_mid.as_chunks::<4>();
        for &[m0, m1, m2, m3] in quads {
            h0[(m0 >> 2) as usize] += 1;
            h1[(m1 >> 2) as usize] += 1;
            h2[(m2 >> 2) as usize] += 1;
            h3[(m3 >> 2) as usize] += 1;
        }
        for &m in tail {
            h0[(m >> 2) as usize] += 1;
        }
    }
    let mut hist = [0u32; 256];
    for i in 0..256 {
        hist[i] = h0[i] + h1[i] + h2[i] + h3[i];
    }
    let count = ((w - 2) * (h - 2)) as u32;
    let p80 = (histogram_percentile(&hist, count, 80) as u16) << 2;
    p80.clamp(36, 140)
}

/// SIMD-friendly bitwise separable morphological pass for binary `{0, 1}` masks with radius 1 or 2.
fn morph_horiz_binary_r1_r2(
    mask: &[u8],
    tmp: &mut [u8],
    w: usize,
    h: usize,
    radius: usize,
    dilate: bool,
) {
    if radius == 1 && w >= 3 {
        if dilate {
            for y in 0..h {
                let s = &mask[y * w..(y + 1) * w];
                let t = &mut tmp[y * w..(y + 1) * w];
                t[0] = s[0] | s[1];
                for x in 1..w - 1 {
                    t[x] = s[x - 1] | s[x] | s[x + 1];
                }
                t[w - 1] = s[w - 2] | s[w - 1];
            }
        } else {
            for y in 0..h {
                let s = &mask[y * w..(y + 1) * w];
                let t = &mut tmp[y * w..(y + 1) * w];
                t[0] = s[0] & s[1];
                for x in 1..w - 1 {
                    t[x] = s[x - 1] & s[x] & s[x + 1];
                }
                t[w - 1] = s[w - 2] & s[w - 1];
            }
        }
    } else if radius == 2 && w >= 5 {
        if dilate {
            for y in 0..h {
                let s = &mask[y * w..(y + 1) * w];
                let t = &mut tmp[y * w..(y + 1) * w];
                t[0] = s[0] | s[1] | s[2];
                t[1] = s[0] | s[1] | s[2] | s[3];
                for x in 2..w - 2 {
                    t[x] = s[x - 2] | s[x - 1] | s[x] | s[x + 1] | s[x + 2];
                }
                t[w - 2] = s[w - 4] | s[w - 3] | s[w - 2] | s[w - 1];
                t[w - 1] = s[w - 3] | s[w - 2] | s[w - 1];
            }
        } else {
            for y in 0..h {
                let s = &mask[y * w..(y + 1) * w];
                let t = &mut tmp[y * w..(y + 1) * w];
                t[0] = s[0] & s[1] & s[2];
                t[1] = s[0] & s[1] & s[2] & s[3];
                for x in 2..w - 2 {
                    t[x] = s[x - 2] & s[x - 1] & s[x] & s[x + 1] & s[x + 2];
                }
                t[w - 2] = s[w - 4] & s[w - 3] & s[w - 2] & s[w - 1];
                t[w - 1] = s[w - 3] & s[w - 2] & s[w - 1];
            }
        }
    }
}

fn morph_vert_binary_r1_r2(
    tmp: &[u8],
    out: &mut [u8],
    w: usize,
    h: usize,
    radius: usize,
    dilate: bool,
) {
    if radius == 1 && h >= 3 {
        if dilate {
            for x in 0..w {
                out[x] = tmp[x] | tmp[w + x];
            }
            for y in 1..h - 1 {
                let r0 = &tmp[(y - 1) * w..y * w];
                let r1 = &tmp[y * w..(y + 1) * w];
                let r2 = &tmp[(y + 1) * w..(y + 2) * w];
                let dst = &mut out[y * w..(y + 1) * w];
                for x in 0..w {
                    dst[x] = r0[x] | r1[x] | r2[x];
                }
            }
            let r0 = &tmp[(h - 2) * w..(h - 1) * w];
            let r1 = &tmp[(h - 1) * w..h * w];
            let dst = &mut out[(h - 1) * w..h * w];
            for x in 0..w {
                dst[x] = r0[x] | r1[x];
            }
        } else {
            for x in 0..w {
                out[x] = tmp[x] & tmp[w + x];
            }
            for y in 1..h - 1 {
                let r0 = &tmp[(y - 1) * w..y * w];
                let r1 = &tmp[y * w..(y + 1) * w];
                let r2 = &tmp[(y + 1) * w..(y + 2) * w];
                let dst = &mut out[y * w..(y + 1) * w];
                for x in 0..w {
                    dst[x] = r0[x] & r1[x] & r2[x];
                }
            }
            let r0 = &tmp[(h - 2) * w..(h - 1) * w];
            let r1 = &tmp[(h - 1) * w..h * w];
            let dst = &mut out[(h - 1) * w..h * w];
            for x in 0..w {
                dst[x] = r0[x] & r1[x];
            }
        }
    } else if radius == 2 && h >= 5 {
        if dilate {
            for y in 0..h {
                let dst = &mut out[y * w..(y + 1) * w];
                if y == 0 {
                    let (r0, r1, r2) = (&tmp[..w], &tmp[w..2 * w], &tmp[2 * w..3 * w]);
                    for x in 0..w {
                        dst[x] = r0[x] | r1[x] | r2[x];
                    }
                } else if y == 1 {
                    let (r0, r1, r2, r3) = (
                        &tmp[..w],
                        &tmp[w..2 * w],
                        &tmp[2 * w..3 * w],
                        &tmp[3 * w..4 * w],
                    );
                    for x in 0..w {
                        dst[x] = r0[x] | r1[x] | r2[x] | r3[x];
                    }
                } else if y == h - 2 {
                    let (r0, r1, r2, r3) = (
                        &tmp[(h - 4) * w..(h - 3) * w],
                        &tmp[(h - 3) * w..(h - 2) * w],
                        &tmp[(h - 2) * w..(h - 1) * w],
                        &tmp[(h - 1) * w..h * w],
                    );
                    for x in 0..w {
                        dst[x] = r0[x] | r1[x] | r2[x] | r3[x];
                    }
                } else if y == h - 1 {
                    let (r0, r1, r2) = (
                        &tmp[(h - 3) * w..(h - 2) * w],
                        &tmp[(h - 2) * w..(h - 1) * w],
                        &tmp[(h - 1) * w..h * w],
                    );
                    for x in 0..w {
                        dst[x] = r0[x] | r1[x] | r2[x];
                    }
                } else {
                    let r0 = &tmp[(y - 2) * w..(y - 1) * w];
                    let r1 = &tmp[(y - 1) * w..y * w];
                    let r2 = &tmp[y * w..(y + 1) * w];
                    let r3 = &tmp[(y + 1) * w..(y + 2) * w];
                    let r4 = &tmp[(y + 2) * w..(y + 3) * w];
                    for x in 0..w {
                        dst[x] = r0[x] | r1[x] | r2[x] | r3[x] | r4[x];
                    }
                }
            }
        } else {
            for y in 0..h {
                let dst = &mut out[y * w..(y + 1) * w];
                if y == 0 {
                    let (r0, r1, r2) = (&tmp[..w], &tmp[w..2 * w], &tmp[2 * w..3 * w]);
                    for x in 0..w {
                        dst[x] = r0[x] & r1[x] & r2[x];
                    }
                } else if y == 1 {
                    let (r0, r1, r2, r3) = (
                        &tmp[..w],
                        &tmp[w..2 * w],
                        &tmp[2 * w..3 * w],
                        &tmp[3 * w..4 * w],
                    );
                    for x in 0..w {
                        dst[x] = r0[x] & r1[x] & r2[x] & r3[x];
                    }
                } else if y == h - 2 {
                    let (r0, r1, r2, r3) = (
                        &tmp[(h - 4) * w..(h - 3) * w],
                        &tmp[(h - 3) * w..(h - 2) * w],
                        &tmp[(h - 2) * w..(h - 1) * w],
                        &tmp[(h - 1) * w..h * w],
                    );
                    for x in 0..w {
                        dst[x] = r0[x] & r1[x] & r2[x] & r3[x];
                    }
                } else if y == h - 1 {
                    let (r0, r1, r2) = (
                        &tmp[(h - 3) * w..(h - 2) * w],
                        &tmp[(h - 2) * w..(h - 1) * w],
                        &tmp[(h - 1) * w..h * w],
                    );
                    for x in 0..w {
                        dst[x] = r0[x] & r1[x] & r2[x];
                    }
                } else {
                    let r0 = &tmp[(y - 2) * w..(y - 1) * w];
                    let r1 = &tmp[(y - 1) * w..y * w];
                    let r2 = &tmp[y * w..(y + 1) * w];
                    let r3 = &tmp[(y + 1) * w..(y + 2) * w];
                    let r4 = &tmp[(y + 2) * w..(y + 3) * w];
                    for x in 0..w {
                        dst[x] = r0[x] & r1[x] & r2[x] & r3[x] & r4[x];
                    }
                }
            }
        }
    }
}

/// O(W*H) separable morphological close = dilate(radius) followed by erode(radius),
/// using only 2 ping-pong image buffers (`tmp` and `out`, with pass 2 writing directly back into
/// `out` / dilated) in cache-friendly row-major order.
#[allow(clippy::too_many_arguments)]
fn morph_close_into(
    mask: &[u8],
    w: usize,
    h: usize,
    radius: usize,
    tmp: &mut Vec<u8>,
    out: &mut Vec<u8>,
    prefix: &mut Vec<u32>,
    col_sum: &mut Vec<u32>,
) {
    let n = w * h;
    tmp.resize(n, 0);
    out.resize(n, 0);

    if (radius == 1 && w >= 3 && h >= 3) || (radius == 2 && w >= 5 && h >= 5) {
        morph_horiz_binary_r1_r2(mask, &mut tmp[..n], w, h, radius, true);
        morph_vert_binary_r1_r2(&tmp[..n], &mut out[..n], w, h, radius, true);
        morph_horiz_binary_r1_r2(&out[..n], &mut tmp[..n], w, h, radius, false);
        morph_vert_binary_r1_r2(&tmp[..n], &mut out[..n], w, h, radius, false);
        return;
    }

    prefix.resize(w + 1, 0);
    col_sum.resize(w, 0);

    // Pass 1: Dilate (`mask` -> `tmp` -> `out`)
    morph_horiz_into(mask, &mut tmp[..n], &mut prefix[..=w], w, h, radius, true);
    morph_vert_into(
        &tmp[..n],
        &mut out[..n],
        &mut col_sum[..w],
        w,
        h,
        radius,
        true,
    );

    // Pass 2: Erode (`out` -> `tmp` -> `out`, writing directly back into `out` / dilated)
    morph_horiz_into(
        &out[..n],
        &mut tmp[..n],
        &mut prefix[..=w],
        w,
        h,
        radius,
        false,
    );
    morph_vert_into(
        &tmp[..n],
        &mut out[..n],
        &mut col_sum[..w],
        w,
        h,
        radius,
        false,
    );
}

fn morph_horiz_into(
    mask: &[u8],
    tmp: &mut [u8],
    prefix: &mut [u32],
    w: usize,
    h: usize,
    radius: usize,
    dilate: bool,
) {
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
}

fn morph_vert_into(
    tmp: &[u8],
    out: &mut [u8],
    col_sum: &mut [u32],
    w: usize,
    h: usize,
    radius: usize,
    dilate: bool,
) {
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

/// Scanline-span flood-fill of background pixels reachable from the canvas perimeter;
/// everything else is solid panel. Exact 4-connected reachability, 5–8× fewer stack pushes.
fn fill_interior_holes_into(
    mask: &[u8],
    w: usize,
    h: usize,
    exterior: &mut Vec<u8>,
    stack: &mut Vec<u32>,
) {
    let n = w * h;
    exterior.resize(n, 0);
    let ext = &mut exterior[..n];
    ext.fill(0);
    stack.clear();
    if w == 0 || h == 0 {
        return;
    }

    let last_y = h - 1;
    let last_x = w - 1;
    // Seed horizontal runs on top & bottom borders (1 push per contiguous run instead of per pixel)
    let border_rows = [0usize, last_y];
    let border_slice = if last_y == 0 {
        &border_rows[..1]
    } else {
        &border_rows[..]
    };
    for &by in border_slice {
        let row = by * w;
        let mut x = 0usize;
        while x < w {
            if mask[row + x] == 0 && ext[row + x] == 0 {
                stack.push(((by as u32) << 16) | (x as u32));
                while x < w && mask[row + x] == 0 {
                    x += 1;
                }
            } else {
                x += 1;
            }
        }
    }
    for y in 1..last_y {
        let left = y * w;
        if mask[left] == 0 {
            stack.push((y as u32) << 16);
        }
        let right = left + last_x;
        if mask[right] == 0 {
            stack.push(((y as u32) << 16) | (last_x as u32));
        }
    }

    while let Some(packed) = stack.pop() {
        let sx = (packed & 0xFFFF) as usize;
        let cy = (packed >> 16) as usize;
        let row = cy * w;
        if mask[row + sx] != 0 || ext[row + sx] != 0 {
            continue;
        }
        let mut xl = sx;
        while xl > 0 && mask[row + xl - 1] == 0 && ext[row + xl - 1] == 0 {
            xl -= 1;
        }
        let mut xr = sx;
        while xr + 1 < w && mask[row + xr + 1] == 0 && ext[row + xr + 1] == 0 {
            xr += 1;
        }
        ext[row + xl..=row + xr].fill(1);

        // Scan row above and row below for unvisited background spans
        for ny in [cy.checked_sub(1), (cy < last_y).then_some(cy + 1)]
            .into_iter()
            .flatten()
        {
            let nrow = ny * w;
            let ny_hi = (ny as u32) << 16;
            let mut in_span = false;
            for x in xl..=xr {
                let open = mask[nrow + x] == 0 && ext[nrow + x] == 0;
                if open {
                    if !in_span {
                        stack.push(ny_hi | (x as u32));
                        in_span = true;
                    }
                } else {
                    in_span = false;
                }
            }
        }
    }
    for e in ext {
        *e ^= 1;
    }
}

/// Exact 8-connected scanline-span connected components extraction (identical boxes, pixel counts,
/// and lexicographic discovery order to pixel-by-pixel DFS, with 50–100× fewer stack pushes).
fn extract_connected_boxes_into(
    mask: &[u8],
    w: usize,
    h: usize,
    visited: &mut Vec<u8>,
    stack: &mut Vec<u32>,
) -> Vec<(PanelRect, u64)> {
    let n = w * h;
    visited.resize(n, 0);
    let vis = &mut visited[..n];
    vis.fill(0);
    stack.clear();

    let mut boxes = Vec::new();
    if w == 0 || h == 0 {
        return boxes;
    }
    let last_x = w - 1;
    let last_y = h - 1;

    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let start = row + x;
            if mask[start] == 0 || vis[start] != 0 {
                continue;
            }
            stack.push(((y as u32) << 16) | (x as u32));
            let (mut min_x, mut max_x) = (x, x);
            let (mut min_y, mut max_y) = (y, y);
            let mut px_count = 0u64;
            while let Some(packed) = stack.pop() {
                let sx = (packed & 0xFFFF) as usize;
                let cy = (packed >> 16) as usize;
                let crow = cy * w;
                if mask[crow + sx] == 0 || vis[crow + sx] != 0 {
                    continue;
                }
                let mut xl = sx;
                while xl > 0 && mask[crow + xl - 1] != 0 && vis[crow + xl - 1] == 0 {
                    xl -= 1;
                }
                let mut xr = sx;
                while xr < last_x && mask[crow + xr + 1] != 0 && vis[crow + xr + 1] == 0 {
                    xr += 1;
                }
                vis[crow + xl..=crow + xr].fill(1);
                px_count += (xr - xl + 1) as u64;
                min_x = min_x.min(xl);
                max_x = max_x.max(xr);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);

                // 8-connectivity: check [xl-1 ..= xr+1] on row above and row below for unvisited runs.
                let n_xl = xl.saturating_sub(1);
                let n_xr = (xr + 1).min(last_x);
                for ny in [cy.checked_sub(1), (cy < last_y).then_some(cy + 1)]
                    .into_iter()
                    .flatten()
                {
                    let nrow = ny * w;
                    let ny_hi = (ny as u32) << 16;
                    let mut in_span = false;
                    for nx in n_xl..=n_xr {
                        let open = mask[nrow + nx] != 0 && vis[nrow + nx] == 0;
                        if open {
                            if !in_span {
                                stack.push(ny_hi | (nx as u32));
                                in_span = true;
                            }
                        } else {
                            in_span = false;
                        }
                    }
                }
            }
            boxes.push((
                PanelRect {
                    x: min_x as u32,
                    y: min_y as u32,
                    width: (max_x - min_x + 1) as u32,
                    height: (max_y - min_y + 1) as u32,
                },
                px_count,
            ));
        }
    }
    boxes
}

/// Build 2D Summed-Area Tables (Integral Images) `(w + 1) * (h + 1)` for `fg` and `grad` once per
/// page so gutter-cut projections and foreground tightening run in O(1) per row/column query.
fn build_sat_tables(
    fg: &[u8],
    grad: &[u16],
    w: usize,
    h: usize,
    sat_fg: &mut Vec<u32>,
    sat_grad: &mut Vec<u32>,
) -> usize {
    let sat_w = w + 1;
    let sat_len = sat_w * (h + 1);
    sat_fg.resize(sat_len, 0);
    sat_grad.resize(sat_len, 0);
    sat_fg[..sat_w].fill(0);
    sat_grad[..sat_w].fill(0);

    for y in 0..h {
        let fg_row = &fg[y * w..(y + 1) * w];
        let grad_row = &grad[y * w..(y + 1) * w];
        let (prev_fg_all, rest_fg) = sat_fg.split_at_mut((y + 1) * sat_w);
        let prev_fg = &prev_fg_all[y * sat_w + 1..(y + 1) * sat_w];
        let curr_fg = &mut rest_fg[..sat_w];
        curr_fg[0] = 0;

        let (prev_gr_all, rest_gr) = sat_grad.split_at_mut((y + 1) * sat_w);
        let prev_gr = &prev_gr_all[y * sat_w + 1..(y + 1) * sat_w];
        let curr_gr = &mut rest_gr[..sat_w];
        curr_gr[0] = 0;

        let mut row_fg = 0u32;
        let mut row_grad = 0u32;
        for ((((dst_f, &pf), &f), (dst_g, &pg)), &g) in curr_fg[1..sat_w]
            .iter_mut()
            .zip(prev_fg.iter())
            .zip(fg_row.iter())
            .zip(curr_gr[1..sat_w].iter_mut().zip(prev_gr.iter()))
            .zip(grad_row.iter())
        {
            row_fg += u32::from(f);
            row_grad += u32::from(g);
            *dst_f = pf + row_fg;
            *dst_g = pg + row_grad;
        }
    }
    sat_w
}

/// O(1) sum over `[x0..x1) × [y0..y1)` using 4 SAT lookups.
#[inline]
fn sat_rect_sum(sat: &[u32], sat_w: usize, x0: usize, y0: usize, x1: usize, y1: usize) -> u32 {
    let right = sat[y1 * sat_w + x1] - sat[y0 * sat_w + x1];
    let left = sat[y1 * sat_w + x0] - sat[y0 * sat_w + x0];
    right - left
}

struct SplitContext<'a> {
    blurred: &'a [u8],
    fg: &'a [u8],
    grad: &'a [u16],
    grad_thresh: u16,
    sat_fg: &'a [u32],
    sat_grad: &'a [u32],
    sat_w: usize,
    w: usize,
    h: usize,
    min_w: u32,
    min_h: u32,
    min_area: u64,
    max_panels: usize,
}

fn is_sane_panel(rect: PanelRect, ctx: &SplitContext<'_>) -> bool {
    if rect.width < ctx.min_w || rect.height < ctx.min_h || rect.area() < ctx.min_area {
        return false;
    }
    let aspect = rect.width as f64 / rect.height.max(1) as f64;
    let is_wide_banner = (rect.width as usize) * 100 >= ctx.w * 75;
    if (aspect > 7.0 && !is_wide_banner) || aspect < (1.0 / 7.0) {
        return false;
    }
    // Reject empty thin border strips / slivers whose interior (excluding a 4px inset border)
    // has almost no foreground ink.
    let narrow_side =
        (rect.width as usize) * 100 < ctx.w * 22 || (rect.height as usize) * 100 < ctx.h * 22;
    if narrow_side {
        let inset = 4usize;
        let x0 = (rect.x as usize).saturating_add(inset);
        let y0 = (rect.y as usize).saturating_add(inset);
        let x1 = (rect.right() as usize).saturating_sub(inset).min(ctx.w);
        let y1 = (rect.bottom() as usize).saturating_sub(inset).min(ctx.h);
        if x1 > x0 && y1 > y0 {
            let interior_area = ((x1 - x0) * (y1 - y0)) as f64;
            let interior_fg = sat_rect_sum(ctx.sat_fg, ctx.sat_w, x0, y0, x1, y1) as f64;
            if interior_fg / interior_area < 0.012 {
                return false;
            }
        }
    }
    true
}

fn recursive_xy_split(
    region: PanelRect,
    ctx: &SplitContext<'_>,
    depth: usize,
    allow_framed_split: bool,
    out: &mut Vec<PanelRect>,
) {
    let tight = tighten_to_foreground(region, ctx.sat_fg, ctx.sat_w, ctx.w, ctx.h);
    if !is_sane_panel(tight, ctx) {
        return;
    }
    if depth >= 4 || out.len() >= ctx.max_panels {
        out.push(tight);
        return;
    }

    let h_cut = find_best_gutter_cut(tight, ctx, true, allow_framed_split);
    let v_cut = find_best_gutter_cut(tight, ctx, false, allow_framed_split);

    let chosen = pick_best_cut(h_cut, v_cut).or_else(|| {
        let bh_cut = find_best_bridged_gutter_cut(tight, ctx, true);
        let bv_cut = find_best_bridged_gutter_cut(tight, ctx, false);
        pick_best_cut(bh_cut, bv_cut)
    });

    if let Some((is_horizontal, cut)) = chosen {
        let (a, b) = split_region(tight, is_horizontal, cut.start, cut.end);
        recursive_xy_split(a, ctx, depth + 1, allow_framed_split, out);
        recursive_xy_split(b, ctx, depth + 1, allow_framed_split, out);
    } else {
        out.push(tight);
    }
}

#[inline]
fn pick_best_cut(h_cut: Option<GutterCut>, v_cut: Option<GutterCut>) -> Option<(bool, GutterCut)> {
    match (h_cut, v_cut) {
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
    }
}

#[inline]
fn split_region(
    region: PanelRect,
    is_horizontal: bool,
    cut_start: u32,
    cut_end: u32,
) -> (PanelRect, PanelRect) {
    if is_horizontal {
        let a = PanelRect {
            x: region.x,
            y: region.y,
            width: region.width,
            height: cut_start.saturating_sub(region.y),
        };
        let b = PanelRect {
            x: region.x,
            y: cut_end,
            width: region.width,
            height: region.bottom().saturating_sub(cut_end),
        };
        (a, b)
    } else {
        let a = PanelRect {
            x: region.x,
            y: region.y,
            width: cut_start.saturating_sub(region.x),
            height: region.height,
        };
        let b = PanelRect {
            x: cut_end,
            y: region.y,
            width: region.right().saturating_sub(cut_end),
            height: region.height,
        };
        (a, b)
    }
}

#[derive(Clone, Copy)]
struct PerpWallState {
    /// Both outer walls run continuously across the band (globally OR locally around the cut).
    both_continuous: bool,
    /// At least one outer wall runs solidly unbroken locally across `[cut0 - win .. cut1 + win)`.
    any_unbroken: bool,
    /// Left (or top) wall has a crisp solid -> empty -> solid gutter notch at `[cut0..cut1)`.
    first_notched: bool,
    /// Right (or bottom) wall has a crisp solid -> empty -> solid gutter notch at `[cut0..cut1)`.
    second_notched: bool,
}

/// Analyze the two outer perpendicular border strips of `region` around candidate band `[cut0..cut1)`.
fn analyze_perp_walls(
    region: PanelRect,
    cut0: usize,
    cut1: usize,
    horizontal: bool,
    ctx: &SplitContext<'_>,
) -> PerpWallState {
    let x0 = region.x as usize;
    let y0 = region.y as usize;
    let x1 = region.right() as usize;
    let y1 = region.bottom() as usize;
    let w = ctx.w;

    if horizontal {
        if x1.saturating_sub(x0) < 14 {
            return PerpWallState {
                both_continuous: false,
                any_unbroken: false,
                first_notched: false,
                second_notched: false,
            };
        }
        let win = (ctx.min_h as usize).clamp(10, 24);
        let pre0 = cut0.saturating_sub(win).max(y0);
        let post1 = (cut1 + win).min(y1);
        let lx0 = x0;
        let lx1 = (x0 + 6).min(x1);
        let rx0 = x1.saturating_sub(6).max(x0);
        let rx1 = x1;
        let occ = |sx0: usize, sx1: usize, ry0: usize, ry1: usize| -> (usize, usize) {
            let count = ry1.saturating_sub(ry0);
            let mut hits = 0usize;
            for y in ry0..ry1 {
                let row = y * w;
                if ctx.fg[row + sx0..row + sx1].iter().any(|&v| v != 0) {
                    hits += 1;
                }
            }
            (hits, count)
        };
        let wall_ge = |(h, c): (usize, usize), pct: usize| -> bool { c > 0 && h * 100 >= c * pct };
        let wall_le = |(h, c): (usize, usize), pct: usize| -> bool { c > 0 && h * 100 <= c * pct };

        let l_pre = occ(lx0, lx1, pre0, cut0);
        let l_mid = occ(lx0, lx1, cut0, cut1);
        let l_post = occ(lx0, lx1, cut1, post1);
        let r_pre = occ(rx0, rx1, pre0, cut0);
        let r_mid = occ(rx0, rx1, cut0, cut1);
        let r_post = occ(rx0, rx1, cut1, post1);

        let left_local = wall_ge(l_pre, 85) && wall_ge(l_mid, 85) && wall_ge(l_post, 85);
        let right_local = wall_ge(r_pre, 85) && wall_ge(r_mid, 85) && wall_ge(r_post, 85);
        let both_continuous = if left_local && right_local {
            true
        } else {
            let left_global = wall_ge(l_mid, 85)
                && wall_ge(occ(lx0, lx1, y0, cut0), 85)
                && wall_ge(occ(lx0, lx1, cut1, y1), 85);
            let right_global = left_global
                && wall_ge(r_mid, 85)
                && wall_ge(occ(rx0, rx1, y0, cut0), 85)
                && wall_ge(occ(rx0, rx1, cut1, y1), 85);
            left_global && right_global
        };
        let left_unbroken = wall_ge(l_pre, 90) && wall_ge(l_mid, 90) && wall_ge(l_post, 90);
        let right_unbroken = wall_ge(r_pre, 90) && wall_ge(r_mid, 90) && wall_ge(r_post, 90);
        let first_notched = wall_ge(l_pre, 80) && wall_le(l_mid, 15) && wall_ge(l_post, 80);
        let second_notched = wall_ge(r_pre, 80) && wall_le(r_mid, 15) && wall_ge(r_post, 80);

        PerpWallState {
            both_continuous,
            any_unbroken: left_unbroken || right_unbroken,
            first_notched,
            second_notched,
        }
    } else {
        if y1.saturating_sub(y0) < 14 {
            return PerpWallState {
                both_continuous: false,
                any_unbroken: false,
                first_notched: false,
                second_notched: false,
            };
        }
        let win = (ctx.min_w as usize).clamp(10, 24);
        let pre0 = cut0.saturating_sub(win).max(x0);
        let post1 = (cut1 + win).min(x1);
        let ty0 = y0;
        let ty1 = (y0 + 6).min(y1);
        let by0 = y1.saturating_sub(6).max(y0);
        let by1 = y1;
        let occ = |sy0: usize, sy1: usize, rx0: usize, rx1: usize| -> (usize, usize) {
            let count = rx1.saturating_sub(rx0);
            let mut hits = 0usize;
            for x in rx0..rx1 {
                if (sy0..sy1).any(|y| ctx.fg[y * w + x] != 0) {
                    hits += 1;
                }
            }
            (hits, count)
        };
        let wall_ge = |(h, c): (usize, usize), pct: usize| -> bool { c > 0 && h * 100 >= c * pct };
        let wall_le = |(h, c): (usize, usize), pct: usize| -> bool { c > 0 && h * 100 <= c * pct };

        let t_pre = occ(ty0, ty1, pre0, cut0);
        let t_mid = occ(ty0, ty1, cut0, cut1);
        let t_post = occ(ty0, ty1, cut1, post1);
        let b_pre = occ(by0, by1, pre0, cut0);
        let b_mid = occ(by0, by1, cut0, cut1);
        let b_post = occ(by0, by1, cut1, post1);

        let top_local = wall_ge(t_pre, 85) && wall_ge(t_mid, 85) && wall_ge(t_post, 85);
        let bot_local = wall_ge(b_pre, 85) && wall_ge(b_mid, 85) && wall_ge(b_post, 85);
        let both_continuous = if top_local && bot_local {
            true
        } else {
            let top_global = wall_ge(t_mid, 85)
                && wall_ge(occ(ty0, ty1, x0, cut0), 85)
                && wall_ge(occ(ty0, ty1, cut1, x1), 85);
            let bot_global = top_global
                && wall_ge(b_mid, 85)
                && wall_ge(occ(by0, by1, x0, cut0), 85)
                && wall_ge(occ(by0, by1, cut1, x1), 85);
            top_global && bot_global
        };
        let top_unbroken = wall_ge(t_pre, 90) && wall_ge(t_mid, 90) && wall_ge(t_post, 90);
        let bot_unbroken = wall_ge(b_pre, 90) && wall_ge(b_mid, 90) && wall_ge(b_post, 90);
        let first_notched = wall_ge(t_pre, 80) && wall_le(t_mid, 15) && wall_ge(t_post, 80);
        let second_notched = wall_ge(b_pre, 80) && wall_le(b_mid, 15) && wall_ge(b_post, 80);

        PerpWallState {
            both_continuous,
            any_unbroken: top_unbroken || bot_unbroken,
            first_notched,
            second_notched,
        }
    }
}

/// Check whether two distinct directional frame lines immediately bracket `[cut0..cut1)` (within
/// 6px on BOTH sides) spanning `>= min_pct%` of `region`'s perpendicular span.
fn has_bracketing_frame_lines(
    region: PanelRect,
    cut0: usize,
    cut1: usize,
    horizontal: bool,
    ctx: &SplitContext<'_>,
    min_pct: usize,
) -> bool {
    let x0 = region.x as usize;
    let y0 = region.y as usize;
    let x1 = region.right() as usize;
    let y1 = region.bottom() as usize;
    let rw = x1.saturating_sub(x0);
    let rh = y1.saturating_sub(y0);
    let w = ctx.w;
    let h = ctx.h;

    if horizontal {
        if rw == 0 {
            return false;
        }
        let row_is_frame_line = |y: usize| -> bool {
            if y == 0 || y + 1 >= h {
                return false;
            }
            let prev = (y - 1) * w;
            let row = y * w;
            let next = (y + 1) * w;
            let mut hits = 0usize;
            for x in x0..x1 {
                if ctx.grad[row + x] >= ctx.grad_thresh
                    && (ctx.blurred[prev + x] as i16 - ctx.blurred[next + x] as i16).unsigned_abs()
                        >= 18
                {
                    hits += 1;
                }
            }
            hits * 100 >= rw * min_pct
        };
        let above_start = cut0.saturating_sub(6).max(y0);
        let below_end = (cut1 + 6).min(y1);
        (above_start..cut0).any(row_is_frame_line) && (cut1..below_end).any(row_is_frame_line)
    } else {
        if rh == 0 {
            return false;
        }
        let col_is_frame_line = |x: usize| -> bool {
            if x == 0 || x + 1 >= w {
                return false;
            }
            let mut hits = 0usize;
            for y in y0..y1 {
                let row = y * w;
                if ctx.grad[row + x] >= ctx.grad_thresh
                    && (ctx.blurred[row + x - 1] as i16 - ctx.blurred[row + x + 1] as i16)
                        .unsigned_abs()
                        >= 18
                {
                    hits += 1;
                }
            }
            hits * 100 >= rh * min_pct
        };
        let left_start = cut0.saturating_sub(6).max(x0);
        let right_end = (cut1 + 6).min(x1);
        (left_start..cut0).any(col_is_frame_line) && (cut1..right_end).any(col_is_frame_line)
    }
}

#[derive(Clone, Copy)]
struct GutterCut {
    start: u32,
    end: u32,
    score: f64,
}

fn validate_split_subs(
    region: PanelRect,
    horizontal: bool,
    abs_start: u32,
    abs_end: u32,
    check_density: bool,
    ctx: &SplitContext<'_>,
) -> bool {
    let (sub_a, sub_b) = split_region(region, horizontal, abs_start, abs_end);
    let tight_a = tighten_to_foreground(sub_a, ctx.sat_fg, ctx.sat_w, ctx.w, ctx.h);
    let tight_b = tighten_to_foreground(sub_b, ctx.sat_fg, ctx.sat_w, ctx.w, ctx.h);
    if !is_sane_panel(tight_a, ctx) || !is_sane_panel(tight_b, ctx) {
        return false;
    }
    if check_density {
        let dens = |r: PanelRect| -> f64 {
            let area = r.area().max(1) as f64;
            sat_rect_sum(
                ctx.sat_fg,
                ctx.sat_w,
                r.x as usize,
                r.y as usize,
                r.right() as usize,
                r.bottom() as usize,
            ) as f64
                / area
        };
        if dens(tight_a) < 0.03 || dens(tight_b) < 0.03 {
            return false;
        }
    }
    true
}

fn find_best_gutter_cut(
    region: PanelRect,
    ctx: &SplitContext<'_>,
    horizontal: bool,
    allow_framed_split: bool,
) -> Option<GutterCut> {
    let x0 = region.x as usize;
    let y0 = region.y as usize;
    let rw = region.width as usize;
    let rh = region.height as usize;
    let x1 = x0 + rw;
    let y1 = y0 + rh;
    let len = if horizontal { rh } else { rw };
    let cross = if horizontal { rw } else { rh };
    let min_side = if horizontal { ctx.min_h } else { ctx.min_w };
    if len < (min_side as usize) * 2 + 2 || cross == 0 {
        return None;
    }

    let inv_cross = 1.0 / (cross as f64);
    let inv_cross_grad = (0.8 / 255.0) * inv_cross;

    let density_at = |i: usize| -> f64 {
        let (fg_hits, grad_sum) = if horizontal {
            let y = y0 + i;
            (
                sat_rect_sum(ctx.sat_fg, ctx.sat_w, x0, y, x1, y + 1),
                sat_rect_sum(ctx.sat_grad, ctx.sat_w, x0, y, x1, y + 1),
            )
        } else {
            let x = x0 + i;
            (
                sat_rect_sum(ctx.sat_fg, ctx.sat_w, x, y0, x + 1, y1),
                sat_rect_sum(ctx.sat_grad, ctx.sat_w, x, y0, x + 1, y1),
            )
        };
        let fg_ratio = (fg_hits as f64) * inv_cross;
        let grad_term = (grad_sum as f64) * inv_cross_grad;
        fg_ratio.max(grad_term)
    };

    let gutter_thresh = 0.075;
    let min_band = (len / 115).max(3);
    let margin = min_side as usize;
    let mut best: Option<GutterCut> = None;
    let mut i = margin;
    while i + margin < len {
        let d = density_at(i);
        if d <= gutter_thresh {
            let start = i;
            let mut sum = d;
            let mut max_d = d;
            i += 1;
            while i + margin < len {
                let d2 = density_at(i);
                if d2 <= gutter_thresh {
                    sum += d2;
                    if d2 > max_d {
                        max_d = d2;
                    }
                    i += 1;
                } else {
                    break;
                }
            }
            let end = i;
            let band_len = end - start;
            if band_len >= 2 {
                let mean_d = sum / band_len as f64;
                let abs_start = (if horizontal { y0 } else { x0 } + start) as u32;
                let abs_end = (if horizontal { y0 } else { x0 } + end) as u32;
                let cut0 = abs_start as usize;
                let cut1 = abs_end as usize;

                let walls = analyze_perp_walls(region, cut0, cut1, horizontal, ctx);

                // Tier 1: Frame-Wall Continuity Guard. If perpendicular walls run continuously
                // across the cut band, only allow the cut when two distinct panel frame lines
                // immediately bracket the band (e.g. stacked framed panels inside an outer page
                // border). Reject empty sky/moon/speech-bubble space inside a single panel.
                let cut_allowed = if walls.both_continuous {
                    band_len >= 3
                        && allow_framed_split
                        && has_bracketing_frame_lines(region, cut0, cut1, horizontal, ctx, 65)
                } else if walls.any_unbroken {
                    // One outer border wall continues unbroken right through the band (e.g. a
                    // framed panel whose opposite border was touched by a speech bubble): still
                    // require strong bracketing frame lines so the panel interior is never sliced.
                    band_len >= 3
                        && has_bracketing_frame_lines(region, cut0, cut1, horizontal, ctx, 55)
                } else if band_len == 2 {
                    // Ultra-tight 6px-8px framed gutters (2px pure white core at working res)
                    mean_d <= 0.02
                        && has_bracketing_frame_lines(region, cut0, cut1, horizontal, ctx, 65)
                } else {
                    // Tier 2: Borderless / open gutter requires a wider, cleaner white band.
                    band_len >= min_band && mean_d <= 0.055 && max_d <= 0.075
                };

                if cut_allowed
                    && validate_split_subs(
                        region,
                        horizontal,
                        abs_start,
                        abs_end,
                        !walls.both_continuous,
                        ctx,
                    )
                {
                    let cleanliness = (gutter_thresh - mean_d).max(0.01);
                    let score =
                        (band_len as f64) * cleanliness * (if horizontal { 1.15 } else { 1.0 });
                    if best.is_none_or(|b| score > b.score) {
                        best = Some(GutterCut {
                            start: abs_start,
                            end: abs_end,
                            score,
                        });
                    }
                }
            }
            i += 1;
        } else {
            i += 1;
        }
    }
    best
}

/// Tier 3: Split panels fused by large speech bubbles or SFX ("KRAAK!") crossing an otherwise
/// open gutter. Scans outer perpendicular wall strips directly to locate exact solid->empty->solid
/// gutter notches even when a huge speech bubble covers up to ~70% of the gutter interior.
fn find_best_bridged_gutter_cut(
    region: PanelRect,
    ctx: &SplitContext<'_>,
    horizontal: bool,
) -> Option<GutterCut> {
    let x0 = region.x as usize;
    let y0 = region.y as usize;
    let rw = region.width as usize;
    let rh = region.height as usize;
    let x1 = x0 + rw;
    let y1 = y0 + rh;
    let len = if horizontal { rh } else { rw };
    let cross = if horizontal { rw } else { rh };
    let min_side = if horizontal { ctx.min_h } else { ctx.min_w };
    if len < (min_side as usize) * 2 + 3 || cross < 14 {
        return None;
    }

    let inv_cross = 1.0 / (cross as f64);
    let fg_ratio_at = |i: usize| -> f64 {
        let fg_hits = if horizontal {
            let y = y0 + i;
            sat_rect_sum(ctx.sat_fg, ctx.sat_w, x0, y, x1, y + 1)
        } else {
            let x = x0 + i;
            sat_rect_sum(ctx.sat_fg, ctx.sat_w, x, y0, x + 1, y1)
        };
        (fg_hits as f64) * inv_cross
    };

    let w = ctx.w;
    let margin = min_side as usize;
    let max_band = (len / 6).max(8);
    let mut best: Option<GutterCut> = None;

    // Scan BOTH outer perpendicular strips (left & right for horizontal cuts; top & bottom for
    // vertical cuts) for exact empty notch intervals `[start..end)`.
    for side in 0..2 {
        let wall_empty_at = |i: usize| -> bool {
            if horizontal {
                let y = y0 + i;
                let row = y * w;
                let (sx0, sx1) = if side == 0 {
                    (x0, (x0 + 6).min(x1))
                } else {
                    (x1.saturating_sub(6).max(x0), x1)
                };
                !ctx.fg[row + sx0..row + sx1].iter().any(|&v| v != 0)
            } else {
                let x = x0 + i;
                let (sy0, sy1) = if side == 0 {
                    (y0, (y0 + 6).min(y1))
                } else {
                    (y1.saturating_sub(6).max(y0), y1)
                };
                !(sy0..sy1).any(|y| ctx.fg[y * w + x] != 0)
            }
        };

        let mut i = margin;
        while i + margin < len {
            if wall_empty_at(i) {
                let start = i;
                while i + margin < len && wall_empty_at(i) {
                    i += 1;
                }
                let end = i;
                let band_len = end - start;
                if band_len >= 2 && band_len <= max_band {
                    let mean_fg: f64 =
                        (start..end).map(&fg_ratio_at).sum::<f64>() / (band_len as f64);
                    if mean_fg <= 0.48 {
                        let abs_start = (if horizontal { y0 } else { x0 } + start) as u32;
                        let abs_end = (if horizontal { y0 } else { x0 } + end) as u32;
                        let cut0 = abs_start as usize;
                        let cut1 = abs_end as usize;
                        let walls = analyze_perp_walls(region, cut0, cut1, horizontal, ctx);
                        let both_notches = walls.first_notched && walls.second_notched;
                        let one_notch = walls.first_notched || walls.second_notched;
                        let band_ok = band_len >= 3 || (both_notches && mean_fg <= 0.02);

                        if band_ok && !walls.both_continuous && one_notch {
                            // If the opposite edge has foreground crossing at the cut (e.g., an
                            // SFX burst "KRAAK!" sitting on a 4-way gutter intersection), require
                            // strong directional bracketing panel frame lines (>= 50%) on BOTH
                            // sides of the gutter so a single panel's interior can never be split.
                            let min_frame_pct = if band_len == 2 {
                                65
                            } else if both_notches {
                                28
                            } else if walls.any_unbroken {
                                50
                            } else {
                                45
                            };
                            let framed_brackets = has_bracketing_frame_lines(
                                region,
                                cut0,
                                cut1,
                                horizontal,
                                ctx,
                                min_frame_pct,
                            );
                            let borderless_step = if framed_brackets {
                                true
                            } else if walls.any_unbroken {
                                false
                            } else {
                                let pre_lo = start.saturating_sub(4);
                                let post_hi = (end + 4).min(len);
                                let before_max =
                                    (pre_lo..start).map(&fg_ratio_at).fold(0.0f64, f64::max);
                                let after_max =
                                    (end..post_hi).map(&fg_ratio_at).fold(0.0f64, f64::max);
                                let min_edge = if both_notches { 0.65 } else { 0.70 };
                                let min_jump = if both_notches { 0.35 } else { 0.40 };
                                before_max >= min_edge
                                    && after_max >= min_edge
                                    && (before_max - mean_fg) >= min_jump
                                    && (after_max - mean_fg) >= min_jump
                            };
                            if borderless_step
                                && validate_split_subs(
                                    region, horizontal, abs_start, abs_end, true, ctx,
                                )
                            {
                                let notch_bonus = if both_notches { 1.35 } else { 1.0 };
                                let cleanliness = (0.55 - mean_fg).max(0.02);
                                let score = (band_len as f64)
                                    * cleanliness
                                    * notch_bonus
                                    * (if horizontal { 1.15 } else { 1.0 });
                                if best.is_none_or(|b| score > b.score) {
                                    best = Some(GutterCut {
                                        start: abs_start,
                                        end: abs_end,
                                        score,
                                    });
                                }
                            }
                        }
                    }
                }
            } else {
                i += 1;
            }
        }
    }
    best
}

fn tighten_to_foreground(
    region: PanelRect,
    sat_fg: &[u32],
    sat_w: usize,
    w: usize,
    h: usize,
) -> PanelRect {
    let x0 = (region.x as usize).min(w);
    let y0 = (region.y as usize).min(h);
    let x1 = (region.right() as usize).min(w);
    let y1 = (region.bottom() as usize).min(h);
    if x0 >= x1 || y0 >= y1 || sat_rect_sum(sat_fg, sat_w, x0, y0, x1, y1) == 0 {
        return PanelRect {
            x: region.x,
            y: region.y,
            width: 0,
            height: 0,
        };
    }

    let mut min_y = y0;
    while min_y < y1 && sat_rect_sum(sat_fg, sat_w, x0, min_y, x1, min_y + 1) == 0 {
        min_y += 1;
    }
    let mut max_y = y1 - 1;
    while max_y > min_y && sat_rect_sum(sat_fg, sat_w, x0, max_y, x1, max_y + 1) == 0 {
        max_y -= 1;
    }
    let mut min_x = x0;
    while min_x < x1 && sat_rect_sum(sat_fg, sat_w, min_x, min_y, min_x + 1, max_y + 1) == 0 {
        min_x += 1;
    }
    let mut max_x = x1 - 1;
    while max_x > min_x && sat_rect_sum(sat_fg, sat_w, max_x, min_y, max_x + 1, max_y + 1) == 0 {
        max_x -= 1;
    }

    PanelRect {
        x: min_x as u32,
        y: min_y as u32,
        width: (max_x - min_x + 1) as u32,
        height: (max_y - min_y + 1) as u32,
    }
}

fn suppress_and_merge(mut rects: Vec<PanelRect>, ctx: &SplitContext<'_>) -> Vec<PanelRect> {
    rects.retain(|&r| is_sane_panel(r, ctx));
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

    #[test]
    fn detect_panels_from_luma_matches_rgb_and_handles_edge_cases() {
        let mut img = RgbImage::from_pixel(800, 1200, Rgb([250, 250, 250]));
        let ink = Rgb([20, 20, 20]);
        let tone = Rgb([130, 130, 130]);
        draw_panel(&mut img, 40, 40, 720, 320, ink, tone);
        draw_panel(&mut img, 430, 410, 330, 350, ink, tone);
        draw_panel(&mut img, 430, 810, 330, 340, ink, tone);
        draw_panel(&mut img, 40, 410, 340, 740, ink, tone);

        let gray = image::GrayImage::from_fn(800, 1200, |x, y| {
            let [r, g, b] = img.get_pixel(x, y).0;
            image::Luma([((77u32 * r as u32 + 150 * g as u32 + 29 * b as u32 + 128) >> 8) as u8])
        });

        let from_rgb = detect_panels_from_image(&DynamicImage::ImageRgb8(img), true);
        let from_luma_img = detect_panels_from_image(&DynamicImage::ImageLuma8(gray.clone()), true);
        let from_luma_slice = detect_panels_from_luma(gray.as_raw(), 800, 1200, true);
        assert_eq!(from_luma_slice, from_rgb);
        assert_eq!(from_luma_img, from_rgb);
        assert_eq!(from_luma_slice.panels.len(), 4);

        // Edge cases: mismatched buffer len, zero/tiny dimensions
        assert!(
            detect_panels_from_luma(&[0u8; 10], 800, 1200, false)
                .panels
                .is_empty()
        );
        assert!(detect_panels_from_luma(&[], 0, 0, false).panels.is_empty());
        let tiny = vec![250u8; 32 * 32];
        let tiny_res = detect_panels_from_luma(&tiny, 32, 32, false);
        assert!(tiny_res.panels.is_empty());
        assert_eq!(tiny_res.backdrop_argb, 0xFFFF_FFFF);

        // Verify 2D SAT rect sums and O(1) edge-tightening match brute-force pixel scanning
        let (w, h) = (32usize, 24usize);
        let mut fg = vec![0u8; w * h];
        let mut grad = vec![0u16; w * h];
        for y in 5..19 {
            for x in 7..25 {
                fg[y * w + x] = 1;
                grad[y * w + x] = ((x * 13 + y * 7) % 400) as u16;
            }
        }
        let mut sat_fg = Vec::new();
        let mut sat_grad = Vec::new();
        let sat_w = build_sat_tables(&fg, &grad, w, h, &mut sat_fg, &mut sat_grad);
        assert_eq!(
            sat_rect_sum(&sat_fg, sat_w, 0, 0, w, h),
            fg.iter().map(|&v| v as u32).sum::<u32>()
        );
        assert_eq!(
            sat_rect_sum(&sat_grad, sat_w, 7, 5, 25, 19),
            grad.iter().map(|&v| v as u32).sum::<u32>()
        );
        let tight = tighten_to_foreground(
            PanelRect {
                x: 0,
                y: 0,
                width: w as u32,
                height: h as u32,
            },
            &sat_fg,
            sat_w,
            w,
            h,
        );
        assert_eq!(
            tight,
            PanelRect {
                x: 7,
                y: 5,
                width: 18,
                height: 14,
            }
        );
    }

    fn fill_rect(img: &mut RgbImage, x: i32, y: i32, w: i32, h: i32, c: Rgb<u8>) {
        let iw = img.width() as i32;
        let ih = img.height() as i32;
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(iw);
        let y1 = (y + h).min(ih);
        for py in y0..y1 {
            for px in x0..x1 {
                img.put_pixel(px as u32, py as u32, c);
            }
        }
    }

    fn stroke_rect(img: &mut RgbImage, x: i32, y: i32, w: i32, h: i32, thick: i32, c: Rgb<u8>) {
        fill_rect(img, x, y, w, thick, c);
        fill_rect(img, x, y + h - thick, w, thick, c);
        fill_rect(img, x, y, thick, h, c);
        fill_rect(img, x + w - thick, y, thick, h, c);
    }

    fn draw_ellipse(
        img: &mut RgbImage,
        cx: i32,
        cy: i32,
        rx: i32,
        ry: i32,
        fill: Option<Rgb<u8>>,
        stroke: Option<(i32, Rgb<u8>)>,
    ) {
        let iw = img.width() as i32;
        let ih = img.height() as i32;
        let x0 = (cx - rx - 6).max(0);
        let x1 = (cx + rx + 6).min(iw);
        let y0 = (cy - ry - 6).max(0);
        let y1 = (cy + ry + 6).min(ih);
        for py in y0..y1 {
            for px in x0..x1 {
                let dx = (px - cx) as f64 / rx.max(1) as f64;
                let dy = (py - cy) as f64 / ry.max(1) as f64;
                let d = (dx * dx + dy * dy).sqrt();
                if d <= 1.0
                    && let Some(fc) = fill
                {
                    img.put_pixel(px as u32, py as u32, fc);
                }
                if let Some((th, sc)) = stroke {
                    let inner = 1.0 - (th as f64 / rx.min(ry).max(1) as f64);
                    if d <= 1.0 && d >= inner {
                        img.put_pixel(px as u32, py as u32, sc);
                    }
                }
            }
        }
    }

    fn draw_text_bars(img: &mut RgbImage, cx: i32, cy: i32, lines: i32, line_w: i32, c: Rgb<u8>) {
        let start_y = cy - (lines * 14) / 2;
        for i in 0..lines {
            let lw = if i == lines - 1 {
                line_w * 3 / 4
            } else {
                line_w
            };
            fill_rect(img, cx - lw / 2, start_y + i * 16, lw, 6, c);
        }
    }

    fn build_p10_cityscape_page(outer_margin: Rgb<u8>) -> RgbImage {
        let black = Rgb([15, 15, 15]);
        let mut img = RgbImage::from_pixel(800, 1334, outer_margin);
        fill_rect(&mut img, 12, 12, 776, 1310, Rgb([248, 248, 248]));
        stroke_rect(&mut img, 2, 2, 796, 1330, 10, black);

        // Panel 1: top dark header banner
        fill_rect(&mut img, 24, 24, 752, 92, black);
        draw_text_bars(&mut img, 400, 70, 2, 420, Rgb([245, 245, 245]));

        // Panel 2: wide cityscape with pale gray gradient sky, white circle moon, and 7 buildings
        for py in 140..726 {
            let t = ((py - 140) as f32 / 586.0).clamp(0.0, 1.0);
            let g = (172.0 + t * 70.0) as u8;
            for px in 24..776 {
                img.put_pixel(px, py, Rgb([g, g, g]));
            }
        }
        for &cy in &[175, 200, 225, 250, 275, 310] {
            fill_rect(&mut img, 60, cy, 580, 2, Rgb([226, 226, 226]));
        }
        draw_ellipse(&mut img, 320, 245, 78, 78, Some(Rgb([255, 255, 255])), None);
        let bldgs = [
            (30, 480, 92, 242),
            (128, 345, 120, 377),
            (254, 420, 96, 302),
            (356, 515, 118, 207),
            (482, 360, 82, 362),
            (570, 445, 106, 277),
            (682, 535, 88, 187),
        ];
        for &(bx, by, bw, bh) in &bldgs {
            fill_rect(&mut img, bx, by, bw, bh, black);
            let mut wy = by + 16;
            while wy + 12 < by + bh - 8 {
                let mut wx = bx + 12;
                while wx + 10 < bx + bw - 8 {
                    fill_rect(&mut img, wx, wy, 8, 12, Rgb([245, 245, 245]));
                    wx += 22;
                }
                wy += 26;
            }
        }
        stroke_rect(&mut img, 24, 140, 752, 586, 6, black);

        // Panel 3: bottom white panel with centered oval speech bubble + tail + text
        fill_rect(&mut img, 24, 750, 752, 558, Rgb([248, 248, 248]));
        stroke_rect(&mut img, 24, 750, 752, 558, 6, black);
        draw_ellipse(
            &mut img,
            400,
            995,
            260,
            130,
            Some(Rgb([255, 255, 255])),
            Some((4, black)),
        );
        for dy in 0..95 {
            let half = (95 - dy) / 14;
            fill_rect(&mut img, 400 - half - 2, 1122 + dy, half * 2 + 4, 2, black);
            if half > 1 {
                fill_rect(
                    &mut img,
                    400 - half + 1,
                    1122 + dy,
                    half * 2 - 2,
                    2,
                    Rgb([255, 255, 255]),
                );
            }
        }
        draw_text_bars(&mut img, 400, 995, 4, 240, black);
        img
    }

    #[test]
    fn p10_outer_frame_cityscape_and_speech_bubble_returns_three_clean_panels() {
        for margin_color in [Rgb([248, 248, 248]), Rgb([238, 226, 200])] {
            let img = build_p10_cityscape_page(margin_color);
            let analysis = detect_panels_from_image(&DynamicImage::ImageRgb8(img), false);
            assert_eq!(
                analysis.panels.len(),
                3,
                "expected exactly 3 clean panels for P10 outer-frame page, got {:?}",
                analysis.panels
            );
            let p1 = analysis.panels[0].rect;
            let p2 = analysis.panels[1].rect;
            let p3 = analysis.panels[2].rect;

            // Panel 1: top header bar
            assert!(p1.y <= 30 && p1.bottom() <= 160 && p1.width >= 740);
            // Panel 2: FULL cityscape covering entire moon (y=167..323) and all 7 buildings
            assert!(p2.y <= 145 && p2.bottom() >= 720 && p2.width >= 740);
            // Panel 3: FULL bottom speech-bubble panel with zero thin border strips
            assert!(p3.y >= 720 && p3.bottom() >= 1300 && p3.width >= 740);
            assert!(p1.bottom() <= p2.y && p2.bottom() <= p3.y);
        }
    }

    #[test]
    fn framed_two_column_plus_wide_bottom_and_wide_spread_no_shard_explosion() {
        let white = Rgb([252, 252, 252]);
        let black = Rgb([20, 20, 20]);

        // P04-style: 1 wide top panel + 2 framed bottom columns bridged by a speech-bubble tail
        let mut p04 = RgbImage::from_pixel(1066, 1600, Rgb([238, 226, 200]));
        draw_panel(&mut p04, 48, 145, 970, 610, black, Rgb([175, 168, 152]));
        draw_panel(&mut p04, 48, 775, 475, 760, black, Rgb([195, 188, 172]));
        draw_panel(&mut p04, 543, 775, 475, 760, black, Rgb([235, 224, 198]));
        draw_ellipse(
            &mut p04,
            780,
            1000,
            190,
            120,
            Some(Rgb([240, 230, 205])),
            Some((4, black)),
        );
        // Thin speech-bubble tail bridging the vertical gutter between bottom-left & bottom-right
        fill_rect(&mut p04, 515, 1020, 80, 6, black);
        let p04_res = detect_panels_from_image(&DynamicImage::ImageRgb8(p04), true);
        assert_eq!(p04_res.panels.len(), 3, "got {:?}", p04_res.panels);
        assert!(p04_res.panels[0].rect.width > 900);
        assert!(p04_res.panels[1].rect.x > p04_res.panels[2].rect.x);

        // P09-style 2086x1544 wide 2-half framed RTL spread: cleanly 2 halves, zero shard explosion
        let mut spread_2 = RgbImage::from_pixel(2086, 1544, white);
        draw_panel(
            &mut spread_2,
            40,
            40,
            975,
            1464,
            black,
            Rgb([230, 232, 236]),
        );
        draw_panel(
            &mut spread_2,
            1071,
            40,
            975,
            1464,
            black,
            Rgb([230, 232, 236]),
        );
        draw_ellipse(
            &mut spread_2,
            520,
            770,
            220,
            280,
            Some(Rgb([40, 40, 45])),
            None,
        );
        draw_ellipse(
            &mut spread_2,
            1560,
            770,
            220,
            280,
            Some(Rgb([40, 40, 45])),
            None,
        );
        let spread_2_res = detect_panels_from_image(&DynamicImage::ImageRgb8(spread_2), true);
        assert_eq!(
            spread_2_res.panels.len(),
            2,
            "got {:?}",
            spread_2_res.panels
        );
        assert!(spread_2_res.panels[0].rect.x > spread_2_res.panels[1].rect.x);

        // P09-style single framed full-spread splash: stays unsplit (0 panels, no 14-shard blowup)
        let mut spread_1 = RgbImage::from_pixel(2086, 1544, white);
        fill_rect(&mut spread_1, 30, 30, 2026, 1484, Rgb([245, 245, 245]));
        draw_ellipse(
            &mut spread_1,
            1043,
            772,
            340,
            340,
            Some(Rgb([255, 255, 255])),
            None,
        );
        fill_rect(&mut spread_1, 300, 620, 240, 720, black);
        fill_rect(&mut spread_1, 1540, 620, 240, 720, black);
        stroke_rect(&mut spread_1, 30, 30, 2026, 1484, 8, black);
        let spread_1_res = detect_panels_from_image(&DynamicImage::ImageRgb8(spread_1), true);
        assert!(
            spread_1_res.panels.is_empty(),
            "single framed spread should not shatter into slivers: {:?}",
            spread_1_res.panels
        );
    }

    #[test]
    fn tight_16px_and_8px_gutters_do_not_bleed_into_adjacent_panel_borders() {
        let white = Rgb([255, 255, 255]);
        let black = Rgb([10, 10, 10]);

        // Two stacked framed panels separated by an exact 16px gutter: [40..480) and [496..936)
        let mut img16 = RgbImage::from_pixel(800, 1000, white);
        draw_panel(&mut img16, 40, 40, 720, 440, black, Rgb([180, 185, 195]));
        draw_panel(&mut img16, 40, 496, 720, 440, black, Rgb([195, 185, 180]));
        let res16 = detect_panels_from_image(&DynamicImage::ImageRgb8(img16), false);
        assert_eq!(res16.panels.len(), 2, "got {:?}", res16.panels);
        let top = res16.panels[0].rect;
        let bot = res16.panels[1].rect;
        assert!(
            top.bottom() < 496,
            "top panel bottom {} bled into bottom panel top border at y=496",
            top.bottom()
        );
        assert!(
            bot.y > 480,
            "bottom panel top {} bled into top panel bottom border at y=480",
            bot.y
        );
        assert!(
            top.bottom() <= bot.y,
            "padded rects overlapped across 16px gutter: top={top:?} bot={bot:?}"
        );

        // 2x2 framed panels separated by ultra-tight 8px gutters
        let mut img8 = RgbImage::from_pixel(800, 1200, white);
        draw_panel(&mut img8, 40, 40, 356, 556, black, Rgb([150, 165, 180]));
        draw_panel(&mut img8, 404, 40, 356, 556, black, Rgb([180, 155, 160]));
        draw_panel(&mut img8, 40, 604, 356, 556, black, Rgb([160, 180, 150]));
        draw_panel(&mut img8, 404, 604, 356, 556, black, Rgb([175, 170, 145]));
        let res8 = detect_panels_from_image(&DynamicImage::ImageRgb8(img8), false);
        assert_eq!(res8.panels.len(), 4, "got {:?}", res8.panels);
        assert!(res8.panels[0].rect.right() <= res8.panels[1].rect.x);
        assert!(res8.panels[0].rect.bottom() <= res8.panels[2].rect.y);
    }

    #[test]
    fn hostile_borderless_bridged_dark_noir_floating_insets_and_yonkoma() {
        let white = Rgb([255, 255, 255]);
        let black = Rgb([15, 15, 15]);

        // 1. Borderless pastel panels bridged by two large white speech bubbles (H03 Page 1 style)
        let mut h1 = RgbImage::from_pixel(1000, 1500, white);
        fill_rect(&mut h1, 50, 80, 425, 650, Rgb([232, 240, 249]));
        draw_ellipse(&mut h1, 250, 340, 110, 110, Some(Rgb([40, 75, 145])), None);
        fill_rect(&mut h1, 525, 80, 425, 650, Rgb([242, 232, 224]));
        draw_ellipse(&mut h1, 740, 340, 110, 110, Some(Rgb([185, 55, 45])), None);
        fill_rect(&mut h1, 50, 780, 900, 650, Rgb([233, 243, 235]));
        draw_ellipse(&mut h1, 500, 1100, 130, 130, Some(Rgb([35, 125, 70])), None);
        draw_ellipse(&mut h1, 500, 410, 145, 75, Some(white), Some((4, black)));
        draw_text_bars(&mut h1, 500, 410, 2, 160, black);
        draw_ellipse(&mut h1, 360, 755, 165, 80, Some(white), Some((4, black)));
        draw_text_bars(&mut h1, 360, 755, 2, 180, black);
        let h1_res = detect_panels_from_image(&DynamicImage::ImageRgb8(h1), true);
        assert_eq!(
            h1_res.panels.len(),
            3,
            "H03 borderless bridged: {:?}",
            h1_res.panels
        );
        assert!(h1_res.panels[0].rect.x > h1_res.panels[1].rect.x);
        assert!(h1_res.panels[2].rect.y > h1_res.panels[0].rect.y);

        // 2. Margin-cropped black-on-black dark noir panels (H03 Page 4 style: luma 0 gutter, luma 31 interior)
        let mut noir = RgbImage::from_pixel(1068, 1667, Rgb([0, 0, 0]));
        let noir_border = Rgb([75, 78, 88]);
        let noir_fill = Rgb([28, 30, 41]);
        draw_panel(&mut noir, 2, 74, 1064, 496, noir_border, noir_fill);
        draw_panel(&mut noir, 2, 606, 514, 502, noir_border, noir_fill);
        draw_panel(&mut noir, 552, 606, 514, 502, noir_border, noir_fill);
        draw_panel(&mut noir, 2, 1144, 1064, 520, noir_border, noir_fill);
        let noir_res = detect_panels_from_image(&DynamicImage::ImageRgb8(noir), true);
        assert_eq!(
            noir_res.panels.len(),
            4,
            "H03 dark noir: {:?}",
            noir_res.panels
        );
        assert!(noir_res.panels[1].rect.x > noir_res.panels[2].rect.x);

        // 3. Full-bleed gradient splash + 2 floating insets vs pure full-bleed splash (0 panels)
        let mut splash_insets = RgbImage::from_fn(800, 1200, |x, y| {
            Rgb([
                (50 + y * 130 / 1200) as u8,
                (60 + x * 40 / 800) as u8,
                (140 - y * 40 / 1200) as u8,
            ])
        });
        fill_rect(&mut splash_insets, 50, 90, 310, 280, white);
        draw_panel(
            &mut splash_insets,
            58,
            98,
            294,
            264,
            black,
            Rgb([245, 240, 220]),
        );
        fill_rect(&mut splash_insets, 430, 560, 320, 300, white);
        draw_panel(
            &mut splash_insets,
            438,
            568,
            304,
            284,
            black,
            Rgb([245, 240, 220]),
        );
        let inset_res = detect_panels_from_image(&DynamicImage::ImageRgb8(splash_insets), false);
        assert_eq!(
            inset_res.panels.len(),
            2,
            "floating insets: {:?}",
            inset_res.panels
        );

        let pure_splash = RgbImage::from_fn(800, 1200, |x, y| {
            let dx = x as i32 - 400;
            let dy = y as i32 - 580;
            let b = if dx * dx + dy * dy < 210 * 210 {
                210
            } else {
                105
            };
            Rgb([(40 + x * 140 / 800) as u8, (50 + y * 110 / 1200) as u8, b])
        });
        assert!(
            detect_panels_from_image(&DynamicImage::ImageRgb8(pure_splash), false)
                .panels
                .is_empty()
        );

        // 4. Two-column 4-koma RTL reading order: right column 1..4 top-to-bottom, then left 5..8
        let mut yonkoma = RgbImage::from_pixel(800, 1200, white);
        for i in 0..4u32 {
            draw_panel(
                &mut yonkoma,
                430,
                40 + i * 288,
                320,
                260,
                black,
                Rgb([150, 165, 185]),
            );
            draw_panel(
                &mut yonkoma,
                50,
                40 + i * 288,
                320,
                260,
                black,
                Rgb([180, 160, 150]),
            );
        }
        let yk_res = detect_panels_from_image(&DynamicImage::ImageRgb8(yonkoma), true);
        assert_eq!(yk_res.panels.len(), 8);
        for i in 0..4 {
            assert!(
                yk_res.panels[i].rect.x > 400,
                "panel {} should be in right column",
                i + 1
            );
            assert!(
                yk_res.panels[i + 4].rect.x < 100,
                "panel {} should be in left column",
                i + 5
            );
        }
        for i in 0..3 {
            assert!(yk_res.panels[i].rect.y < yk_res.panels[i + 1].rect.y);
            assert!(yk_res.panels[i + 4].rect.y < yk_res.panels[i + 5].rect.y);
        }
    }
}
