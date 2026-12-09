use super::components::{
    build_sat_tables, extract_connected_boxes_into, fill_interior_holes_into, gaussian_blur_3_into,
    sobel_magnitude_and_threshold_into,
};
use super::gutters::suppress_and_merge;
use super::morph::morph_close_into;
use super::order::sort_panels_reading_order;
use super::rim::estimate_border_luma;
use super::split::{SplitContext, is_sane_panel, recursive_xy_split};
use super::{
    DetectedPanel, PANEL_SCRATCH, PagePanelAnalysis, PanelRect, PanelScratch,
    sample_backdrop_from_luma,
};

pub(super) fn detect_panels_on_working_luma(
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
