use super::*;
use crate::model::human_bytes;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, *},
};

pub(super) fn muted(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

pub(super) fn icon(name: I) -> Icon {
    Icon::new(name).size_4()
}

impl Render for KindleThing {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let eligible = self.books.iter().any(|book| {
            !book.kind.is_empty()
                && matches!(book.status, Status::Queued | Status::Ready | Status::Failed)
        });
        let active = self.active.is_some();
        let needs_conversion = self.books.iter().any(|book| {
            !book.kind.is_empty() && matches!(book.status, Status::Queued | Status::Failed)
        });
        div()
            .id("kindle-thing")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.background)
            .text_color(colors.foreground)
            .text_base()
            .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.import_paths(paths.0.to_vec(), window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &crate::OpenBooks, window, cx| this.pick(false, window, cx)),
            )
            .on_action(cx.listener(|this, _: &crate::Quit, _, cx| {
                if this.can_close(cx) {
                    cx.quit();
                }
            }))
            .on_action(cx.listener(|this, _: &crate::UseSystemAppearance, window, cx| {
                this.set_appearance(Appearance::System, window, cx)
            }))
            .on_action(cx.listener(|this, _: &crate::UseLightAppearance, window, cx| {
                this.set_appearance(Appearance::Light, window, cx)
            }))
            .on_action(cx.listener(|this, _: &crate::UseDarkAppearance, window, cx| {
                this.set_appearance(Appearance::Dark, window, cx)
            }))
            .child(self.title_bar(cx))
            .child(div().flex().flex_1().min_h_0()
            .child(self.sidebar(cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(92.)).flex_shrink_0()
                            .px_8()
                            .flex()
                            .items_center()
                            .justify_between()
                            .border_b_1()
                            .border_color(colors.border)
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div().text_2xl().font_weight(FontWeight::SEMIBOLD).child(
                                            if self.completed_view {
                                                "On your Kindle"
                                            } else {
                                                "Transfer queue"
                                            },
                                        ),
                                    )
                                    .child(muted(if self.completed_view {
                                        "Books copied to your Kindle, ready to read."
                                    } else {
                                        "A little less managing files. A little more reading."
                                    }, cx)),
                            )
                            .child(
                                Button::new("output-folder")
                                    .ghost()
                                    .icon(I::FolderOpen)
                                    .label("Output folder")
                                    .on_click(cx.listener(|this, _, _, _| {
                                        this.open_output_folder()
                                    })),
                            ),
                    )
                    .when_some(self.notice.clone(), |view, notice| {
                        view.child(
                            div()
                                .mx_8()
                                .flex_shrink_0()
                                .mt_5()
                                .p_3()
                                .rounded_md()
                                .border_1()
                                .border_color(colors.border)
                                .bg(colors.secondary)
                                .flex()
                                .gap_3()
                                .items_start()
                                .child(icon(I::Info).mt_0p5())
                                .child(div().flex_1().text_sm().child(notice))
                                .child(
                                    Button::new("dismiss-notice")
                                        .ghost()
                                        .small()
                                        .icon(I::X)
                                        .tooltip("Dismiss")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.notice = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .flex()
                            .child(self.queue(cx))
                            .when(self.selected.is_some(), |view| view.child(self.details(cx))),
                    )
                    .child(
                        div()
                            .h(px(80.)).flex_shrink_0()
                            .px_8()
                            .border_t_1()
                            .border_color(colors.border)
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .pr_4()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .truncate()
                                            .child(self.footer_title()),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(colors.muted_foreground)
                                            .truncate()
                                            .child(self.footer_subtitle()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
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
                                    })
                                    .child(if active {
                                        Button::new("stop-batch")
                                            .outline()
                                            .label(if self.running {
                                                "Stop after this book"
                                            } else {
                                                "Finishing this book…"
                                            })
                                            .disabled(!self.running)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.running = false;
                                                this.pending.clear();
                                                cx.notify();
                                            }))
                                    } else {
                                        Button::new("convert-copy")
                                            .primary()
                                            .icon(I::ArrowRight)
                                            .label("Convert & copy")
                                            .disabled(!eligible || !self.engine_ready())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.start_batch(true, cx)
                                            }))
                                    }),
                            ),
                    ),
            ))
    }
}

impl KindleThing {
    fn title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        TitleBar::new()
            .bg(cx.theme().background)
            .border_color(cx.theme().border)
            .on_close_window(move |_, window, cx| {
                let allow = weak
                    .update(cx, |this, cx| this.can_close(cx))
                    .unwrap_or(true);
                if allow {
                    window.remove_window();
                }
            })
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.theme().muted_foreground)
                    .child("Kindle Thing"),
            )
    }

    fn footer_title(&self) -> String {
        if let Some(active_id) = &self.active {
            if let Some(book) = self.books.iter().find(|b| &b.id == active_id) {
                let pct = (book.progress.clamp(0.0, 1.0) * 100.0).round() as u32;
                let total = self.batch_total.max(self.batch_completed + self.pending.len() + 1);
                let current = (self.batch_completed + 1).min(total);
                if total > 1 {
                    return format!("Book {current} of {total} · {pct}% — {}", book.title);
                }
                return format!("{} · {pct}%", book.title);
            }
            return format!("Working on your books · {} waiting", self.pending.len());
        }
        let on_kindle = self
            .books
            .iter()
            .filter(|book| book.status == Status::Complete)
            .count();
        if self.books.is_empty() {
            "Your originals always stay untouched.".into()
        } else {
            format!("{} · {on_kindle} on Kindle", book_count(self.books.len()))
        }
    }

    fn footer_subtitle(&self) -> String {
        if let Some(active_id) = &self.active {
            if let Some(book) = self.books.iter().find(|b| &b.id == active_id) {
                if !book.message.is_empty() {
                    return book.message.clone();
                }
                return book.status.label().into();
            }
        }
        if self.connected {
            "Your Kindle stays connected between books.".into()
        } else if self.device_detected && self.device_ejected {
            format!(
                "{} ejected. Unplug or start a transfer to reconnect.",
                self.device_name
            )
        } else if self.device_detected {
            format!("{} detected — ready to copy.", self.device_name)
        } else {
            "You can convert first and plug in your Kindle later.".into()
        }
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let queued = self
            .books
            .iter()
            .filter(|book| book.status != Status::Complete)
            .count();
        let complete = self.books.len() - queued;
        div()
            .w(px(218.))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(colors.sidebar)
            .border_r_1()
            .border_color(colors.border)
            .p_5()
            .child(
                div()
                    .h(px(68.))
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .size_9()
                            .rounded_lg()
                            .bg(colors.foreground)
                            .text_color(colors.background)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(I::BookOpen)),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Kindle Thing"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .mt_4()
                    .child(
                        Button::new("nav-queue")
                            .ghost()
                            .w_full()
                            .h(px(38.))
                            .accessibility_label("Transfer queue")
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .child(icon(I::Layers).flex_shrink_0())
                                    .child(div().flex_1().text_left().child("Transfer queue"))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .child(queued.to_string()),
                                    ),
                            )
                            .when(!self.completed_view, |button| button.bg(colors.accent))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.flush_metadata();
                                this.completed_view = false;
                                this.selected = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("nav-complete")
                            .ghost()
                            .w_full()
                            .h(px(38.))
                            .accessibility_label("Completed")
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .child(icon(I::CircleCheck).flex_shrink_0())
                                    .child(div().flex_1().text_left().child("Completed"))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .child(complete.to_string()),
                                    ),
                            )
                            .when(self.completed_view, |button| button.bg(colors.accent))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.flush_metadata();
                                this.completed_view = true;
                                this.selected = None;
                                cx.notify();
                            })),
                    ),
            )
            .child(div().flex_1())
            .child(
                div()
                    .p_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(icon(I::Tablet))
                            .child(div().size_2().rounded_full().bg(
                                if self.connected || (self.device_detected && !self.device_ejected)
                                {
                                    colors.success
                                } else {
                                    colors.border
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(if self.connected || self.device_detected {
                                        self.device_name.clone()
                                    } else {
                                        "Your Kindle".into()
                                    }),
                            )
                            .child(muted(
                                match self.device_action {
                                    Some(DeviceAction::Connecting) => "Connecting…",
                                    Some(DeviceAction::Ejecting) => "Ejecting…",
                                    None if self.connected => "Connected over USB",
                                    None if self.device_detected && self.device_ejected => {
                                        "Safe to unplug"
                                    }
                                    None if self.device_detected => "Ready over USB",
                                    None => "Connect with a USB cable",
                                },
                                cx,
                            )),
                    )
                    .when(
                        self.connected || (self.device_detected && self.device_ejected),
                        |view| {
                            view.child(
                                Button::new("device-action")
                                    .outline()
                                    .small()
                                    .w_full()
                                    .label(if self.connected {
                                        "Eject Kindle"
                                    } else {
                                        "Reconnect"
                                    })
                                    .disabled(
                                        self.device_busy()
                                            || self.active.is_some()
                                            || !self.engine_ready(),
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.device_action(this.connected, cx)
                                    })),
                            )
                        },
                    ),
            )
            .child(
                div()
                    .mt_4()
                    .flex()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .items_center()
                            .child(icon(match self.engine_state {
                                EngineState::Ready => I::CircleCheck,
                                EngineState::Starting => I::Info,
                                EngineState::Stopped => I::CircleAlert,
                            }))
                            .child(match self.engine_state {
                                EngineState::Ready => "Engine ready",
                                EngineState::Starting => "Starting engine",
                                EngineState::Stopped => "Engine stopped",
                            }),
                    )
                    .child(
                        Button::new("toggle-appearance")
                            .ghost()
                            .small()
                            .icon(match self.appearance {
                                Appearance::System => I::Monitor,
                                Appearance::Light => I::Sun,
                                Appearance::Dark => I::Moon,
                            })
                            .tooltip(format!(
                                "Appearance: {} (click for {})",
                                self.appearance.label(),
                                self.appearance.next().label()
                            ))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let next = this.appearance.next();
                                this.set_appearance(next, window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn queue(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let visible: Vec<_> = self
            .books
            .iter()
            .filter(|book| (book.status == Status::Complete) == self.completed_view)
            .collect();
        div()
            .id("queue-scroll")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .px_8()
            .py_6()
            .when(!self.completed_view, |view| {
                view.child(self.drop_zone(visible.is_empty(), cx))
            })
            .when(!visible.is_empty(), |view| {
                view.child(
                    div()
                        .mt_6()
                        .mb_3()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child(book_count(visible.len())),
                        )
                        .child(muted(
                            if self.completed_view {
                                "Ready to read"
                            } else {
                                "Select a book to adjust settings"
                            },
                            cx,
                        )),
                )
            })
            .children(visible.into_iter().map(|book| self.book_row(book, cx)))
            .when(
                self.completed_view && complete_count(&self.books) == 0,
                |view| {
                    view.child(
                        div()
                            .pt_24()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_3()
                            .text_color(colors.muted_foreground)
                            .child(Icon::new(I::BookCheck).size_8())
                            .child(
                                div()
                                    .text_color(colors.foreground)
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("Your reading pile starts here"),
                            )
                            .child(muted("Books you copy to your Kindle will appear here.", cx)),
                    )
                },
            )
            .into_any_element()
    }

    fn drop_zone(&self, large: bool, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        div()
            .id("drop-zone")
            .w_full()
            .py(if large { px(58.) } else { px(24.) })
            .px_6()
            .rounded_xl()
            .border_1()
            .border_dashed()
            .border_color(colors.border)
            .bg(colors.secondary)
            .flex()
            .flex_col()
            .items_center()
            .gap_3()
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.bg(colors.accent).border_color(colors.success)
            })
            .child(
                div()
                    .size_12()
                    .rounded_xl()
                    .bg(colors.muted)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(I::Upload).size_5()),
            )
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Drop books here"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(colors.muted_foreground)
                    .text_center()
                    .child("A folder of comic pages, or an EPUB / MOBI / AZW3 / KFX book."),
            )
            .child(
                div()
                    .mt_2()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("add-comics")
                            .outline()
                            .icon(I::FolderPlus)
                            .label("Comic folder")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.pick(true, window, cx)),
                            ),
                    )
                    .child(
                        Button::new("add-books")
                            .outline()
                            .icon(I::FilePlus)
                            .label("Book files")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.pick(false, window, cx)),
                            ),
                    ),
            )
            .when(large, |view| {
                view.child(
                    div()
                        .mt_5()
                        .flex()
                        .gap_6()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child("Color covers")
                        .child("Smart compression")
                        .child("Direct USB transfer"),
                )
            })
            .into_any_element()
    }

    fn book_row(&self, book: &Book, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let id = book.id.clone();
        let selected = self.selected.as_ref() == Some(&id);
        let color = match book.status {
            Status::Complete => colors.success,
            Status::Failed => colors.warning,
            _ => colors.muted_foreground,
        };
        div()
            .id(SharedString::from(id.clone()))
            .p_3()
            .mb_2()
            .rounded_lg()
            .border_1()
            .border_color(if selected { colors.ring } else { colors.border })
            .bg(if selected {
                colors.secondary
            } else {
                colors.background
            })
            .cursor_pointer()
            .hover(move |style| style.bg(colors.secondary))
            .on_click(cx.listener(move |this, _, window, cx| this.select(id.clone(), window, cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .w(px(42.))
                            .h(px(58.))
                            .flex_shrink_0()
                            .rounded_sm()
                            .overflow_hidden()
                            .bg(colors.muted)
                            .when_some(book.cover.clone(), |view, path| {
                                view.child(img(path).size_full().object_fit(ObjectFit::Contain))
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(book.title.clone()),
                            )
                            .child(muted(
                                if book.kind == "comic" {
                                    format!(
                                        "Comic · {} pages · {}",
                                        book.pages,
                                        human_bytes(book.source_bytes)
                                    )
                                } else if book.kind.is_empty() {
                                    if book.status == Status::Inspecting {
                                        "Reading files…".into()
                                    } else {
                                        "Unrecognized item".into()
                                    }
                                } else {
                                    format!("Book · {}", human_bytes(book.source_bytes))
                                },
                                cx,
                            ))
                            .child({
                                let status_line = if book.status.active() && !book.message.is_empty()
                                {
                                    format!("{} · {}", book.status.label(), book.message)
                                } else {
                                    book.status.label().to_owned()
                                };
                                div()
                                    .text_xs()
                                    .text_color(color)
                                    .truncate()
                                    .child(status_line)
                            }),
                    )
                    .when(
                        book.status.active() && book.status != Status::Inspecting,
                        |view| {
                            let pct = (book.progress.clamp(0.0, 1.0) * 100.0).round() as u32;
                            view.child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.foreground)
                                    .flex_shrink_0()
                                    .child(format!("{pct}%")),
                            )
                        },
                    )
                    .when(book.status == Status::Complete, |view| {
                        view.child(icon(I::CircleCheck).text_color(colors.success))
                    })
                    .when(book.status == Status::Failed, |view| {
                        view.child(icon(I::CircleAlert).text_color(colors.warning))
                    }),
            )
            .when(
                book.status.active() && book.status != Status::Inspecting,
                |view| {
                    view.child(
                        div()
                            .mt_3()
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
            .into_any_element()
    }
}

fn book_count(count: usize) -> String {
    format!("{count} {}", if count == 1 { "book" } else { "books" })
}

fn complete_count(books: &[Book]) -> usize {
    books
        .iter()
        .filter(|book| book.status == Status::Complete)
        .count()
}
