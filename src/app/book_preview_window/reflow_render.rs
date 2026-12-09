use super::{
    BookPreviewWindow,
    page_items::{ReflowColors, render_page_item},
};
use crate::{
    app::components::rgb_to_hsla,
    engine::typography::{CustomCssOverrides, LivePalette, ReadingPreset, mix_rgb},
};
use gpui_kit::{prelude::FluentBuilder, *};

impl BookPreviewWindow {
    pub(super) fn render_reflow_screen(
        &self,
        book_title: &str,
        chapter_title: &str,
        effective_css: &CustomCssOverrides,
        publisher_sans: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let metrics = self.compute_reflow_metrics(effective_css, publisher_sans, cx);
        let mut palette = LivePalette::from_theme(self.preview_theme);
        if let Some(bg) = effective_css.body_bg {
            palette.paper = bg;
        }
        if let Some(c) = effective_css.body_color {
            palette.ink = c;
            palette.heading_ink = c;
            palette.code_ink = c;
        }
        if let Some(c) = effective_css.para_color {
            palette.ink = c;
        }
        if effective_css.body_bg.is_some() || effective_css.body_color.is_some() {
            palette.muted = mix_rgb(palette.ink, palette.paper, 0.56);
            palette.border = mix_rgb(palette.ink, palette.paper, 0.18);
            if effective_css.body_bg.is_some() {
                palette.code_bg = mix_rgb(palette.ink, palette.paper, 0.06);
            }
        }
        if let Some(c) = effective_css.heading_color {
            palette.heading_ink = c;
        }
        if let Some(c) = effective_css.para_bg {
            palette.para_bg = Some(c);
        }
        if let Some(c) = effective_css.code_bg {
            palette.code_bg = c;
        }
        if let Some(c) = effective_css.code_color {
            palette.code_ink = c;
        }

        let paper_color = rgb_to_hsla(palette.paper);
        let reflow_colors = ReflowColors {
            ink: rgb_to_hsla(palette.ink),
            muted: rgb_to_hsla(palette.muted),
            code_bg: rgb_to_hsla(palette.code_bg),
            border: rgb_to_hsla(palette.border),
            heading: rgb_to_hsla(palette.heading_ink),
            code_ink: rgb_to_hsla(palette.code_ink),
        };
        let chrome_rule_color = rgb_to_hsla(mix_rgb(palette.border, palette.paper, 0.65));

        let page = self
            .paginated_pages
            .get(self.page_in_section)
            .cloned()
            .unwrap_or_default();
        let total_pages_in_sec = self.paginated_pages.len().max(1);

        let is_technical =
            self.apply_processing && self.typography.preset == ReadingPreset::Technical;
        let mut body_children: Vec<AnyElement> = page
            .items
            .iter()
            .map(|item| {
                render_page_item(
                    item,
                    &metrics,
                    &palette,
                    &reflow_colors,
                    is_technical,
                    &self.inline_images,
                )
            })
            .collect();

        if body_children.is_empty() {
            body_children.push(
                div()
                    .w_full()
                    .py_8()
                    .flex()
                    .justify_center()
                    .font_family(metrics.body_family.clone())
                    .text_size(px(12.))
                    .text_color(reflow_colors.muted)
                    .child("This section has no visible text.")
                    .into_any_element(),
            );
        }

        let header_right = if chapter_title.trim().is_empty()
            || chapter_title.trim().eq_ignore_ascii_case(book_title.trim())
        {
            String::new()
        } else {
            chapter_title.trim().to_owned()
        };

        let footer_left = format!("Page {} of {total_pages_in_sec}", self.page_in_section + 1);
        let pct = if self.total_sections > 0 {
            let sec_frac =
                (self.page_in_section as f32 + 1.0) / (total_pages_in_sec as f32).max(1.0);
            (((self.section_index as f32 + sec_frac) / self.total_sections as f32) * 100.0)
                .round()
                .clamp(1.0, 100.0) as u32
        } else {
            100
        };

        div()
            .w(px(metrics.screen_w))
            .h(px(metrics.screen_h))
            .bg(paper_color)
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                // Running Kindle header
                div()
                    .h(px(metrics.header_h))
                    .w_full()
                    .flex_shrink_0()
                    .pl(px(metrics.pad_left))
                    .pr(px(metrics.pad_right))
                    .border_b_1()
                    .border_color(chrome_rule_color)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(metrics.body_family.clone())
                            .text_size(px(10.0))
                            .text_color(reflow_colors.muted)
                            .truncate()
                            .child(book_title.to_owned()),
                    )
                    .when(!header_right.is_empty(), |row| {
                        row.child(
                            div()
                                .max_w(px(metrics.content_w * 0.45))
                                .font_family(metrics.body_family.clone())
                                .text_size(px(10.0))
                                .text_color(reflow_colors.muted)
                                .truncate()
                                .child(header_right),
                        )
                    }),
            )
            .child(
                // Paginated page body
                div()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .pt(px(10.))
                    .pl(px(metrics.pad_left))
                    .pr(px(metrics.pad_right))
                    .flex()
                    .flex_col()
                    .children(body_children),
            )
            .child(
                // Running Kindle footer
                div()
                    .h(px(metrics.footer_h))
                    .w_full()
                    .flex_shrink_0()
                    .pl(px(metrics.pad_left))
                    .pr(px(metrics.pad_right))
                    .border_t_1()
                    .border_color(chrome_rule_color)
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_family(metrics.body_family.clone())
                            .text_size(px(10.0))
                            .text_color(reflow_colors.muted)
                            .child(footer_left),
                    )
                    .child(
                        div()
                            .font_family(metrics.body_family)
                            .text_size(px(10.0))
                            .text_color(reflow_colors.muted)
                            .child(format!("{pct}%")),
                    ),
            )
            .into_any_element()
    }
}
