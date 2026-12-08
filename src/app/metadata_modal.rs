use super::components::{EmptyState, MutedText, SegmentedGroup};
use crate::{
    engine::metadata::{
        CoverCandidate, MetadataCandidate, compute_author_sort, compute_sort_title, normalize_asin,
        normalize_isbn,
    },
    model::{Book, Status},
    settings::{ComicPanelMode, DeviceFolderLayout, SavedTypographyPreset, SeriesTitleFormat},
};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
        scroll::{ScrollableElement as _, Scrollbar},
        switch::Switch,
    },
    prelude::FluentBuilder,
    *,
};
use std::{collections::HashSet, rc::Rc};

pub type ModalActionCallback = Rc<dyn Fn(&mut Window, &mut App)>;
pub type ModalTabCallback = Rc<dyn Fn(MetadataModalTab, &mut Window, &mut App)>;
pub type ModalIndexCallback = Rc<dyn Fn(usize, &mut Window, &mut App)>;
pub type ModalFieldToggleCallback = Rc<dyn Fn(&'static str, &mut Window, &mut App)>;
pub type ModalCoverApplyCallback = Rc<dyn Fn(String, bool, &mut Window, &mut App)>;
pub type BulkDirectionCallback = Rc<dyn Fn(Option<String>, &mut Window, &mut App)>;
pub type BulkPanelModeCallback = Rc<dyn Fn(Option<ComicPanelMode>, &mut Window, &mut App)>;
pub type BulkPresetCallback = Rc<dyn Fn(bool, Option<String>, &mut Window, &mut App)>;
pub type DeviceSeriesFormatCallback = Rc<dyn Fn(SeriesTitleFormat, &mut Window, &mut App)>;
pub type DeviceStartIndexCallback = Rc<dyn Fn(u32, &mut Window, &mut App)>;

// ============================================================================
// Part A: Interactive Metadata Search & Match + Cover Gallery Modal
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetadataModalTab {
    Metadata,
    Covers,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetadataFieldSelection {
    pub title: bool,
    pub author: bool,
    pub series: bool,
    pub description: bool,
    pub publisher: bool,
    pub pub_date: bool,
    pub language: bool,
    pub tags: bool,
    pub isbn: bool,
    pub asin: bool,
    pub sorts: bool,
    pub cover: bool,
}

impl Default for MetadataFieldSelection {
    fn default() -> Self {
        Self {
            title: true,
            author: true,
            series: true,
            description: true,
            publisher: true,
            pub_date: true,
            language: true,
            tags: true,
            isbn: true,
            asin: true,
            sorts: true,
            cover: true,
        }
    }
}

impl MetadataFieldSelection {
    pub fn is_selected(&self, field_key: &str) -> bool {
        match field_key {
            "title" => self.title,
            "author" => self.author,
            "series" => self.series,
            "description" => self.description,
            "publisher" => self.publisher,
            "pub_date" => self.pub_date,
            "language" => self.language,
            "tags" => self.tags,
            "isbn" => self.isbn,
            "asin" => self.asin,
            "sorts" => self.sorts,
            "cover" => self.cover,
            _ => false,
        }
    }

    pub fn toggle(&mut self, field_key: &str) {
        match field_key {
            "title" => self.title = !self.title,
            "author" => self.author = !self.author,
            "series" => self.series = !self.series,
            "description" => self.description = !self.description,
            "publisher" => self.publisher = !self.publisher,
            "pub_date" => self.pub_date = !self.pub_date,
            "language" => self.language = !self.language,
            "tags" => self.tags = !self.tags,
            "isbn" => self.isbn = !self.isbn,
            "asin" => self.asin = !self.asin,
            "sorts" => self.sorts = !self.sorts,
            "cover" => self.cover = !self.cover,
            _ => {}
        }
    }

    #[cfg(test)]
    pub fn any_selected(&self) -> bool {
        self.title
            || self.author
            || self.series
            || self.description
            || self.publisher
            || self.pub_date
            || self.language
            || self.tags
            || self.isbn
            || self.asin
            || self.sorts
            || self.cover
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetadataDiffRow {
    pub field_key: &'static str,
    pub label: &'static str,
    pub before: String,
    pub after: String,
    pub changed: bool,
}

pub struct MetadataMatchModalState {
    pub book_id: String,
    pub book_title: String,
    pub is_comic: bool,
    pub current_book: Book,
    pub active_tab: MetadataModalTab,
    pub title_input: Entity<InputState>,
    pub author_input: Entity<InputState>,
    pub isbn_input: Entity<InputState>,
    pub loading_meta: bool,
    pub loading_covers: bool,
    pub candidates: Vec<MetadataCandidate>,
    pub selected_candidate: usize,
    pub candidates_scroll: ScrollHandle,
    pub cover_candidates: Vec<CoverCandidate>,
    pub crop_cover_to_kindle: bool,
    pub fields: MetadataFieldSelection,
}

impl MetadataMatchModalState {
    pub fn new(book: &Book, start_on_covers: bool, window: &mut Window, cx: &mut App) -> Self {
        let title_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Title");
            if !book.title.is_empty() {
                input.set_value(book.title.clone(), window, cx);
            }
            input
        });
        let author_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Author");
            if !book.author.is_empty() {
                input.set_value(book.author.clone(), window, cx);
            }
            input
        });
        let isbn_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("ISBN");
            if !book.isbn.is_empty() {
                input.set_value(book.isbn.clone(), window, cx);
            }
            input
        });
        Self {
            book_id: book.id.clone(),
            book_title: book.title.clone(),
            is_comic: book.kind == "comic",
            current_book: book.clone(),
            active_tab: if start_on_covers {
                MetadataModalTab::Covers
            } else {
                MetadataModalTab::Metadata
            },
            title_input,
            author_input,
            isbn_input,
            loading_meta: !start_on_covers,
            loading_covers: start_on_covers,
            candidates: Vec::new(),
            selected_candidate: 0,
            candidates_scroll: ScrollHandle::new(),
            cover_candidates: Vec::new(),
            crop_cover_to_kindle: true,
            fields: MetadataFieldSelection::default(),
        }
    }

    pub fn selected(&self) -> Option<&MetadataCandidate> {
        if self.candidates.is_empty() {
            None
        } else {
            self.candidates
                .get(self.selected_candidate.min(self.candidates.len() - 1))
        }
    }
}

pub struct MetadataModalCallbacks {
    pub on_close: ModalActionCallback,
    pub on_switch_tab: ModalTabCallback,
    pub on_search: ModalActionCallback,
    pub on_select_candidate: ModalIndexCallback,
    pub on_toggle_field: ModalFieldToggleCallback,
    pub on_toggle_crop: ModalActionCallback,
    pub on_apply_metadata: ModalActionCallback,
    pub on_apply_cover_url: ModalCoverApplyCallback,
}

fn resolved_candidate_sorts(candidate: &MetadataCandidate) -> (String, String) {
    let sort_title = if !candidate.sort_title.trim().is_empty() {
        candidate.sort_title.trim().to_owned()
    } else if !candidate.title.trim().is_empty() {
        compute_sort_title(candidate.title.trim())
    } else {
        String::new()
    };
    let author_sort = if !candidate.author_sort.trim().is_empty() {
        candidate.author_sort.trim().to_owned()
    } else if !candidate.author.trim().is_empty() {
        compute_author_sort(candidate.author.trim())
    } else {
        String::new()
    };
    (sort_title, author_sort)
}

fn clean_candidate_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in tags {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_ascii_lowercase()) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Apply the selected non-empty fields from `candidate` onto `book`, invalidating stale
/// converted output if any metadata changed, and returning `candidate.cover_url` if `fields.cover`
/// is enabled.
pub fn apply_candidate_to_book(
    book: &mut Book,
    candidate: &MetadataCandidate,
    fields: &MetadataFieldSelection,
) -> Option<String> {
    let mut changed = false;

    if fields.title {
        let next = candidate.title.trim();
        if !next.is_empty() && book.title != next {
            book.title = next.to_owned();
            changed = true;
        }
    }

    if fields.author {
        let next = candidate.author.trim();
        if !next.is_empty() && book.author != next {
            book.author = next.to_owned();
            book.author_edited = true;
            changed = true;
        }
    }

    if fields.series {
        let next_series = candidate.series.trim();
        if !next_series.is_empty() && book.series != next_series {
            book.series = next_series.to_owned();
            book.series_edited = true;
            changed = true;
        }
        let next_index = crate::engine::metadata::normalize_series_index(&candidate.series_index);
        if !next_index.is_empty() && book.series_index != next_index {
            book.series_index = next_index;
            book.series_edited = true;
            changed = true;
        }
    }

    if fields.description {
        let next = candidate.description.trim();
        if !next.is_empty() && book.description != next {
            book.description = next.to_owned();
            changed = true;
        }
    }

    if fields.publisher {
        let next = candidate.publisher.trim();
        if !next.is_empty() && book.publisher != next {
            book.publisher = next.to_owned();
            changed = true;
        }
    }

    if fields.pub_date {
        let next = candidate.pub_date.trim();
        if !next.is_empty() && book.pub_date != next {
            book.pub_date = next.to_owned();
            changed = true;
        }
    }

    if fields.language {
        let next = candidate.language.trim();
        if !next.is_empty() && book.language != next {
            book.language = next.to_owned();
            changed = true;
        }
    }

    if fields.tags {
        let next_tags = clean_candidate_tags(&candidate.tags);
        if !next_tags.is_empty() && book.tags != next_tags {
            book.tags = next_tags;
            changed = true;
        }
    }

    if fields.isbn {
        let raw = candidate.isbn.trim();
        if !raw.is_empty() {
            let next = normalize_isbn(raw).unwrap_or_else(|| raw.to_owned());
            if book.isbn != next {
                book.isbn = next;
                book.isbn_edited = true;
                changed = true;
            }
        }
    }

    if fields.asin {
        let raw = candidate.asin.trim();
        if !raw.is_empty() {
            let next = normalize_asin(raw).unwrap_or_else(|| raw.to_owned());
            if book.asin != next {
                book.asin = next;
                book.asin_edited = true;
                changed = true;
            }
        }
    }

    if fields.sorts {
        let (next_sort_title, next_author_sort) = resolved_candidate_sorts(candidate);
        if !next_sort_title.is_empty() && book.sort_title != next_sort_title {
            book.sort_title = next_sort_title;
            changed = true;
        }
        if !next_author_sort.is_empty() && book.author_sort != next_author_sort {
            book.author_sort = next_author_sort;
            changed = true;
        }
    }

    if changed {
        book.invalidate_output_on_edit();
    }

    if fields.cover {
        candidate
            .cover_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_owned)
    } else {
        None
    }
}

fn display_or_dash(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "—".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn preview_text(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn format_series_display(series: &str, index: &str) -> String {
    let s = series.trim();
    let i = crate::engine::metadata::normalize_series_index(index);
    match (s.is_empty(), i.is_empty()) {
        (false, false) => format!("{s} #{i}"),
        (false, true) => s.to_owned(),
        (true, false) => format!("#{i}"),
        (true, true) => String::new(),
    }
}

fn format_sorts_display(sort_title: &str, author_sort: &str) -> String {
    let st = sort_title.trim();
    let asort = author_sort.trim();
    match (st.is_empty(), asort.is_empty()) {
        (false, false) => format!("{st} / {asort}"),
        (false, true) => st.to_owned(),
        (true, false) => asort.to_owned(),
        (true, true) => String::new(),
    }
}

/// Compute human-readable before/after field diffs between `book` and `candidate`.
pub fn build_diff_rows(book: &Book, candidate: &MetadataCandidate) -> Vec<MetadataDiffRow> {
    let title_after = candidate.title.trim();
    let author_after = candidate.author.trim();

    let series_before_raw = format_series_display(&book.series, &book.series_index);
    let series_after_raw = format_series_display(&candidate.series, &candidate.series_index);
    let series_changed = (!candidate.series.trim().is_empty()
        && book.series.trim() != candidate.series.trim())
        || (!candidate.series_index.trim().is_empty()
            && book.series_index.trim() != candidate.series_index.trim());

    let desc_before_raw = book.description.trim();
    let desc_after_raw = candidate.description.trim();

    let publisher_after = candidate.publisher.trim();
    let pub_date_after = candidate.pub_date.trim();
    let language_after = candidate.language.trim();

    let before_tags_vec = clean_candidate_tags(&book.tags);
    let after_tags_vec = clean_candidate_tags(&candidate.tags);
    let before_tags = before_tags_vec.join(", ");
    let after_tags = after_tags_vec.join(", ");

    let isbn_after = {
        let raw = candidate.isbn.trim();
        if raw.is_empty() {
            String::new()
        } else {
            normalize_isbn(raw).unwrap_or_else(|| raw.to_owned())
        }
    };
    let asin_after = {
        let raw = candidate.asin.trim();
        if raw.is_empty() {
            String::new()
        } else {
            normalize_asin(raw).unwrap_or_else(|| raw.to_owned())
        }
    };

    let (cand_sort_title, cand_author_sort) = resolved_candidate_sorts(candidate);
    let sorts_before_raw = format_sorts_display(&book.sort_title, &book.author_sort);
    let sorts_after_raw = format_sorts_display(&cand_sort_title, &cand_author_sort);
    let sorts_changed = (!cand_sort_title.is_empty() && book.sort_title.trim() != cand_sort_title)
        || (!cand_author_sort.is_empty() && book.author_sort.trim() != cand_author_sort);

    let cover_before = if book.custom_cover.is_some() {
        "Custom cover".to_owned()
    } else if book.cover.is_some() {
        "Embedded cover".to_owned()
    } else {
        "—".to_owned()
    };
    let cover_after_url = candidate
        .cover_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty());

    vec![
        MetadataDiffRow {
            field_key: "title",
            label: "Title",
            before: display_or_dash(&book.title),
            after: display_or_dash(title_after),
            changed: !title_after.is_empty() && book.title.trim() != title_after,
        },
        MetadataDiffRow {
            field_key: "author",
            label: "Author",
            before: display_or_dash(&book.author),
            after: display_or_dash(author_after),
            changed: !author_after.is_empty() && book.author.trim() != author_after,
        },
        MetadataDiffRow {
            field_key: "series",
            label: "Series",
            before: display_or_dash(&series_before_raw),
            after: display_or_dash(&series_after_raw),
            changed: series_changed,
        },
        MetadataDiffRow {
            field_key: "description",
            label: "Description",
            before: display_or_dash(&preview_text(desc_before_raw, 120)),
            after: display_or_dash(&preview_text(desc_after_raw, 120)),
            changed: !desc_after_raw.is_empty() && desc_before_raw != desc_after_raw,
        },
        MetadataDiffRow {
            field_key: "publisher",
            label: "Publisher",
            before: display_or_dash(&book.publisher),
            after: display_or_dash(publisher_after),
            changed: !publisher_after.is_empty() && book.publisher.trim() != publisher_after,
        },
        MetadataDiffRow {
            field_key: "pub_date",
            label: "Published Date",
            before: display_or_dash(&book.pub_date),
            after: display_or_dash(pub_date_after),
            changed: !pub_date_after.is_empty() && book.pub_date.trim() != pub_date_after,
        },
        MetadataDiffRow {
            field_key: "language",
            label: "Language",
            before: display_or_dash(&book.language),
            after: display_or_dash(language_after),
            changed: !language_after.is_empty() && book.language.trim() != language_after,
        },
        MetadataDiffRow {
            field_key: "tags",
            label: "Tags",
            before: display_or_dash(&before_tags),
            after: display_or_dash(&after_tags),
            changed: !after_tags_vec.is_empty() && before_tags_vec != after_tags_vec,
        },
        MetadataDiffRow {
            field_key: "isbn",
            label: "ISBN",
            before: display_or_dash(&book.isbn),
            after: display_or_dash(&isbn_after),
            changed: !isbn_after.is_empty() && book.isbn.trim() != isbn_after,
        },
        MetadataDiffRow {
            field_key: "asin",
            label: "ASIN",
            before: display_or_dash(&book.asin),
            after: display_or_dash(&asin_after),
            changed: !asin_after.is_empty() && book.asin.trim() != asin_after,
        },
        MetadataDiffRow {
            field_key: "sorts",
            label: "Sort Title / Author Sort",
            before: display_or_dash(&sorts_before_raw),
            after: display_or_dash(&sorts_after_raw),
            changed: sorts_changed,
        },
        MetadataDiffRow {
            field_key: "cover",
            label: "Cover URL",
            before: cover_before,
            after: cover_after_url
                .map(|u| preview_text(u, 80))
                .unwrap_or_else(|| "—".to_owned()),
            changed: cover_after_url.is_some(),
        },
    ]
}

fn cover_url_caption(raw_url: &str) -> String {
    if let Ok(parsed) = url::Url::parse(raw_url.trim())
        && let Some(host) = parsed.host_str()
    {
        let path = parsed.path();
        let mut chars = path.chars();
        let head: String = chars.by_ref().take(42).collect();
        return if chars.next().is_some() {
            format!("{host}{head}…")
        } else {
            format!("{host}{head}")
        };
    }
    preview_text(raw_url, 64)
}

pub fn render_metadata_match_modal(
    state: &MetadataMatchModalState,
    callbacks: MetadataModalCallbacks,
    cx: &mut App,
) -> AnyElement {
    let colors = cx.theme().colors;
    let display_title = if state.book_title.trim().is_empty() {
        "Untitled book"
    } else {
        state.book_title.trim()
    };
    let searching = match state.active_tab {
        MetadataModalTab::Metadata => state.loading_meta,
        MetadataModalTab::Covers => state.loading_covers,
    };

    let on_close_backdrop = callbacks.on_close.clone();
    let on_close_btn = callbacks.on_close;
    let on_tab_meta = callbacks.on_switch_tab.clone();
    let on_tab_covers = callbacks.on_switch_tab;
    let on_search_bar = callbacks.on_search.clone();
    let on_search_covers = callbacks.on_search;

    let tab_pill = |id: &'static str,
                    label: &'static str,
                    active: bool,
                    target: MetadataModalTab,
                    cb: ModalTabCallback| {
        div()
            .id(id)
            .h(px(26.))
            .px_3()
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

    let tab_body: AnyElement = match state.active_tab {
        MetadataModalTab::Metadata => {
            let selected_idx = if state.candidates.is_empty() {
                0
            } else {
                state.selected_candidate.min(state.candidates.len() - 1)
            };
            let selected_cand = state.candidates.get(selected_idx);

            let left_pane: AnyElement = if state.loading_meta {
                div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .child(MutedText::new("Searching metadata providers…"))
                    .into_any_element()
            } else if state.candidates.is_empty() {
                div()
                    .p_4()
                    .child(MutedText::new(
                        "No matches found. Edit the search fields above and try again.",
                    ))
                    .into_any_element()
            } else {
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("meta-candidates-scroll")
                            .size_full()
                            .p_2()
                            .pr_4()
                            .overflow_y_scroll()
                            .track_scroll(&state.candidates_scroll)
                            .children(state.candidates.iter().enumerate().map(|(idx, cand)| {
                                let is_selected = idx == selected_idx;
                                let on_select = callbacks.on_select_candidate.clone();
                                let score_pct = cand.score.min(100);
                                let meta_line = match (
                                    cand.pub_date.trim().is_empty(),
                                    cand.edition_note.trim().is_empty(),
                                ) {
                                    (false, false) => {
                                        format!(
                                            "{} · {}",
                                            cand.pub_date.trim(),
                                            cand.edition_note.trim()
                                        )
                                    }
                                    (false, true) => cand.pub_date.trim().to_owned(),
                                    (true, false) => cand.edition_note.trim().to_owned(),
                                    (true, true) => String::new(),
                                };

                                div()
                                    .id(SharedString::from(format!("meta-cand-{idx}")))
                                    .w_full()
                                    .mb_1p5()
                                    .p_2p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(if is_selected {
                                        colors.ring
                                    } else {
                                        colors.border
                                    })
                                    .bg(if is_selected {
                                        colors.accent
                                    } else {
                                        colors.background
                                    })
                                    .cursor_pointer()
                                    .when(!is_selected, |el| {
                                        el.hover(move |s| s.bg(colors.secondary))
                                    })
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .on_click(move |_, window, cx| on_select(idx, window, cx))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .px(px(6.))
                                                    .py(px(1.))
                                                    .rounded_sm()
                                                    .border_1()
                                                    .border_color(colors.border)
                                                    .bg(if is_selected {
                                                        colors.background
                                                    } else {
                                                        colors.secondary
                                                    })
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(colors.muted_foreground)
                                                    .child(cand.source.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(if score_pct >= 80 {
                                                        colors.success
                                                    } else {
                                                        colors.muted_foreground
                                                    })
                                                    .child(format!("{score_pct}%")),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(colors.foreground)
                                            .truncate()
                                            .child(cand.title.clone()),
                                    )
                                    .when(!cand.author.trim().is_empty(), |card| {
                                        card.child(
                                            div()
                                                .text_xs()
                                                .text_color(colors.muted_foreground)
                                                .truncate()
                                                .child(cand.author.clone()),
                                        )
                                    })
                                    .when(!meta_line.is_empty(), |card| {
                                        card.child(
                                            div()
                                                .text_xs()
                                                .text_color(colors.muted_foreground)
                                                .truncate()
                                                .child(meta_line),
                                        )
                                    })
                            })),
                    )
                    .child(
                        div().absolute().inset_0().child(
                            Scrollbar::vertical(&state.candidates_scroll)
                                .id("meta-candidates-scrollbar")
                                .viewport_from_layout(),
                        ),
                    )
                    .into_any_element()
            };

            let right_pane: AnyElement = if let Some(cand) = selected_cand {
                let diff_rows = build_diff_rows(&state.current_book, cand);
                let visible_rows: Vec<MetadataDiffRow> = diff_rows
                    .into_iter()
                    .filter(|row| row.before != "—" || row.after != "—")
                    .collect();
                let on_toggle_crop = callbacks.on_toggle_crop;
                let on_apply = callbacks.on_apply_metadata;
                let can_apply = visible_rows
                    .iter()
                    .any(|row| row.changed && state.fields.is_selected(row.field_key));

                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .h_full()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("meta-diff-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scrollbar()
                            .child(
                                div()
                                    .w_full()
                                    .p_4()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .pb_1()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(colors.foreground)
                                                    .truncate()
                                                    .child(format!(
                                                        "{} · {}",
                                                        cand.title, cand.source
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(colors.muted_foreground)
                                                    .flex_shrink_0()
                                                    .child("Click fields to toggle"),
                                            ),
                                    )
                                    .children(visible_rows.into_iter().map(|row| {
                                        let checked = state.fields.is_selected(row.field_key);
                                        let key = row.field_key;
                                        let on_toggle = callbacks.on_toggle_field.clone();
                                        let highlight = row.changed && checked;
                                        div()
                                            .id(SharedString::from(format!("meta-diff-row-{key}")))
                                            .w_full()
                                            .overflow_hidden()
                                            .p_2p5()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(if highlight {
                                                colors.ring
                                            } else {
                                                colors.border
                                            })
                                            .bg(if highlight {
                                                colors.secondary
                                            } else {
                                                colors.background
                                            })
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(colors.secondary_hover))
                                            .flex()
                                            .items_start()
                                            .gap_2p5()
                                            .on_click(move |_, window, cx| {
                                                on_toggle(key, window, cx)
                                            })
                                            .child(
                                                Icon::new(if checked {
                                                    I::SquareCheck
                                                } else {
                                                    I::Square
                                                })
                                                .size_4()
                                                .mt_0p5()
                                                .text_color(if checked {
                                                    colors.foreground
                                                } else {
                                                    colors.muted_foreground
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
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .gap_2()
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(colors.foreground)
                                                                    .child(row.label),
                                                            )
                                                            .when(row.changed, |hdr| {
                                                                hdr.child(
                                                                    div()
                                                                        .text_xs()
                                                                        .font_weight(
                                                                            FontWeight::MEDIUM,
                                                                        )
                                                                        .text_color(colors.success)
                                                                        .child("Changed"),
                                                                )
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .min_w_0()
                                                            .flex()
                                                            .flex_wrap()
                                                            .items_center()
                                                            .gap_1p5()
                                                            .text_xs()
                                                            .child(
                                                                div()
                                                                    .max_w_full()
                                                                    .min_w_0()
                                                                    .truncate()
                                                                    .text_color(
                                                                        colors.muted_foreground,
                                                                    )
                                                                    .child(row.before),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex_shrink_0()
                                                                    .text_color(
                                                                        colors.muted_foreground,
                                                                    )
                                                                    .child("→"),
                                                            )
                                                            .child(
                                                                div()
                                                                    .max_w_full()
                                                                    .min_w_0()
                                                                    .truncate()
                                                                    .when(row.changed, |el| {
                                                                        el.font_weight(
                                                                            FontWeight::MEDIUM,
                                                                        )
                                                                    })
                                                                    .text_color(if row.changed {
                                                                        colors.foreground
                                                                    } else {
                                                                        colors.muted_foreground
                                                                    })
                                                                    .child(row.after),
                                                            ),
                                                    ),
                                            )
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .px_4()
                            .py_3()
                            .flex_shrink_0()
                            .border_t_1()
                            .border_color(colors.border)
                            .bg(colors.secondary)
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Switch::new("meta-modal-crop-cover")
                                            .small()
                                            .checked(state.crop_cover_to_kindle)
                                            .color(colors.primary)
                                            .accessibility_label("Crop cover to 2:3")
                                            .on_change(move |_, window, cx| {
                                                on_toggle_crop(window, cx)
                                            }),
                                    )
                                    .child(
                                        Icon::new(I::Crop)
                                            .size_4()
                                            .text_color(colors.muted_foreground),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(colors.foreground)
                                            .child("Crop cover to 2:3"),
                                    ),
                            )
                            .child(
                                Button::new("meta-modal-apply")
                                    .primary()
                                    .small()
                                    .icon(I::Check)
                                    .label("Apply Selected Fields")
                                    .disabled(!can_apply)
                                    .on_click(move |_, window, cx| on_apply(window, cx)),
                            ),
                    )
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(EmptyState::new(
                        I::BookMarked,
                        if state.loading_meta {
                            "Searching metadata sources…"
                        } else {
                            "Select a match to review field changes"
                        },
                    ))
                    .into_any_element()
            };

            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .child(
                    div()
                        .w(px(260.))
                        .flex_shrink_0()
                        .h_full()
                        .border_r_1()
                        .border_color(colors.border)
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .child(left_pane),
                )
                .child(right_pane)
                .into_any_element()
        }
        MetadataModalTab::Covers => {
            let on_toggle_crop = callbacks.on_toggle_crop;
            let crop_enabled = state.crop_cover_to_kindle;
            let covers_body: AnyElement = if state.loading_covers {
                div()
                    .h(px(240.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(MutedText::new(
                        "Searching Apple Books, Open Library, Google Books, AniList, and MangaDex for covers…",
                    ))
                    .into_any_element()
            } else if state.cover_candidates.is_empty() {
                div()
                    .h(px(240.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(EmptyState::new(I::Image, "No cover candidates found"))
                    .into_any_element()
            } else {
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(state.cover_candidates.iter().enumerate().map(|(idx, cov)| {
                        let url = cov.url.clone();
                        let on_apply = callbacks.on_apply_cover_url.clone();
                        let caption = cover_url_caption(&cov.url);
                        div()
                            .id(SharedString::from(format!("cover-cand-{idx}")))
                            .w_full()
                            .p_3()
                            .rounded_lg()
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.background)
                            .hover(move |s| s.bg(colors.secondary))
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
                                            .w(px(40.))
                                            .h(px(56.))
                                            .flex_shrink_0()
                                            .rounded_sm()
                                            .border_1()
                                            .border_color(colors.border)
                                            .bg(colors.secondary)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                Icon::new(I::Image)
                                                    .size_5()
                                                    .text_color(colors.muted_foreground),
                                            ),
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
                                                    .flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .min_w_0()
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .px(px(6.))
                                                            .py(px(1.))
                                                            .rounded_sm()
                                                            .border_1()
                                                            .border_color(colors.border)
                                                            .bg(colors.secondary)
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(colors.muted_foreground)
                                                            .child(cov.source.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_sm()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(colors.foreground)
                                                            .truncate()
                                                            .child(cov.label.clone()),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(colors.muted_foreground)
                                                    .truncate()
                                                    .child(caption),
                                            ),
                                    ),
                            )
                            .child(
                                Button::new(SharedString::from(format!("apply-cover-btn-{idx}")))
                                    .primary()
                                    .small()
                                    .icon(I::Download)
                                    .label("Apply Cover")
                                    .on_click(move |_, window, cx| {
                                        on_apply(url.clone(), crop_enabled, window, cx)
                                    }),
                            )
                    }))
                    .into_any_element()
            };

            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .px_5()
                        .py_2()
                        .flex_shrink_0()
                        .border_b_1()
                        .border_color(colors.border)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Switch::new("cover-gallery-crop-switch")
                                        .small()
                                        .checked(crop_enabled)
                                        .color(colors.primary)
                                        .accessibility_label("Crop to Kindle 2:3 ratio")
                                        .on_change(move |_, window, cx| on_toggle_crop(window, cx)),
                                )
                                .child(
                                    Icon::new(I::Crop)
                                        .size_4()
                                        .text_color(colors.muted_foreground),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.foreground)
                                        .child("Crop to Kindle 2:3 ratio"),
                                ),
                        )
                        .child(
                            Button::new("cover-gallery-refresh")
                                .outline()
                                .small()
                                .icon(I::RotateCw)
                                .label(if state.loading_covers {
                                    "Refreshing…"
                                } else {
                                    "Refresh covers"
                                })
                                .disabled(state.loading_covers)
                                .on_click(move |_, window, cx| on_search_covers(window, cx)),
                        ),
                )
                .child(
                    div()
                        .id("cover-gallery-scroll")
                        .flex_1()
                        .min_h_0()
                        .p_4()
                        .overflow_y_scrollbar()
                        .child(covers_body),
                )
                .into_any_element()
        }
    };

    div()
        .id("metadata-modal-backdrop")
        .absolute()
        .inset_0()
        .bg(hsla(0., 0., 0., 0.45))
        .occlude()
        .p_6()
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            on_close_backdrop(window, cx);
        })
        .child(
            div()
                .id("metadata-modal-card")
                .key_context("MetadataModal")
                .w(px(760.))
                .max_w_full()
                .h(px(620.))
                .max_h_full()
                .rounded_xl()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .shadow_lg()
                .overflow_hidden()
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .px_5()
                        .py_3()
                        .flex_shrink_0()
                        .border_b_1()
                        .border_color(colors.border)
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
                                .gap_2()
                                .child(
                                    Icon::new(I::Sparkles)
                                        .size_4()
                                        .text_color(colors.muted_foreground),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(colors.foreground)
                                        .truncate()
                                        .child(format!("Match Metadata · {display_title}")),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .flex_shrink_0()
                                .child(SegmentedGroup::new([
                                    tab_pill(
                                        "meta-tab-metadata",
                                        "Metadata",
                                        state.active_tab == MetadataModalTab::Metadata,
                                        MetadataModalTab::Metadata,
                                        on_tab_meta,
                                    ),
                                    tab_pill(
                                        "meta-tab-covers",
                                        "Cover Gallery",
                                        state.active_tab == MetadataModalTab::Covers,
                                        MetadataModalTab::Covers,
                                        on_tab_covers,
                                    ),
                                ]))
                                .child(
                                    Button::new("meta-modal-close")
                                        .ghost()
                                        .small()
                                        .icon(I::X)
                                        .tooltip("Close")
                                        .on_click(move |_, window, cx| on_close_btn(window, cx)),
                                ),
                        ),
                )
                .child(
                    div()
                        .px_5()
                        .py_3()
                        .flex_shrink_0()
                        .border_b_1()
                        .border_color(colors.border)
                        .bg(colors.secondary)
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&state.title_input)),
                        )
                        .child(
                            div()
                                .w(px(176.))
                                .flex_shrink_0()
                                .child(Input::new(&state.author_input)),
                        )
                        .child(
                            div()
                                .w(px(136.))
                                .flex_shrink_0()
                                .child(Input::new(&state.isbn_input)),
                        )
                        .child(
                            Button::new("meta-modal-search-btn")
                                .primary()
                                .icon(I::Search)
                                .label(if searching { "Searching…" } else { "Search" })
                                .disabled(searching)
                                .on_click(move |_, window, cx| on_search_bar(window, cx)),
                        ),
                )
                .child(tab_body),
        )
        .into_any_element()
}

// ============================================================================
// Part B: Bulk Metadata Edit & Volume Auto-Numbering Modal
// ============================================================================

pub struct BulkMetadataModalState {
    pub book_ids: Vec<String>,
    pub has_comics: bool,
    pub has_books: bool,
    pub apply_author: bool,
    pub author_input: Entity<InputState>,
    pub apply_series: bool,
    pub series_input: Entity<InputState>,
    pub auto_number_volumes: bool,
    pub start_volume: usize,
    pub direction: Option<String>,
    pub panel_mode: Option<ComicPanelMode>,
    pub apply_preset: bool,
    pub preset_id: Option<String>,
}

impl BulkMetadataModalState {
    pub fn new(books: &[Book], book_ids: Vec<String>, window: &mut Window, cx: &mut App) -> Self {
        let selected: HashSet<&str> = book_ids.iter().map(String::as_str).collect();
        let mut has_comics = false;
        let mut has_books = false;
        for book in books {
            if selected.contains(book.id.as_str()) {
                if book.kind == "comic" {
                    has_comics = true;
                } else if !book.kind.is_empty() {
                    has_books = true;
                }
            }
        }
        let author_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Shared author name"));
        let series_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Shared series name"));
        Self {
            book_ids,
            has_comics,
            has_books,
            apply_author: false,
            author_input,
            apply_series: false,
            series_input,
            auto_number_volumes: false,
            start_volume: 1,
            direction: None,
            panel_mode: None,
            apply_preset: false,
            preset_id: None,
        }
    }

    pub fn has_any_change(&self) -> bool {
        self.apply_author
            || self.apply_series
            || self.auto_number_volumes
            || self.direction.is_some()
            || self.panel_mode.is_some()
            || self.apply_preset
    }
}

pub struct BulkModalCallbacks {
    pub on_close: ModalActionCallback,
    pub on_toggle_author: ModalActionCallback,
    pub on_toggle_series: ModalActionCallback,
    pub on_toggle_auto_number: ModalActionCallback,
    pub on_set_start_volume: ModalIndexCallback,
    pub on_set_direction: BulkDirectionCallback,
    pub on_set_panel_mode: BulkPanelModeCallback,
    pub on_set_preset: BulkPresetCallback,
    pub on_apply: ModalActionCallback,
}

/// Apply bulk metadata edits to matched books in queue order (numbering volumes sequentially
/// from `auto_number_start`), invalidating stale output on modified books, and returning the
/// count of books modified.
#[allow(clippy::too_many_arguments)]
pub fn apply_bulk_metadata_to_books(
    books: &mut [Book],
    target_ids: &[String],
    author: Option<&str>,
    series: Option<&str>,
    auto_number_start: Option<usize>,
    direction: Option<&str>,
    panel_mode: Option<ComicPanelMode>,
    preset_override: Option<Option<String>>,
) -> usize {
    let targets: HashSet<&str> = target_ids.iter().map(String::as_str).collect();
    if targets.is_empty() {
        return 0;
    }

    let mut next_volume = auto_number_start.unwrap_or(1);
    let mut modified_count = 0usize;

    for book in books.iter_mut() {
        if !targets.contains(book.id.as_str()) {
            continue;
        }
        if book.status.active() || book.status == Status::Complete {
            continue;
        }

        let mut book_changed = false;

        if let Some(raw_author) = author {
            let trimmed = raw_author.trim();
            if book.author != trimmed {
                book.author = trimmed.to_owned();
                book.author_sort = compute_author_sort(trimmed);
                book.author_edited = true;
                book_changed = true;
            }
        }

        if let Some(raw_series) = series {
            let trimmed = raw_series.trim();
            if book.series != trimmed {
                book.series = trimmed.to_owned();
                book.series_edited = true;
                book_changed = true;
            }
            if trimmed.is_empty() && auto_number_start.is_none() && !book.series_index.is_empty() {
                book.series_index.clear();
                book.series_edited = true;
                book_changed = true;
            }
        }

        if auto_number_start.is_some() {
            let vol = next_volume.to_string();
            next_volume = next_volume.saturating_add(1);
            if book.series_index != vol {
                book.series_index = vol;
                book.series_edited = true;
                book_changed = true;
            }
        }

        if let Some(dir) = direction
            && book.kind == "comic"
            && book.direction != dir
        {
            book.direction = dir.to_owned();
            book_changed = true;
        }

        if let Some(mode) = panel_mode
            && book.kind == "comic"
            && book.panel_mode != Some(mode)
        {
            book.panel_mode = Some(mode);
            book_changed = true;
        }

        if let Some(ref next_preset) = preset_override
            && book.kind != "comic"
            && book.typography_preset_id != *next_preset
        {
            book.typography_preset_id = next_preset.clone();
            book_changed = true;
        }

        if book_changed {
            book.invalidate_output_on_edit();
            modified_count += 1;
        }
    }

    modified_count
}

pub fn render_bulk_metadata_modal(
    state: &BulkMetadataModalState,
    presets: &[SavedTypographyPreset],
    callbacks: BulkModalCallbacks,
    cx: &mut App,
) -> AnyElement {
    let colors = cx.theme().colors;
    let count = state.book_ids.len();
    let count_noun = if count == 1 { "book" } else { "books" };
    let can_apply = count > 0 && state.has_any_change();

    let on_close_backdrop = callbacks.on_close.clone();
    let on_close_header = callbacks.on_close.clone();
    let on_close_cancel = callbacks.on_close;
    let on_toggle_author = callbacks.on_toggle_author;
    let on_toggle_series = callbacks.on_toggle_series;
    let on_toggle_auto_num = callbacks.on_toggle_auto_number;
    let on_dec_vol = callbacks.on_set_start_volume.clone();
    let on_inc_vol = callbacks.on_set_start_volume;
    let on_apply = callbacks.on_apply;

    let start_vol = state.start_volume;
    let numbering_preview = if count >= 3 {
        format!(
            "Assigns #{start_vol}, #{}, #{}… in queue order",
            start_vol.saturating_add(1),
            start_vol.saturating_add(2),
        )
    } else if count == 2 {
        format!(
            "Assigns #{start_vol} and #{} in queue order",
            start_vol.saturating_add(1),
        )
    } else {
        format!("Assigns #{start_vol}")
    };

    let checkbox_row =
        |id: &'static str, label: &'static str, checked: bool, cb: ModalActionCallback| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .on_click(move |_, window, cx| cb(window, cx))
                .child(
                    Icon::new(if checked { I::SquareCheck } else { I::Square })
                        .size_4()
                        .text_color(if checked {
                            colors.foreground
                        } else {
                            colors.muted_foreground
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.foreground)
                        .child(label),
                )
        };

    let seg_pill =
        |id: SharedString, label: String, active: bool, on_click: ModalActionCallback| {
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
                .on_click(move |_, window, cx| on_click(window, cx))
                .child(label)
        };

    let dir_pills = {
        let cb_keep = callbacks.on_set_direction.clone();
        let cb_rtl = callbacks.on_set_direction.clone();
        let cb_ltr = callbacks.on_set_direction;
        [
            seg_pill(
                "bulk-dir-keep".into(),
                "Keep".to_owned(),
                state.direction.is_none(),
                Rc::new(move |window, cx| cb_keep(None, window, cx)),
            ),
            seg_pill(
                "bulk-dir-rtl".into(),
                "RTL".to_owned(),
                state.direction.as_deref() == Some("rtl"),
                Rc::new(move |window, cx| cb_rtl(Some("rtl".to_owned()), window, cx)),
            ),
            seg_pill(
                "bulk-dir-ltr".into(),
                "LTR".to_owned(),
                state.direction.as_deref() == Some("ltr"),
                Rc::new(move |window, cx| cb_ltr(Some("ltr".to_owned()), window, cx)),
            ),
        ]
    };

    let panel_pills = {
        let cb_keep = callbacks.on_set_panel_mode.clone();
        let cb_virt = callbacks.on_set_panel_mode.clone();
        let cb_guided = callbacks.on_set_panel_mode.clone();
        let cb_off = callbacks.on_set_panel_mode;
        [
            seg_pill(
                "bulk-panel-keep".into(),
                "Keep".to_owned(),
                state.panel_mode.is_none(),
                Rc::new(move |window, cx| cb_keep(None, window, cx)),
            ),
            seg_pill(
                "bulk-panel-virtual".into(),
                "Virtual".to_owned(),
                state.panel_mode == Some(ComicPanelMode::VirtualPanels),
                Rc::new(move |window, cx| cb_virt(Some(ComicPanelMode::VirtualPanels), window, cx)),
            ),
            seg_pill(
                "bulk-panel-guided".into(),
                "Guided".to_owned(),
                state.panel_mode == Some(ComicPanelMode::GuidedView),
                Rc::new(move |window, cx| cb_guided(Some(ComicPanelMode::GuidedView), window, cx)),
            ),
            seg_pill(
                "bulk-panel-off".into(),
                "Off".to_owned(),
                state.panel_mode == Some(ComicPanelMode::Off),
                Rc::new(move |window, cx| cb_off(Some(ComicPanelMode::Off), window, cx)),
            ),
        ]
    };

    let mut preset_pills = Vec::with_capacity(2 + presets.len());
    {
        let cb_keep = callbacks.on_set_preset.clone();
        preset_pills.push(seg_pill(
            "bulk-preset-keep".into(),
            "Keep".to_owned(),
            !state.apply_preset,
            Rc::new(move |window, cx| cb_keep(false, None, window, cx)),
        ));
        let cb_none = callbacks.on_set_preset.clone();
        preset_pills.push(seg_pill(
            "bulk-preset-none".into(),
            "None".to_owned(),
            state.apply_preset && state.preset_id.is_none(),
            Rc::new(move |window, cx| cb_none(true, None, window, cx)),
        ));
        for (idx, preset) in presets.iter().enumerate() {
            let cb_item = callbacks.on_set_preset.clone();
            let pid = preset.id.clone();
            let active =
                state.apply_preset && state.preset_id.as_deref() == Some(preset.id.as_str());
            preset_pills.push(seg_pill(
                SharedString::from(format!("bulk-preset-{idx}")),
                preset.name.clone(),
                active,
                Rc::new(move |window, cx| cb_item(true, Some(pid.clone()), window, cx)),
            ));
        }
    }

    div()
        .id("bulk-meta-backdrop")
        .absolute()
        .inset_0()
        .bg(hsla(0., 0., 0., 0.45))
        .occlude()
        .p_6()
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            on_close_backdrop(window, cx);
        })
        .child(
            div()
                .id("bulk-meta-card")
                .w(px(520.))
                .max_w_full()
                .max_h_full()
                .rounded_xl()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .shadow_lg()
                .overflow_hidden()
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .px_5()
                        .py_3()
                        .flex_shrink_0()
                        .border_b_1()
                        .border_color(colors.border)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(I::SlidersHorizontal)
                                        .size_4()
                                        .text_color(colors.muted_foreground),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(colors.foreground)
                                        .child(format!("Bulk Edit · {count} {count_noun}")),
                                ),
                        )
                        .child(
                            Button::new("bulk-meta-close")
                                .ghost()
                                .small()
                                .icon(I::X)
                                .tooltip("Close")
                                .on_click(move |_, window, cx| on_close_header(window, cx)),
                        ),
                )
                .child(
                    div()
                        .id("bulk-meta-scroll")
                        .min_h_0()
                        .flex_shrink(1.0)
                        .overflow_y_scrollbar()
                        .child(
                            div()
                                .w_full()
                                .p_4()
                                .flex()
                                .flex_col()
                                .gap_4()
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1p5()
                                        .child(checkbox_row(
                                            "bulk-toggle-author",
                                            "Shared Author",
                                            state.apply_author,
                                            on_toggle_author,
                                        ))
                                        .child(
                                            div()
                                                .when(!state.apply_author, |el| el.opacity(0.55))
                                                .child(Input::new(&state.author_input)),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1p5()
                                        .child(checkbox_row(
                                            "bulk-toggle-series",
                                            "Shared Series",
                                            state.apply_series,
                                            on_toggle_series,
                                        ))
                                        .child(
                                            div()
                                                .when(!state.apply_series, |el| el.opacity(0.55))
                                                .child(Input::new(&state.series_input)),
                                        ),
                                )
                                .child(
                                    div()
                                        .p_3()
                                        .rounded_lg()
                                        .border_1()
                                        .border_color(colors.border)
                                        .bg(colors.secondary)
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_3()
                                                .child(checkbox_row(
                                                    "bulk-toggle-autonum",
                                                    "Auto-number volumes starting at",
                                                    state.auto_number_volumes,
                                                    on_toggle_auto_num,
                                                ))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_1p5()
                                                        .flex_shrink_0()
                                                        .child(
                                                            Button::new("bulk-vol-dec")
                                                                .outline()
                                                                .small()
                                                                .icon(I::Minus)
                                                                .tooltip("Decrease starting volume")
                                                                .disabled(
                                                                    !state.auto_number_volumes
                                                                        || start_vol == 0,
                                                                )
                                                                .on_click(move |_, window, cx| {
                                                                    on_dec_vol(
                                                                        start_vol.saturating_sub(1),
                                                                        window,
                                                                        cx,
                                                                    )
                                                                }),
                                                        )
                                                        .child(
                                                            div()
                                                                .min_w(px(32.))
                                                                .text_center()
                                                                .text_sm()
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(
                                                                    if state.auto_number_volumes {
                                                                        colors.foreground
                                                                    } else {
                                                                        colors.muted_foreground
                                                                    },
                                                                )
                                                                .child(start_vol.to_string()),
                                                        )
                                                        .child(
                                                            Button::new("bulk-vol-inc")
                                                                .outline()
                                                                .small()
                                                                .icon(I::Plus)
                                                                .tooltip("Increase starting volume")
                                                                .disabled(
                                                                    !state.auto_number_volumes,
                                                                )
                                                                .on_click(move |_, window, cx| {
                                                                    on_inc_vol(
                                                                        start_vol.saturating_add(1),
                                                                        window,
                                                                        cx,
                                                                    )
                                                                }),
                                                        ),
                                                ),
                                        )
                                        .when(state.auto_number_volumes, |box_el| {
                                            box_el.child(MutedText::new(numbering_preview))
                                        }),
                                )
                                .when(state.has_comics, |body| {
                                    body.child(
                                        div()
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
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(colors.foreground)
                                                            .child("Comic Direction"),
                                                    )
                                                    .child(SegmentedGroup::new(dir_pills)),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_3()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(colors.foreground)
                                                            .child("Panel Mode"),
                                                    )
                                                    .child(SegmentedGroup::new(panel_pills)),
                                            ),
                                    )
                                })
                                .when(state.has_books, |body| {
                                    body.child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(colors.foreground)
                                                    .child("Reading Preset"),
                                            )
                                            .child(SegmentedGroup::new(preset_pills).wrap()),
                                    )
                                }),
                        ),
                )
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .flex_shrink_0()
                        .border_t_1()
                        .border_color(colors.border)
                        .bg(colors.secondary)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(MutedText::new("Only checked fields will be updated."))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .flex_shrink_0()
                                .child(
                                    Button::new("bulk-meta-cancel")
                                        .outline()
                                        .small()
                                        .label("Cancel")
                                        .on_click(move |_, window, cx| on_close_cancel(window, cx)),
                                )
                                .child(
                                    Button::new("bulk-meta-apply")
                                        .primary()
                                        .small()
                                        .icon(I::Check)
                                        .label(format!("Apply to {count} {count_noun}"))
                                        .disabled(!can_apply)
                                        .on_click(move |_, window, cx| on_apply(window, cx)),
                                ),
                        ),
                ),
        )
        .into_any_element()
}

// ============================================================================
// Part C: On-Device Kindle In-Place Metadata / Series / Tags Editor Modal
// ============================================================================

pub struct DeviceMetadataModalState {
    pub targets: Vec<String>,
    pub kfx_editable_count: usize,
    pub non_kfx_count: usize,
    pub drm_count: usize,
    pub is_single: bool,
    pub apply_title: bool,
    pub apply_author: bool,
    pub apply_series: bool,
    pub apply_tags: bool,
    pub apply_publisher: bool,
    pub apply_language: bool,
    pub apply_asin: bool,
    pub auto_number_series: bool,
    pub start_index: u32,
    pub series_title_format: SeriesTitleFormat,
    pub organize_folders: bool,
    pub folder_layout: DeviceFolderLayout,
    pub title_input: Entity<InputState>,
    pub author_input: Entity<InputState>,
    pub series_input: Entity<InputState>,
    pub series_index_input: Entity<InputState>,
    pub tags_input: Entity<InputState>,
    pub publisher_input: Entity<InputState>,
    pub language_input: Entity<InputState>,
    pub asin_input: Entity<InputState>,
}

impl DeviceMetadataModalState {
    pub fn has_any_change(&self) -> bool {
        self.apply_title
            || self.apply_author
            || self.apply_series
            || self.apply_tags
            || self.apply_publisher
            || self.apply_language
            || self.apply_asin
            || self.auto_number_series
            || self.organize_folders
    }
}

pub struct DeviceModalCallbacks {
    pub on_close: ModalActionCallback,
    pub on_toggle_field: ModalFieldToggleCallback,
    pub on_set_start_index: DeviceStartIndexCallback,
    pub on_set_series_format: DeviceSeriesFormatCallback,
    pub on_apply: ModalActionCallback,
}

pub fn render_device_metadata_modal(
    state: &DeviceMetadataModalState,
    callbacks: DeviceModalCallbacks,
    cx: &mut App,
) -> AnyElement {
    let colors = cx.theme().colors;
    let total = state.targets.len();
    let editable = state.kfx_editable_count;
    let can_apply = editable > 0 && state.has_any_change();

    let on_close_backdrop = callbacks.on_close.clone();
    let on_close_header = callbacks.on_close.clone();
    let on_close_cancel = callbacks.on_close;
    let on_apply = callbacks.on_apply;

    let toggle = |key: &'static str| {
        let cb = callbacks.on_toggle_field.clone();
        Rc::new(move |window: &mut Window, cx: &mut App| cb(key, window, cx)) as ModalActionCallback
    };

    let checkbox_row =
        |id: &'static str, label: &'static str, checked: bool, cb: ModalActionCallback| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .on_click(move |_, window, cx| cb(window, cx))
                .child(
                    Icon::new(if checked { I::SquareCheck } else { I::Square })
                        .size_4()
                        .text_color(if checked {
                            colors.foreground
                        } else {
                            colors.muted_foreground
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.foreground)
                        .child(label),
                )
        };

    let series_format_pills: Vec<AnyElement> = SeriesTitleFormat::all()
        .iter()
        .enumerate()
        .map(|(ix, &fmt)| {
            let active = state.series_title_format == fmt;
            let cb = callbacks.on_set_series_format.clone();
            div()
                .id(SharedString::from(format!("dev-meta-sfmt-{ix}")))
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
                .on_click(move |_, window, cx| cb(fmt, window, cx))
                .child(fmt.label())
                .into_any_element()
        })
        .collect();

    let start_idx = state.start_index.max(1);
    let on_dec_idx = callbacks.on_set_start_index.clone();
    let on_inc_idx = callbacks.on_set_start_index;
    let numbering_preview = if editable >= 3 {
        format!(
            "Numbers #{start_idx}, #{}, #{}… in list order",
            start_idx.saturating_add(1),
            start_idx.saturating_add(2),
        )
    } else if editable == 2 {
        format!(
            "Numbers #{start_idx} and #{} in list order",
            start_idx.saturating_add(1),
        )
    } else {
        format!("Assigns #{start_idx}")
    };

    let subtitle = if state.is_single {
        "Patches this KFX file directly on your Kindle in-place.".to_owned()
    } else {
        format!(
            "Updates {editable} DRM-free KFX book{} directly on your Kindle in-place.",
            if editable == 1 { "" } else { "s" }
        )
    };

    let warning_note = if state.non_kfx_count > 0 || state.drm_count > 0 {
        let mut parts = Vec::new();
        if state.non_kfx_count > 0 {
            parts.push(format!(
                "{} non-KFX file{} (use Reprocess to convert to KFX first)",
                state.non_kfx_count,
                if state.non_kfx_count == 1 { "" } else { "s" }
            ));
        }
        if state.drm_count > 0 {
            parts.push(format!(
                "{} DRM-protected store book{}",
                state.drm_count,
                if state.drm_count == 1 { "" } else { "s" }
            ));
        }
        Some(format!("Will skip {}.", parts.join(" and ")))
    } else {
        None
    };

    let organize_label = match state.folder_layout {
        DeviceFolderLayout::Flat => "Move into documents/Kindle Thing/",
        DeviceFolderLayout::ByAuthor => "Organize into Kindle Thing / Author folders",
        DeviceFolderLayout::BySeries => "Organize into Kindle Thing / Series folders",
        DeviceFolderLayout::ByAuthorSeries => "Organize into Kindle Thing / Author / Series",
    };

    div()
        .id("dev-meta-backdrop")
        .absolute()
        .inset_0()
        .bg(hsla(0., 0., 0., 0.45))
        .occlude()
        .p_6()
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            on_close_backdrop(window, cx);
        })
        .child(
            div()
                .id("dev-meta-dialog")
                .w(px(540.))
                .max_w_full()
                .max_h_full()
                .rounded_xl()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .shadow_xl()
                .overflow_hidden()
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .flex_shrink_0()
                        .border_b_1()
                        .border_color(colors.border)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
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
                                        .child(if state.is_single {
                                            "Edit Book on Kindle".to_owned()
                                        } else {
                                            format!("Edit {total} Books on Kindle")
                                        }),
                                )
                                .child(MutedText::new(subtitle)),
                        )
                        .child(
                            Button::new("dev-meta-close")
                                .ghost()
                                .small()
                                .icon(I::X)
                                .accessibility_label("Close on-device metadata editor")
                                .on_click(move |_, window, cx| on_close_header(window, cx)),
                        ),
                )
                .child(
                    div()
                        .id("dev-meta-scroll")
                        .min_h_0()
                        .flex_shrink(1.0)
                        .overflow_y_scrollbar()
                        .child(
                            div()
                                .w_full()
                                .p_4()
                                .flex()
                                .flex_col()
                                .gap_3p5()
                                .when_some(warning_note, |body, warn| {
                                    body.child(
                                        div()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(colors.warning)
                                            .bg(colors.secondary)
                                            .px_3()
                                            .py_2()
                                            .text_xs()
                                            .text_color(colors.foreground)
                                            .child(warn),
                                    )
                                })
                                .when(state.is_single, |body| {
                                    body.child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1p5()
                                            .child(checkbox_row(
                                                "dev-meta-chk-title",
                                                "Title",
                                                state.apply_title,
                                                toggle("title"),
                                            ))
                                            .child(
                                                Input::new(&state.title_input)
                                                    .disabled(!state.apply_title),
                                            ),
                                    )
                                })
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1p5()
                                        .child(checkbox_row(
                                            "dev-meta-chk-author",
                                            "Author",
                                            state.apply_author,
                                            toggle("author"),
                                        ))
                                        .child(
                                            Input::new(&state.author_input)
                                                .disabled(!state.apply_author),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .child(checkbox_row(
                                            "dev-meta-chk-series",
                                            "Series",
                                            state.apply_series,
                                            toggle("series"),
                                        ))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    div().flex_1().min_w_0().child(
                                                        Input::new(&state.series_input)
                                                            .disabled(!state.apply_series),
                                                    ),
                                                )
                                                .when(state.is_single, |row| {
                                                    row.child(
                                                        div().w(px(96.)).flex_shrink_0().child(
                                                            Input::new(&state.series_index_input)
                                                                .disabled(!state.apply_series),
                                                        ),
                                                    )
                                                }),
                                        )
                                        .when(!state.is_single, |col| {
                                            col.child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_2()
                                                    .child(checkbox_row(
                                                        "dev-meta-chk-autonum",
                                                        "Auto-number volumes",
                                                        state.auto_number_series,
                                                        toggle("auto_number"),
                                                    ))
                                                    .when(state.auto_number_series, |row| {
                                                        row.child(
                                                            div()
                                                                .flex()
                                                                .items_center()
                                                                .gap_1()
                                                                .child(
                                                                    Button::new("dev-meta-idx-dec")
                                                                        .outline()
                                                                        .xsmall()
                                                                        .label("-")
                                                                        .disabled(start_idx <= 1)
                                                                        .on_click(
                                                                            move |_, w, cx| {
                                                                                on_dec_idx(
                                                                                start_idx
                                                                                    .saturating_sub(
                                                                                        1,
                                                                                    )
                                                                                    .max(1),
                                                                                w,
                                                                                cx,
                                                                            );
                                                                            },
                                                                        ),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .px_1p5()
                                                                        .text_xs()
                                                                        .font_weight(
                                                                            FontWeight::MEDIUM,
                                                                        )
                                                                        .child(format!(
                                                                            "Start #{start_idx}"
                                                                        )),
                                                                )
                                                                .child(
                                                                    Button::new("dev-meta-idx-inc")
                                                                        .outline()
                                                                        .xsmall()
                                                                        .label("+")
                                                                        .on_click(
                                                                            move |_, w, cx| {
                                                                                on_inc_idx(
                                                                                start_idx
                                                                                    .saturating_add(
                                                                                        1,
                                                                                    ),
                                                                                w,
                                                                                cx,
                                                                            );
                                                                            },
                                                                        ),
                                                                ),
                                                        )
                                                    }),
                                            )
                                            .when(state.auto_number_series, |col| {
                                                col.child(MutedText::new(numbering_preview))
                                            })
                                        })
                                        .when(
                                            state.apply_series || state.auto_number_series,
                                            |col| {
                                                col.child(
                                                    div()
                                                        .flex()
                                                        .flex_col()
                                                        .gap_1()
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(colors.muted_foreground)
                                                                .child("Kindle Library grouping"),
                                                        )
                                                        .child(
                                                            SegmentedGroup::new(
                                                                series_format_pills,
                                                            )
                                                            .wrap(),
                                                        )
                                                        .child(MutedText::new(
                                                            state.series_title_format.description(),
                                                        )),
                                                )
                                            },
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1p5()
                                        .child(checkbox_row(
                                            "dev-meta-chk-tags",
                                            "Tags (comma-separated)",
                                            state.apply_tags,
                                            toggle("tags"),
                                        ))
                                        .child(
                                            Input::new(&state.tags_input)
                                                .disabled(!state.apply_tags),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_start()
                                        .gap_3()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .flex_col()
                                                .gap_1p5()
                                                .child(checkbox_row(
                                                    "dev-meta-chk-publisher",
                                                    "Publisher",
                                                    state.apply_publisher,
                                                    toggle("publisher"),
                                                ))
                                                .child(
                                                    Input::new(&state.publisher_input)
                                                        .disabled(!state.apply_publisher),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .w(px(130.))
                                                .flex_shrink_0()
                                                .flex()
                                                .flex_col()
                                                .gap_1p5()
                                                .child(checkbox_row(
                                                    "dev-meta-chk-language",
                                                    "Language",
                                                    state.apply_language,
                                                    toggle("language"),
                                                ))
                                                .child(
                                                    Input::new(&state.language_input)
                                                        .disabled(!state.apply_language),
                                                ),
                                        ),
                                )
                                .when(state.is_single, |body| {
                                    body.child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1p5()
                                            .child(checkbox_row(
                                                "dev-meta-chk-asin",
                                                "ASIN (blank = personal doc)",
                                                state.apply_asin,
                                                toggle("asin"),
                                            ))
                                            .child(
                                                Input::new(&state.asin_input)
                                                    .disabled(!state.apply_asin),
                                            ),
                                    )
                                })
                                .child(
                                    div().pt_1().border_t_1().border_color(colors.border).child(
                                        checkbox_row(
                                            "dev-meta-chk-organize",
                                            organize_label,
                                            state.organize_folders,
                                            toggle("organize"),
                                        ),
                                    ),
                                ),
                        ),
                )
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .flex_shrink_0()
                        .border_t_1()
                        .border_color(colors.border)
                        .bg(colors.secondary)
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("dev-meta-cancel")
                                .outline()
                                .small()
                                .label("Cancel")
                                .on_click(move |_, window, cx| on_close_cancel(window, cx)),
                        )
                        .child(
                            Button::new("dev-meta-apply")
                                .primary()
                                .small()
                                .icon(I::Check)
                                .label(if editable <= 1 {
                                    "Update on Kindle".to_owned()
                                } else {
                                    format!("Update {editable} on Kindle")
                                })
                                .disabled(!can_apply)
                                .on_click(move |_, window, cx| on_apply(window, cx)),
                        ),
                ),
        )
        .into_any_element()
}

// ============================================================================
// Part D: One-Click "Auto-Group Series on Kindle" Preview Modal
// ============================================================================

pub struct AutoGroupModalState {
    pub plan: crate::engine::auto_group::AutoGroupPlan,
    pub format: SeriesTitleFormat,
    pub scroll_handle: ScrollHandle,
}

pub type AutoGroupToggleCallback = Rc<dyn Fn(usize, &mut Window, &mut App)>;

pub struct AutoGroupModalCallbacks {
    pub on_close: ModalActionCallback,
    pub on_toggle_group: AutoGroupToggleCallback,
    pub on_set_format: DeviceSeriesFormatCallback,
    pub on_apply: ModalActionCallback,
}

pub fn render_auto_group_modal(
    state: &AutoGroupModalState,
    callbacks: AutoGroupModalCallbacks,
    cx: &mut App,
) -> AnyElement {
    let colors = cx.theme().colors;
    let selected_groups = state.plan.proposals.iter().filter(|p| p.enabled).count();
    let selected_books: usize = state
        .plan
        .proposals
        .iter()
        .filter(|p| p.enabled)
        .map(|p| p.members.len())
        .sum();
    let can_apply = selected_books > 0;

    let on_close_backdrop = callbacks.on_close.clone();
    let on_close_header = callbacks.on_close.clone();
    let on_close_cancel = callbacks.on_close;
    let on_apply = callbacks.on_apply;

    let series_format_pills: Vec<AnyElement> = SeriesTitleFormat::all()
        .iter()
        .enumerate()
        .map(|(ix, &fmt)| {
            let active = state.format == fmt;
            let cb = callbacks.on_set_format.clone();
            div()
                .id(SharedString::from(format!("auto-group-sfmt-{ix}")))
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
                .on_click(move |_, window, cx| cb(fmt, window, cx))
                .child(fmt.label())
                .into_any_element()
        })
        .collect();

    let mut skipped_parts: Vec<String> = Vec::new();
    if state.plan.already_grouped > 0 {
        skipped_parts.push(format!("{} already grouped", state.plan.already_grouped));
    }
    if state.plan.skipped_non_kfx > 0 {
        skipped_parts.push(format!("{} non-KFX", state.plan.skipped_non_kfx));
    }
    if state.plan.skipped_drm > 0 {
        skipped_parts.push(format!("{} DRM", state.plan.skipped_drm));
    }
    let skipped_summary = if skipped_parts.is_empty() {
        String::new()
    } else {
        format!("Untouched: {}", skipped_parts.join(" · "))
    };

    let body: AnyElement = if state.plan.proposals.is_empty() {
        div()
            .p_5()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.foreground)
                    .child("No ungrouped multi-volume KFX series detected."),
            )
            .child(MutedText::new(if skipped_summary.is_empty() {
                "Connect your Kindle with 2 or more DRM-free KFX books from the same series."
                    .to_owned()
            } else {
                skipped_summary.clone()
            }))
            .into_any_element()
    } else {
        div()
            .flex_1()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .child(
                div()
                    .id("auto-group-modal-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&state.scroll_handle)
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.muted_foreground)
                                    .child("Kindle library grouping format"),
                            )
                            .child(SegmentedGroup::new(series_format_pills).wrap())
                            .child(MutedText::new(state.format.description())),
                    )
                    .children(state.plan.proposals.iter().enumerate().map(|(ix, prop)| {
                        let cb = callbacks.on_toggle_group.clone();
                        let preview_items: String = prop
                            .members
                            .iter()
                            .take(6)
                            .map(|m| {
                                if m.proposed_index.is_empty() {
                                    m.current_title.clone()
                                } else {
                                    format!("#{} {}", m.proposed_index, m.proposed_display_title)
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(" · ");
                        let more_suffix = if prop.members.len() > 6 {
                            format!(" (+{} more)", prop.members.len() - 6)
                        } else {
                            String::new()
                        };
                        div()
                            .id(SharedString::from(format!("auto-group-prop-{ix}")))
                            .w_full()
                            .rounded_lg()
                            .border_1()
                            .border_color(if prop.enabled {
                                colors.ring.opacity(0.45)
                            } else {
                                colors.border
                            })
                            .bg(if prop.enabled {
                                colors.secondary.opacity(0.6)
                            } else {
                                colors.background
                            })
                            .p_3()
                            .cursor_pointer()
                            .hover(move |s| s.bg(colors.secondary))
                            .on_click(move |_, window, cx| cb(ix, window, cx))
                            .flex()
                            .items_start()
                            .gap_2p5()
                            .child(
                                Icon::new(if prop.enabled {
                                    I::SquareCheck
                                } else {
                                    I::Square
                                })
                                .size_4()
                                .mt(px(2.))
                                .text_color(if prop.enabled {
                                    colors.foreground
                                } else {
                                    colors.muted_foreground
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
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(colors.foreground)
                                                    .truncate()
                                                    .child(prop.series_name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px_2()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(colors.background)
                                                    .border_1()
                                                    .border_color(colors.border)
                                                    .text_xs()
                                                    .text_color(colors.muted_foreground)
                                                    .child(format!("{} books", prop.members.len())),
                                            ),
                                    )
                                    .when(!prop.author.is_empty(), |col| {
                                        col.child(
                                            div()
                                                .text_xs()
                                                .text_color(colors.muted_foreground)
                                                .truncate()
                                                .child(prop.author.clone()),
                                        )
                                    })
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .child(format!("{preview_items}{more_suffix}")),
                                    ),
                            )
                    }))
                    .when(!skipped_summary.is_empty(), |col| {
                        col.child(
                            div()
                                .pt_1()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .child(skipped_summary),
                        )
                    }),
            )
            .child(Scrollbar::vertical(&state.scroll_handle))
            .into_any_element()
    };

    div()
        .id("auto-group-modal-backdrop")
        .absolute()
        .inset_0()
        .bg(colors.background.opacity(0.68))
        .flex()
        .items_center()
        .justify_center()
        .p_6()
        .on_click(move |_, window, cx| on_close_backdrop(window, cx))
        .child(
            div()
                .id("auto-group-modal-card")
                .w(px(620.))
                .max_h(px(620.))
                .rounded_xl()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .shadow_xl()
                .overflow_hidden()
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .px_4()
                        .py_3p5()
                        .border_b_1()
                        .border_color(colors.border)
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_base()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(colors.foreground)
                                        .child("Auto-Group Series on Kindle"),
                                )
                                .child(MutedText::new(
                                    "Detects ungrouped series across DRM-free KFX books and patches series metadata in-place without losing reading progress.",
                                )),
                        )
                        .child(
                            Button::new("auto-group-modal-close")
                                .ghost()
                                .small()
                                .icon(I::X)
                                .tooltip("Close")
                                .on_click(move |_, window, cx| on_close_header(window, cx)),
                        ),
                )
                .child(body)
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .border_t_1()
                        .border_color(colors.border)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .truncate()
                                .child(if selected_books > 0 {
                                    format!(
                                        "{selected_groups} series · {selected_books} KFX {} will be patched in-place.",
                                        if selected_books == 1 { "book" } else { "books" },
                                    )
                                } else {
                                    "Select one or more series to group on your Kindle.".to_owned()
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Button::new("auto-group-modal-cancel")
                                        .outline()
                                        .small()
                                        .label("Cancel")
                                        .on_click(move |_, window, cx| on_close_cancel(window, cx)),
                                )
                                .child(
                                    Button::new("auto-group-modal-apply")
                                        .primary()
                                        .small()
                                        .icon(I::Check)
                                        .label(if selected_books > 0 {
                                            format!("Apply ({selected_books})")
                                        } else {
                                            "Apply".to_owned()
                                        })
                                        .disabled(!can_apply)
                                        .on_click(move |_, window, cx| on_apply(window, cx)),
                                ),
                        ),
                ),
        )
        .into_any_element()
}

// ============================================================================
// Part E: Graceful "Upgrade PDOC → EBOK" Preview & ASIN Matcher Modal
// ============================================================================

pub struct PdocUpgradeModalState {
    pub plan: crate::engine::pdoc_upgrade::PdocUpgradePlan,
    pub asin_inputs: Vec<Entity<InputState>>,
    pub scroll_handle: ScrollHandle,
}

pub struct PdocUpgradeModalCallbacks {
    pub on_close: ModalActionCallback,
    pub on_toggle_item: ModalIndexCallback,
    pub on_toggle_fill_metadata: ModalActionCallback,
    pub on_apply: ModalActionCallback,
}

pub fn render_pdoc_upgrade_modal(
    state: &PdocUpgradeModalState,
    callbacks: PdocUpgradeModalCallbacks,
    cx: &mut App,
) -> AnyElement {
    use crate::engine::pdoc_upgrade::PdocMatchConfidence;

    let colors = cx.theme().colors;
    let selected_count = state.plan.selected_count();
    let ready_count = state.plan.ready_count();
    let review_count = state.plan.review_count();
    let no_match_count = state.plan.no_match_count();
    let can_apply = selected_count > 0;

    let on_close_backdrop = callbacks.on_close.clone();
    let on_close_header = callbacks.on_close.clone();
    let on_close_cancel = callbacks.on_close;
    let on_toggle_fill = callbacks.on_toggle_fill_metadata;
    let on_apply = callbacks.on_apply;

    let mut skipped_parts: Vec<String> = Vec::new();
    if state.plan.skipped_already_ebok > 0 {
        skipped_parts.push(format!("{} already EBOK", state.plan.skipped_already_ebok));
    }
    if state.plan.skipped_non_kfx > 0 {
        skipped_parts.push(format!("{} non-KFX", state.plan.skipped_non_kfx));
    }
    if state.plan.skipped_drm > 0 {
        skipped_parts.push(format!("{} DRM", state.plan.skipped_drm));
    }
    let skipped_summary = if skipped_parts.is_empty() {
        String::new()
    } else {
        format!("Untouched: {}", skipped_parts.join(" · "))
    };

    let body: AnyElement = if state.plan.items.is_empty() {
        div()
            .p_5()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.foreground)
                    .child("No DRM-free PDOC KFX books to upgrade."),
            )
            .child(MutedText::new(if skipped_summary.is_empty() {
                "Every DRM-free KFX book in this selection already has a valid Kindle EBOK ASIN."
                    .to_owned()
            } else {
                skipped_summary.clone()
            }))
            .into_any_element()
    } else {
        div()
            .flex_1()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .child(
                div()
                    .id("pdoc-upgrade-modal-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&state.scroll_handle)
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(colors.success.opacity(0.14))
                                    .border_1()
                                    .border_color(colors.success.opacity(0.35))
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.success)
                                    .child(format!("{ready_count} ready")),
                            )
                            .when(review_count > 0, |row| {
                                row.child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(colors.warning.opacity(0.14))
                                        .border_1()
                                        .border_color(colors.warning.opacity(0.4))
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.warning)
                                        .child(format!("{review_count} needs review")),
                                )
                            })
                            .when(no_match_count > 0, |row| {
                                row.child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(colors.secondary)
                                        .border_1()
                                        .border_color(colors.border)
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(format!("{no_match_count} manual ASIN")),
                                )
                            })
                            .when(!skipped_summary.is_empty(), |row| {
                                row.child(
                                    div()
                                        .ml_auto()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(skipped_summary),
                                )
                            }),
                    )
                    .children(state.plan.items.iter().enumerate().map(|(ix, item)| {
                        let can_toggle = item.proposed_asin.is_some();
                        let on_toggle = callbacks.on_toggle_item.clone();
                        let search_title = item.title.clone();
                        let search_author = item.author.clone();

                        let (badge_bg, badge_border, badge_fg) = match item.confidence {
                            PdocMatchConfidence::Exact | PdocMatchConfidence::High => (
                                colors.success.opacity(0.14),
                                colors.success.opacity(0.35),
                                colors.success,
                            ),
                            PdocMatchConfidence::Manual => (
                                colors.secondary,
                                colors.ring.opacity(0.55),
                                colors.foreground,
                            ),
                            PdocMatchConfidence::NeedsReview => (
                                colors.warning.opacity(0.14),
                                colors.warning.opacity(0.4),
                                colors.warning,
                            ),
                            PdocMatchConfidence::NoMatch => {
                                (colors.secondary, colors.border, colors.muted_foreground)
                            }
                        };

                        let show_matched_line = !item.matched_title.trim().is_empty()
                            && item.source != "Embedded in KFX"
                            && item.source != "Manual";

                        let matched_summary = if show_matched_line {
                            let mut parts = vec![format!("Matched: {}", item.matched_title.trim())];
                            if !item.matched_author.trim().is_empty() {
                                parts.push(item.matched_author.trim().to_owned());
                            }
                            if !item.source.trim().is_empty() {
                                parts.push(item.source.trim().to_owned());
                            }
                            parts.join(" · ")
                        } else if !item.source.trim().is_empty()
                            && item.source != "Manual"
                            && item.proposed_asin.is_some()
                        {
                            format!("Source: {}", item.source.trim())
                        } else {
                            String::new()
                        };

                        div()
                            .id(SharedString::from(format!("pdoc-upgrade-row-{ix}")))
                            .w_full()
                            .rounded_lg()
                            .border_1()
                            .border_color(if item.enabled && can_toggle {
                                colors.ring.opacity(0.45)
                            } else {
                                colors.border
                            })
                            .bg(if item.enabled && can_toggle {
                                colors.secondary.opacity(0.55)
                            } else {
                                colors.background
                            })
                            .p_3()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_start()
                                    .gap_2p5()
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "pdoc-upgrade-chk-{ix}"
                                            )))
                                            .mt(px(1.))
                                            .flex_shrink_0()
                                            .when(can_toggle, |el| {
                                                el.cursor_pointer().on_click(
                                                    move |_, window, cx| on_toggle(ix, window, cx),
                                                )
                                            })
                                            .child(
                                                Icon::new(if item.enabled && can_toggle {
                                                    I::SquareCheck
                                                } else {
                                                    I::Square
                                                })
                                                .size_4()
                                                .text_color(if item.enabled && can_toggle {
                                                    colors.foreground
                                                } else if can_toggle {
                                                    colors.muted_foreground
                                                } else {
                                                    colors.muted_foreground.opacity(0.4)
                                                }),
                                            ),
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
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_2()
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .flex()
                                                            .items_center()
                                                            .gap_1p5()
                                                            .child(
                                                                div()
                                                                    .text_sm()
                                                                    .font_weight(
                                                                        FontWeight::SEMIBOLD,
                                                                    )
                                                                    .text_color(colors.foreground)
                                                                    .truncate()
                                                                    .child(item.title.clone()),
                                                            )
                                                            .when(!item.author.is_empty(), |el| {
                                                                el.child(
                                                                    div()
                                                                        .text_xs()
                                                                        .text_color(
                                                                            colors.muted_foreground,
                                                                        )
                                                                        .truncate()
                                                                        .child(format!(
                                                                            "· {}",
                                                                            item.author
                                                                        )),
                                                                )
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .flex()
                                                            .items_center()
                                                            .gap_1p5()
                                                            .when_some(
                                                                item.proposed_asin.clone(),
                                                                |el, asin| {
                                                                    el.child(
                                                                        div()
                                                                            .px_1p5()
                                                                            .py_0p5()
                                                                            .rounded_sm()
                                                                            .bg(colors.background)
                                                                            .border_1()
                                                                            .border_color(
                                                                                colors.border,
                                                                            )
                                                                            .text_xs()
                                                                            .font_weight(
                                                                                FontWeight::MEDIUM,
                                                                            )
                                                                            .text_color(
                                                                                colors.foreground,
                                                                            )
                                                                            .child(asin),
                                                                    )
                                                                },
                                                            )
                                                            .child(
                                                                div()
                                                                    .px_2()
                                                                    .py_0p5()
                                                                    .rounded_sm()
                                                                    .bg(badge_bg)
                                                                    .border_1()
                                                                    .border_color(badge_border)
                                                                    .text_xs()
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(badge_fg)
                                                                    .child(
                                                                        item.confidence
                                                                            .badge_label(),
                                                                    ),
                                                            ),
                                                    ),
                                            )
                                            .when(!matched_summary.is_empty(), |col| {
                                                col.child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(colors.foreground.opacity(0.85))
                                                        .truncate()
                                                        .child(matched_summary),
                                                )
                                            })
                                            .when(!item.reason.is_empty(), |col| {
                                                col.child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(colors.muted_foreground)
                                                        .child(item.reason.clone()),
                                                )
                                            }),
                                    ),
                            )
                            .when_some(item.warning.clone(), |card, warning| {
                                card.child(
                                    div()
                                        .ml_6()
                                        .px_2p5()
                                        .py_1p5()
                                        .rounded_md()
                                        .bg(colors.warning.opacity(0.1))
                                        .border_1()
                                        .border_color(colors.warning.opacity(0.4))
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            Icon::new(I::CircleAlert)
                                                .size_3p5()
                                                .flex_shrink_0()
                                                .text_color(colors.warning),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_xs()
                                                .text_color(colors.warning)
                                                .child(warning),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .ml_6()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .when_some(state.asin_inputs.get(ix), |row, input| {
                                        row.child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .child(Input::new(input).small().cleanable(true)),
                                        )
                                    })
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "pdoc-find-amazon-{ix}"
                                        )))
                                        .outline()
                                        .small()
                                        .icon(I::Search)
                                        .label("Find on Amazon")
                                        .tooltip("Search Kindle Store for this book's B… ASIN")
                                        .on_click(
                                            move |_, _, _| {
                                                let url =
                                                    crate::engine::metadata::amazon_search_url(
                                                        &search_title,
                                                        &search_author,
                                                        "",
                                                    );
                                                crate::platform::open_url(&url);
                                            },
                                        ),
                                    ),
                            )
                    })),
            )
            .child(Scrollbar::vertical(&state.scroll_handle))
            .into_any_element()
    };

    div()
        .id("pdoc-upgrade-modal-backdrop")
        .absolute()
        .inset_0()
        .bg(colors.background.opacity(0.68))
        .flex()
        .items_center()
        .justify_center()
        .p_6()
        .on_click(move |_, window, cx| on_close_backdrop(window, cx))
        .child(
            div()
                .id("pdoc-upgrade-modal-card")
                .w(px(700.))
                .max_h(px(660.))
                .rounded_xl()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .shadow_xl()
                .overflow_hidden()
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .px_4()
                        .py_3p5()
                        .border_b_1()
                        .border_color(colors.border)
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_base()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(colors.foreground)
                                        .child("Upgrade PDOC → EBOK"),
                                )
                                .child(MutedText::new(
                                    "Patches DRM-free KFX personal documents in-place with a verified Kindle B… ASIN and refreshes lockscreen cover thumbnails.",
                                )),
                        )
                        .child(
                            Button::new("pdoc-upgrade-modal-close")
                                .ghost()
                                .small()
                                .icon(I::X)
                                .tooltip("Close")
                                .on_click(move |_, window, cx| on_close_header(window, cx)),
                        ),
                )
                .child(body)
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .border_t_1()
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
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .id("pdoc-upgrade-fill-meta-toggle")
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .cursor_pointer()
                                        .on_click(move |_, window, cx| on_toggle_fill(window, cx))
                                        .child(
                                            Icon::new(if state.plan.fill_missing_metadata {
                                                I::SquareCheck
                                            } else {
                                                I::Square
                                            })
                                            .size_3p5()
                                            .text_color(if state.plan.fill_missing_metadata {
                                                colors.foreground
                                            } else {
                                                colors.muted_foreground
                                            }),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(colors.foreground)
                                                .child("Also fill missing author / publisher"),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .truncate()
                                        .child(if selected_count > 0 {
                                            format!(
                                                "{selected_count} PDOC {} will be upgraded to EBOK in-place.",
                                                if selected_count == 1 { "book" } else { "books" },
                                            )
                                        } else {
                                            "Select a matched book or paste a valid Kindle B… ASIN."
                                                .to_owned()
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Button::new("pdoc-upgrade-modal-cancel")
                                        .outline()
                                        .small()
                                        .label("Cancel")
                                        .on_click(move |_, window, cx| on_close_cancel(window, cx)),
                                )
                                .child(
                                    Button::new("pdoc-upgrade-modal-apply")
                                        .primary()
                                        .small()
                                        .icon(I::Sparkles)
                                        .label(if selected_count > 0 {
                                            format!("Upgrade to EBOK ({selected_count})")
                                        } else {
                                            "Upgrade to EBOK".to_owned()
                                        })
                                        .disabled(!can_apply)
                                        .on_click(move |_, window, cx| on_apply(window, cx)),
                                ),
                        ),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn make_book(id: &str, title: &str, kind: &str) -> Book {
        let mut book = Book::new(PathBuf::from(format!("/tmp/{id}.epub")));
        book.id = id.to_owned();
        book.title = title.to_owned();
        book.kind = kind.to_owned();
        book.status = Status::Ready;
        book.output = Some(PathBuf::from(format!("/tmp/{id}.kfx")));
        book.output_bytes = 4096;
        book
    }

    fn sample_candidate() -> MetadataCandidate {
        MetadataCandidate {
            source: "Open Library".to_owned(),
            title: "The Hobbit".to_owned(),
            author: "J. R. R. Tolkien".to_owned(),
            series: "Middle-earth".to_owned(),
            series_index: "1".to_owned(),
            description: "In a hole in the ground there lived a hobbit.".to_owned(),
            publisher: "George Allen & Unwin".to_owned(),
            pub_date: "1937".to_owned(),
            language: "en".to_owned(),
            tags: vec!["Fantasy".to_owned(), "Classic".to_owned()],
            isbn: "978-0-547-92822-7".to_owned(),
            asin: "b007978npg".to_owned(),
            sort_title: "Hobbit, The".to_owned(),
            author_sort: "Tolkien, J. R. R.".to_owned(),
            edition_note: "120 editions".to_owned(),
            cover_url: Some("https://covers.openlibrary.org/b/id/12345-L.jpg".to_owned()),
            score: 96,
        }
    }

    #[::core::prelude::v1::test]
    fn field_selection_defaults_to_all_true_and_toggles_cleanly() {
        let mut fields = MetadataFieldSelection::default();
        assert!(fields.any_selected());
        for key in [
            "title",
            "author",
            "series",
            "description",
            "publisher",
            "pub_date",
            "language",
            "tags",
            "isbn",
            "asin",
            "sorts",
            "cover",
        ] {
            assert!(fields.is_selected(key));
            fields.toggle(key);
            assert!(!fields.is_selected(key));
        }
        assert!(!fields.any_selected());
    }

    #[::core::prelude::v1::test]
    fn apply_candidate_respects_selected_fields_normalizes_ids_and_invalidates_output() {
        let mut book = make_book("b1", "Original Title", "book");
        let cand = sample_candidate();
        let fields = MetadataFieldSelection {
            title: false,
            author: true,
            series: true,
            description: true,
            publisher: false,
            pub_date: true,
            language: true,
            tags: true,
            isbn: true,
            asin: true,
            sorts: true,
            cover: true,
        };

        let cover_url = apply_candidate_to_book(&mut book, &cand, &fields);
        assert_eq!(
            cover_url.as_deref(),
            Some("https://covers.openlibrary.org/b/id/12345-L.jpg")
        );
        // Unchecked fields stayed untouched
        assert_eq!(book.title, "Original Title");
        assert_eq!(book.publisher, "");
        // Checked fields updated & normalized
        assert_eq!(book.author, "J. R. R. Tolkien");
        assert_eq!(book.series, "Middle-earth");
        assert_eq!(book.series_index, "1");
        assert_eq!(book.pub_date, "1937");
        assert_eq!(book.language, "en");
        assert_eq!(book.tags, ["Fantasy", "Classic"]);
        assert_eq!(book.isbn, "9780547928227");
        assert_eq!(book.asin, "B007978NPG");
        assert_eq!(book.sort_title, "Hobbit, The");
        assert_eq!(book.author_sort, "Tolkien, J. R. R.");
        // Stale output invalidated
        assert_eq!(book.status, Status::Queued);
        assert!(book.output.is_none());

        // When cover is unchecked, returns None
        let no_cover = MetadataFieldSelection {
            cover: false,
            ..MetadataFieldSelection::default()
        };
        assert_eq!(apply_candidate_to_book(&mut book, &cand, &no_cover), None);
    }

    #[::core::prelude::v1::test]
    fn build_diff_rows_detects_changes_and_truncates_long_descriptions() {
        let mut book = make_book("b1", "The Hobbit", "book");
        book.author = "Old Author".to_owned();
        let mut cand = sample_candidate();
        cand.description = "Long description ".repeat(20);

        let rows = build_diff_rows(&book, &cand);
        assert_eq!(rows.len(), 12);

        let title_row = rows.iter().find(|r| r.field_key == "title").unwrap();
        assert!(!title_row.changed);

        let author_row = rows.iter().find(|r| r.field_key == "author").unwrap();
        assert!(author_row.changed);
        assert_eq!(author_row.before, "Old Author");
        assert_eq!(author_row.after, "J. R. R. Tolkien");

        let desc_row = rows.iter().find(|r| r.field_key == "description").unwrap();
        assert!(desc_row.changed);
        assert!(desc_row.after.ends_with('…'));
        assert!(desc_row.after.chars().count() <= 121);

        let cover_row = rows.iter().find(|r| r.field_key == "cover").unwrap();
        assert!(cover_row.changed);
    }

    #[::core::prelude::v1::test]
    fn bulk_metadata_auto_numbers_in_queue_order_and_respects_book_vs_comic_fields() {
        let mut c1 = make_book("c1", "Akira 1", "comic");
        c1.direction = "ltr".to_owned();
        let mut b1 = make_book("b1", "Dune", "book");
        b1.typography_preset_id = None;
        let mut c2 = make_book("c2", "Akira 2", "comic");
        c2.direction = "ltr".to_owned();
        let mut completed = make_book("done", "Already Done", "comic");
        completed.status = Status::Complete;
        let mut untouched = make_book("other", "Untouched", "book");
        untouched.author = "Keep Me".to_owned();

        let mut queue = [c1, b1, c2, completed, untouched];
        // Pass target_ids out of queue order to verify numbering still follows queue order!
        let targets = [
            "c2".to_owned(),
            "b1".to_owned(),
            "c1".to_owned(),
            "done".to_owned(),
        ];

        let modified = apply_bulk_metadata_to_books(
            &mut queue,
            &targets,
            Some("Katsuhiro Otomo"),
            Some("Akira"),
            Some(5),
            Some("rtl"),
            Some(ComicPanelMode::GuidedView),
            Some(Some("preset-novel".to_owned())),
        );

        assert_eq!(modified, 3);

        // c1 is first in queue -> vol 5, comic fields applied, preset ignored
        assert_eq!(queue[0].author, "Katsuhiro Otomo");
        assert_eq!(queue[0].author_sort, "Otomo, Katsuhiro");
        assert_eq!(queue[0].series, "Akira");
        assert_eq!(queue[0].series_index, "5");
        assert_eq!(queue[0].direction, "rtl");
        assert_eq!(queue[0].panel_mode, Some(ComicPanelMode::GuidedView));
        assert_eq!(queue[0].typography_preset_id, None);
        assert_eq!(queue[0].status, Status::Queued);
        assert!(queue[0].output.is_none());

        // b1 is second in queue -> vol 6, preset applied, comic panel_mode ignored
        assert_eq!(queue[1].series_index, "6");
        assert_eq!(
            queue[1].typography_preset_id.as_deref(),
            Some("preset-novel")
        );
        assert_eq!(queue[1].panel_mode, None);
        assert_eq!(queue[1].status, Status::Queued);

        // c2 is third in queue -> vol 7
        assert_eq!(queue[2].series_index, "7");
        assert_eq!(queue[2].direction, "rtl");
        assert_eq!(queue[2].panel_mode, Some(ComicPanelMode::GuidedView));

        // Completed book skipped
        assert_eq!(queue[3].status, Status::Complete);
        assert_eq!(queue[3].series_index, "");

        // Non-targeted book untouched
        assert_eq!(queue[4].author, "Keep Me");
        assert_eq!(queue[4].status, Status::Ready);

        // Clearing series in bulk edit also clears stale series_index when auto-number is off
        let cleared = apply_bulk_metadata_to_books(
            &mut queue,
            &["c1".to_owned()],
            None,
            Some(""),
            None,
            None,
            None,
            None,
        );
        assert_eq!(cleared, 1);
        assert_eq!(queue[0].series, "");
        assert_eq!(queue[0].series_index, "");
    }
}
