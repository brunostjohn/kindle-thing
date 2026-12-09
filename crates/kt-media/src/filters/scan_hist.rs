//! Histogram primitives, peak/ink-floor detectors, and monochrome scan level analysis.

/// Result summary returned by [`super::clean_comic_scan_rgb`] / [`super::clean_comic_scan_luma`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanCleanReport {
    /// True if any pixel was modified.
    pub modified: bool,
    /// True if a monochrome or uniformly tinted (e.g. yellowed/sepia paper) B&W scan was detected
    /// and neutralized to pure grayscale RGB (`R == G == B`).
    pub neutralized_monochrome: bool,
    /// Detected black anchor mapped to `0` (0 means no black lift was needed).
    pub black_point: u8,
    /// Detected white anchor mapped to `255` (255 means no white lift was needed).
    pub white_point: u8,
    /// True if uneven scanner/gutter paper illumination was flattened.
    pub flattened_background: bool,
}

impl Default for ScanCleanReport {
    fn default() -> Self {
        Self {
            modified: false,
            neutralized_monochrome: false,
            black_point: 0,
            white_point: 255,
            flattened_background: false,
        }
    }
}

#[inline]
pub(super) fn rgb_luma(r: u8, g: u8, b: u8) -> u8 {
    ((77u32 * r as u32 + 150 * g as u32 + 29 * b as u32 + 128) >> 8) as u8
}

/// Blended tone driver for color pixels: BT.601 luma for neutral pixels (`chroma <= 20`),
/// smoothly transitioning to HSV Value `max(r, g, b)` for saturated pixels (`chroma >= 45`).
#[inline]
pub(super) fn color_tone_value(luma: u8, max_c: u8, chroma: u8) -> u8 {
    if chroma <= 20 {
        luma
    } else if chroma >= 45 {
        max_c
    } else {
        let w = (chroma - 20) as u32;
        let l = luma as u32;
        let m = max_c as u32;
        let num = l * (25 - w) + m * w + 12;
        // Exact integer division by 25 for all `num` in 0..=6400 (exact up to 1,092,266).
        ((num * 5243) >> 17) as u8
    }
}

pub(super) fn histogram_percentile(hist: &[u64; 256], total: u64, num: u64, den: u64) -> u8 {
    if total == 0 {
        return 0;
    }
    let target = total.saturating_mul(num).div_ceil(den).max(1);
    let mut acc = 0u64;
    for (val, &count) in hist.iter().enumerate() {
        acc += count;
        if acc >= target {
            return val as u8;
        }
    }
    255
}

pub(super) fn smooth_histogram(hist: &[u64; 256]) -> [u64; 256] {
    let mut smooth = [0u64; 256];
    smooth[0] = (3 * hist[0] + hist[1]) / 4;
    for (slot, w) in smooth[1..255].iter_mut().zip(hist.windows(3)) {
        *slot = (w[0] + 2 * w[1] + w[2]) / 4;
    }
    smooth[255] = (hist[254] + 3 * hist[255]) / 4;
    smooth
}

pub(super) fn find_peak(
    hist: &[u64; 256],
    smooth: &[u64; 256],
    lo: usize,
    hi: usize,
    prefer_high: bool,
) -> usize {
    let mut best = lo;
    let mut best_val = smooth[lo];
    for (i, &val) in smooth.iter().enumerate().take(hi + 1).skip(lo + 1) {
        let better = if prefer_high {
            val >= best_val
        } else {
            val > best_val
        };
        if better {
            best = i;
            best_val = val;
        }
    }
    // Refine within ±1 to the raw-histogram mode so comb histograms never land on an empty bin.
    let r_lo = best.saturating_sub(1).max(lo);
    let r_hi = (best + 1).min(hi);
    let mut mode = r_lo;
    let mut mode_val = hist[r_lo];
    for (i, &val) in hist.iter().enumerate().take(r_hi + 1).skip(r_lo + 1) {
        let better = if prefer_high {
            val >= mode_val
        } else {
            val > mode_val
        };
        if better {
            mode = i;
            mode_val = val;
        }
    }
    mode
}

pub(super) fn find_ink_floor_peak(
    hist: &[u64; 256],
    smooth: &[u64; 256],
    total: u64,
    bounds: (usize, usize),
    min_mass_permille: u64,
    max_below_permille: u64,
) -> Option<u8> {
    let (lo, hi) = bounds;
    let below_limit = total.saturating_mul(max_below_permille);
    let mut prefix: u64 = hist[..lo.saturating_sub(8)].iter().sum();
    let mut floor_hi: Option<usize> = None;
    for i in lo..=hi {
        if prefix.saturating_mul(1000) < below_limit {
            floor_hi = Some(i);
        } else {
            break;
        }
        prefix += hist[i.saturating_sub(8)];
    }
    let search_hi = floor_hi?;
    let mut dk_peak = find_peak(hist, smooth, lo, search_hi, false);
    let mut dk_lo = dk_peak.saturating_sub(4);
    let mut dk_hi = (dk_peak + 4).min(255);
    let mut dk_mass: u64 = hist[dk_lo..=dk_hi].iter().sum();

    // Also detect massive washed-out solid black backdrops (e.g. title pages where 15–40% of the
    // page sits at CMYK-lifted luma 32, even if dark textured borders contribute ~4–8% darker
    // pixels below the peak while true black 0..=6 remains scarce).
    let true_black: u64 = hist[0..=6].iter().sum();
    if search_hi < hi && true_black.saturating_mul(1000) < total.saturating_mul(35) {
        let full_peak = find_peak(hist, smooth, lo, hi, false);
        let full_lo = full_peak.saturating_sub(4);
        let full_hi = (full_peak + 4).min(255);
        let full_mass: u64 = hist[full_lo..=full_hi].iter().sum();
        let full_below: u64 = hist[..full_peak.saturating_sub(8)].iter().sum();
        if full_mass.saturating_mul(100) >= total.saturating_mul(10)
            && full_below.saturating_mul(4) < full_mass
            && full_mass > dk_mass.saturating_mul(2)
        {
            dk_peak = full_peak;
            dk_lo = full_lo;
            dk_hi = full_hi;
            dk_mass = full_mass;
        }
    }
    let _ = (dk_lo, dk_hi);
    if dk_mass.saturating_mul(1000) < total.saturating_mul(min_mass_permille) {
        return None;
    }
    let max_k = (dk_peak + 6).min(hi);
    let thresh = (hist[dk_peak] / 6).max(1);
    let mut bp = dk_peak;
    for (k, &count) in hist.iter().enumerate().take(max_k + 1).skip(dk_peak + 1) {
        if count >= thresh {
            bp = k;
        } else {
            break;
        }
    }
    Some(bp.min(hi) as u8)
}

pub(super) fn enforce_level_span(black_point: u8, white_point: u8) -> (u8, u8) {
    if white_point >= black_point.saturating_add(115) {
        (black_point, white_point)
    } else if black_point > 0 && 255u8.saturating_sub(black_point) >= 120 {
        (black_point, 255)
    } else {
        (0, 255)
    }
}

pub(super) fn build_levels_lut(black_point: u8, white_point: u8) -> [u8; 256] {
    let mut lut = [0u8; 256];
    if black_point >= white_point {
        for (i, slot) in lut.iter_mut().enumerate() {
            *slot = i as u8;
        }
        return lut;
    }
    let bp = black_point as u32;
    let wp = white_point as u32;
    let span = wp - bp;
    for (v, slot) in lut.iter_mut().enumerate() {
        let vu = v as u32;
        *slot = if vu <= bp {
            0
        } else if vu >= wp {
            255
        } else {
            (((vu - bp) * 255 + span / 2) / span) as u8
        };
    }
    lut
}

pub(super) fn compute_luma_hists(
    luma: &[u8],
    w: usize,
    h: usize,
) -> ([u64; 256], u64, [u64; 256], u64) {
    let bx = (w / 25).max(1);
    let by = (h / 25).max(1);
    let left_end = bx.min(w);
    let right_start = w.saturating_sub(bx).max(left_end);
    let mut hist0 = [0u32; 256];
    let mut hist1 = [0u32; 256];
    let mut hist2 = [0u32; 256];
    let mut hist3 = [0u32; 256];
    let mut border_hist32 = [0u32; 256];
    let mut total = 0u64;
    let mut border_total = 0u64;
    // On high-res pages (>= 600K px), step interior rows by 2 for 2× faster histogramming while
    // keeping top/bottom border bands exact for margin/gutter white-point estimation.
    let y_step = if w.saturating_mul(h) >= 600_000 { 2 } else { 1 };
    let top_end = by.min(h);
    let bot_start = h.saturating_sub(by).max(top_end);

    for y in (0..top_end).chain(bot_start..h) {
        let row = &luma[y * w..(y + 1) * w];
        for &v in row {
            hist0[v as usize] += 1;
            border_hist32[v as usize] += 1;
        }
        total += w as u64;
        border_total += w as u64;
    }
    for y in (top_end..bot_start).step_by(y_step) {
        let row = &luma[y * w..(y + 1) * w];
        let left = &row[..left_end];
        let center = &row[left_end..right_start];
        let right = &row[right_start..];
        for &v in left {
            hist0[v as usize] += 1;
            border_hist32[v as usize] += 1;
        }
        let (quads, tail) = center.as_chunks::<4>();
        for &[v0, v1, v2, v3] in quads {
            hist0[v0 as usize] += 1;
            hist1[v1 as usize] += 1;
            hist2[v2 as usize] += 1;
            hist3[v3 as usize] += 1;
        }
        for &v in tail {
            hist0[v as usize] += 1;
        }
        for &v in right {
            hist0[v as usize] += 1;
            border_hist32[v as usize] += 1;
        }
        total += w as u64;
        border_total += (left.len() + right.len()) as u64;
    }

    let mut hist = [0u64; 256];
    let mut border_hist = [0u64; 256];
    for i in 0..256 {
        hist[i] =
            u64::from(hist0[i]) + u64::from(hist1[i]) + u64::from(hist2[i]) + u64::from(hist3[i]);
        border_hist[i] = u64::from(border_hist32[i]);
    }
    (hist, total, border_hist, border_total)
}

pub(super) fn detect_scan_levels(
    hist: &[u64; 256],
    total: u64,
    border_hist: &[u64; 256],
    border_total: u64,
) -> (u8, u8) {
    if total == 0 {
        return (0, 255);
    }

    let p01 = histogram_percentile(hist, total, 1, 100);
    let p99 = histogram_percentile(hist, total, 99, 100);
    if p99.saturating_sub(p01) < 24 {
        return (0, 255);
    }

    let p02 = histogram_percentile(hist, total, 2, 100);
    let p50 = histogram_percentile(hist, total, 50, 100);
    let p95 = histogram_percentile(hist, total, 95, 100);
    let p98 = histogram_percentile(hist, total, 98, 100);

    let smooth = smooth_histogram(hist);

    // --- Black point detection ---
    let already_black: u64 = hist[0..=6].iter().sum();
    let black_dust: u64 = hist[1..=8].iter().sum();

    let black_point: u8 =
        if let Some(bp) = find_ink_floor_peak(hist, &smooth, total, (10, 68), 15, 30) {
            // Rule B1: Washed-out CMYK / scan ink peak (e.g. luma 54 or 32)
            bp
        } else if already_black.saturating_mul(1000) < total.saturating_mul(5)
            && (8..=62).contains(&p01)
            && p02 <= 70
            && p98 >= 190
        {
            // Rule B2: Soft / faded scan without a sharp ink spike
            if p02.saturating_sub(p01) <= 12 {
                p02.min(64)
            } else {
                p01.min(56)
            }
        } else if hist[0].saturating_mul(4) < black_dust && (1..=8).contains(&p01) && p98 >= 200 {
            // Rule B3: Minor black-floor dust (1..=8)
            p01.min(6)
        } else {
            0
        };

    // --- White point detection ---
    let already_white: u64 = hist[250..=255].iter().sum();
    let near_white: u64 = hist[250..254].iter().sum();
    let lt_peak = find_peak(hist, &smooth, 192, 255, true);
    let lt_lo = lt_peak.saturating_sub(5);
    let lt_hi = (lt_peak + 5).min(255);
    let lt_mass: u64 = hist[lt_lo..=lt_hi].iter().sum();
    let border_p50 = if border_total > 0 {
        histogram_percentile(border_hist, border_total, 50, 100)
    } else {
        0
    };

    let white_point: u8 =
        if already_white.saturating_mul(100) >= total.saturating_mul(8) && lt_peak >= 250 {
            // Rule W1: Already pure white paper (exact no-op on pristine pages)
            if black_point == 0 && near_white.saturating_mul(100) < total.saturating_mul(3) {
                255
            } else {
                250
            }
        } else if (192..=249).contains(&lt_peak)
            && already_white.saturating_mul(100) < total.saturating_mul(8)
            && lt_mass.saturating_mul(100) >= total.saturating_mul(5)
        {
            // Rule W2: Off-white / gray / yellowed paper peak
            let min_k = lt_peak.saturating_sub(7).max(188);
            let thresh = (hist[lt_peak] / 6).max(1);
            let mut wp = lt_peak;
            for k in (min_k..lt_peak).rev() {
                if hist[k] >= thresh {
                    wp = k;
                } else {
                    break;
                }
            }
            wp.max(188) as u8
        } else if already_white.saturating_mul(100) < total.saturating_mul(5)
            && border_total > 0
            && (195..=248).contains(&border_p50)
            && (198..=249).contains(&p95)
        {
            // Rule W3: Off-white border / uneven scan
            border_p50.min(p95).clamp(192, 248)
        } else if already_white.saturating_mul(100) < total.saturating_mul(5)
            && p50 >= 100
            && (202..=248).contains(&p95)
            && (208..=249).contains(&p98)
        {
            // Rule W4: General faded high-key scan (protects dark/night scenes)
            p95.clamp(196, 248)
        } else {
            255
        };

    enforce_level_span(black_point, white_point)
}
