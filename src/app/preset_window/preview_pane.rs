use super::{PresetEditorWindow, render_pill};
use crate::{
    app::components::{CachedTypographyPreviewView, SegmentedGroup},
    engine::typography::{PreviewTheme, PreviewViewport},
};
use gpui_kit::{
    component::{ThemeColor, scroll::Scrollbar},
    prelude::FluentBuilder,
    *,
};

fn viewport_caption(viewport: PreviewViewport) -> &'static str {
    match viewport {
        PreviewViewport::Paperwhite => "Paperwhite · 1264×1680",
        PreviewViewport::Scribe => "Scribe · 1860×2480",
        PreviewViewport::Basic => "Basic · 1072×1448",
    }
}

impl PresetEditorWindow {
    pub(super) fn render_preview_pane(&self, colors: ThemeColor, cx: &mut Context<Self>) -> Div {
        let active_viewport = self.viewport;
        let active_theme = self.preview_theme;
        let active_font_scale = self.font_scale_pct;
        let has_book_excerpt = self.book_excerpt.is_some();
        let use_book_excerpt = self.use_book_excerpt;
        let excerpt_caption = self.book_excerpt.as_ref().and_then(|ex| {
            let book = ex.book_title.trim();
            let chapter = ex.chapter_title.trim();
            match (book.is_empty(), chapter.is_empty()) {
                (false, false) => Some(format!("{book} · {chapter}")),
                (false, true) => Some(book.to_owned()),
                (true, false) => Some(chapter.to_owned()),
                (true, true) => None,
            }
        });

        let viewport_pills: Vec<_> = PreviewViewport::all()
            .iter()
            .copied()
            .map(|vp| {
                let id: &'static str = match vp {
                    PreviewViewport::Paperwhite => "pe-vp-paperwhite",
                    PreviewViewport::Scribe => "pe-vp-scribe",
                    PreviewViewport::Basic => "pe-vp-basic",
                };
                render_pill(
                    id,
                    vp.label().into(),
                    active_viewport == vp,
                    colors,
                    Box::new(move |this, cx| this.set_viewport(vp, cx)),
                    cx,
                )
            })
            .collect();

        let theme_pills: Vec<_> = PreviewTheme::all()
            .iter()
            .copied()
            .map(|theme| {
                let (id, label): (&'static str, &'static str) = match theme {
                    PreviewTheme::EInkLight => ("pe-theme-light", "Light"),
                    PreviewTheme::EInkWarm => ("pe-theme-warm", "Warm"),
                    PreviewTheme::EInkDark => ("pe-theme-dark", "Dark"),
                };
                render_pill(
                    id,
                    label.into(),
                    active_theme == theme,
                    colors,
                    Box::new(move |this, cx| this.set_preview_theme(theme, cx)),
                    cx,
                )
            })
            .collect();

        let font_scale_pills: Vec<_> = [
            ("pe-fscale-85", "85%", 85u16),
            ("pe-fscale-100", "100%", 100),
            ("pe-fscale-115", "115%", 115),
            ("pe-fscale-130", "130%", 130),
        ]
        .into_iter()
        .map(|(id, label, pct)| {
            render_pill(
                id,
                label.into(),
                active_font_scale == pct,
                colors,
                Box::new(move |this, cx| this.set_font_scale_pct(pct, cx)),
                cx,
            )
        })
        .collect();

        let excerpt_section = if has_book_excerpt {
            let excerpt_pills = [
                render_pill(
                    "pe-text-excerpt",
                    "Book excerpt".into(),
                    use_book_excerpt,
                    colors,
                    Box::new(|this, cx| this.set_use_book_excerpt(true, cx)),
                    cx,
                ),
                render_pill(
                    "pe-text-sample",
                    "Sample prose".into(),
                    !use_book_excerpt,
                    colors,
                    Box::new(|this, cx| this.set_use_book_excerpt(false, cx)),
                    cx,
                ),
            ];
            Some(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .child("Preview text"),
                    )
                    .child(SegmentedGroup::new(excerpt_pills))
                    .when_some(excerpt_caption, |el, text| {
                        el.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .px_1()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .text_center()
                                .truncate()
                                .child(text),
                        )
                    }),
            )
        } else {
            None
        };

        let preview_group = |label: &'static str, control: SegmentedGroup| {
            div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.muted_foreground)
                        .child(label),
                )
                .child(control)
        };

        div()
            .relative()
            .w(px(300.))
            .h_full()
            .min_h_0()
            .flex_shrink_0()
            .overflow_hidden()
            .border_l_1()
            .border_color(colors.border)
            .bg(colors.secondary)
            .child(
                div()
                    .id("preset-preview-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.preview_scroll)
                    .p_4()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(colors.foreground)
                                            .child("Live Kindle preview"),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .text_center()
                                            .truncate()
                                            .child(format!(
                                                "{} · {}",
                                                viewport_caption(active_viewport),
                                                active_theme.label()
                                            )),
                                    ),
                            )
                            .child(
                                self.preview_view
                                    .clone()
                                    .cached(CachedTypographyPreviewView::cache_style()),
                            )
                            .child(preview_group(
                                "Device viewport",
                                SegmentedGroup::new(viewport_pills),
                            ))
                            .child(preview_group(
                                "E-Ink theme",
                                SegmentedGroup::new(theme_pills),
                            ))
                            .child(preview_group(
                                "Font size",
                                SegmentedGroup::new(font_scale_pills),
                            ))
                            .when_some(excerpt_section, |col, section| col.child(section)),
                    ),
            )
            .child(
                div().absolute().inset_0().child(
                    Scrollbar::vertical(&self.preview_scroll)
                        .id("preset-preview-scrollbar")
                        .viewport_from_layout(),
                ),
            )
    }
}
