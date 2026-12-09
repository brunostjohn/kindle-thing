//! Top-level comic and manga scan cleanup entrypoints (RGB, RGB-extract-luma, and 8-bit luma).

use super::{
    scan_color::{classify_scan_color, detect_color_interior_levels},
    scan_flatten::{apply_levels_color_rgb, flatten_uneven_paper_luma},
    scan_hist::{
        ScanCleanReport, build_levels_lut, compute_luma_hists, detect_scan_levels,
        histogram_percentile, rgb_luma,
    },
};
use image::RgbImage;

fn clean_comic_scan_rgb_core(
    rgb: &mut RgbImage,
    is_cover: bool,
    extract_luma: bool,
) -> (ScanCleanReport, Option<Vec<u8>>) {
    let (w, h) = rgb.dimensions();
    if w < 16 || h < 16 {
        return (ScanCleanReport::default(), None);
    }
    let Some(pixel_count) = (w as usize).checked_mul(h as usize) else {
        return (ScanCleanReport::default(), None);
    };
    if pixel_count.checked_mul(3) != Some(rgb.as_raw().len()) {
        return (ScanCleanReport::default(), None);
    }

    let stats = classify_scan_color(rgb);
    if is_cover && !stats.is_monochrome_scan {
        return (ScanCleanReport::default(), None);
    }

    // Guard solid / uniform pages before any flattening, leveling, or tint neutralization.
    let p01 = histogram_percentile(&stats.hist, stats.total, 1, 100);
    let p99 = histogram_percentile(&stats.hist, stats.total, 99, 100);
    if p99.saturating_sub(p01) < 24 {
        return (ScanCleanReport::default(), None);
    }

    if stats.is_monochrome_scan {
        let w_usize = w as usize;
        let h_usize = h as usize;

        // Check `already_white`, `detect_scan_levels`, and `needs_neutralize` BEFORE allocating
        // `luma` so pristine digital B&W pages do zero allocations and zero extra pixel passes.
        let already_white: u64 = stats.hist[250..=255].iter().sum();
        let can_flatten =
            w_usize >= 128 && h_usize >= 128 && already_white.saturating_mul(4) < stats.total;
        let needs_neutralize = stats.paper_chroma >= 6.0 || stats.dark_chroma >= 5.0;

        let precomputed_levels = if !can_flatten {
            let levels = detect_scan_levels(
                &stats.hist,
                stats.total,
                &stats.border_hist,
                stats.border_total,
            );
            let needs_levels = levels.0 > 0 || levels.1 < 255;
            if !needs_levels && !needs_neutralize {
                return (ScanCleanReport::default(), None);
            }
            Some(levels)
        } else {
            None
        };

        let mut luma: Vec<u8> = rgb
            .as_raw()
            .as_chunks::<3>()
            .0
            .iter()
            .map(|&[r, g, b]| rgb_luma(r, g, b))
            .collect();

        let (flattened, black_point, white_point) = if let Some((bp, wp)) = precomputed_levels {
            (false, bp, wp)
        } else {
            let flattened =
                flatten_uneven_paper_luma(&mut luma, w_usize, h_usize, &stats.hist, stats.total);
            let (bp, wp) = if flattened {
                let (new_hist, new_border_hist, new_border_total) =
                    compute_luma_hists(&luma, w_usize, h_usize);
                detect_scan_levels(&new_hist, stats.total, &new_border_hist, new_border_total)
            } else {
                detect_scan_levels(
                    &stats.hist,
                    stats.total,
                    &stats.border_hist,
                    stats.border_total,
                )
            };
            (flattened, bp, wp)
        };

        let needs_levels = black_point > 0 || white_point < 255;
        if !flattened && !needs_levels && !needs_neutralize {
            return (ScanCleanReport::default(), None);
        }

        let lut = if needs_levels {
            Some(build_levels_lut(black_point, white_point))
        } else {
            None
        };

        if extract_luma && !is_cover {
            let mut leveled = false;
            if let Some(table) = lut.as_ref() {
                for px in &mut luma {
                    let v = table[*px as usize];
                    if v != *px {
                        *px = v;
                        leveled = true;
                    }
                }
            }
            let changed = flattened || leveled || needs_neutralize;
            if !changed {
                return (ScanCleanReport::default(), None);
            }
            return (
                ScanCleanReport {
                    modified: true,
                    neutralized_monochrome: true,
                    black_point,
                    white_point,
                    flattened_background: flattened,
                },
                Some(luma),
            );
        }

        let mut changed = false;
        let raw: &mut [u8] = rgb.as_mut();
        for (px, &y) in raw.as_chunks_mut::<3>().0.iter_mut().zip(luma.iter()) {
            let v = lut.as_ref().map_or(y, |table| table[y as usize]);
            if px[0] != v || px[1] != v || px[2] != v {
                px[0] = v;
                px[1] = v;
                px[2] = v;
                changed = true;
            }
        }

        return (
            ScanCleanReport {
                modified: changed,
                neutralized_monochrome: changed,
                black_point,
                white_point,
                flattened_background: flattened,
            },
            None,
        );
    }

    // True-color interior path (`!is_monochrome_scan && !is_cover`).
    let (black_point, white_point) = detect_color_interior_levels(&stats);
    if black_point == 0 && white_point == 255 {
        return (ScanCleanReport::default(), None);
    }

    let modified = apply_levels_color_rgb(rgb, black_point, white_point);
    (
        ScanCleanReport {
            modified,
            neutralized_monochrome: false,
            black_point,
            white_point,
            flattened_background: false,
        },
        None,
    )
}

/// Clean an RGB comic or manga page by restoring washed-out CMYK/scan blacks, whitening
/// muddy/off-white/yellowed paper, and flattening uneven gutter illumination while strictly
/// preserving full-color covers, painted artwork, vivid color accents, screentones, and night scenes.
pub fn clean_comic_scan_rgb(rgb: &mut RgbImage, is_cover: bool) -> ScanCleanReport {
    clean_comic_scan_rgb_core(rgb, is_cover, false).0
}

/// Same scan cleanup as [`clean_comic_scan_rgb`], except when `!is_cover` and the page is
/// classified monochrome/neutralized, returns `Some(luma)` directly without writing `[v, v, v]`
/// back into `rgb` so downstream grayscale pipelines avoid a redundant RGB writeback + re-conversion.
pub fn clean_comic_scan_rgb_extract_luma(
    rgb: &mut RgbImage,
    is_cover: bool,
) -> (ScanCleanReport, Option<Vec<u8>>) {
    clean_comic_scan_rgb_core(rgb, is_cover, true)
}

/// Clean an 8-bit grayscale comic or manga page by flattening uneven scanner/gutter paper
/// illumination and restoring washed-out blacks or off-white paper while preserving screentones,
/// pristine pages, solid pages, and dark/night scenes.
pub fn clean_comic_scan_luma(luma: &mut [u8], width: u32, height: u32) -> ScanCleanReport {
    if width < 16 || height < 16 {
        return ScanCleanReport::default();
    }
    let (w, h) = (width as usize, height as usize);
    let Some(pixel_count) = w.checked_mul(h) else {
        return ScanCleanReport::default();
    };
    if luma.len() != pixel_count {
        return ScanCleanReport::default();
    }

    let total = pixel_count as u64;
    let (hist, border_hist, border_total) = compute_luma_hists(luma, w, h);

    let p01 = histogram_percentile(&hist, total, 1, 100);
    let p99 = histogram_percentile(&hist, total, 99, 100);
    if p99.saturating_sub(p01) < 24 {
        return ScanCleanReport::default();
    }

    let flattened = flatten_uneven_paper_luma(luma, w, h, &hist, total);

    let (black_point, white_point, active_hist) = if flattened {
        let (new_hist, new_border_hist, new_border_total) = compute_luma_hists(luma, w, h);
        let (bp, wp) = detect_scan_levels(&new_hist, total, &new_border_hist, new_border_total);
        (bp, wp, new_hist)
    } else {
        let (bp, wp) = detect_scan_levels(&hist, total, &border_hist, border_total);
        (bp, wp, hist)
    };

    let mut leveled = false;
    if black_point > 0 || white_point < 255 {
        let lut = build_levels_lut(black_point, white_point);
        leveled = active_hist
            .iter()
            .enumerate()
            .any(|(v, &c)| c > 0 && lut[v] != v as u8);
        if leveled {
            for px in luma.iter_mut() {
                *px = lut[*px as usize];
            }
        }
    }

    ScanCleanReport {
        modified: flattened || leveled,
        neutralized_monochrome: false,
        black_point,
        white_point,
        flattened_background: flattened,
    }
}
