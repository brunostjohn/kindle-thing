use super::{NotesVocabFilterCallback, ReaderNotesState, VocabFilter};
use crate::components::{EmptyState, MutedText, SegmentedGroup};
use gpui_kit::{
    assets::IconName as I,
    component::{Icon, ThemeColor, scroll::Scrollbar},
    prelude::FluentBuilder,
    *,
};
use kt_device::vocab::{VocabEntry, format_timestamp_iso};

pub(super) fn format_vocab_citation(entry: &VocabEntry) -> String {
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

pub(super) fn render_vocab_tab(
    state: &ReaderNotesState,
    query: &str,
    device_online: bool,
    (vocab_all, vocab_learning, vocab_mastered): (usize, usize, usize),
    on_set_vocab_filter: NotesVocabFilterCallback,
    colors: ThemeColor,
) -> AnyElement {
    let on_filter_all = on_set_vocab_filter.clone();
    let on_filter_learning = on_set_vocab_filter.clone();
    let on_filter_mastered = on_set_vocab_filter;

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

    let filtered_count = state.filtered_vocab.len();
    let filtering = !query.trim().is_empty() || state.vocab_filter != VocabFilter::All;

    let list_body = render_vocab_list(state, device_online, colors);

    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div().w_full().flex_shrink_0().px_6().child(
                div()
                    .w_full()
                    .max_w(px(860.))
                    .mx_auto()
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
                                .child(format!("{filtered_count} of {vocab_all} words")),
                        )
                    }),
            ),
        )
        .child(list_body)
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

fn render_vocab_list(
    state: &ReaderNotesState,
    device_online: bool,
    colors: ThemeColor,
) -> AnyElement {
    if state.loading && state.vocab.is_empty() {
        return centered_box(empty_card(
            I::BookA,
            "Reading Vocabulary Builder (vocab.db) from Kindle…",
            colors,
        ));
    }
    if state.vocab.is_empty() {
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
        return centered_box(empty_card(empty_icon, empty_title, colors));
    }
    if state.filtered_vocab.is_empty() {
        return centered_box(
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
                .into_any_element(),
        );
    }

    let vocab = state.vocab.clone();
    let indices = state.filtered_vocab.clone();
    let total = indices.len();

    div()
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .child(
            list(state.vocab_list.clone(), move |row_ix, _, _| {
                let Some(&entry_idx) = indices.get(row_ix) else {
                    return div().into_any_element();
                };
                let Some(entry) = vocab.get(entry_idx) else {
                    return div().into_any_element();
                };
                let is_last = row_ix + 1 == total;
                div()
                    .w_full()
                    .px_6()
                    .when(is_last, |el| el.pb_6())
                    .child(
                        div()
                            .w_full()
                            .max_w(px(860.))
                            .mx_auto()
                            .child(render_vocab_row(row_ix, is_last, entry, colors)),
                    )
                    .into_any_element()
            })
            .size_full(),
        )
        .child(
            div().absolute().inset_0().child(
                Scrollbar::vertical(&state.vocab_list)
                    .id("reader-notes-vocab-scrollbar")
                    .viewport_from_layout(),
            ),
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

fn render_vocab_row(
    row_ix: usize,
    is_last: bool,
    entry: &VocabEntry,
    colors: ThemeColor,
) -> Stateful<Div> {
    let show_stem = !entry.stem.trim().is_empty() && !entry.stem.eq_ignore_ascii_case(&entry.word);
    let citation = format_vocab_citation(entry);
    let lang_code = entry.lang.trim().to_lowercase();

    div()
        .id(("vocab-row", row_ix))
        .w_full()
        .px_4()
        .py_3()
        .border_x_1()
        .border_color(colors.border)
        .bg(colors.background)
        .when(row_ix == 0, |row| row.border_t_1().rounded_t_lg())
        .when(row_ix > 0, |row| row.border_t_1())
        .when(is_last, |row| row.border_b_1().rounded_b_lg())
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
}
