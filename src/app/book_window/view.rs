use super::{BookDetailsWindow, snapshot_has_extension, truncate_message};
use crate::{
    app::{
        actions::{AssignBookPresetAction, OpenNewPresetAction},
        components::{CachedWindowTitleBar, ProgressMeter},
    },
    model::Status,
};
use gpui_kit::{
    assets::IconName as I,
    component::{ActiveTheme as _, Icon, Sizable as _, button::Button, scroll::Scrollbar},
    prelude::FluentBuilder,
    *,
};

impl Render for BookDetailsWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let snap = &self.snapshot;
        let book = &snap.book;
        let is_active = snap.is_active;

        let editable = book.editable() && !is_active;
        let comic = book.kind == "comic";
        let is_pdf = snapshot_has_extension(snap, "pdf");
        let show_toc = !comic
            && (snapshot_has_extension(snap, "epub") || snap.toc_loaded || !snap.toc.is_empty());

        let metadata_section = self.render_metadata_section(editable, cx);
        let pdf_mode_section = if is_pdf {
            Some(self.render_pdf_mode_section(editable, cx))
        } else {
            None
        };
        let reading_preset_section = if !comic {
            Some(self.render_reading_preset_section(editable, cx))
        } else {
            None
        };
        let toc_section = if show_toc {
            Some(self.render_toc_section(cx))
        } else {
            None
        };
        let comic_section = if comic {
            Some(self.render_comic_section(editable, cx))
        } else {
            None
        };
        let overrides_section = self.render_overrides_section(editable, cx);
        let footer = self.render_footer(cx);

        div()
            .id("book-details-window")
            .key_context("BookDetails")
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
                        this.flush_on_close(window, cx);
                        this.clear_resources(cx);
                        this.notify_parent_closed(cx);
                        window.remove_window();
                    }
                    "pageup" if this.focus.is_focused(window) => {
                        crate::app::window_vlist::scroll_handle_page(&this.scroll_handle, false);
                        cx.notify();
                    }
                    "pagedown" if this.focus.is_focused(window) => {
                        crate::app::window_vlist::scroll_handle_page(&this.scroll_handle, true);
                        cx.notify();
                    }
                    "home" if this.focus.is_focused(window) => {
                        crate::app::window_vlist::scroll_handle_to_top(&this.scroll_handle);
                        cx.notify();
                    }
                    "end" if this.focus.is_focused(window) => {
                        crate::app::window_vlist::scroll_handle_to_bottom(&this.scroll_handle);
                        cx.notify();
                    }
                    "up" if this.focus.is_focused(window) => {
                        crate::app::window_vlist::scroll_handle_by(&this.scroll_handle, px(72.));
                        cx.notify();
                    }
                    "down" if this.focus.is_focused(window) => {
                        crate::app::window_vlist::scroll_handle_by(&this.scroll_handle, px(-72.));
                        cx.notify();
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
            .on_action(cx.listener(|this, _: &crate::PasteFiles, _, cx| {
                if this.snapshot.book.editable() && !this.snapshot.is_active {
                    let id = this.book_id.clone();
                    let _ = this
                        .parent
                        .update(cx, |app, cx| app.paste_cover_for_book(&id, cx));
                }
            }))
            .on_action(
                cx.listener(|this, action: &AssignBookPresetAction, _, cx| {
                    if this.book_id != action.book_id
                        || !this.snapshot.book.editable()
                        || this.snapshot.is_active
                    {
                        return;
                    }
                    let book_id = action.book_id.clone();
                    let preset_id = action.preset_id.clone();
                    this.snapshot.book.typography_preset_id = preset_id.clone();
                    let _ = this.parent.update(cx, |app, cx| {
                        app.assign_book_typography_preset(&book_id, preset_id, cx);
                    });
                    cx.notify();
                }),
            )
            .on_action(cx.listener(|this, action: &OpenNewPresetAction, _, cx| {
                let assign = action.assign_to_book_id.clone();
                let _ = this.parent.update(cx, |app, cx| {
                    app.open_preset_editor_window(None, assign, cx);
                });
            }))
            .child(
                self.title_bar_view
                    .clone()
                    .cached(CachedWindowTitleBar::cache_style()),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("book-details-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll_handle)
                            .px_6()
                            .py_5()
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .gap_5()
                                    .when(
                                        book.status.active() && book.status != Status::Inspecting,
                                        |body| {
                                            let pct =
                                                (book.progress.clamp(0.0, 1.0) * 100.0).round()
                                                    as u32;
                                            body.child(
                                                div()
                                                    .rounded_lg()
                                                    .border_1()
                                                    .border_color(colors.border)
                                                    .bg(colors.secondary)
                                                    .p_3p5()
                                                    .flex()
                                                    .flex_col()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .gap_2()
                                                            .child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .truncate()
                                                                    .text_xs()
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(
                                                                        colors.muted_foreground,
                                                                    )
                                                                    .child(if book.message.is_empty() {
                                                                        book.status
                                                                            .label()
                                                                            .to_owned()
                                                                    } else {
                                                                        book.message.clone()
                                                                    }),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex()
                                                                    .items_center()
                                                                    .flex_shrink_0()
                                                                    .gap_2()
                                                                    .child(
                                                                        div()
                                                                            .text_xs()
                                                                            .font_weight(
                                                                                FontWeight::MEDIUM,
                                                                            )
                                                                            .text_color(
                                                                                colors.foreground,
                                                                            )
                                                                            .child(format!(
                                                                                "{pct}%"
                                                                            )),
                                                                    )
                                                                    .when(is_active, |row| {
                                                                        row.child(
                                                                            Button::new(
                                                                                "book-win-cancel-active",
                                                                            )
                                                                            .outline()
                                                                            .small()
                                                                            .compact()
                                                                            .icon(I::X)
                                                                            .label("Cancel")
                                                                            .tooltip(
                                                                                "Cancel active conversion",
                                                                            )
                                                                            .on_click(cx.listener(
                                                                                |this, _, _, cx| {
                                                                                    let _ = this
                                                                                        .parent
                                                                                        .update(
                                                                                            cx,
                                                                                            |app, cx| {
                                                                                                app.cancel_active_job(cx);
                                                                                            },
                                                                                        );
                                                                                },
                                                                            )),
                                                                        )
                                                                    }),
                                                            ),
                                                    )
                                                    .child(ProgressMeter::new(
                                                        book.progress,
                                                        px(5.),
                                                    )),
                                            )
                                        },
                                    )
                                    .when(
                                        book.status == Status::Failed && !book.message.is_empty(),
                                        |body| {
                                            body.child(
                                                div()
                                                    .rounded_lg()
                                                    .border_1()
                                                    .border_color(colors.border)
                                                    .bg(colors.secondary)
                                                    .p_3p5()
                                                    .flex()
                                                    .items_start()
                                                    .justify_between()
                                                    .gap_3()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .flex()
                                                            .items_start()
                                                            .gap_2()
                                                            .child(
                                                                Icon::new(I::CircleAlert)
                                                                    .size_4()
                                                                    .mt_0p5()
                                                                    .text_color(colors.warning),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_sm()
                                                                    .text_color(colors.warning)
                                                                    .child(truncate_message(
                                                                        &book.message,
                                                                        320,
                                                                    )),
                                                            ),
                                                    )
                                                    .child(
                                                        Button::new("book-win-logs")
                                                            .outline()
                                                            .small()
                                                            .label("Logs")
                                                            .on_click(cx.listener(
                                                                |this, _, _, cx| {
                                                                    let _ = this.parent.update(
                                                                        cx,
                                                                        |app, _| {
                                                                            app.reveal_logs();
                                                                        },
                                                                    );
                                                                },
                                                            )),
                                                    ),
                                            )
                                        },
                                    )
                                    .child(metadata_section)
                                    .when_some(pdf_mode_section, |body, sec| body.child(sec))
                                    .when_some(reading_preset_section, |body, sec| body.child(sec))
                                    .when_some(toc_section, |body, sec| body.child(sec))
                                    .when_some(comic_section, |body, sec| body.child(sec))
                                    .child(overrides_section),
                            ),
                    )
                    .child(
                        div().absolute().inset_0().child(
                            Scrollbar::vertical(&self.scroll_handle)
                                .id("book-details-scrollbar")
                                .viewport_from_layout(),
                        ),
                    ),
            )
            .child(footer)
            .into_any_element()
    }
}
