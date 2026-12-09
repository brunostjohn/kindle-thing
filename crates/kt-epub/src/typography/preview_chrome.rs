use super::{
    draw_primitives::{draw_hline, draw_rounded_outline, fill_rect, fill_rounded_rect},
    font_engine::{TextDrawSpec, draw_text_aa, measure_text_width},
    text_layout::{truncate_mono_to_width, truncate_text_to_width},
    types::{CustomCssOverrides, LivePalette, PreviewRenderOptions, mix_rgb},
};
use image::RgbImage;
use kt_core::typography_config::{ReadingPreset, TypographyConfig};

pub(super) fn build_live_palette(
    opts: &PreviewRenderOptions,
    css: &CustomCssOverrides,
) -> LivePalette {
    let mut palette = LivePalette::from_theme(opts.theme);
    if let Some(bg) = css.body_bg {
        palette.paper = bg;
    }
    if let Some(c) = css.body_color {
        palette.ink = c;
        palette.heading_ink = c;
        palette.code_ink = c;
    }
    if let Some(c) = css.para_color {
        palette.ink = c;
    }
    if css.body_bg.is_some() || css.body_color.is_some() {
        palette.muted = mix_rgb(palette.ink, palette.paper, 0.56);
        palette.border = mix_rgb(palette.ink, palette.paper, 0.18);
        if css.body_bg.is_some() {
            palette.code_bg = mix_rgb(palette.ink, palette.paper, 0.06);
        }
    }
    if let Some(c) = css.heading_color {
        palette.heading_ink = c;
    }
    if let Some(c) = css.para_bg {
        palette.para_bg = Some(c);
    }
    if let Some(c) = css.code_bg {
        palette.code_bg = c;
    }
    if let Some(c) = css.code_color {
        palette.code_ink = c;
    }
    palette
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_preview_header_and_footer(
    img: &mut RgbImage,
    w: u32,
    h: u32,
    left: f32,
    right: f32,
    content_w: f32,
    base_scale: f32,
    book_title: &str,
    palette: &LivePalette,
) -> u32 {
    // Top running header (book title)
    let header_scale = (base_scale * 0.72).clamp(0.76, 0.94);
    let header_text = truncate_text_to_width(book_title, content_w, header_scale, false, 0.25);
    let header_w = measure_text_width(&header_text, header_scale, false, false, 0.25);
    let header_x = left + ((content_w - header_w) * 0.5).max(0.0);
    draw_text_aa(
        img,
        &TextDrawSpec {
            text: &header_text,
            x: header_x,
            y: 12.0,
            scale: header_scale,
            bold: false,
            mono: false,
            tracking_px: 0.25,
            color: palette.muted,
        },
    );
    let chrome_rule = mix_rgb(palette.border, palette.paper, 0.65);
    draw_hline(img, left as u32, right as u32, 29, chrome_rule);

    // Bottom Kindle progress footer
    let footer_rule_y = h.saturating_sub(28);
    draw_hline(img, left as u32, right as u32, footer_rule_y, chrome_rule);
    let footer_scale = (base_scale * 0.72).clamp(0.76, 0.94);
    draw_text_aa(
        img,
        &TextDrawSpec {
            text: "Loc 142 of 3840 · 4%",
            x: left,
            y: (footer_rule_y + 7) as f32,
            scale: footer_scale,
            bold: false,
            mono: false,
            tracking_px: 0.1,
            color: palette.muted,
        },
    );
    // Subtle mini progress track on the right of footer
    let bar_w = 48u32;
    let bar_x1 = (right as u32).min(w.saturating_sub(12));
    let bar_x0 = bar_x1.saturating_sub(bar_w);
    let bar_y = footer_rule_y + 12;
    if bar_x0 > (left as u32) + 140 {
        fill_rect(img, bar_x0, bar_y, bar_x1, bar_y + 3, palette.border);
        fill_rect(img, bar_x0, bar_y, bar_x0 + 8, bar_y + 3, palette.muted);
    }
    footer_rule_y
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_preview_code_block(
    img: &mut RgbImage,
    config: &TypographyConfig,
    palette: &LivePalette,
    code_lines: &[String],
    left: f32,
    right: f32,
    content_w: f32,
    y: f32,
    footer_limit: f32,
    code_box_h: f32,
    code_pad_y: f32,
    code_scale: f32,
    code_line_step: f32,
) {
    let min_top = y.min(footer_limit - 28.0);
    let max_top = (footer_limit - code_box_h - 2.0).max(min_top);
    let code_top = (y + 4.0).clamp(min_top, max_top);
    let code_bottom = (code_top + code_box_h).min(footer_limit);
    if code_bottom <= code_top + 18.0 {
        return;
    }
    let cx0 = left as u32;
    let cy0 = code_top as u32;
    let cx1 = right as u32;
    let cy1 = code_bottom as u32;
    fill_rounded_rect(img, cx0, cy0, cx1, cy1, palette.code_bg);
    draw_rounded_outline(img, cx0, cy0, cx1, cy1, palette.border);

    let is_tech = config.preset == ReadingPreset::Technical;
    if is_tech && cy1 > cy0 + 4 {
        fill_rect(img, cx0 + 1, cy0 + 2, cx0 + 3, cy1 - 1, palette.muted);
    }

    let pad_x = if is_tech { 11.0f32 } else { 9.0f32 };
    let inner_w = (content_w - pad_x * 2.0).max(40.0);
    let mut cy = code_top + code_pad_y;
    for line in code_lines {
        if cy + code_scale * 10.0 > code_bottom - 3.0 {
            break;
        }
        let clipped = truncate_mono_to_width(line, inner_w, code_scale);
        draw_text_aa(
            img,
            &TextDrawSpec {
                text: &clipped,
                x: left + pad_x,
                y: cy,
                scale: code_scale,
                bold: false,
                mono: true,
                tracking_px: 0.0,
                color: palette.code_ink,
            },
        );
        cy += code_line_step;
    }
}
