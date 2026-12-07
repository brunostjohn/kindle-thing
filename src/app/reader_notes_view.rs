use super::components::{EmptyState, MutedText, SegmentedGroup};
use crate::engine::{
    clippings::{BookClippings, ClippingEntry, ClippingKind, filter_clippings},
    vocab::{VocabEntry, filter_vocab_indices, format_timestamp_iso},
};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
        scroll::Scrollbar,
    },
    prelude::FluentBuilder,
    *,
};
use std::rc::Rc;

pub type NotesActionCallback = Rc<dyn Fn(&mut Window, &mut App)>;
pub type NotesTabCallback = Rc<dyn Fn(ReaderNotesTab, &mut Window, &mut App)>;
pub type NotesVocabFilterCallback = Rc<dyn Fn(VocabFilter, &mut Window, &mut App)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReaderNotesTab {
    Highlights,
    Vocabulary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VocabFilter {
    All,
    Learning,
    Mastered,
}

pub struct ReaderNotesState {
    pub active_tab: ReaderNotesTab,
    pub vocab_filter: VocabFilter,
    pub loading: bool,
    pub loaded_once: bool,
    pub clippings: Vec<BookClippings>,
    pub vocab: Vec<VocabEntry>,
    pub search_input: Entity<InputState>,
    pub scroll_handle: ScrollHandle,
}

impl ReaderNotesState {
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search highlights, notes, vocabulary words, or books…")
        });
        Self {
            active_tab: ReaderNotesTab::Highlights,
            vocab_filter: VocabFilter::All,
            loading: false,
            loaded_once: false,
            clippings: Vec::new(),
            vocab: Vec::new(),
            search_input,
            scroll_handle: ScrollHandle::new(),
        }
    }
}

pub struct ReaderNotesCallbacks {
    pub on_close: NotesActionCallback,
    pub on_refresh: NotesActionCallback,
    pub on_switch_tab: NotesTabCallback,
    pub on_set_vocab_filter: NotesVocabFilterCallback,
    pub on_export_clippings: NotesActionCallback,
    pub on_export_vocab: NotesActionCallback,
}

/// Filter vocabulary entries by multi-token search query and mastery status,
/// preserving original entry order.
pub fn filtered_vocab_indices(
    entries: &[VocabEntry],
    query: &str,
    filter: VocabFilter,
) -> Vec<usize> {
    filter_vocab_indices(entries, query)
        .into_iter()
        .filter(|&idx| match filter {
            VocabFilter::All => true,
            VocabFilter::Learning => !entries[idx].mastered,
            VocabFilter::Mastered => entries[idx].mastered,
        })
        .collect()
}

/// Return the total number of clippings across all parsed books.
pub fn total_clippings_count(books: &[BookClippings]) -> usize {
    books.iter().map(|book| book.entries.len()).sum()
}

/// Return `(all, learning, mastered)` counts across vocabulary entries.
pub fn vocab_status_counts(entries: &[VocabEntry]) -> (usize, usize, usize) {
    let mastered = entries.iter().filter(|entry| entry.mastered).count();
    let all = entries.len();
    (all, all - mastered, mastered)
}

fn format_clipping_location(entry: &ClippingEntry) -> String {
    let mut parts = Vec::new();
    if let Some(ref page) = entry.page {
        parts.push(format!("Page {page}"));
    }
    if let Some(ref loc) = entry.location {
        parts.push(format!("Location {loc}"));
    }
    parts.join(" · ")
}

fn format_vocab_citation(entry: &VocabEntry) -> String {
    let mut parts = Vec::new();
    if !entry.book_title.trim().is_empty() {
        parts.push(entry.book_title.trim().to_owned());
    }
    if !entry.authors.trim().is_empty() {
        parts.push(entry.authors.trim().to_owned());
    }
    let iso = format_timestamp_iso(entry.timestamp_ms);
    if !iso.is_empty() {
        parts.push(iso);
    }
    parts.join(" · ")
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
    let total_clippings = total_clippings_count(&state.clippings);
    let (vocab_all, vocab_learning, vocab_mastered) = vocab_status_counts(&state.vocab);

    let on_close = callbacks.on_close;
    let on_refresh = callbacks.on_refresh;
    let on_tab_highlights = callbacks.on_switch_tab.clone();
    let on_tab_vocab = callbacks.on_switch_tab;
    let on_export_clippings = callbacks.on_export_clippings;
    let on_export_vocab = callbacks.on_export_vocab;

    let subtitle_text = if state.loading {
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
    };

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
            if state.loading && state.clippings.is_empty() {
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
                    .child(EmptyState::new(
                        I::Highlighter,
                        "Reading My Clippings.txt from Kindle…",
                    ))
                    .into_any_element()
            } else if state.clippings.is_empty() {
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
                    .child(EmptyState::new(empty_icon, empty_title))
                    .into_any_element()
            } else {
                let filtered_books = filter_clippings(&state.clippings, &query);
                if filtered_books.is_empty() {
                    div()
                        .w_full()
                        .rounded_lg()
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.background)
                        .p_4()
                        .child(MutedText::new("No highlights or notes match your search."))
                        .into_any_element()
                } else {
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .children(filtered_books.into_iter().map(|book| {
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
                                                        .when(
                                                            !book.author.trim().is_empty(),
                                                            |c| {
                                                                c.child(
                                                                    div()
                                                                        .text_xs()
                                                                        .text_color(
                                                                            colors.muted_foreground,
                                                                        )
                                                                        .truncate()
                                                                        .child(book.author),
                                                                )
                                                            },
                                                        ),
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
                                .child(div().w_full().flex().flex_col().children(
                                    book.entries.into_iter().enumerate().map(|(e_idx, entry)| {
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
                                                                        ClippingKind::Note => {
                                                                            colors.warning
                                                                        }
                                                                        _ => {
                                                                            colors.muted_foreground
                                                                        }
                                                                    })
                                                                    .child(kind_label),
                                                            )
                                                            .when(!loc_text.is_empty(), |meta| {
                                                                meta.child(
                                                                    div()
                                                                        .text_xs()
                                                                        .text_color(
                                                                            colors.muted_foreground,
                                                                        )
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
                                    }),
                                ))
                        }))
                        .into_any_element()
                }
            }
        }
        ReaderNotesTab::Vocabulary => {
            let on_filter_all = callbacks.on_set_vocab_filter.clone();
            let on_filter_learning = callbacks.on_set_vocab_filter.clone();
            let on_filter_mastered = callbacks.on_set_vocab_filter;

            let filter_pill = |id: &'static str,
                               label: String,
                               active: bool,
                               target: VocabFilter,
                               cb: NotesVocabFilterCallback| {
                div()
                    .id(id)
                    .h(px(26.))
                    .px_2p5()
                    .rounded(px(5.))
                    .flex()
                    .items_center()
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
                    .child(label)
            };

            let indices = filtered_vocab_indices(&state.vocab, &query, state.vocab_filter);
            let filtering = !query.trim().is_empty() || state.vocab_filter != VocabFilter::All;

            let list_body: AnyElement = if state.loading && state.vocab.is_empty() {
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
                    .child(EmptyState::new(
                        I::BookA,
                        "Reading Vocabulary Builder (vocab.db) from Kindle…",
                    ))
                    .into_any_element()
            } else if state.vocab.is_empty() {
                let empty_icon = if !state.loaded_once && !device_online {
                    I::Tablet
                } else {
                    I::BookA
                };
                let empty_title = if !state.loaded_once && !device_online {
                    "Connect your Kindle to browse Vocabulary Builder"
                } else if !state.loaded_once {
                    "Refresh from Kindle to load Vocabulary Builder words"
                } else {
                    "No vocabulary lookups found on your Kindle"
                };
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
                    .child(EmptyState::new(empty_icon, empty_title))
                    .into_any_element()
            } else if indices.is_empty() {
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_4()
                    .child(MutedText::new(
                        "No vocabulary entries match the active filter.",
                    ))
                    .into_any_element()
            } else {
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .children(indices.iter().enumerate().map(|(row_ix, &entry_idx)| {
                        let entry = &state.vocab[entry_idx];
                        let show_stem = !entry.stem.trim().is_empty()
                            && !entry.stem.eq_ignore_ascii_case(&entry.word);
                        let citation = format_vocab_citation(entry);
                        let lang_code = entry.lang.trim().to_lowercase();

                        div()
                            .id(SharedString::from(format!("vocab-row-{row_ix}")))
                            .w_full()
                            .px_4()
                            .py_3()
                            .when(row_ix > 0, |row| {
                                row.border_t_1().border_color(colors.border)
                            })
                            .hover(move |s| s.bg(colors.secondary))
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
                                            .flex_wrap()
                                            .items_center()
                                            .gap_2()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(colors.foreground)
                                                    .child(entry.word.clone()),
                                            )
                                            .when(show_stem, |row| {
                                                row.child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(colors.muted_foreground)
                                                        .child(format!("({})", entry.stem.trim())),
                                                )
                                            })
                                            .when(!lang_code.is_empty(), |row| {
                                                row.child(
                                                    div()
                                                        .px(px(6.))
                                                        .py(px(1.))
                                                        .rounded_sm()
                                                        .border_1()
                                                        .border_color(colors.border)
                                                        .bg(colors.secondary)
                                                        .flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .text_xs()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(colors.muted_foreground)
                                                        .child(Icon::new(I::Languages).size_3())
                                                        .child(lang_code),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px_2()
                                            .py(px(2.))
                                            .rounded_sm()
                                            .border_1()
                                            .border_color(colors.border)
                                            .bg(colors.secondary)
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if entry.mastered {
                                                colors.success
                                            } else {
                                                colors.muted_foreground
                                            })
                                            .child(if entry.mastered {
                                                "Mastered"
                                            } else {
                                                "Learning"
                                            }),
                                    ),
                            )
                            .when(!entry.usage.trim().is_empty(), |row| {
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
                                                .bg(colors.border),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_sm()
                                                .text_color(colors.foreground)
                                                .child(entry.usage.clone()),
                                        ),
                                )
                            })
                            .when(!citation.is_empty(), |row| {
                                row.child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .truncate()
                                        .child(citation),
                                )
                            })
                    }))
                    .into_any_element()
            };

            div()
                .w_full()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(SegmentedGroup::new([
                            filter_pill(
                                "vocab-filter-all",
                                format!("All ({vocab_all})"),
                                state.vocab_filter == VocabFilter::All,
                                VocabFilter::All,
                                on_filter_all,
                            ),
                            filter_pill(
                                "vocab-filter-learning",
                                format!("Learning ({vocab_learning})"),
                                state.vocab_filter == VocabFilter::Learning,
                                VocabFilter::Learning,
                                on_filter_learning,
                            ),
                            filter_pill(
                                "vocab-filter-mastered",
                                format!("Mastered ({vocab_mastered})"),
                                state.vocab_filter == VocabFilter::Mastered,
                                VocabFilter::Mastered,
                                on_filter_mastered,
                            ),
                        ]))
                        .when(filtering && vocab_all > 0, |bar| {
                            bar.child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child(format!("{} of {vocab_all} words", indices.len())),
                            )
                        }),
                )
                .child(list_body)
                .into_any_element()
        }
    };

    div()
        .relative()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .child(
            div()
                .id("reader-notes-scroll")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&state.scroll_handle)
                .child(
                    div()
                        .w_full()
                        .max_w(px(860.))
                        .mx_auto()
                        .p_6()
                        .flex()
                        .flex_col()
                        .gap_5()
                        .child(
                    div()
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
                                                .on_click(move |_, window, cx| {
                                                    on_close(window, cx)
                                                }),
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
                        ),
                )
                .child(
                    div()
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
                        ),
                )
                .child(tab_content),
                ),
        )
        .child(
            div().absolute().inset_0().child(
                Scrollbar::vertical(&state.scroll_handle)
                    .id("reader-notes-scrollbar")
                    .viewport_from_layout(),
            ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_vocab() -> [VocabEntry; 3] {
        [
            VocabEntry {
                id: "en:ephemeral".to_owned(),
                word: "ephemeral".to_owned(),
                stem: "ephemeral".to_owned(),
                lang: "en".to_owned(),
                usage: "The ephemeral beauty of desert dawn.".to_owned(),
                book_title: "Dune".to_owned(),
                authors: "Frank Herbert".to_owned(),
                timestamp_ms: 1_704_099_600_000,
                mastered: true,
            },
            VocabEntry {
                id: "en:running".to_owned(),
                word: "running".to_owned(),
                stem: "run".to_owned(),
                lang: "en".to_owned(),
                usage: "Bilbo was running down the lane.".to_owned(),
                book_title: "The Hobbit".to_owned(),
                authors: "J. R. R. Tolkien".to_owned(),
                timestamp_ms: 1_704_099_200_000,
                mastered: false,
            },
            VocabEntry {
                id: "ja:無常".to_owned(),
                word: "無常".to_owned(),
                stem: "無常".to_owned(),
                lang: "ja".to_owned(),
                usage: "世の無常を感じる。".to_owned(),
                book_title: "方丈記".to_owned(),
                authors: "鴨長明".to_owned(),
                timestamp_ms: 0,
                mastered: false,
            },
        ]
    }

    #[::core::prelude::v1::test]
    fn filters_vocab_by_query_and_mastery_status() {
        let entries = sample_vocab();
        assert_eq!(vocab_status_counts(&entries), (3, 2, 1));

        assert_eq!(
            filtered_vocab_indices(&entries, "", VocabFilter::All),
            [0, 1, 2]
        );
        assert_eq!(
            filtered_vocab_indices(&entries, "", VocabFilter::Learning),
            [1, 2]
        );
        assert_eq!(
            filtered_vocab_indices(&entries, "", VocabFilter::Mastered),
            [0]
        );

        // Multi-token search combined with status filter
        assert_eq!(
            filtered_vocab_indices(&entries, "en", VocabFilter::Learning),
            [1]
        );
        assert_eq!(
            filtered_vocab_indices(&entries, "herbert dune", VocabFilter::Mastered),
            [0]
        );
        assert!(filtered_vocab_indices(&entries, "herbert dune", VocabFilter::Learning).is_empty());
        assert_eq!(
            filtered_vocab_indices(&entries, "ja 無常", VocabFilter::All),
            [2]
        );
    }

    #[::core::prelude::v1::test]
    fn counts_total_clippings_across_books() {
        assert_eq!(total_clippings_count(&[]), 0);

        let books = [
            BookClippings {
                title: "Dune".to_owned(),
                author: "Frank Herbert".to_owned(),
                entries: vec![
                    ClippingEntry {
                        book_title: "Dune".to_owned(),
                        author: "Frank Herbert".to_owned(),
                        kind: ClippingKind::Highlight,
                        page: Some("12".to_owned()),
                        location: Some("210-215".to_owned()),
                        location_start: Some(210),
                        added_on: None,
                        body: "Fear is the mind-killer.".to_owned(),
                    },
                    ClippingEntry {
                        book_title: "Dune".to_owned(),
                        author: "Frank Herbert".to_owned(),
                        kind: ClippingKind::Note,
                        page: Some("12".to_owned()),
                        location: Some("215".to_owned()),
                        location_start: Some(215),
                        added_on: None,
                        body: "Litany.".to_owned(),
                    },
                ],
            },
            BookClippings {
                title: "The Hobbit".to_owned(),
                author: "J. R. R. Tolkien".to_owned(),
                entries: vec![ClippingEntry {
                    book_title: "The Hobbit".to_owned(),
                    author: "J. R. R. Tolkien".to_owned(),
                    kind: ClippingKind::Bookmark,
                    page: None,
                    location: Some("42".to_owned()),
                    location_start: Some(42),
                    added_on: None,
                    body: String::new(),
                }],
            },
        ];

        assert_eq!(total_clippings_count(&books), 3);
        assert_eq!(
            format_clipping_location(&books[0].entries[0]),
            "Page 12 · Location 210-215"
        );
        assert_eq!(
            format_clipping_location(&books[1].entries[0]),
            "Location 42"
        );
    }

    #[::core::prelude::v1::test]
    fn formats_vocab_citations_with_iso_dates() {
        let entries = sample_vocab();
        assert_eq!(
            format_vocab_citation(&entries[0]),
            "Dune · Frank Herbert · 2024-01-01T09:00:00Z"
        );
        assert_eq!(format_vocab_citation(&entries[2]), "方丈記 · 鴨長明");
    }
}
