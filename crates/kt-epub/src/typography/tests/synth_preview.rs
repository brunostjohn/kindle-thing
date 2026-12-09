use super::synth_widgets::{
    EINK_PALETTE, TextLineSpec, draw_drop_cap_box, draw_simulated_text_line,
    draw_text_5x7_centered, draw_text_5x7_left,
};
use crate::typography::{
    PREVIEW_HEIGHT, PREVIEW_WIDTH, ReadingPreset, TypographyConfig,
    draw_primitives::{
        draw_hline, draw_rect_outline, draw_rounded_outline, fill_rect, fill_rounded_rect,
    },
    sanitize_custom_css,
};
use anyhow::Result;
use image::RgbImage;
use kt_media::images::encode_opaque_jpeg_rgb;

pub(super) fn render_live_preview_jpeg(cfg: &TypographyConfig) -> Result<Vec<u8>> {
    let img = render_preview_image(cfg);
    encode_opaque_jpeg_rgb(&img, 88)
}

fn render_preview_image(cfg: &TypographyConfig) -> RgbImage {
    let w = PREVIEW_WIDTH;
    let h = PREVIEW_HEIGHT;
    let pal = &EINK_PALETTE;
    let mut img = RgbImage::from_pixel(w, h, pal.paper);

    // Subtle e-ink page border and inner margin guide frame
    draw_rect_outline(&mut img, 0, 0, w - 1, h - 1, pal.outer_border);
    draw_rect_outline(&mut img, 16, 14, w - 17, h - 15, pal.margin_guide);

    let left = 26u32;
    let right = w - 26;
    let content_w = right - left;

    // Running header indicator
    let header_title = match cfg.preset {
        ReadingPreset::Publisher => "PUBLISHER",
        ReadingPreset::Novel => "CHAPTER I",
        ReadingPreset::Modern => "MODERN ESSAY",
        ReadingPreset::Compact => "COMPACT EDITION",
        ReadingPreset::Accessible => "CLEAR READING",
        ReadingPreset::Technical => "SECTION 1.2",
    };
    let centered_header = matches!(
        cfg.preset,
        ReadingPreset::Publisher | ReadingPreset::Novel | ReadingPreset::Compact
    );
    if centered_header {
        draw_text_5x7_centered(&mut img, header_title, w / 2, 22, pal.ink);
        draw_hline(&mut img, w / 2 - 36, w / 2 + 36, 33, pal.accent);
    } else {
        draw_text_5x7_left(&mut img, header_title, left, 22, pal.ink);
        draw_hline(&mut img, left, left + 74, 33, pal.accent);
    }

    // Optional small CSS badge in top-right margin when custom CSS is active
    if !sanitize_custom_css(&cfg.custom_css).is_empty() {
        fill_rect(&mut img, right - 24, 21, right, 31, pal.dropcap_bg);
        draw_rect_outline(&mut img, right - 24, 21, right, 31, pal.dropcap_border);
        draw_text_5x7_left(&mut img, "CSS", right - 21, 23, pal.accent);
    }

    // Derive visual typography metrics from config
    let body_scale = if cfg.preset == ReadingPreset::Compact {
        0.92f32
    } else {
        1.0f32
    };
    let eff_lh_pct = cfg.effective_line_height_pct().unwrap_or(145);
    let bar_h: u32 = if cfg.preset == ReadingPreset::Compact {
        2
    } else {
        3
    };
    let line_step: u32 = ((eff_lh_pct as f32 / 100.0) * 6.2 * body_scale)
        .round()
        .clamp(6.0, 15.0) as u32;

    let eff_ps = if cfg.is_noop()
        || (cfg.preset == ReadingPreset::Publisher && cfg.paragraph_spacing_pct == 0)
    {
        25u16
    } else {
        cfg.effective_paragraph_spacing_pct()
    };
    let para_gap: u32 = ((eff_ps as f32 / 100.0) * 9.0).round() as u32;

    let eff_pi = if cfg.is_noop()
        || (cfg.preset == ReadingPreset::Publisher && cfg.paragraph_indent_pct == 0)
    {
        100u16
    } else {
        cfg.effective_paragraph_indent_pct()
    };
    let indent_px: u32 = ((eff_pi as f32 / 100.0) * 16.0).round() as u32;

    let justified = cfg.justify_text.unwrap_or(true);
    let tracking_px: u32 = if cfg.effective_letter_spacing_milli_em() == 0 {
        0
    } else {
        ((cfg.effective_letter_spacing_milli_em() as f32 / 25.0).ceil() as u32).clamp(1, 3)
    };
    let code_scale = cfg.effective_code_scale_pct();

    // Reserve clean room at bottom for the code snippet block + footer
    let code_bar_h: u32 = if code_scale <= 86 { 2 } else { 3 };
    let code_step: u32 = ((code_scale as f32 / 100.0) * 7.5).round().clamp(5.0, 9.0) as u32;
    let code_pad_y: u32 = if cfg.preset == ReadingPreset::Technical {
        7
    } else {
        5
    };
    let code_box_h = code_pad_y * 2 + code_step * 2 + code_bar_h;
    let footer_y = h - 10;
    let max_body_y = footer_y.saturating_sub(code_box_h + 14);

    let mut y = 43u32;

    // Paragraph 1 (with optional decorative 3-line drop cap)
    let para1_words: [&[u32]; 4] = [
        &[24, 34, 18, 42, 26, 32, 22, 30],
        &[30, 20, 38, 22, 34, 24, 26],
        &[22, 36, 26, 30, 20, 40, 24, 28],
        &[28, 24, 34, 18, 30],
    ];

    let drop_w: u32 = if cfg.drop_caps {
        (line_step * 2 + bar_h + 2).clamp(20, 28)
    } else {
        0
    };
    if cfg.drop_caps {
        draw_drop_cap_box(&mut img, left, y.saturating_sub(1), drop_w, drop_w, pal);
    }

    let p1_lines = if cfg.drop_caps { 4 } else { 3 };
    for (idx, &words) in para1_words.iter().take(p1_lines).enumerate() {
        if y + bar_h > max_body_y {
            break;
        }
        let line_x = if cfg.drop_caps && idx < 3 {
            left + drop_w + 6
        } else if !cfg.drop_caps && idx == 0 {
            (left + indent_px).min(right.saturating_sub(48))
        } else {
            left
        };
        let is_last = idx + 1 == p1_lines;
        draw_simulated_text_line(
            &mut img,
            TextLineSpec {
                x0: line_x,
                x1: right,
                y,
                bar_h,
                justified: justified && !is_last,
                tracking_px,
                words,
                ink: pal.ink,
                ink_soft: pal.ink_soft,
            },
        );
        y += line_step;
    }

    // Paragraph spacing gap
    y = y.saturating_add(para_gap);

    // Paragraph 2 (demonstrates indent, line height, spacing & alignment)
    let para2_words: [&[u32]; 4] = [
        &[26, 32, 20, 36, 28, 22, 34, 26],
        &[34, 22, 28, 38, 18, 30, 22],
        &[20, 36, 24, 30, 34, 22, 28, 24],
        &[30, 22, 38, 26, 20],
    ];
    let avail_p2 = max_body_y
        .saturating_sub(y)
        .checked_div(line_step)
        .unwrap_or(0)
        .clamp(1, 4) as usize;
    for (idx, &words) in para2_words.iter().take(avail_p2).enumerate() {
        if y + bar_h > max_body_y {
            break;
        }
        let line_x = if idx == 0 {
            (left + indent_px).min(right.saturating_sub(48))
        } else {
            left
        };
        let is_last = idx + 1 == avail_p2;
        draw_simulated_text_line(
            &mut img,
            TextLineSpec {
                x0: line_x,
                x1: right,
                y,
                bar_h,
                justified: justified && !is_last,
                tracking_px,
                words,
                ink: pal.ink,
                ink_soft: pal.ink_soft,
            },
        );
        y += line_step;
    }

    // Code block at bottom of printable page (scales with `code_font_scale_pct`)
    let code_top = (y + para_gap.max(4)).min(footer_y.saturating_sub(code_box_h + 7));
    let code_bottom = (code_top + code_box_h).min(footer_y.saturating_sub(5));
    let is_technical = cfg.preset == ReadingPreset::Technical;
    let code_bg = if is_technical {
        pal.code_bg
    } else {
        pal.code_bg_subtle
    };
    fill_rounded_rect(&mut img, left, code_top, right, code_bottom, code_bg);
    if is_technical {
        draw_rounded_outline(
            &mut img,
            left,
            code_top,
            right,
            code_bottom,
            pal.code_border,
        );
    }

    let code_pad_x: u32 = if is_technical { 9 } else { 7 };
    let code_max_w = ((content_w.saturating_sub(code_pad_x * 2) as f32)
        * (code_scale as f32 / 100.0))
        .round()
        .clamp(80.0, (content_w.saturating_sub(code_pad_x * 2)) as f32) as u32;
    let code_lines: [&[(u32, bool)]; 3] = [
        &[(22, true), (36, false), (14, true), (42, false)],
        &[(12, false), (26, true), (52, false), (24, false)],
        &[(16, true), (44, false), (28, false)],
    ];
    for (i, segments) in code_lines.iter().enumerate() {
        let cy = code_top + code_pad_y + i as u32 * code_step;
        if cy + code_bar_h >= code_bottom.saturating_sub(2) {
            break;
        }
        let mut cx = left + code_pad_x + if i == 1 { 10 } else { 0 };
        let limit_x = (left + code_pad_x + code_max_w).min(right - code_pad_x);
        for &(seg_w, is_kw) in *segments {
            let scaled_w = ((seg_w as f32) * (code_scale as f32 / 100.0))
                .round()
                .max(6.0) as u32;
            if cx + scaled_w > limit_x {
                break;
            }
            let color = if is_kw { pal.code_kw } else { pal.code_ink };
            fill_rect(&mut img, cx, cy, cx + scaled_w, cy + code_bar_h, color);
            cx += scaled_w + 5;
        }
    }

    // Minimal e-ink footer line
    draw_hline(&mut img, left, left + 28, footer_y, pal.muted);
    draw_hline(&mut img, right - 18, right, footer_y, pal.muted);

    img
}
