mod highlights;
mod state;
#[cfg(test)]
mod tests;
mod vocab;

pub use state::{
    HighlightRow, NotesActionCallback, NotesTabCallback, NotesVocabFilterCallback,
    ReaderNotesCallbacks, ReaderNotesState, ReaderNotesTab, VocabFilter,
    build_filtered_highlight_rows, filtered_vocab_indices, total_clippings_count,
    vocab_status_counts,
};

use crate::components::{MutedText, SegmentedGroup};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::Input,
    },
    prelude::FluentBuilder,
    *,
};

fn notes_subtitle_text(
    state: &ReaderNotesState,
    device_online: bool,
    total_clippings: usize,
    vocab_all: usize,
) -> String {
    if state.loading {
        "Reading My Clippings.txt and Vocabulary Builder from your Kindle…".to_owned()
    } else if !state.loaded_once && total_clippings == 0 && vocab_all == 0 {
        if device_online {
            "Click \"Refresh from Kindle\" to load your highlights and vocabulary lookups."
                .to_owned()
        } else {
            "Connect your Kindle over USB to browse and export highlights and vocabulary."
                .to_owned()
        }
    } else {
        let book_noun = if state.clippings.len() == 1 {
            "book"
        } else {
            "books"
        };
        let clip_noun = if total_clippings == 1 {
            "clipping"
        } else {
            "clippings"
        };
        let word_noun = if vocab_all == 1 { "word" } else { "words" };
        format!(
            "{total_clippings} {clip_noun} across {} {book_noun} · {vocab_all} vocabulary {word_noun}",
            state.clippings.len()
        )
    }
}

pub fn render_reader_notes_view(
    state: &ReaderNotesState,
    device_online: bool,
    busy: bool,
    callbacks: ReaderNotesCallbacks,
    cx: &mut App,
) -> AnyElement {
    let colors = cx.theme().colors;
    let query = state.search_input.read(cx).value();
    let total_clippings = state.total_clippings;
    let (vocab_all, vocab_learning, vocab_mastered) = state.vocab_counts;

    let on_close = callbacks.on_close;
    let on_refresh = callbacks.on_refresh;
    let on_tab_highlights = callbacks.on_switch_tab.clone();
    let on_tab_vocab = callbacks.on_switch_tab;
    let on_export_clippings = callbacks.on_export_clippings;
    let on_export_vocab = callbacks.on_export_vocab;

    let subtitle_text = notes_subtitle_text(state, device_online, total_clippings, vocab_all);

    let tab_pill = |id: &'static str,
                    icon_name: I,
                    label: String,
                    active: bool,
                    target: ReaderNotesTab,
                    cb: NotesTabCallback| {
        div()
            .id(id)
            .h(px(26.))
            .px_3()
            .rounded(px(5.))
            .flex()
            .items_center()
            .gap_1p5()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .when(active, |el| {
                el.bg(colors.background).text_color(colors.foreground)
            })
            .when(!active, |el| {
                el.text_color(colors.muted_foreground)
                    .hover(move |s| s.text_color(colors.foreground))
            })
            .on_click(move |_, window, cx| cb(target, window, cx))
            .child(Icon::new(icon_name).size_3())
            .child(label)
    };

    let export_button: AnyElement = match state.active_tab {
        ReaderNotesTab::Highlights => Button::new("reader-notes-export-highlights")
            .primary()
            .small()
            .icon(I::Download)
            .label("Export Highlights (MD · JSON · Readwise CSV)")
            .disabled(busy || state.loading || total_clippings == 0)
            .on_click(move |_, window, cx| on_export_clippings(window, cx))
            .into_any_element(),
        ReaderNotesTab::Vocabulary => Button::new("reader-notes-export-vocab")
            .primary()
            .small()
            .icon(I::Download)
            .label("Export Vocabulary (Anki TSV · CSV · MD · JSON)")
            .disabled(busy || state.loading || vocab_all == 0)
            .on_click(move |_, window, cx| on_export_vocab(window, cx))
            .into_any_element(),
    };

    let tab_content: AnyElement = match state.active_tab {
        ReaderNotesTab::Highlights => {
            highlights::render_highlights_tab(state, device_online, colors)
        }
        ReaderNotesTab::Vocabulary => vocab::render_vocab_tab(
            state,
            &query,
            device_online,
            (vocab_all, vocab_learning, vocab_mastered),
            callbacks.on_set_vocab_filter,
            colors,
        ),
    };

    let header_card = div()
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(colors.border)
        .bg(colors.background)
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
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
                            Button::new("reader-notes-back")
                                .ghost()
                                .small()
                                .icon(I::X)
                                .tooltip("Back to queue")
                                .on_click(move |_, window, cx| on_close(window, cx)),
                        )
                        .child(
                            Icon::new(I::Highlighter)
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
                                        .child("Highlights & Vocabulary"),
                                )
                                .child(MutedText::new(subtitle_text)),
                        ),
                )
                .child(
                    Button::new("reader-notes-refresh")
                        .outline()
                        .small()
                        .icon(I::RotateCw)
                        .label(if state.loading {
                            "Reading Kindle…"
                        } else {
                            "Refresh from Kindle"
                        })
                        .disabled(busy || state.loading || !device_online)
                        .on_click(move |_, window, cx| on_refresh(window, cx)),
                ),
        )
        .child(
            div()
                .pt_2()
                .border_t_1()
                .border_color(colors.border)
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(MutedText::new(match state.active_tab {
                    ReaderNotesTab::Highlights => {
                        "Export highlights as Obsidian Markdown, JSON, and Readwise CSV"
                    }
                    ReaderNotesTab::Vocabulary => {
                        "Export vocabulary as Anki TSV deck, CSV, Markdown, and JSON"
                    }
                }))
                .child(export_button),
        );

    let toolbar = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_3()
        .child(SegmentedGroup::new([
            tab_pill(
                "reader-notes-tab-highlights",
                I::Highlighter,
                format!("Highlights ({total_clippings})"),
                state.active_tab == ReaderNotesTab::Highlights,
                ReaderNotesTab::Highlights,
                on_tab_highlights,
            ),
            tab_pill(
                "reader-notes-tab-vocab",
                I::BookA,
                format!("Vocabulary ({vocab_all})"),
                state.active_tab == ReaderNotesTab::Vocabulary,
                ReaderNotesTab::Vocabulary,
                on_tab_vocab,
            ),
        ]))
        .child(
            div().flex_1().min_w(px(220.)).child(
                Input::new(&state.search_input)
                    .prefix(
                        Icon::new(I::Search)
                            .size_4()
                            .text_color(colors.muted_foreground),
                    )
                    .cleanable(true),
            ),
        );

    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div().w_full().flex_shrink_0().px_6().pt_6().pb_4().child(
                div()
                    .w_full()
                    .max_w(px(860.))
                    .mx_auto()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(header_card)
                    .child(toolbar),
            ),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(tab_content),
        )
        .into_any_element()
}
