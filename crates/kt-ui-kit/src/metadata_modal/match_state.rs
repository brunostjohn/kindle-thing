use super::{
    ModalActionCallback, ModalCoverApplyCallback, ModalFieldToggleCallback, ModalIndexCallback,
    ModalTabCallback, build_diff_rows, match_covers::cover_url_caption,
};
use gpui_kit::{component::input::InputState, *};
use kt_core::model::Book;
use kt_metadata::{CoverCandidate, MetadataCandidate};
use std::rc::Rc;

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
    pub candidates: Rc<Vec<MetadataCandidate>>,
    pub selected_candidate: usize,
    pub cached_diff_rows: Vec<MetadataDiffRow>,
    pub candidates_list: ListState,
    pub cover_candidates: Rc<Vec<CoverCandidate>>,
    pub cover_captions: Rc<Vec<String>>,
    pub covers_scroll: UniformListScrollHandle,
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
            candidates: Rc::new(Vec::new()),
            selected_candidate: 0,
            cached_diff_rows: Vec::new(),
            candidates_list: ListState::new(0, ListAlignment::Top, px(240.)),
            cover_candidates: Rc::new(Vec::new()),
            cover_captions: Rc::new(Vec::new()),
            covers_scroll: UniformListScrollHandle::new(),
            crop_cover_to_kindle: true,
            fields: MetadataFieldSelection::default(),
        }
    }

    pub fn set_candidates(&mut self, candidates: Vec<MetadataCandidate>) {
        self.candidates_list.reset(candidates.len());
        self.candidates = Rc::new(candidates);
        self.selected_candidate = 0;
        self.rebuild_diff_rows();
    }

    pub fn select_candidate(&mut self, idx: usize) {
        if self.candidates.is_empty() {
            self.selected_candidate = 0;
            self.cached_diff_rows.clear();
            return;
        }
        let clamped = idx.min(self.candidates.len() - 1);
        if self.selected_candidate != clamped || self.cached_diff_rows.is_empty() {
            self.selected_candidate = clamped;
            self.rebuild_diff_rows();
        }
        self.candidates_list.scroll_to_reveal_item(clamped);
    }

    pub fn set_cover_candidates(&mut self, candidates: Vec<CoverCandidate>) {
        let captions: Vec<String> = candidates
            .iter()
            .map(|c| cover_url_caption(&c.url))
            .collect();
        self.cover_candidates = Rc::new(candidates);
        self.cover_captions = Rc::new(captions);
        self.covers_scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn rebuild_diff_rows(&mut self) {
        if let Some(cand) = self.selected() {
            self.cached_diff_rows = build_diff_rows(&self.current_book, cand)
                .into_iter()
                .filter(|row| row.before != "—" || row.after != "—")
                .collect();
        } else {
            self.cached_diff_rows.clear();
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
