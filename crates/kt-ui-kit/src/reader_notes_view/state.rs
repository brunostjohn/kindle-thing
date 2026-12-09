use gpui_kit::{component::input::InputState, *};
use kt_device::{
    clippings::BookClippings,
    vocab::{VocabEntry, filter_vocab_indices},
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HighlightRow {
    BookHeader {
        book_ix: usize,
        match_count: usize,
        is_first: bool,
    },
    Clipping {
        book_ix: usize,
        entry_ix: usize,
        is_first_in_book: bool,
        is_last_in_book: bool,
    },
}

pub struct ReaderNotesState {
    pub active_tab: ReaderNotesTab,
    pub vocab_filter: VocabFilter,
    pub loading: bool,
    pub loaded_once: bool,
    pub clippings: Rc<Vec<BookClippings>>,
    pub vocab: Rc<Vec<VocabEntry>>,
    pub total_clippings: usize,
    pub vocab_counts: (usize, usize, usize),
    pub filtered_highlight_rows: Rc<Vec<HighlightRow>>,
    pub filtered_vocab: Rc<Vec<usize>>,
    pub search_input: Entity<InputState>,
    pub highlights_list: ListState,
    pub vocab_list: ListState,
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
            clippings: Rc::new(Vec::new()),
            vocab: Rc::new(Vec::new()),
            total_clippings: 0,
            vocab_counts: (0, 0, 0),
            filtered_highlight_rows: Rc::new(Vec::new()),
            filtered_vocab: Rc::new(Vec::new()),
            search_input,
            highlights_list: ListState::new(0, ListAlignment::Top, px(240.)),
            vocab_list: ListState::new(0, ListAlignment::Top, px(240.)),
        }
    }

    pub fn set_data(&mut self, clippings: Vec<BookClippings>, vocab: Vec<VocabEntry>, query: &str) {
        self.total_clippings = total_clippings_count(&clippings);
        self.vocab_counts = vocab_status_counts(&vocab);
        self.clippings = Rc::new(clippings);
        self.vocab = Rc::new(vocab);
        self.rebuild_filtered(query);
    }

    pub fn clear_data(&mut self) {
        self.loading = false;
        self.loaded_once = false;
        self.clippings = Rc::new(Vec::new());
        self.vocab = Rc::new(Vec::new());
        self.total_clippings = 0;
        self.vocab_counts = (0, 0, 0);
        self.filtered_highlight_rows = Rc::new(Vec::new());
        self.filtered_vocab = Rc::new(Vec::new());
        self.highlights_list.reset(0);
        self.vocab_list.reset(0);
    }

    pub fn rebuild_filtered(&mut self, query: &str) {
        let rows = build_filtered_highlight_rows(&self.clippings, query);
        self.highlights_list.reset(rows.len());
        self.filtered_highlight_rows = Rc::new(rows);
        self.rebuild_vocab_filter(query);
    }

    pub fn rebuild_vocab_filter(&mut self, query: &str) {
        let indices = filtered_vocab_indices(&self.vocab, query, self.vocab_filter);
        self.vocab_list.reset(indices.len());
        self.filtered_vocab = Rc::new(indices);
    }

    pub fn active_list(&self) -> &ListState {
        match self.active_tab {
            ReaderNotesTab::Highlights => &self.highlights_list,
            ReaderNotesTab::Vocabulary => &self.vocab_list,
        }
    }

    pub fn scroll_to_top(&self) {
        self.active_list().scroll_to(ListOffset {
            item_ix: 0,
            offset_in_item: px(0.),
        });
    }

    pub fn scroll_to_bottom(&self) {
        self.active_list().scroll_to_end();
    }

    pub fn scroll_by(&self, delta: Pixels) {
        self.active_list().scroll_by(delta);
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

/// Flatten filtered highlights into virtualized row descriptors without cloning any strings.
pub fn build_filtered_highlight_rows(books: &[BookClippings], query: &str) -> Vec<HighlightRow> {
    let tokens: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut rows = Vec::new();
    let mut remaining: Vec<&str> = Vec::with_capacity(tokens.len());
    let mut matching_entries: Vec<usize> = Vec::new();
    let mut first_book = true;

    for (book_ix, book) in books.iter().enumerate() {
        if tokens.is_empty() {
            if book.entries.is_empty() {
                continue;
            }
            let count = book.entries.len();
            rows.push(HighlightRow::BookHeader {
                book_ix,
                match_count: count,
                is_first: first_book,
            });
            first_book = false;
            for entry_ix in 0..count {
                rows.push(HighlightRow::Clipping {
                    book_ix,
                    entry_ix,
                    is_first_in_book: entry_ix == 0,
                    is_last_in_book: entry_ix + 1 == count,
                });
            }
            continue;
        }

        remaining.clear();
        for tok in &tokens {
            let t = tok.as_str();
            if !kt_core::text::contains_ci(&book.title, t)
                && !kt_core::text::contains_ci(&book.author, t)
            {
                remaining.push(t);
            }
        }
        matching_entries.clear();
        if remaining.is_empty() {
            matching_entries.extend(0..book.entries.len());
        } else {
            for (entry_ix, entry) in book.entries.iter().enumerate() {
                if remaining.iter().all(|&tok| {
                    kt_core::text::contains_ci(&entry.body, tok)
                        || kt_core::text::contains_ci(&entry.book_title, tok)
                        || kt_core::text::contains_ci(&entry.author, tok)
                }) {
                    matching_entries.push(entry_ix);
                }
            }
        }
        if matching_entries.is_empty() {
            continue;
        }
        let count = matching_entries.len();
        rows.push(HighlightRow::BookHeader {
            book_ix,
            match_count: count,
            is_first: first_book,
        });
        first_book = false;
        for (pos, &entry_ix) in matching_entries.iter().enumerate() {
            rows.push(HighlightRow::Clipping {
                book_ix,
                entry_ix,
                is_first_in_book: pos == 0,
                is_last_in_book: pos + 1 == count,
            });
        }
    }
    rows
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
