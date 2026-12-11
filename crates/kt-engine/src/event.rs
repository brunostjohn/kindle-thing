//! Engine events, conversion stages, and batched event-emission helpers.

use crate::{
    book_preview, books::InspectedSource, calibre, clippings, comics_online, device, downloads,
    kfx, metadata, pdoc_upgrade, request::ErrorScope, sdr_backup, typography, vocab, zlibrary,
};
use async_channel::Sender;
use kt_core::settings::KindleModel;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Converting,
    Ready,
    Copying,
}

impl Stage {
    pub(crate) fn from_label(label: &str) -> Self {
        match label {
            "copying" => Self::Copying,
            "ready" => Self::Ready,
            _ => Self::Converting,
        }
    }
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum Event {
    Hello,
    Device {
        detected: bool,
        connected: bool,
        name: String,
        serial: Option<String>,
        released: bool,
        free_bytes: Option<u64>,
        total_bytes: Option<u64>,
        detected_model: Option<KindleModel>,
        supports_system_thumbnails: Option<bool>,
    },
    Inspected {
        id: String,
        info: InspectedSource,
        lookup_started: bool,
    },
    MetadataLookedUp {
        id: String,
        isbn: Option<String>,
        asin: Option<String>,
        author: Option<String>,
    },
    CoverFetched {
        id: String,
        cover_path: PathBuf,
    },
    Progress {
        id: String,
        stage: Stage,
        message: String,
        progress: f32,
    },
    Converted {
        id: String,
        output: PathBuf,
        bytes: u64,
        cover: Option<PathBuf>,
        volume_count: usize,
        split_notice: Option<String>,
    },
    Finished {
        id: String,
        copied: bool,
    },
    Cancelled {
        id: String,
    },
    MetadataSearchResults {
        id: String,
        search_id: u64,
        candidates: Vec<metadata::MetadataCandidate>,
    },
    CoverCandidatesReady {
        id: String,
        search_id: u64,
        candidates: Vec<metadata::CoverCandidate>,
    },
    SidecarWritten {
        id: String,
        path: PathBuf,
    },
    SplitFinished {
        id: String,
        output_paths: Vec<PathBuf>,
        part_page_counts: Vec<usize>,
    },
    BookTocReady {
        id: String,
        toc: Vec<typography::TocEntry>,
        excerpt: Option<typography::LiveBookExcerpt>,
    },
    ReaderNotesLoaded {
        clippings: Vec<clippings::BookClippings>,
        vocab: Vec<vocab::VocabEntry>,
    },
    VocabExported {
        count: usize,
        dest_dir: PathBuf,
    },
    SdrBackupFinished {
        summary: sdr_backup::SdrBackupSummary,
        all_backups: Vec<sdr_backup::SdrBackupSummary>,
    },
    SdrBackupsListed {
        backups: Vec<sdr_backup::SdrBackupSummary>,
    },
    ExportFinished {
        exported_path: PathBuf,
    },
    StagedSourceReady {
        path: PathBuf,
        notice: String,
    },
    TaskProgress {
        message: String,
        progress: f32,
    },
    ComicPreviewReady {
        book_id: String,
        request_id: u64,
        page_index: usize,
        total_pages: usize,
        preview_jpeg: Vec<u8>,
        stitched_with_page: Option<usize>,
    },
    ComicPreviewError {
        book_id: String,
        request_id: u64,
        message: String,
    },
    BookPreviewReady {
        book_id: String,
        request_id: u64,
        output: book_preview::BookPreviewOutput,
    },
    BookPreviewError {
        book_id: String,
        request_id: u64,
        message: String,
    },
    DeviceBooksBatch {
        books: Vec<device::RemoteBookEntry>,
        free_bytes: Option<u64>,
        total_bytes: Option<u64>,
        reset: bool,
        done: bool,
    },
    DeviceActionDone {
        message: String,
    },
    DeviceMetadataUpdated {
        report: device::DeviceMetadataUpdateReport,
    },
    PdocToEbokPlanReady {
        request_id: u64,
        plan: pdoc_upgrade::PdocUpgradePlan,
    },
    DeviceBookCoverSwapped {
        documents_path: String,
        cover_jpeg: Vec<u8>,
        meta: kfx::KfxBookMetadata,
    },
    DeviceBooksPulledForReprocess {
        books: Vec<device::PulledDeviceBook>,
        errors: Vec<String>,
    },
    ClippingsExported {
        count: usize,
        book_count: usize,
        dest_dir: PathBuf,
    },
    CalibreLibraryBatch {
        scan_id: u64,
        root: PathBuf,
        books: Vec<calibre::CalibreBookEntry>,
        total_candidates: usize,
        reset: bool,
        done: bool,
    },
    ZlibSessionUpdated {
        session: zlibrary::ZlibSession,
        notice: Option<String>,
    },
    ZlibAuthError {
        message: String,
    },
    ZlibDomainProbesReady {
        probes: Vec<zlibrary::ZlibDomainProbe>,
    },
    OnlineSearchReady {
        results: downloads::UnifiedSearchResults,
    },
    ComicSeriesDetailsReady {
        request_id: u64,
        details: comics_online::ComicSeriesDetails,
    },
    ComicSeriesDetailsError {
        request_id: u64,
        message: String,
    },
    BookSeriesDetailsReady {
        request_id: u64,
        series: zlibrary::BookSeriesGroup,
    },
    BookSeriesDetailsError {
        request_id: u64,
        message: String,
    },
    DownloadQueueUpdated {
        snapshot: downloads::DownloadQueueSnapshot,
    },
    OnlineDownloadCompleted {
        path: PathBuf,
        prefill: Option<downloads::DownloadedBookPrefill>,
    },
    OnlineNotice {
        message: String,
    },
    Error {
        id: Option<String>,
        scope: ErrorScope,
        message: String,
    },
    Closed,
}

pub(crate) fn emit(tx: &Sender<Event>, event: Event) {
    let _ = tx.send_blocking(event);
}

pub(crate) fn emit_device_books_batched(
    tx: &Sender<Event>,
    books: Vec<device::RemoteBookEntry>,
    free_bytes: Option<u64>,
    total_bytes: Option<u64>,
) {
    const CHUNK: usize = 64;
    if books.is_empty() {
        emit(
            tx,
            Event::DeviceBooksBatch {
                books,
                free_bytes,
                total_bytes,
                reset: true,
                done: true,
            },
        );
        return;
    }
    let total_chunks = books.len().div_ceil(CHUNK);
    let mut iter = books.into_iter();
    for chunk_ix in 0..total_chunks {
        let batch: Vec<device::RemoteBookEntry> = iter.by_ref().take(CHUNK).collect();
        emit(
            tx,
            Event::DeviceBooksBatch {
                books: batch,
                free_bytes,
                total_bytes,
                reset: chunk_ix == 0,
                done: chunk_ix + 1 == total_chunks,
            },
        );
    }
}

pub(crate) fn emit_connected_device(events: &Sender<Event>, info: device::DeviceInfoState) {
    emit(
        events,
        Event::Device {
            detected: true,
            connected: info.connected,
            name: info.name,
            serial: info.serial,
            released: false,
            free_bytes: info.free_bytes,
            total_bytes: info.total_bytes,
            detected_model: info.detected_model,
            supports_system_thumbnails: info.supports_system_thumbnails,
        },
    );
}
