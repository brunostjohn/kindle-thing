mod device_events;
mod inspect_events;
mod job_events;
mod lifecycle_events;
mod online_events;
mod preview_events;

use super::*;
use crate::engine::Event;

#[derive(Clone, Copy)]
pub(super) struct EventOutcome {
    pub(super) persist: bool,
    pub(super) dispatched: bool,
    pub(super) notify: bool,
    pub(super) invalidate_books: bool,
}

impl Default for EventOutcome {
    fn default() -> Self {
        Self {
            persist: false,
            dispatched: false,
            notify: true,
            invalidate_books: false,
        }
    }
}

impl EventOutcome {
    pub(super) const SILENT: Self = Self {
        persist: false,
        dispatched: false,
        notify: false,
        invalidate_books: false,
    };
}

impl KindleThing {
    pub(super) fn handle_events_batch(
        &mut self,
        events: Vec<Event>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut any_persist = false;
        let mut any_notify = false;
        let mut any_invalidate_books = false;
        for event in events {
            let (persist, notify, invalidate_books) = self.handle_event_inner(event, window, cx);
            any_persist |= persist;
            any_notify |= notify;
            any_invalidate_books |= invalidate_books;
        }
        if any_invalidate_books {
            self.invalidate_book_caches();
        }
        if any_persist {
            self.schedule_persist(cx);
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
    ) -> (bool, bool, bool) {
        let out = match event {
            Event::Hello => self.on_hello(window, cx),
            Event::Device {
                detected,
                connected,
                name,
                serial,
                released,
                free_bytes,
                total_bytes,
                detected_model,
                supports_system_thumbnails,
            } => self.on_device_event(
                detected,
                connected,
                name,
                serial,
                released,
                free_bytes,
                total_bytes,
                detected_model,
                supports_system_thumbnails,
                window,
                cx,
            ),
            Event::Inspected {
                id,
                info,
                lookup_started,
            } => self.on_inspected(id, info, lookup_started, cx),
            Event::MetadataLookedUp {
                id,
                isbn,
                asin,
                author,
            } => self.on_metadata_looked_up(id, isbn, asin, author, cx),
            Event::Progress {
                id,
                stage,
                message,
                progress,
            } => self.on_progress(id, stage, message, progress, cx),
            Event::Converted {
                id,
                output,
                bytes,
                cover,
                volume_count,
                split_notice,
            } => self.on_converted(id, output, bytes, cover, volume_count, split_notice, cx),
            Event::Finished { id, copied } => self.on_finished(id, copied, cx),
            Event::Cancelled { id } => self.on_cancelled(id, cx),
            Event::CoverFetched { id, cover_path } => self.on_cover_fetched(id, cover_path, cx),
            Event::MetadataSearchResults {
                id,
                search_id,
                candidates,
            } => self.on_metadata_search_results(id, search_id, candidates),
            Event::CoverCandidatesReady {
                id,
                search_id,
                candidates,
            } => self.on_cover_candidates_ready(id, search_id, candidates),
            Event::SidecarWritten { id, path } => self.on_sidecar_written(id, path),
            Event::SplitFinished {
                id,
                output_paths,
                part_page_counts,
            } => self.on_split_finished(id, output_paths, part_page_counts, window, cx),
            Event::BookTocReady { id, toc, excerpt } => {
                self.on_book_toc_ready(id, toc, excerpt, cx)
            }
            Event::ReaderNotesLoaded { clippings, vocab } => {
                self.on_reader_notes_loaded(clippings, vocab, cx)
            }
            Event::VocabExported { count, dest_dir } => self.on_vocab_exported(count, dest_dir),
            Event::SdrBackupFinished {
                summary,
                all_backups,
            } => self.on_sdr_backup_finished(summary, all_backups),
            Event::SdrBackupsListed { backups } => self.on_sdr_backups_listed(backups),
            Event::ExportFinished { exported_path } => self.on_export_finished(exported_path),
            Event::StagedSourceReady { path, notice } => {
                self.on_staged_source_ready(path, notice, window, cx)
            }
            Event::TaskProgress { message, progress } => self.on_task_progress(message, progress),
            Event::ComicPreviewReady {
                book_id,
                request_id,
                page_index,
                total_pages,
                preview_jpeg,
                stitched_with_page,
            } => self.on_comic_preview_ready(
                book_id,
                request_id,
                page_index,
                total_pages,
                preview_jpeg,
                stitched_with_page,
                cx,
            ),
            Event::ComicPreviewError {
                book_id,
                request_id,
                message,
            } => self.on_comic_preview_error(book_id, request_id, message, cx),
            Event::BookPreviewReady {
                book_id,
                request_id,
                output,
            } => self.on_book_preview_ready(book_id, request_id, output, cx),
            Event::BookPreviewError {
                book_id,
                request_id,
                message,
            } => self.on_book_preview_error(book_id, request_id, message, cx),
            Event::DeviceBooksBatch {
                books,
                free_bytes,
                total_bytes,
                reset,
                done,
            } => self.on_device_books_batch(books, free_bytes, total_bytes, reset, done, cx),
            Event::DeviceActionDone { message } => self.on_device_action_done(message),
            Event::DeviceMetadataUpdated { report } => self.on_device_metadata_updated(report),
            Event::PdocToEbokPlanReady { request_id, plan } => {
                self.on_pdoc_to_ebok_plan_ready(request_id, plan, window, cx)
            }
            Event::DeviceBookCoverSwapped {
                documents_path,
                cover_jpeg,
                meta,
            } => self.on_device_book_cover_swapped(documents_path, cover_jpeg, meta, cx),
            Event::DeviceBooksPulledForReprocess { books, errors } => {
                self.on_device_books_pulled(books, errors, cx)
            }
            Event::ClippingsExported {
                count,
                book_count,
                dest_dir,
            } => self.on_clippings_exported(count, book_count, dest_dir),
            Event::CalibreLibraryBatch {
                scan_id,
                root,
                books,
                total_candidates,
                reset,
                done,
            } => self.on_calibre_library_batch(
                scan_id,
                root,
                books,
                total_candidates,
                reset,
                done,
                cx,
            ),
            Event::ZlibSessionUpdated { session, notice } => {
                self.on_zlib_session_updated(session, notice, window, cx)
            }
            Event::ZlibAuthError { message } => self.on_zlib_auth_error(message),
            Event::ZlibDomainProbesReady { probes } => self.on_zlib_domain_probes_ready(probes),
            Event::OnlineSearchReady { results } => self.on_online_search_ready(results),
            Event::ComicSeriesDetailsReady {
                request_id,
                details,
            } => self.on_comic_series_details_ready(request_id, details),
            Event::ComicSeriesDetailsError {
                request_id,
                message,
            } => self.on_comic_series_details_error(request_id, message),
            Event::BookSeriesDetailsReady { request_id, series } => {
                self.on_book_series_details_ready(request_id, series)
            }
            Event::BookSeriesDetailsError {
                request_id,
                message,
            } => self.on_book_series_details_error(request_id, message),
            Event::DownloadQueueUpdated { snapshot } => self.on_download_queue_updated(snapshot),
            Event::OnlineDownloadCompleted { path, prefill } => {
                self.on_online_download_completed(path, prefill, cx)
            }
            Event::OnlineNotice { message } => self.on_online_notice(message),
            Event::Error { id, scope, message } => self.on_error(id, scope, message, cx),
            Event::Closed => self.on_closed(cx),
        };

        (
            out.persist && !out.dispatched,
            !out.dispatched && out.notify,
            out.invalidate_books,
        )
    }
}
