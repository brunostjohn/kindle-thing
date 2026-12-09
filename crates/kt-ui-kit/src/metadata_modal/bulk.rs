use super::{
    BulkDirectionCallback, BulkPanelModeCallback, BulkPresetCallback, ModalActionCallback,
    ModalIndexCallback,
};
use gpui_kit::{component::input::InputState, *};
use kt_core::{
    model::{Book, Status},
    settings::ComicPanelMode,
};
use kt_metadata::compute_author_sort;
use std::collections::HashSet;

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
