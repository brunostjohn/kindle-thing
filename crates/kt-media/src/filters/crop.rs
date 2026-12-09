//! Conservative automatic outer margin cropping for RGB and 8-bit grayscale comic pages.

use image::{GrayImage, Rgb, RgbImage};

#[inline]
fn pixel_luma_chroma(p: Rgb<u8>) -> (u8, u8) {
    let [r, g, b] = p.0;
    let luma = ((77u32 * r as u32 + 150 * g as u32 + 29 * b as u32 + 128) >> 8) as u8;
    let chroma = r.max(g).max(b) - r.min(g).min(b);
    (luma, chroma)
}

/// Compact a cropped rectangle `(x0, y0, nw, nh)` in-place inside `raw` using `copy_within` +
/// `truncate` (zero extra image allocation).
fn crop_raw_in_place<const CH: usize>(
    raw: &mut Vec<u8>,
    w: u32,
    x0: u32,
    y0: u32,
    nw: u32,
    nh: u32,
) {
    let src_stride = (w as usize) * CH;
    let dst_stride = (nw as usize) * CH;
    let x_off = (x0 as usize) * CH;
    let y0_usize = y0 as usize;
    let nh_usize = nh as usize;

    if nw == w {
        let start = y0_usize * src_stride;
        let len = nh_usize * src_stride;
        if start > 0 {
            raw.copy_within(start..start + len, 0);
        }
    } else {
        for dy in 0..nh_usize {
            let src_start = (y0_usize + dy) * src_stride + x_off;
            let dst_start = dy * dst_stride;
            if dst_start != src_start {
                raw.copy_within(src_start..src_start + dst_stride, dst_start);
            }
        }
    }
    raw.truncate(nh_usize * dst_stride);
}

/// Scan left/right margins in cache-friendly 32-column horizontal strips (`[u32; 32]` outlier
/// counts + `u32` active mask) so each row reads 1–2 contiguous cache lines instead of striding
/// across the full image per column.
fn find_horizontal_margins<const CH: usize>(
    raw: &[u8],
    w: u32,
    top: u32,
    bottom: u32,
    max_col_outliers: u32,
    is_margin_px: impl Fn(&[u8]) -> bool,
) -> Option<(u32, u32)> {
    let row_stride = (w as usize) * CH;

    let mut left = 0u32;
    'left_scan: while left < w {
        let strip_w = ((w - left) as usize).min(32);
        let mut outliers = [0u32; 32];
        let mut active_mask: u32 = if strip_w == 32 {
            u32::MAX
        } else {
            (1u32 << strip_w) - 1
        };
        let x_base = (left as usize) * CH;

        for y in top..=bottom {
            let check_w = active_mask.trailing_ones() as usize;
            if check_w == 0 {
                break 'left_scan;
            }
            let row_start = (y as usize) * row_stride + x_base;
            let strip = &raw[row_start..row_start + check_w * CH];
            for (i, px) in strip.as_chunks::<CH>().0.iter().enumerate() {
                if !is_margin_px(px.as_slice()) {
                    outliers[i] += 1;
                    if outliers[i] > max_col_outliers {
                        active_mask &= !(1u32 << i);
                    }
                }
            }
        }

        let margin_cols = active_mask.trailing_ones() as usize;
        left += margin_cols as u32;
        if margin_cols < strip_w {
            break;
        }
    }

    if left >= w {
        return None;
    }

    let mut right = w - 1;
    'right_scan: while right > left {
        let avail = (right - left) as usize;
        let strip_w = avail.min(32);
        let x_start = (right as usize) + 1 - strip_w;
        let mut outliers = [0u32; 32];
        // Bit 0 tracks `right` (`idx = strip_w - 1`), bit k tracks `right - k`.
        let mut active_mask: u32 = if strip_w == 32 {
            u32::MAX
        } else {
            (1u32 << strip_w) - 1
        };

        for y in top..=bottom {
            let check_w = active_mask.trailing_ones() as usize;
            if check_w == 0 {
                break 'right_scan;
            }
            let start_i = strip_w - check_w;
            let row_start = (y as usize) * row_stride + (x_start + start_i) * CH;
            let strip = &raw[row_start..row_start + check_w * CH];
            for (off_i, px) in strip.as_chunks::<CH>().0.iter().enumerate() {
                let idx = start_i + off_i;
                if !is_margin_px(px.as_slice()) {
                    outliers[idx] += 1;
                    if outliers[idx] > max_col_outliers {
                        active_mask &= !(1u32 << (strip_w - 1 - idx));
                    }
                }
            }
        }

        let margin_cols = active_mask.trailing_ones() as usize;
        right -= margin_cols as u32;
        if margin_cols < strip_w {
            break;
        }
    }

    Some((left, right))
}

/// Conservatively trim uniform white or black outer margins while protecting artwork,
/// dust specks, and mostly blank pages. Returns `(image, cropped)`.
pub fn crop_page_margins(rgb: RgbImage) -> (RgbImage, bool) {
    let (w, h) = rgb.dimensions();
    if w < 64 || h < 64 {
        return (rgb, false);
    }

    let corners = [
        pixel_luma_chroma(*rgb.get_pixel(0, 0)),
        pixel_luma_chroma(*rgb.get_pixel(w - 1, 0)),
        pixel_luma_chroma(*rgb.get_pixel(0, h - 1)),
        pixel_luma_chroma(*rgb.get_pixel(w - 1, h - 1)),
    ];
    let light_corners = corners
        .iter()
        .filter(|&&(l, c)| l >= 228 && c <= 24)
        .count();
    let dark_corners = corners.iter().filter(|&&(l, c)| l <= 28 && c <= 24).count();

    let is_light = if light_corners >= 3 {
        true
    } else if dark_corners >= 3 {
        false
    } else {
        return (rgb, false);
    };

    let is_margin_rgb = |r: u8, g: u8, b: u8| -> bool {
        let (l, c) = pixel_luma_chroma(Rgb([r, g, b]));
        if c > 28 {
            return false;
        }
        if is_light { l >= 224 } else { l <= 32 }
    };

    let (x0, y0, nw, nh) = {
        let raw = rgb.as_raw();
        let w_usize = w as usize;
        let row_stride = w_usize * 3;
        let max_row_outliers = (w * 8) / 1000; // <= 0.8% scanner dust tolerance

        let row_is_margin = |y: u32| -> bool {
            let mut outliers = 0u32;
            let row = &raw[(y as usize) * row_stride..(y as usize + 1) * row_stride];
            for px in row.as_chunks::<3>().0 {
                if !is_margin_rgb(px[0], px[1], px[2]) {
                    outliers += 1;
                    if outliers > max_row_outliers {
                        return false;
                    }
                }
            }
            true
        };

        let mut top = 0u32;
        while top < h && row_is_margin(top) {
            top += 1;
        }
        if top >= h {
            return (rgb, false);
        }

        let mut bottom = h - 1;
        while bottom > top && row_is_margin(bottom) {
            bottom -= 1;
        }

        let col_h = bottom - top + 1;
        let max_col_outliers = (col_h * 8) / 1000;
        let Some((left, right)) =
            find_horizontal_margins::<3>(raw, w, top, bottom, max_col_outliers, |px| {
                is_margin_rgb(px[0], px[1], px[2])
            })
        else {
            return (rgb, false);
        };

        // Add 2px breathing pad so panel ink never gets shaved
        let pad = 2u32;
        let x0 = left.saturating_sub(pad);
        let y0 = top.saturating_sub(pad);
        let x1 = (right + pad).min(w - 1);
        let y1 = (bottom + pad).min(h - 1);
        let nw = x1 - x0 + 1;
        let nh = y1 - y0 + 1;

        // Guard: keep at least 40% of page area (protects minimal/blank splash pages)
        // and skip negligible trims (< 2% saved on both axes).
        let orig_area = (w as u64) * (h as u64);
        let new_area = (nw as u64) * (nh as u64);
        if nw < 64
            || nh < 64
            || new_area * 100 < orig_area * 40
            || (nw * 100 > w * 98 && nh * 100 > h * 98)
        {
            return (rgb, false);
        }
        (x0, y0, nw, nh)
    };

    let mut raw = rgb.into_raw();
    crop_raw_in_place::<3>(&mut raw, w, x0, y0, nw, nh);
    (
        RgbImage::from_raw(nw, nh, raw).expect("valid in-place cropped RGB dimensions"),
        true,
    )
}

/// 1-channel grayscale variant of [`crop_page_margins`] for native `GrayImage` pipelines.
pub fn crop_page_margins_luma(gray: GrayImage) -> (GrayImage, bool) {
    let (w, h) = gray.dimensions();
    if w < 64 || h < 64 {
        return (gray, false);
    }

    let corners = [
        gray.get_pixel(0, 0).0[0],
        gray.get_pixel(w - 1, 0).0[0],
        gray.get_pixel(0, h - 1).0[0],
        gray.get_pixel(w - 1, h - 1).0[0],
    ];
    let light_corners = corners.iter().filter(|&&l| l >= 228).count();
    let dark_corners = corners.iter().filter(|&&l| l <= 28).count();

    let is_light = if light_corners >= 3 {
        true
    } else if dark_corners >= 3 {
        false
    } else {
        return (gray, false);
    };

    let is_margin_luma = |v: u8| -> bool { if is_light { v >= 224 } else { v <= 32 } };

    let (x0, y0, nw, nh) = {
        let raw = gray.as_raw();
        let row_stride = w as usize;
        let max_row_outliers = (w * 8) / 1000;

        let row_is_margin = |y: u32| -> bool {
            let mut outliers = 0u32;
            let row = &raw[(y as usize) * row_stride..(y as usize + 1) * row_stride];
            for &v in row {
                if !is_margin_luma(v) {
                    outliers += 1;
                    if outliers > max_row_outliers {
                        return false;
                    }
                }
            }
            true
        };

        let mut top = 0u32;
        while top < h && row_is_margin(top) {
            top += 1;
        }
        if top >= h {
            return (gray, false);
        }

        let mut bottom = h - 1;
        while bottom > top && row_is_margin(bottom) {
            bottom -= 1;
        }

        let col_h = bottom - top + 1;
        let max_col_outliers = (col_h * 8) / 1000;
        let Some((left, right)) =
            find_horizontal_margins::<1>(raw, w, top, bottom, max_col_outliers, |px| {
                is_margin_luma(px[0])
            })
        else {
            return (gray, false);
        };

        let pad = 2u32;
        let x0 = left.saturating_sub(pad);
        let y0 = top.saturating_sub(pad);
        let x1 = (right + pad).min(w - 1);
        let y1 = (bottom + pad).min(h - 1);
        let nw = x1 - x0 + 1;
        let nh = y1 - y0 + 1;

        let orig_area = (w as u64) * (h as u64);
        let new_area = (nw as u64) * (nh as u64);
        if nw < 64
            || nh < 64
            || new_area * 100 < orig_area * 40
            || (nw * 100 > w * 98 && nh * 100 > h * 98)
        {
            return (gray, false);
        }
        (x0, y0, nw, nh)
    };

    let mut raw = gray.into_raw();
    crop_raw_in_place::<1>(&mut raw, w, x0, y0, nw, nh);
    (
        GrayImage::from_raw(nw, nh, raw).expect("valid in-place cropped Gray dimensions"),
        true,
    )
}
