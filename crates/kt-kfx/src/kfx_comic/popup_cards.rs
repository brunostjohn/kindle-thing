use super::{
    ComicTextPopup,
    popup_render::{
        PopupRasterScratch, fill_rgb_rect, flatten_kvg_glyph_rings_into, normalize_popup_char,
        rasterize_rings_nonzero_fast, stix_ascii_glyph_cache, wrap_popup_text_stix,
    },
};
use image::RgbImage;
use kt_kvg::kvg_math_font::{STIX_TO_KVG, lookup_math_glyph};
use kt_media::{
    filters::downsample_2x_triangle_rgb_exact, images::encode_opaque_jpeg_rgb, panels::PanelRect,
};

/// Render a `ComicTextPopup` into a crisp, 2x-supersampled anti-aliased editorial JPEG card
/// using authentic filled STIX Two vector serif outlines (`kvg_math_font`), matching Amazon's
/// `TargetPanelPopupTransformer` (`com.amazon.adapter.common.l.a.V` — rasterized popup image
/// inside a 3-level `$439 -> [$270 backdrop, $270 clip -> $271]` required by KRF4's
/// `OrdinalPageStateSet::parseRegion`).
pub(super) fn render_popup_card_jpeg(popup: &ComicTextPopup) -> Option<(Vec<u8>, u32, u32)> {
    let text = popup.text.trim();
    if text.is_empty() {
        return None;
    }

    let card_w: u32 = 920;
    let pad_x: f64 = 56.0;
    let pad_top: f64 = 58.0;
    let pad_bottom: f64 = 52.0;
    let max_text_w = (card_w as f64) - 2.0 * pad_x;

    let mut chosen_font = 38.0f64;
    let mut lines = wrap_popup_text_stix(text, chosen_font, max_text_w);
    for &candidate in &[34.0f64, 30.0, 26.0] {
        if lines.len() <= 7 {
            break;
        }
        chosen_font = candidate;
        lines = wrap_popup_text_stix(text, chosen_font, max_text_w);
    }

    let line_h = (chosen_font * 1.42).round();
    let ascender = chosen_font * 0.74;
    let text_block_h = if lines.is_empty() {
        line_h
    } else {
        (lines.len() as f64 - 1.0) * line_h + chosen_font * 1.15
    };
    let raw_h = (pad_top + text_block_h + pad_bottom).round() as u32;
    let card_h = (raw_h.clamp(280, 1240) + 1) & !1;

    let ss_w = card_w * 2;
    let ss_h = card_h * 2;

    let bg_r = ((popup.bg_argb >> 16) & 0xFF) as u8;
    let bg_g = ((popup.bg_argb >> 8) & 0xFF) as u8;
    let bg_b = (popup.bg_argb & 0xFF) as u8;
    let bg_rgb = if bg_r == 255 && bg_g == 255 && bg_b == 255 {
        image::Rgb([255, 253, 247])
    } else {
        image::Rgb([bg_r, bg_g, bg_b])
    };
    let fg_rgb = [
        ((popup.fg_argb >> 16) & 0xFF) as u8,
        ((popup.fg_argb >> 8) & 0xFF) as u8,
        (popup.fg_argb & 0xFF) as u8,
    ];
    let border_rgb = [30u8, 41, 59];
    let accent_rgb = [30u8, 58, 138];
    let hairline_rgb = [203u8, 213, 225];

    let mut canvas = RgbImage::from_pixel(ss_w, ss_h, bg_rgb);

    let bw = 8u32;
    fill_rgb_rect(&mut canvas, 0, 0, ss_w, bw, border_rgb);
    fill_rgb_rect(&mut canvas, 0, ss_h - bw, ss_w, ss_h, border_rgb);
    fill_rgb_rect(&mut canvas, 0, bw, bw, ss_h - bw, border_rgb);
    fill_rgb_rect(&mut canvas, ss_w - bw, bw, ss_w, ss_h - bw, border_rgb);

    fill_rgb_rect(
        &mut canvas,
        bw,
        bw,
        ss_w - bw,
        (bw + 16).min(ss_h - bw),
        accent_rgb,
    );

    let inset = bw + 24;
    if ss_w > inset * 2 + 4 && ss_h > inset * 2 + 24 {
        let top_in = bw + 32;
        let bot_in = ss_h - inset;
        let left_in = inset;
        let right_in = ss_w - inset;
        fill_rgb_rect(
            &mut canvas,
            left_in,
            top_in,
            right_in,
            top_in + 2,
            hairline_rgb,
        );
        fill_rgb_rect(
            &mut canvas,
            left_in,
            bot_in - 2,
            right_in,
            bot_in,
            hairline_rgb,
        );
        fill_rgb_rect(
            &mut canvas,
            left_in,
            top_in,
            left_in + 2,
            bot_in,
            hairline_rgb,
        );
        fill_rgb_rect(
            &mut canvas,
            right_in - 2,
            top_in,
            right_in,
            bot_in,
            hairline_rgb,
        );
    }

    let inner_top = (bw + 32) as f64 / 2.0;
    let inner_bot = (ss_h - inset) as f64 / 2.0;
    let start_y = inner_top + ((inner_bot - inner_top - text_block_h).max(16.0) * 0.5);

    let font_ss = chosen_font * 2.0;
    let kvg_scale = font_ss / (1000.0 * STIX_TO_KVG);
    let space_adv_ss = 260.0 * (font_ss / 1000.0);
    let ascii_cache = stix_ascii_glyph_cache();
    let mut scratch = PopupRasterScratch::new();

    for (line_idx, line) in lines.iter().enumerate() {
        let baseline_ss = (start_y + ascender + (line_idx as f64) * line_h) * 2.0;
        let mut pen_x = pad_x * 2.0;
        for ch in line.chars() {
            if ch.is_whitespace() {
                pen_x += space_adv_ss;
                continue;
            }
            if ch.is_ascii() {
                if let Some((adv, ref path)) = ascii_cache[ch as usize] {
                    flatten_kvg_glyph_rings_into(
                        path,
                        pen_x,
                        baseline_ss,
                        kvg_scale,
                        &mut scratch.points,
                        &mut scratch.ring_ranges,
                    );
                    rasterize_rings_nonzero_fast(
                        &mut canvas,
                        &scratch.points,
                        &scratch.ring_ranges,
                        &mut scratch.scan_bins,
                        fg_rgb,
                    );
                    pen_x += (adv.max(180) as f64) * (font_ss / 1000.0);
                } else {
                    pen_x += space_adv_ss * 1.4;
                }
            } else {
                let mapped = normalize_popup_char(ch);
                if let Some((glyph, _)) = lookup_math_glyph(mapped, false) {
                    let path = glyph.to_kvg_path();
                    flatten_kvg_glyph_rings_into(
                        &path,
                        pen_x,
                        baseline_ss,
                        kvg_scale,
                        &mut scratch.points,
                        &mut scratch.ring_ranges,
                    );
                    rasterize_rings_nonzero_fast(
                        &mut canvas,
                        &scratch.points,
                        &scratch.ring_ranges,
                        &mut scratch.scan_bins,
                        fg_rgb,
                    );
                    pen_x += (glyph.adv.max(180) as f64) * (font_ss / 1000.0);
                } else {
                    pen_x += space_adv_ss * 1.4;
                }
            }
        }
    }

    let final_img = downsample_2x_triangle_rgb_exact(&canvas);
    let jpg = encode_opaque_jpeg_rgb(&final_img, 92).ok()?;
    Some((jpg, card_w, card_h))
}

/// Crop a `DetectedPanel` from a fixed-layout page image into a standalone crisp framed JPEG card
/// (`e_panel_{n}`) for `PopupPanelReadingViewController` (`TEXT_POPUP_EXPERIENCE`).
///
/// Kindle's `PopupPanelPageViewController` (`YJPageInflater::inflatePanelsToViews`) renders each
/// `$439` popup overlay with positive `(0, 0)` inner image offsets and mispositions or clips away
/// negative `top`/`left` crop offsets on lower panels. Pre-cropping panel cards with `(0, 0)` inner
/// offsets guarantees every image panel pops up dead-centered and unclipped alongside text popups.
pub(super) fn crop_panel_popup_jpeg(
    page_rgb: &RgbImage,
    rect: PanelRect,
) -> Option<(Vec<u8>, u32, u32)> {
    let (pw, ph) = page_rgb.dimensions();
    if pw == 0 || ph == 0 || rect.width == 0 || rect.height == 0 {
        return None;
    }
    let x0 = rect.x.min(pw.saturating_sub(1));
    let y0 = rect.y.min(ph.saturating_sub(1));
    let cw = rect.width.min(pw.saturating_sub(x0)).max(1);
    let ch = rect.height.min(ph.saturating_sub(y0)).max(1);
    let border = 4u32;
    let out_w = cw + border * 2;
    let out_h = ch + border * 2;
    let mut framed = RgbImage::from_pixel(out_w, out_h, image::Rgb([30, 41, 59]));
    let src_raw = page_rgb.as_raw();
    let dst_raw: &mut [u8] = framed.as_mut();
    let src_stride = (pw as usize) * 3;
    let dst_stride = (out_w as usize) * 3;
    let row_bytes = (cw as usize) * 3;
    let x0_bytes = (x0 as usize) * 3;
    let bx_bytes = (border as usize) * 3;
    for dy in 0..(ch as usize) {
        let s_off = ((y0 as usize) + dy) * src_stride + x0_bytes;
        let d_off = ((border as usize) + dy) * dst_stride + bx_bytes;
        dst_raw[d_off..d_off + row_bytes].copy_from_slice(&src_raw[s_off..s_off + row_bytes]);
    }
    let jpg = encode_opaque_jpeg_rgb(&framed, 92).ok()?;
    Some((jpg, out_w, out_h))
}
