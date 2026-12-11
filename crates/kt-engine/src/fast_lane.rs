//! Fast-lane request dispatcher routing independent background tasks off the conversion worker.

use crate::{
    cancel::CancelMap,
    downloads,
    event::{Event, emit},
    fast_lane_tasks::{
        spawn_apply_cover_bytes, spawn_apply_cover_url, spawn_export_clippings_data,
        spawn_export_vocab, spawn_fetch_cover_candidates, spawn_fetch_open_library_cover,
        spawn_inspect_book_toc, spawn_list_sdr_backups, spawn_prepare_pdoc_to_ebok_upgrade,
        spawn_scan_calibre_library, spawn_search_metadata, spawn_set_comic_page_as_cover,
        spawn_write_metadata_sidecar,
    },
    inspect_pool::MetadataLookupJob,
    preview_mailbox::{PreviewJob, PreviewMailbox},
    request::Request,
};
use anyhow::Result;
use async_channel::Sender;
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

pub(crate) struct FastLane {
    pub(crate) root: PathBuf,
    pub(crate) events: Sender<Event>,
    pub(crate) inspect_tx: Sender<(String, PathBuf)>,
    pub(crate) lookup_tx: Sender<MetadataLookupJob>,
    pub(crate) preview: Arc<PreviewMailbox>,
    pub(crate) online: Arc<downloads::OnlineManager>,
    pub(crate) pdoc_upgrade_cancel: Arc<Mutex<Option<Arc<AtomicBool>>>>,
}

impl FastLane {
    /// Route non-device, independent background requests straight to their concurrent pools
    /// so they never stall behind an active conversion or USB transfer. Returns `Ok(Some(req))`
    /// for requests that must be forwarded to the main conversion/USB worker thread.
    pub(crate) fn try_dispatch(
        &self,
        request: Request,
        cancel_flags: &CancelMap,
    ) -> Result<Option<Request>> {
        match request {
            Request::Cancel { id } => {
                // Only signal an already-registered in-flight or queued job. Never insert a
                // tombstone for a finished/missing job, which would poison a future retry.
                let map = cancel_flags
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(flag) = map.get(&id) {
                    flag.store(true, Ordering::Relaxed);
                }
                Ok(None)
            }
            Request::Inspect { id, source } => {
                self.inspect_tx
                    .send_blocking((id, source))
                    .map_err(|_| anyhow::anyhow!("The inspection pool is unavailable."))?;
                Ok(None)
            }
            Request::LookupMetadata {
                id,
                title,
                author,
                isbn,
                asin,
            } => {
                if self
                    .lookup_tx
                    .send_blocking(MetadataLookupJob {
                        id: id.clone(),
                        title,
                        author,
                        isbn,
                        asin,
                        skip_auto_asin: false,
                    })
                    .is_err()
                {
                    emit(
                        &self.events,
                        Event::MetadataLookedUp {
                            id,
                            isbn: None,
                            asin: None,
                            author: None,
                        },
                    );
                }
                Ok(None)
            }
            Request::PreviewComicPage {
                book_id,
                request_id,
                source,
                request,
            } => {
                self.preview.submit(PreviewJob::Comic {
                    book_id,
                    request_id,
                    source,
                    request,
                });
                Ok(None)
            }
            Request::PreviewBookPage {
                book_id,
                request_id,
                source,
                request,
            } => {
                self.preview.submit(PreviewJob::Book {
                    book_id,
                    request_id,
                    source,
                    request,
                });
                Ok(None)
            }
            Request::ScanCalibreLibrary { scan_id, root } => {
                spawn_scan_calibre_library(&self.events, scan_id, root);
                Ok(None)
            }
            Request::PreparePdocToEbokUpgrade {
                request_id,
                books,
                target_paths,
                local_hints,
                supports_system_thumbnails,
            } => {
                let cancel = Arc::new(AtomicBool::new(false));
                {
                    let mut guard = self
                        .pdoc_upgrade_cancel
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(prev) = guard.replace(Arc::clone(&cancel)) {
                        prev.store(true, Ordering::Relaxed);
                    }
                }
                spawn_prepare_pdoc_to_ebok_upgrade(
                    &self.events,
                    request_id,
                    books,
                    target_paths,
                    local_hints,
                    supports_system_thumbnails,
                    Some(cancel),
                );
                Ok(None)
            }
            Request::FetchOpenLibraryCover { id, isbn } => {
                spawn_fetch_open_library_cover(&self.root, &self.events, id, isbn);
                Ok(None)
            }
            Request::SearchMetadata {
                id,
                search_id,
                query,
            } => {
                spawn_search_metadata(&self.events, id, search_id, query);
                Ok(None)
            }
            Request::FetchCoverCandidates {
                id,
                search_id,
                title,
                author,
                isbn,
                is_comic,
            } => {
                spawn_fetch_cover_candidates(
                    &self.events,
                    id,
                    search_id,
                    title,
                    author,
                    isbn,
                    is_comic,
                );
                Ok(None)
            }
            Request::ApplyCoverUrl {
                id,
                url,
                crop_to_kindle,
            } => {
                spawn_apply_cover_url(&self.root, &self.events, id, url, crop_to_kindle);
                Ok(None)
            }
            Request::ApplyCoverBytes {
                id,
                bytes,
                crop_to_kindle,
            } => {
                spawn_apply_cover_bytes(&self.root, &self.events, id, bytes, crop_to_kindle);
                Ok(None)
            }
            Request::SetComicPageAsCover {
                id,
                source,
                page_index,
                crop_to_kindle,
            } => {
                spawn_set_comic_page_as_cover(
                    &self.root,
                    &self.events,
                    id,
                    source,
                    page_index,
                    crop_to_kindle,
                );
                Ok(None)
            }
            Request::WriteMetadataSidecar {
                id,
                source,
                is_comic,
                meta,
            } => {
                spawn_write_metadata_sidecar(&self.events, id, source, is_comic, meta);
                Ok(None)
            }
            Request::InspectBookToc { id, source } => {
                spawn_inspect_book_toc(&self.events, id, source);
                Ok(None)
            }
            Request::ExportVocab { entries, dest_dir } => {
                spawn_export_vocab(&self.events, entries, dest_dir);
                Ok(None)
            }
            Request::ExportClippingsData { books, dest_dir } => {
                spawn_export_clippings_data(&self.events, books, dest_dir);
                Ok(None)
            }
            Request::ListSdrBackups => {
                spawn_list_sdr_backups(&self.root, &self.events);
                Ok(None)
            }
            Request::ZlibConfigure {
                domain,
                max_parallel_downloads,
            } => {
                self.online.set_preferred_domain(domain);
                self.online.set_max_parallel(max_parallel_downloads);
                Ok(None)
            }
            Request::ZlibLogin {
                email,
                password,
                domain,
            } => {
                self.online.login_password(email, password, domain);
                Ok(None)
            }
            Request::ZlibLoginSessionKeys {
                user_id,
                user_key,
                domain,
            } => {
                self.online.login_session_keys(user_id, user_key, domain);
                Ok(None)
            }
            Request::ZlibRefreshProfile => {
                self.online.refresh_profile();
                Ok(None)
            }
            Request::ZlibLogout => {
                self.online.logout();
                Ok(None)
            }
            Request::ZlibProbeDomains { custom_domain } => {
                self.online.probe_domains(custom_domain);
                Ok(None)
            }
            Request::OnlineSearch { search_id, query } => {
                self.online.search_unified(search_id, query);
                Ok(None)
            }
            Request::LoadComicSeriesDetails { request_id, series } => {
                self.online.load_comic_details(request_id, series);
                Ok(None)
            }
            Request::LoadBookSeriesDetails {
                request_id,
                series_name,
                author,
                language,
                seed_books,
            } => {
                self.online.load_book_series_details(
                    request_id,
                    series_name,
                    author,
                    language,
                    seed_books,
                );
                Ok(None)
            }
            Request::DownloadBook { book } => {
                self.online.enqueue_book(book);
                Ok(None)
            }
            Request::DownloadBookSeries {
                series_name,
                author,
                language,
                seed_books,
            } => {
                self.online
                    .enqueue_book_series(series_name, author, language, seed_books);
                Ok(None)
            }
            Request::DownloadComicVolume { series, volume } => {
                self.online.enqueue_comic_volume(series, volume);
                Ok(None)
            }
            Request::DownloadComicSeries { series, volumes } => {
                self.online.enqueue_comic_series(series, volumes);
                Ok(None)
            }
            Request::CancelOnlineDownload { task_id } => {
                self.online.cancel_task(&task_id);
                Ok(None)
            }
            Request::CancelAllOnlineDownloads => {
                self.online.cancel_all();
                Ok(None)
            }
            Request::RetryOnlineDownload { task_id } => {
                self.online.retry_task(&task_id);
                Ok(None)
            }
            Request::ClearFinishedOnlineDownloads => {
                self.online.clear_finished();
                Ok(None)
            }
            other => Ok(Some(other)),
        }
    }

    pub(crate) fn shutdown(&self) {
        if let Some(cancel) = self
            .pdoc_upgrade_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            cancel.store(true, Ordering::Relaxed);
        }
        self.preview.close();
        self.online.shutdown();
    }
}
