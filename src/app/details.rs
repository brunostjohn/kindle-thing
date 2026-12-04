use super::ui::{icon, muted};
use super::*;
use crate::model::human_bytes;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, input::Input, *},
};

fn truncate_message(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

impl KindleThing {
    pub(super) fn details(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let Some(book) = self
            .books
            .iter()
            .find(|book| Some(&book.id) == self.selected.as_ref())
        else {
            return div().into_any_element();
        };
        let editable = book.editable() && self.active.as_ref() != Some(&book.id);
        let identity = book.id.clone();
        let retry_id = identity.clone();
        let requeue_id = identity.clone();
        let source = book.source.clone();
        let comic = book.kind == "comic";
        let engine_ready = self.engine_ready();

        div()
            .id("details-scroll")
            .w(px(280.))
            .flex_shrink_0()
            .h_full()
            .overflow_y_scroll()
            .border_l_1()
            .border_color(colors.border)
            .p_5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .mb_5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Book details"),
                    )
                    .child(
                        Button::new("close-details")
                            .ghost()
                            .small()
                            .icon(I::X)
                            .tooltip("Close details")
                            .on_click(cx.listener(|this, _, _, cx| this.clear_selection(cx))),
                    ),
            )
            .child(
                div().flex().justify_center().mb_5().child(
                    div()
                        .w(px(100.))
                        .h(px(140.))
                        .rounded_md()
                        .overflow_hidden()
                        .bg(colors.muted)
                        .when_some(book.cover.clone(), |view, path| {
                            view.child(img(path).size_full().object_fit(ObjectFit::Contain))
                        }),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .mb_4()
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child("Title"))
                    .child(if editable {
                        Input::new(&self.title_input).into_any_element()
                    } else {
                        div().text_sm().child(book.title.clone()).into_any_element()
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .mb_5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child("Author"),
                    )
                    .child(if editable {
                        Input::new(&self.author_input).into_any_element()
                    } else {
                        div()
                            .text_sm()
                            .child(if book.author.is_empty() {
                                "—".into()
                            } else {
                                book.author.clone()
                            })
                            .into_any_element()
                    }),
            )
            .when(comic, |view| {
                view.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .mb_5()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child("Reading direction"),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    Button::new("rtl")
                                        .outline()
                                        .small()
                                        .label("Right to left")
                                        .disabled(!editable)
                                        .when(book.direction == "rtl", |button| {
                                            button.bg(colors.border)
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_direction("rtl", cx)
                                        })),
                                )
                                .child(
                                    Button::new("ltr")
                                        .outline()
                                        .small()
                                        .label("Left to right")
                                        .disabled(!editable)
                                        .when(book.direction == "ltr", |button| {
                                            button.bg(colors.border)
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_direction("ltr", cx)
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .mt_2()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child("Image quality"),
                        )
                        .child(
                            Button::new("compression")
                                .outline()
                                .small()
                                .label(if book.compress {
                                    "Smart compression · on"
                                } else {
                                    "Keep original JPEGs"
                                })
                                .disabled(!editable)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_compression(cx)
                                })),
                        )
                        .child(muted(
                            "Color stays color. Page dimensions and spreads are preserved.",
                            cx,
                        ))
                        .child(muted(
                            "Pages follow filename order: 1, 2, 10. The first page becomes the cover.",
                            cx,
                        )),
                )
            })
            .when(!comic && !book.kind.is_empty(), |view| {
                view.child(
                    div()
                        .mb_5()
                        .text_sm()
                        .text_color(colors.muted_foreground)
                        .child(
                            "Text stays reflowable, with adjustable fonts and the original book's cover.",
                        ),
                )
            })
            .child(
                div()
                    .border_t_1()
                    .border_color(colors.border)
                    .pt_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .items_center()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(icon(match book.status {
                                        Status::Complete => I::CircleCheck,
                                        Status::Failed => I::CircleAlert,
                                        _ => I::Info,
                                    }))
                                    .child(book.status.label()),
                            )
                            .when(
                                book.status.active() && book.status != Status::Inspecting,
                                |view| {
                                    let pct =
                                        (book.progress.clamp(0.0, 1.0) * 100.0).round() as u32;
                                    view.child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(colors.foreground)
                                            .child(format!("{pct}%")),
                                    )
                                },
                            ),
                    )
                    .when(
                        book.status.active() && book.status != Status::Inspecting,
                        |view| {
                            view.child(
                                div()
                                    .h(px(6.))
                                    .w_full()
                                    .rounded_full()
                                    .bg(colors.border)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(book.progress.clamp(0.0, 1.0)))
                                            .rounded_full()
                                            .bg(colors.foreground),
                                    ),
                            )
                        },
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(if book.status == Status::Failed {
                                colors.warning
                            } else {
                                colors.muted_foreground
                            })
                            .child(truncate_message(&book.message, 320)),
                    )
                    .when(book.output_bytes > 0, |view| {
                        let format = book
                            .output
                            .as_ref()
                            .and_then(|p| p.extension())
                            .and_then(|e| e.to_str())
                            .map(str::to_ascii_uppercase)
                            .unwrap_or_else(|| "KFX".into());
                        view.child(muted(
                            format!("{format} · {}", human_bytes(book.output_bytes)),
                            cx,
                        ))
                    })
                    .when_some(book.output.clone(), |view, output| {
                        view.child(
                            Button::new("reveal-output")
                                .outline()
                                .small()
                                .icon(I::FolderOpen)
                                .label("Show converted book")
                                .on_click(cx.listener(move |this, _, _, _| this.reveal(&output))),
                        )
                    })
                    .when(book.status == Status::Failed, |view| {
                        view.child(
                            Button::new("retry-book")
                                .primary()
                                .small()
                                .label("Retry this book")
                                .disabled(self.active.is_some() || !engine_ready)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.retry_book(&retry_id, cx)
                                })),
                        )
                    })
                    .when(book.status == Status::Complete, |view| {
                        view.child(
                            Button::new("requeue-book")
                                .outline()
                                .small()
                                .label("Queue again")
                                .disabled(self.active.as_ref() == Some(&requeue_id))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.requeue_book(&requeue_id, window, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new("source-folder")
                            .ghost()
                            .small()
                            .justify_start()
                            .label("Show source")
                            .on_click(cx.listener(move |this, _, _, _| this.reveal(&source))),
                    )
                    .child(
                        Button::new("logs-folder")
                            .ghost()
                            .small()
                            .justify_start()
                            .label("View conversion logs")
                            .on_click(cx.listener(|this, _, _, _| this.reveal_logs())),
                    )
                    .when(
                        !book.status.active() && self.active.as_ref() != Some(&book.id),
                        |view| {
                            view.child(
                                Button::new("remove-book")
                                    .ghost()
                                    .small()
                                    .justify_start()
                                    .label("Remove from list")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_book(&identity, cx)
                                    })),
                            )
                        },
                    )
                    .child(
                        div()
                            .mt_2()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child(
                                "Removes the temporary converted copy. Originals and Kindle copies are untouched.",
                            ),
                    ),
            )
            .into_any_element()
    }

    fn retry_book(&mut self, identity: &str, cx: &mut Context<Self>) {
        self.flush_metadata();
        if self.active.is_some() || !self.engine_ready() {
            return;
        }
        let inspect_target = {
            let Some(book) = self.books.iter_mut().find(|book| book.id == identity) else {
                return;
            };
            if book.kind.is_empty() {
                book.status = Status::Inspecting;
                book.progress = 0.0;
                book.message = "Reading book details".into();
                Some(book.source.clone())
            } else {
                None
            }
        };
        if let Some(source) = inspect_target {
            if !self.send(Request::Inspect {
                id: identity.to_owned(),
                source,
            }) {
                if let Some(book) = self.books.iter_mut().find(|book| book.id == identity) {
                    book.status = Status::Failed;
                    book.message = "The conversion engine is unavailable.".into();
                }
            }
            self.persist();
            cx.notify();
        } else {
            let has_output = self
                .books
                .iter()
                .find(|book| book.id == identity)
                .is_some_and(|book| book.output.is_some());
            self.pending = VecDeque::from([identity.to_owned()]);
            self.batch_total = 1;
            self.batch_completed = 0;
            self.copy_mode = self.copy_mode || has_output;
            self.running = true;
            self.dispatch_next(cx);
        }
    }

    fn set_direction(&mut self, direction: &str, cx: &mut Context<Self>) {
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            Some(&book.id) == self.selected.as_ref()
                && Some(&book.id) != self.active.as_ref()
                && book.editable()
        }) {
            if book.direction != direction {
                book.direction = direction.into();
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.persist();
            cx.notify();
        }
    }

    fn toggle_compression(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            Some(&book.id) == self.selected.as_ref()
                && Some(&book.id) != self.active.as_ref()
                && book.editable()
        }) {
            book.compress = !book.compress;
            book.invalidate_output_on_edit();
            changed = true;
        }
        if changed {
            self.persist();
            cx.notify();
        }
    }
}
