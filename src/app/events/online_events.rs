use super::super::*;
use super::EventOutcome;

impl KindleThing {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_calibre_library_batch(
        &mut self,
        scan_id: u64,
        root: PathBuf,
        books: Vec<crate::engine::calibre::CalibreBookEntry>,
        total_candidates: usize,
        reset: bool,
        done: bool,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        if scan_id != self.calibre_scan_gen || self.calibre_root.as_ref() != Some(&root) {
            // Stale batch from an earlier library scan.
            return EventOutcome::SILENT;
        }
        if reset {
            self.calibre_books.clear();
            self.calibre_scroll.scroll_to_top();
        }
        self.calibre_total_candidates = total_candidates;
        self.calibre_books.extend(books);
        if done {
            let count = self.calibre_books.len();
            #[cfg(not(feature = "fake-ui"))]
            if count > 0 && self.settings.calibre_library_path.as_ref() != Some(&root) {
                self.settings.calibre_library_path = Some(root.clone());
                self.persist_settings();
            }
            if count == 0 {
                self.calibre_loading = false;
                self.notice =
                    Some("No convertible books were found in that Calibre folder.".into());
            } else if count > 200 {
                // Sort large Calibre libraries off the 120Hz GPUI main thread.
                self.calibre_loading = true;
                let mut to_sort = std::mem::take(&mut self.calibre_books);
                cx.spawn(async move |this, cx| {
                    let sorted = cx
                        .background_executor()
                        .spawn(async move {
                            crate::engine::calibre::sort_calibre_books(&mut to_sort);
                            to_sort
                        })
                        .await;
                    let _ = this.update(cx, |app, cx| {
                        if app.calibre_scan_gen == scan_id {
                            app.calibre_books = sorted;
                            app.calibre_loading = false;
                            app.invalidate_calibre_cache();
                            cx.notify();
                        }
                    });
                })
                .detach();
                return EventOutcome::default();
            } else {
                crate::engine::calibre::sort_calibre_books(&mut self.calibre_books);
                self.calibre_loading = false;
            }
        } else {
            self.calibre_loading = true;
        }
        self.invalidate_calibre_cache();
        EventOutcome::default()
    }

    pub(super) fn on_zlib_session_updated(
        &mut self,
        session: crate::engine::zlibrary::ZlibSession,
        notice: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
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
        EventOutcome::default()
    }

    pub(super) fn on_zlib_auth_error(&mut self, message: String) -> EventOutcome {
        self.zlib_auth_busy = false;
        self.zlib_auth_error = Some(message.clone());
        self.notice = Some(message);
        EventOutcome::default()
    }

    pub(super) fn on_zlib_domain_probes_ready(
        &mut self,
        probes: Vec<crate::engine::zlibrary::ZlibDomainProbe>,
    ) -> EventOutcome {
        self.zlib_probing_domains = false;
        self.zlib_domain_probes = probes;
        EventOutcome::default()
    }

    pub(super) fn on_online_search_ready(
        &mut self,
        results: crate::engine::downloads::UnifiedSearchResults,
    ) -> EventOutcome {
        if results.search_id == self.online_search.search_gen {
            self.online_search.loading = !results.done;
            self.online_search.results = Some(results);
            self.online_search.rebuild_search_rows();
            EventOutcome::default()
        } else {
            EventOutcome::SILENT
        }
    }

    pub(super) fn on_comic_series_details_ready(
        &mut self,
        request_id: u64,
        details: crate::engine::comics_online::ComicSeriesDetails,
    ) -> EventOutcome {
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
            EventOutcome::default()
        } else {
            EventOutcome::SILENT
        }
    }

    pub(super) fn on_comic_series_details_error(
        &mut self,
        request_id: u64,
        message: String,
    ) -> EventOutcome {
        if request_id == self.online_search.detail_gen
            && let Some(OnlineDetailView::ComicSeries { loading, error, .. }) =
                self.online_search.detail.as_mut()
        {
            *loading = false;
            *error = Some(message);
            EventOutcome::default()
        } else {
            EventOutcome::SILENT
        }
    }

    pub(super) fn on_book_series_details_ready(
        &mut self,
        request_id: u64,
        series: crate::engine::zlibrary::BookSeriesGroup,
    ) -> EventOutcome {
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
            EventOutcome::default()
        } else {
            EventOutcome::SILENT
        }
    }

    pub(super) fn on_book_series_details_error(
        &mut self,
        request_id: u64,
        message: String,
    ) -> EventOutcome {
        if request_id == self.online_search.detail_gen
            && let Some(OnlineDetailView::BookSeries { loading, error, .. }) =
                self.online_search.detail.as_mut()
        {
            *loading = false;
            *error = Some(message);
            EventOutcome::default()
        } else {
            EventOutcome::SILENT
        }
    }

    pub(super) fn on_download_queue_updated(
        &mut self,
        snapshot: crate::engine::downloads::DownloadQueueSnapshot,
    ) -> EventOutcome {
        let prev_pill = (
            self.online_search.downloads.active_count + self.online_search.downloads.queued_count,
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
        if self.online_search_view {
            self.online_search.rebuild_downloads_kinds();
        } else {
            self.online_search.downloads_index_dirty = true;
        }
        let notify = !(!self.online_search_view && (self.settings_view || prev_pill == next_pill));
        EventOutcome {
            notify,
            ..EventOutcome::default()
        }
    }

    pub(super) fn on_online_download_completed(
        &mut self,
        path: PathBuf,
        prefill: Option<crate::engine::downloads::DownloadedBookPrefill>,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        self.import_downloaded_book(path, prefill, cx);
        EventOutcome {
            dispatched: true,
            ..EventOutcome::default()
        }
    }

    pub(super) fn on_online_notice(&mut self, message: String) -> EventOutcome {
        self.notice = Some(message);
        EventOutcome::default()
    }
}
