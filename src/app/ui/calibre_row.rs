use super::super::actions::*;
use super::super::components::BookCoverThumb;
use super::super::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, native_menu::NativeMenu, *},
};

impl KindleThing {
    pub(super) fn calibre_book_row(
        &self,
        entry: &CalibreBookEntry,
        entry_ix: usize,
        row_ix: usize,
        total_matched: usize,
        cover_img: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let is_first = row_ix == 0;
        let is_last = row_ix + 1 == total_matched;
        let already = self.is_calibre_entry_in_queue(entry);
        let kindle_match = self
            .calibre_on_kindle
            .get(entry_ix)
            .and_then(Option::as_ref);
        let is_selected = self.selected_calibre_dirs.contains(&entry.book_dir);
        let is_focused = self.focused_row_index == Some(row_ix);
        let series_badge = entry.series.as_deref().and_then(|series| {
            crate::engine::metadata::format_series_badge(
                series,
                entry.series_index.as_deref().unwrap_or(""),
            )
        });
        let author_text = entry.author_display();
        let mut sub_parts: Vec<String> = Vec::new();
        if !author_text.is_empty() {
            sub_parts.push(author_text);
        }
        sub_parts.push(entry.primary_format.to_ascii_uppercase());
        if let Some(stars) = entry.rating
            && stars > 0
        {
            sub_parts.push("★".repeat(stars.min(5) as usize));
        }
        div()
            .id(("calibre-row", entry_ix))
            .relative()
            .overflow_hidden()
            .w_full()
            .px_4()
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
            .hover(move |s| {
                s.bg(if is_selected {
                    colors.accent.opacity(0.75)
                } else {
                    colors.secondary
                })
            })
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                let Some(dir) = this.calibre_books.get(entry_ix).map(|e| e.book_dir.clone()) else {
                    return;
                };
                this.toggle_calibre_selection(row_ix, dir, ev.modifiers(), cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    let Some(book_dir_ctx) = this
                        .calibre_books
                        .get(entry_ix)
                        .map(|e| e.book_dir.to_string_lossy().into_owned())
                    else {
                        return;
                    };
                    this.focus.focus(window, cx);
                    NativeMenu::new()
                        .menu_with_icon_disabled(
                            if already {
                                "Already in queue"
                            } else {
                                "Add to queue"
                            },
                            Icon::new(I::Plus),
                            already,
                            Box::new(AddCalibreBookAction {
                                book_dir: book_dir_ctx.clone(),
                            }),
                        )
                        .menu_with_icon(
                            "Show folder",
                            Icon::new(I::FolderOpen),
                            Box::new(RevealCalibreBookAction {
                                book_dir: book_dir_ctx,
                            }),
                        )
                        .show(ev.position, window, cx);
                }),
            )
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .id(("calibre-check", entry_ix))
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
                                    let Some(dir) = this
                                        .calibre_books
                                        .get(entry_ix)
                                        .map(|e| e.book_dir.clone())
                                    else {
                                        return;
                                    };
                                    this.toggle_calibre_selection(row_ix, dir, ev.modifiers, cx);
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
                    .child(BookCoverThumb::new(cover_img, px(36.), px(48.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .h(px(20.))
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .truncate()
                                            .child(entry.title.clone()),
                                    )
                                    .when_some(series_badge, |row, badge| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .max_w(px(220.))
                                                .h(px(18.))
                                                .px_1p5()
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(colors.border)
                                                .bg(colors.secondary)
                                                .flex()
                                                .items_center()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(colors.muted_foreground)
                                                .child(div().min_w_0().truncate().child(badge)),
                                        )
                                    })
                                    .when_some(kindle_match, |row, km| {
                                        let (label, fg, bg) = if km.is_upgradeable_to_kfx() {
                                            (
                                                format!("Upgrade {} → KFX", km.format),
                                                colors.primary,
                                                colors.primary.opacity(0.14),
                                            )
                                        } else if km.is_drm_protected {
                                            (
                                                "On Kindle (DRM)".to_owned(),
                                                colors.warning,
                                                colors.warning.opacity(0.14),
                                            )
                                        } else if km.is_kfx {
                                            (
                                                "On Kindle (KFX)".to_owned(),
                                                colors.success,
                                                colors.success.opacity(0.14),
                                            )
                                        } else {
                                            (
                                                "On Kindle".to_owned(),
                                                colors.success,
                                                colors.success.opacity(0.14),
                                            )
                                        };
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .h(px(18.))
                                                .px_1p5()
                                                .rounded_sm()
                                                .bg(bg)
                                                .flex()
                                                .items_center()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(fg)
                                                .child(label),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .truncate()
                                    .child(sub_parts.join(" · ")),
                            ),
                    ),
            )
            .child(
                div()
                    .id(("calibre-add-wrap", entry_ix))
                    .flex_shrink_0()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new(("calibre-add", entry_ix))
                            .outline()
                            .small()
                            .label(if already { "In queue" } else { "Add" })
                            .disabled(already)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                if let Some(entry) = this.calibre_books.get(entry_ix).cloned() {
                                    this.import_calibre_entries(vec![entry], true, window, cx);
                                }
                            })),
                    ),
            )
            .into_any_element()
    }
}
