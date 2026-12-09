use super::super::components::ProgressMeter;
use super::super::*;
use super::CONTENT_MAX_W;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, *},
};

impl KindleThing {
    #[cfg(feature = "fake-ui")]
    pub(super) fn fake_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        div()
            .px_6()
            .py_2()
            .flex_shrink_0()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.secondary)
            .child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_W))
                    .mx_auto()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .child("Fake UI mode"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("fake-toggle-usb")
                                    .outline()
                                    .small()
                                    .label(if self.device_detected {
                                        "Unplug Kindle"
                                    } else {
                                        "Plug in Kindle"
                                    })
                                    .disabled(!self.engine_ready())
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.fake_toggle_usb(cx)),
                                    ),
                            )
                            .child(
                                Button::new("fake-add-sample")
                                    .outline()
                                    .small()
                                    .label("+ Sample")
                                    .disabled(!self.engine_ready())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.fake_add_sample(window, cx)
                                    })),
                            )
                            .child(
                                Button::new("fake-update")
                                    .outline()
                                    .small()
                                    .label("Simulate update")
                                    .disabled(
                                        self.update_state.is_busy()
                                            || matches!(
                                                self.update_state,
                                                UpdateState::ReadyToRestart { .. }
                                            ),
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.start_update(false, window, cx)
                                    })),
                            )
                            .child({
                                let btn = Button::new("fake-toggle-fps")
                                    .small()
                                    .label(if self.show_fps { "FPS · on" } else { "FPS" })
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_fps(cx)));
                                if self.show_fps {
                                    btn.primary()
                                } else {
                                    btn.outline()
                                }
                            })
                            .child(
                                Button::new("fake-reset")
                                    .outline()
                                    .small()
                                    .label("Reset")
                                    .disabled(self.active.is_some())
                                    .on_click(cx.listener(|this, _, _, cx| this.fake_reset(cx))),
                            ),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let eligible = self.eligible_for_batch;
        let active = self.active.is_some();
        let needs_conversion = self.needs_conversion;

        div()
            .h(px(60.))
            .flex_shrink_0()
            .px_6()
            .border_t_1()
            .border_color(colors.border)
            .flex()
            .items_center()
            .child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_W))
                    .mx_auto()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(div().flex_1().min_w_0().when_some(
                        self.batch_progress(),
                        |view, (done, total, overall)| {
                            let pct = (overall * 100.0).round() as u32;
                            view.child(
                                div()
                                    .w_full()
                                    .max_w(px(360.))
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(colors.muted_foreground)
                                                    .child(format!("{done} of {total} completed")),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(colors.foreground)
                                                    .child(format!("{pct}%")),
                                            ),
                                    )
                                    .child(ProgressMeter::new(overall, px(5.))),
                            )
                        },
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_shrink_0()
                            .when(!active, |view| {
                                view.child(
                                    Button::new("convert-only")
                                        .outline()
                                        .label("Convert only")
                                        .disabled(!needs_conversion || !self.engine_ready())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.start_batch(false, cx)
                                        })),
                                )
                                .child(
                                    Button::new("convert-copy")
                                        .primary()
                                        .icon(I::ArrowRight)
                                        .label("Convert & copy")
                                        .disabled(!eligible || !self.engine_ready())
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.start_batch(true, cx)
                                            }),
                                        ),
                                )
                            })
                            .when(active, |view| {
                                let cancelling = self.cancelling_id.is_some();
                                view.child(
                                    Button::new("stop-batch")
                                        .outline()
                                        .label(if self.running {
                                            "Stop after this book"
                                        } else {
                                            "Finishing this book…"
                                        })
                                        .disabled(!self.running || cancelling)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.running = false;
                                            this.pending.clear();
                                            this.batch_total = this.batch_completed + 1;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("cancel-now")
                                        .outline()
                                        .icon(I::X)
                                        .label(if cancelling {
                                            "Cancelling…"
                                        } else {
                                            "Cancel now"
                                        })
                                        .disabled(cancelling)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.cancel_active_job(cx);
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    fn batch_progress(&self) -> Option<(usize, usize, f32)> {
        let active_id = self.active.as_ref()?;
        let total = self
            .batch_total
            .max(self.batch_completed + self.pending.len() + 1);
        if total <= 1 {
            return None;
        }
        let active_frac = self
            .books
            .iter()
            .find(|b| &b.id == active_id)
            .map(|b| b.progress.clamp(0.0, 1.0))
            .unwrap_or(0.0);
        let overall =
            ((self.batch_completed as f32 + active_frac) / (total as f32)).clamp(0.0, 1.0);
        Some((self.batch_completed, total, overall))
    }

    pub(super) fn reader_notes_screen(&self, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        let w_close = weak.clone();
        let w_refresh = weak.clone();
        let w_tab = weak.clone();
        let w_vocab_filter = weak.clone();
        let w_export_clippings = weak.clone();
        let w_export_vocab = weak;

        let callbacks = reader_notes_view::ReaderNotesCallbacks {
            on_close: Rc::new(move |window, cx| {
                let _ = w_close.update(cx, |this, cx| {
                    this.reader_notes_view = false;
                    this.selection_anchor = None;
                    this.focused_row_index = None;
                    this.focus.focus(window, cx);
                    cx.notify();
                });
            }),
            on_refresh: Rc::new(move |_window, cx| {
                let _ = w_refresh.update(cx, |this, cx| {
                    this.refresh_reader_notes(cx);
                });
            }),
            on_switch_tab: Rc::new(move |tab, _window, cx| {
                let _ = w_tab.update(cx, |this, cx| {
                    if this.reader_notes.active_tab != tab {
                        this.reader_notes.active_tab = tab;
                        window_vlist::scroll_handle_to_top(&this.reader_notes.scroll_handle);
                        cx.notify();
                    }
                });
            }),
            on_set_vocab_filter: Rc::new(move |filter, _window, cx| {
                let _ = w_vocab_filter.update(cx, |this, cx| {
                    if this.reader_notes.vocab_filter != filter {
                        this.reader_notes.vocab_filter = filter;
                        window_vlist::scroll_handle_to_top(&this.reader_notes.scroll_handle);
                        cx.notify();
                    }
                });
            }),
            on_export_clippings: Rc::new(move |window, cx| {
                let _ = w_export_clippings.update(cx, |this, cx| {
                    this.pick_export_reader_clippings(window, cx);
                });
            }),
            on_export_vocab: Rc::new(move |window, cx| {
                let _ = w_export_vocab.update(cx, |this, cx| {
                    this.pick_export_reader_vocab(window, cx);
                });
            }),
        };

        reader_notes_view::render_reader_notes_view(
            &self.reader_notes,
            self.is_device_online(),
            self.active.is_some() || !self.engine_ready(),
            callbacks,
            cx,
        )
    }
}
