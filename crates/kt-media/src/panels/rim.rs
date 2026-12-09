pub(super) fn histogram_percentile(hist: &[u32; 256], total: u32, pct: u32) -> u8 {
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
pub(super) fn estimate_fullres_rim_luma(luma: &[u8], w: usize, h: usize) -> Option<(u8, f32, u8)> {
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

pub(super) fn estimate_border_luma(luma: &[u8], w: usize, h: usize) -> (u8, f32, u8) {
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
