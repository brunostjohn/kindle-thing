use super::{
    typography_frame::{
        render_chapter_heading, render_code_card, render_eink_screen, render_kindle_device_frame,
    },
    typography_text::{
        preview_serif_family, render_word_line, rgb_to_hsla, wrap_preview_paragraph,
    },
};
use gpui_kit::{component::ActiveTheme as _, prelude::FluentBuilder, *};
use kt_epub::typography::{
    LivePalette, LiveTextAlign, PreviewRenderOptions, PreviewViewport, ReadingPreset,
    TypographyConfig, default_live_excerpt, mix_rgb, parse_custom_css_overrides,
    split_drop_cap_char,
};

/// Live native-vector Kindle e-ink typography preview entity with authentic per-model
/// hardware frames (Paperwhite, Scribe, Basic). Uses real system serif/sans/monospace
/// vector fonts via GPUI's text engine rather than a pixelated bitmap renderer.
pub struct CachedTypographyPreviewView {
    config: TypographyConfig,
    options: PreviewRenderOptions,
}

impl Default for CachedTypographyPreviewView {
    fn default() -> Self {
        Self::new()
    }
}

impl CachedTypographyPreviewView {
    pub fn new() -> Self {
        Self {
            config: TypographyConfig::default(),
            options: PreviewRenderOptions::default(),
        }
    }

    pub fn set_preview(
        &mut self,
        config: TypographyConfig,
        options: PreviewRenderOptions,
        cx: &mut Context<Self>,
    ) {
        if self.config != config || self.options != options {
            self.config = config;
            self.options = options;
            cx.notify();
        }
    }

    pub fn cache_style() -> StyleRefinement {
        let mut s = StyleRefinement::default();
        s.size.width = Some(px(268.).into());
        s.size.height = Some(px(344.).into());
        s.flex_shrink = Some(0.0);
        s
    }
}

impl Render for CachedTypographyPreviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let config = &self.config;
        let opts = &self.options;
        let css = parse_custom_css_overrides(&config.custom_css);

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

        let paper_color = rgb_to_hsla(palette.paper);
        let ink_color = rgb_to_hsla(palette.ink);
        let muted_color = rgb_to_hsla(palette.muted);
        let code_bg_color = rgb_to_hsla(palette.code_bg);
        let border_color = rgb_to_hsla(palette.border);
        let heading_color = rgb_to_hsla(palette.heading_ink);
        let code_ink_color = rgb_to_hsla(palette.code_ink);
        let chrome_rule_color = rgb_to_hsla(mix_rgb(palette.border, palette.paper, 0.65));

        // Authentic per-model screen & bezel geometry
        let (screen_w, screen_h, base_pad_x, base_font_px) = match opts.viewport {
            PreviewViewport::Paperwhite => (224.0f32, 299.0f32, 16.0f32, 8.6f32),
            PreviewViewport::Scribe => (228.0f32, 304.0f32, 18.0f32, 8.2f32),
            PreviewViewport::Basic => (190.0f32, 256.0f32, 13.0f32, 8.2f32),
        };

        let body_family: SharedString = match config.preset {
            ReadingPreset::Modern | ReadingPreset::Accessible => cx.theme().font_family.clone(),
            ReadingPreset::Publisher
            | ReadingPreset::Novel
            | ReadingPreset::Compact
            | ReadingPreset::Technical => preview_serif_family(),
        };
        let mono_family = cx.theme().mono_font_family.clone();

        let body_font = Font {
            family: body_family.clone(),
            weight: FontWeight::NORMAL,
            ..Default::default()
        };
        let heading_font = Font {
            family: body_family.clone(),
            weight: FontWeight::BOLD,
            ..Default::default()
        };

        let font_scale_pct = opts.font_scale_pct.clamp(75, 150) as f32 / 100.0;
        let compact_mult = if config.preset == ReadingPreset::Compact {
            0.92f32
        } else {
            1.0f32
        };
        let css_font_mult = css.font_size_mult.unwrap_or(1.0);
        let body_px =
            (base_font_px * font_scale_pct * compact_mult * css_font_mult).clamp(6.2, 15.0);
        let em_px = body_px;

        let ml_extra = css
            .margin_left
            .map_or(0.0, |l| l.to_px(em_px, screen_w))
            .clamp(-base_pad_x * 0.5, screen_w * 0.22);
        let mr_extra = css
            .margin_right
            .map_or(0.0, |l| l.to_px(em_px, screen_w))
            .clamp(-base_pad_x * 0.5, screen_w * 0.22);
        let pad_left = (base_pad_x + ml_extra).clamp(7.0, screen_w * 0.34);
        let pad_right = (base_pad_x + mr_extra).clamp(7.0, screen_w * 0.34);
        let content_w = (screen_w - pad_left - pad_right).max(80.0);

        let line_height_ratio = css.line_height.unwrap_or_else(|| {
            config
                .effective_line_height_pct()
                .map_or(1.45, |pct| pct as f32 / 100.0)
        });
        let line_step_px = (body_px * line_height_ratio).max(body_px * 1.15);

        let para_gap_px = if let Some(len) = css.margin_bottom {
            len.to_px(em_px, content_w).clamp(0.0, em_px * 2.5)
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
            len.to_px(em_px, content_w).clamp(0.0, content_w * 0.32)
        } else {
            let eff_pi = if config.is_noop()
                || (config.preset == ReadingPreset::Publisher && config.paragraph_indent_pct == 0)
            {
                100u16
            } else {
                config.effective_paragraph_indent_pct()
            };
            ((eff_pi as f32 / 100.0) * em_px).clamp(0.0, content_w * 0.32)
        };

        let text_align = css.text_align.unwrap_or(match config.justify_text {
            Some(true) | None => LiveTextAlign::Justify,
            Some(false) => LiveTextAlign::Left,
        });

        let tracking_em = css
            .letter_spacing_em
            .unwrap_or(config.effective_letter_spacing_milli_em() as f32 / 1000.0);
        let tracking_px = (tracking_em * em_px).clamp(0.0, 2.5);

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

        let header_h = 18.0f32;
        let footer_h = 18.0f32;
        let body_avail_h = (screen_h - header_h - footer_h - 10.0).max(60.0);

        let code_lines: Vec<String> = excerpt
            .code_sample
            .as_deref()
            .map(|raw| {
                raw.lines()
                    .map(|l| l.replace('\t', "  "))
                    .filter(|l| !l.trim().is_empty())
                    .take(3)
                    .collect()
            })
            .unwrap_or_default();
        let code_scale_mult = config.effective_code_scale_pct() as f32 / 100.0;
        let css_code_mult = css.code_font_size_mult.unwrap_or(1.0);
        let code_px = (body_px * code_scale_mult * css_code_mult * 0.88).clamp(5.4, 12.0);
        let code_lh_px = (code_px * 1.38).max(7.2);
        let code_pad_y = if config.preset == ReadingPreset::Technical {
            6.0f32
        } else {
            5.0f32
        };
        let code_box_h = if code_lines.is_empty() {
            0.0
        } else {
            code_pad_y * 2.0 + code_lines.len() as f32 * code_lh_px + 4.0
        };

        let mut body_children: Vec<AnyElement> = Vec::new();
        let mut used_h = 0.0f32;

        // Chapter heading
        let chapter_title = excerpt.chapter_title.trim();
        if !chapter_title.is_empty() {
            let (els, heading_used_h) = render_chapter_heading(
                chapter_title,
                body_px,
                em_px,
                content_w,
                tracking_px,
                config.preset,
                css.heading_align,
                &heading_font,
                &body_family,
                heading_color,
                border_color,
                window,
            );
            body_children.extend(els);
            used_h += heading_used_h;
        }

        let max_para_y = if code_lines.is_empty() {
            body_avail_h
        } else {
            (body_avail_h - code_box_h - 6.0).max(used_h + line_step_px * 3.0)
        };

        let line_el = |line: &super::typography_text::PreviewWrappedLine,
                       avail_w: f32,
                       pad_l: f32,
                       align: LiveTextAlign| {
            render_word_line(
                line,
                avail_w,
                pad_l,
                align,
                body_px,
                line_step_px,
                tracking_px,
                &body_family,
                ink_color,
            )
        };

        // Body paragraphs
        for (p_idx, raw_para) in excerpt.paragraphs.iter().enumerate() {
            let para = raw_para.trim();
            if para.is_empty() || used_h + line_step_px > max_para_y {
                continue;
            }
            let use_drop_cap = p_idx == 0 && config.drop_caps;
            let (drop_cap_char, body_text) = if use_drop_cap {
                split_drop_cap_char(para)
            } else {
                (None, para)
            };

            if let Some(dc) = drop_cap_char {
                let drop_lines = if line_step_px >= 14.0 { 2usize } else { 3usize };
                let drop_h = (drop_lines as f32 * line_step_px - 2.0).clamp(18.0, 44.0);
                let drop_w = (drop_h * 0.86).clamp(16.0, content_w * 0.28);
                let inset = drop_w + 5.0;
                let narrow_w = (content_w - inset).max(40.0);
                let lines = wrap_preview_paragraph(
                    body_text,
                    narrow_w,
                    content_w,
                    drop_lines,
                    &body_font,
                    px(body_px),
                    tracking_px,
                    window,
                );
                let max_vis = ((max_para_y - used_h) / line_step_px).floor().max(0.0) as usize;
                let visible = lines.len().min(max_vis);
                if visible == 0 {
                    break;
                }
                let dc_bg = rgb_to_hsla(mix_rgb(palette.code_bg, palette.paper, 0.55));
                let dc_font_px = (drop_h * 0.78).clamp(14.0, 34.0);
                let top_count = visible.min(drop_lines);

                let top_block = div()
                    .w_full()
                    .flex()
                    .items_start()
                    .gap(px(5.))
                    .child(
                        div()
                            .w(px(drop_w))
                            .h(px(drop_h))
                            .flex_shrink_0()
                            .rounded(px(2.))
                            .border_1()
                            .border_color(border_color)
                            .bg(dc_bg)
                            .flex()
                            .items_center()
                            .justify_center()
                            .font_family(body_family.clone())
                            .font_weight(FontWeight::BOLD)
                            .text_size(px(dc_font_px))
                            .line_height(px(drop_h))
                            .text_color(ink_color)
                            .child(dc.to_ascii_uppercase().to_string()),
                    )
                    .child(
                        div().flex_1().min_w_0().flex().flex_col().children(
                            lines
                                .iter()
                                .take(top_count)
                                .map(|line| line_el(line, narrow_w, 0.0, text_align)),
                        ),
                    );

                let mut para_box = div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .when_some(palette.para_bg, |el, pbg| {
                        el.rounded(px(2.)).bg(rgb_to_hsla(pbg))
                    })
                    .child(top_block)
                    .children(
                        lines
                            .iter()
                            .skip(top_count)
                            .take(visible - top_count)
                            .map(|line| line_el(line, content_w, 0.0, text_align)),
                    );
                if para_gap_px > 0.2 {
                    para_box = para_box.mb(px(para_gap_px));
                }
                body_children.push(para_box.into_any_element());
                used_h += (visible as f32 * line_step_px).max(drop_h) + para_gap_px;
            } else {
                let use_indent = matches!(text_align, LiveTextAlign::Left | LiveTextAlign::Justify)
                    && indent_px > 0.5;
                let first_w = if use_indent {
                    (content_w - indent_px).max(40.0)
                } else {
                    content_w
                };
                let lines = wrap_preview_paragraph(
                    body_text,
                    first_w,
                    content_w,
                    usize::from(use_indent),
                    &body_font,
                    px(body_px),
                    tracking_px,
                    window,
                );
                let max_vis = ((max_para_y - used_h) / line_step_px).floor().max(0.0) as usize;
                let visible = lines.len().min(max_vis);
                if visible == 0 {
                    break;
                }
                let mut para_box = div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .when_some(palette.para_bg, |el, pbg| {
                        el.rounded(px(2.)).bg(rgb_to_hsla(pbg))
                    })
                    .children(lines.iter().take(visible).enumerate().map(|(idx, line)| {
                        let (w, ml) = if idx == 0 && use_indent {
                            (first_w, indent_px)
                        } else {
                            (content_w, 0.0)
                        };
                        line_el(line, w, ml, text_align)
                    }));
                if para_gap_px > 0.2 {
                    para_box = para_box.mb(px(para_gap_px));
                }
                body_children.push(para_box.into_any_element());
                used_h += visible as f32 * line_step_px + para_gap_px;
            }
        }

        // Optional bordered monospace code block
        if !code_lines.is_empty() && used_h + code_box_h <= body_avail_h + 4.0 {
            body_children.push(render_code_card(
                &code_lines,
                config.preset == ReadingPreset::Technical,
                muted_color,
                border_color,
                code_bg_color,
                code_ink_color,
                code_pad_y,
                code_px,
                code_lh_px,
                &mono_family,
            ));
        }

        let screen = render_eink_screen(
            screen_w,
            screen_h,
            header_h,
            footer_h,
            pad_left,
            pad_right,
            paper_color,
            muted_color,
            border_color,
            chrome_rule_color,
            body_family,
            cx.theme().font_family.clone(),
            book_title,
            body_children,
        );
        let device_frame = render_kindle_device_frame(opts.viewport, screen);

        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(device_frame)
    }
}
