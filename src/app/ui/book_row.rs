use super::super::components::{BookCoverThumb, ProgressMeter};
use super::super::*;
use super::icon;
use crate::model::human_bytes;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, *},
};

impl KindleThing {
    pub(super) fn book_row(
        &self,
        book: &Book,
        book_ix: usize,
        row_ix: usize,
        total_matched: usize,
        cover_img: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let is_first = row_ix == 0;
        let is_last = row_ix + 1 == total_matched;
        let completed = self.completed_view;
        let is_selected = if completed {
            self.selected_completed_ids.contains(&book.id)
        } else {
            self.selected_queue_ids.contains(&book.id)
        };
        let is_focused = self.focused_row_index == Some(row_ix);
        let color = match book.status {
            Status::Complete => colors.success,
            Status::Failed => colors.warning,
            _ => colors.muted_foreground,
        };
        let preset_name = book
            .typography_preset_id
            .as_deref()
            .and_then(|pid| self.settings.preset_by_id(pid))
            .map(|p| p.name.as_str());
        let subtitle_text = if book.kind == "comic" {
            let label = if book.direction == "rtl" {
                "Manga"
            } else {
                "Comic"
            };
            format!(
                "{label} · {} pages · {}",
                book.pages,
                human_bytes(book.source_bytes)
            )
        } else if book.kind.is_empty() {
            if book.status == Status::Inspecting {
                "Reading files…".into()
            } else {
                "Unrecognized item".into()
            }
        } else if let Some(preset) = preset_name {
            format!("Book · {} · {preset}", human_bytes(book.source_bytes))
        } else {
            format!("Book · {}", human_bytes(book.source_bytes))
        };

        // Keep exact uniform vertical chrome across first/middle/last rows
        // (1px top border + 11px top padding == 12px top padding) so virtualized
        // row heights stay pixel-exact with zero hairline gaps or overlaps.
        div()
            .id(("book-row", book_ix))
            .relative()
            .overflow_hidden()
            .w_full()
            .px_3()
            .pb(px(12.))
            .border_x_1()
            .border_b_1()
            .border_color(colors.border)
            .bg(if is_selected {
                colors.accent.opacity(0.6)
            } else if is_focused {
                colors.secondary
            } else {
                colors.background
            })
            .when(is_first, |row| row.pt(px(11.)).border_t_1().rounded_t_lg())
            .when(!is_first, |row| row.pt(px(12.)))
            .when(is_last, |row| row.rounded_b_lg())
            .cursor_pointer()
            .hover(move |style| {
                style.bg(if is_selected {
                    colors.accent.opacity(0.75)
                } else {
                    colors.secondary
                })
            })
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                let Some(id) = this.books.get(book_ix).map(|b| b.id.clone()) else {
                    return;
                };
                let mods = ev.modifiers();
                if mods.shift || mods.platform || mods.control {
                    this.toggle_queue_selection(row_ix, id, mods, completed, cx);
                } else {
                    this.focused_row_index = Some(row_ix);
                    this.open_book_details_window(id, cx);
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    let Some(id) = this.books.get(book_ix).map(|b| b.id.clone()) else {
                        return;
                    };
                    this.show_book_context_menu(&id, event.position, window, cx);
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .id(("book-check", book_ix))
                            .size_6()
                            .flex_shrink_0()
                            .rounded_sm()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .text_color(if is_selected {
                                colors.foreground
                            } else {
                                colors.muted_foreground
                            })
                            .hover(move |s| s.text_color(colors.foreground))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    let Some(id) = this.books.get(book_ix).map(|b| b.id.clone())
                                    else {
                                        return;
                                    };
                                    this.toggle_queue_selection(
                                        row_ix,
                                        id,
                                        ev.modifiers,
                                        completed,
                                        cx,
                                    );
                                }),
                            )
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(
                                Icon::new(if is_selected {
                                    I::SquareCheck
                                } else {
                                    I::Square
                                })
                                .size_4(),
                            ),
                    )
                    .child(
                        BookCoverThumb::new(cover_img, px(42.), px(58.))
                            .contain()
                            .borderless(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(self.book_row_title_line(book, book_ix, completed, cx))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(colors.muted_foreground)
                                    .truncate()
                                    .child(subtitle_text),
                            )
                            .child({
                                let status_line =
                                    if book.status == Status::Failed && !book.message.is_empty() {
                                        book.message.clone()
                                    } else if book.status.active() && !book.message.is_empty() {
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
                            let cancelling =
                                self.cancelling_id.as_deref() == Some(book.id.as_str());
                            view.child(
                                div()
                                    .id(("cancel-book-wrap", book_ix))
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .flex_shrink_0()
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(|_, _, cx| cx.stop_propagation())
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(colors.foreground)
                                            .child(format!("{pct}%")),
                                    )
                                    .child(
                                        Button::new(("cancel-book", book_ix))
                                            .outline()
                                            .small()
                                            .icon(I::X)
                                            .label(if cancelling {
                                                "Cancelling…"
                                            } else {
                                                "Cancel"
                                            })
                                            .disabled(cancelling)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.cancel_active_job(cx);
                                            })),
                                    ),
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
                            .child(ProgressMeter::new(book.progress, px(6.))),
                    )
                },
            )
            .into_any_element()
    }
}
