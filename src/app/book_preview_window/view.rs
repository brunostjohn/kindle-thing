use super::BookPreviewWindow;
use crate::{
    app::components::{CachedWindowTitleBar, rgb_to_hsla},
    engine::{
        book_preview::BookPreviewContent,
        typography::{LivePalette, PreviewTheme, PreviewViewport},
    },
};
use gpui_kit::{component::ActiveTheme as _, prelude::FluentBuilder, *};

impl BookPreviewWindow {
    fn render_device_screen(&self, cx: &Context<Self>) -> AnyElement {
        let Some(output) = self.loaded_output.as_ref() else {
            return div()
                .w(px(408.))
                .h(px(544.))
                .bg(rgb_to_hsla(
                    LivePalette::from_theme(self.preview_theme).paper,
                ))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb_to_hsla(
                            LivePalette::from_theme(self.preview_theme).muted,
                        ))
                        .child("Opening book…"),
                )
                .into_any_element();
        };

        match &output.content {
            BookPreviewContent::RasterPage {
                caption, is_cover, ..
            } => {
                let (screen_w, screen_h) = match self.viewport {
                    PreviewViewport::Paperwhite => (408.0f32, 544.0f32),
                    PreviewViewport::Scribe => (432.0f32, 576.0f32),
                    PreviewViewport::Basic => (368.0f32, 496.0f32),
                };
                let bg_paper = if *is_cover {
                    rgb(0x141517).into()
                } else {
                    rgb_to_hsla(LivePalette::from_theme(PreviewTheme::EInkLight).paper)
                };
                div()
                    .w(px(screen_w))
                    .h(px(screen_h))
                    .bg(bg_paper)
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when_some(self.raster_image.clone(), |el, image| {
                        el.child(img(image).size_full().object_fit(ObjectFit::Contain))
                    })
                    .when(self.raster_image.is_none(), |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x9A9D9E))
                                .child(format!("Rendering {caption}…")),
                        )
                    })
                    .into_any_element()
            }
            BookPreviewContent::Reflow {
                chapter_title,
                effective_css,
                publisher_sans,
                ..
            } => self.render_reflow_screen(
                &output.book_title,
                chapter_title,
                effective_css,
                *publisher_sans,
                cx,
            ),
        }
    }

    fn wrap_in_hardware_bezel(&self, screen: AnyElement) -> AnyElement {
        match self.viewport {
            PreviewViewport::Paperwhite => {
                // Kindle Paperwhite (12th Gen, 7"): flush matte-black glass front,
                // slim uniform top/side bezels, tall signature bottom chin with centered wordmark.
                div()
                    .rounded(px(22.))
                    .border_1()
                    .border_color(rgb(0x2D3036))
                    .bg(rgb(0x111214))
                    .shadow_lg()
                    .pt(px(15.))
                    .px(px(15.))
                    .pb(px(0.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(div().rounded(px(2.)).overflow_hidden().child(screen))
                    .child(
                        div()
                            .h(px(48.))
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgba(0xFFFFFF54))
                                    .child("kindle"),
                            ),
                    )
                    .into_any_element()
            }
            PreviewViewport::Scribe => {
                // Kindle Scribe (2025/Colorsoft): sleek symmetrical slim matte charcoal bezels on
                // all sides, metallic graphite chamfer rim, flush display, subtle bottom-right wordmark.
                div()
                    .rounded(px(18.))
                    .border_1()
                    .border_color(rgb(0x4E525A))
                    .bg(rgb(0x222428))
                    .shadow_lg()
                    .pt(px(16.))
                    .px(px(16.))
                    .pb(px(0.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(div().rounded(px(2.)).overflow_hidden().child(screen))
                    .child(
                        div()
                            .h(px(22.))
                            .w_full()
                            .pr(px(4.))
                            .flex()
                            .items_center()
                            .justify_end()
                            .child(
                                div()
                                    .text_size(px(9.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgba(0xFFFFFF38))
                                    .child("kindle"),
                            ),
                    )
                    .into_any_element()
            }
            PreviewViewport::Basic => {
                // Kindle Basic (11th Gen, 6"): rounded molded matte plastic shell, wider outer
                // bezels, recessed display well with rounded inner cutout, tall bottom chin.
                div()
                    .rounded(px(28.))
                    .border_1()
                    .border_color(rgb(0x3D4049))
                    .bg(rgb(0x25272C))
                    .shadow_lg()
                    .p(px(2.))
                    .child(
                        div()
                            .rounded(px(26.))
                            .border_1()
                            .border_color(rgba(0xFFFFFF0E))
                            .bg(rgb(0x282A30))
                            .pt(px(18.))
                            .px(px(18.))
                            .pb(px(0.))
                            .flex()
                            .flex_col()
                            .items_center()
                            .child(
                                div()
                                    .rounded(px(10.))
                                    .pt(px(3.))
                                    .px(px(2.5))
                                    .pb(px(1.5))
                                    .bg(rgb(0x131417))
                                    .border_1()
                                    .border_color(rgb(0x181A1F))
                                    .child(div().rounded(px(7.)).overflow_hidden().child(screen)),
                            )
                            .child(
                                div()
                                    .h(px(54.))
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        div()
                                            .text_size(px(15.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgba(0xFFFFFF4A))
                                            .child("kindle"),
                                    ),
                            ),
                    )
                    .into_any_element()
            }
        }
    }
}

impl Render for BookPreviewWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_paginated(window, cx);

        let colors = cx.theme().colors;
        let loading = self.loading;
        let status_hint = self.status_hint.clone();
        let badges: Vec<String> = self
            .loaded_output
            .as_ref()
            .map(|o| o.processing_badges.clone())
            .unwrap_or_default();

        let screen = self.render_device_screen(cx);
        let framed = self.wrap_in_hardware_bezel(screen);

        div()
            .size_full()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .bg(colors.background)
            .text_color(colors.foreground)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let key = ev.keystroke.key.as_str();
                match key {
                    "escape" => {
                        this.clear_resources(cx);
                        this.notify_parent_closed(cx);
                        window.remove_window();
                    }
                    "left" => {
                        if ev.keystroke.modifiers.shift {
                            this.go_prev_section(cx);
                        } else {
                            this.go_prev_page(cx);
                        }
                    }
                    "right" => {
                        if ev.keystroke.modifiers.shift {
                            this.go_next_section(cx);
                        } else {
                            this.go_next_page(cx);
                        }
                    }
                    "space" => {
                        if ev.keystroke.modifiers.shift {
                            this.go_prev_page(cx);
                        } else {
                            this.go_next_page(cx);
                        }
                    }
                    _ => {}
                }
            }))
            .child(
                self.title_bar_view
                    .clone()
                    .cached(CachedWindowTitleBar::cache_style()),
            )
            .child(self.render_nav_bar(cx))
            .child(self.render_tools_bar(cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .bg(colors.muted)
                    .px_6()
                    .py_4()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(framed)
                    .when(!badges.is_empty() || status_hint.is_some(), |canvas| {
                        canvas.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_center()
                                .gap_2()
                                .children(badges.into_iter().map(|badge| {
                                    div()
                                        .px_2p5()
                                        .py_0p5()
                                        .rounded_full()
                                        .border_1()
                                        .border_color(colors.border)
                                        .bg(colors.background)
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(badge)
                                }))
                                .when_some(status_hint, |row, hint| {
                                    row.child(
                                        div()
                                            .px_2p5()
                                            .py_0p5()
                                            .rounded_full()
                                            .border_1()
                                            .border_color(colors.ring)
                                            .bg(colors.background)
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(colors.foreground)
                                            .child(hint),
                                    )
                                }),
                        )
                    })
                    .when(loading, |canvas| {
                        canvas.child(
                            div()
                                .absolute()
                                .top_4()
                                .right_5()
                                .px_3()
                                .py_1p5()
                                .rounded_full()
                                .border_1()
                                .border_color(colors.border)
                                .bg(colors.background)
                                .shadow_sm()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(colors.muted_foreground)
                                .child("Loading section…"),
                        )
                    }),
            )
    }
}
