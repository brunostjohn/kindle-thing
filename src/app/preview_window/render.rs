use super::{ComicPreviewWindow, shared};
use crate::app::components::CachedWindowTitleBar;
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    prelude::FluentBuilder,
    *,
};

impl ComicPreviewWindow {
    fn render_status_strip(&self, cx: &mut Context<Self>) -> Option<Div> {
        let has_trim = self.trim_leading > 0 || self.trim_trailing > 0;
        let is_trimmed = self.page_index < self.trim_leading
            || self.page_index >= self.total_pages.saturating_sub(self.trim_trailing);
        if !is_trimmed && !has_trim && self.status_hint.is_none() {
            return None;
        }

        let colors = cx.theme().colors;
        let total_pages = self.total_pages;
        let first_kept = self.trim_leading + 1;
        let last_kept = total_pages.saturating_sub(self.trim_trailing);
        let kept_summary = if first_kept >= last_kept {
            format!("Keeping page {first_kept} of {total_pages}")
        } else {
            format!("Keeping pages {first_kept}–{last_kept} of {total_pages}")
        };

        Some(
            div()
                .px_5()
                .py_2()
                .flex_shrink_0()
                .bg(colors.background)
                .border_b_1()
                .border_color(colors.border)
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .when(is_trimmed || has_trim, |strip| {
                    strip.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .when(is_trimmed, |left| {
                                left.child(
                                    div()
                                        .px_2p5()
                                        .py(px(2.))
                                        .rounded_full()
                                        .bg(colors.warning.opacity(0.14))
                                        .border_1()
                                        .border_color(colors.warning.opacity(0.35))
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.warning)
                                        .child(
                                            "This page is trimmed and will be skipped during conversion",
                                        ),
                                )
                            })
                            .when(has_trim, |left| {
                                left.child(shared::toolbar_label(kept_summary, colors))
                            }),
                    )
                })
                .when_some(self.status_hint.clone(), |strip, hint| {
                    strip.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.foreground)
                                    .child(hint),
                            )
                            .child(
                                Button::new("preview-win-dismiss-hint")
                                    .ghost()
                                    .xsmall()
                                    .icon(I::X)
                                    .tooltip("Dismiss")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.status_hint = None;
                                        cx.notify();
                                    })),
                            ),
                    )
                }),
        )
    }
}

impl Render for ComicPreviewWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let nav_bar = self.render_navigation_bar(cx);
        let tools_bar = self.render_tools_bar(cx);
        let status_strip = self.render_status_strip(cx);

        div()
            .id("comic-preview-window")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.background)
            .text_color(colors.foreground)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "escape" => {
                        this.clear_resources(cx);
                        this.notify_parent_closed(cx);
                        window.remove_window();
                    }
                    "left" if this.page_index > 0 => {
                        this.request_page(
                            this.page_index - 1,
                            this.apply_filters,
                            this.show_panel_boxes,
                            cx,
                        );
                    }
                    "right" if this.page_index + 1 < this.total_pages => {
                        this.request_page(
                            this.page_index + 1,
                            this.apply_filters,
                            this.show_panel_boxes,
                            cx,
                        );
                    }
                    _ => {}
                }
            }))
            .on_action(cx.listener(|this, _: &crate::Quit, _, cx| {
                let _ = this.parent.update(cx, |app, cx| {
                    if app.can_close(cx) {
                        cx.quit();
                    }
                });
            }))
            .child(
                self.title_bar_view
                    .clone()
                    .cached(CachedWindowTitleBar::cache_style()),
            )
            .child(nav_bar)
            .child(tools_bar)
            .when_some(status_strip, |root, strip| root.child(strip))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p_5()
                    .bg(colors.secondary)
                    .flex()
                    .items_center()
                    .justify_center()
                    .when_some(self.preview_image.clone(), |canvas, image| {
                        canvas.child(img(image).size_full().object_fit(ObjectFit::Contain))
                    })
                    .when(self.preview_image.is_none(), |canvas| {
                        canvas.child(div().text_sm().text_color(colors.muted_foreground).child(
                            if self.loading {
                                "Rendering page preview…"
                            } else {
                                "No preview loaded."
                            },
                        ))
                    }),
            )
    }
}
