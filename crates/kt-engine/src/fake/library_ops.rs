//! Fake worker handlers for inspection, metadata/cover lookup, sidecars, splitting, TOC, and staging.

use super::{
    FakeWorkerState,
    covers::{generate_fake_cover, is_fake_source, sanitize_fake_filename_stem},
    device_seed::create_fake_split_volumes,
    inspect::{fake_inspect_source, fake_lookup_ids},
    metadata::{fake_cover_candidates, fake_metadata_candidates},
    reader_notes::fake_toc_and_excerpt,
};
use crate::{
    books::{apply_custom_cover_bytes, export_book_bundle, inspect_source},
    event::{Event, emit},
    metadata::write_metadata_sidecar,
    preview::extract_comic_page_as_cover_jpeg,
    request::{ErrorScope, Request},
    splitter::split_comic_into_cbz_volumes,
    typography::inspect_epub_toc_and_excerpt,
};
use async_channel::Sender;
use std::{fs, path::Path, thread, time::Duration};
use uuid::Uuid;

pub(super) fn try_handle_library_request(
    request: Request,
    root: &Path,
    state: &mut FakeWorkerState,
    events: &Sender<Event>,
) -> Option<Request> {
    match request {
        Request::Inspect { id, source } => {
            thread::sleep(Duration::from_millis(140));
            let folder = root.join("books").join(&id);
            let _ = fs::create_dir_all(&folder);

            // If the user dropped a real comic/book onto fake mode, inspect its real metadata
            // & cover; otherwise synthesize realistic metadata for fake sample items.
            let info = if !is_fake_source(root, &source) {
                match inspect_source(&source, &folder) {
                    Ok(real) => real,
                    Err(err) => {
                        emit(
                            events,
                            Event::Error {
                                id: Some(id),
                                scope: ErrorScope::Book,
                                message: err.to_string(),
                            },
                        );
                        return None;
                    }
                }
            } else {
                fake_inspect_source(&source, &folder, &mut state.cover_seq)
            };
            let should_lookup =
                !info.title.trim().is_empty() && (info.isbn.is_empty() || info.asin.is_empty());
            let lookup_id = id.clone();
            let lookup_title = info.title.clone();
            let lookup_isbn = info.isbn.clone();
            let lookup_asin = info.asin.clone();
            emit(
                events,
                Event::Inspected {
                    id,
                    info,
                    lookup_started: should_lookup,
                },
            );
            if should_lookup {
                let events_bg = events.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(320));
                    let (isbn, asin) = fake_lookup_ids(&lookup_title, &lookup_isbn, &lookup_asin);
                    emit(
                        &events_bg,
                        Event::MetadataLookedUp {
                            id: lookup_id,
                            isbn,
                            asin,
                            author: None,
                        },
                    );
                });
            }
            None
        }
        Request::LookupMetadata {
            id,
            title,
            isbn,
            asin,
            ..
        } => {
            let events_bg = events.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(320));
                let (found_isbn, found_asin) = fake_lookup_ids(&title, &isbn, &asin);
                emit(
                    &events_bg,
                    Event::MetadataLookedUp {
                        id,
                        isbn: found_isbn,
                        asin: found_asin,
                        author: None,
                    },
                );
            });
            None
        }
        Request::SearchMetadata {
            id,
            search_id,
            query,
        } => {
            let events_bg = events.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(180));
                let candidates = fake_metadata_candidates(&query);
                emit(
                    &events_bg,
                    Event::MetadataSearchResults {
                        id,
                        search_id,
                        candidates,
                    },
                );
            });
            None
        }
        Request::FetchCoverCandidates {
            id,
            search_id,
            title,
            isbn,
            is_comic,
            ..
        } => {
            let events_bg = events.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(160));
                let candidates = fake_cover_candidates(&title, &isbn, is_comic);
                emit(
                    &events_bg,
                    Event::CoverCandidatesReady {
                        id,
                        search_id,
                        candidates,
                    },
                );
            });
            None
        }
        Request::FetchOpenLibraryCover { id, .. } | Request::ApplyCoverUrl { id, .. } => {
            let folder = root.join("books").join(&id);
            let _ = fs::create_dir_all(&folder);
            let dest = folder.join(format!(
                "custom-cover-{}.jpg",
                &Uuid::new_v4().simple().to_string()[..8]
            ));
            if let Some(p) = generate_fake_cover(&dest, state.cover_seq) {
                state.cover_seq += 1;
                emit(events, Event::CoverFetched { id, cover_path: p });
            }
            None
        }
        Request::ApplyCoverBytes {
            id,
            bytes,
            crop_to_kindle,
        } => {
            let book_dir = root.join("books").join(&id);
            match apply_custom_cover_bytes(&book_dir, &bytes, crop_to_kindle) {
                Ok(cover_path) => emit(events, Event::CoverFetched { id, cover_path }),
                Err(err) => emit(
                    events,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::Cover,
                        message: err.to_string(),
                    },
                ),
            }
            None
        }
        Request::SetComicPageAsCover {
            id,
            source,
            page_index,
            crop_to_kindle,
        } => {
            let book_dir = root.join("books").join(&id);
            let _ = fs::create_dir_all(&book_dir);
            if !is_fake_source(root, &source) {
                match extract_comic_page_as_cover_jpeg(&source, page_index)
                    .and_then(|bytes| apply_custom_cover_bytes(&book_dir, &bytes, crop_to_kindle))
                {
                    Ok(cover_path) => emit(events, Event::CoverFetched { id, cover_path }),
                    Err(err) => emit(
                        events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Cover,
                            message: err.to_string(),
                        },
                    ),
                }
            } else {
                let dest = book_dir.join(format!(
                    "custom-cover-{}.jpg",
                    &Uuid::new_v4().simple().to_string()[..8]
                ));
                let palette = page_index.wrapping_add(state.cover_seq);
                state.cover_seq += 1;
                if let Some(cover_path) = generate_fake_cover(&dest, palette) {
                    emit(events, Event::CoverFetched { id, cover_path });
                }
            }
            None
        }
        Request::WriteMetadataSidecar {
            id,
            source,
            is_comic,
            meta,
        } => {
            match write_metadata_sidecar(&source, is_comic, &meta) {
                Ok(path) => emit(events, Event::SidecarWritten { id, path }),
                Err(err) => emit(
                    events,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::Sidecar,
                        message: err.to_string(),
                    },
                ),
            }
            None
        }
        Request::SplitComicVolume {
            id,
            source,
            dest_dir,
            base_name,
            mode,
            trim_leading,
            trim_trailing,
        } => {
            let res = if !is_fake_source(root, &source) {
                split_comic_into_cbz_volumes(
                    &source,
                    &dest_dir,
                    &base_name,
                    mode,
                    trim_leading,
                    trim_trailing,
                    None,
                    |_, _| {},
                )
                .map(|r| (r.output_paths, r.part_page_counts))
            } else {
                create_fake_split_volumes(
                    &dest_dir,
                    &base_name,
                    mode,
                    trim_leading,
                    trim_trailing,
                    &mut state.cover_seq,
                )
            };
            match res {
                Ok((output_paths, part_page_counts)) => emit(
                    events,
                    Event::SplitFinished {
                        id,
                        output_paths,
                        part_page_counts,
                    },
                ),
                Err(err) => emit(
                    events,
                    Event::Error {
                        id: Some(id),
                        scope: ErrorScope::Split,
                        message: err.to_string(),
                    },
                ),
            }
            None
        }
        Request::InspectBookToc { id, source } => {
            let root_bg = root.to_path_buf();
            let events_bg = events.clone();
            thread::spawn(move || {
                let (toc, excerpt) = if !is_fake_source(&root_bg, &source)
                    && let Ok(real) = inspect_epub_toc_and_excerpt(&source)
                {
                    real
                } else {
                    fake_toc_and_excerpt(&source)
                };
                emit(&events_bg, Event::BookTocReady { id, toc, excerpt });
            });
            None
        }
        Request::ExportBook {
            output,
            dest_dir,
            title,
            ..
        } => {
            match export_book_bundle(&output, &dest_dir, &title) {
                Ok(exported_path) => emit(events, Event::ExportFinished { exported_path }),
                Err(err) => emit(
                    events,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::Book,
                        message: err.to_string(),
                    },
                ),
            }
            None
        }
        Request::ImportWebArticle { url } => {
            let staged = root.join("fake-sources");
            let _ = fs::create_dir_all(&staged);
            let uid = &Uuid::new_v4().simple().to_string()[..6];
            let path = staged.join(format!("Web Article-{uid}.epub"));
            let _ = fs::write(&path, format!("fake-web-article:{url}"));
            emit(
                events,
                Event::StagedSourceReady {
                    path,
                    notice: format!("Imported sample web article from {url}"),
                },
            );
            None
        }
        Request::MergeBooks {
            title,
            paths,
            is_comic,
            ..
        } => {
            let staged = root.join("fake-sources");
            let _ = fs::create_dir_all(&staged);
            let uid = &Uuid::new_v4().simple().to_string()[..6];
            let slug = sanitize_fake_filename_stem(&title);
            let ext = if is_comic { "cbz" } else { "epub" };
            let path = staged.join(format!("{slug}-{uid}.{ext}"));
            let _ = fs::write(&path, format!("fake-merged:{title}"));
            emit(
                events,
                Event::StagedSourceReady {
                    path,
                    notice: format!("Merged {} items into \"{title}\"", paths.len()),
                },
            );
            None
        }
        other => Some(other),
    }
}
