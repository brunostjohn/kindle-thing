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
#[allow(clippy::too_many_arguments)]
fn find_horizontal_margins<const CH: usize>(
    raw: &[u8],
    w: u32,
    bx0: u32,
    bx1: u32,
    top: u32,
    bottom: u32,
    max_col_outliers: u32,
    is_margin_px: impl Fn(&[u8]) -> bool,
) -> Option<(u32, u32)> {
    let row_stride = (w as usize) * CH;
    let right_limit = bx1.min(w.saturating_sub(1));

    let mut left = bx0;
    'left_scan: while left <= right_limit {
        let strip_w = ((right_limit - left + 1) as usize).min(32);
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

    if left > right_limit {
        return None;
    }

    let mut right = right_limit;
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

/// Strip narrow asymmetric solid-black scanner-lid edges (`<= 4%` of page dimension, `luma <= 24`,
/// low chroma) independently on any of the 4 sides BEFORE normal light/dark margin trimming so a
/// single dark scanner edge never blocks white-margin cropping on scanned tankōbon / comic pages.
fn find_asymmetric_black_scanner_edges<const CH: usize>(
    raw: &[u8],
    w: u32,
    h: u32,
) -> (u32, u32, u32, u32) {
    let w_usize = w as usize;
    let h_usize = h as usize;
    let stride = w_usize * CH;
    let max_x = ((w * 4) / 100).max(2).min(w / 8);
    let max_y = ((h * 4) / 100).max(2).min(h / 8);

    let is_dark_px = |px: &[u8]| -> bool {
        if CH == 1 {
            px[0] <= 24
        } else {
            let (l, c) = pixel_luma_chroma(Rgb([px[0], px[1], px[2]]));
            l <= 24 && c <= 20
        }
    };
    let row_is_black = |y: u32| -> bool {
        let row = &raw[(y as usize) * stride..(y as usize + 1) * stride];
        let step = (w_usize / 128).max(1);
        let (mut bad, mut tot) = (0usize, 0usize);
        for x in (0..w_usize).step_by(step) {
            tot += 1;
            if !is_dark_px(&row[x * CH..(x + 1) * CH]) {
                bad += 1;
            }
        }
        tot > 0 && bad * 100 <= tot * 5
    };
    let col_is_black = |x: u32| -> bool {
        let step = (h_usize / 128).max(1);
        let (mut bad, mut tot) = (0usize, 0usize);
        let x_off = (x as usize) * CH;
        for y in (0..h_usize).step_by(step) {
            tot += 1;
            if !is_dark_px(&raw[y * stride + x_off..y * stride + x_off + CH]) {
                bad += 1;
            }
        }
        tot > 0 && bad * 100 <= tot * 5
    };

    let mut top = 0u32;
    while top < max_y && row_is_black(top) {
        top += 1;
    }
    if top == max_y {
        top = 0; // dark full-bleed artwork, not a narrow scanner strip
    }
    let mut bot = 0u32;
    while bot < max_y && row_is_black(h - 1 - bot) {
        bot += 1;
    }
    if bot == max_y {
        bot = 0;
    }
    let mut left = 0u32;
    while left < max_x && col_is_black(left) {
        left += 1;
    }
    if left == max_x {
        left = 0;
    }
    let mut right = 0u32;
    while right < max_x && col_is_black(w - 1 - right) {
        right += 1;
    }
    if right == max_x {
        right = 0;
    }
    (left, top, w - 1 - right, h - 1 - bot)
}

/// In the outer 7% top/bottom margin bands, ignore tiny isolated page-number or magazine-header
/// clusters (`<= 5%` of page width, separated from main art by a clean margin gap) so `"142"` at
/// the bottom of a manga/comic page doesn't trap a large empty border.
fn skip_outer_margin_page_numbers(
    h: u32,
    w: u32,
    top: &mut u32,
    bottom: &mut u32,
    row_outlier_span: impl Fn(u32) -> Option<u32>,
    row_is_margin: impl Fn(u32) -> bool,
) {
    let band = (h * 7) / 100;
    let max_span = (w * 5) / 100;
    if band < 8 || max_span < 4 {
        return;
    }
    if *top < band {
        let mut y = *top;
        let mut saw_small = false;
        while y < band && y < *bottom {
            if row_is_margin(y) {
                if saw_small {
                    let mut gap = y;
                    while gap < *bottom && row_is_margin(gap) {
                        gap += 1;
                    }
                    if gap - y >= 4 {
                        *top = gap;
                    }
                    break;
                }
                y += 1;
            } else if row_outlier_span(y).is_some_and(|s| s <= max_span) {
                saw_small = true;
                y += 1;
            } else {
                break;
            }
        }
    }
    let bot_limit = h.saturating_sub(band);
    if *bottom > bot_limit {
        let mut y = *bottom;
        let mut saw_small = false;
        while y > bot_limit && y > *top {
            if row_is_margin(y) {
                if saw_small {
                    let mut gap = y;
                    while gap > *top && row_is_margin(gap) {
                        gap -= 1;
                    }
                    if y - gap >= 4 {
                        *bottom = gap;
                    }
                    break;
                }
                y -= 1;
            } else if row_outlier_span(y).is_some_and(|s| s <= max_span) {
                saw_small = true;
                y -= 1;
            } else {
                break;
            }
        }
    }
}

/// Generic RGB (`CH = 3`) / Grayscale (`CH = 1`) crop-box finder: strips narrow asymmetric black
/// scanner-lid strips first, skips isolated outer-margin page numbers, and guards against over-crop.
fn compute_crop_box<const CH: usize>(
    raw: &[u8],
    w: u32,
    h: u32,
    row_is_margin_simd: impl Fn(&[u8], bool, u32) -> bool,
) -> Option<(u32, u32, u32, u32)> {
    if w < 64 || h < 64 {
        return None;
    }
    let w_usize = w as usize;
    let stride = w_usize * CH;
    let (bx0, by0, bx1, by1) = find_asymmetric_black_scanner_edges::<CH>(raw, w, h);
    let stripped_black = bx0 > 0 || by0 > 0 || bx1 < w - 1 || by1 < h - 1;

    let corner_lc = |x: u32, y: u32| -> (u8, u8) {
        let o = (y as usize) * stride + (x as usize) * CH;
        if CH == 1 {
            (raw[o], 0)
        } else {
            pixel_luma_chroma(Rgb([raw[o], raw[o + 1], raw[o + 2]]))
        }
    };
    let corners = [
        corner_lc(bx0, by0),
        corner_lc(bx1, by0),
        corner_lc(bx0, by1),
        corner_lc(bx1, by1),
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
    } else if stripped_black {
        return Some((bx0, by0, bx1 - bx0 + 1, by1 - by0 + 1));
    } else {
        return None;
    };

    let is_margin_px = |px: &[u8]| -> bool {
        if CH == 1 {
            if is_light { px[0] >= 224 } else { px[0] <= 32 }
        } else {
            let (l, c) = pixel_luma_chroma(Rgb([px[0], px[1], px[2]]));
            c <= 28 && if is_light { l >= 224 } else { l <= 32 }
        }
    };

    let max_row_outliers = (w * 8) / 1000;
    let row_is_margin = |y: u32| -> bool {
        let row = &raw[(y as usize) * stride + (bx0 as usize) * CH
            ..(y as usize) * stride + (bx1 as usize + 1) * CH];
        row_is_margin_simd(row, is_light, max_row_outliers)
    };
    let row_outlier_span = |y: u32| -> Option<u32> {
        let row = &raw[(y as usize) * stride..(y as usize + 1) * stride];
        let (mut first, mut last) = (None, 0u32);
        for x in bx0..=bx1 {
            let o = (x as usize) * CH;
            if !is_margin_px(&row[o..o + CH]) {
                if first.is_none() {
                    first = Some(x);
                }
                last = x;
            }
        }
        first.map(|f| last - f + 1)
    };

    let mut top = by0;
    while top <= by1 && row_is_margin(top) {
        top += 1;
    }
    if top > by1 {
        return None;
    }
    let mut bottom = by1;
    while bottom > top && row_is_margin(bottom) {
        bottom -= 1;
    }
    if is_light {
        skip_outer_margin_page_numbers(
            h,
            w,
            &mut top,
            &mut bottom,
            row_outlier_span,
            row_is_margin,
        );
    }

    let col_h = bottom - top + 1;
    let max_col_outliers = (col_h * 8) / 1000;
    let (left, right) = find_horizontal_margins::<CH>(
        raw,
        w,
        bx0,
        bx1,
        top,
        bottom,
        max_col_outliers,
        is_margin_px,
    )?;
    let pad = 2u32;
    let x0 = left.max(bx0).saturating_sub(pad).max(bx0);
    let y0 = top.saturating_sub(pad).max(by0);
    let x1 = (right.min(bx1) + pad).min(bx1);
    let y1 = (bottom + pad).min(by1);
    let nw = x1 - x0 + 1;
    let nh = y1 - y0 + 1;

    let orig_area = (w as u64) * (h as u64);
    let new_area = (nw as u64) * (nh as u64);
    if nw < 64
        || nh < 64
        || new_area * 100 < orig_area * 40
        || (!stripped_black && nw * 100 > w * 98 && nh * 100 > h * 98)
    {
        return None;
    }
    Some((x0, y0, nw, nh))
}

/// Conservatively trim uniform white or black outer margins while protecting artwork,
/// dust specks, and mostly blank pages. Returns `(image, cropped)`.
pub fn crop_page_margins(rgb: RgbImage) -> (RgbImage, bool) {
    let (w, h) = rgb.dimensions();
    let Some((x0, y0, nw, nh)) =
        compute_crop_box::<3>(rgb.as_raw(), w, h, crate::simd::row_is_margin_rgb_simd)
    else {
        return (rgb, false);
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
    let Some((x0, y0, nw, nh)) =
        compute_crop_box::<1>(gray.as_raw(), w, h, crate::simd::row_is_margin_luma_simd)
    else {
        return (gray, false);
    };
    let mut raw = gray.into_raw();
    crop_raw_in_place::<1>(&mut raw, w, x0, y0, nw, nh);
    (
        GrayImage::from_raw(nw, nh, raw).expect("valid in-place cropped Gray dimensions"),
        true,
    )
}
