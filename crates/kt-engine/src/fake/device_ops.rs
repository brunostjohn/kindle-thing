//! Simulated Kindle device-book management, metadata patching, PDOC upgrade, covers, and fonts.

use super::{FakeWorkerState, reader_notes::fake_sample_clippings};
use crate::{
    clippings::export_clippings_to_dir,
    covers::normalize_cover_bytes_to_jpeg,
    device::{
        DeviceMetadataUpdateOptions, DeviceMetadataUpdateReport, PulledDeviceBook, RemoteBookEntry,
    },
    event::{Event, emit},
    kfx::{KfxBookMetadata, KfxMetadataPatch},
    metadata::normalize_asin,
    pdoc_upgrade::{
        PdocLocalHint, PdocMatchConfidence, build_pdoc_upgrade_plan_with_base,
        finalize_pdoc_upgrade_plan,
    },
    request::ErrorScope,
};
use async_channel::Sender;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn require_detected(state: &FakeWorkerState, events: &Sender<Event>, scope: ErrorScope) -> bool {
    if state.detected {
        return true;
    }
    emit(
        events,
        Event::Error {
            id: None,
            scope,
            message: "Connect your Kindle first.".into(),
        },
    );
    false
}

fn emit_books_batch(state: &FakeWorkerState, events: &Sender<Event>, free_bytes: u64) {
    emit(
        events,
        Event::DeviceBooksBatch {
            books: state.device_books.clone(),
            free_bytes: Some(free_bytes),
            total_bytes: Some(14_500_000_000),
            reset: true,
            done: true,
        },
    );
}

fn matches_target(book: &RemoteBookEntry, target: &str) -> bool {
    book.documents_path.eq_ignore_ascii_case(target)
        || book.relative_path.eq_ignore_ascii_case(target)
        || book.filename.eq_ignore_ascii_case(target)
}

pub(super) fn handle_list_device_books(state: &mut FakeWorkerState, events: &Sender<Event>) {
    if !require_detected(state, events, ErrorScope::Device) {
        return;
    }
    state.connected = true;
    state.emit_device(events, false);
    emit_books_batch(state, events, 11_400_000_000);
}

pub(super) fn handle_delete_device_book(
    state: &mut FakeWorkerState,
    events: &Sender<Event>,
    filename: String,
) {
    if !require_detected(state, events, ErrorScope::Device) {
        return;
    }
    state
        .device_books
        .retain(|b| b.relative_path != filename && b.filename != filename);
    emit_books_batch(state, events, 11_470_000_000);
    emit(
        events,
        Event::DeviceActionDone {
            message: format!("Removed \"{filename}\" from Kindle (Fake)."),
        },
    );
}

pub(super) fn handle_delete_device_books(
    state: &mut FakeWorkerState,
    events: &Sender<Event>,
    filenames: Vec<String>,
) {
    if !require_detected(state, events, ErrorScope::Device) {
        return;
    }
    let before = state.device_books.len();
    state
        .device_books
        .retain(|b| !filenames.iter().any(|f| matches_target(b, f)));
    let removed = before.saturating_sub(state.device_books.len());
    emit_books_batch(state, events, 11_470_000_000);
    emit(
        events,
        Event::DeviceActionDone {
            message: if removed == 1 {
                "Removed 1 book from Kindle (Fake).".into()
            } else {
                format!("Removed {removed} books from Kindle (Fake).")
            },
        },
    );
}

pub(super) fn handle_cleanup_finished_books(
    state: &mut FakeWorkerState,
    events: &Sender<Event>,
    filenames: Vec<String>,
) {
    if !require_detected(state, events, ErrorScope::Device) {
        return;
    }
    let before = state.device_books.len();
    state
        .device_books
        .retain(|b| !filenames.iter().any(|f| matches_target(b, f)));
    let removed = before.saturating_sub(state.device_books.len());
    emit_books_batch(state, events, 11_550_000_000);
    emit(
        events,
        Event::DeviceActionDone {
            message: format!(
                "Backed up .sdr notes & removed {removed} finished book{} from Kindle (Fake).",
                if removed == 1 { "" } else { "s" }
            ),
        },
    );
}

pub(super) fn handle_update_device_metadata(
    state: &mut FakeWorkerState,
    events: &Sender<Event>,
    options: DeviceMetadataUpdateOptions,
) {
    if !require_detected(state, events, ErrorScope::Device) {
        return;
    }
    let mut report = DeviceMetadataUpdateReport::default();
    let mut seq = options.start_index.max(1);
    for target in &options.targets {
        if let Some(book) = state
            .device_books
            .iter_mut()
            .find(|b| matches_target(b, target))
        {
            if let Some(ref t) = options.patch.title {
                book.title = t.trim().to_owned();
            }
            if let Some(ref a) = options.patch.author {
                book.author = a.trim().to_owned();
            }
            if let Some(ref s) = options.patch.series {
                book.series = s.trim().to_owned();
            }
            if options.auto_number_series {
                book.series_index = seq.to_string();
                seq += 1;
            } else if let Some(ref idx) = options.patch.series_index {
                book.series_index = idx.trim().to_owned();
            }
            if let Some(ref tags) = options.patch.tags {
                book.tags = tags.clone();
            }
            if let Some(ref p) = options.patch.publisher {
                book.publisher = p.trim().to_owned();
            }
            if let Some(ref l) = options.patch.language {
                book.language = l.trim().to_owned();
            }
            if let Some(ref asin) = options.patch.asin {
                let normalized = normalize_asin(asin);
                if normalized.is_some() {
                    book.cde_content_type = "EBOK".into();
                }
                book.asin = normalized;
            }
            report.updated += 1;
        } else {
            report.skipped += 1;
        }
    }
    emit_books_batch(state, events, 11_470_000_000);
    emit(events, Event::DeviceMetadataUpdated { report });
}

pub(super) fn handle_update_device_metadata_batch(
    state: &mut FakeWorkerState,
    events: &Sender<Event>,
    patches: Vec<(String, KfxMetadataPatch)>,
) {
    if !require_detected(state, events, ErrorScope::Device) {
        return;
    }
    let mut report = DeviceMetadataUpdateReport::default();
    for (target, patch) in &patches {
        if let Some(book) = state
            .device_books
            .iter_mut()
            .find(|b| matches_target(b, target))
        {
            if let Some(ref s) = patch.series {
                book.series = s.trim().to_owned();
            }
            if let Some(ref idx) = patch.series_index {
                book.series_index = idx.trim().to_owned();
            }
            if let Some(ref t) = patch.title {
                book.title = t.trim().to_owned();
            }
            if let Some(ref a) = patch.author {
                book.author = a.trim().to_owned();
            }
            if let Some(ref p) = patch.publisher {
                book.publisher = p.trim().to_owned();
            }
            if let Some(ref asin) = patch.asin {
                let normalized = normalize_asin(asin);
                if normalized.is_some() {
                    book.cde_content_type = "EBOK".into();
                }
                book.asin = normalized;
            }
            report.updated += 1;
        } else {
            report.skipped += 1;
        }
    }
    emit_books_batch(state, events, 11_470_000_000);
    emit(events, Event::DeviceMetadataUpdated { report });
}

pub(super) fn handle_prepare_pdoc_upgrade(
    events: &Sender<Event>,
    request_id: u64,
    books: Vec<RemoteBookEntry>,
    target_paths: Option<Vec<String>>,
    local_hints: Vec<PdocLocalHint>,
) {
    let mut plan = build_pdoc_upgrade_plan_with_base(
        &books,
        target_paths.as_deref(),
        &local_hints,
        None,
        None,
        |_, _, _| {},
    );
    for item in &mut plan.items {
        if item.proposed_asin.is_some() {
            continue;
        }
        let lower = item.title.to_ascii_lowercase();
        if lower.contains("berserk") && (lower.contains("01") || lower.ends_with(" 1")) {
            item.proposed_asin = Some("B073ZJV2VG".into());
            item.matched_title = "Berserk Volume 1".into();
            item.matched_author = "Kentaro Miura".into();
            item.matched_publisher = "Dark Horse Manga".into();
            item.source = "Open Library".into();
            item.confidence = PdocMatchConfidence::High;
            item.reason = "Kindle edition verified (volume 1 matched)".into();
        } else if lower.contains("berserk") && (lower.contains("02") || lower.ends_with(" 2")) {
            item.proposed_asin = Some("B073ZJJG45".into());
            item.matched_title = "Berserk Volume 2".into();
            item.matched_author = "Kentaro Miura".into();
            item.matched_publisher = "Dark Horse Manga".into();
            item.source = "Open Library".into();
            item.confidence = PdocMatchConfidence::High;
            item.reason = "Kindle edition verified (volume 2 matched)".into();
        } else if lower.contains("akira") && lower.contains('1') {
            item.proposed_asin = Some("B01N5M1K0W".into());
            item.matched_title = "Akira, Vol. 1".into();
            item.matched_author = "Katsuhiro Otomo".into();
            item.matched_publisher = "Kodansha Comics".into();
            item.source = "Open Library".into();
            item.confidence = PdocMatchConfidence::High;
            item.reason = "Kindle edition verified (volume 1 matched)".into();
        } else {
            item.confidence = PdocMatchConfidence::NoMatch;
            item.reason = "No Kindle B… ASIN matched — paste an ASIN or Amazon URL below".into();
        }
    }
    finalize_pdoc_upgrade_plan(&mut plan, true);
    emit(events, Event::PdocToEbokPlanReady { request_id, plan });
}

pub(super) fn handle_swap_device_book_cover(
    state: &mut FakeWorkerState,
    events: &Sender<Event>,
    documents_path: String,
    cover_bytes: Vec<u8>,
) {
    if !require_detected(state, events, ErrorScope::Cover) {
        return;
    }
    let norm = normalize_cover_bytes_to_jpeg(&cover_bytes).unwrap_or(cover_bytes);
    let mut meta = KfxBookMetadata::default();
    if let Some(book) = state
        .device_books
        .iter_mut()
        .find(|b| matches_target(b, &documents_path))
    {
        book.cover_jpeg = Some(norm.clone());
        meta.title = book.title.clone();
        meta.asin = book.asin.clone().unwrap_or_default();
    }
    emit(
        events,
        Event::DeviceBookCoverSwapped {
            documents_path,
            cover_jpeg: norm,
            meta,
        },
    );
}

pub(super) fn handle_pull_device_books(
    root: &Path,
    state: &FakeWorkerState,
    events: &Sender<Event>,
    targets: Vec<String>,
) {
    if !require_detected(state, events, ErrorScope::Device) {
        return;
    }
    let dest_dir = root.join("device-reprocess");
    let _ = fs::create_dir_all(&dest_dir);
    let mut pulled = Vec::new();
    for target in &targets {
        if let Some(entry) = state
            .device_books
            .iter()
            .find(|b| matches_target(b, target))
        {
            let ext = if entry.is_comic { "cbz" } else { "epub" };
            let local_path = dest_dir.join(format!("{}.{ext}", entry.handle));
            let _ = fs::write(&local_path, b"fake");
            pulled.push(PulledDeviceBook {
                local_path,
                origin_documents_path: entry.documents_path.clone(),
                meta: entry.clone(),
            });
        }
    }
    emit(
        events,
        Event::DeviceBooksPulledForReprocess {
            books: pulled,
            errors: Vec::new(),
        },
    );
}

pub(super) fn handle_install_device_fonts(
    state: &FakeWorkerState,
    events: &Sender<Event>,
    paths: Vec<PathBuf>,
) {
    if !require_detected(state, events, ErrorScope::Device) {
        return;
    }
    emit(
        events,
        Event::DeviceActionDone {
            message: format!(
                "Installed {} font{} into Kindle (Fake) fonts/.",
                paths.len(),
                if paths.len() == 1 { "" } else { "s" }
            ),
        },
    );
}

pub(super) fn handle_extract_device_clippings(
    state: &FakeWorkerState,
    events: &Sender<Event>,
    dest_dir: PathBuf,
) {
    if !require_detected(state, events, ErrorScope::Device) {
        return;
    }
    let sample_books = fake_sample_clippings();
    let count: usize = sample_books.iter().map(|b| b.entries.len()).sum();
    let book_count = sample_books.len();
    match export_clippings_to_dir(&sample_books, &dest_dir) {
        Ok(_) => emit(
            events,
            Event::ClippingsExported {
                count,
                book_count,
                dest_dir,
            },
        ),
        Err(err) => emit(
            events,
            Event::Error {
                id: None,
                scope: ErrorScope::Device,
                message: err.to_string(),
            },
        ),
    }
}
