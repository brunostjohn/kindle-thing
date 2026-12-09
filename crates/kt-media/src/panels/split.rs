use super::PanelRect;
use super::components::sat_rect_sum;
use super::gutters::{
    GutterCut, find_best_bridged_gutter_cut, find_best_gutter_cut, tighten_to_foreground,
};

pub(super) struct SplitContext<'a> {
    pub(super) blurred: &'a [u8],
    pub(super) fg: &'a [u8],
    pub(super) grad: &'a [u16],
    pub(super) grad_thresh: u16,
    pub(super) sat_fg: &'a [u32],
    pub(super) sat_grad: &'a [u32],
    pub(super) sat_w: usize,
    pub(super) w: usize,
    pub(super) h: usize,
    pub(super) min_w: u32,
    pub(super) min_h: u32,
    pub(super) min_area: u64,
    pub(super) max_panels: usize,
}

pub(super) fn is_sane_panel(rect: PanelRect, ctx: &SplitContext<'_>) -> bool {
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

pub(super) fn recursive_xy_split(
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
pub(super) fn split_region(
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
pub(super) struct PerpWallState {
    /// Both outer walls run continuously across the band (globally OR locally around the cut).
    pub(super) both_continuous: bool,
    /// At least one outer wall runs solidly unbroken locally across `[cut0 - win .. cut1 + win)`.
    pub(super) any_unbroken: bool,
    /// Left (or top) wall has a crisp solid -> empty -> solid gutter notch at `[cut0..cut1)`.
    pub(super) first_notched: bool,
    /// Right (or bottom) wall has a crisp solid -> empty -> solid gutter notch at `[cut0..cut1)`.
    pub(super) second_notched: bool,
}

/// Analyze the two outer perpendicular border strips of `region` around candidate band `[cut0..cut1)`.
pub(super) fn analyze_perp_walls(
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
pub(super) fn has_bracketing_frame_lines(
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
