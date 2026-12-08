use super::*;
use crate::engine::{ErrorScope, Event, Stage};

impl KindleThing {
    pub(super) fn handle_events_batch(
        &mut self,
        events: Vec<Event>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut any_persist = false;
        let mut any_notify = false;
        for event in events {
            let (persist, notify) = self.handle_event_inner(event, window, cx);
            any_persist |= persist;
            any_notify |= notify;
        }
        if any_persist {
            self.persist();
        }
        if any_notify {
            cx.notify();
        }
    }

    fn handle_event_inner(
        &mut self,
        event: Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (bool, bool) {
        let mut should_persist = false;
        let mut dispatched = false;
        let mut should_notify = true;

        match event {
            Event::Hello => {
                self.engine_state = EngineState::Ready;
                self.send(Request::ZlibConfigure {
                    domain: self.settings.zlib_domain.clone(),
                    max_parallel_downloads: self.settings.max_parallel_downloads,
                });
                self.pump_inspects();
                self.refresh_sdr_backups(cx);
                if let Some(lib_root) = self.pending_calibre_scan.take() {
                    self.scan_calibre_library(lib_root, window, cx);
                }
                self.sync_book_window(false, cx);
                dispatched = true;
            }
            Event::Device {
                detected,
                connected,
                name,
                serial,
                released,
                free_bytes,
                total_bytes,
                detected_model,
            } => {
                let was_online = self.is_device_online();
                let model_changed = self.detected_kindle_model != detected_model;
                let incoming_serial = if detected { serial } else { None };
                let serial_changed =
                    incoming_serial.is_some() && self.device_serial != incoming_serial;
                self.device_detected = detected;
                self.connected = connected;
                self.device_name = name;
                self.device_serial = incoming_serial.clone();
                self.detected_kindle_model = detected_model;
                self.device_action = None;
                self.device_free_bytes = free_bytes;
                self.device_total_bytes = total_bytes;
                if !detected {
                    self.active_profile_name = None;
                } else if serial_changed && let Some(ref s) = incoming_serial {
                    if let Some(profile_name) = self.settings.apply_device_profile(s) {
                        self.active_profile_name = Some(profile_name.clone());
                        self.sync_kindle_model_select(window, cx);
                        self.persist_settings();
                        self.invalidate_ready_comics();
                        self.notice =
                            Some(format!("Switched to Kindle profile \"{profile_name}\"."));
                    } else {
                        self.active_profile_name = None;
                    }
                } else if self.active_profile_name.is_none()
                    && let Some(ref s) = incoming_serial
                    && let Some(prof) = self.settings.find_profile_by_serial(s)
                {
                    self.active_profile_name = Some(prof.display_name.clone());
                }
                if !connected {
                    let had_device_books = !self.device_books.is_empty();
                    self.clear_remote_covers(cx);
                    self.selected_device_paths.clear();
                    self.device_books.clear();
                    self.device_loading = false;
                    self.pdoc_upgrade_scanning = false;
                    self.close_pdoc_upgrade_modal();
                    self.invalidate_device_cache();
                    if had_device_books {
                        self.invalidate_book_caches();
                    }
                }
                if released {
                    self.device_ejected = detected;
                } else if connected || !detected {
                    self.device_ejected = false;
                }
                let is_online = self.is_device_online();
                if is_online && !was_online && self.active.is_none() {
                    if self.device_view && !self.device_loading {
                        self.refresh_device_manager(cx);
                        self.refresh_sdr_backups(cx);
                        dispatched = self.engine_ready();
                    } else if self.reader_notes_view
                        && !self.reader_notes.loading
                        && !self.reader_notes.loaded_once
                    {
                        self.refresh_reader_notes(cx);
                        dispatched = self.engine_ready();
                    }
                }
                self.sync_book_window(false, cx);
                if model_changed {
                    self.sync_preview_window(cx);
                }
            }
            Event::Inspected {
                id,
                info,
                lookup_started,
            } => {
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
                                book.sort_title =
                                    crate::engine::metadata::compute_sort_title(&book.title);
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
                        if book.series_index.trim().is_empty()
                            && !prefill.series_index.trim().is_empty()
                        {
                            book.series_index = prefill.series_index;
                        }
                        if book.isbn.trim().is_empty() && !prefill.isbn.trim().is_empty() {
                            book.isbn = prefill.isbn;
                            enriched_for_lookup = true;
                        }
                        if book.asin.trim().is_empty() && !prefill.asin.trim().is_empty() {
                            book.asin = prefill.asin;
                        }
                        if book.description.trim().is_empty()
                            && !prefill.description.trim().is_empty()
                        {
                            book.description = prefill.description;
                        }
                        if book.publisher.trim().is_empty() && !prefill.publisher.trim().is_empty()
                        {
                            book.publisher = prefill.publisher;
                        }
                        if book.pub_date.trim().is_empty() && !prefill.pub_date.trim().is_empty() {
                            book.pub_date = prefill.pub_date;
                        }
                        if book.language.trim().is_empty() && !prefill.language.trim().is_empty() {
                            book.language =
                                super::components::canonical_language_code(&prefill.language);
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
                    let expected_lookups =
                        u8::from(lookup_started) + u8::from(extra_lookup.is_some());
                    if expected_lookups > 0 {
                        self.pending_lookup_counts
                            .insert(id.clone(), expected_lookups);
                    } else {
                        self.pending_lookup_counts.remove(&id);
                    }
                    book.status = Status::Queued;
                    book.message = "Ready when you are".into();
                    should_persist = true;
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
            }
            Event::MetadataLookedUp {
                id,
                isbn,
                asin,
                author,
            } => {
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
                        should_persist = true;
                    }
                    if can_fill_book_meta
                        && book.asin.trim().is_empty()
                        && !book.asin_edited
                        && let Some(found_asin) = asin
                    {
                        book.asin = found_asin.clone();
                        updated_asin = Some(found_asin);
                        invalidate_output = true;
                        should_persist = true;
                    }
                    if can_fill_book_meta
                        && book.author.trim().is_empty()
                        && !book.author_edited
                        && let Some(found_author) = author
                    {
                        book.author = found_author.clone();
                        updated_author = Some(found_author);
                        invalidate_output = true;
                        should_persist = true;
                    }
                    if invalidate_output {
                        book.invalidate_output_on_edit();
                    }
                }
                if updated_author.is_some() || updated_isbn.is_some() || updated_asin.is_some() {
                    self.invalidate_book_caches();
                }
                self.sync_book_window_lookup(&id, updated_author, updated_isbn, updated_asin, cx);
            }
            Event::Progress {
                id,
                stage,
                message,
                progress,
            } => {
                let mut status_changed = false;
                let mut phase_changed = false;
                if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
                    let next_status = match stage {
                        Stage::Copying => Status::Copying,
                        Stage::Ready => Status::Ready,
                        Stage::Converting => Status::Converting,
                    };
                    if book.status != next_status {
                        book.status = next_status;
                        status_changed = true;
                    }
                    // Flush repaints immediately when entering a new conversion phase (e.g.
                    // preparing pages -> rendering popups -> streaming KFX) while still capping
                    // same-phase counter ticks to ~30 Hz so GPUI never gets saturated.
                    fn phase_prefix(s: &str) -> &str {
                        let end = s
                            .find(|c: char| c.is_ascii_digit() || c == '(')
                            .unwrap_or(s.len());
                        s[..end].trim_end_matches(|c: char| c.is_whitespace() || c == '·')
                    }
                    phase_changed = phase_prefix(&book.message) != phase_prefix(&message);
                    book.progress = progress;
                    book.message = message;
                }
                if status_changed {
                    self.invalidate_book_caches();
                }
                let now = std::time::Instant::now();
                let is_endpoint = progress <= 0.001 || progress >= 0.999;
                let elapsed_ok = self
                    .last_progress_notify
                    .is_none_or(|prev| now.duration_since(prev).as_millis() >= 30);
                if status_changed || phase_changed || is_endpoint || elapsed_ok {
                    self.last_progress_notify = Some(now);
                    self.sync_book_window_for(Some(&id), false, cx);
                } else {
                    should_notify = false;
                }
            }
            Event::Converted {
                id,
                output,
                bytes,
                cover,
            } => {
                if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
                    book.output = Some(output);
                    book.output_bytes = bytes;
                    if let Some(cover) = cover {
                        if let Some(prev) = book.cover.clone()
                            && prev != cover
                        {
                            self.cover_cache.invalidate(&prev, cx);
                        }
                        book.cover = Some(cover);
                    }
                    should_persist = true;
                }
                self.invalidate_book_caches();
                self.sync_book_window(false, cx);
            }
            Event::Finished { id, copied } => {
                if self.cancelling_id.as_deref() == Some(id.as_str()) {
                    self.cancelling_id = None;
                }
                if copied {
                    self.selected_queue_ids.remove(&id);
                }
                if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
                    book.status = if copied {
                        Status::Complete
                    } else {
                        Status::Ready
                    };
                    book.progress = 1.0;
                    book.message = if copied {
                        "Copied to Kindle"
                    } else {
                        "Converted and ready. Plug in your Kindle to copy."
                    }
                    .into();
                    should_persist = true;
                }
                self.invalidate_book_caches();
                if self.active.as_ref() == Some(&id) {
                    self.batch_completed = self.batch_completed.saturating_add(1);
                    self.active = None;
                    self.dispatch_next(cx);
                    dispatched = true;
                }
                self.sync_book_window(false, cx);
                self.sync_preview_window(cx);
                let is_online = self.is_device_online();
                if copied
                    && self.active.is_none()
                    && self.device_view
                    && is_online
                    && !self.device_loading
                {
                    self.refresh_device_manager(cx);
                }
            }
            Event::Cancelled { id } => {
                if self.splitting_id.as_deref() == Some(id.as_str()) {
                    self.splitting_id = None;
                    if self.cancelling_id.as_deref() == Some(id.as_str()) {
                        self.cancelling_id = None;
                    }
                    self.notice = Some("Cancelled volume split.".into());
                    self.sync_book_window(false, cx);
                } else if self.active.as_deref() == Some(id.as_str()) {
                    self.cancelling_id = None;
                    if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
                        book.status = if book.output.is_some() {
                            Status::Ready
                        } else {
                            Status::Queued
                        };
                        book.progress = 0.0;
                        book.message = "Cancelled.".into();
                        should_persist = true;
                    }
                    self.active = None;
                    self.running = false;
                    self.pending.clear();
                    self.batch_total = 0;
                    self.batch_completed = 0;
                    self.notice = Some("Cancelled active operation.".into());
                    self.invalidate_book_caches();
                    self.sync_book_window(false, cx);
                    self.sync_preview_window(cx);
                }
            }
            Event::CoverFetched { id, cover_path } => {
                let mut applied = false;
                if let Some(book) = self.books.iter_mut().find(|book| {
                    book.id == id
                        && book.editable()
                        && self.active.as_deref() != Some(book.id.as_str())
                }) {
                    if let Some(prev) = book.cover.clone() {
                        self.cover_cache.invalidate(&prev, cx);
                    }
                    self.cover_cache.invalidate(&cover_path, cx);
                    book.custom_cover = Some(cover_path.clone());
                    book.cover = Some(cover_path.clone());
                    book.invalidate_output_on_edit();
                    should_persist = true;
                    applied = true;
                }
                if !applied {
                    cx.background_executor()
                        .spawn(async move {
                            let _ = std::fs::remove_file(cover_path);
                        })
                        .detach();
                    return (false, false);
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
            }
            Event::MetadataSearchResults {
                id,
                search_id,
                candidates,
            } => {
                if search_id == self.meta_search_gen
                    && let Some(modal) = self.metadata_modal.as_mut()
                    && modal.book_id == id
                {
                    modal.loading_meta = false;
                    modal.candidates = candidates;
                    modal.selected_candidate = 0;
                    window_vlist::scroll_handle_to_top(&modal.candidates_scroll);
                }
            }
            Event::CoverCandidatesReady {
                id,
                search_id,
                candidates,
            } => {
                if search_id == self.cover_search_gen
                    && let Some(modal) = self.metadata_modal.as_mut()
                    && modal.book_id == id
                {
                    modal.loading_covers = false;
                    modal.cover_candidates = candidates;
                }
            }
            Event::SidecarWritten { id, path } => {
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
            }
            Event::SplitFinished {
                id,
                output_paths,
                part_page_counts,
            } => {
                if self.splitting_id.as_deref() == Some(id.as_str()) {
                    self.splitting_id = None;
                }
                if self.cancelling_id.as_deref() == Some(id.as_str()) {
                    self.cancelling_id = None;
                }
                let part_count = output_paths.len();
                let total_pages: usize = part_page_counts.iter().sum();
                let title = self
                    .books
                    .iter()
                    .find(|b| b.id == id)
                    .map(|b| b.title.trim())
                    .filter(|t| !t.is_empty())
                    .map(|t| format!(" \"{t}\""))
                    .unwrap_or_default();
                self.notice = Some(format!(
                    "Split{title} into {part_count} CBZ volume{} ({total_pages} pages total) and added to queue.",
                    if part_count == 1 { "" } else { "s" }
                ));
                self.sync_book_window(false, cx);
                if !output_paths.is_empty() {
                    self.import_paths(output_paths, window, cx);
                    dispatched = true;
                }
            }
            Event::BookTocReady { id, toc, excerpt } => {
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
            }
            Event::ReaderNotesLoaded { clippings, vocab } => {
                self.reader_notes.loading = false;
                self.reader_notes.loaded_once = true;
                self.reader_notes.clippings = clippings;
                self.reader_notes.vocab = vocab;
            }
            Event::VocabExported { count, dest_dir } => {
                self.notice = Some(format!(
                    "Exported {count} vocabulary {} (Anki TSV, CSV, Markdown, JSON) to {}",
                    if count == 1 { "word" } else { "words" },
                    dest_dir.display()
                ));
                crate::platform::open_folder(&dest_dir);
            }
            Event::SdrBackupFinished {
                summary,
                all_backups,
            } => {
                self.sdr_busy = false;
                self.sdr_backups = all_backups;
                self.notice = Some(format!(
                    "Backed up reading state for {} book{} ({} files, {}).",
                    summary.book_count,
                    if summary.book_count == 1 { "" } else { "s" },
                    summary.file_count,
                    crate::model::human_bytes(summary.total_bytes)
                ));
            }
            Event::SdrBackupsListed { backups } => {
                self.sdr_backups = backups;
            }
            Event::ExportFinished { exported_path } => {
                self.notice = Some(format!("Exported to {}", exported_path.display()));
                crate::platform::reveal_path(&exported_path);
            }
            Event::StagedSourceReady { path, notice } => {
                self.url_importing = false;
                self.url_bar_open = false;
                self.notice = Some(notice);
                self.import_paths(vec![path], window, cx);
                dispatched = true;
            }
            Event::TaskProgress { message, progress } => {
                let pct = (progress.clamp(0.0, 1.0) * 100.0).round() as u32;
                let formatted = if pct > 0 && pct < 100 {
                    format!("{message} ({pct}%)")
                } else {
                    message
                };
                self.notice = Some(formatted);
            }
            Event::ComicPreviewReady {
                book_id,
                request_id,
                page_index,
                total_pages,
                preview_jpeg,
                stitched_with_page,
            } => {
                if total_pages > 0
                    && let Some(book) = self.books.iter_mut().find(|b| b.id == book_id)
                    && book.pages == 0
                {
                    book.pages = total_pages;
                    should_persist = true;
                }
                if let Some((win_handle, ref view)) = self.preview_window {
                    let view = view.clone();
                    let updated = win_handle.update(cx, |_, _, cx| {
                        view.update(cx, |win, cx| {
                            win.apply_preview_ready(
                                &book_id,
                                request_id,
                                page_index,
                                total_pages,
                                preview_jpeg,
                                stitched_with_page,
                                cx,
                            );
                        });
                    });
                    if updated.is_err() {
                        self.preview_window = None;
                    }
                }
            }
            Event::ComicPreviewError {
                book_id,
                request_id,
                message,
            } => {
                if let Some((win_handle, ref view)) = self.preview_window {
                    let view = view.clone();
                    if win_handle
                        .update(cx, |_, _, cx| {
                            view.update(cx, |win, cx| {
                                win.apply_preview_error(&book_id, request_id, message, cx);
                            });
                        })
                        .is_err()
                    {
                        self.preview_window = None;
                    }
                }
            }
            Event::BookPreviewReady {
                book_id,
                request_id,
                output,
            } => {
                if let Some((win_handle, ref view)) = self.book_preview_window {
                    let view = view.clone();
                    if win_handle
                        .update(cx, |_, window, cx| {
                            view.update(cx, |win, cx| {
                                win.apply_preview_ready(&book_id, request_id, output, window, cx);
                            });
                        })
                        .is_err()
                    {
                        self.book_preview_window = None;
                    }
                }
            }
            Event::BookPreviewError {
                book_id,
                request_id,
                message,
            } => {
                if let Some((win_handle, ref view)) = self.book_preview_window {
                    let view = view.clone();
                    if win_handle
                        .update(cx, |_, _, cx| {
                            view.update(cx, |win, cx| {
                                win.apply_preview_error(&book_id, request_id, message, cx);
                            });
                        })
                        .is_err()
                    {
                        self.book_preview_window = None;
                    }
                }
            }
            Event::DeviceBooksBatch {
                mut books,
                free_bytes,
                total_bytes,
                reset,
                done,
            } => {
                if reset {
                    self.clear_remote_covers(cx);
                    self.selected_device_paths.clear();
                    self.device_books.clear();
                    self.device_scroll.scroll_to_top();
                }
                let raw_covers: Vec<(u64, Vec<u8>)> = books
                    .iter_mut()
                    .filter_map(|entry| entry.cover_jpeg.take().map(|bytes| (entry.handle, bytes)))
                    .collect();
                if !raw_covers.is_empty() {
                    self.decode_remote_covers_for_batch(&raw_covers, cx);
                }
                self.device_books.extend(books);
                self.device_free_bytes = free_bytes;
                self.device_total_bytes = total_bytes;
                self.device_loading = !done;
                self.invalidate_device_cache();
                if done {
                    self.invalidate_book_caches();
                }
            }
            Event::DeviceActionDone { message } => {
                self.device_loading = false;
                self.sdr_busy = false;
                self.notice = Some(message);
            }
            Event::DeviceMetadataUpdated { report } => {
                self.device_loading = false;
                let mut msg = if report.updated == 0 {
                    "No books were updated on your Kindle.".to_owned()
                } else if report.updated == 1 {
                    "Updated metadata on 1 book directly on your Kindle.".to_owned()
                } else {
                    format!(
                        "Updated metadata on {} books directly on your Kindle.",
                        report.updated
                    )
                };
                if report.skipped > 0 {
                    if let Some(first_err) = report.errors.first() {
                        msg.push_str(&format!(" Skipped {} ({first_err}).", report.skipped));
                    } else {
                        msg.push_str(&format!(" Skipped {}.", report.skipped));
                    }
                }
                self.notice = Some(msg);
            }
            Event::PdocToEbokPlanReady { request_id, plan } => {
                if request_id != self.pdoc_upgrade_req_gen {
                    should_notify = false;
                } else {
                    self.pdoc_upgrade_scanning = false;
                    if plan.items.is_empty() {
                        self.notice = Some("All DRM-free KFX books here are already EBOK.".into());
                    } else {
                        self.notice = None;
                        self.open_pdoc_upgrade_modal(plan, window, cx);
                    }
                }
            }
            Event::DeviceBookCoverSwapped {
                documents_path,
                cover_jpeg,
                meta,
            } => {
                self.device_loading = false;
                let mut matched_handle = None;
                let mut display_title = meta.title.clone();
                if let Some(entry) = self.device_books.iter_mut().find(|e| {
                    e.documents_path.eq_ignore_ascii_case(&documents_path)
                        || e.relative_path.eq_ignore_ascii_case(&documents_path)
                        || e.filename.eq_ignore_ascii_case(&documents_path)
                }) {
                    matched_handle = Some(entry.handle);
                    if display_title.trim().is_empty() {
                        display_title = entry.title.clone();
                    }
                    if !meta.asin.trim().is_empty() && entry.asin.is_none() {
                        entry.asin = Some(meta.asin);
                    }
                }
                if let Some(handle) = matched_handle {
                    if let Some(prev) = self.remote_cover_images.remove(&handle) {
                        cx.drop_image(prev, None);
                    }
                    self.decode_remote_covers_for_batch(&[(handle, cover_jpeg)], cx);
                }
                self.notice = Some(if display_title.trim().is_empty() {
                    "Updated cover & lockscreen thumbnail on your Kindle.".into()
                } else {
                    format!(
                        "Updated cover & lockscreen thumbnail for \"{}\" on your Kindle.",
                        display_title.trim()
                    )
                });
            }
            Event::DeviceBooksPulledForReprocess { books, errors } => {
                self.device_loading = false;
                let pulled_count = books.len();
                for pulled in books {
                    self.import_pulled_device_book(pulled, cx);
                }
                if pulled_count > 0 {
                    self.device_view = false;
                    self.completed_view = false;
                    self.settings_view = false;
                    self.calibre_view = false;
                    self.reader_notes_view = false;
                    self.online_search_view = false;
                    let mut msg = format!(
                        "Pulled {pulled_count} book{} from your Kindle for reprocessing. Copying back will replace the original in-place.",
                        if pulled_count == 1 { "" } else { "s" }
                    );
                    if let Some(first_err) = errors.first() {
                        msg.push_str(&format!(" ({})", first_err));
                    }
                    self.notice = Some(msg);
                } else if let Some(first_err) = errors.first() {
                    self.notice = Some(first_err.clone());
                } else {
                    self.notice = Some("No eligible books were pulled from your Kindle.".into());
                }
            }
            Event::ClippingsExported {
                count,
                book_count,
                dest_dir,
            } => {
                self.notice = Some(format!(
                    "Exported {count} highlights across {book_count} book{} to {}",
                    if book_count == 1 { "" } else { "s" },
                    dest_dir.display()
                ));
                crate::platform::open_folder(&dest_dir);
            }
            Event::CalibreLibraryBatch {
                scan_id,
                root,
                books,
                total_candidates,
                reset,
                done,
            } => {
                if scan_id != self.calibre_scan_gen || self.calibre_root.as_ref() != Some(&root) {
                    // Stale batch from an earlier library scan.
                    return (false, false);
                }
                if reset {
                    self.calibre_books.clear();
                    self.calibre_scroll.scroll_to_top();
                }
                self.calibre_total_candidates = total_candidates;
                self.calibre_books.extend(books);
                self.calibre_loading = !done;
                if done {
                    crate::engine::calibre::sort_calibre_books(&mut self.calibre_books);
                    let count = self.calibre_books.len();
                    #[cfg(not(feature = "fake-ui"))]
                    if count > 0 && self.settings.calibre_library_path.as_ref() != Some(&root) {
                        self.settings.calibre_library_path = Some(root.clone());
                        self.persist_settings();
                    }
                    if count == 0 {
                        self.notice =
                            Some("No convertible books were found in that Calibre folder.".into());
                    }
                }
                self.invalidate_calibre_cache();
            }
            Event::ZlibSessionUpdated { session, notice } => {
                self.zlib_auth_busy = false;
                self.zlib_auth_error = None;
                let email = session.email.clone();
                self.zlib_session = session;
                if !email.is_empty() && self.settings.zlib_email != email {
                    self.settings.zlib_email = email.clone();
                    self.persist_settings();
                    self.zlib_email_input
                        .update(cx, |input, cx| input.set_value(email, window, cx));
                }
                if let Some(msg) = notice {
                    self.notice = Some(msg);
                }
            }
            Event::ZlibAuthError { message } => {
                self.zlib_auth_busy = false;
                self.zlib_auth_error = Some(message.clone());
                self.notice = Some(message);
            }
            Event::ZlibDomainProbesReady { probes } => {
                self.zlib_probing_domains = false;
                self.zlib_domain_probes = probes;
            }
            Event::OnlineSearchReady { results } => {
                if results.search_id == self.online_search.search_gen {
                    self.online_search.loading = !results.done;
                    self.online_search.results = Some(results);
                    self.online_search.rebuild_search_rows();
                } else {
                    should_notify = false;
                }
            }
            Event::ComicSeriesDetailsReady {
                request_id,
                details,
            } => {
                if request_id == self.online_search.detail_gen
                    && let Some(OnlineDetailView::ComicSeries {
                        series,
                        loading,
                        details: slot,
                        error,
                        ..
                    }) = self.online_search.detail.as_mut()
                {
                    *loading = false;
                    *error = None;
                    *series = details.series.clone();
                    *slot = Some(details);
                    self.online_search.rebuild_detail_rows();
                } else {
                    should_notify = false;
                }
            }
            Event::ComicSeriesDetailsError {
                request_id,
                message,
            } => {
                if request_id == self.online_search.detail_gen
                    && let Some(OnlineDetailView::ComicSeries { loading, error, .. }) =
                        self.online_search.detail.as_mut()
                {
                    *loading = false;
                    *error = Some(message);
                } else {
                    should_notify = false;
                }
            }
            Event::BookSeriesDetailsReady { request_id, series } => {
                if request_id == self.online_search.detail_gen
                    && let Some(OnlineDetailView::BookSeries {
                        loading,
                        group,
                        error,
                        ..
                    }) = self.online_search.detail.as_mut()
                {
                    *loading = false;
                    *error = None;
                    *group = Some(series);
                    self.online_search.rebuild_detail_rows();
                } else {
                    should_notify = false;
                }
            }
            Event::BookSeriesDetailsError {
                request_id,
                message,
            } => {
                if request_id == self.online_search.detail_gen
                    && let Some(OnlineDetailView::BookSeries { loading, error, .. }) =
                        self.online_search.detail.as_mut()
                {
                    *loading = false;
                    *error = Some(message);
                } else {
                    should_notify = false;
                }
            }
            Event::DownloadQueueUpdated { snapshot } => {
                let prev_pill = (
                    self.online_search.downloads.active_count
                        + self.online_search.downloads.queued_count,
                    self.online_search.downloads.completed_count,
                    self.online_search.downloads.failed_count,
                    (self.online_search.downloads.aggregate_progress * 50.0).round() as u32,
                );
                let next_pill = (
                    snapshot.active_count + snapshot.queued_count,
                    snapshot.completed_count,
                    snapshot.failed_count,
                    (snapshot.aggregate_progress * 50.0).round() as u32,
                );
                self.online_search.downloads = snapshot;
                self.online_search.rebuild_downloads_kinds();
                if !self.online_search_view && (self.settings_view || prev_pill == next_pill) {
                    should_notify = false;
                }
            }
            Event::OnlineDownloadCompleted { path, prefill } => {
                self.import_downloaded_book(path, prefill, cx);
                dispatched = true;
            }
            Event::OnlineNotice { message } => {
                self.notice = Some(message);
            }
            Event::Error { id, scope, message } => {
                match scope {
                    ErrorScope::UrlImport => {
                        self.url_importing = false;
                    }
                    ErrorScope::Device => {
                        self.device_loading = false;
                        self.device_action = None;
                    }
                    ErrorScope::Calibre => {
                        self.calibre_loading = false;
                    }
                    ErrorScope::Sdr => {
                        self.sdr_busy = false;
                    }
                    ErrorScope::ReaderNotes => {
                        self.reader_notes.loading = false;
                    }
                    ErrorScope::Split => {
                        if id.is_none() || self.splitting_id == id {
                            self.splitting_id = None;
                        }
                        if self.cancelling_id.is_some() && self.cancelling_id == id {
                            self.cancelling_id = None;
                        }
                    }
                    ErrorScope::Metadata => {
                        if let Some(modal) = self.metadata_modal.as_mut()
                            && (id.is_none() || id.as_deref() == Some(modal.book_id.as_str()))
                        {
                            modal.loading_meta = false;
                        }
                    }
                    ErrorScope::Cover => {
                        if let Some(modal) = self.metadata_modal.as_mut()
                            && (id.is_none() || id.as_deref() == Some(modal.book_id.as_str()))
                        {
                            modal.loading_covers = false;
                        }
                        if let Some((win_handle, ref view)) = self.preview_window {
                            let view = view.clone();
                            let msg_clone = message.clone();
                            if win_handle
                                .update(cx, |_, _, cx| {
                                    view.update(cx, |win, cx| {
                                        win.notify_cover_error(msg_clone, cx)
                                    });
                                })
                                .is_err()
                            {
                                self.preview_window = None;
                            }
                        }
                    }
                    ErrorScope::Toc => {
                        if let Some(book_id) = id.as_deref() {
                            self.book_toc_loading.remove(book_id);
                            if self.pending_live_preview_book_id.as_deref() == Some(book_id) {
                                self.pending_live_preview_book_id = None;
                            }
                        } else {
                            self.book_toc_loading.clear();
                            self.pending_live_preview_book_id = None;
                        }
                    }
                    ErrorScope::Book => {
                        if self.cancelling_id.is_some() && self.cancelling_id == id {
                            self.cancelling_id = None;
                        }
                        if let Some(book_id) = id.as_deref() {
                            self.finish_inspect(book_id);
                            self.pending_lookup_counts.remove(book_id);
                            if let Some(src) = self
                                .books
                                .iter()
                                .find(|b| b.id == book_id)
                                .map(|b| b.source.clone())
                            {
                                self.pending_download_prefills.remove(&src);
                            }
                            if !self.books.iter().any(|b| b.id == book_id)
                                && uuid::Uuid::parse_str(book_id).is_ok()
                            {
                                let rm_dir = self.root.join("books").join(book_id);
                                cx.background_executor()
                                    .spawn(async move {
                                        let _ = std::fs::remove_dir_all(rm_dir);
                                    })
                                    .detach();
                            }
                        }
                    }
                    ErrorScope::Merge | ErrorScope::Sidecar | ErrorScope::General => {}
                }
                let is_active_book = scope == ErrorScope::Book && id.is_some() && self.active == id;
                let matched_book = if scope == ErrorScope::Book {
                    id.as_deref().and_then(|book_id| {
                        self.books.iter_mut().find(|book| {
                            book.id == book_id && (book.status.active() || is_active_book)
                        })
                    })
                } else {
                    None
                };
                if let Some(book) = matched_book {
                    book.status = Status::Failed;
                    book.progress = 0.0;
                    book.message = message;
                    should_persist = true;
                    self.invalidate_book_caches();
                } else {
                    self.notice = Some(message);
                }
                if is_active_book {
                    self.batch_completed = self.batch_completed.saturating_add(1);
                    self.active = None;
                    self.dispatch_next(cx);
                    dispatched = true;
                }
                self.sync_book_window(false, cx);
                self.sync_preview_window(cx);
            }
            Event::Closed => {
                self.engine_state = EngineState::Stopped;
                self.device_detected = false;
                self.connected = false;
                self.device_ejected = false;
                self.device_action = None;
                self.detected_kindle_model = None;
                self.device_loading = false;
                self.calibre_loading = false;
                self.url_importing = false;
                self.sdr_busy = false;
                self.reader_notes.loading = false;
                self.online_search.loading = false;
                self.zlib_auth_busy = false;
                self.zlib_probing_domains = false;
                self.cancelling_id = None;
                self.splitting_id = None;
                self.pending_calibre_scan = None;
                self.book_toc_loading.clear();
                self.pending_live_preview_book_id = None;
                self.clear_remote_covers(cx);
                if let Some(modal) = self.metadata_modal.as_mut() {
                    modal.loading_meta = false;
                    modal.loading_covers = false;
                }
                if let Some((win_handle, ref view)) = self.preview_window {
                    let view = view.clone();
                    if win_handle
                        .update(cx, |_, _, cx| {
                            view.update(cx, |win, cx| win.set_loading_failed(cx));
                        })
                        .is_err()
                    {
                        self.preview_window = None;
                    }
                }
                if let Some((win_handle, ref view)) = self.book_preview_window {
                    let view = view.clone();
                    if win_handle
                        .update(cx, |_, _, cx| {
                            view.update(cx, |win, cx| win.set_loading_failed(cx));
                        })
                        .is_err()
                    {
                        self.book_preview_window = None;
                    }
                }
                self.running = false;
                self.pending.clear();
                self.pending_inspects.clear();
                self.in_flight_inspects.clear();
                self.pending_lookup_counts.clear();
                for book in &mut self.books {
                    book.lookup_pending = false;
                    book.manual_lookup = false;
                }
                if let Some(identity) = self.active.take()
                    && let Some(book) = self.books.iter_mut().find(|book| book.id == identity)
                {
                    book.status = Status::Failed;
                    book.progress = 0.0;
                    book.message = "The engine stopped. Reopen the app to retry.".into();
                    should_persist = true;
                }
                self.invalidate_book_caches();
                self.sync_book_window(false, cx);
                self.sync_preview_window(cx);
            }
        }

        (should_persist && !dispatched, !dispatched && should_notify)
    }
}
