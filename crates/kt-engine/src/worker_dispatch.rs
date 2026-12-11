//! Request routing inside the primary conversion/dispatch worker thread.

use crate::{
    books::inspect_source,
    cancel::CancelMap,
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
    usb_worker::UsbCommand,
    worker_tasks::{
        handle_export_book, handle_import_web_article, handle_merge_books, handle_run_conversion,
        handle_split_comic_volume,
    },
};
use anyhow::{Context, Result};
use async_channel::Sender;
use std::{
    path::Path,
    sync::{Arc, Mutex, atomic::Ordering, mpsc},
};
use uuid::Uuid;

pub(crate) struct WorkerDispatch<'a> {
    pub(crate) root: &'a Path,
    pub(crate) log_path: &'a Path,
    pub(crate) events: &'a Sender<Event>,
    pub(crate) lookup_tx: &'a Sender<MetadataLookupJob>,
    pub(crate) log_lock: &'a Arc<Mutex<()>>,
    pub(crate) cancel_flags: &'a CancelMap,
    pub(crate) preview: &'a Arc<PreviewMailbox>,
    pub(crate) usb_tx: &'a mpsc::SyncSender<UsbCommand>,
}

impl WorkerDispatch<'_> {
    fn send_usb(&self, cmd: UsbCommand) -> Result<()> {
        self.usb_tx
            .send(cmd)
            .map_err(|_| anyhow::anyhow!("The Kindle USB transfer worker is unavailable."))
    }

    pub(crate) fn handle(&self, request: Request) -> Result<()> {
        match request {
            Request::Shutdown => Ok(()),
            #[cfg(feature = "fake-ui")]
            Request::FakeSetPlugged(_) => Ok(()),
            Request::Cancel { id } => {
                let map = self
                    .cancel_flags
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(flag) = map.get(&id) {
                    flag.store(true, Ordering::Relaxed);
                }
                Ok(())
            }
            Request::UsbChanged => self.send_usb(UsbCommand::UsbChanged),
            Request::Connect => self.send_usb(UsbCommand::Connect),
            Request::Disconnect => self.send_usb(UsbCommand::Disconnect),
            Request::Inspect { id, source } => {
                Uuid::parse_str(&id).context("Invalid book identity.")?;
                let folder = self.root.join("books").join(&id);
                let info = inspect_source(&source, &folder)?;
                let should_lookup =
                    !info.title.trim().is_empty() && (info.isbn.is_empty() || info.asin.is_empty());
                let lookup_job = should_lookup.then(|| MetadataLookupJob {
                    id: id.clone(),
                    title: info.title.clone(),
                    author: info.author.clone(),
                    isbn: info.isbn.clone(),
                    asin: info.asin.clone(),
                    skip_auto_asin: info.kind == "comic",
                });
                emit(
                    self.events,
                    Event::Inspected {
                        id: id.clone(),
                        info,
                        lookup_started: lookup_job.is_some(),
                    },
                );
                if let Some(job) = lookup_job
                    && self.lookup_tx.send_blocking(job).is_err()
                {
                    emit(
                        self.events,
                        Event::MetadataLookedUp {
                            id,
                            isbn: None,
                            asin: None,
                            author: None,
                        },
                    );
                }
                Ok(())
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
                        self.events,
                        Event::MetadataLookedUp {
                            id,
                            isbn: None,
                            asin: None,
                            author: None,
                        },
                    );
                }
                Ok(())
            }
            Request::FetchOpenLibraryCover { id, isbn } => {
                spawn_fetch_open_library_cover(self.root, self.events, id, isbn);
                Ok(())
            }
            Request::SearchMetadata {
                id,
                search_id,
                query,
            } => {
                spawn_search_metadata(self.events, id, search_id, query);
                Ok(())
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
                    self.events,
                    id,
                    search_id,
                    title,
                    author,
                    isbn,
                    is_comic,
                );
                Ok(())
            }
            Request::ApplyCoverUrl {
                id,
                url,
                crop_to_kindle,
            } => {
                spawn_apply_cover_url(self.root, self.events, id, url, crop_to_kindle);
                Ok(())
            }
            Request::ApplyCoverBytes {
                id,
                bytes,
                crop_to_kindle,
            } => {
                spawn_apply_cover_bytes(self.root, self.events, id, bytes, crop_to_kindle);
                Ok(())
            }
            Request::SetComicPageAsCover {
                id,
                source,
                page_index,
                crop_to_kindle,
            } => {
                spawn_set_comic_page_as_cover(
                    self.root,
                    self.events,
                    id,
                    source,
                    page_index,
                    crop_to_kindle,
                );
                Ok(())
            }
            Request::WriteMetadataSidecar {
                id,
                source,
                is_comic,
                meta,
            } => {
                spawn_write_metadata_sidecar(self.events, id, source, is_comic, meta);
                Ok(())
            }
            Request::InspectBookToc { id, source } => {
                spawn_inspect_book_toc(self.events, id, source);
                Ok(())
            }
            Request::ExportVocab { entries, dest_dir } => {
                spawn_export_vocab(self.events, entries, dest_dir);
                Ok(())
            }
            Request::ExportClippingsData { books, dest_dir } => {
                spawn_export_clippings_data(self.events, books, dest_dir);
                Ok(())
            }
            Request::ListSdrBackups => {
                spawn_list_sdr_backups(self.root, self.events);
                Ok(())
            }
            Request::SplitComicVolume {
                id,
                source,
                dest_dir,
                base_name,
                mode,
                trim_leading,
                trim_trailing,
            } => handle_split_comic_volume(
                id,
                source,
                dest_dir,
                base_name,
                mode,
                trim_leading,
                trim_trailing,
                self.cancel_flags,
                self.events,
                self.log_lock,
                self.log_path,
            ),
            Request::LoadClippingsAndVocab => self.send_usb(UsbCommand::LoadClippingsAndVocab),
            Request::BackupDeviceSdrs => self.send_usb(UsbCommand::BackupDeviceSdrs),
            Request::RestoreDeviceSdrs { backup_dir } => {
                self.send_usb(UsbCommand::RestoreDeviceSdrs { backup_dir })
            }
            Request::ExportBook {
                id,
                output,
                dest_dir,
                title,
            } => handle_export_book(
                id,
                output,
                dest_dir,
                title,
                self.events,
                self.log_lock,
                self.log_path,
            ),
            Request::ImportWebArticle { url } => {
                handle_import_web_article(self.root, self.events, url);
                Ok(())
            }
            Request::MergeBooks {
                paths,
                title,
                author,
                series,
                volume,
                direction,
                is_comic,
            } => {
                handle_merge_books(
                    self.root,
                    self.events,
                    paths,
                    title,
                    author,
                    series,
                    volume,
                    direction,
                    is_comic,
                );
                Ok(())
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
                Ok(())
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
                Ok(())
            }
            Request::ListDeviceBooks => self.send_usb(UsbCommand::ListDeviceBooks),
            Request::DeleteDeviceBook { filename } => {
                self.send_usb(UsbCommand::DeleteDeviceBook { filename })
            }
            Request::DeleteDeviceBooks { filenames } => {
                self.send_usb(UsbCommand::DeleteDeviceBooks { filenames })
            }
            Request::CleanUpFinishedDeviceBooks { filenames } => {
                self.send_usb(UsbCommand::CleanUpFinishedDeviceBooks { filenames })
            }
            Request::UpdateDeviceBooksMetadata { options } => {
                self.send_usb(UsbCommand::UpdateDeviceBooksMetadata {
                    options: Box::new(options),
                })
            }
            Request::UpdateDeviceBooksMetadataBatch { patches } => {
                self.send_usb(UsbCommand::UpdateDeviceBooksMetadataBatch { patches })
            }
            Request::PreparePdocToEbokUpgrade {
                request_id,
                books,
                target_paths,
                local_hints,
                supports_system_thumbnails,
            } => {
                spawn_prepare_pdoc_to_ebok_upgrade(
                    self.events,
                    request_id,
                    books,
                    target_paths,
                    local_hints,
                    supports_system_thumbnails,
                    None,
                );
                Ok(())
            }
            Request::SwapDeviceBookCover {
                documents_path,
                cover_bytes,
            } => self.send_usb(UsbCommand::SwapDeviceBookCover {
                documents_path,
                cover_bytes,
            }),
            Request::PullDeviceBooksForReprocess { targets } => {
                self.send_usb(UsbCommand::PullDeviceBooksForReprocess { targets })
            }
            Request::InstallDeviceFonts { paths } => {
                self.send_usb(UsbCommand::InstallDeviceFonts { paths })
            }
            Request::ExtractDeviceClippings { dest_dir } => {
                self.send_usb(UsbCommand::ExtractDeviceClippings { dest_dir })
            }
            Request::ScanCalibreLibrary {
                scan_id,
                root: lib_root,
            } => {
                spawn_scan_calibre_library(self.events, scan_id, lib_root);
                Ok(())
            }
            Request::ZlibConfigure { .. }
            | Request::ZlibLogin { .. }
            | Request::ZlibLoginSessionKeys { .. }
            | Request::ZlibRefreshProfile
            | Request::ZlibLogout
            | Request::ZlibProbeDomains { .. }
            | Request::OnlineSearch { .. }
            | Request::LoadComicSeriesDetails { .. }
            | Request::LoadBookSeriesDetails { .. }
            | Request::DownloadBook { .. }
            | Request::DownloadBookSeries { .. }
            | Request::DownloadComicVolume { .. }
            | Request::DownloadComicSeries { .. }
            | Request::CancelOnlineDownload { .. }
            | Request::CancelAllOnlineDownloads
            | Request::RetryOnlineDownload { .. }
            | Request::ClearFinishedOnlineDownloads => Ok(()),
            Request::Run {
                job,
                copy,
                folder_layout,
            } => handle_run_conversion(
                self.root,
                job,
                copy,
                folder_layout,
                self.cancel_flags,
                self.events,
                self.usb_tx,
            ),
        }
    }
}
