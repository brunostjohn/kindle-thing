use super::PanelRect;
use super::components::sat_rect_sum;
use super::split::{
    SplitContext, analyze_perp_walls, has_bracketing_frame_lines, is_sane_panel, split_region,
};

#[derive(Clone, Copy)]
pub(super) struct GutterCut {
    pub(super) start: u32,
    pub(super) end: u32,
    pub(super) score: f64,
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

pub(super) fn find_best_gutter_cut(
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
pub(super) fn find_best_bridged_gutter_cut(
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

pub(super) fn tighten_to_foreground(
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

pub(super) fn suppress_and_merge(
    mut rects: Vec<PanelRect>,
    ctx: &SplitContext<'_>,
) -> Vec<PanelRect> {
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
