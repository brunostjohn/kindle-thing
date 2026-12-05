use super::*;
use crate::engine::{Event, Stage};

impl KindleThing {
    pub(super) fn handle_event(
        &mut self,
        event: Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut should_persist = false;
        let mut dispatched = false;

        match event {
            Event::Hello => {
                self.engine_state = EngineState::Ready;
                self.pump_inspects();
                self.sync_book_window(false, cx);
            }
            Event::Device {
                detected,
                connected,
                name,
                released,
                free_bytes,
                total_bytes,
            } => {
                let was_online = self.connected || (self.device_detected && !self.device_ejected);
                self.device_detected = detected;
                self.connected = connected;
                self.device_name = name;
                self.device_action = None;
                self.device_free_bytes = free_bytes;
                self.device_total_bytes = total_bytes;
                if !connected {
                    self.device_books.clear();
                    self.device_loading = false;
                    self.invalidate_device_cache();
                }
                if released {
                    self.device_ejected = detected;
                } else if connected || !detected {
                    self.device_ejected = false;
                }
                let is_online = self.connected || (self.device_detected && !self.device_ejected);
                if is_online
                    && !was_online
                    && self.device_view
                    && !self.device_loading
                    && self.active.is_none()
                {
                    self.refresh_device_manager(cx);
                    dispatched = true;
                }
            }
            Event::Inspected {
                id,
                info,
                lookup_started,
            } => {
                if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
                    book.kind = info.kind;
                    if !info.title.is_empty() {
                        book.title = info.title;
                    }
                    book.author = info.author;
                    book.series = info.series;
                    book.series_index = info.series_index;
                    book.isbn = info.isbn;
                    book.asin = info.asin;
                    book.lookup_pending = lookup_started;
                    book.author_edited = false;
                    book.series_edited = false;
                    book.isbn_edited = false;
                    book.asin_edited = false;
                    book.isbn_pending_lookup = false;
                    book.manual_lookup = false;
                    book.direction = info.direction;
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
                    book.status = Status::Queued;
                    book.message = "Ready when you are".into();
                    should_persist = true;
                }
                self.finish_inspect(&id);
                self.invalidate_book_caches();
                self.sync_book_window(true, cx);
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
                if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
                    book.lookup_pending = false;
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
                    book.progress = progress;
                    book.message = message;
                }
                if status_changed {
                    self.invalidate_book_caches();
                }
                self.sync_book_window_for(Some(&id), false, cx);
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
                let is_online = self.connected || (self.device_detected && !self.device_ejected);
                if copied
                    && self.active.is_none()
                    && self.device_view
                    && is_online
                    && !self.device_loading
                {
                    self.refresh_device_manager(cx);
                }
            }
            Event::CoverFetched { id, cover_path } => {
                if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
                    if let Some(prev) = book.cover.clone() {
                        self.cover_cache.invalidate(&prev, cx);
                    }
                    self.cover_cache.invalidate(&cover_path, cx);
                    book.custom_cover = Some(cover_path.clone());
                    book.cover = Some(cover_path);
                    book.invalidate_output_on_edit();
                    should_persist = true;
                }
                self.invalidate_book_caches();
                self.sync_book_window(false, cx);
                self.notice = Some("Cover downloaded from Open Library.".into());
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
            Event::ComicPreviewReady {
                book_id,
                page_index,
                total_pages,
                preview_path,
            } => {
                if let Some((win_handle, ref view)) = self.preview_window {
                    let view = view.clone();
                    let updated = win_handle.update(cx, |_, _, cx| {
                        view.update(cx, |win, cx| {
                            win.apply_preview_ready(
                                &book_id,
                                page_index,
                                total_pages,
                                preview_path,
                                cx,
                            );
                        });
                    });
                    if updated.is_err() {
                        self.preview_window = None;
                    }
                }
            }
            Event::DeviceBooksBatch {
                books,
                free_bytes,
                total_bytes,
                reset,
                done,
            } => {
                if reset {
                    self.device_books.clear();
                    self.device_scroll.scroll_to_top();
                }
                self.device_books.extend(books);
                self.device_free_bytes = free_bytes;
                self.device_total_bytes = total_bytes;
                self.device_loading = !done;
                self.invalidate_device_cache();
            }
            Event::DeviceActionDone { message } => {
                self.device_loading = false;
                self.notice = Some(message);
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
                root,
                books,
                total_candidates,
                reset,
                done,
            } => {
                if self.calibre_root.as_ref() != Some(&root) {
                    // Stale batch from an earlier library scan.
                    return;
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
            Event::Error { id, message } => {
                self.url_importing = false;
                self.device_loading = false;
                self.calibre_loading = false;
                if let Some(ref book_id) = id {
                    self.finish_inspect(book_id);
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
                let matched_book = id
                    .as_deref()
                    .and_then(|book_id| self.books.iter_mut().find(|book| book.id == book_id));
                if let Some(book) = matched_book {
                    book.status = Status::Failed;
                    book.progress = 0.0;
                    book.message = message;
                    should_persist = true;
                    self.invalidate_book_caches();
                } else {
                    self.notice = Some(message);
                    self.device_action = None;
                }
                if id.is_some() && self.active == id {
                    self.batch_completed = self.batch_completed.saturating_add(1);
                    self.active = None;
                    self.dispatch_next(cx);
                    dispatched = true;
                }
                self.sync_book_window(false, cx);
            }
            Event::Closed => {
                self.engine_state = EngineState::Stopped;
                self.device_detected = false;
                self.connected = false;
                self.device_ejected = false;
                self.device_action = None;
                self.running = false;
                self.pending.clear();
                self.pending_inspects.clear();
                self.in_flight_inspects.clear();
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
            }
        }

        if should_persist && !dispatched {
            self.persist();
        }
        if !dispatched {
            cx.notify();
        }
    }
}
