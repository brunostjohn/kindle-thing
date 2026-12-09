//! Color vs monochrome scan classification and conservative color-interior level detection.

use super::scan_hist::{
    color_tone_value, enforce_level_span, find_ink_floor_peak, histogram_percentile, rgb_luma,
    smooth_histogram,
};
use image::RgbImage;

pub(super) struct ScanColorStats {
    pub(super) hist: [u64; 256],
    pub(super) tone_hist: [u64; 256],
    pub(super) border_hist: [u64; 256],
    pub(super) total: u64,
    pub(super) border_total: u64,
    pub(super) border_neutral_count: u64,
    pub(super) border_neutral_chroma: f32,
    pub(super) dark_chroma: f32,
    pub(super) paper_chroma: f32,
    pub(super) is_monochrome_scan: bool,
}

pub(super) fn classify_scan_color(rgb: &RgbImage) -> ScanColorStats {
    let w = rgb.width() as usize;
    let h = rgb.height() as usize;
    let total = (w as u64) * (h as u64);
    let bx = (w / 25).max(1);
    let by = (h / 25).max(1);
    let left_end = bx.min(w);
    let right_start = w.saturating_sub(bx).max(left_end);
    let y_interior_end = h.saturating_sub(by);

    let mut hist0 = [0u64; 256];
    let mut hist1 = [0u64; 256];
    let mut hist2 = [0u64; 256];
    let mut hist3 = [0u64; 256];
    // Delta from `hist` -> `tone_hist` only for saturated pixels (`chroma > 20`), halving L1
    // histogram traffic on neutral/pastel pixels where `color_tone_value == luma`.
    let mut tone_delta = [0i64; 256];
    let mut border_hist = [0u64; 256];
    let mut border_total = 0u64;
    let mut border_neutral_count = 0u64;
    let mut border_neutral_sum = [0u64; 3];
    let mut dark_sum = [0u64; 3];
    let mut dark_count = 0u64;
    let mut light_sum = [0u64; 3];
    let mut light_count = 0u64;
    let mut chroma_ge_20 = 0u64;

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn accum_border_slice(
        slice: &[[u8; 3]],
        hist0: &mut [u64; 256],
        tone_delta: &mut [i64; 256],
        border_hist: &mut [u64; 256],
        border_total: &mut u64,
        border_neutral_count: &mut u64,
        border_neutral_sum: &mut [u64; 3],
        dark_sum: &mut [u64; 3],
        dark_count: &mut u64,
        light_sum: &mut [u64; 3],
        light_count: &mut u64,
        chroma_ge_20: &mut u64,
    ) {
        for &[r, g, b] in slice {
            let luma = rgb_luma(r, g, b);
            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            let chroma = max_c - min_c;

            hist0[luma as usize] += 1;
            *chroma_ge_20 += u64::from(chroma >= 20);

            if luma <= 76 {
                // `tone_hist` is only read in `0..=68` (ink floor search `14..=64`), and
                // `color_tone_value >= luma` always, so bright pixels (`luma > 76`) never touch
                // `tone_hist[0..=76]`.
                if chroma > 20 {
                    let tone = color_tone_value(luma, max_c, chroma);
                    tone_delta[tone as usize] += 1;
                    tone_delta[luma as usize] -= 1;
                }
                dark_sum[0] += r as u64;
                dark_sum[1] += g as u64;
                dark_sum[2] += b as u64;
                *dark_count += 1;
            } else if luma >= 180 {
                light_sum[0] += r as u64;
                light_sum[1] += g as u64;
                light_sum[2] += b as u64;
                *light_count += 1;
            }

            border_hist[luma as usize] += 1;
            if chroma <= 24 {
                *border_neutral_count += 1;
                border_neutral_sum[0] += r as u64;
                border_neutral_sum[1] += g as u64;
                border_neutral_sum[2] += b as u64;
            }
        }
        *border_total += slice.len() as u64;
    }

    let raw = rgb.as_raw();
    let row_stride = w * 3;

    for y in 0..h {
        let row = &raw[y * row_stride..(y + 1) * row_stride];
        let row_px = row.as_chunks::<3>().0;
        if y < by || y >= y_interior_end {
            accum_border_slice(
                row_px,
                &mut hist0,
                &mut tone_delta,
                &mut border_hist,
                &mut border_total,
                &mut border_neutral_count,
                &mut border_neutral_sum,
                &mut dark_sum,
                &mut dark_count,
                &mut light_sum,
                &mut light_count,
                &mut chroma_ge_20,
            );
        } else {
            let left = &row_px[..left_end];
            let center = &row_px[left_end..right_start];
            let right = &row_px[right_start..];

            accum_border_slice(
                left,
                &mut hist0,
                &mut tone_delta,
                &mut border_hist,
                &mut border_total,
                &mut border_neutral_count,
                &mut border_neutral_sum,
                &mut dark_sum,
                &mut dark_count,
                &mut light_sum,
                &mut light_count,
                &mut chroma_ge_20,
            );

            let (quads, tail) = center.as_chunks::<4>();
            for &[[r0, g0, b0], [r1, g1, b1], [r2, g2, b2], [r3, g3, b3]] in quads {
                let l0 = rgb_luma(r0, g0, b0);
                let max0 = r0.max(g0).max(b0);
                let c0 = max0 - r0.min(g0).min(b0);
                hist0[l0 as usize] += 1;
                chroma_ge_20 += u64::from(c0 >= 20);
                if l0 <= 76 {
                    if c0 > 20 {
                        let t0 = color_tone_value(l0, max0, c0);
                        tone_delta[t0 as usize] += 1;
                        tone_delta[l0 as usize] -= 1;
                    }
                    dark_sum[0] += r0 as u64;
                    dark_sum[1] += g0 as u64;
                    dark_sum[2] += b0 as u64;
                    dark_count += 1;
                } else if l0 >= 180 {
                    light_sum[0] += r0 as u64;
                    light_sum[1] += g0 as u64;
                    light_sum[2] += b0 as u64;
                    light_count += 1;
                }

                let l1 = rgb_luma(r1, g1, b1);
                let max1 = r1.max(g1).max(b1);
                let c1 = max1 - r1.min(g1).min(b1);
                hist1[l1 as usize] += 1;
                chroma_ge_20 += u64::from(c1 >= 20);
                if l1 <= 76 {
                    if c1 > 20 {
                        let t1 = color_tone_value(l1, max1, c1);
                        tone_delta[t1 as usize] += 1;
                        tone_delta[l1 as usize] -= 1;
                    }
                    dark_sum[0] += r1 as u64;
                    dark_sum[1] += g1 as u64;
                    dark_sum[2] += b1 as u64;
                    dark_count += 1;
                } else if l1 >= 180 {
                    light_sum[0] += r1 as u64;
                    light_sum[1] += g1 as u64;
                    light_sum[2] += b1 as u64;
                    light_count += 1;
                }

                let l2 = rgb_luma(r2, g2, b2);
                let max2 = r2.max(g2).max(b2);
                let c2 = max2 - r2.min(g2).min(b2);
                hist2[l2 as usize] += 1;
                chroma_ge_20 += u64::from(c2 >= 20);
                if l2 <= 76 {
                    if c2 > 20 {
                        let t2 = color_tone_value(l2, max2, c2);
                        tone_delta[t2 as usize] += 1;
                        tone_delta[l2 as usize] -= 1;
                    }
                    dark_sum[0] += r2 as u64;
                    dark_sum[1] += g2 as u64;
                    dark_sum[2] += b2 as u64;
                    dark_count += 1;
                } else if l2 >= 180 {
                    light_sum[0] += r2 as u64;
                    light_sum[1] += g2 as u64;
                    light_sum[2] += b2 as u64;
                    light_count += 1;
                }

                let l3 = rgb_luma(r3, g3, b3);
                let max3 = r3.max(g3).max(b3);
                let c3 = max3 - r3.min(g3).min(b3);
                hist3[l3 as usize] += 1;
                chroma_ge_20 += u64::from(c3 >= 20);
                if l3 <= 76 {
                    if c3 > 20 {
                        let t3 = color_tone_value(l3, max3, c3);
                        tone_delta[t3 as usize] += 1;
                        tone_delta[l3 as usize] -= 1;
                    }
                    dark_sum[0] += r3 as u64;
                    dark_sum[1] += g3 as u64;
                    dark_sum[2] += b3 as u64;
                    dark_count += 1;
                } else if l3 >= 180 {
                    light_sum[0] += r3 as u64;
                    light_sum[1] += g3 as u64;
                    light_sum[2] += b3 as u64;
                    light_count += 1;
                }
            }
            for &[r, g, b] in tail {
                let luma = rgb_luma(r, g, b);
                let max_c = r.max(g).max(b);
                let chroma = max_c - r.min(g).min(b);
                hist0[luma as usize] += 1;
                chroma_ge_20 += u64::from(chroma >= 20);
                if luma <= 76 {
                    if chroma > 20 {
                        let tone = color_tone_value(luma, max_c, chroma);
                        tone_delta[tone as usize] += 1;
                        tone_delta[luma as usize] -= 1;
                    }
                    dark_sum[0] += r as u64;
                    dark_sum[1] += g as u64;
                    dark_sum[2] += b as u64;
                    dark_count += 1;
                } else if luma >= 180 {
                    light_sum[0] += r as u64;
                    light_sum[1] += g as u64;
                    light_sum[2] += b as u64;
                    light_count += 1;
                }
            }

            accum_border_slice(
                right,
                &mut hist0,
                &mut tone_delta,
                &mut border_hist,
                &mut border_total,
                &mut border_neutral_count,
                &mut border_neutral_sum,
                &mut dark_sum,
                &mut dark_count,
                &mut light_sum,
                &mut light_count,
                &mut chroma_ge_20,
            );
        }
    }

    let mut hist = [0u64; 256];
    let mut tone_hist = [0u64; 256];
    for i in 0..256 {
        let h = hist0[i] + hist1[i] + hist2[i] + hist3[i];
        hist[i] = h;
        tone_hist[i] = (h as i64 + tone_delta[i]) as u64;
    }

    let dark_rgb = if dark_count > 0 {
        let inv = 1.0 / (dark_count as f32);
        [
            dark_sum[0] as f32 * inv,
            dark_sum[1] as f32 * inv,
            dark_sum[2] as f32 * inv,
        ]
    } else {
        [0.0, 0.0, 0.0]
    };
    let light_rgb = if light_count > 0 {
        let inv = 1.0 / (light_count as f32);
        [
            light_sum[0] as f32 * inv,
            light_sum[1] as f32 * inv,
            light_sum[2] as f32 * inv,
        ]
    } else {
        [255.0, 255.0, 255.0]
    };
    let border_neutral_chroma = if border_neutral_count > 0 {
        let inv = 1.0 / (border_neutral_count as f32);
        let br = border_neutral_sum[0] as f32 * inv;
        let bg = border_neutral_sum[1] as f32 * inv;
        let bb = border_neutral_sum[2] as f32 * inv;
        br.max(bg).max(bb) - br.min(bg).min(bb)
    } else {
        255.0
    };

    let dark_chroma = dark_rgb[0].max(dark_rgb[1]).max(dark_rgb[2])
        - dark_rgb[0].min(dark_rgb[1]).min(dark_rgb[2]);
    let paper_chroma = light_rgb[0].max(light_rgb[1]).max(light_rgb[2])
        - light_rgb[0].min(light_rgb[1]).min(light_rgb[2]);

    // Pass 2: linear ink-to-paper residual chroma test along dark_rgb -> light_rgb.
    // Uniformly yellowed/sepia B&W scans lie along that line; even tiny color accents deviate.
    // Since `eff_chroma <= raw_chroma`, if `chroma_ge_20 * 10_000 <= strong_limit`, neither
    // `mild_limit` nor `strong_limit` can ever be exceeded and Pass 2 is skipped completely.
    let mild_limit = total.saturating_mul(15); // 0.15% (scaled by 10_000)
    let strong_limit = total.saturating_mul(2); // 0.02% (scaled by 10_000)
    let mut is_monochrome_scan = paper_chroma <= 52.0 && dark_chroma <= 30.0;
    if is_monochrome_scan && chroma_ge_20.saturating_mul(10_000) > strong_limit {
        let [dr, dg, db] = dark_rgb;
        let [lr, lg, lb] = light_rgb;
        let yd = 0.299 * dr + 0.587 * dg + 0.114 * db;
        let yl = 0.299 * lr + 0.587 * lg + 0.114 * lb;
        let span = yl - yd;
        let inv_span = if span >= 16.0 { 1.0 / span } else { 0.0 };
        let vr = lr - dr;
        let vg = lg - dg;
        let vb = lb - db;

        let mut mild_count = 0u64;
        let mut strong_count = 0u64;

        for &[r, g, b] in raw.as_chunks::<3>().0 {
            let raw_chroma = (r.max(g).max(b) - r.min(g).min(b)) as f32;
            if raw_chroma < 20.0 {
                continue;
            }
            let eff_chroma = if inv_span > 0.0 {
                let rf = r as f32;
                let gf = g as f32;
                let bf = b as f32;
                let y = 0.299 * rf + 0.587 * gf + 0.114 * bf;
                let t = ((y - yd) * inv_span).clamp(0.0, 1.0);
                let rr = rf - (dr + t * vr);
                let rg = gf - (dg + t * vg);
                let rb = bf - (db + t * vb);
                let res_chroma = rr.max(rg).max(rb) - rr.min(rg).min(rb);
                raw_chroma.min(res_chroma)
            } else {
                raw_chroma
            };
            if eff_chroma >= 20.0 {
                mild_count += 1;
                if mild_count.saturating_mul(10_000) > mild_limit {
                    is_monochrome_scan = false;
                    break;
                }
                if eff_chroma >= 38.0 {
                    strong_count += 1;
                    if strong_count.saturating_mul(10_000) > strong_limit {
                        is_monochrome_scan = false;
                        break;
                    }
                }
            }
        }
    }

    ScanColorStats {
        hist,
        tone_hist,
        border_hist,
        total,
        border_total,
        border_neutral_count,
        border_neutral_chroma,
        dark_chroma,
        paper_chroma,
        is_monochrome_scan,
    }
}

pub(super) fn detect_color_interior_levels(stats: &ScanColorStats) -> (u8, u8) {
    let total = stats.total;
    if total == 0 {
        return (0, 255);
    }

    // Conservative black point: ONLY Rule B1 with stricter thresholds and neutral dark ink.
    let black_point = if stats.dark_chroma <= 22.0 {
        let smooth_tone = smooth_histogram(&stats.tone_hist);
        find_ink_floor_peak(&stats.tone_hist, &smooth_tone, total, (14, 64), 20, 8).unwrap_or(0)
    } else {
        0
    };

    // Conservative white point: ONLY when outer border is clearly neutral off-white paper.
    let already_white: u64 = stats.hist[250..=255].iter().sum();
    let border_already_white: u64 = stats.border_hist[250..=255].iter().sum();
    let border_p10 = if stats.border_total > 0 {
        histogram_percentile(&stats.border_hist, stats.border_total, 10, 100)
    } else {
        0
    };
    let border_p50 = if stats.border_total > 0 {
        histogram_percentile(&stats.border_hist, stats.border_total, 50, 100) as usize
    } else {
        0
    };
    let border_p90 = if stats.border_total > 0 {
        histogram_percentile(&stats.border_hist, stats.border_total, 90, 100)
    } else {
        0
    };
    let uniform_off_white_border = stats.border_total > 0
        && border_already_white.saturating_mul(100) < stats.border_total.saturating_mul(5)
        && stats.border_neutral_count.saturating_mul(100) >= stats.border_total.saturating_mul(80)
        && stats.border_neutral_chroma <= 18.0
        && border_p10 >= 220
        && (225..=248).contains(&border_p50)
        && border_p90 <= 249
        && border_p90.saturating_sub(border_p10) <= 10;
    let white_point = if (already_white.saturating_mul(100) < total.saturating_mul(5)
        && stats.border_total > 0
        && stats.border_neutral_count.saturating_mul(100) >= stats.border_total.saturating_mul(65)
        && stats.border_neutral_chroma <= 24.0)
        || uniform_off_white_border
    {
        if (205..=248).contains(&border_p50) {
            let min_k = border_p50.saturating_sub(4).max(205);
            let thresh = (stats.border_hist[border_p50] / 6).max(1);
            let mut wp = border_p50;
            for k in (min_k..border_p50).rev() {
                if stats.border_hist[k] >= thresh {
                    wp = k;
                } else {
                    break;
                }
            }
            wp as u8
        } else {
            255
        }
    } else {
        255
    };

    enforce_level_span(black_point, white_point)
}
