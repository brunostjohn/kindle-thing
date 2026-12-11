//! Background fast-lane handlers for covers, metadata, TOC, Calibre scans, PDOC upgrades, and exports.

use crate::{
    books::apply_custom_cover_bytes,
    calibre, clippings, covers,
    device::RemoteBookEntry,
    event::{Event, emit},
    metadata, pdoc_upgrade, preview,
    request::ErrorScope,
    sdr_backup, typography, vocab,
};
use anyhow::{Result, bail};
use async_channel::Sender;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub(crate) fn safe_book_folder(root: &Path, id: &str) -> Result<PathBuf> {
    if id.is_empty()
        || id == "."
        || id == ".."
        || id.contains('/')
        || id.contains('\\')
        || id.contains('\0')
    {
        bail!("Invalid book identity.");
    }
    Ok(root.join("books").join(id))
}

pub(crate) fn spawn_fetch_open_library_cover(
    root: &Path,
    events: &Sender<Event>,
    id: String,
    isbn: String,
) {
    let events_bg = events.clone();
    let root_bg = root.to_path_buf();
    let _ = std::thread::Builder::new()
        .name("kindle-thing-cover".into())
        .spawn(move || {
            let folder = match safe_book_folder(&root_bg, &id) {
                Ok(folder) => folder,
                Err(err) => {
                    emit(
                        &events_bg,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Cover,
                            message: err.to_string(),
                        },
                    );
                    return;
                }
            };
            match covers::fetch_open_library_cover_jpeg(&isbn) {
                Some(bytes) => match apply_custom_cover_bytes(&folder, &bytes, false) {
                    Ok(cover_path) => emit(&events_bg, Event::CoverFetched { id, cover_path }),
                    Err(err) => emit(
                        &events_bg,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Cover,
                            message: err.to_string(),
                        },
                    ),
                },
                None => {
                    emit(
                        &events_bg,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Cover,
                            message: format!(
                                "No cover image was found on Open Library for ISBN {isbn}."
                            ),
                        },
                    );
                }
            }
        });
}

pub(crate) fn spawn_prepare_pdoc_to_ebok_upgrade(
    events: &Sender<Event>,
    request_id: u64,
    books: Vec<RemoteBookEntry>,
    target_paths: Option<Vec<String>>,
    local_hints: Vec<pdoc_upgrade::PdocLocalHint>,
    supports_system_thumbnails: Option<bool>,
    cancel: Option<Arc<AtomicBool>>,
) {
    let events_bg = events.clone();
    let _ = std::thread::Builder::new()
        .name("kindle-thing-pdoc-upgrade".into())
        .spawn(move || {
            let events_prog = events_bg.clone();
            let cancel_ref = cancel.as_deref();
            let plan = pdoc_upgrade::build_pdoc_upgrade_plan_with_options(
                &books,
                target_paths.as_deref(),
                &local_hints,
                Some(&kt_metadata::AsinLookupEndpoints::PROD),
                supports_system_thumbnails,
                cancel_ref,
                move |done, total, title| {
                    let progress = if total == 0 {
                        1.0
                    } else {
                        (done as f32 / total as f32).clamp(0.0, 1.0)
                    };
                    let msg = if title.trim().is_empty() {
                        format!("Matching PDOC books ({done}/{total})…")
                    } else {
                        format!("Matching PDOC ({done}/{total}): {title}")
                    };
                    emit(
                        &events_prog,
                        Event::TaskProgress {
                            message: msg,
                            progress,
                        },
                    );
                },
            );
            if cancel.as_deref().is_some_and(|c| c.load(Ordering::Relaxed)) {
                return;
            }
            emit(&events_bg, Event::PdocToEbokPlanReady { request_id, plan });
        });
}

pub(crate) fn spawn_scan_calibre_library(events: &Sender<Event>, scan_id: u64, lib_root: PathBuf) {
    let events_bg = events.clone();
    let _ = std::thread::Builder::new()
        .name("kindle-thing-calibre".into())
        .spawn(move || {
            let mut first_batch = true;
            let root_for_batches = lib_root.clone();
            let res = calibre::scan_calibre_library_batched(
                &lib_root,
                64,
                |batch, total_candidates, done| {
                    let reset = first_batch;
                    first_batch = false;
                    emit(
                        &events_bg,
                        Event::CalibreLibraryBatch {
                            scan_id,
                            root: root_for_batches.clone(),
                            books: batch,
                            total_candidates,
                            reset,
                            done,
                        },
                    );
                },
            );
            if let Err(err) = res {
                emit(
                    &events_bg,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::Calibre,
                        message: err.to_string(),
                    },
                );
            }
        });
}

pub(crate) fn spawn_search_metadata(
    events: &Sender<Event>,
    id: String,
    search_id: u64,
    query: metadata::MetadataSearchQuery,
) {
    let events_bg = events.clone();
    let _ = std::thread::Builder::new()
        .name("kindle-thing-meta-search".into())
        .spawn(move || {
            let candidates = metadata::search_metadata_candidates(&query);
            emit(
                &events_bg,
                Event::MetadataSearchResults {
                    id,
                    search_id,
                    candidates,
                },
            );
        });
}

pub(crate) fn spawn_fetch_cover_candidates(
    events: &Sender<Event>,
    id: String,
    search_id: u64,
    title: String,
    author: String,
    isbn: String,
    is_comic: bool,
) {
    let events_bg = events.clone();
    let _ = std::thread::Builder::new()
        .name("kindle-thing-cover-search".into())
        .spawn(move || {
            let candidates = metadata::fetch_cover_candidates(&title, &author, &isbn, is_comic);
            emit(
                &events_bg,
                Event::CoverCandidatesReady {
                    id,
                    search_id,
                    candidates,
                },
            );
        });
}

pub(crate) fn spawn_apply_cover_url(
    root: &Path,
    events: &Sender<Event>,
    id: String,
    url: String,
    crop_to_kindle: bool,
) {
    let events_bg = events.clone();
    let root_bg = root.to_path_buf();
    let _ = std::thread::Builder::new()
        .name("kindle-thing-apply-cover-url".into())
        .spawn(move || {
            let res = (|| -> Result<PathBuf> {
                let folder = safe_book_folder(&root_bg, &id)?;
                let raw_bytes = metadata::download_cover_image(&url)?;
                apply_custom_cover_bytes(&folder, &raw_bytes, crop_to_kindle)
            })();
            match res {
                Ok(cover_path) => emit(&events_bg, Event::CoverFetched { id, cover_path }),
                Err(err) => emit(
                    &events_bg,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::Cover,
                        message: err.to_string(),
                    },
                ),
            }
        });
}

pub(crate) fn spawn_apply_cover_bytes(
    root: &Path,
    events: &Sender<Event>,
    id: String,
    bytes: Vec<u8>,
    crop_to_kindle: bool,
) {
    let events_bg = events.clone();
    let root_bg = root.to_path_buf();
    let _ = std::thread::Builder::new()
        .name("kindle-thing-apply-cover-bytes".into())
        .spawn(move || {
            let res = (|| -> Result<PathBuf> {
                let folder = safe_book_folder(&root_bg, &id)?;
                apply_custom_cover_bytes(&folder, &bytes, crop_to_kindle)
            })();
            match res {
                Ok(cover_path) => emit(&events_bg, Event::CoverFetched { id, cover_path }),
                Err(err) => emit(
                    &events_bg,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::Cover,
                        message: err.to_string(),
                    },
                ),
            }
        });
}

pub(crate) fn spawn_set_comic_page_as_cover(
    root: &Path,
    events: &Sender<Event>,
    id: String,
    source: PathBuf,
    page_index: usize,
    crop_to_kindle: bool,
) {
    let events_bg = events.clone();
    let root_bg = root.to_path_buf();
    let _ = std::thread::Builder::new()
        .name("kindle-thing-page-cover".into())
        .spawn(move || {
            let res = (|| -> Result<PathBuf> {
                let folder = safe_book_folder(&root_bg, &id)?;
                let raw_bytes = preview::extract_comic_page_as_cover_jpeg(&source, page_index)?;
                apply_custom_cover_bytes(&folder, &raw_bytes, crop_to_kindle)
            })();
            match res {
                Ok(cover_path) => emit(&events_bg, Event::CoverFetched { id, cover_path }),
                Err(err) => emit(
                    &events_bg,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::Cover,
                        message: err.to_string(),
                    },
                ),
            }
        });
}

pub(crate) fn spawn_write_metadata_sidecar(
    events: &Sender<Event>,
    id: String,
    source: PathBuf,
    is_comic: bool,
    meta: metadata::SidecarMetadata,
) {
    let events_bg = events.clone();
    let _ = std::thread::Builder::new()
        .name("kindle-thing-sidecar".into())
        .spawn(
            move || match metadata::write_metadata_sidecar(&source, is_comic, &meta) {
                Ok(path) => {
                    emit(&events_bg, Event::SidecarWritten { id, path });
                }
                Err(err) => emit(
                    &events_bg,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::Sidecar,
                        message: err.to_string(),
                    },
                ),
            },
        );
}

pub(crate) fn spawn_inspect_book_toc(events: &Sender<Event>, id: String, source: PathBuf) {
    let events_bg = events.clone();
    let _ = std::thread::Builder::new()
        .name("kindle-thing-toc".into())
        .spawn(move || {
            let target = if source.is_dir() && calibre::is_calibre_book_folder(&source) {
                calibre::parse_calibre_book_folder(&source)
                    .map(|entry| entry.primary_file)
                    .unwrap_or(source)
            } else {
                source
            };
            let is_epub = target
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("epub"));
            if !is_epub {
                emit(
                    &events_bg,
                    Event::BookTocReady {
                        id,
                        toc: Vec::new(),
                        excerpt: None,
                    },
                );
                return;
            }
            match typography::inspect_epub_toc_and_excerpt(&target) {
                Ok((toc, excerpt)) => {
                    emit(&events_bg, Event::BookTocReady { id, toc, excerpt });
                }
                Err(err) => emit(
                    &events_bg,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::Toc,
                        message: err.to_string(),
                    },
                ),
            }
        });
}

pub(crate) fn spawn_export_vocab(
    events: &Sender<Event>,
    entries: Vec<vocab::VocabEntry>,
    dest_dir: PathBuf,
) {
    let events_bg = events.clone();
    let _ = std::thread::Builder::new()
        .name("kindle-thing-export-vocab".into())
        .spawn(
            move || match vocab::export_vocab_bundle_to_dir(&entries, &dest_dir) {
                Ok(_) => emit(
                    &events_bg,
                    Event::VocabExported {
                        count: entries.len(),
                        dest_dir,
                    },
                ),
                Err(err) => emit(
                    &events_bg,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::ReaderNotes,
                        message: err.to_string(),
                    },
                ),
            },
        );
}

pub(crate) fn spawn_export_clippings_data(
    events: &Sender<Event>,
    books: Vec<clippings::BookClippings>,
    dest_dir: PathBuf,
) {
    let events_bg = events.clone();
    let _ = std::thread::Builder::new()
        .name("kindle-thing-export-clippings".into())
        .spawn(move || {
            let count: usize = books.iter().map(|b| b.entries.len()).sum();
            let book_count = books.len();
            match clippings::export_clippings_to_dir(&books, &dest_dir) {
                Ok(_) => emit(
                    &events_bg,
                    Event::ClippingsExported {
                        count,
                        book_count,
                        dest_dir,
                    },
                ),
                Err(err) => emit(
                    &events_bg,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::ReaderNotes,
                        message: err.to_string(),
                    },
                ),
            }
        });
}

pub(crate) fn spawn_list_sdr_backups(root: &Path, events: &Sender<Event>) {
    let events_bg = events.clone();
    let backups_root = root.join("sdr-backups");
    let _ = std::thread::Builder::new()
        .name("kindle-thing-list-sdrs".into())
        .spawn(move || {
            let backups = sdr_backup::list_sdr_backups(&backups_root);
            emit(&events_bg, Event::SdrBackupsListed { backups });
        });
}
