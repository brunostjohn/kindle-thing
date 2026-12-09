use super::PanelRect;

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
