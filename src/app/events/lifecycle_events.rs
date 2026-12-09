use super::super::*;
use super::EventOutcome;
use crate::engine::ErrorScope;

impl KindleThing {
    pub(super) fn on_hello(&mut self, window: &mut Window, cx: &mut Context<Self>) -> EventOutcome {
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
        EventOutcome {
            dispatched: true,
            ..EventOutcome::default()
        }
    }

    pub(super) fn on_error(
        &mut self,
        id: Option<String>,
        scope: ErrorScope,
        message: String,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        let mut out = EventOutcome::default();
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
                            view.update(cx, |win, cx| win.notify_cover_error(msg_clone, cx));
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
                self.books
                    .iter_mut()
                    .find(|book| book.id == book_id && (book.status.active() || is_active_book))
            })
        } else {
            None
        };
        if let Some(book) = matched_book {
            book.status = Status::Failed;
            book.progress = 0.0;
            book.message = message;
            out.persist = true;
            self.invalidate_book_caches();
        } else {
            self.notice = Some(message);
        }
        if is_active_book {
            self.batch_completed = self.batch_completed.saturating_add(1);
            self.active = None;
            self.active_progress = 0.0;
            self.dispatch_next(cx);
            out.dispatched = true;
        }
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        out
    }

    pub(super) fn on_closed(&mut self, cx: &mut Context<Self>) -> EventOutcome {
        let mut out = EventOutcome::default();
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
            out.persist = true;
        }
        self.invalidate_book_caches();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        out
    }
}
