use super::ReaderNotesState;
use crate::components::{EmptyState, MutedText};
use gpui_kit::{
    assets::IconName as I,
    component::{Icon, ThemeColor},
    prelude::FluentBuilder,
    *,
};
use kt_device::clippings::{BookClippings, ClippingEntry, ClippingKind, filter_clippings};

pub(super) fn format_clipping_location(entry: &ClippingEntry) -> String {
    let mut parts = Vec::new();
    if let Some(ref page) = entry.page {
        parts.push(format!("Page {page}"));
    }
    if let Some(ref loc) = entry.location {
        parts.push(format!("Location {loc}"));
    }
    parts.join(" · ")
}

pub(super) fn render_highlights_tab(
    state: &ReaderNotesState,
    query: &str,
    device_online: bool,
    colors: ThemeColor,
) -> AnyElement {
    if state.loading && state.clippings.is_empty() {
        return empty_card(
            I::Highlighter,
            "Reading My Clippings.txt from Kindle…",
            colors,
        );
    }
    if state.clippings.is_empty() {
        let empty_icon = if !state.loaded_once && !device_online {
            I::Tablet
        } else {
            I::Highlighter
        };
        let empty_title = if !state.loaded_once && !device_online {
            "Connect your Kindle to view highlights & notes"
        } else if !state.loaded_once {
            "Refresh from Kindle to load highlights & notes"
        } else {
            "No highlights found in My Clippings.txt"
        };
        return empty_card(empty_icon, empty_title, colors);
    }

    let filtered_books = filter_clippings(&state.clippings, query);
    if filtered_books.is_empty() {
        return div()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .p_4()
            .child(MutedText::new("No highlights or notes match your search."))
            .into_any_element();
    }

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_4()
        .children(
            filtered_books
                .into_iter()
                .map(|book| render_book_clippings_card(book, colors)),
        )
        .into_any_element()
}

fn empty_card(icon: I, title: &'static str, colors: ThemeColor) -> AnyElement {
    div()
        .w_full()
        .h(px(220.))
        .rounded_lg()
        .border_1()
        .border_color(colors.border)
        .bg(colors.background)
        .flex()
        .items_center()
        .justify_center()
        .child(EmptyState::new(icon, title))
        .into_any_element()
}

fn render_book_clippings_card(book: BookClippings, colors: ThemeColor) -> Div {
    let entry_count = book.entries.len();
    let count_badge = if entry_count == 1 {
        "1 clipping".to_owned()
    } else {
        format!("{entry_count} clippings")
    };

    div()
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(colors.border)
        .bg(colors.background)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div()
                .px_4()
                .py_3()
                .border_b_1()
                .border_color(colors.border)
                .bg(colors.secondary)
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_2p5()
                        .child(
                            Icon::new(I::BookOpen)
                                .size_4()
                                .text_color(colors.muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(colors.foreground)
                                        .truncate()
                                        .child(book.title),
                                )
                                .when(!book.author.trim().is_empty(), |c| {
                                    c.child(
                                        div()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .truncate()
                                            .child(book.author),
                                    )
                                }),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px_2()
                        .py(px(2.))
                        .rounded_sm()
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.background)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.muted_foreground)
                        .child(count_badge),
                ),
        )
        .child(
            div().w_full().flex().flex_col().children(
                book.entries
                    .into_iter()
                    .enumerate()
                    .map(|(e_idx, entry)| render_clipping_row(e_idx, entry, colors)),
            ),
        )
}

fn render_clipping_row(e_idx: usize, entry: ClippingEntry, colors: ThemeColor) -> Div {
    let kind_label = match entry.kind {
        ClippingKind::Highlight => "Highlight",
        ClippingKind::Note => "Note",
        ClippingKind::Bookmark => "Bookmark",
    };
    let accent_bar_color = match entry.kind {
        ClippingKind::Highlight => colors.ring,
        ClippingKind::Note => colors.warning,
        ClippingKind::Bookmark => colors.border,
    };
    let loc_text = format_clipping_location(&entry);

    div()
        .w_full()
        .px_4()
        .py_3()
        .when(e_idx > 0, |row| {
            row.border_t_1().border_color(colors.border)
        })
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded_sm()
                                .border_1()
                                .border_color(colors.border)
                                .bg(colors.secondary)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(match entry.kind {
                                    ClippingKind::Note => colors.warning,
                                    _ => colors.muted_foreground,
                                })
                                .child(kind_label),
                        )
                        .when(!loc_text.is_empty(), |meta| {
                            meta.child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child(loc_text),
                            )
                        }),
                )
                .when_some(entry.added_on, |meta, added| {
                    meta.child(
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child(added),
                    )
                }),
        )
        .when(!entry.body.trim().is_empty(), |row| {
            row.child(
                div()
                    .w_full()
                    .flex()
                    .gap_3()
                    .child(
                        div()
                            .w(px(3.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(accent_bar_color),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(colors.foreground)
                            .child(entry.body),
                    ),
            )
        })
}
