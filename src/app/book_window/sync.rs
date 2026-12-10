use super::{
    BookDetailsSnapshot, BookDetailsWindow, BookMetadataEdit, has_extra_metadata, parse_tags,
};
use crate::{
    app::components::{BookLanguageItem, canonical_language_code},
    model::Book,
    settings::KindleModel,
};
use gpui_kit::{component::select::SearchableVec, *};

impl BookDetailsWindow {
    /// Synchronously extract and clear any unsaved metadata edit for `KindleThing::can_close`
    /// without re-entering the parent entity.
    pub fn take_pending_dirty_edit(&mut self, cx: &App) -> Option<(String, BookMetadataEdit)> {
        if !self.metadata_dirty {
            return None;
        }
        self.metadata_dirty = false;
        self.save_gen = self.save_gen.wrapping_add(1);
        let title = self.title_input.read(cx).value().to_string();
        let author = self.author_input.read(cx).value().to_string();
        let series = self.series_input.read(cx).value().to_string();
        let series_index = self.series_index_input.read(cx).value().to_string();
        let raw_isbn = self.isbn_input.read(cx).value().to_string();
        let isbn = crate::engine::metadata::normalize_isbn(&raw_isbn).unwrap_or(raw_isbn);
        let raw_asin = self.asin_input.read(cx).value().to_string();
        let asin = crate::engine::metadata::normalize_asin(&raw_asin).unwrap_or(raw_asin);
        let description = self.description_textarea.read(cx).value().to_string();
        let publisher = self.publisher_input.read(cx).value().to_string();
        let pub_date = self.pub_date_input.read(cx).value().to_string();
        let language = self
            .language_select
            .read(cx)
            .selected_value()
            .cloned()
            .unwrap_or_default();
        let tags = parse_tags(&self.tags_input.read(cx).value());
        let sort_title = self.sort_title_input.read(cx).value().to_string();
        let author_sort = self.author_sort_input.read(cx).value().to_string();
        Some((
            self.book_id.clone(),
            BookMetadataEdit {
                title,
                author,
                series,
                series_index,
                isbn,
                asin,
                description,
                publisher,
                pub_date,
                language,
                tags,
                sort_title,
                author_sort,
            },
        ))
    }

    fn preserve_dirty_fields(&self, target: &mut Book) {
        target.title = self.snapshot.book.title.clone();
        target.author = self.snapshot.book.author.clone();
        target.series = self.snapshot.book.series.clone();
        target.series_index = self.snapshot.book.series_index.clone();
        target.isbn = self.snapshot.book.isbn.clone();
        target.asin = self.snapshot.book.asin.clone();
        target.description = self.snapshot.book.description.clone();
        target.publisher = self.snapshot.book.publisher.clone();
        target.pub_date = self.snapshot.book.pub_date.clone();
        target.language = self.snapshot.book.language.clone();
        target.tags = self.snapshot.book.tags.clone();
        target.sort_title = self.snapshot.book.sort_title.clone();
        target.author_sort = self.snapshot.book.author_sort.clone();
    }

    pub fn load_book(
        &mut self,
        mut snapshot: BookDetailsSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let switching = self.book_id != snapshot.book.id;
        if switching {
            self.flush_on_close(window, cx);
            self.book_id = snapshot.book.id.clone();
            self.metadata_dirty = false;
            self.save_gen = self.save_gen.wrapping_add(1);
            self.more_meta_open = has_extra_metadata(&snapshot.book);
            self.overrides_open = !snapshot.book.overrides.is_empty();
            self.toc_open = !snapshot.toc_loaded || !snapshot.toc.is_empty();
            crate::app::window_vlist::scroll_handle_to_top(&self.scroll_handle);
        } else if self.metadata_dirty {
            self.preserve_dirty_fields(&mut snapshot.book);
        }
        let keep_inputs = !switching && self.metadata_dirty;
        self.snapshot = snapshot;
        let book = self.snapshot.book.clone();
        if !keep_inputs {
            self.sync_fields_from_book(&book, window, cx);
        } else {
            self.cover_view
                .update(cx, |v, cx| v.set_cover(book.cover.clone(), cx));
        }
        self.sync_window_title(&book.title, window, cx);
        cx.notify();
    }

    /// Lightweight progress-only update path (~33Hz during active conversion) that avoids
    /// cloning `Book`, `Settings`, and `Vec<TocEntry>` or churning input/select entities.
    pub fn sync_progress(
        &mut self,
        status: crate::model::Status,
        progress: f32,
        message: String,
        is_active: bool,
        any_active: bool,
        cx: &mut Context<Self>,
    ) {
        self.snapshot.book.status = status;
        self.snapshot.book.progress = progress;
        self.snapshot.book.message = message;
        self.snapshot.is_active = is_active;
        self.snapshot.any_active = any_active;
        cx.notify();
    }

    pub fn sync_from_parent(
        &mut self,
        snapshot: Option<BookDetailsSnapshot>,
        sync_inputs: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut snapshot) = snapshot else {
            self.metadata_dirty = false;
            self.clear_resources(cx);
            self.notify_parent_closed(cx);
            window.remove_window();
            return;
        };
        let was_toc_loaded = self.snapshot.toc_loaded;
        let had_extra_meta = has_extra_metadata(&self.snapshot.book);
        if !sync_inputs && self.metadata_dirty {
            self.preserve_dirty_fields(&mut snapshot.book);
        }
        self.snapshot = snapshot;
        let book = self.snapshot.book.clone();
        if !was_toc_loaded && self.snapshot.toc_loaded {
            self.toc_open = !self.snapshot.toc.is_empty();
        }
        self.cover_view
            .update(cx, |v, cx| v.set_cover(book.cover.clone(), cx));
        if sync_inputs {
            self.save_gen = self.save_gen.wrapping_add(1);
            self.metadata_dirty = false;
            self.sync_fields_from_book(&book, window, cx);
            if !had_extra_meta && has_extra_metadata(&book) {
                self.more_meta_open = true;
            }
        } else {
            self.sync_override_model_select(book.overrides.kindle_model, window, cx);
        }
        self.sync_window_title(&book.title, window, cx);
        cx.notify();
    }

    pub fn sync_lookup_fields(
        &mut self,
        snapshot: Option<BookDetailsSnapshot>,
        author: Option<String>,
        isbn: Option<String>,
        asin: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(snap) = snapshot {
            let cover = snap.book.cover.clone();
            self.snapshot = snap;
            self.cover_view.update(cx, |v, cx| v.set_cover(cover, cx));
        }
        self.syncing_inputs = true;
        if let Some(val) = author {
            self.author_input
                .update(cx, |input, cx| input.set_value(val, window, cx));
        }
        if let Some(val) = isbn {
            self.isbn_input
                .update(cx, |input, cx| input.set_value(val, window, cx));
        }
        if let Some(val) = asin {
            self.asin_input
                .update(cx, |input, cx| input.set_value(val, window, cx));
        }
        self.syncing_inputs = false;
        cx.notify();
    }

    pub(super) fn sync_override_model_select(
        &mut self,
        model: Option<KindleModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev_sync = self.syncing_inputs;
        self.syncing_inputs = true;
        self.override_model_select
            .update(cx, |sel, cx| sel.set_selected_value(&model, window, cx));
        self.syncing_inputs = prev_sync;
    }

    fn sync_fields_from_book(&mut self, book: &Book, window: &mut Window, cx: &mut Context<Self>) {
        self.syncing_inputs = true;
        self.title_input
            .update(cx, |i, cx| i.set_value(book.title.clone(), window, cx));
        self.author_input
            .update(cx, |i, cx| i.set_value(book.author.clone(), window, cx));
        self.series_input
            .update(cx, |i, cx| i.set_value(book.series.clone(), window, cx));
        self.series_index_input.update(cx, |i, cx| {
            i.set_value(book.series_index.clone(), window, cx)
        });
        self.isbn_input
            .update(cx, |i, cx| i.set_value(book.isbn.clone(), window, cx));
        self.asin_input
            .update(cx, |i, cx| i.set_value(book.asin.clone(), window, cx));
        self.description_textarea.update(cx, |e, cx| {
            e.set_value(book.description.clone(), window, cx)
        });
        self.publisher_input
            .update(cx, |i, cx| i.set_value(book.publisher.clone(), window, cx));
        self.pub_date_input
            .update(cx, |i, cx| i.set_value(book.pub_date.clone(), window, cx));
        let lang_items = BookLanguageItem::catalog_for(&book.language);
        let canonical_lang = canonical_language_code(&book.language);
        self.language_select.update(cx, |sel, cx| {
            sel.set_items(SearchableVec::new(lang_items), window, cx);
            if canonical_lang.is_empty() {
                sel.set_selected_index(None, window, cx);
            } else {
                sel.set_selected_value(&canonical_lang, window, cx);
            }
        });
        let ovr_model = book.overrides.kindle_model;
        self.override_model_select
            .update(cx, |sel, cx| sel.set_selected_value(&ovr_model, window, cx));
        self.tags_input
            .update(cx, |i, cx| i.set_value(book.tags.join(", "), window, cx));
        self.sort_title_input
            .update(cx, |i, cx| i.set_value(book.sort_title.clone(), window, cx));
        self.author_sort_input.update(cx, |i, cx| {
            i.set_value(book.author_sort.clone(), window, cx)
        });
        self.syncing_inputs = false;
        self.cover_view
            .update(cx, |v, cx| v.set_cover(book.cover.clone(), cx));
    }

    pub(in crate::app) fn flush_on_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.metadata_dirty {
            self.save_metadata(true, window, cx);
        }
    }
}
