use super::{
    css_overrides::parse_custom_css_overrides,
    draw_primitives::{draw_hline, draw_rect_outline, draw_rounded_outline, fill_rounded_rect},
    font_engine::{TextDrawSpec, draw_text_aa, measure_text_width},
    preview_chrome::{build_live_palette, draw_preview_code_block, draw_preview_header_and_footer},
    text_layout::{WrappedLineDraw, draw_wrapped_line, wrap_paragraph_lines},
    types::{
        LiveTextAlign, PreviewRenderOptions, PreviewViewport, default_live_excerpt, mix_rgb,
        split_drop_cap_char,
    },
};
use image::RgbImage;
use kt_core::typography_config::{ReadingPreset, TypographyConfig};

trait FloatSub {
    fn saturating_sub_f32(self, rhs: f32) -> f32;
}

impl FloatSub for f32 {
    fn saturating_sub_f32(self, rhs: f32) -> f32 {
        (self - rhs).max(0.0)
    }
}

/// Render a fast pure-Rust live Kindle-viewport page preview visualizing the active
/// [`TypographyConfig`], viewport profile, E-Ink theme, font scale, custom CSS overrides,
/// and optional real book excerpt.
#[cfg_attr(not(test), allow(dead_code))]
pub fn render_live_typography_preview(
    config: &TypographyConfig,
    opts: &PreviewRenderOptions,
) -> RgbImage {
    let (w, h) = opts.viewport.canvas_size();
    let css = parse_custom_css_overrides(&config.custom_css);
    let palette = build_live_palette(opts, &css);

    let mut img = RgbImage::from_pixel(w, h, palette.paper);

    // Subtle outer page frame
    draw_rect_outline(&mut img, 0, 0, w - 1, h - 1, palette.border);

    let (base_margin_x, base_scale) = match opts.viewport {
        PreviewViewport::Paperwhite => (30.0f32, 1.18f32),
        PreviewViewport::Scribe => (36.0f32, 1.20f32),
        PreviewViewport::Basic => (24.0f32, 1.12f32),
    };

    let font_scale_pct = opts.font_scale_pct.clamp(75, 150);
    let compact_mult = if config.preset == ReadingPreset::Compact {
        0.92f32
    } else {
        1.0f32
    };
    let css_font_mult = css.font_size_mult.unwrap_or(1.0);
    let body_scale = (base_scale * (font_scale_pct as f32 / 100.0) * compact_mult * css_font_mult)
        .clamp(0.72, 2.35);
    let em_px = body_scale * 10.0;

    let ml_extra = css
        .margin_left
        .map_or(0.0, |l| l.to_px(em_px, w as f32))
        .clamp(-base_margin_x * 0.5, w as f32 * 0.26);
    let mr_extra = css
        .margin_right
        .map_or(0.0, |l| l.to_px(em_px, w as f32))
        .clamp(-base_margin_x * 0.5, w as f32 * 0.26);

    let left = (base_margin_x + ml_extra).clamp(12.0, w as f32 * 0.36);
    let right = (w as f32 - base_margin_x - mr_extra).clamp(left + 120.0, w as f32 - 12.0);
    let content_w = (right - left).max(120.0);

    let fallback_excerpt;
    let excerpt = match opts.custom_excerpt.as_ref() {
        Some(ex) if !ex.paragraphs.is_empty() || !ex.chapter_title.trim().is_empty() => ex,
        _ => {
            fallback_excerpt = default_live_excerpt();
            &fallback_excerpt
        }
    };

    let book_title = if excerpt.book_title.trim().is_empty() {
        "Kindle Preview"
    } else {
        excerpt.book_title.trim()
    };
    let footer_rule_y = draw_preview_header_and_footer(
        &mut img, w, h, left, right, content_w, base_scale, book_title, &palette,
    );

    // Derive live typography layout metrics
    let line_height_ratio = css.line_height.unwrap_or_else(|| {
        config
            .effective_line_height_pct()
            .map_or(1.45, |pct| pct as f32 / 100.0)
    });
    let line_step_px = (em_px * line_height_ratio).max(body_scale * 11.2);

    let para_gap_px = if let Some(len) = css.margin_bottom {
        len.to_px(em_px, content_w).clamp(0.0, em_px * 3.0)
    } else {
        let eff_ps = if config.is_noop()
            || (config.preset == ReadingPreset::Publisher && config.paragraph_spacing_pct == 0)
        {
            30u16
        } else {
            config.effective_paragraph_spacing_pct()
        };
        (eff_ps as f32 / 100.0) * em_px
    };

    let indent_px = if let Some(len) = css.text_indent {
        len.to_px(em_px, content_w).clamp(0.0, content_w * 0.35)
    } else {
        let eff_pi = if config.is_noop()
            || (config.preset == ReadingPreset::Publisher && config.paragraph_indent_pct == 0)
        {
            100u16
        } else {
            config.effective_paragraph_indent_pct()
        };
        ((eff_pi as f32 / 100.0) * em_px).clamp(0.0, content_w * 0.35)
    };

    let text_align = css.text_align.unwrap_or(match config.justify_text {
        Some(true) | None => LiveTextAlign::Justify,
        Some(false) => LiveTextAlign::Left,
    });

    let tracking_em = css
        .letter_spacing_em
        .unwrap_or(config.effective_letter_spacing_milli_em() as f32 / 1000.0);
    let tracking_px = tracking_em * em_px;

    let mut y = 42.0f32;

    // Chapter heading
    let chapter_title = excerpt.chapter_title.trim();
    if !chapter_title.is_empty() {
        let title_scale = (body_scale * 1.24).clamp(0.96, 2.35);
        let title_step = title_scale * 13.5;
        let title_align = css.heading_align.unwrap_or(
            if matches!(
                config.preset,
                ReadingPreset::Publisher | ReadingPreset::Novel | ReadingPreset::Compact
            ) {
                LiveTextAlign::Center
            } else {
                LiveTextAlign::Left
            },
        );
        let title_lines = wrap_paragraph_lines(
            chapter_title,
            content_w,
            content_w,
            0,
            title_scale,
            true,
            tracking_px * 0.5,
        );
        for line in title_lines.iter().take(2) {
            if y + title_scale * 10.0 > footer_rule_y as f32 - 40.0 {
                break;
            }
            draw_wrapped_line(
                &mut img,
                &WrappedLineDraw {
                    words: &line.words,
                    x0: left,
                    avail_w: content_w,
                    y,
                    scale: title_scale,
                    bold: true,
                    tracking_px: tracking_px * 0.5,
                    align: if title_align == LiveTextAlign::Justify {
                        LiveTextAlign::Left
                    } else {
                        title_align
                    },
                    is_last_line: true,
                    color: palette.heading_ink,
                },
            );
            y += title_step;
        }
        // Subtle ornamental divider beneath chapter heading
        let rule_y = (y + 2.0) as u32;
        let rule_len = 52u32.min(content_w as u32);
        let rule_x0 = match title_align {
            LiveTextAlign::Center => (left + (content_w - rule_len as f32) * 0.5) as u32,
            LiveTextAlign::Right => (right - rule_len as f32) as u32,
            LiveTextAlign::Left | LiveTextAlign::Justify => left as u32,
        };
        if rule_y + 12 < footer_rule_y {
            draw_hline(
                &mut img,
                rule_x0,
                rule_x0 + rule_len,
                rule_y,
                palette.border,
            );
        }
        y += (em_px * 0.85).clamp(8.0, 18.0);
    }

    // Pre-calculate optional monospace code block reservation
    let code_lines: Vec<String> = excerpt
        .code_sample
        .as_deref()
        .map(|raw| {
            raw.lines()
                .map(|l| l.replace('\t', "  "))
                .filter(|l| !l.trim().is_empty())
                .take(4)
                .collect()
        })
        .unwrap_or_default();

    let code_scale_mult = config.effective_code_scale_pct() as f32 / 100.0;
    let css_code_mult = css.code_font_size_mult.unwrap_or(1.0);
    let code_scale = (body_scale * code_scale_mult * css_code_mult * 0.90).clamp(0.62, 1.85);
    let code_line_step = (code_scale * 13.5).max(8.5);
    let code_pad_y = if config.preset == ReadingPreset::Technical {
        10.0f32
    } else {
        8.0f32
    };
    let code_box_h = if code_lines.is_empty() {
        0.0
    } else {
        code_pad_y * 2.0 + code_lines.len() as f32 * code_line_step
    };

    let footer_limit = footer_rule_y as f32 - 8.0;
    let max_body_y = if code_lines.is_empty() {
        footer_limit
    } else {
        (footer_limit - code_box_h - 10.0).max(y + line_step_px * 3.0)
    };

    // Body paragraphs
    let glyph_h = body_scale * 10.5;
    for (p_idx, raw_para) in excerpt.paragraphs.iter().enumerate() {
        let para = raw_para.trim();
        if para.is_empty() || y + glyph_h > max_body_y {
            continue;
        }

        let use_drop_cap = p_idx == 0 && config.drop_caps;
        let (drop_cap_char, body_text): (Option<char>, &str) = if use_drop_cap {
            split_drop_cap_char(para)
        } else {
            (None, para)
        };

        let mut drop_box_bottom = y;
        let (first_w, first_x_offset, wrap_rows) = if let Some(dc) = drop_cap_char {
            let drop_lines = if line_step_px >= 24.0 { 2usize } else { 3usize };
            let drop_h = ((drop_lines as f32 - 1.0) * line_step_px + body_scale * 9.5)
                .clamp(24.0, (max_body_y - y).max(24.0));
            let drop_w = (drop_h * 0.88).clamp(24.0, (content_w * 0.28).max(24.0));
            let box_x0 = left as u32;
            let box_y0 = y as u32;
            let box_x1 = (left + drop_w) as u32;
            let box_y1 = (y + drop_h) as u32;

            let dc_bg = mix_rgb(palette.code_bg, palette.paper, 0.55);
            fill_rounded_rect(&mut img, box_x0, box_y0, box_x1, box_y1, dc_bg);
            draw_rounded_outline(&mut img, box_x0, box_y0, box_x1, box_y1, palette.border);

            let mut dc_buf = [0u8; 4];
            let dc_str = dc.to_ascii_uppercase().encode_utf8(&mut dc_buf);
            let dc_scale = ((drop_h - 6.0) / 9.2).clamp(1.5, 4.4);
            let dc_gw = measure_text_width(dc_str, dc_scale, true, false, 0.0);
            let dc_x = left + ((drop_w - dc_gw) * 0.5).max(1.0);
            let dc_y = y + ((drop_h - dc_scale * 9.0) * 0.5).max(0.0) - dc_scale * 0.5;
            draw_text_aa(
                &mut img,
                &TextDrawSpec {
                    text: dc_str,
                    x: dc_x,
                    y: dc_y,
                    scale: dc_scale,
                    bold: true,
                    mono: false,
                    tracking_px: 0.0,
                    color: palette.ink,
                },
            );

            drop_box_bottom = y + drop_h + 2.0;
            let inset = drop_w + 8.0;
            ((content_w - inset).max(48.0), inset, drop_lines)
        } else if matches!(text_align, LiveTextAlign::Left | LiveTextAlign::Justify)
            && indent_px > 0.5
        {
            ((content_w - indent_px).max(60.0), indent_px, 1usize)
        } else {
            (content_w, 0.0f32, 0usize)
        };

        let lines = wrap_paragraph_lines(
            body_text,
            first_w,
            content_w,
            wrap_rows,
            body_scale,
            false,
            tracking_px,
        );

        let mut visible_count = 0usize;
        let mut test_y = y;
        for _ in &lines {
            if test_y + glyph_h > max_body_y {
                break;
            }
            visible_count += 1;
            test_y += line_step_px;
        }
        if visible_count == 0 {
            break;
        }

        // Optional custom CSS paragraph background highlight
        if let Some(pbg) = palette.para_bg {
            let bg_x0 = if drop_cap_char.is_some() {
                (left + first_x_offset).saturating_sub_f32(2.0) as u32
            } else {
                left.saturating_sub_f32(3.0) as u32
            };
            let bg_x1 = (right + 3.0).min(w as f32 - 2.0) as u32;
            let bg_y0 = y.saturating_sub_f32(2.0) as u32;
            let bg_y1 = (y + visible_count as f32 * line_step_px).min(footer_limit) as u32;
            fill_rounded_rect(&mut img, bg_x0, bg_y0, bg_x1, bg_y1, pbg);
        }

        let total_lines = lines.len();
        for (idx, line) in lines.iter().take(visible_count).enumerate() {
            let (line_x, avail_w) = if idx < wrap_rows {
                (left + first_x_offset, first_w)
            } else {
                (left, content_w)
            };
            let is_last = idx + 1 == total_lines;
            draw_wrapped_line(
                &mut img,
                &WrappedLineDraw {
                    words: &line.words,
                    x0: line_x,
                    avail_w,
                    y,
                    scale: body_scale,
                    bold: false,
                    tracking_px,
                    align: text_align,
                    is_last_line: is_last,
                    color: palette.ink,
                },
            );
            y += line_step_px;
        }

        if y < drop_box_bottom {
            y = drop_box_bottom;
        }
        y += para_gap_px;
    }

    if !code_lines.is_empty() {
        draw_preview_code_block(
            &mut img,
            config,
            &palette,
            &code_lines,
            left,
            right,
            content_w,
            y,
            footer_limit,
            code_box_h,
            code_pad_y,
            code_scale,
            code_line_step,
        );
    }

    img
}
