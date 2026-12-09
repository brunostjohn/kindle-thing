use super::super::*;
use super::EventOutcome;

impl KindleThing {
    pub(super) fn on_inspected(
        &mut self,
        id: String,
        info: crate::model::InspectedSource,
        lookup_started: bool,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        let mut out = EventOutcome::default();
        let mut extra_lookup: Option<(String, String, String, String)> = None;
        if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
            book.pdf_detected_comic = info.pdf_detected_comic;
            if book_is_pdf(book) || info.pdf_detected_comic {
                if book.effective_pdf_mode(&self.settings) == PdfMode::Comic {
                    book.kind = "comic".into();
                    book.direction = if info.direction.is_empty() {
                        "ltr".into()
                    } else {
                        info.direction
                    };
                } else {
                    book.kind = "book".into();
                    book.direction = "ltr".into();
                }
            } else {
                book.kind = info.kind;
                book.direction = info.direction;
            }
            if !info.title.is_empty() {
                book.title = info.title;
            }
            book.author = info.author;
            book.series = info.series;
            book.series_index = info.series_index;
            book.isbn = info.isbn;
            book.asin = info.asin;
            book.description = info.description;
            book.publisher = info.publisher;
            book.pub_date = info.pub_date;
            book.language = info.language;
            book.tags = info.tags;
            book.sort_title = info.sort_title;
            book.author_sort = info.author_sort;
            book.lookup_pending = lookup_started;
            book.author_edited = false;
            book.series_edited = false;
            book.isbn_edited = false;
            book.asin_edited = false;
            book.isbn_pending_lookup = false;
            book.manual_lookup = false;
            book.pages = info.pages;
            book.source_bytes = info.source_bytes;
            let old_cover = book.cover.clone();
            book.cover = (!info.cover.is_empty()).then(|| PathBuf::from(info.cover));
            if let Some(prev) = old_cover
                && book.cover.as_ref() != Some(&prev)
            {
                self.cover_cache.invalidate(&prev, cx);
            }
            if book.custom_cover.is_none() && info.custom_cover.is_some() {
                book.custom_cover = info.custom_cover;
            }
            if let Some(prefill) = self.pending_download_prefills.remove(&book.source) {
                let mut enriched_for_lookup = false;
                if book.title.trim().is_empty() && !prefill.title.trim().is_empty() {
                    book.title = prefill.title;
                    if book.sort_title.trim().is_empty() {
                        book.sort_title = crate::engine::metadata::compute_sort_title(&book.title);
                    }
                    enriched_for_lookup = true;
                }
                if book.author.trim().is_empty() && !prefill.author.trim().is_empty() {
                    book.author = prefill.author;
                    if book.author_sort.trim().is_empty() {
                        book.author_sort =
                            crate::engine::metadata::compute_author_sort(&book.author);
                    }
                    enriched_for_lookup = true;
                }
                if book.series.trim().is_empty() && !prefill.series.trim().is_empty() {
                    book.series = prefill.series;
                }
                if book.series_index.trim().is_empty() && !prefill.series_index.trim().is_empty() {
                    book.series_index = prefill.series_index;
                }
                if book.isbn.trim().is_empty() && !prefill.isbn.trim().is_empty() {
                    book.isbn = prefill.isbn;
                    enriched_for_lookup = true;
                }
                if book.asin.trim().is_empty() && !prefill.asin.trim().is_empty() {
                    book.asin = prefill.asin;
                }
                if book.description.trim().is_empty() && !prefill.description.trim().is_empty() {
                    book.description = prefill.description;
                }
                if book.publisher.trim().is_empty() && !prefill.publisher.trim().is_empty() {
                    book.publisher = prefill.publisher;
                }
                if book.pub_date.trim().is_empty() && !prefill.pub_date.trim().is_empty() {
                    book.pub_date = prefill.pub_date;
                }
                if book.language.trim().is_empty() && !prefill.language.trim().is_empty() {
                    book.language =
                        super::super::components::canonical_language_code(&prefill.language);
                }
                if book.tags.is_empty() && !prefill.tags.is_empty() {
                    book.tags = prefill.tags;
                }
                if let Some(dir) = prefill
                    .direction
                    .as_deref()
                    .map(str::trim)
                    .filter(|d| *d == "rtl" || *d == "ltr")
                {
                    book.direction = dir.to_owned();
                }
                if book.cover.is_none()
                    && let Some(cov) = prefill.cover_path
                {
                    book.cover = Some(cov.clone());
                    if book.custom_cover.is_none() {
                        book.custom_cover = Some(cov);
                    }
                }
                let skip_lookup_for_pulled =
                    book.device_origin_path.is_some() && !book.asin.trim().is_empty();
                if !skip_lookup_for_pulled
                    && !book.title.trim().is_empty()
                    && (book.isbn.trim().is_empty() || book.asin.trim().is_empty())
                    && (!lookup_started || enriched_for_lookup)
                {
                    book.lookup_pending = true;
                    extra_lookup = Some((
                        book.title.clone(),
                        book.author.clone(),
                        book.isbn.clone(),
                        book.asin.clone(),
                    ));
                }
            }
            let expected_lookups = u8::from(lookup_started) + u8::from(extra_lookup.is_some());
            if expected_lookups > 0 {
                self.pending_lookup_counts
                    .insert(id.clone(), expected_lookups);
            } else {
                self.pending_lookup_counts.remove(&id);
            }
            book.status = Status::Queued;
            book.message = "Ready when you are".into();
            out.persist = true;
        } else if uuid::Uuid::parse_str(&id).is_ok() {
            // The book was removed while inspection was in flight; clean up any artifacts off-thread.
            let rm_dir = self.root.join("books").join(&id);
            cx.background_executor()
                .spawn(async move {
                    let _ = std::fs::remove_dir_all(rm_dir);
                })
                .detach();
        }
        if let Some((title, author, isbn, asin)) = extra_lookup {
            self.send(Request::LookupMetadata {
                id: id.clone(),
                title,
                author,
                isbn,
                asin,
            });
        }
        self.finish_inspect(&id);
        self.invalidate_book_caches();
        self.sync_book_window_for(Some(&id), true, cx);
        self.sync_preview_window(cx);
        out
    }

    pub(super) fn on_metadata_looked_up(
        &mut self,
        id: String,
        isbn: Option<String>,
        asin: Option<String>,
        author: Option<String>,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        let mut out = EventOutcome::default();
        let mut updated_author: Option<String> = None;
        let mut updated_isbn: Option<String> = None;
        let mut updated_asin: Option<String> = None;
        let remaining_lookups = match self.pending_lookup_counts.get_mut(&id) {
            Some(cnt) if *cnt > 1 => {
                *cnt -= 1;
                *cnt
            }
            _ => {
                self.pending_lookup_counts.remove(&id);
                0
            }
        };
        if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
            book.lookup_pending = remaining_lookups > 0;
            let manual = std::mem::take(&mut book.manual_lookup);
            let is_active = self.active.as_ref() == Some(&book.id);
            let can_fill_book_meta = !is_active
                && (matches!(
                    book.status,
                    Status::Inspecting | Status::Queued | Status::Failed
                ) || (manual && book.status == Status::Ready));
            let mut invalidate_output = false;

            if book.isbn.trim().is_empty()
                && !book.isbn_edited
                && book.status != Status::Complete
                && let Some(found_isbn) = isbn
            {
                book.isbn = found_isbn.clone();
                updated_isbn = Some(found_isbn);
                out.persist = true;
            }
            if can_fill_book_meta
                && book.asin.trim().is_empty()
                && !book.asin_edited
                && let Some(found_asin) = asin
            {
                book.asin = found_asin.clone();
                updated_asin = Some(found_asin);
                invalidate_output = true;
                out.persist = true;
            }
            if can_fill_book_meta
                && book.author.trim().is_empty()
                && !book.author_edited
                && let Some(found_author) = author
            {
                book.author = found_author.clone();
                updated_author = Some(found_author);
                invalidate_output = true;
                out.persist = true;
            }
            if invalidate_output {
                book.invalidate_output_on_edit();
            }
        }
        if updated_author.is_some() || updated_isbn.is_some() || updated_asin.is_some() {
            self.invalidate_book_caches();
        }
        self.sync_book_window_lookup(&id, updated_author, updated_isbn, updated_asin, cx);
        out
    }

    pub(super) fn on_cover_fetched(
        &mut self,
        id: String,
        cover_path: PathBuf,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        let mut applied = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            book.id == id && book.editable() && self.active.as_deref() != Some(book.id.as_str())
        }) {
            if let Some(prev) = book.cover.clone() {
                self.cover_cache.invalidate(&prev, cx);
            }
            self.cover_cache.invalidate(&cover_path, cx);
            book.custom_cover = Some(cover_path.clone());
            book.cover = Some(cover_path.clone());
            book.invalidate_output_on_edit();
            applied = true;
        }
        if !applied {
            cx.background_executor()
                .spawn(async move {
                    let _ = std::fs::remove_file(cover_path);
                })
                .detach();
            return EventOutcome::SILENT;
        }
        if let Some(modal) = self.metadata_modal.as_mut()
            && modal.book_id == id
        {
            modal.current_book.custom_cover = Some(cover_path.clone());
            modal.current_book.cover = Some(cover_path);
        }
        if let Some((win_handle, ref view)) = self.preview_window {
            let view = view.clone();
            let target_id = id.clone();
            if win_handle
                .update(cx, |_, _, cx| {
                    view.update(cx, |win, cx| win.notify_cover_updated(&target_id, cx));
                })
                .is_err()
            {
                self.preview_window = None;
            }
        }
        self.invalidate_book_caches();
        self.sync_book_window_for(Some(&id), false, cx);
        self.notice = Some("Book cover updated.".into());
        EventOutcome {
            persist: true,
            ..EventOutcome::default()
        }
    }

    pub(super) fn on_metadata_search_results(
        &mut self,
        id: String,
        search_id: u64,
        candidates: Vec<crate::engine::metadata::MetadataCandidate>,
    ) -> EventOutcome {
        if search_id == self.meta_search_gen
            && let Some(modal) = self.metadata_modal.as_mut()
            && modal.book_id == id
        {
            modal.loading_meta = false;
            modal.candidates = candidates;
            modal.selected_candidate = 0;
            window_vlist::scroll_handle_to_top(&modal.candidates_scroll);
        }
        EventOutcome::default()
    }

    pub(super) fn on_cover_candidates_ready(
        &mut self,
        id: String,
        search_id: u64,
        candidates: Vec<crate::engine::metadata::CoverCandidate>,
    ) -> EventOutcome {
        if search_id == self.cover_search_gen
            && let Some(modal) = self.metadata_modal.as_mut()
            && modal.book_id == id
        {
            modal.loading_covers = false;
            modal.cover_candidates = candidates;
        }
        EventOutcome::default()
    }

    pub(super) fn on_sidecar_written(&mut self, id: String, path: PathBuf) -> EventOutcome {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("sidecar");
        let title = self
            .books
            .iter()
            .find(|b| b.id == id)
            .map(|b| b.title.trim())
            .filter(|t| !t.is_empty())
            .map(|t| format!(" for \"{t}\""))
            .unwrap_or_default();
        self.notice = Some(format!("Saved metadata sidecar ({name}){title}."));
        EventOutcome::default()
    }

    pub(super) fn on_book_toc_ready(
        &mut self,
        id: String,
        toc: Vec<crate::engine::typography::TocEntry>,
        excerpt: Option<crate::engine::typography::LiveBookExcerpt>,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        self.book_toc_loading.remove(&id);
        self.book_toc_cache
            .insert(id.clone(), (toc, excerpt.clone()));
        self.sync_book_window_for(Some(&id), false, cx);
        if self.pending_live_preview_book_id.as_deref() == Some(id.as_str()) {
            self.pending_live_preview_book_id = None;
            if let Some((win_handle, view)) = self.preset_window.clone() {
                let updated = win_handle.update(cx, |_, _, cx| {
                    view.update(cx, |win, cx| {
                        win.set_book_excerpt(excerpt, cx);
                    });
                });
                if updated.is_err() {
                    self.preset_window = None;
                }
            }
        }
        EventOutcome::default()
    }
}
