use super::{HighlightRow, ReaderNotesState};
use crate::components::{EmptyState, MutedText};
use gpui_kit::{
    assets::IconName as I,
    component::{Icon, ThemeColor, scroll::Scrollbar},
    prelude::FluentBuilder,
    *,
};
use kt_device::clippings::{BookClippings, ClippingEntry, ClippingKind};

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
    device_online: bool,
    colors: ThemeColor,
) -> AnyElement {
    if state.loading && state.clippings.is_empty() {
        return centered_box(empty_card(
            I::Highlighter,
            "Reading My Clippings.txt from Kindle…",
            colors,
        ));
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
        return centered_box(empty_card(empty_icon, empty_title, colors));
    }

    if state.filtered_highlight_rows.is_empty() {
        return centered_box(
            div()
                .w_full()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .p_4()
                .child(MutedText::new("No highlights or notes match your search."))
                .into_any_element(),
        );
    }

    let clippings = state.clippings.clone();
    let rows = state.filtered_highlight_rows.clone();
    let total_rows = rows.len();

    div()
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .child(
            list(state.highlights_list.clone(), move |row_ix, _, _| {
                let Some(&row) = rows.get(row_ix) else {
                    return div().into_any_element();
                };
                let is_very_last = row_ix + 1 == total_rows;
                let inner = match row {
                    HighlightRow::BookHeader {
                        book_ix,
                        match_count,
                        is_first,
                    } => {
                        let Some(book) = clippings.get(book_ix) else {
                            return div().into_any_element();
                        };
                        render_book_header_row(book, match_count, is_first, colors)
                    }
                    HighlightRow::Clipping {
                        book_ix,
                        entry_ix,
                        is_first_in_book,
                        is_last_in_book,
                    } => {
                        let Some(entry) =
                            clippings.get(book_ix).and_then(|b| b.entries.get(entry_ix))
                        else {
                            return div().into_any_element();
                        };
                        render_clipping_row(entry, is_first_in_book, is_last_in_book, colors)
                    }
                };
                div()
                    .w_full()
                    .px_6()
                    .when(is_very_last, |el| el.pb_6())
                    .child(div().w_full().max_w(px(860.)).mx_auto().child(inner))
                    .into_any_element()
            })
            .size_full(),
        )
        .child(
            div().absolute().inset_0().child(
                Scrollbar::vertical(&state.highlights_list)
                    .id("reader-notes-highlights-scrollbar")
                    .viewport_from_layout(),
            ),
        )
        .into_any_element()
}

fn centered_box(child: AnyElement) -> AnyElement {
    div()
        .w_full()
        .px_6()
        .pb_6()
        .child(div().w_full().max_w(px(860.)).mx_auto().child(child))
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

fn render_book_header_row(
    book: &BookClippings,
    entry_count: usize,
    is_first: bool,
    colors: ThemeColor,
) -> Div {
    let count_badge = if entry_count == 1 {
        "1 clipping".to_owned()
    } else {
        format!("{entry_count} clippings")
    };

    div()
        .w_full()
        .when(!is_first, |el| el.mt_4())
        .px_4()
        .py_3()
        .rounded_t_lg()
        .border_1()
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
                                .child(book.title.clone()),
                        )
                        .when(!book.author.trim().is_empty(), |c| {
                            c.child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .truncate()
                                    .child(book.author.clone()),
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
        )
}

fn render_clipping_row(
    entry: &ClippingEntry,
    is_first_in_book: bool,
    is_last_in_book: bool,
    colors: ThemeColor,
) -> Div {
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
    let loc_text = format_clipping_location(entry);

    div()
        .w_full()
        .px_4()
        .py_3()
        .border_x_1()
        .border_color(colors.border)
        .bg(colors.background)
        .when(!is_first_in_book, |row| row.border_t_1())
        .when(is_last_in_book, |row| row.border_b_1().rounded_b_lg())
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
                .when_some(entry.added_on.clone(), |meta, added| {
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
                            .child(entry.body.clone()),
                    ),
            )
        })
}
