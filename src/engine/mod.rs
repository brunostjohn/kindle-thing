pub mod archives;
pub mod auto_group;
pub mod book_preview;
pub mod books;
pub mod calibre;
pub mod clippings;
pub mod comics_online;
pub mod covers;
pub mod device;
pub mod dictionary;
pub mod doc_formats;
pub mod doc_tech;
pub mod doc_text;
pub mod doc_xml;
pub mod downloads;
pub mod dual_reading;
pub mod epub_kfx;
pub mod epub_rich;
#[cfg(feature = "fake-ui")]
pub mod fake;
pub(crate) mod fast_jpeg;
pub mod filters;
pub mod fixed_epub;
pub(crate) mod gpu;
pub mod images;
pub mod ion;
pub mod kfx;
pub mod kfx_comic;
pub mod kfx_extras;
pub mod kvg;
pub(crate) mod kvg_math_font;
pub mod merger;
pub mod metadata;
pub mod mobi_kfx;
pub mod panels;
pub mod pdf_comic;
pub mod pdf_kfx;
pub mod pdoc_upgrade;
pub mod preview;
pub(crate) mod progress;
pub mod sdr_backup;
pub mod sdr_progress;
pub mod sidecars;
pub mod splitter;
pub mod spread_stitch;
pub(crate) mod syntax;
pub mod typography;
pub mod vocab;
pub mod web_article;
pub mod zlibrary;

use anyhow::{Context, Result, bail};
use async_channel::{Receiver, Sender, unbounded};
use books::{
    ConvertJob, InspectedSource, apply_custom_cover_bytes, convert_cancellable, export_book_bundle,
    inspect_source,
};
use device::{
    CopyOptions, KindleDevice, RemoteBookEntry, is_kindle_usb_device, kindle_device_name,
    scan_connected_kindles, scan_mounted_kindle_volumes, volume_storage_info,
};
use futures::{StreamExt as _, future::Either};
use nusb::{MaybeFuture as _, hotplug::HotplugEvent};
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};
use uuid::Uuid;

const MAX_LOG_BYTES: u64 = 512 * 1024;
#[cfg_attr(feature = "fake-ui", allow(dead_code))]
const LARGE_INSPECT_FILE_BYTES: u64 = 32 * 1024 * 1024;
#[cfg_attr(feature = "fake-ui", allow(dead_code))]
const USB_COPY_QUEUE_CAPACITY: usize = 2;

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
type CancelMap = Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>;

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
type PreviewGenMap = Arc<Mutex<HashMap<String, u64>>>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ErrorScope {
    #[default]
    General,
    Book,
    Device,
    Calibre,
    UrlImport,
    Merge,
    Split,
    Sdr,
    ReaderNotes,
    Metadata,
    Cover,
    Sidecar,
    Toc,
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum Request {
    Connect,
    Disconnect,
    UsbChanged,
    #[cfg(feature = "fake-ui")]
    FakeSetPlugged(bool),
    Inspect {
        id: String,
        source: PathBuf,
    },
    LookupMetadata {
        id: String,
        title: String,
        author: String,
        isbn: String,
        asin: String,
    },
    FetchOpenLibraryCover {
        id: String,
        isbn: String,
    },
    Run {
        job: ConvertJob,
        copy: bool,
        folder_layout: crate::settings::DeviceFolderLayout,
    },
    Cancel {
        id: String,
    },
    SearchMetadata {
        id: String,
        search_id: u64,
        query: metadata::MetadataSearchQuery,
    },
    FetchCoverCandidates {
        id: String,
        search_id: u64,
        title: String,
        author: String,
        isbn: String,
        is_comic: bool,
    },
    ApplyCoverUrl {
        id: String,
        url: String,
        crop_to_kindle: bool,
    },
    ApplyCoverBytes {
        id: String,
        bytes: Vec<u8>,
        crop_to_kindle: bool,
    },
    SetComicPageAsCover {
        id: String,
        source: PathBuf,
        page_index: usize,
        crop_to_kindle: bool,
    },
    WriteMetadataSidecar {
        id: String,
        source: PathBuf,
        is_comic: bool,
        meta: metadata::SidecarMetadata,
    },
    SplitComicVolume {
        id: String,
        source: PathBuf,
        dest_dir: PathBuf,
        base_name: String,
        mode: splitter::SplitMode,
        trim_leading: usize,
        trim_trailing: usize,
    },
    InspectBookToc {
        id: String,
        source: PathBuf,
    },
    LoadClippingsAndVocab,
    ExportVocab {
        entries: Vec<vocab::VocabEntry>,
        dest_dir: PathBuf,
    },
    ExportClippingsData {
        books: Vec<clippings::BookClippings>,
        dest_dir: PathBuf,
    },
    BackupDeviceSdrs,
    RestoreDeviceSdrs {
        backup_dir: PathBuf,
    },
    ListSdrBackups,
    ExportBook {
        id: String,
        output: PathBuf,
        dest_dir: PathBuf,
        title: String,
    },
    ImportWebArticle {
        url: String,
    },
    MergeBooks {
        paths: Vec<PathBuf>,
        title: String,
        author: String,
        series: String,
        volume: String,
        direction: String,
        is_comic: bool,
    },
    PreviewComicPage {
        book_id: String,
        request_id: u64,
        source: PathBuf,
        request: preview::ComicPreviewRequest,
    },
    PreviewBookPage {
        book_id: String,
        request_id: u64,
        source: PathBuf,
        request: book_preview::BookPreviewRequest,
    },
    ListDeviceBooks,
    DeleteDeviceBook {
        filename: String,
    },
    DeleteDeviceBooks {
        filenames: Vec<String>,
    },
    CleanUpFinishedDeviceBooks {
        filenames: Vec<String>,
    },
    UpdateDeviceBooksMetadata {
        options: device::DeviceMetadataUpdateOptions,
    },
    UpdateDeviceBooksMetadataBatch {
        patches: Vec<(String, kfx::KfxMetadataPatch)>,
    },
    PreparePdocToEbokUpgrade {
        request_id: u64,
        books: Vec<RemoteBookEntry>,
        target_paths: Option<Vec<String>>,
        local_hints: Vec<pdoc_upgrade::PdocLocalHint>,
    },
    SwapDeviceBookCover {
        documents_path: String,
        cover_bytes: Vec<u8>,
    },
    PullDeviceBooksForReprocess {
        targets: Vec<String>,
    },
    InstallDeviceFonts {
        paths: Vec<PathBuf>,
    },
    ExtractDeviceClippings {
        dest_dir: PathBuf,
    },
    ScanCalibreLibrary {
        scan_id: u64,
        root: PathBuf,
    },
    ZlibConfigure {
        domain: String,
        max_parallel_downloads: usize,
    },
    ZlibLogin {
        email: String,
        password: String,
        domain: String,
    },
    ZlibLoginSessionKeys {
        user_id: String,
        user_key: String,
        domain: String,
    },
    ZlibRefreshProfile,
    ZlibLogout,
    ZlibProbeDomains {
        custom_domain: String,
    },
    OnlineSearch {
        search_id: u64,
        query: String,
    },
    LoadComicSeriesDetails {
        request_id: u64,
        series: comics_online::ComicSeriesResult,
    },
    LoadBookSeriesDetails {
        request_id: u64,
        series_name: String,
        author: String,
        language: String,
        seed_books: Vec<zlibrary::ZlibBook>,
    },
    DownloadBook {
        book: zlibrary::ZlibBook,
    },
    DownloadBookSeries {
        series_name: String,
        author: String,
        language: String,
        seed_books: Vec<zlibrary::ZlibBook>,
    },
    DownloadComicVolume {
        series: comics_online::ComicSeriesResult,
        volume: comics_online::ComicVolume,
    },
    DownloadComicSeries {
        series: comics_online::ComicSeriesResult,
        volumes: Option<Vec<comics_online::ComicVolume>>,
    },
    CancelOnlineDownload {
        task_id: String,
    },
    CancelAllOnlineDownloads,
    RetryOnlineDownload {
        task_id: String,
    },
    ClearFinishedOnlineDownloads,
    Shutdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Converting,
    Ready,
    Copying,
}

impl Stage {
    fn from_label(label: &str) -> Self {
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
        detected_model: Option<crate::settings::KindleModel>,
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
        books: Vec<RemoteBookEntry>,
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

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
struct FastLane {
    root: PathBuf,
    events: Sender<Event>,
    inspect_tx: Sender<(String, PathBuf)>,
    lookup_tx: Sender<MetadataLookupJob>,
    preview: Arc<PreviewMailbox>,
    online: Arc<downloads::OnlineManager>,
    pdoc_upgrade_cancel: Arc<Mutex<Option<Arc<AtomicBool>>>>,
}

pub struct Engine {
    input: mpsc::Sender<Request>,
    #[cfg_attr(feature = "fake-ui", allow(dead_code))]
    fast_lane: Option<FastLane>,
    #[cfg_attr(feature = "fake-ui", allow(dead_code))]
    cancel_flags: CancelMap,
}

impl Engine {
    #[cfg_attr(feature = "fake-ui", allow(dead_code))]
    pub fn start(root: &Path) -> Result<(Self, Receiver<Event>)> {
        Self::start_with_device(root, KindleDevice::new())
    }

    #[cfg_attr(feature = "fake-ui", allow(dead_code))]
    fn start_with_device(root: &Path, device: KindleDevice) -> Result<(Self, Receiver<Event>)> {
        let root = root.to_path_buf();
        fs::create_dir_all(&root)?;
        fs::create_dir_all(root.join("books"))?;

        let (req_tx, req_rx) = mpsc::channel::<Request>();
        let (evt_tx, evt_rx) = unbounded::<Event>();
        let watcher_tx = req_tx.clone();
        let log_lock = Arc::new(Mutex::new(()));
        let cancel_flags: CancelMap = Arc::new(Mutex::new(HashMap::new()));
        let preview = Arc::new(PreviewMailbox::new(evt_tx.clone()));
        let saved_settings = crate::settings::Settings::load(&root).unwrap_or_default();
        let online = downloads::OnlineManager::start(
            root.clone(),
            saved_settings.zlib_domain,
            saved_settings.max_parallel_downloads,
            evt_tx.clone(),
        )
        .context("Couldn't start the online search & download manager.")?;
        let lookup_tx = spawn_metadata_lookup_worker(evt_tx.clone());
        let inspect_tx = spawn_inspect_pool(
            root.clone(),
            evt_tx.clone(),
            lookup_tx.clone(),
            Arc::clone(&log_lock),
        );

        let worker_ctx = WorkerContext {
            root: root.clone(),
            device,
            requests: req_rx,
            notify_tx: watcher_tx,
            events: evt_tx.clone(),
            lookup_tx: lookup_tx.clone(),
            log_lock,
            cancel_flags: Arc::clone(&cancel_flags),
            preview: Arc::clone(&preview),
        };
        std::thread::Builder::new()
            .name("kindle-thing-engine".into())
            .spawn(move || run_worker(worker_ctx))
            .context("Couldn't start the conversion engine thread.")?;

        Ok((
            Self {
                input: req_tx,
                fast_lane: Some(FastLane {
                    root,
                    events: evt_tx,
                    inspect_tx,
                    lookup_tx,
                    preview,
                    online,
                    pdoc_upgrade_cancel: Arc::new(Mutex::new(None)),
                }),
                cancel_flags,
            },
            evt_rx,
        ))
    }

    #[cfg(feature = "fake-ui")]
    pub fn start_fake(root: &Path) -> Result<(Self, Receiver<Event>)> {
        let root = root.to_path_buf();
        fs::create_dir_all(&root)?;
        fs::create_dir_all(root.join("books"))?;

        let (req_tx, req_rx) = mpsc::channel::<Request>();
        let (evt_tx, evt_rx) = unbounded::<Event>();

        std::thread::Builder::new()
            .name("kindle-thing-fake-engine".into())
            .spawn(move || fake::run_fake_worker(root, req_rx, evt_tx))
            .context("Couldn't start the fake UI engine thread.")?;

        Ok((
            Self {
                input: req_tx,
                fast_lane: None,
                cancel_flags: Arc::new(Mutex::new(HashMap::new())),
            },
            evt_rx,
        ))
    }

    pub fn send(&self, request: Request) -> Result<()> {
        // Route non-device, independent background requests (Inspect, Metadata Lookup/Search,
        // Cover Gallery/Apply, Sidecar Write, TOC Inspect, Comic Preview, Calibre Scan,
        // Vocab/Clippings Export, SDR Backup Listing, Cancel) straight to their concurrent pools
        // so they never stall behind an active conversion or USB transfer.
        if let Some(lane) = self.fast_lane.as_ref() {
            match request {
                Request::Cancel { id } => {
                    // Only signal an already-registered in-flight or queued job. Never insert a
                    // tombstone for a finished/missing job, which would poison a future retry.
                    let map = self
                        .cancel_flags
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(flag) = map.get(&id) {
                        flag.store(true, Ordering::Relaxed);
                    }
                    return Ok(());
                }
                Request::Inspect { id, source } => {
                    lane.inspect_tx
                        .send_blocking((id, source))
                        .map_err(|_| anyhow::anyhow!("The inspection pool is unavailable."))?;
                    return Ok(());
                }
                Request::LookupMetadata {
                    id,
                    title,
                    author,
                    isbn,
                    asin,
                } => {
                    if lane
                        .lookup_tx
                        .send_blocking(MetadataLookupJob {
                            id: id.clone(),
                            title,
                            author,
                            isbn,
                            asin,
                        })
                        .is_err()
                    {
                        emit(
                            &lane.events,
                            Event::MetadataLookedUp {
                                id,
                                isbn: None,
                                asin: None,
                                author: None,
                            },
                        );
                    }
                    return Ok(());
                }
                Request::PreviewComicPage {
                    book_id,
                    request_id,
                    source,
                    request,
                } => {
                    lane.preview.submit(PreviewJob::Comic {
                        book_id,
                        request_id,
                        source,
                        request,
                    });
                    return Ok(());
                }
                Request::PreviewBookPage {
                    book_id,
                    request_id,
                    source,
                    request,
                } => {
                    lane.preview.submit(PreviewJob::Book {
                        book_id,
                        request_id,
                        source,
                        request,
                    });
                    return Ok(());
                }
                Request::ScanCalibreLibrary { scan_id, root } => {
                    spawn_scan_calibre_library(&lane.events, scan_id, root);
                    return Ok(());
                }
                Request::PreparePdocToEbokUpgrade {
                    request_id,
                    books,
                    target_paths,
                    local_hints,
                } => {
                    let cancel = Arc::new(AtomicBool::new(false));
                    {
                        let mut guard = lane
                            .pdoc_upgrade_cancel
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Some(prev) = guard.replace(Arc::clone(&cancel)) {
                            prev.store(true, Ordering::Relaxed);
                        }
                    }
                    spawn_prepare_pdoc_to_ebok_upgrade(
                        &lane.events,
                        request_id,
                        books,
                        target_paths,
                        local_hints,
                        Some(cancel),
                    );
                    return Ok(());
                }
                Request::FetchOpenLibraryCover { id, isbn } => {
                    spawn_fetch_open_library_cover(&lane.root, &lane.events, id, isbn);
                    return Ok(());
                }
                Request::SearchMetadata {
                    id,
                    search_id,
                    query,
                } => {
                    spawn_search_metadata(&lane.events, id, search_id, query);
                    return Ok(());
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
                        &lane.events,
                        id,
                        search_id,
                        title,
                        author,
                        isbn,
                        is_comic,
                    );
                    return Ok(());
                }
                Request::ApplyCoverUrl {
                    id,
                    url,
                    crop_to_kindle,
                } => {
                    spawn_apply_cover_url(&lane.root, &lane.events, id, url, crop_to_kindle);
                    return Ok(());
                }
                Request::ApplyCoverBytes {
                    id,
                    bytes,
                    crop_to_kindle,
                } => {
                    spawn_apply_cover_bytes(&lane.root, &lane.events, id, bytes, crop_to_kindle);
                    return Ok(());
                }
                Request::SetComicPageAsCover {
                    id,
                    source,
                    page_index,
                    crop_to_kindle,
                } => {
                    spawn_set_comic_page_as_cover(
                        &lane.root,
                        &lane.events,
                        id,
                        source,
                        page_index,
                        crop_to_kindle,
                    );
                    return Ok(());
                }
                Request::WriteMetadataSidecar {
                    id,
                    source,
                    is_comic,
                    meta,
                } => {
                    spawn_write_metadata_sidecar(&lane.events, id, source, is_comic, meta);
                    return Ok(());
                }
                Request::InspectBookToc { id, source } => {
                    spawn_inspect_book_toc(&lane.events, id, source);
                    return Ok(());
                }
                Request::ExportVocab { entries, dest_dir } => {
                    spawn_export_vocab(&lane.events, entries, dest_dir);
                    return Ok(());
                }
                Request::ExportClippingsData { books, dest_dir } => {
                    spawn_export_clippings_data(&lane.events, books, dest_dir);
                    return Ok(());
                }
                Request::ListSdrBackups => {
                    spawn_list_sdr_backups(&lane.root, &lane.events);
                    return Ok(());
                }
                Request::ZlibConfigure {
                    domain,
                    max_parallel_downloads,
                } => {
                    lane.online.set_preferred_domain(domain);
                    lane.online.set_max_parallel(max_parallel_downloads);
                    return Ok(());
                }
                Request::ZlibLogin {
                    email,
                    password,
                    domain,
                } => {
                    lane.online.login_password(email, password, domain);
                    return Ok(());
                }
                Request::ZlibLoginSessionKeys {
                    user_id,
                    user_key,
                    domain,
                } => {
                    lane.online.login_session_keys(user_id, user_key, domain);
                    return Ok(());
                }
                Request::ZlibRefreshProfile => {
                    lane.online.refresh_profile();
                    return Ok(());
                }
                Request::ZlibLogout => {
                    lane.online.logout();
                    return Ok(());
                }
                Request::ZlibProbeDomains { custom_domain } => {
                    lane.online.probe_domains(custom_domain);
                    return Ok(());
                }
                Request::OnlineSearch { search_id, query } => {
                    lane.online.search_unified(search_id, query);
                    return Ok(());
                }
                Request::LoadComicSeriesDetails { request_id, series } => {
                    lane.online.load_comic_details(request_id, series);
                    return Ok(());
                }
                Request::LoadBookSeriesDetails {
                    request_id,
                    series_name,
                    author,
                    language,
                    seed_books,
                } => {
                    lane.online.load_book_series_details(
                        request_id,
                        series_name,
                        author,
                        language,
                        seed_books,
                    );
                    return Ok(());
                }
                Request::DownloadBook { book } => {
                    lane.online.enqueue_book(book);
                    return Ok(());
                }
                Request::DownloadBookSeries {
                    series_name,
                    author,
                    language,
                    seed_books,
                } => {
                    lane.online
                        .enqueue_book_series(series_name, author, language, seed_books);
                    return Ok(());
                }
                Request::DownloadComicVolume { series, volume } => {
                    lane.online.enqueue_comic_volume(series, volume);
                    return Ok(());
                }
                Request::DownloadComicSeries { series, volumes } => {
                    lane.online.enqueue_comic_series(series, volumes);
                    return Ok(());
                }
                Request::CancelOnlineDownload { task_id } => {
                    lane.online.cancel_task(&task_id);
                    return Ok(());
                }
                Request::CancelAllOnlineDownloads => {
                    lane.online.cancel_all();
                    return Ok(());
                }
                Request::RetryOnlineDownload { task_id } => {
                    lane.online.retry_task(&task_id);
                    return Ok(());
                }
                Request::ClearFinishedOnlineDownloads => {
                    lane.online.clear_finished();
                    return Ok(());
                }
                other => {
                    let cancellable_id = match &other {
                        Request::Run { job, .. } => Some(job.id.clone()),
                        Request::SplitComicVolume { id, .. } => Some(id.clone()),
                        _ => None,
                    };
                    let registered_flag = cancellable_id.as_ref().map(|job_id| {
                        let flag = Arc::new(AtomicBool::new(false));
                        let mut map = self
                            .cancel_flags
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        map.insert(job_id.clone(), Arc::clone(&flag));
                        flag
                    });
                    if self.input.send(other).is_err() {
                        if let (Some(job_id), Some(flag)) = (cancellable_id, registered_flag) {
                            let mut map = self
                                .cancel_flags
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if map.get(&job_id).is_some_and(|cur| Arc::ptr_eq(cur, &flag)) {
                                map.remove(&job_id);
                            }
                        }
                        bail!("The conversion engine is unavailable.");
                    }
                    return Ok(());
                }
            }
        }
        self.input
            .send(request)
            .map_err(|_| anyhow::anyhow!("The conversion engine is unavailable."))
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(lane) = self.fast_lane.take() {
            if let Some(cancel) = lane
                .pdoc_upgrade_cancel
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                cancel.store(true, Ordering::Relaxed);
            }
            lane.preview.close();
            lane.online.shutdown();
        }
        let _ = self.input.send(Request::Shutdown);
    }
}

fn append_log(log_lock: &Mutex<()>, log_path: &Path, line: &str) {
    let _guard = log_lock.lock();
    if fs::metadata(log_path)
        .map(|m| m.len() >= MAX_LOG_BYTES)
        .unwrap_or(false)
    {
        let backup = log_path.with_extension("log.old");
        let _ = crate::platform::replace_file(log_path, &backup);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(file, "{line}");
    }
}

fn emit(tx: &Sender<Event>, event: Event) {
    let _ = tx.send_blocking(event);
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn emit_device_books_batched(
    tx: &Sender<Event>,
    books: Vec<RemoteBookEntry>,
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
        let batch: Vec<RemoteBookEntry> = iter.by_ref().take(CHUNK).collect();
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

fn spawn_usb_watcher(
    initial: Vec<(nusb::DeviceId, String, Option<String>)>,
    notify: mpsc::Sender<Request>,
    stop_rx: Receiver<()>,
) {
    let Ok(watch) = nusb::watch_devices() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("kindle-thing-usb".into())
        .spawn(move || {
            let mut tracked: HashMap<nusb::DeviceId, String> = initial
                .into_iter()
                .map(|(id, name, _)| (id, name))
                .collect();
            let mut watch = watch;
            smol::block_on(async move {
                loop {
                    let next_evt = watch.next();
                    let stop = stop_rx.recv();
                    match futures::future::select(Box::pin(next_evt), Box::pin(stop)).await {
                        Either::Left((Some(HotplugEvent::Connected(info)), _)) => {
                            if is_kindle_usb_device(&info) {
                                tracked.insert(info.id(), kindle_device_name(&info));
                                if notify.send(Request::UsbChanged).is_err() {
                                    break;
                                }
                            }
                        }
                        Either::Left((Some(HotplugEvent::Disconnected(id)), _)) => {
                            if tracked.remove(&id).is_some()
                                && notify.send(Request::UsbChanged).is_err()
                            {
                                break;
                            }
                        }
                        Either::Left((None, _)) | Either::Right(_) => break,
                    }
                }
            });
        });
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn detect_passive_kindle_model(
    volumes: &[(PathBuf, String)],
    kindles: &[(nusb::DeviceId, String, Option<String>)],
) -> Option<crate::settings::KindleModel> {
    let version_txt = volumes.first().and_then(|(vol_path, _)| {
        fs::read_to_string(vol_path.join("system").join("version.txt")).ok()
    });
    if let Some((_, vol_name)) = volumes.first()
        && let Some(model) = crate::settings::KindleModel::detect_from_device_info(
            vol_name,
            version_txt.as_deref(),
            None,
        )
    {
        return Some(model);
    }
    if let Ok(list) = nusb::list_devices().wait() {
        for dev in list {
            if is_kindle_usb_device(&dev) {
                let product = kindle_device_name(&dev);
                if let Some(model) = crate::settings::KindleModel::detect_from_device_info(
                    &product,
                    version_txt.as_deref(),
                    Some(dev.product_id()),
                ) {
                    return Some(model);
                }
            }
        }
    }
    kindles.first().and_then(|(_, usb_name, _)| {
        crate::settings::KindleModel::detect_from_device_info(
            usb_name,
            version_txt.as_deref(),
            None,
        )
    })
}

fn emit_usb_state(
    device: &KindleDevice,
    kindles: &[(nusb::DeviceId, String, Option<String>)],
    events: &Sender<Event>,
    released: bool,
) {
    let volumes = scan_mounted_kindle_volumes();
    emit_usb_state_with_volumes(device, kindles, &volumes, events, released);
}

fn emit_usb_state_with_volumes(
    device: &KindleDevice,
    kindles: &[(nusb::DeviceId, String, Option<String>)],
    volumes: &[(PathBuf, String)],
    events: &Sender<Event>,
    released: bool,
) {
    let info = device.info();
    let detected = !kindles.is_empty() || !volumes.is_empty() || info.connected;
    let name = if info.connected {
        info.name
    } else if let Some((_, vol_name)) = volumes.first() {
        vol_name.clone()
    } else if let Some((_, usb_name, _)) = kindles.first() {
        usb_name.clone()
    } else {
        "Your Kindle".into()
    };
    let serial = if info.connected {
        info.serial
            .or_else(|| kindles.first().and_then(|(_, _, s)| s.clone()))
    } else if detected && !released {
        kindles.first().and_then(|(_, _, s)| s.clone())
    } else {
        None
    };
    let (free_bytes, total_bytes) = if info.connected {
        (info.free_bytes, info.total_bytes)
    } else if !released && let Some((vol_path, _)) = volumes.first() {
        let st = volume_storage_info(vol_path);
        (st.map(|s| s.free_bytes), st.map(|s| s.total_bytes))
    } else {
        (None, None)
    };
    let detected_model = if info.connected {
        info.detected_model
    } else if detected && !released {
        detect_passive_kindle_model(volumes, kindles)
    } else {
        None
    };
    emit(
        events,
        Event::Device {
            detected,
            connected: info.connected,
            name,
            serial,
            released,
            free_bytes,
            total_bytes,
            detected_model,
        },
    );
}

struct MetadataLookupJob {
    id: String,
    title: String,
    author: String,
    isbn: String,
    asin: String,
}

fn spawn_metadata_lookup_worker(events: Sender<Event>) -> Sender<MetadataLookupJob> {
    let (tx, rx) = unbounded::<MetadataLookupJob>();
    let _ = std::thread::Builder::new()
        .name("kindle-thing-metadata".into())
        .spawn(move || {
            while let Ok(job) = rx.recv_blocking() {
                #[cfg(not(test))]
                let found =
                    metadata::lookup_open_library(&job.title, &job.author, &job.isbn, &job.asin);
                #[cfg(test)]
                let found = {
                    let _ = (&job.title, &job.author, &job.isbn, &job.asin);
                    metadata::LookupResult::default()
                };
                emit(
                    &events,
                    Event::MetadataLookedUp {
                        id: job.id,
                        isbn: found.isbn,
                        asin: found.asin,
                        author: found.author,
                    },
                );
            }
        });
    tx
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
struct LightweightSemaphore {
    available: Mutex<usize>,
    cv: Condvar,
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
struct SemaphorePermit<'a> {
    sem: &'a LightweightSemaphore,
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
impl LightweightSemaphore {
    fn new(permits: usize) -> Self {
        Self {
            available: Mutex::new(permits),
            cv: Condvar::new(),
        }
    }

    fn acquire(&self) -> SemaphorePermit<'_> {
        let mut avail = self
            .available
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *avail == 0 {
            avail = self
                .cv
                .wait(avail)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *avail -= 1;
        SemaphorePermit { sem: self }
    }
}

impl Drop for SemaphorePermit<'_> {
    fn drop(&mut self) {
        let mut avail = self
            .sem
            .available
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *avail += 1;
        self.sem.cv.notify_one();
    }
}

/// Bounded parallel worker pool for `Request::Inspect` so bulk imports inspect 2-4 books
/// concurrently without stalling behind conversions or USB transfers, while gating large
/// files (`>= 32 MiB`) via a lightweight semaphore to bound peak RAM.
fn spawn_inspect_pool(
    root: PathBuf,
    events: Sender<Event>,
    lookup_tx: Sender<MetadataLookupJob>,
    log_lock: Arc<Mutex<()>>,
) -> Sender<(String, PathBuf)> {
    let (tx, rx) = unbounded::<(String, PathBuf)>();
    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(2)
        .clamp(1, 2);
    let max_large = 1;
    let large_sem = Arc::new(LightweightSemaphore::new(max_large));

    for worker_idx in 0..workers {
        let rx_w = rx.clone();
        let root_w = root.clone();
        let events_w = events.clone();
        let lookup_w = lookup_tx.clone();
        let log_lock_w = Arc::clone(&log_lock);
        let large_sem_w = Arc::clone(&large_sem);
        let log_path = root.join("engine.log");
        let _ = std::thread::Builder::new()
            .name(format!("kindle-thing-inspect-{worker_idx}"))
            .spawn(move || {
                while let Ok((id, source)) = rx_w.recv_blocking() {
                    let res = (|| -> Result<()> {
                        Uuid::parse_str(&id).context("Invalid book identity.")?;
                        let folder = root_w.join("books").join(&id);
                        let is_large = fs::metadata(&source)
                            .map(|m| m.is_file() && m.len() >= LARGE_INSPECT_FILE_BYTES)
                            .unwrap_or(false);
                        let info = {
                            let _large_permit = is_large.then(|| large_sem_w.acquire());
                            inspect_source(&source, &folder)?
                        };
                        let should_lookup = !info.title.trim().is_empty()
                            && (info.isbn.is_empty() || info.asin.is_empty());
                        let lookup_job = should_lookup.then(|| MetadataLookupJob {
                            id: id.clone(),
                            title: info.title.clone(),
                            author: info.author.clone(),
                            isbn: info.isbn.clone(),
                            asin: info.asin.clone(),
                        });
                        // Emit `Event::Inspected` before dispatching lookup so
                        // `Event::MetadataLookedUp` can never overtake `Event::Inspected`.
                        emit(
                            &events_w,
                            Event::Inspected {
                                id: id.clone(),
                                info,
                                lookup_started: lookup_job.is_some(),
                            },
                        );
                        if let Some(job) = lookup_job
                            && lookup_w.send_blocking(job).is_err()
                        {
                            emit(
                                &events_w,
                                Event::MetadataLookedUp {
                                    id: id.clone(),
                                    isbn: None,
                                    asin: None,
                                    author: None,
                                },
                            );
                        }
                        Ok(())
                    })();
                    if let Err(error) = res {
                        append_log(
                            &log_lock_w,
                            &log_path,
                            &format!("Error during 'inspect' (id={id}): {error:#}"),
                        );
                        emit(
                            &events_w,
                            Event::Error {
                                id: Some(id),
                                scope: ErrorScope::Book,
                                message: error.to_string(),
                            },
                        );
                    }
                }
            });
    }
    tx
}

fn spawn_fetch_open_library_cover(root: &Path, events: &Sender<Event>, id: String, isbn: String) {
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

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
enum PreviewJob {
    Comic {
        book_id: String,
        request_id: u64,
        source: PathBuf,
        request: preview::ComicPreviewRequest,
    },
    Book {
        book_id: String,
        request_id: u64,
        source: PathBuf,
        request: book_preview::BookPreviewRequest,
    },
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
impl PreviewJob {
    fn key(&self) -> String {
        match self {
            Self::Comic { book_id, .. } => format!("comic:{book_id}"),
            Self::Book { book_id, .. } => format!("book:{book_id}"),
        }
    }

    fn request_id(&self) -> u64 {
        match self {
            Self::Comic { request_id, .. } | Self::Book { request_id, .. } => *request_id,
        }
    }
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
#[derive(Default)]
struct PreviewSlots {
    comic: Option<PreviewJob>,
    book: Option<PreviewJob>,
}

/// Single lazily-spawned live preview worker fed by a coalescing "latest request wins"
/// mailbox with independent slots for comic and book previews, eliminating unbounded
/// per-tick thread spawning while preserving per-book generation/staleness filtering.
#[cfg_attr(feature = "fake-ui", allow(dead_code))]
struct PreviewMailbox {
    slot: Arc<(Mutex<PreviewSlots>, Condvar)>,
    closed: Arc<AtomicBool>,
    spawned: Mutex<bool>,
    latest: PreviewGenMap,
    events: Sender<Event>,
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
impl PreviewMailbox {
    fn new(events: Sender<Event>) -> Self {
        Self {
            slot: Arc::new((Mutex::new(PreviewSlots::default()), Condvar::new())),
            closed: Arc::new(AtomicBool::new(false)),
            spawned: Mutex::new(false),
            latest: Arc::new(Mutex::new(HashMap::new())),
            events,
        }
    }

    fn ensure_worker_spawned(&self) {
        let mut spawned = self
            .spawned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *spawned || self.closed.load(Ordering::Acquire) {
            return;
        }
        let slot = Arc::clone(&self.slot);
        let closed = Arc::clone(&self.closed);
        let latest = Arc::clone(&self.latest);
        let events = self.events.clone();
        if std::thread::Builder::new()
            .name("kindle-thing-preview".into())
            .spawn(move || {
                loop {
                    let job = {
                        let (lock, cv) = &*slot;
                        let mut guard = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        loop {
                            if let Some(job) = guard.book.take().or_else(|| guard.comic.take()) {
                                break job;
                            }
                            if closed.load(Ordering::Acquire) {
                                return;
                            }
                            guard = cv
                                .wait(guard)
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                    };

                    let job_key = job.key();
                    let job_req_id = job.request_id();
                    let is_stale = || {
                        latest
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .get(&job_key)
                            .is_some_and(|&newest| job_req_id < newest)
                    };
                    if is_stale() {
                        continue;
                    }
                    match job {
                        PreviewJob::Comic {
                            book_id,
                            request_id,
                            source,
                            request,
                        } => match preview::render_comic_page_preview(&source, &request) {
                            Ok(out) => {
                                if is_stale() {
                                    continue;
                                }
                                emit(
                                    &events,
                                    Event::ComicPreviewReady {
                                        book_id,
                                        request_id,
                                        page_index: out.page_index,
                                        total_pages: out.total_pages,
                                        preview_jpeg: out.preview_jpeg,
                                        stitched_with_page: out.stitched_with_page,
                                    },
                                );
                            }
                            Err(err) => {
                                if is_stale() {
                                    continue;
                                }
                                emit(
                                    &events,
                                    Event::ComicPreviewError {
                                        book_id,
                                        request_id,
                                        message: err.to_string(),
                                    },
                                );
                            }
                        },
                        PreviewJob::Book {
                            book_id,
                            request_id,
                            source,
                            request,
                        } => match book_preview::render_book_section_preview(&source, &request) {
                            Ok(output) => {
                                if is_stale() {
                                    continue;
                                }
                                emit(
                                    &events,
                                    Event::BookPreviewReady {
                                        book_id,
                                        request_id,
                                        output,
                                    },
                                );
                            }
                            Err(err) => {
                                if is_stale() {
                                    continue;
                                }
                                emit(
                                    &events,
                                    Event::BookPreviewError {
                                        book_id,
                                        request_id,
                                        message: err.to_string(),
                                    },
                                );
                            }
                        },
                    }
                }
            })
            .is_ok()
        {
            *spawned = true;
        }
    }

    fn submit(&self, job: PreviewJob) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let job_key = job.key();
        let job_req_id = job.request_id();
        {
            let mut latest = self
                .latest
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = latest.entry(job_key).or_insert(0);
            if job_req_id > *entry {
                *entry = job_req_id;
            } else if job_req_id < *entry {
                return;
            }
        }
        self.ensure_worker_spawned();
        let (lock, cv) = &*self.slot;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        match job {
            PreviewJob::Comic { .. } => guard.comic = Some(job),
            PreviewJob::Book { .. } => guard.book = Some(job),
        }
        cv.notify_one();
    }

    fn close(&self) {
        let (lock, cv) = &*self.slot;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.closed.store(true, Ordering::Release);
        guard.comic = None;
        guard.book = None;
        drop(guard);
        cv.notify_all();
    }
}

fn spawn_prepare_pdoc_to_ebok_upgrade(
    events: &Sender<Event>,
    request_id: u64,
    books: Vec<RemoteBookEntry>,
    target_paths: Option<Vec<String>>,
    local_hints: Vec<pdoc_upgrade::PdocLocalHint>,
    cancel: Option<Arc<AtomicBool>>,
) {
    let events_bg = events.clone();
    let _ = std::thread::Builder::new()
        .name("kindle-thing-pdoc-upgrade".into())
        .spawn(move || {
            let events_prog = events_bg.clone();
            let cancel_ref = cancel.as_deref();
            let plan = pdoc_upgrade::build_pdoc_upgrade_plan(
                &books,
                target_paths.as_deref(),
                &local_hints,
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

fn spawn_scan_calibre_library(events: &Sender<Event>, scan_id: u64, lib_root: PathBuf) {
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

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn safe_book_folder(root: &Path, id: &str) -> Result<PathBuf> {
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

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
struct CancelFlagGuard {
    map: CancelMap,
    id: String,
    flag: Arc<AtomicBool>,
}

impl Drop for CancelFlagGuard {
    fn drop(&mut self) {
        let mut map = self
            .map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map
            .get(&self.id)
            .is_some_and(|cur| Arc::ptr_eq(cur, &self.flag))
        {
            map.remove(&self.id);
        }
    }
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn acquire_cancel_flag(
    cancel_flags: &CancelMap,
    id: &str,
) -> Option<(Arc<AtomicBool>, CancelFlagGuard)> {
    let mut map = cancel_flags
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if map
        .get(id)
        .is_some_and(|existing| existing.load(Ordering::Relaxed))
    {
        map.remove(id);
        return None;
    }
    let flag = map
        .entry(id.to_owned())
        .or_insert_with(|| Arc::new(AtomicBool::new(false)))
        .clone();
    Some((
        Arc::clone(&flag),
        CancelFlagGuard {
            map: Arc::clone(cancel_flags),
            id: id.to_owned(),
            flag,
        },
    ))
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn is_cancelled_error(error: &anyhow::Error, cancel_flag: &AtomicBool) -> bool {
    if cancel_flag.load(Ordering::Relaxed) {
        return true;
    }
    let msg = error.to_string();
    msg.contains(images::CANCELLED_ERROR_MARKER) || msg.contains("Transfer cancelled.")
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn emit_connected_device(events: &Sender<Event>, info: device::DeviceInfoState) {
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
        },
    );
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn spawn_search_metadata(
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

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn spawn_fetch_cover_candidates(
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

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn spawn_apply_cover_url(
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

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn spawn_apply_cover_bytes(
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

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn spawn_set_comic_page_as_cover(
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

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn spawn_write_metadata_sidecar(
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

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn spawn_inspect_book_toc(events: &Sender<Event>, id: String, source: PathBuf) {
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

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn spawn_export_vocab(events: &Sender<Event>, entries: Vec<vocab::VocabEntry>, dest_dir: PathBuf) {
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

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn spawn_export_clippings_data(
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

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn spawn_list_sdr_backups(root: &Path, events: &Sender<Event>) {
    let events_bg = events.clone();
    let backups_root = root.join("sdr-backups");
    let _ = std::thread::Builder::new()
        .name("kindle-thing-list-sdrs".into())
        .spawn(move || {
            let backups = sdr_backup::list_sdr_backups(&backups_root);
            emit(&events_bg, Event::SdrBackupsListed { backups });
        });
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
struct UsbCopyJob {
    id: String,
    folder: PathBuf,
    output: PathBuf,
    sha256: String,
    bytes: u64,
    cached: bool,
    title: String,
    author: String,
    series: String,
    folder_layout: crate::settings::DeviceFolderLayout,
    replace_documents_path: Option<String>,
    cancel_flag: Arc<AtomicBool>,
    _cancel_guard: CancelFlagGuard,
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
enum UsbCommand {
    UsbChanged,
    Connect,
    Disconnect,
    LoadClippingsAndVocab,
    BackupDeviceSdrs,
    RestoreDeviceSdrs {
        backup_dir: PathBuf,
    },
    ListDeviceBooks,
    DeleteDeviceBook {
        filename: String,
    },
    DeleteDeviceBooks {
        filenames: Vec<String>,
    },
    CleanUpFinishedDeviceBooks {
        filenames: Vec<String>,
    },
    UpdateDeviceBooksMetadata {
        options: Box<device::DeviceMetadataUpdateOptions>,
    },
    UpdateDeviceBooksMetadataBatch {
        patches: Vec<(String, kfx::KfxMetadataPatch)>,
    },
    SwapDeviceBookCover {
        documents_path: String,
        cover_bytes: Vec<u8>,
    },
    PullDeviceBooksForReprocess {
        targets: Vec<String>,
    },
    InstallDeviceFonts {
        paths: Vec<PathBuf>,
    },
    ExtractDeviceClippings {
        dest_dir: PathBuf,
    },
    Copy(Box<UsbCopyJob>),
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
struct WorkerContext {
    root: PathBuf,
    device: KindleDevice,
    requests: mpsc::Receiver<Request>,
    notify_tx: mpsc::Sender<Request>,
    events: Sender<Event>,
    lookup_tx: Sender<MetadataLookupJob>,
    log_lock: Arc<Mutex<()>>,
    cancel_flags: CancelMap,
    preview: Arc<PreviewMailbox>,
}

/// Dedicated single-owner USB I/O & copy worker fed by a bounded channel (capacity 2) so
/// CPU-heavy conversion of Book N+1 overlaps USB copying of Book N while all MTP/UMS
/// operations (copy, list, delete, fonts, clippings/vocab, SDR backup/restore, connect/eject)
/// execute strictly serialized with zero concurrent USB collisions.
#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn spawn_usb_worker(
    root: PathBuf,
    mut device: KindleDevice,
    events: Sender<Event>,
    log_lock: Arc<Mutex<()>>,
) -> (
    mpsc::SyncSender<UsbCommand>,
    Option<std::thread::JoinHandle<()>>,
) {
    let (tx, rx) = mpsc::sync_channel::<UsbCommand>(USB_COPY_QUEUE_CAPACITY);
    let log_path = root.join("engine.log");
    let handle = std::thread::Builder::new()
        .name("kindle-thing-usb-copy".into())
        .spawn(move || {
            while let Ok(cmd) = rx.recv() {
                let (op_name, book_id, error_scope): (&'static str, Option<String>, ErrorScope) =
                    match &cmd {
                        UsbCommand::UsbChanged => ("usb_changed", None, ErrorScope::Device),
                        UsbCommand::Connect => ("connect", None, ErrorScope::Device),
                        UsbCommand::Disconnect => ("disconnect", None, ErrorScope::Device),
                        UsbCommand::LoadClippingsAndVocab => {
                            ("load_clippings_and_vocab", None, ErrorScope::ReaderNotes)
                        }
                        UsbCommand::BackupDeviceSdrs => ("backup_device_sdrs", None, ErrorScope::Sdr),
                        UsbCommand::RestoreDeviceSdrs { .. } => {
                            ("restore_device_sdrs", None, ErrorScope::Sdr)
                        }
                        UsbCommand::ListDeviceBooks => {
                            ("list_device_books", None, ErrorScope::Device)
                        }
                        UsbCommand::DeleteDeviceBook { .. } => {
                            ("delete_device_book", None, ErrorScope::Device)
                        }
                        UsbCommand::DeleteDeviceBooks { .. } => {
                            ("delete_device_books", None, ErrorScope::Device)
                        }
                        UsbCommand::CleanUpFinishedDeviceBooks { .. } => {
                            ("clean_up_finished_device_books", None, ErrorScope::Device)
                        }
                        UsbCommand::UpdateDeviceBooksMetadata { .. } => {
                            ("update_device_books_metadata", None, ErrorScope::Device)
                        }
                        UsbCommand::UpdateDeviceBooksMetadataBatch { .. } => {
                            ("update_device_books_metadata_batch", None, ErrorScope::Device)
                        }
                        UsbCommand::SwapDeviceBookCover { .. } => {
                            ("swap_device_book_cover", None, ErrorScope::Cover)
                        }
                        UsbCommand::PullDeviceBooksForReprocess { .. } => {
                            ("pull_device_books_for_reprocess", None, ErrorScope::Device)
                        }
                        UsbCommand::InstallDeviceFonts { .. } => {
                            ("install_device_fonts", None, ErrorScope::Device)
                        }
                        UsbCommand::ExtractDeviceClippings { .. } => {
                            ("extract_device_clippings", None, ErrorScope::Device)
                        }
                        UsbCommand::Copy(job) => ("run", Some(job.id.clone()), ErrorScope::Book),
                    };

                let result: Result<()> = (|| match cmd {
                    UsbCommand::UsbChanged => {
                        let kindles = scan_connected_kindles();
                        let volumes = scan_mounted_kindle_volumes();
                        if device.info().connected
                            && ((kindles.is_empty() && volumes.is_empty())
                                || !device.is_session_alive())
                        {
                            let _ = device.disconnect();
                        }
                        emit_usb_state_with_volumes(&device, &kindles, &volumes, &events, false);
                        Ok(())
                    }
                    UsbCommand::Connect => {
                        let info = device.connect()?;
                        emit_connected_device(&events, info);
                        Ok(())
                    }
                    UsbCommand::Disconnect => {
                        let _ = device.eject();
                        let kindles = scan_connected_kindles();
                        emit_usb_state(&device, &kindles, &events, true);
                        Ok(())
                    }
                    UsbCommand::LoadClippingsAndVocab => {
                        let info = device.connect()?;
                        emit_connected_device(&events, info);
                        let clippings = match device.read_clippings_text()? {
                            Some(raw) => clippings::parse_clippings(&raw),
                            None => Vec::new(),
                        };
                        let vocab = match device.read_vocab_db_with_wal()? {
                            Some((bytes, wal_bytes)) => {
                                match vocab::parse_vocab_db_bytes_with_wal(
                                    &bytes,
                                    wal_bytes.as_deref(),
                                ) {
                                    Ok(entries) => entries,
                                    Err(err) => {
                                        append_log(
                                            &log_lock,
                                            &log_path,
                                            &format!("Warning: couldn't parse vocab.db: {err:#}"),
                                        );
                                        Vec::new()
                                    }
                                }
                            }
                            None => Vec::new(),
                        };
                        emit(&events, Event::ReaderNotesLoaded { clippings, vocab });
                        Ok(())
                    }
                    UsbCommand::BackupDeviceSdrs => {
                        let backups_root = root.join("sdr-backups");
                        let events_prog = events.clone();
                        let summary = sdr_backup::backup_device_sdrs(
                            &mut device,
                            &backups_root,
                            move |msg, frac| {
                                emit(
                                    &events_prog,
                                    Event::TaskProgress {
                                        message: msg.to_owned(),
                                        progress: frac.clamp(0.0, 1.0),
                                    },
                                );
                            },
                        )?;
                        emit_connected_device(&events, device.info());
                        let all_backups = sdr_backup::list_sdr_backups(&backups_root);
                        emit(
                            &events,
                            Event::SdrBackupFinished {
                                summary,
                                all_backups,
                            },
                        );
                        Ok(())
                    }
                    UsbCommand::RestoreDeviceSdrs { backup_dir } => {
                        device.set_defer_sync(true);
                        let events_prog = events.clone();
                        let restore_res = sdr_backup::restore_device_sdrs(
                            &mut device,
                            &backup_dir,
                            move |msg, frac| {
                                emit(
                                    &events_prog,
                                    Event::TaskProgress {
                                        message: msg.to_owned(),
                                        progress: frac.clamp(0.0, 1.0),
                                    },
                                );
                            },
                        );
                        let flush_res = device.flush_writes();
                        device.set_defer_sync(false);
                        let (book_count, file_count) = restore_res?;
                        flush_res?;
                        emit_connected_device(&events, device.info());
                        emit(
                            &events,
                            Event::DeviceActionDone {
                                message: if file_count == 0 {
                                    "That backup did not contain any reading-state files to restore."
                                        .into()
                                } else {
                                    format!(
                                        "Restored reading state for {book_count} book{} ({file_count} file{}) onto your Kindle.",
                                        if book_count == 1 { "" } else { "s" },
                                        if file_count == 1 { "" } else { "s" },
                                    )
                                },
                            },
                        );
                        Ok(())
                    }
                    UsbCommand::ListDeviceBooks => {
                        let books = device.list_books()?;
                        let info = device.info();
                        let (free_bytes, total_bytes) = (info.free_bytes, info.total_bytes);
                        emit_connected_device(&events, info);
                        emit_device_books_batched(&events, books, free_bytes, total_bytes);
                        Ok(())
                    }
                    UsbCommand::DeleteDeviceBook { filename } => {
                        device.delete_book(&filename)?;
                        let books = device.list_books()?;
                        let info = device.info();
                        let (free_bytes, total_bytes) = (info.free_bytes, info.total_bytes);
                        emit_connected_device(&events, info);
                        emit_device_books_batched(&events, books, free_bytes, total_bytes);
                        emit(
                            &events,
                            Event::DeviceActionDone {
                                message: format!("Removed \"{filename}\" from your Kindle."),
                            },
                        );
                        Ok(())
                    }
                    UsbCommand::DeleteDeviceBooks { filenames } => {
                        let removed = device.delete_books(&filenames)?;
                        let books = device.list_books()?;
                        let info = device.info();
                        let (free_bytes, total_bytes) = (info.free_bytes, info.total_bytes);
                        emit_connected_device(&events, info);
                        emit_device_books_batched(&events, books, free_bytes, total_bytes);
                        emit(
                            &events,
                            Event::DeviceActionDone {
                                message: if removed == 1 {
                                    "Removed 1 book from your Kindle.".into()
                                } else {
                                    format!("Removed {removed} books from your Kindle.")
                                },
                            },
                        );
                        Ok(())
                    }
                    UsbCommand::CleanUpFinishedDeviceBooks { filenames } => {
                        let backups_root = root.join("sdr-backups");
                        let events_prog = events.clone();
                        let summary = sdr_backup::backup_device_sdrs(
                            &mut device,
                            &backups_root,
                            move |msg, frac| {
                                emit(
                                    &events_prog,
                                    Event::TaskProgress {
                                        message: format!("Backing up notes before cleanup: {msg}"),
                                        progress: (frac.clamp(0.0, 1.0)) * 0.65,
                                    },
                                );
                            },
                        )?;
                        let all_backups = sdr_backup::list_sdr_backups(&backups_root);
                        emit(
                            &events,
                            Event::SdrBackupFinished {
                                summary,
                                all_backups,
                            },
                        );
                        emit(
                            &events,
                            Event::TaskProgress {
                                message: format!("Removing {} finished book(s)…", filenames.len()),
                                progress: 0.80,
                            },
                        );
                        let removed = device.delete_books(&filenames)?;
                        let books = device.list_books()?;
                        let info = device.info();
                        let (free_bytes, total_bytes) = (info.free_bytes, info.total_bytes);
                        emit_connected_device(&events, info);
                        emit_device_books_batched(&events, books, free_bytes, total_bytes);
                        emit(
                            &events,
                            Event::DeviceActionDone {
                                message: if removed == 1 {
                                    "Backed up .sdr notes & removed 1 finished book from your Kindle.".into()
                                } else {
                                    format!(
                                        "Backed up .sdr notes & removed {removed} finished books from your Kindle."
                                    )
                                },
                            },
                        );
                        Ok(())
                    }
                    UsbCommand::UpdateDeviceBooksMetadata { options } => {
                        let events_cb = events.clone();
                        let report =
                            device.update_books_metadata_in_place(&options, move |done, total, name| {
                                emit(
                                    &events_cb,
                                    Event::TaskProgress {
                                        message: format!(
                                            "Updating metadata on Kindle ({done} of {total}): {name}"
                                        ),
                                        progress: done as f32 / total.max(1) as f32,
                                    },
                                );
                            })?;
                        let books = device.list_books()?;
                        let info = device.info();
                        let (free_bytes, total_bytes) = (info.free_bytes, info.total_bytes);
                        emit_connected_device(&events, info);
                        emit_device_books_batched(&events, books, free_bytes, total_bytes);
                        emit(&events, Event::DeviceMetadataUpdated { report });
                        Ok(())
                    }
                    UsbCommand::UpdateDeviceBooksMetadataBatch { patches } => {
                        let events_cb = events.clone();
                        let report = device.update_books_metadata_batch(
                            &patches,
                            move |done, total, name| {
                                emit(
                                    &events_cb,
                                    Event::TaskProgress {
                                        message: format!(
                                            "Auto-grouping series on Kindle ({done} of {total}): {name}"
                                        ),
                                        progress: done as f32 / total.max(1) as f32,
                                    },
                                );
                            },
                        )?;
                        let books = device.list_books()?;
                        let info = device.info();
                        let (free_bytes, total_bytes) = (info.free_bytes, info.total_bytes);
                        emit_connected_device(&events, info);
                        emit_device_books_batched(&events, books, free_bytes, total_bytes);
                        emit(&events, Event::DeviceMetadataUpdated { report });
                        Ok(())
                    }
                    UsbCommand::SwapDeviceBookCover {
                        documents_path,
                        cover_bytes,
                    } => {
                        emit(
                            &events,
                            Event::TaskProgress {
                                message: "Updating cover & lockscreen thumbnail on Kindle…".into(),
                                progress: 0.4,
                            },
                        );
                        let (cover_jpeg, meta) =
                            device.swap_book_cover_in_place(&documents_path, &cover_bytes)?;
                        emit_connected_device(&events, device.info());
                        emit(
                            &events,
                            Event::DeviceBookCoverSwapped {
                                documents_path,
                                cover_jpeg,
                                meta,
                            },
                        );
                        Ok(())
                    }
                    UsbCommand::PullDeviceBooksForReprocess { targets } => {
                        let dest_dir = root.join("device-reprocess");
                        let events_cb = events.clone();
                        let (books, errors) = device.download_books_for_reprocess(
                            &targets,
                            &dest_dir,
                            move |done, total, name| {
                                emit(
                                    &events_cb,
                                    Event::TaskProgress {
                                        message: format!(
                                            "Downloading from Kindle ({done} of {total}): {name}"
                                        ),
                                        progress: done as f32 / total.max(1) as f32,
                                    },
                                );
                            },
                        )?;
                        emit_connected_device(&events, device.info());
                        emit(
                            &events,
                            Event::DeviceBooksPulledForReprocess { books, errors },
                        );
                        Ok(())
                    }
                    UsbCommand::InstallDeviceFonts { paths } => {
                        let count = device.install_fonts(&paths)?;
                        emit_connected_device(&events, device.info());
                        emit(
                            &events,
                            Event::DeviceActionDone {
                                message: if count == 0 {
                                    "No new TTF/OTF fonts were installed (already on Kindle or unsupported)."
                                        .into()
                                } else {
                                    format!(
                                        "Installed {count} custom font{} into your Kindle fonts/ folder.",
                                        if count == 1 { "" } else { "s" }
                                    )
                                },
                            },
                        );
                        Ok(())
                    }
                    UsbCommand::ExtractDeviceClippings { dest_dir } => {
                        let Some(raw) = device.read_clippings_text()? else {
                            bail!(
                                "No My Clippings.txt file was found in your Kindle's documents/ folder."
                            );
                        };
                        let parsed = clippings::parse_clippings(&raw);
                        if parsed.is_empty() {
                            bail!("My Clippings.txt didn't contain any highlights or notes.");
                        }
                        clippings::export_clippings_to_dir(&parsed, &dest_dir)?;
                        let total_entries: usize = parsed.iter().map(|b| b.entries.len()).sum();
                        emit(
                            &events,
                            Event::ClippingsExported {
                                count: total_entries,
                                book_count: parsed.len(),
                                dest_dir,
                            },
                        );
                        Ok(())
                    }
                    UsbCommand::Copy(job) => {
                        let UsbCopyJob {
                            id,
                            folder,
                            output,
                            sha256,
                            bytes,
                            cached,
                            title,
                            author,
                            series,
                            folder_layout,
                            replace_documents_path,
                            cancel_flag,
                            _cancel_guard,
                        } = *job;
                        if cancel_flag.load(Ordering::Relaxed) {
                            emit(&events, Event::Cancelled { id });
                            return Ok(());
                        }
                        let copy_start = if cached { 0.03 } else { 0.70 };
                        let mut copy_last = copy_start;
                        if !device.info().connected {
                            emit(
                                &events,
                                Event::Progress {
                                    id: id.clone(),
                                    stage: Stage::Copying,
                                    message: "Connecting to Kindle over USB…".into(),
                                    progress: copy_start,
                                },
                            );
                        }
                        if let Err(err) = device.connect() {
                            if is_cancelled_error(&err, &cancel_flag) {
                                emit(&events, Event::Cancelled { id });
                                return Ok(());
                            }
                            return Err(err);
                        }
                        emit_connected_device(&events, device.info());
                        if cancel_flag.load(Ordering::Relaxed) {
                            emit(&events, Event::Cancelled { id });
                            return Ok(());
                        }
                        let copy_opts = CopyOptions {
                            folder_layout,
                            author: &author,
                            series: &series,
                            cancel: Some(cancel_flag.as_ref()),
                            replace_documents_path: replace_documents_path.as_deref(),
                        };
                        let receipt = {
                            let events_cb = events.clone();
                            let id_cb = id.clone();
                            let cancel_cb = Arc::clone(&cancel_flag);
                            match device.copy_with_options(
                                &output,
                                &sha256,
                                bytes,
                                &title,
                                copy_opts,
                                move |stage, message, fraction| {
                                    if cancel_cb.load(Ordering::Relaxed) {
                                        return;
                                    }
                                    let scaled = copy_start
                                        + (1.0 - copy_start) * fraction.clamp(0.0, 1.0);
                                    let clamped = scaled.max(copy_last).min(1.0);
                                    copy_last = clamped;
                                    emit(
                                        &events_cb,
                                        Event::Progress {
                                            id: id_cb.clone(),
                                            stage: Stage::from_label(stage),
                                            message: message.to_owned(),
                                            progress: clamped,
                                        },
                                    );
                                },
                            ) {
                                Ok(receipt) => receipt,
                                Err(err) if is_cancelled_error(&err, &cancel_flag) => {
                                    let kindles = scan_connected_kindles();
                                    emit_usb_state(&device, &kindles, &events, false);
                                    emit(&events, Event::Cancelled { id });
                                    return Ok(());
                                }
                                Err(err) => return Err(err),
                            }
                        };
                        let tmp_receipt = folder.join(format!(
                            "transfer.{}.tmp",
                            &Uuid::new_v4().simple().to_string()[..8]
                        ));
                        let receipt_bytes = serde_json::to_vec_pretty(&receipt)?;
                        let write_res = (|| -> std::io::Result<()> {
                            let mut file = fs::File::create(&tmp_receipt)?;
                            file.write_all(&receipt_bytes)?;
                            file.sync_all()?;
                            Ok(())
                        })();
                        if let Err(err) = write_res {
                            let _ = fs::remove_file(&tmp_receipt);
                            return Err(err.into());
                        }
                        if let Err(err) = crate::platform::replace_file(
                            &tmp_receipt,
                            &folder.join("transfer.json"),
                        ) {
                            let _ = fs::remove_file(&tmp_receipt);
                            return Err(err.into());
                        }

                        emit(&events, Event::Finished { id, copied: true });
                        Ok(())
                    }
                })();

                if let Err(error) = result {
                    append_log(
                        &log_lock,
                        &log_path,
                        &format!(
                            "Error during '{op_name}' (id={}): {error:#}",
                            book_id.as_deref().unwrap_or("")
                        ),
                    );
                    let kindles = scan_connected_kindles();
                    emit_usb_state(&device, &kindles, &events, false);
                    emit(
                        &events,
                        Event::Error {
                            id: book_id,
                            scope: error_scope,
                            message: error.to_string(),
                        },
                    );
                }
            }
            let _ = device.disconnect();
        })
        .ok();
    (tx, handle)
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
fn run_worker(ctx: WorkerContext) {
    let WorkerContext {
        root,
        device,
        requests,
        notify_tx,
        events,
        lookup_tx,
        log_lock,
        cancel_flags,
        preview,
    } = ctx;
    let log_path = root.join("engine.log");

    append_log(
        &log_lock,
        &log_path,
        &format!("Standalone Rust engine started (root={})", root.display()),
    );

    emit(&events, Event::Hello);

    let initial_kindles = scan_connected_kindles();
    emit_usb_state(&device, &initial_kindles, &events, false);
    let (_stop_tx, stop_rx) = unbounded::<()>();
    spawn_usb_watcher(initial_kindles, notify_tx, stop_rx);

    let (usb_tx, usb_handle) =
        spawn_usb_worker(root.clone(), device, events.clone(), Arc::clone(&log_lock));
    let send_usb = |cmd: UsbCommand| -> Result<()> {
        usb_tx
            .send(cmd)
            .map_err(|_| anyhow::anyhow!("The Kindle USB transfer worker is unavailable."))
    };

    while let Ok(request) = requests.recv() {
        if matches!(request, Request::Shutdown) {
            break;
        }

        let (op_name, book_id, error_scope): (&'static str, Option<String>, ErrorScope) =
            match &request {
                Request::Connect => ("connect", None, ErrorScope::Device),
                Request::Disconnect => ("disconnect", None, ErrorScope::Device),
                Request::UsbChanged => ("usb_changed", None, ErrorScope::Device),
                #[cfg(feature = "fake-ui")]
                Request::FakeSetPlugged(_) => ("fake_set_plugged", None, ErrorScope::Device),
                Request::Inspect { id, .. } => ("inspect", Some(id.clone()), ErrorScope::Book),
                Request::LookupMetadata { id, .. } => {
                    ("lookup_metadata", Some(id.clone()), ErrorScope::Metadata)
                }
                Request::FetchOpenLibraryCover { id, .. } => {
                    ("fetch_cover", Some(id.clone()), ErrorScope::Cover)
                }
                Request::Run { job, .. } => ("run", Some(job.id.clone()), ErrorScope::Book),
                Request::Cancel { id } => ("cancel", Some(id.clone()), ErrorScope::Book),
                Request::SearchMetadata { id, .. } => {
                    ("search_metadata", Some(id.clone()), ErrorScope::Metadata)
                }
                Request::FetchCoverCandidates { id, .. } => (
                    "fetch_cover_candidates",
                    Some(id.clone()),
                    ErrorScope::Cover,
                ),
                Request::ApplyCoverUrl { id, .. } => {
                    ("apply_cover_url", Some(id.clone()), ErrorScope::Cover)
                }
                Request::ApplyCoverBytes { id, .. } => {
                    ("apply_cover_bytes", Some(id.clone()), ErrorScope::Cover)
                }
                Request::SetComicPageAsCover { id, .. } => (
                    "set_comic_page_as_cover",
                    Some(id.clone()),
                    ErrorScope::Cover,
                ),
                Request::WriteMetadataSidecar { id, .. } => (
                    "write_metadata_sidecar",
                    Some(id.clone()),
                    ErrorScope::Sidecar,
                ),
                Request::SplitComicVolume { id, .. } => {
                    ("split_comic_volume", Some(id.clone()), ErrorScope::Split)
                }
                Request::InspectBookToc { id, .. } => {
                    ("inspect_book_toc", Some(id.clone()), ErrorScope::Toc)
                }
                Request::LoadClippingsAndVocab => {
                    ("load_clippings_and_vocab", None, ErrorScope::ReaderNotes)
                }
                Request::ExportVocab { .. } => ("export_vocab", None, ErrorScope::ReaderNotes),
                Request::ExportClippingsData { .. } => {
                    ("export_clippings_data", None, ErrorScope::ReaderNotes)
                }
                Request::BackupDeviceSdrs => ("backup_device_sdrs", None, ErrorScope::Sdr),
                Request::RestoreDeviceSdrs { .. } => ("restore_device_sdrs", None, ErrorScope::Sdr),
                Request::ListSdrBackups => ("list_sdr_backups", None, ErrorScope::Sdr),
                Request::ExportBook { id, .. } => ("export", Some(id.clone()), ErrorScope::Book),
                Request::ImportWebArticle { .. } => {
                    ("import_web_article", None, ErrorScope::UrlImport)
                }
                Request::MergeBooks { .. } => ("merge_books", None, ErrorScope::Merge),
                Request::PreviewComicPage { .. } => {
                    ("preview_comic_page", None, ErrorScope::General)
                }
                Request::PreviewBookPage { .. } => ("preview_book_page", None, ErrorScope::General),
                Request::ListDeviceBooks => ("list_device_books", None, ErrorScope::Device),
                Request::DeleteDeviceBook { .. } => {
                    ("delete_device_book", None, ErrorScope::Device)
                }
                Request::DeleteDeviceBooks { .. } => {
                    ("delete_device_books", None, ErrorScope::Device)
                }
                Request::CleanUpFinishedDeviceBooks { .. } => {
                    ("clean_up_finished_device_books", None, ErrorScope::Device)
                }
                Request::UpdateDeviceBooksMetadata { .. } => {
                    ("update_device_books_metadata", None, ErrorScope::Device)
                }
                Request::UpdateDeviceBooksMetadataBatch { .. } => (
                    "update_device_books_metadata_batch",
                    None,
                    ErrorScope::Device,
                ),
                Request::PreparePdocToEbokUpgrade { .. } => {
                    ("prepare_pdoc_to_ebok_upgrade", None, ErrorScope::Metadata)
                }
                Request::SwapDeviceBookCover { .. } => {
                    ("swap_device_book_cover", None, ErrorScope::Cover)
                }
                Request::PullDeviceBooksForReprocess { .. } => {
                    ("pull_device_books_for_reprocess", None, ErrorScope::Device)
                }
                Request::InstallDeviceFonts { .. } => {
                    ("install_device_fonts", None, ErrorScope::Device)
                }
                Request::ExtractDeviceClippings { .. } => {
                    ("extract_device_clippings", None, ErrorScope::Device)
                }
                Request::ScanCalibreLibrary { .. } => {
                    ("scan_calibre_library", None, ErrorScope::Calibre)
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
                | Request::ClearFinishedOnlineDownloads => ("online", None, ErrorScope::General),
                Request::Shutdown => unreachable!(),
            };

        let result: Result<()> = (|| match request {
            Request::Shutdown => Ok(()),
            #[cfg(feature = "fake-ui")]
            Request::FakeSetPlugged(_) => Ok(()),
            Request::Cancel { id } => {
                let map = cancel_flags
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(flag) = map.get(&id) {
                    flag.store(true, Ordering::Relaxed);
                }
                Ok(())
            }
            Request::UsbChanged => send_usb(UsbCommand::UsbChanged),
            Request::Connect => send_usb(UsbCommand::Connect),
            Request::Disconnect => send_usb(UsbCommand::Disconnect),
            Request::Inspect { id, source } => {
                Uuid::parse_str(&id).context("Invalid book identity.")?;
                let folder = root.join("books").join(&id);
                let info = inspect_source(&source, &folder)?;
                let should_lookup =
                    !info.title.trim().is_empty() && (info.isbn.is_empty() || info.asin.is_empty());
                let lookup_job = should_lookup.then(|| MetadataLookupJob {
                    id: id.clone(),
                    title: info.title.clone(),
                    author: info.author.clone(),
                    isbn: info.isbn.clone(),
                    asin: info.asin.clone(),
                });
                // Emit `Event::Inspected` before dispatching the background lookup so
                // `Event::MetadataLookedUp` can never overtake `Event::Inspected` on the channel.
                emit(
                    &events,
                    Event::Inspected {
                        id: id.clone(),
                        info,
                        lookup_started: lookup_job.is_some(),
                    },
                );
                if let Some(job) = lookup_job
                    && lookup_tx.send_blocking(job).is_err()
                {
                    emit(
                        &events,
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
                if lookup_tx
                    .send_blocking(MetadataLookupJob {
                        id: id.clone(),
                        title,
                        author,
                        isbn,
                        asin,
                    })
                    .is_err()
                {
                    emit(
                        &events,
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
                spawn_fetch_open_library_cover(&root, &events, id, isbn);
                Ok(())
            }
            Request::SearchMetadata {
                id,
                search_id,
                query,
            } => {
                spawn_search_metadata(&events, id, search_id, query);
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
                spawn_fetch_cover_candidates(&events, id, search_id, title, author, isbn, is_comic);
                Ok(())
            }
            Request::ApplyCoverUrl {
                id,
                url,
                crop_to_kindle,
            } => {
                spawn_apply_cover_url(&root, &events, id, url, crop_to_kindle);
                Ok(())
            }
            Request::ApplyCoverBytes {
                id,
                bytes,
                crop_to_kindle,
            } => {
                spawn_apply_cover_bytes(&root, &events, id, bytes, crop_to_kindle);
                Ok(())
            }
            Request::SetComicPageAsCover {
                id,
                source,
                page_index,
                crop_to_kindle,
            } => {
                spawn_set_comic_page_as_cover(
                    &root,
                    &events,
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
                spawn_write_metadata_sidecar(&events, id, source, is_comic, meta);
                Ok(())
            }
            Request::InspectBookToc { id, source } => {
                spawn_inspect_book_toc(&events, id, source);
                Ok(())
            }
            Request::ExportVocab { entries, dest_dir } => {
                spawn_export_vocab(&events, entries, dest_dir);
                Ok(())
            }
            Request::ExportClippingsData { books, dest_dir } => {
                spawn_export_clippings_data(&events, books, dest_dir);
                Ok(())
            }
            Request::ListSdrBackups => {
                spawn_list_sdr_backups(&root, &events);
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
            } => {
                let Some((cancel_flag, cancel_guard)) = acquire_cancel_flag(&cancel_flags, &id)
                else {
                    emit(&events, Event::Cancelled { id });
                    return Ok(());
                };
                let events_bg = events.clone();
                let log_lock_bg = Arc::clone(&log_lock);
                let log_path_bg = log_path.clone();
                std::thread::Builder::new()
                    .name("kindle-thing-split".into())
                    .spawn(move || {
                        let _cancel_guard = cancel_guard;
                        let mut split_throttler = progress::ProgressThrottler::default_cadence();
                        let events_split = events_bg.clone();
                        match splitter::split_comic_into_cbz_volumes(
                            &source,
                            &dest_dir,
                            &base_name,
                            mode,
                            trim_leading,
                            trim_trailing,
                            Some(cancel_flag.as_ref()),
                            move |done, total| {
                                if split_throttler.should_emit(done, total.max(1)) {
                                    emit(
                                        &events_split,
                                        Event::TaskProgress {
                                            message: format!(
                                                "Splitting comic volume · page {done} of {}",
                                                total.max(done)
                                            ),
                                            progress: (done as f32 / total.max(1) as f32)
                                                .clamp(0.0, 1.0),
                                        },
                                    );
                                }
                            },
                        ) {
                            Ok(split) => {
                                emit(
                                    &events_bg,
                                    Event::SplitFinished {
                                        id,
                                        output_paths: split.output_paths,
                                        part_page_counts: split.part_page_counts,
                                    },
                                );
                            }
                            Err(err) if is_cancelled_error(&err, &cancel_flag) => {
                                emit(&events_bg, Event::Cancelled { id });
                            }
                            Err(err) => {
                                append_log(
                                    &log_lock_bg,
                                    &log_path_bg,
                                    &format!(
                                        "Error during 'split_comic_volume' (id={id}): {err:#}"
                                    ),
                                );
                                emit(
                                    &events_bg,
                                    Event::Error {
                                        id: Some(id),
                                        scope: ErrorScope::Split,
                                        message: err.to_string(),
                                    },
                                );
                            }
                        }
                    })
                    .context("Couldn't start comic volume splitter thread.")?;
                Ok(())
            }
            Request::LoadClippingsAndVocab => send_usb(UsbCommand::LoadClippingsAndVocab),
            Request::BackupDeviceSdrs => send_usb(UsbCommand::BackupDeviceSdrs),
            Request::RestoreDeviceSdrs { backup_dir } => {
                send_usb(UsbCommand::RestoreDeviceSdrs { backup_dir })
            }
            Request::ExportBook {
                id,
                output,
                dest_dir,
                title,
            } => {
                let events_bg = events.clone();
                let log_lock_bg = Arc::clone(&log_lock);
                let log_path_bg = log_path.clone();
                std::thread::Builder::new()
                    .name("kindle-thing-export".into())
                    .spawn(
                        move || match export_book_bundle(&output, &dest_dir, &title) {
                            Ok(exported_path) => {
                                emit(&events_bg, Event::ExportFinished { exported_path });
                            }
                            Err(err) => {
                                append_log(
                                    &log_lock_bg,
                                    &log_path_bg,
                                    &format!("Error during 'export' (id={id}): {err:#}"),
                                );
                                emit(
                                    &events_bg,
                                    Event::Error {
                                        id: Some(id),
                                        scope: ErrorScope::Book,
                                        message: err.to_string(),
                                    },
                                );
                            }
                        },
                    )
                    .context("Couldn't start book export thread.")?;
                Ok(())
            }
            Request::ImportWebArticle { url } => {
                let events_bg = events.clone();
                let staging_dir = root.join("staged");
                let _ = std::thread::Builder::new()
                    .name("kindle-thing-web".into())
                    .spawn(move || {
                        let res = (|| -> Result<(PathBuf, String)> {
                            let events_web = events_bg.clone();
                            let book =
                                web_article::fetch_web_article_as_book(&url, move |msg, frac| {
                                    emit(
                                        &events_web,
                                        Event::TaskProgress {
                                            message: msg.to_owned(),
                                            progress: (0.90 * frac.clamp(0.0, 1.0)),
                                        },
                                    );
                                })?;
                            emit(
                                &events_bg,
                                Event::TaskProgress {
                                    message: "Packaging web article as EPUB…".into(),
                                    progress: 0.94,
                                },
                            );
                            fs::create_dir_all(&staging_dir)?;
                            let slug: String = book
                                .title
                                .chars()
                                .map(|c| {
                                    if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_') {
                                        c
                                    } else {
                                        '_'
                                    }
                                })
                                .collect::<String>()
                                .trim()
                                .chars()
                                .take(64)
                                .collect();
                            let fname = format!(
                                "{}-{}.epub",
                                if slug.is_empty() { "Article" } else { &slug },
                                &Uuid::new_v4().simple().to_string()[..6]
                            );
                            let dest = staging_dir.join(fname);
                            doc_formats::write_normalized_book_as_epub(&book, &dest, "", "")?;
                            Ok((dest, format!("Imported web article \"{}\".", book.title)))
                        })();
                        match res {
                            Ok((path, notice)) => {
                                emit(&events_bg, Event::StagedSourceReady { path, notice });
                            }
                            Err(err) => {
                                emit(
                                    &events_bg,
                                    Event::Error {
                                        id: None,
                                        scope: ErrorScope::UrlImport,
                                        message: err.to_string(),
                                    },
                                );
                            }
                        }
                    });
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
                let events_bg = events.clone();
                let staging_dir = root.join("staged");
                let _ = std::thread::Builder::new()
                    .name("kindle-thing-merge".into())
                    .spawn(move || {
                        let res = (|| -> Result<(PathBuf, String)> {
                            fs::create_dir_all(&staging_dir)?;
                            let slug: String = title
                                .chars()
                                .map(|c| {
                                    if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_') {
                                        c
                                    } else {
                                        '_'
                                    }
                                })
                                .collect::<String>()
                                .trim()
                                .chars()
                                .take(64)
                                .collect();
                            let stem = if slug.is_empty() {
                                "Merged Volume"
                            } else {
                                &slug
                            };
                            let uid = &Uuid::new_v4().simple().to_string()[..6];
                            if is_comic {
                                let dest = staging_dir.join(format!("{stem}-{uid}.cbz"));
                                let events_merge = events_bg.clone();
                                let pages = merger::merge_comic_chapters_to_cbz(
                                    &paths,
                                    &dest,
                                    &title,
                                    &author,
                                    (!series.trim().is_empty()).then_some(series.as_str()),
                                    (!volume.trim().is_empty()).then_some(volume.as_str()),
                                    &direction,
                                    move |msg, frac| {
                                        emit(
                                            &events_merge,
                                            Event::TaskProgress {
                                                message: msg.to_owned(),
                                                progress: frac.clamp(0.0, 1.0),
                                            },
                                        );
                                    },
                                )?;
                                Ok((
                                    dest,
                                    format!(
                                        "Merged {} comic chapters ({pages} pages) into \"{}\".",
                                        paths.len(),
                                        title
                                    ),
                                ))
                            } else {
                                let dest = staging_dir.join(format!("{stem}-{uid}.epub"));
                                let events_merge = events_bg.clone();
                                let chs = merger::merge_documents_to_epub(
                                    &paths,
                                    &dest,
                                    &title,
                                    &author,
                                    move |msg, frac| {
                                        emit(
                                            &events_merge,
                                            Event::TaskProgress {
                                                message: msg.to_owned(),
                                                progress: frac.clamp(0.0, 1.0),
                                            },
                                        );
                                    },
                                )?;
                                Ok((
                                    dest,
                                    format!(
                                        "Merged {} documents ({chs} chapters) into \"{}\".",
                                        paths.len(),
                                        title
                                    ),
                                ))
                            }
                        })();
                        match res {
                            Ok((path, notice)) => {
                                emit(&events_bg, Event::StagedSourceReady { path, notice });
                            }
                            Err(err) => {
                                emit(
                                    &events_bg,
                                    Event::Error {
                                        id: None,
                                        scope: ErrorScope::Merge,
                                        message: err.to_string(),
                                    },
                                );
                            }
                        }
                    });
                Ok(())
            }
            Request::PreviewComicPage {
                book_id,
                request_id,
                source,
                request,
            } => {
                preview.submit(PreviewJob::Comic {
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
                preview.submit(PreviewJob::Book {
                    book_id,
                    request_id,
                    source,
                    request,
                });
                Ok(())
            }
            Request::ListDeviceBooks => send_usb(UsbCommand::ListDeviceBooks),
            Request::DeleteDeviceBook { filename } => {
                send_usb(UsbCommand::DeleteDeviceBook { filename })
            }
            Request::DeleteDeviceBooks { filenames } => {
                send_usb(UsbCommand::DeleteDeviceBooks { filenames })
            }
            Request::CleanUpFinishedDeviceBooks { filenames } => {
                send_usb(UsbCommand::CleanUpFinishedDeviceBooks { filenames })
            }
            Request::UpdateDeviceBooksMetadata { options } => {
                send_usb(UsbCommand::UpdateDeviceBooksMetadata {
                    options: Box::new(options),
                })
            }
            Request::UpdateDeviceBooksMetadataBatch { patches } => {
                send_usb(UsbCommand::UpdateDeviceBooksMetadataBatch { patches })
            }
            Request::PreparePdocToEbokUpgrade {
                request_id,
                books,
                target_paths,
                local_hints,
            } => {
                spawn_prepare_pdoc_to_ebok_upgrade(
                    &events,
                    request_id,
                    books,
                    target_paths,
                    local_hints,
                    None,
                );
                Ok(())
            }
            Request::SwapDeviceBookCover {
                documents_path,
                cover_bytes,
            } => send_usb(UsbCommand::SwapDeviceBookCover {
                documents_path,
                cover_bytes,
            }),
            Request::PullDeviceBooksForReprocess { targets } => {
                send_usb(UsbCommand::PullDeviceBooksForReprocess { targets })
            }
            Request::InstallDeviceFonts { paths } => {
                send_usb(UsbCommand::InstallDeviceFonts { paths })
            }
            Request::ExtractDeviceClippings { dest_dir } => {
                send_usb(UsbCommand::ExtractDeviceClippings { dest_dir })
            }
            Request::ScanCalibreLibrary {
                scan_id,
                root: lib_root,
            } => {
                spawn_scan_calibre_library(&events, scan_id, lib_root);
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
            } => {
                Uuid::parse_str(&job.id).context("Invalid book identity.")?;
                let id = job.id.clone();
                let Some((cancel_flag, cancel_guard)) = acquire_cancel_flag(&cancel_flags, &id)
                else {
                    emit(&events, Event::Cancelled { id });
                    return Ok(());
                };
                let folder = root.join("books").join(&id);
                let mut last_progress = 0.0f32;
                let result = {
                    let events_cb = events.clone();
                    let id_cb = id.clone();
                    let cancel_cb = Arc::clone(&cancel_flag);
                    let mut emit_convert = move |stage: &str, message: &str, fraction: f32| {
                        if cancel_cb.load(Ordering::Relaxed) {
                            return;
                        }
                        let (out_stage, out_msg, scaled) = if copy {
                            if stage == "ready" && message.starts_with("Using already converted") {
                                (
                                    Stage::Copying,
                                    "Using converted book · preparing copy…",
                                    0.03,
                                )
                            } else {
                                (
                                    Stage::from_label(stage),
                                    message,
                                    0.70 * fraction.clamp(0.0, 1.0),
                                )
                            }
                        } else {
                            (Stage::from_label(stage), message, fraction.clamp(0.0, 1.0))
                        };
                        let clamped = scaled.max(last_progress).min(1.0);
                        last_progress = clamped;
                        emit(
                            &events_cb,
                            Event::Progress {
                                id: id_cb.clone(),
                                stage: out_stage,
                                message: out_msg.to_owned(),
                                progress: clamped,
                            },
                        );
                    };
                    match convert_cancellable(
                        &job,
                        &folder,
                        Some(cancel_flag.as_ref()),
                        &mut emit_convert,
                    ) {
                        Ok(res) => res,
                        Err(err) if is_cancelled_error(&err, &cancel_flag) => {
                            emit(&events, Event::Cancelled { id });
                            return Ok(());
                        }
                        Err(err) => return Err(err),
                    }
                };
                emit(
                    &events,
                    Event::Converted {
                        id: id.clone(),
                        output: PathBuf::from(&result.output),
                        bytes: result.bytes,
                        cover: result
                            .cover
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .map(PathBuf::from),
                    },
                );

                if cancel_flag.load(Ordering::Relaxed) {
                    emit(&events, Event::Cancelled { id });
                    return Ok(());
                }

                if copy {
                    // Hand off to the dedicated bounded USB copy worker while keeping
                    // `cancel_guard` alive until the USB transfer finishes or is cancelled,
                    // so Book N+1 can start converting immediately on all CPU cores.
                    send_usb(UsbCommand::Copy(Box::new(UsbCopyJob {
                        id,
                        folder,
                        output: PathBuf::from(result.output),
                        sha256: result.sha256,
                        bytes: result.bytes,
                        cached: result.cached,
                        title: result.title,
                        author: job.author,
                        series: job.series,
                        folder_layout,
                        replace_documents_path: job.replace_documents_path,
                        cancel_flag,
                        _cancel_guard: cancel_guard,
                    })))?;
                } else {
                    drop(cancel_guard);
                    emit(&events, Event::Finished { id, copied: false });
                }
                #[cfg(not(test))]
                {
                    gpu::release_idle_buffers();
                    crate::platform::release_unused_heap_memory();
                }
                Ok(())
            }
        })();

        if let Err(error) = result {
            append_log(
                &log_lock,
                &log_path,
                &format!(
                    "Error during '{op_name}' (id={}): {error:#}",
                    book_id.as_deref().unwrap_or("")
                ),
            );
            emit(
                &events,
                Event::Error {
                    id: book_id,
                    scope: error_scope,
                    message: error.to_string(),
                },
            );
        }
    }

    preview.close();
    drop(usb_tx);
    if let Some(handle) = usb_handle {
        let _ = handle.join();
    }
    emit(&events, Event::Closed);
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
pub fn app_data() -> Result<PathBuf> {
    if let Some(root) = std::env::var_os("KINDLE_THING_DATA") {
        if root.is_empty() {
            bail!("KINDLE_THING_DATA must not be empty");
        }
        return Ok(PathBuf::from(root));
    }
    directories::ProjectDirs::from("com", "kindlething", "KindleThing")
        .map(|dirs| dirs.data_local_dir().to_path_buf())
        .context("Couldn't locate the application data directory.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{
        books::{ConvertJob, convert, inspect_source},
        device::{DeviceSession, KindleDevice},
        images::{image_paths, prepare_pages},
        kfx::validate_comic,
    };
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    fn fixtures_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures")
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kindle-thing-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn copy_dir(src: &Path, dst: &Path) {
        fs::create_dir_all(dst).unwrap();
        for entry in fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let target = dst.join(entry.file_name());
            if path.is_dir() {
                copy_dir(&path, &target);
            } else {
                fs::copy(&path, &target).unwrap();
            }
        }
    }

    #[test]
    fn natural_order_ignores_hidden_files() {
        let root = temp_dir("nat");
        let comic = root.join("comic");
        copy_dir(&fixtures_dir().join("comic-pages"), &comic);
        fs::copy(comic.join("page-1.jpg"), comic.join(".hidden.jpg")).unwrap();
        let names: Vec<String> = image_paths(&comic)
            .unwrap()
            .into_iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["page-1.jpg", "page-2.jpg", "page-10.jpg"]);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_cannot_escape_selected_folder() {
        let root = temp_dir("symlink");
        let comic = root.join("comic");
        copy_dir(&fixtures_dir().join("comic-pages"), &comic);
        std::os::unix::fs::symlink(
            fixtures_dir().join("comic-pages/page-1.jpg"),
            comic.join("outside.jpg"),
        )
        .unwrap();
        let err = image_paths(&comic).unwrap_err().to_string();
        assert!(err.contains("outside"), "unexpected error: {err}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn compression_preserves_color_dimensions_and_originals() {
        let root = temp_dir("compress");
        let comic = root.join("comic");
        copy_dir(&fixtures_dir().join("comic-pages"), &comic);
        let paths = image_paths(&comic).unwrap();
        let before: Vec<Vec<u8>> = paths.iter().map(|p| fs::read(p).unwrap()).collect();

        let pages = prepare_pages(&paths, true, |_, _| {}).unwrap();
        let dims: Vec<(u32, u32)> = pages.iter().map(|p| (p.width, p.height)).collect();
        assert_eq!(dims, vec![(1200, 1600), (1200, 1600), (2400, 1600)]);
        assert!(pages[0].color);
        assert!(!pages[1].color);
        let out_total: u64 = pages.iter().map(|p| p.bytes).sum();
        let src_total: u64 = pages.iter().map(|p| p.source_bytes).sum();
        assert!(
            out_total < src_total,
            "expected compression: {out_total} < {src_total}"
        );
        let after: Vec<Vec<u8>> = paths.iter().map(|p| fs::read(p).unwrap()).collect();
        assert_eq!(before, after);
        for page in &pages {
            assert!(page.psnr >= 33.0, "psnr was {}", page.psnr);
            let bytes = page.blob.read_bytes().unwrap();
            let img = image::load_from_memory(&bytes).unwrap();
            assert_eq!((img.width(), img.height()), (page.width, page.height));
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn keep_original_jpegs_is_byte_exact() {
        let root = temp_dir("exact");
        let comic = root.join("comic");
        copy_dir(&fixtures_dir().join("comic-pages"), &comic);
        let paths = image_paths(&comic).unwrap();
        let originals: Vec<Vec<u8>> = paths.iter().map(|p| fs::read(p).unwrap()).collect();
        let pages = prepare_pages(&paths, false, |_, _| {}).unwrap();
        for (page, orig) in pages.iter().zip(originals.iter()) {
            assert_eq!(&page.blob.read_bytes().unwrap(), orig);
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn kfx_round_trip_both_directions_and_order_rejection() {
        let root = temp_dir("kfx-rt");
        let comic = root.join("comic");
        copy_dir(&fixtures_dir().join("comic-pages"), &comic);
        let job_id = Uuid::new_v4().to_string();

        for direction in ["rtl", "ltr"] {
            let job = ConvertJob {
                id: job_id.clone(),
                source: comic.clone(),
                title: "Original comic – test".into(),
                author: "Test Author".into(),
                direction: direction.into(),
                compress: true,
                ..Default::default()
            };
            let res = convert(&job, &root.join("output"), |_, _, _| {}).unwrap();
            let verify_pages =
                prepare_pages(&image_paths(&comic).unwrap(), true, |_, _| {}).unwrap();
            assert!(
                validate_comic(Path::new(&res.output), &verify_pages, &job.title, direction)
                    .is_ok()
            );

            let wrong_dir = if direction == "rtl" { "ltr" } else { "rtl" };
            let err = validate_comic(Path::new(&res.output), &verify_pages, &job.title, wrong_dir)
                .unwrap_err()
                .to_string();
            assert!(err.contains("direction"), "unexpected: {err}");

            let reversed: Vec<_> = verify_pages.into_iter().rev().collect();
            let err = validate_comic(Path::new(&res.output), &reversed, &job.title, direction)
                .unwrap_err()
                .to_string();
            assert!(err.contains("out of order"), "unexpected: {err}");
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn cache_reuse_corruption_repair_source_change_and_broken_page() {
        let root = temp_dir("cache");
        let comic = root.join("comic");
        copy_dir(&fixtures_dir().join("comic-pages"), &comic);
        let out_dir = root.join("output");
        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: comic.clone(),
            title: "Cache Test".into(),
            author: String::new(),
            direction: "rtl".into(),
            compress: true,
            ..Default::default()
        };

        let first = convert(&job, &out_dir, |_, _, _| {}).unwrap();
        let output = PathBuf::from(&first.output);
        let mtime = fs::metadata(&output).unwrap().modified().unwrap();
        let second = convert(&job, &out_dir, |_, _, _| {}).unwrap();
        assert_eq!(second.sha256, first.sha256);
        assert!(second.cached);
        assert_eq!(fs::metadata(&output).unwrap().modified().unwrap(), mtime);

        // Corrupt output -> automatically rebuilt
        fs::write(&output, b"corrupted").unwrap();
        let repaired = convert(&job, &out_dir, |_, _, _| {}).unwrap();
        assert!(repaired.validated);
        assert!(!repaired.cached);
        assert_eq!(fs::metadata(&output).unwrap().len(), repaired.bytes);
        assert_eq!(repaired.sha256, first.sha256);

        // Damaged manifest -> automatically rebuilt
        fs::write(out_dir.join("manifest.json"), "{broken").unwrap();
        assert!(convert(&job, &out_dir, |_, _, _| {}).unwrap().validated);

        // New source page -> invalidates cache
        fs::copy(comic.join("page-2.jpg"), comic.join("page-3.jpg")).unwrap();
        let added = convert(&job, &out_dir, |_, _, _| {}).unwrap();
        assert_ne!(added.fingerprint, first.fingerprint);
        assert_eq!(added.pages, 4);

        // Source modified mid-conversion -> rejected
        let mid_dir = root.join("mid-output");
        let comic_clone = comic.clone();
        let err = convert(&job, &mid_dir, move |_, message, _| {
            if message.starts_with("Building the comic") {
                let _ = fs::copy(
                    comic_clone.join("page-2.jpg"),
                    comic_clone.join("page-4.jpg"),
                );
            }
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("source changed"), "unexpected: {err}");
        assert!(!mid_dir.join("book.kfx").exists());

        // Broken page -> rejected with no output
        let broken_dir = root.join("broken-output");
        fs::write(comic.join("page-2.jpg"), b"broken jpeg").unwrap();
        assert!(convert(&job, &broken_dir, |_, _, _| {}).is_err());
        assert!(!broken_dir.join("book.kfx").exists());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn inspects_epub_metadata_and_cover() {
        let root = temp_dir("epub");
        let info = inspect_source(&fixtures_dir().join("ordinary-book.epub"), &root).unwrap();
        assert_eq!(info.kind, "book");
        assert_eq!(info.title, "A Small Book for Kindle Thing");
        assert_eq!(info.author, "Kindle Thing");
        assert!(!info.cover.is_empty());
        assert!(Path::new(&info.cover).is_file());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn epub_converts_to_validated_kfx_standalone() {
        let root = temp_dir("epub-kfx");
        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: fixtures_dir().join("ordinary-book.epub"),
            title: "Custom Title for Kindle".into(),
            author: "Author One; Author Two".into(),
            direction: "ltr".into(),
            compress: true,
            ..Default::default()
        };
        let res = convert(&job, &root.join("out"), |_, _, _| {}).unwrap();
        assert!(res.validated);
        let kfx =
            crate::engine::kfx::KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
        let meta = kfx.extract_metadata();
        assert_eq!(meta.title, "Custom Title for Kindle");
        assert_eq!(meta.authors, vec!["Author One", "Author Two"]);
        assert_eq!(meta.cde_content_type, "PDOC");
        assert!(kfx.extract_cover_bytes().is_some());

        // Also test inspecting the generated .kfx directly
        let inspected = inspect_source(Path::new(&res.output), &root.join("re-inspect")).unwrap();
        assert_eq!(inspected.title, "Custom Title for Kindle");
        assert_eq!(inspected.author, "Author One; Author Two");
        assert!(!inspected.cover.is_empty());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn bw_levels_makes_washed_out_blacks_true_black_and_preserves_color_accents() {
        use crate::engine::images::{auto_level_bw, is_bw_page};
        use image::{Rgb, RgbImage};

        // 1. Washed-out B&W scan with slight warm tint (RGB noise +-4, black floor ~24, paper ~244)
        let mut scan = RgbImage::from_pixel(200, 200, Rgb([244, 243, 240]));
        for y in 20..80 {
            for x in 20..80 {
                scan.put_pixel(x, y, Rgb([24, 25, 22]));
            }
        }
        for y in 100..150 {
            for x in 20..180 {
                scan.put_pixel(x, y, Rgb([130, 129, 131]));
            }
        }
        assert!(
            is_bw_page(&scan),
            "slightly tinted B&W scan should classify as B&W"
        );

        let mut luma: Vec<u8> = scan.pixels().map(|p| p.0[0]).collect();
        assert!(auto_level_bw(&mut luma));
        // Dark ink became true black (0), paper became pure white (255), midtones preserved
        assert_eq!(luma[20 * 200 + 20], 0);
        assert_eq!(luma[0], 255);
        let mid = luma[110 * 200 + 50];
        assert!(
            (100..=150).contains(&mid),
            "midtone unexpectedly shifted to {mid}"
        );

        // 2. Page with a small red accent (~1% of pixels) MUST remain color!
        let mut accented = scan.clone();
        for y in 0..20 {
            for x in 0..20 {
                accented.put_pixel(x, y, Rgb([220, 30, 30]));
            }
        }
        assert!(
            !is_bw_page(&accented),
            "page with small red accent must stay color"
        );
    }

    #[test]
    fn pure_rust_rich_epub_compiles_with_formatting_links_lists_images_and_toc() {
        use std::io::Write;
        let root = temp_dir("rich-epub");
        let epub = root.join("rich.epub");
        {
            let f = fs::File::create(&epub).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let deflated = zip::write::SimpleFileOptions::default();

            z.start_file("mimetype", stored).unwrap();
            z.write_all(b"application/epub+zip").unwrap();
            z.start_file("META-INF/container.xml", deflated).unwrap();
            z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
            z.start_file("OEBPS/content.opf", deflated).unwrap();
            z.write_all(br#"<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">rich-rust</dc:identifier><dc:title>Rich Rust Book</dc:title><dc:creator>Rust Author</dc:creator><dc:language>en</dc:language></metadata><manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="css" href="style.css" media-type="text/css"/><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/><item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/><item id="cover" href="cover.jpg" media-type="image/jpeg" properties="cover-image"/></manifest><spine><itemref idref="ch1"/><itemref idref="ch2"/></spine></package>"#).unwrap();
            z.start_file("OEBPS/style.css", deflated).unwrap();
            z.write_all(b"p { text-indent: 1.5em; } .center { text-align: center; text-indent: 0; } blockquote { font-style: italic; }").unwrap();
            z.start_file("OEBPS/nav.xhtml", deflated).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="ch1.xhtml">Chapter One</a></li><li><a href="ch2.xhtml">Chapter Two</a></li></ol></nav></body></html>"#).unwrap();
            z.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><head><link rel="stylesheet" href="style.css"/></head><body><h1 id="top">Chapter One</h1><p>Normal with <em>italic</em>, <strong>bold</strong>, <b><i>both</i></b>, <u>under</u>, <s>strike</s>, x<sup>2</sup>, H<sub>2</sub>O, <code>code()</code>, <a href="ch2.xhtml#n1">internal</a> and <a href="https://example.com">external</a>.</p><p class="center">Centered<br/>line</p><blockquote><p>Quoted text.</p></blockquote><hr/><ul><li>Bullet A</li><li>Bullet B</li></ul><ol><li>Num 1</li><li>Num 2</li></ol><pre>pre  line 1
pre  line 2</pre><p><img src="cover.jpg" alt="pic"/></p></body></html>"#).unwrap();
            z.start_file("OEBPS/ch2.xhtml", deflated).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><head><link rel="stylesheet" href="style.css"/></head><body><h2>Chapter Two</h2><p id="n1">Back to <a href="ch1.xhtml#top">top</a>.</p></body></html>"#).unwrap();
            z.start_file("OEBPS/cover.jpg", deflated).unwrap();
            z.write_all(&fs::read(fixtures_dir().join("comic-pages/page-1.jpg")).unwrap())
                .unwrap();
            z.finish().unwrap();
        }

        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: epub,
            title: "Rich Rust Book".into(),
            author: "Rust Author".into(),
            direction: "ltr".into(),
            compress: true,
            ..Default::default()
        };
        let res = convert(&job, &root.join("out"), |_, _, _| {}).unwrap();
        assert!(res.validated);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn adversarial_rtl_nested_lists_tables_mixed_divs_and_emoji_offsets() {
        use crate::engine::ion::IonValue;
        use crate::engine::kfx::{EntityPayload, KfxContainer};
        use std::io::Write;

        let root = temp_dir("adversarial-epub");
        let epub = root.join("adversarial.epub");
        {
            let f = fs::File::create(&epub).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let deflated = zip::write::SimpleFileOptions::default();

            z.start_file("mimetype", stored).unwrap();
            z.write_all(b"application/epub+zip").unwrap();
            z.start_file("META-INF/container.xml", deflated).unwrap();
            z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
            z.start_file("OEBPS/content.opf", deflated).unwrap();
            z.write_all(r#"<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">adv-1</dc:identifier><dc:title>日本語と絵文字テスト</dc:title><dc:creator>夏目漱石</dc:creator><dc:language>ja</dc:language></metadata><manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine page-progression-direction="rtl"><itemref idref="ch1"/></spine></package>"#.as_bytes()).unwrap();
            z.start_file("OEBPS/nav.xhtml", deflated).unwrap();
            z.write_all(r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="ch1.xhtml#target-a">第一章</a></li></ol></nav></body></html>"#.as_bytes()).unwrap();
            z.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
            z.write_all("\u{feff}<html xmlns=\"http://www.w3.org/1999/xhtml\"><body><a id=\"target-a\"></a><h1>第一章</h1><p>Emoji test 📚✨ <em>after emoji</em> and <strong>bold</strong>.</p><ul><li>Outer one<ul><li>Inner A</li><li>Inner B</li></ul></li><li>Outer two</li></ul><table><tr><td>Cell A</td><td><em>Cell B</em></td></tr><tr><td></td><td><a href=\"#target-a\">Jump top</a></td></tr></table><div>Bare leading text with <em>emphasis</em> inside div.<p>Middle paragraph.</p>Bare trailing <strong>bold text</strong> after paragraph.</div><p><img src=\"missing.png\" alt=\"missing\"/></p></body></html>".as_bytes()).unwrap();
            z.finish().unwrap();
        }

        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: epub,
            title: "日本語と絵文字テスト".into(),
            author: "夏目漱石".into(),
            direction: "rtl".into(),
            compress: true,
            ..Default::default()
        };
        let res = convert(&job, &root.join("out"), |_, _, _| {}).unwrap();
        assert!(res.validated);

        let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
        // Verify Japanese vertical RTL document_data & content_features
        let doc_data = kfx.root_ion(538).expect("missing $538 document_data");
        assert_eq!(doc_data.field(560).and_then(IonValue::as_symbol), Some(559));
        assert_eq!(doc_data.field(192).and_then(IonValue::as_symbol), Some(376));

        let features = kfx
            .root_ion(585)
            .and_then(|f| f.field(590))
            .and_then(IonValue::as_list)
            .expect("missing $585 features");
        let feature_names: Vec<&str> = features
            .iter()
            .filter_map(|f| f.field(492).and_then(IonValue::as_str))
            .collect();
        assert!(feature_names.contains(&"yj_table"));
        assert!(feature_names.contains(&"yj_table_viewer"));
        assert!(feature_names.contains(&"jpvertical-reflow-language"));

        // Verify all text strings & emoji/mixed-div style events
        let mut texts = Vec::new();
        for ent in &kfx.entities {
            if ent.ftype == 145
                && let EntityPayload::Ion(v) = &ent.payload
                && let Some(list) = v.field(146).and_then(IonValue::as_list)
            {
                for item in list {
                    if let Some(s) = item.as_str() {
                        texts.push(s.to_owned());
                    }
                }
            }
        }
        assert_eq!(
            texts,
            vec![
                "第一章",
                "Emoji test 📚✨ after emoji and bold.",
                "Outer one",
                "Inner A",
                "Inner B",
                "Outer two",
                "Cell A",
                "Cell B",
                "Jump top",
                "Bare leading text with emphasis inside div.",
                "Middle paragraph.",
                "Bare trailing bold text after paragraph.",
            ]
        );

        fn walk_story_counts(
            val: &IonValue,
            lists: &mut usize,
            tables: &mut usize,
            events: &mut Vec<(i128, i128, bool, bool)>,
        ) {
            if let Some(fields) = val.as_struct() {
                if let Some(t) = val.field(159).and_then(IonValue::as_symbol) {
                    if t == 276 {
                        *lists += 1;
                    } else if t == 278 {
                        *tables += 1;
                    }
                }
                if let Some(ev_list) = val.field(142).and_then(IonValue::as_list) {
                    for ev in ev_list {
                        let off = ev.field(143).and_then(IonValue::as_i64).unwrap_or(0) as i128;
                        let len = ev.field(144).and_then(IonValue::as_i64).unwrap_or(0) as i128;
                        events.push((off, len, ev.field(157).is_some(), ev.field(179).is_some()));
                    }
                }
                for (_, v) in fields {
                    walk_story_counts(v, lists, tables, events);
                }
            } else if let Some(items) = val.as_list() {
                for item in items {
                    walk_story_counts(item, lists, tables, events);
                }
            }
        }
        let mut lists = 0;
        let mut tables = 0;
        let mut style_events = Vec::new();
        for ent in &kfx.entities {
            if ent.ftype == 259
                && let EntityPayload::Ion(v) = &ent.payload
            {
                walk_story_counts(v, &mut lists, &mut tables, &mut style_events);
            }
        }
        assert_eq!(lists, 2, "nested <ul> must produce 2 $276 list nodes");
        assert_eq!(tables, 1, "native table must produce 1 $278 table node");
        // Notice: <td><em>Cell B</em></td> promoted full-block italic onto block style (no (0, 6) event)
        assert_eq!(
            style_events,
            vec![
                (14, 11, true, false), // "after emoji" after 2 4-byte emojis
                (30, 4, true, false),  // "bold"
                (0, 8, false, true),   // "Jump top" link
                (23, 8, true, false),  // "emphasis" in bare leading div text
                (14, 9, true, false),  // "bold text" in bare trailing div text
            ]
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn smart_bw_comic_levels_blacks_preserves_color_accents_and_night_scenes() {
        use crate::engine::kfx::{EntityPayload, KfxContainer};
        use image::{DynamicImage, Rgb, RgbImage, Rgba, RgbaImage};

        let root = temp_dir("smart-bw-comic");
        let comic = root.join("Manga Vol 1");
        fs::create_dir_all(&comic).unwrap();

        // Page 1: RGBA PNG cover with transparency
        let mut cover = RgbaImage::from_pixel(240, 320, Rgba([20, 90, 210, 255]));
        for y in 0..40 {
            for x in 0..40 {
                cover.put_pixel(x, y, Rgba([255, 0, 0, 128]));
            }
        }
        DynamicImage::ImageRgba8(cover)
            .save(comic.join("01-cover.png"))
            .unwrap();

        // Page 2: Washed-out warm-tinted B&W scan saved as RGB JPEG
        let mut scan = RgbImage::from_pixel(400, 560, Rgb([244, 240, 232]));
        for y in 40..200 {
            for x in 40..360 {
                scan.put_pixel(x, y, Rgb([26, 24, 22]));
            }
        }
        for y in 240..440 {
            for x in 40..360 {
                let g = 90 + ((x + y) % 80) as u8;
                scan.put_pixel(x, y, Rgb([g + 3, g, g.saturating_sub(2)]));
            }
        }
        let scan_path = comic.join("02-bw-scan.jpg");
        DynamicImage::ImageRgb8(scan).save(&scan_path).unwrap();

        // Page 3: B&W page with a red SFX accent (~2% of pixels) -> MUST stay RGB
        let mut sfx = RgbImage::from_pixel(400, 560, Rgb([250, 250, 250]));
        for y in 20..120 {
            for x in 20..380 {
                sfx.put_pixel(x, y, Rgb([10, 10, 10]));
            }
        }
        for y in 200..260 {
            for x in 100..220 {
                sfx.put_pixel(x, y, Rgb([225, 20, 25]));
            }
        }
        DynamicImage::ImageRgb8(sfx)
            .save(comic.join("03-red-sfx.jpg"))
            .unwrap();

        // Page 4: Dark moody B&W night scene (no white paper) -> grayscale, NOT crushed to 0/255
        let mut night = RgbImage::from_pixel(400, 560, Rgb([32, 32, 32]));
        for y in 60..220 {
            for x in 60..340 {
                let v = 40 + ((x / 4) % 60) as u8;
                night.put_pixel(x, y, Rgb([v, v, v]));
            }
        }
        DynamicImage::ImageRgb8(night)
            .save(comic.join("04-night.jpg"))
            .unwrap();

        // Test compressed smart B&W pipeline
        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: comic.clone(),
            title: "Smart BW Comic".into(),
            author: "Mangaka".into(),
            direction: "rtl".into(),
            compress: true,
            ..Default::default()
        };
        let res = convert(&job, &root.join("out-compressed"), |_, _, _| {}).unwrap();
        assert!(res.validated);
        assert_eq!(res.pages, 4);

        let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
        let raw_pages: Vec<&[u8]> = kfx
            .entities
            .iter()
            .filter(|e| e.ftype == 417)
            .filter_map(|e| match &e.payload {
                EntityPayload::Raw(b) => Some(b.as_slice()),
                EntityPayload::Ion(_)
                | EntityPayload::EncodedIon(_)
                | EntityPayload::RawBlob(_) => None,
            })
            .collect();
        assert_eq!(raw_pages.len(), 4);

        // Page 1: RGB opaque JPEG cover
        let p1 = image::load_from_memory(raw_pages[0]).unwrap();
        assert_eq!(p1.color(), image::ColorType::Rgb8);

        // Page 2: Grayscale L8 JPEG with true #000000 black & #FFFFFF white
        let p2 = image::load_from_memory(raw_pages[1]).unwrap();
        assert_eq!(p2.color(), image::ColorType::L8);
        let p2_luma = p2.to_luma8();
        assert_eq!(p2_luma.as_raw().iter().copied().min(), Some(0));
        assert_eq!(p2_luma.as_raw().iter().copied().max(), Some(255));

        // Page 3: Red SFX page preserved as full RGB
        let p3 = image::load_from_memory(raw_pages[2]).unwrap();
        assert_eq!(p3.color(), image::ColorType::Rgb8);

        // Page 4: Dark night scene converted to L8 grayscale without crushing shadows/highlights
        let p4 = image::load_from_memory(raw_pages[3]).unwrap();
        assert_eq!(p4.color(), image::ColorType::L8);
        let p4_luma = p4.to_luma8();
        let p4_min = p4_luma.as_raw().iter().copied().min().unwrap();
        let p4_max = p4_luma.as_raw().iter().copied().max().unwrap();
        assert!(
            p4_min >= 10 && p4_max <= 140,
            "night scene was crushed: ({p4_min}, {p4_max})"
        );

        // Test compress=false preserves original JPEGs byte-for-byte
        let mut passthrough_job = job.clone();
        passthrough_job.compress = false;
        let pt_res = convert(
            &passthrough_job,
            &root.join("out-passthrough"),
            |_, _, _| {},
        )
        .unwrap();
        let pt_kfx = KfxContainer::deserialize(&fs::read(&pt_res.output).unwrap()).unwrap();
        let pt_raw: Vec<&[u8]> = pt_kfx
            .entities
            .iter()
            .filter(|e| e.ftype == 417)
            .filter_map(|e| match &e.payload {
                EntityPayload::Raw(b) => Some(b.as_slice()),
                EntityPayload::Ion(_)
                | EntityPayload::EncodedIon(_)
                | EntityPayload::RawBlob(_) => None,
            })
            .collect();
        assert_eq!(pt_raw[1], fs::read(&scan_path).unwrap().as_slice());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn inspects_and_prepares_drm_free_mobi_without_external_tools() {
        let root = temp_dir("mobi");
        let mobi_path = root.join("sample.mobi");

        // Build a minimal valid PalmDB + MOBI + EXTH record 0 (DRM-free)
        let mut rec0 = vec![0u8; 16 + 232];
        rec0[12..14].copy_from_slice(&0u16.to_be_bytes()); // encryption = 0
        rec0[16..20].copy_from_slice(b"MOBI");
        rec0[20..24].copy_from_slice(&232u32.to_be_bytes()); // mobi_hdr_len
        rec0[108..112].copy_from_slice(&u32::MAX.to_be_bytes()); // no images
        rec0[128..132].copy_from_slice(&0x40u32.to_be_bytes()); // has EXTH

        let author_bytes = b"Jane Doe";
        let title_bytes = b"Standalone MOBI";
        let mut exth = Vec::new();
        exth.extend_from_slice(b"EXTH");
        let r1_len = (8 + author_bytes.len()) as u32;
        let r2_len = (8 + title_bytes.len()) as u32;
        let exth_len = 12 + r1_len + r2_len;
        exth.extend_from_slice(&exth_len.to_be_bytes());
        exth.extend_from_slice(&2u32.to_be_bytes());
        exth.extend_from_slice(&100u32.to_be_bytes());
        exth.extend_from_slice(&r1_len.to_be_bytes());
        exth.extend_from_slice(author_bytes);
        exth.extend_from_slice(&503u32.to_be_bytes());
        exth.extend_from_slice(&r2_len.to_be_bytes());
        exth.extend_from_slice(title_bytes);
        rec0.extend_from_slice(&exth);

        let mut pdb = vec![0u8; 78 + 8];
        pdb[0..11].copy_from_slice(b"Sample_MOBI");
        pdb[76..78].copy_from_slice(&1u16.to_be_bytes()); // 1 record
        pdb[78..82].copy_from_slice(&(86u32).to_be_bytes()); // record 0 offset
        pdb.extend_from_slice(&rec0);
        fs::write(&mobi_path, &pdb).unwrap();

        let info = inspect_source(&mobi_path, &root.join("inspect")).unwrap();
        assert_eq!(info.kind, "book");
        assert_eq!(info.title, "Standalone MOBI");
        assert_eq!(info.author, "Jane Doe");

        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: mobi_path.clone(),
            title: info.title.clone(),
            author: info.author.clone(),
            direction: "ltr".into(),
            compress: true,
            ..Default::default()
        };
        let res = convert(&job, &root.join("out"), |_, _, _| {}).unwrap();
        assert!(res.output.ends_with("book.mobi"));
        assert_eq!(res.bytes, pdb.len() as u64);
        assert_eq!(fs::read(&res.output).unwrap(), pdb);

        // Verify DRM-encrypted MOBI is rejected
        pdb[86 + 12..86 + 14].copy_from_slice(&2u16.to_be_bytes());
        fs::write(&mobi_path, &pdb).unwrap();
        let err = inspect_source(&mobi_path, &root.join("drm"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("DRM"), "unexpected error: {err}");

        let _ = fs::remove_dir_all(root);
    }

    // ---- Fake MTP session tests ----

    #[derive(Default)]
    struct FakeState {
        files: HashMap<String, (u64, Vec<u8>)>,
        next_handle: u64,
        puts: usize,
        closed: usize,
        corrupt_read: bool,
        fail_close: bool,
    }

    struct FakeSession {
        state: Arc<Mutex<FakeState>>,
    }

    impl DeviceSession for FakeSession {
        fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
            Ok(42)
        }
        fn find_file(&mut self, _folder: u64, filename: &str) -> Result<Option<u64>> {
            Ok(self
                .state
                .lock()
                .unwrap()
                .files
                .get(filename)
                .map(|(h, _)| *h))
        }
        fn put_file(
            &mut self,
            _folder: u64,
            filename: &str,
            source: &Path,
            size: u64,
            on_progress: &mut (dyn FnMut(u64, u64) + Send),
        ) -> Result<u64> {
            let mut st = self.state.lock().unwrap();
            if st.files.contains_key(filename) {
                bail!("overwrite attempted");
            }
            st.puts += 1;
            st.next_handle += 1;
            let h = st.next_handle;
            let data = fs::read(source)?;
            on_progress(size / 2, size.max(1));
            on_progress(size, size.max(1));
            st.files.insert(filename.to_owned(), (h, data));
            Ok(h)
        }
        fn get_file_size(&mut self, handle: u64) -> Result<u64> {
            let st = self.state.lock().unwrap();
            if st.corrupt_read {
                return Ok(7);
            }
            let (_, data) = st
                .files
                .values()
                .find(|(h, _)| *h == handle)
                .ok_or_else(|| anyhow::anyhow!("missing remote handle"))?;
            Ok(data.len() as u64)
        }
        fn close(&mut self) -> Result<()> {
            let mut st = self.state.lock().unwrap();
            st.closed += 1;
            if st.fail_close {
                bail!("unplugged");
            }
            Ok(())
        }
    }

    #[test]
    fn mtp_copy_deduplicates_refuses_overwrite_and_recovers_on_error() {
        let root = temp_dir("mtp");
        let path = root.join("book.kfx");
        let payload = b"an original generated test payload";
        fs::write(&path, payload).unwrap();
        let content_hash = "0123456789abcdef0123456789abcdef01234567";
        let size = payload.len() as u64;

        // 1. Session reuse + deduplication + monotonic streaming progress
        let state = Arc::new(Mutex::new(FakeState::default()));
        let mut dev = KindleDevice::with_session(
            Box::new(FakeSession {
                state: Arc::clone(&state),
            }),
            "Kindle Scribe",
        );
        let mut copy_updates: Vec<(String, String, f32)> = Vec::new();
        let receipt = dev
            .copy(&path, content_hash, size, "A test book", |stage, msg, p| {
                copy_updates.push((stage.to_owned(), msg.to_owned(), p));
            })
            .unwrap();
        assert_eq!(receipt.bytes, size);
        assert!(
            copy_updates.len() >= 4,
            "expected granular copy progress updates, got {copy_updates:?}"
        );
        assert!(
            copy_updates
                .iter()
                .any(|(s, m, _)| s == "copying" && m.contains("Copying to Kindle"))
        );
        for win in copy_updates.windows(2) {
            assert!(
                win[1].2 >= win[0].2,
                "copy progress moved backward: {:?} -> {:?}",
                win[0],
                win[1]
            );
        }
        assert!((copy_updates.last().unwrap().2 - 1.0).abs() < 1e-5);
        assert_eq!(
            dev.copy(&path, content_hash, size, "A test book", |_, _, _| {})
                .unwrap()
                .bytes,
            size
        );
        assert_eq!(state.lock().unwrap().puts, 1);
        assert_eq!(state.lock().unwrap().closed, 0);
        assert!(dev.is_connected());

        // 2. Existing different-sized file is never overwritten
        {
            let mut st = state.lock().unwrap();
            for (_, data) in st.files.values_mut() {
                *data = b"different".to_vec();
            }
        }
        let err = dev
            .copy(&path, content_hash, size, "A test book", |_, _, _| {})
            .unwrap_err()
            .to_string();
        assert!(err.contains("Nothing was overwritten"), "unexpected: {err}");
        assert_eq!(state.lock().unwrap().puts, 1);
        assert!(!dev.is_connected());

        // 3. Mismatched remote size after upload fails and clears connection
        let state2 = Arc::new(Mutex::new(FakeState {
            corrupt_read: true,
            ..Default::default()
        }));
        let mut dev2 = KindleDevice::with_session(
            Box::new(FakeSession {
                state: Arc::clone(&state2),
            }),
            "Kindle Scribe",
        );
        let err = dev2
            .copy(&path, content_hash, size, "A test book", |_, _, _| {})
            .unwrap_err()
            .to_string();
        assert!(err.contains("file size did not match"), "unexpected: {err}");
        assert!(!dev2.is_connected());
        assert_eq!(state2.lock().unwrap().closed, 1);

        // 4. Local size change rejected before upload
        let state3 = Arc::new(Mutex::new(FakeState::default()));
        let mut dev3 = KindleDevice::with_session(
            Box::new(FakeSession {
                state: Arc::clone(&state3),
            }),
            "Kindle Scribe",
        );
        fs::write(&path, b"changed locally").unwrap();
        let err = dev3
            .copy(&path, content_hash, size, "A test book", |_, _, _| {})
            .unwrap_err()
            .to_string();
        assert!(err.contains("converted file changed"), "unexpected: {err}");
        assert_eq!(state3.lock().unwrap().puts, 0);

        // 5. Disconnect clears handle even when close() fails
        let state4 = Arc::new(Mutex::new(FakeState {
            fail_close: true,
            ..Default::default()
        }));
        let mut dev4 = KindleDevice::with_session(
            Box::new(FakeSession {
                state: Arc::clone(&state4),
            }),
            "Kindle Scribe",
        );
        assert!(dev4.disconnect().is_err());
        assert!(!dev4.is_connected());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn comic_and_epub_conversion_emit_granular_monotonic_progress_to_100_percent() {
        let root = temp_dir("progress");

        // 1. Comic conversion emits granular monotonic progress across all phases up to 1.0
        let comic_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: fixtures_dir().join("comic-pages"),
            title: "Progress Comic".into(),
            author: "Author".into(),
            direction: "rtl".into(),
            compress: true,
            ..Default::default()
        };
        let mut comic_events: Vec<(String, String, f32)> = Vec::new();
        let comic_res = convert(&comic_job, &root.join("comic-out"), |stage, msg, p| {
            comic_events.push((stage.to_owned(), msg.to_owned(), p));
        })
        .unwrap();
        assert!(!comic_res.cached);
        assert!(
            comic_events.len() >= 8,
            "expected granular comic progress updates, got {comic_events:?}"
        );
        assert!(
            comic_events
                .iter()
                .any(|(_, m, _)| m.contains("Scanning original"))
        );
        assert!(
            comic_events
                .iter()
                .any(|(_, m, _)| m.contains("Preparing page"))
        );
        assert!(
            comic_events
                .iter()
                .any(|(_, m, _)| m.contains("Building the comic"))
        );
        for win in comic_events.windows(2) {
            assert!(
                win[1].2 >= win[0].2,
                "comic progress went backward: {:?} -> {:?}",
                win[0],
                win[1]
            );
        }
        assert!((comic_events.last().unwrap().2 - 1.0).abs() < 1e-5);

        // Cache hit sets cached=true
        let cached_res = convert(&comic_job, &root.join("comic-out"), |_, _, _| {}).unwrap();
        assert!(cached_res.cached);

        // 2. EPUB conversion emits granular monotonic progress across chapters up to 1.0
        let epub_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: fixtures_dir().join("ordinary-book.epub"),
            title: "Progress EPUB".into(),
            author: "Author".into(),
            direction: "ltr".into(),
            compress: true,
            ..Default::default()
        };
        let mut epub_events: Vec<(String, String, f32)> = Vec::new();
        convert(&epub_job, &root.join("epub-out"), |stage, msg, p| {
            epub_events.push((stage.to_owned(), msg.to_owned(), p));
        })
        .unwrap();
        assert!(
            epub_events.len() >= 6,
            "expected granular epub progress updates, got {epub_events:?}"
        );
        assert!(
            epub_events
                .iter()
                .any(|(_, m, _)| m.contains("Converting chapter"))
        );
        assert!(
            epub_events
                .iter()
                .any(|(_, m, _)| m.contains("Assembling reflowable KFX"))
        );
        for win in epub_events.windows(2) {
            assert!(
                win[1].2 >= win[0].2,
                "epub progress went backward: {:?} -> {:?}",
                win[0],
                win[1]
            );
        }
        assert!((epub_events.last().unwrap().2 - 1.0).abs() < 1e-5);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn typed_engine_channel_inspects_converts_and_rotates_oversized_log() {
        let root = temp_dir("engine-ipc");
        let log_path = root.join("engine.log");
        fs::write(&log_path, vec![b'x'; (MAX_LOG_BYTES + 16) as usize]).unwrap();

        let (engine, rx) = Engine::start(&root).unwrap();
        assert!(matches!(rx.recv_blocking().unwrap(), Event::Hello));
        assert!(matches!(rx.recv_blocking().unwrap(), Event::Device { .. }));
        assert!(root.join("engine.log.old").is_file());
        assert!(fs::metadata(&log_path).unwrap().len() < MAX_LOG_BYTES);

        let id = Uuid::new_v4().to_string();
        let source = fixtures_dir().join("ordinary-book.epub");
        engine
            .send(Request::Inspect {
                id: id.clone(),
                source: source.clone(),
            })
            .unwrap();
        let mut saw_lookup = false;
        loop {
            match rx.recv_blocking().unwrap() {
                Event::Device { .. } | Event::TaskProgress { .. } => continue,
                Event::Inspected {
                    id: got_id,
                    info,
                    lookup_started,
                } => {
                    assert_eq!(got_id, id);
                    assert_eq!(info.kind, "book");
                    assert_eq!(info.title, "A Small Book for Kindle Thing");
                    assert!(lookup_started);
                    break;
                }
                other => panic!("expected Inspected, got {other:?}"),
            }
        }

        engine
            .send(Request::Run {
                job: ConvertJob {
                    id: id.clone(),
                    source,
                    title: "A Small Book for Kindle Thing".into(),
                    author: "Kindle Thing".into(),
                    direction: "ltr".into(),
                    compress: true,
                    ..Default::default()
                },
                copy: false,
                folder_layout: crate::settings::DeviceFolderLayout::Flat,
            })
            .unwrap();

        let mut saw_converted = false;
        let mut saw_finished = false;
        while let Ok(evt) = rx.recv_blocking() {
            match evt {
                Event::Converted {
                    id: got_id,
                    output,
                    bytes,
                    ..
                } => {
                    assert_eq!(got_id, id);
                    assert!(output.is_file());
                    assert!(bytes > 0);
                    saw_converted = true;
                }
                Event::Finished { id: got_id, copied } => {
                    assert_eq!(got_id, id);
                    assert!(!copied);
                    saw_finished = true;
                    break;
                }
                Event::MetadataLookedUp { id: got_id, .. } => {
                    assert_eq!(got_id, id);
                    saw_lookup = true;
                }
                Event::Progress { .. } | Event::Device { .. } => {}
                other => panic!("unexpected event: {other:?}"),
            }
        }
        assert!(saw_converted && saw_finished);

        drop(engine);
        loop {
            match rx.recv_blocking().unwrap() {
                Event::Closed => break,
                Event::Device { .. } | Event::TaskProgress { .. } => continue,
                Event::MetadataLookedUp { id: got_id, .. } => {
                    assert_eq!(got_id, id);
                    saw_lookup = true;
                }
                other => panic!("expected Closed, got {other:?}"),
            }
        }
        assert!(saw_lookup, "expected background MetadataLookedUp event");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn epub_with_guide_xhtml_svg_cover_produces_pdoc_baseline_rgb_cover() {
        use crate::engine::{images::is_baseline_jpeg, kfx::KfxContainer};
        use image::{DynamicImage, Rgb, RgbImage};
        use std::io::Write;

        let root = temp_dir("epub-svg-cover");
        let epub = root.join("svg-cover.epub");

        // Vibrant colorful PNG cover whose filename does NOT contain "cover"
        let mut art = RgbImage::new(300, 450);
        for y in 0..450u32 {
            for x in 0..300u32 {
                art.put_pixel(
                    x,
                    y,
                    Rgb([((x * 255) / 299) as u8, ((y * 255) / 449) as u8, 210]),
                );
            }
        }
        let png_path = root.join("art.png");
        DynamicImage::ImageRgb8(art).save(&png_path).unwrap();
        let png_bytes = fs::read(&png_path).unwrap();

        {
            let f = fs::File::create(&epub).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let deflated = zip::write::SimpleFileOptions::default();

            z.start_file("mimetype", stored).unwrap();
            z.write_all(b"application/epub+zip").unwrap();
            z.start_file("META-INF/container.xml", deflated).unwrap();
            z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
            // <meta name="cover"> points to XHTML wrapper (common in real-world EPUB2), image filename has no "cover"
            z.start_file("OEBPS/content.opf", deflated).unwrap();
            z.write_all(br#"<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">svg-cover-1</dc:identifier><dc:title>SVG Cover Book</dc:title><dc:creator>Test</dc:creator><dc:language>en</dc:language><meta name="cover" content="titlepage"/></metadata><manifest><item id="titlepage" href="titlepage.xhtml" media-type="application/xhtml+xml"/><item id="img1" href="images/0001.png" media-type="image/png"/><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="titlepage"/><itemref idref="ch1"/></spine><guide><reference type="cover" href="titlepage.xhtml"/></guide></package>"#).unwrap();
            z.start_file("OEBPS/titlepage.xhtml", deflated).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><body xmlns:xlink="http://www.w3.org/1999/xlink"><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 450"><image width="300" height="450" xlink:href="images/0001.png"/></svg></body></html>"#).unwrap();
            z.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter One</h1><p>Hello world.</p></body></html>"#).unwrap();
            z.start_file("OEBPS/images/0001.png", deflated).unwrap();
            z.write_all(&png_bytes).unwrap();
            z.finish().unwrap();
        }

        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: epub,
            title: "SVG Cover Book".into(),
            author: "Test".into(),
            direction: "ltr".into(),
            compress: true,
            ..Default::default()
        };
        let res = convert(&job, &root.join("out"), |_, _, _| {}).unwrap();
        let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
        let meta = kfx.extract_metadata();
        assert_eq!(meta.cde_content_type, "PDOC");
        assert!(meta.cover_resource.is_some());
        let (ext, cov_bytes) = kfx.extract_cover_bytes().expect("expected extracted cover");
        assert_eq!(ext, "jpg");
        assert!(is_baseline_jpeg(&cov_bytes));
        let img = image::load_from_memory(&cov_bytes).unwrap();
        assert_eq!(img.color(), image::ColorType::Rgb8);
        assert_eq!((img.width(), img.height()), (300, 450));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn spooled_kfx_is_byte_identical_to_memory_and_cleans_up_spool() {
        use crate::engine::{
            images::{MediaSpool, prepare_pages_into_spool},
            kfx::{KfxContainer, write_comic_with_progress},
        };

        let root = temp_dir("spool-kfx");
        let comic = root.join("comic");
        copy_dir(&fixtures_dir().join("comic-pages"), &comic);
        let paths = image_paths(&comic).unwrap();
        let identity = Uuid::new_v4().to_string();

        // 1. In-memory path (no spool)
        let mut mem_pages = prepare_pages_into_spool(&paths, true, None, |_| {}).unwrap();
        let mem_out = root.join("mem.kfx");
        let mem_summary = write_comic_with_progress(
            &mut mem_pages,
            &mem_out,
            "Spool Parity Test",
            "Author",
            "rtl",
            &identity,
            None,
            |_, _| {},
        )
        .unwrap();

        // 2. Forced disk-spool path (threshold = 0 bytes -> every page spills to pages.spool)
        let spool_path = root.join("pages.spool");
        let spool_summary = {
            let spool = Mutex::new(MediaSpool::with_threshold(spool_path.clone(), 0));
            let mut spooled_pages =
                prepare_pages_into_spool(&paths, true, Some(&spool), |_| {}).unwrap();
            assert!(spool.lock().unwrap().spooled_bytes() > 0);
            assert!(spool_path.is_file());
            let spooled_out = root.join("spooled.kfx");
            write_comic_with_progress(
                &mut spooled_pages,
                &spooled_out,
                "Spool Parity Test",
                "Author",
                "rtl",
                &identity,
                None,
                |_, _| {},
            )
            .unwrap()
        };
        // Spool file must be auto-deleted on drop
        assert!(!spool_path.exists());

        // Byte-for-byte identical KFX output & payload SHA-1!
        assert_eq!(mem_summary.content_hash, spool_summary.content_hash);
        assert_eq!(mem_summary.bytes, spool_summary.bytes);
        let mem_bytes = fs::read(&mem_out).unwrap();
        let spooled_bytes = fs::read(root.join("spooled.kfx")).unwrap();
        assert_eq!(mem_bytes, spooled_bytes);

        // Header-only inspect_file extracts metadata & cover without deserializing whole file
        let (meta, cover) = KfxContainer::inspect_file(&mem_out).unwrap();
        assert_eq!(meta.title, "Spool Parity Test");
        assert_eq!(meta.authors, vec!["Author"]);
        assert_eq!(meta.cde_content_type, "PDOC");
        let (ext, cov_bytes) = cover.expect("expected cover from inspect_file");
        assert_eq!(ext, "jpg");
        assert!(!cov_bytes.is_empty());

        // Inspecting comic folder generates a lightweight <= 280x400 UI thumbnail
        let info = inspect_source(&comic, &root.join("inspect-thumb")).unwrap();
        let thumb_img = image::open(&info.cover).unwrap();
        assert!(
            thumb_img.width() <= 280 && thumb_img.height() <= 400,
            "expected downscaled UI thumbnail, got {}x{}",
            thumb_img.width(),
            thumb_img.height()
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn mtp_copy_rejects_files_over_4gb_upfront() {
        let state = Arc::new(Mutex::new(FakeState::default()));
        let mut dev = KindleDevice::with_session(
            Box::new(FakeSession {
                state: Arc::clone(&state),
            }),
            "Kindle Scribe",
        );
        let err = dev
            .copy(
                Path::new("/nonexistent/giant.kfx"),
                "0123456789abcdef",
                u32::MAX as u64 + 1024,
                "Giant Omnibus",
                |_, _, _| {},
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("4 GB"), "unexpected error: {err}");
        assert_eq!(state.lock().unwrap().puts, 0);
    }

    #[test]
    fn autodetects_manga_rtl_vs_western_comic_and_manhwa_ltr() {
        use image::{Rgb, RgbImage};

        let root = temp_dir("direction");
        let write_page = |path: &Path, w: u32, h: u32, color: bool| {
            let mut img = RgbImage::from_pixel(w, h, Rgb([248, 248, 248]));
            for y in 20..h.saturating_sub(20) {
                for x in 20..w.saturating_sub(20) {
                    if color {
                        img.put_pixel(x, y, Rgb([220, 60, 40]));
                    } else if (x + y) % 4 == 0 {
                        img.put_pixel(x, y, Rgb([18, 18, 18]));
                    }
                }
            }
            img.save(path).unwrap();
        };

        // 1. Unnamed folder with color cover + B&W interior -> auto-detected as Manga (RTL)
        let bw_manga = root.join("vol01");
        fs::create_dir_all(&bw_manga).unwrap();
        write_page(&bw_manga.join("001.jpg"), 200, 300, true);
        for i in 2..=6 {
            write_page(&bw_manga.join(format!("{i:03}.jpg")), 200, 300, false);
        }
        let info = inspect_source(&bw_manga, &root.join("out-1")).unwrap();
        assert_eq!(info.direction, "rtl");

        // 2. Unnamed folder with full-color interior -> Western comic (LTR)
        let color_comic = root.join("book01");
        fs::create_dir_all(&color_comic).unwrap();
        for i in 1..=6 {
            write_page(&color_comic.join(format!("{i:03}.jpg")), 200, 300, true);
        }
        let info = inspect_source(&color_comic, &root.join("out-2")).unwrap();
        assert_eq!(info.direction, "ltr");

        // 3. ComicInfo.xml <Manga>Yes</Manga> overrides full-color interior & reads <Writer>
        let colored_manga = root.join("colored-with-meta");
        fs::create_dir_all(&colored_manga).unwrap();
        for i in 1..=4 {
            write_page(&colored_manga.join(format!("{i:03}.jpg")), 200, 300, true);
        }
        fs::write(
            colored_manga.join("ComicInfo.xml"),
            "<ComicInfo><Manga>Yes</Manga><Writer>Eiichiro Oda</Writer></ComicInfo>",
        )
        .unwrap();
        let info = inspect_source(&colored_manga, &root.join("out-3")).unwrap();
        assert_eq!(info.direction, "rtl");
        assert_eq!(info.author, "Eiichiro Oda");

        // 4. ComicInfo.xml <Manga>No</Manga> overrides B&W interior
        let bw_western = root.join("bw-indie");
        fs::create_dir_all(&bw_western).unwrap();
        for i in 1..=4 {
            write_page(&bw_western.join(format!("{i:03}.jpg")), 200, 300, false);
        }
        fs::write(
            bw_western.join("ComicInfo.xml"),
            "<ComicInfo><Manga>No</Manga></ComicInfo>",
        )
        .unwrap();
        let info = inspect_source(&bw_western, &root.join("out-4")).unwrap();
        assert_eq!(info.direction, "ltr");

        // 5. Japanese Kana title with full-color pages -> Manga (RTL)
        let jp_manga = root.join("ワンピース 第1巻");
        fs::create_dir_all(&jp_manga).unwrap();
        for i in 1..=4 {
            write_page(&jp_manga.join(format!("{i:03}.jpg")), 200, 300, true);
        }
        let info = inspect_source(&jp_manga, &root.join("out-5")).unwrap();
        assert_eq!(info.direction, "rtl");

        // 6. Tall vertical webtoon strip (even B&W) -> Manhwa/Webtoon (LTR)
        let webtoon = root.join("strip-episode");
        fs::create_dir_all(&webtoon).unwrap();
        for i in 1..=4 {
            write_page(&webtoon.join(format!("{i:03}.jpg")), 120, 400, false);
        }
        let info = inspect_source(&webtoon, &root.join("out-6")).unwrap();
        assert_eq!(info.direction, "ltr");

        // 7. Western B&W single-issue inside Comics/ folder -> LTR
        let bw_issue = root.join("Comics").join("The Walking Dead #001");
        fs::create_dir_all(&bw_issue).unwrap();
        for i in 1..=4 {
            write_page(&bw_issue.join(format!("{i:03}.jpg")), 200, 300, false);
        }
        let info = inspect_source(&bw_issue, &root.join("out-7")).unwrap();
        assert_eq!(info.direction, "ltr");

        // 8. Full-color volume inside a Manga/ parent folder -> RTL
        let parent_manga = root.join("Manga").join("Colored Volume 1");
        fs::create_dir_all(&parent_manga).unwrap();
        for i in 1..=4 {
            write_page(&parent_manga.join(format!("{i:03}.jpg")), 200, 300, true);
        }
        let info = inspect_source(&parent_manga, &root.join("out-8")).unwrap();
        assert_eq!(info.direction, "rtl");

        // 9. Ordinary English EPUB -> LTR
        let epub_info = inspect_source(
            &fixtures_dir().join("ordinary-book.epub"),
            &root.join("out-9"),
        )
        .unwrap();
        assert_eq!(epub_info.direction, "ltr");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn cbz_inspects_comic_info_and_converts_with_auto_chapter_toc_and_spread_split() {
        use crate::engine::ion::IonValue;
        use crate::engine::kfx::KfxContainer;
        use crate::settings::SpreadMode;
        use image::{Rgb, RgbImage};
        use std::io::Cursor;

        let root = temp_dir("cbz-toc");
        let cbz_path = root.join("Test Volume 01.cbz");

        let encode_page = |w: u32, h: u32, left_rgb: [u8; 3], right_rgb: [u8; 3]| -> Vec<u8> {
            let mut img = RgbImage::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let c = if x < w / 2 { left_rgb } else { right_rgb };
                    img.put_pixel(x, y, Rgb(c));
                }
            }
            let mut buf = Vec::new();
            image::DynamicImage::ImageRgb8(img)
                .write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Jpeg)
                .unwrap();
            buf
        };

        // Build a CBZ with a single wrapper folder, root cover, Chapter 1 (including a wide spread),
        // Chapter 2, and ComicInfo.xml!
        {
            let file = fs::File::create(&cbz_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("Vol1/ComicInfo.xml", opts).unwrap();
            zip.write_all(
                b"<ComicInfo><Manga>Yes</Manga><Writer>Test Mangaka</Writer></ComicInfo>",
            )
            .unwrap();
            zip.start_file("Vol1/000-cover.jpg", opts).unwrap();
            zip.write_all(&encode_page(200, 300, [200, 50, 50], [50, 50, 200]))
                .unwrap();
            zip.start_file("Vol1/Chapter 01/001.jpg", opts).unwrap();
            zip.write_all(&encode_page(200, 300, [240, 240, 240], [30, 30, 30]))
                .unwrap();
            // Wide spread page inside Chapter 01: left side bright red, right side bright blue
            zip.start_file("Vol1/Chapter 01/002-spread.jpg", opts)
                .unwrap();
            zip.write_all(&encode_page(400, 200, [220, 40, 40], [40, 60, 220]))
                .unwrap();
            zip.start_file("Vol1/Chapter 02/001.jpg", opts).unwrap();
            zip.write_all(&encode_page(200, 300, [240, 240, 240], [20, 20, 20]))
                .unwrap();
            zip.finish().unwrap();
        }

        // Inspect CBZ
        let info = inspect_source(&cbz_path, &root.join("inspect")).unwrap();
        assert_eq!(info.kind, "comic");
        assert_eq!(info.title, "Test Volume 01");
        assert_eq!(info.author, "Test Mangaka");
        assert_eq!(info.direction, "rtl");
        assert_eq!(info.pages, 4);
        assert!(Path::new(&info.cover).is_file());

        // Convert with SpreadMode::Keep -> 4 pages, Chapter 01 @ eid 1003, Chapter 02 @ eid 1009
        let keep_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: cbz_path.clone(),
            title: info.title.clone(),
            author: info.author.clone(),
            isbn: info.isbn.clone(),
            asin: info.asin.clone(),
            direction: "rtl".into(),
            compress: true,
            spread_mode: SpreadMode::Keep,
            crop_margins: false,
            slice_webtoons: false,
            rainbow_eraser: false,
            ..ConvertJob::default()
        };
        let keep_res = convert(&keep_job, &root.join("out-keep"), |_, _, _| {}).unwrap();
        assert_eq!(keep_res.pages, 4);
        fn unwrap_ann(v: &IonValue) -> &IonValue {
            match v {
                IonValue::Annotated(_, inner) => inner.as_ref(),
                other => other,
            }
        }
        let extract_toc = |kfx: &KfxContainer| -> Vec<(String, i128)> {
            let nav_root = kfx.root_ion(389).expect("missing $389 book_navigation");
            let mut out = Vec::new();
            if let IonValue::List(orders) = nav_root {
                for order in orders {
                    if let Some(IonValue::List(containers)) = order.field(392) {
                        for cont in containers {
                            let cont = unwrap_ann(cont);
                            if cont.field(235).and_then(IonValue::as_symbol) == Some(212)
                                && let Some(IonValue::List(units)) = cont.field(247)
                            {
                                for unit in units {
                                    let unit = unwrap_ann(unit);
                                    let label = unit
                                        .field(241)
                                        .and_then(|r| r.field(244))
                                        .and_then(IonValue::as_str)
                                        .unwrap()
                                        .to_owned();
                                    let eid = unit
                                        .field(246)
                                        .and_then(|t| t.field(155))
                                        .and_then(IonValue::as_i64)
                                        .unwrap()
                                        as i128;
                                    out.push((label, eid));
                                }
                            }
                        }
                    }
                }
            }
            out
        };
        let kfx_keep = KfxContainer::deserialize(&fs::read(&keep_res.output).unwrap()).unwrap();
        let toc_keep = extract_toc(&kfx_keep);
        assert_eq!(
            toc_keep,
            vec![("Chapter 01".into(), 1003), ("Chapter 02".into(), 1010)]
        );

        // Convert with SpreadMode::Split (RTL) -> 5 standalone pages, Chapter 02 shifts to eid 1012
        let split_job = ConvertJob {
            spread_mode: SpreadMode::Split,
            ..keep_job.clone()
        };
        let split_res = convert(&split_job, &root.join("out-split"), |_, _, _| {}).unwrap();
        assert_eq!(split_res.pages, 5);
        let kfx_split = KfxContainer::deserialize(&fs::read(&split_res.output).unwrap()).unwrap();
        assert_eq!(
            extract_toc(&kfx_split),
            vec![("Chapter 01".into(), 1003), ("Chapter 02".into(), 1012)]
        );

        // Verify RTL split put the right half (blue) BEFORE the left half (red)
        let raw_pages: Vec<&[u8]> = kfx_split
            .entities
            .iter()
            .filter(|e| e.ftype == 417)
            .filter_map(|e| match &e.payload {
                crate::engine::kfx::EntityPayload::Raw(b) => Some(b.as_slice()),
                _ => None,
            })
            .collect();
        let half_1 = image::load_from_memory(raw_pages[2]).unwrap().to_rgb8();
        let half_2 = image::load_from_memory(raw_pages[3]).unwrap().to_rgb8();
        let p1 = half_1.get_pixel(100, 100).0;
        let p2 = half_2.get_pixel(100, 100).0;
        assert!(
            p1[2] > p1[0] + 100,
            "RTL split first half should be blue (right half), got {p1:?}"
        );
        assert!(
            p2[0] > p2[2] + 100,
            "RTL split second half should be red (left half), got {p2:?}"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn filters_crop_margins_slice_webtoons_handle_spreads_and_erase_rainbow() {
        use crate::engine::filters::{
            apply_spread_mode, crop_page_margins, erase_rainbow_luma, erase_rainbow_rgb,
            slice_webtoon_strip,
        };
        use crate::settings::SpreadMode;
        use image::{Rgb, RgbImage};

        // 1. Margin cropping trims wide white borders while keeping artwork intact
        let mut bordered = RgbImage::from_pixel(400, 500, Rgb([252, 252, 250]));
        for y in 60..440 {
            for x in 50..350 {
                bordered.put_pixel(x, y, Rgb([30, 30, 30]));
            }
        }
        let (cropped, did_crop) = crop_page_margins(bordered);
        assert!(did_crop);
        assert!(
            cropped.width() <= 310 && cropped.width() >= 300,
            "width={}",
            cropped.width()
        );
        assert!(
            cropped.height() <= 390 && cropped.height() >= 380,
            "height={}",
            cropped.height()
        );

        // Mostly-blank page is protected by 40% area guard
        let mut minimal = RgbImage::from_pixel(400, 500, Rgb([255, 255, 255]));
        for y in 230..270 {
            for x in 180..220 {
                minimal.put_pixel(x, y, Rgb([0, 0, 0]));
            }
        }
        let (kept, did_crop_min) = crop_page_margins(minimal);
        assert!(!did_crop_min);
        assert_eq!(kept.dimensions(), (400, 500));

        // 2. Webtoon vertical strip slicing cuts at uniform horizontal panel gutters
        let mut strip = RgbImage::from_pixel(200, 900, Rgb([255, 255, 255]));
        // Draw 3 colorful panels separated by clean white gutters at y=280..310 and y=590..620
        for (y0, y1, color) in [
            (10u32, 280u32, [210u8, 60, 40]),
            (310, 590, [40, 170, 90]),
            (620, 880, [40, 90, 210]),
        ] {
            for y in y0..y1 {
                for x in 10..190 {
                    strip.put_pixel(x, y, Rgb(color));
                }
            }
        }
        let (slices, sliced) = slice_webtoon_strip(strip);
        assert!(sliced);
        assert_eq!(
            slices.len(),
            3,
            "expected 3 panel slices, got {}",
            slices.len()
        );
        let total_h: u32 = slices.iter().map(|s| s.height()).sum();
        assert_eq!(total_h, 900);
        // First cut should land inside the 280..310 gutter
        assert!(
            (280..=310).contains(&slices[0].height()),
            "first cut at {}",
            slices[0].height()
        );

        // 3. Spread rotation swaps width and height; LTR split orders left before right
        let mut spread = RgbImage::new(400, 200);
        for y in 0..200 {
            for x in 0..400 {
                spread.put_pixel(
                    x,
                    y,
                    if x < 200 {
                        Rgb([200, 20, 20])
                    } else {
                        Rgb([20, 20, 200])
                    },
                );
            }
        }
        let (rotated, did_rot) = apply_spread_mode(spread.clone(), SpreadMode::Rotate, "ltr");
        assert!(did_rot);
        assert_eq!(rotated.len(), 1);
        assert_eq!(rotated[0].dimensions(), (200, 400));

        let (ltr_halves, did_split) = apply_spread_mode(spread, SpreadMode::Split, "ltr");
        assert!(did_split);
        assert_eq!(ltr_halves.len(), 2);
        assert!(ltr_halves[0].get_pixel(50, 50).0[0] > 150);
        assert!(ltr_halves[1].get_pixel(50, 50).0[2] > 150);

        // 4. Rainbow eraser suppresses 45-degree diagonal halftone screentones (freq ~0.354 cyc/px)
        //    while preserving crisp horizontal ink bars and avoiding tile boundary seams (x=192).
        let (w, h) = (320u32, 240u32);
        let mut diag_luma = vec![128u8; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                // High-frequency 45° diagonal grating: period ~2.83px -> r = sqrt(0.25^2 + 0.25^2) = 0.3536
                let phase = ((x + y) as f32) * std::f32::consts::FRAC_PI_2;
                let v = (128.0 + 90.0 * phase.sin()).round().clamp(0.0, 255.0) as u8;
                diag_luma[(y * w + x) as usize] = v;
            }
        }
        let var_before: f64 = diag_luma
            .iter()
            .map(|&v| {
                let d = v as f64 - 128.0;
                d * d
            })
            .sum::<f64>()
            / diag_luma.len() as f64;
        erase_rainbow_luma(&mut diag_luma, w, h);
        let var_after: f64 = diag_luma
            .iter()
            .map(|&v| {
                let d = v as f64 - 128.0;
                d * d
            })
            .sum::<f64>()
            / diag_luma.len() as f64;
        assert!(
            var_after < var_before * 0.08,
            "expected >=92% diagonal moiré energy reduction, before={var_before:.1} after={var_after:.1}"
        );

        // Crisp horizontal bar across tile boundary (x=192) stays sharp with zero seam
        let mut horiz = RgbImage::from_pixel(320, 128, Rgb([245, 245, 245]));
        for y in 50..78 {
            for x in 0..320 {
                horiz.put_pixel(x, y, Rgb([15, 15, 15]));
            }
        }
        erase_rainbow_rgb(&mut horiz);
        assert!(
            horiz.get_pixel(192, 64).0[0] < 25,
            "horizontal ink bar should stay crisp"
        );
        assert!(
            horiz.get_pixel(192, 20).0[0] > 235,
            "white paper should stay clean"
        );
    }

    #[cfg(feature = "fake-ui")]
    #[test]
    fn fake_engine_seeds_books_and_simulates_usb_and_transfers() {
        let root = temp_dir("fake-ui");
        let seeded = fake::seed_sample_books(&root);
        assert_eq!(seeded.len(), 6);
        for book in &seeded {
            assert!(
                book.cover.as_ref().is_some_and(|p| p.is_file()),
                "expected cover thumbnail for {}",
                book.title
            );
        }

        let (engine, rx) = Engine::start_fake(&root).unwrap();
        assert!(matches!(rx.recv_blocking().unwrap(), Event::Hello));
        match rx.recv_blocking().unwrap() {
            Event::Device {
                detected,
                connected,
                ..
            } => {
                assert!(detected);
                assert!(!connected);
            }
            other => panic!("expected initial Device event, got {other:?}"),
        }

        // Unplug fake Kindle -> copy fails cleanly
        engine.send(Request::FakeSetPlugged(false)).unwrap();
        match rx.recv_blocking().unwrap() {
            Event::Device {
                detected,
                connected,
                ..
            } => {
                assert!(!detected);
                assert!(!connected);
            }
            other => panic!("expected unplugged Device event, got {other:?}"),
        }

        let ready_book = seeded
            .iter()
            .find(|b| b.status == crate::model::Status::Ready)
            .expect("expected seeded Ready book");
        engine
            .send(Request::Run {
                job: ready_book
                    .to_convert_job_for_model(&crate::settings::Settings::default(), None),
                copy: true,
                folder_layout: crate::settings::DeviceFolderLayout::Flat,
            })
            .unwrap();
        let mut saw_unplugged_err = false;
        while let Ok(evt) = rx.recv_blocking() {
            if let Event::Error { id, message, .. } = evt {
                assert_eq!(id.as_deref(), Some(ready_book.id.as_str()));
                assert!(message.contains("USB"), "unexpected error: {message}");
                saw_unplugged_err = true;
                break;
            }
        }
        assert!(saw_unplugged_err);

        // Plug fake Kindle back in -> cached Ready book copies cleanly to Finished(copied: true)
        engine.send(Request::FakeSetPlugged(true)).unwrap();
        match rx.recv_blocking().unwrap() {
            Event::Device { detected: true, .. } => {}
            other => panic!("expected plugged Device event, got {other:?}"),
        }
        engine
            .send(Request::Run {
                job: ready_book
                    .to_convert_job_for_model(&crate::settings::Settings::default(), None),
                copy: true,
                folder_layout: crate::settings::DeviceFolderLayout::Flat,
            })
            .unwrap();
        let mut saw_finished = false;
        while let Ok(evt) = rx.recv_blocking() {
            if let Event::Finished { id, copied } = evt {
                assert_eq!(id, ready_book.id);
                assert!(copied);
                saw_finished = true;
                break;
            }
        }
        assert!(saw_finished);

        // Extra sample book inspects cleanly via fake worker (even with canonicalized path)
        let extra = fake::create_extra_sample_source(&root, 0)
            .canonicalize()
            .unwrap();
        let extra_id = Uuid::new_v4().to_string();
        engine
            .send(Request::Inspect {
                id: extra_id.clone(),
                source: extra,
            })
            .unwrap();
        match rx.recv_blocking().unwrap() {
            Event::Inspected {
                id,
                info,
                lookup_started,
            } => {
                assert_eq!(id, extra_id);
                assert_eq!(info.kind, "comic");
                assert!(Path::new(&info.cover).is_file());
                assert!(lookup_started);
            }
            other => panic!("expected Inspected event, got {other:?}"),
        }
        match rx.recv_blocking().unwrap() {
            Event::MetadataLookedUp { id, isbn, asin, .. } => {
                assert_eq!(id, extra_id);
                assert_eq!(isbn.as_deref(), Some("9781974709939"));
                assert_eq!(asin.as_deref(), Some("B08K8X4X52"));
            }
            other => panic!("expected MetadataLookedUp event, got {other:?}"),
        }

        drop(engine);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn extracts_isbn_and_asin_offline_and_emits_ebok_only_for_valid_kindle_asin() {
        use crate::engine::kfx::KfxContainer;
        use image::{DynamicImage, Rgb, RgbImage};
        use std::io::Write;

        let root = temp_dir("isbn-asin-ebok");

        // 1. EPUB with OPF ISBN + explicit AMAZON ASIN -> inspect extracts both,
        //    conversion produces EBOK with real Kindle ASIN, and inspecting the resulting KFX reads ASIN back.
        let epub_with_ids = root.join("with-ids.epub");
        {
            let f = fs::File::create(&epub_with_ids).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let deflated = zip::write::SimpleFileOptions::default();
            z.start_file("mimetype", stored).unwrap();
            z.write_all(b"application/epub+zip").unwrap();
            z.start_file("META-INF/container.xml", deflated).unwrap();
            z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
            z.start_file("OEBPS/content.opf", deflated).unwrap();
            z.write_all(br#"<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf"><dc:identifier id="uid" opf:scheme="ISBN">urn:isbn:978-0-441-17271-9</dc:identifier><dc:identifier opf:scheme="AMAZON">mobi-asin:B00B7NPRY8</dc:identifier><dc:title>Dune</dc:title><dc:creator>Frank Herbert</dc:creator><dc:language>en</dc:language></metadata><manifest><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="ch1"/></spine></package>"#).unwrap();
            z.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter 1</h1><p>Arrakis.</p></body></html>"#).unwrap();
            z.finish().unwrap();
        }

        let inspected = inspect_source(&epub_with_ids, &root.join("inspect-1")).unwrap();
        assert_eq!(inspected.isbn, "9780441172719");
        assert_eq!(inspected.asin, "B00B7NPRY8");

        let out_dir = root.join("out-epub");
        let job_id = Uuid::new_v4().to_string();
        // First convert with NO ASIN (or a print ISBN-10 in ASIN) -> must fall back to PDOC
        let pdoc_job = ConvertJob {
            id: job_id.clone(),
            source: epub_with_ids.clone(),
            title: "Dune".into(),
            author: "Frank Herbert".into(),
            isbn: "9780441172719".into(),
            asin: "0441172717".into(), // print ISBN-10 is NOT a Kindle ASIN
            direction: "ltr".into(),
            compress: true,
            ..Default::default()
        };
        let pdoc_res = convert(&pdoc_job, &out_dir, |_, _, _| {}).unwrap();
        let pdoc_kfx = KfxContainer::deserialize(&fs::read(&pdoc_res.output).unwrap()).unwrap();
        let pdoc_meta = pdoc_kfx.extract_metadata();
        assert_eq!(pdoc_meta.cde_content_type, "PDOC");
        assert_eq!(pdoc_meta.asin.len(), 32);
        // Inspecting a PDOC KFX with synthetic 32-char UUID must NOT treat UUID as Kindle ASIN
        let pdoc_inspected =
            inspect_source(Path::new(&pdoc_res.output), &root.join("inspect-pdoc-kfx")).unwrap();
        assert!(pdoc_inspected.asin.is_empty());

        // Now set real Kindle ASIN on the same job_id -> cache invalidates and produces EBOK!
        let ebok_job = ConvertJob {
            asin: "B00B7NPRY8".into(),
            ..pdoc_job.clone()
        };
        let ebok_res = convert(&ebok_job, &out_dir, |_, _, _| {}).unwrap();
        assert!(
            !ebok_res.cached,
            "adding ASIN must invalidate cached PDOC output"
        );
        let ebok_kfx = KfxContainer::deserialize(&fs::read(&ebok_res.output).unwrap()).unwrap();
        let ebok_meta = ebok_kfx.extract_metadata();
        assert_eq!(ebok_meta.cde_content_type, "EBOK");
        assert_eq!(ebok_meta.asin, "B00B7NPRY8");
        let ebok_inspected =
            inspect_source(Path::new(&ebok_res.output), &root.join("inspect-ebok-kfx")).unwrap();
        assert_eq!(ebok_inspected.asin, "B00B7NPRY8");

        // 2. EPUB without OPF ISBN falls back to scanning copyright page XHTML
        let epub_copyright = root.join("copyright-only.epub");
        {
            let f = fs::File::create(&epub_copyright).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let deflated = zip::write::SimpleFileOptions::default();
            z.start_file("mimetype", stored).unwrap();
            z.write_all(b"application/epub+zip").unwrap();
            z.start_file("META-INF/container.xml", deflated).unwrap();
            z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
            z.start_file("OEBPS/content.opf", deflated).unwrap();
            z.write_all(br#"<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">custom-id-123</dc:identifier><dc:title>Project Hail Mary</dc:title><dc:creator>Andy Weir</dc:creator><dc:language>en</dc:language></metadata><manifest><item id="cp" href="copyright.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="cp"/></spine></package>"#).unwrap();
            z.start_file("OEBPS/copyright.xhtml", deflated).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><p>Copyright &#169; 2021. eBook ISBN 978-0-593-13520-4.</p></body></html>"#).unwrap();
            z.finish().unwrap();
        }
        let cp_info = inspect_source(&epub_copyright, &root.join("inspect-cp")).unwrap();
        assert_eq!(cp_info.isbn, "9780593135204");
        assert!(cp_info.asin.is_empty());

        // 3. CBZ ComicInfo.xml extracts GTIN (ISBN) and Amazon Web URL (ASIN) and converts to EBOK KFX
        let cbz_path = root.join("comic-ids.cbz");
        let page_jpg = root.join("p1.jpg");
        let mut comic_img = RgbImage::new(200, 300);
        for y in 0..300 {
            for x in 0..200 {
                let c = if x < 100 {
                    Rgb([200, 50, 50])
                } else {
                    Rgb([50, 50, 200])
                };
                comic_img.put_pixel(x, y, c);
            }
        }
        DynamicImage::ImageRgb8(comic_img).save(&page_jpg).unwrap();
        let page_bytes = fs::read(&page_jpg).unwrap();
        {
            let f = fs::File::create(&cbz_path).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("001.jpg", opts).unwrap();
            z.write_all(&page_bytes).unwrap();
            z.start_file("ComicInfo.xml", opts).unwrap();
            z.write_all(br#"<?xml version="1.0"?><ComicInfo><Manga>Yes</Manga><Writer>Tatsuki Fujimoto</Writer><GTIN>978-1-9747-0993-9</GTIN><Web>https://www.amazon.com/Chainsaw-Man-Vol-1-ebook/dp/B08K8X4X52/ref=sr_1_1</Web></ComicInfo>"#).unwrap();
            z.finish().unwrap();
        }
        let comic_info = inspect_source(&cbz_path, &root.join("inspect-cbz")).unwrap();
        assert_eq!(comic_info.isbn, "9781974709939");
        assert_eq!(comic_info.asin, "B08K8X4X52");
        let comic_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: cbz_path,
            title: "Chainsaw Man Vol. 1".into(),
            author: comic_info.author,
            isbn: comic_info.isbn,
            asin: comic_info.asin,
            direction: comic_info.direction,
            compress: true,
            ..Default::default()
        };
        let comic_res = convert(&comic_job, &root.join("out-cbz"), |_, _, _| {}).unwrap();
        let (comic_kfx_meta, _) = KfxContainer::inspect_file(Path::new(&comic_res.output)).unwrap();
        assert_eq!(comic_kfx_meta.cde_content_type, "EBOK");
        assert_eq!(comic_kfx_meta.asin, "B08K8X4X52");

        // 4. MOBI EXTH 104 (ISBN) + 113 (ASIN) extraction
        let mobi_path = root.join("exth-sample.azw3");
        {
            let mut exth_recs = Vec::new();
            let push_rec = |buf: &mut Vec<u8>, rtype: u32, val: &[u8]| {
                buf.extend_from_slice(&rtype.to_be_bytes());
                buf.extend_from_slice(&((8 + val.len()) as u32).to_be_bytes());
                buf.extend_from_slice(val);
            };
            push_rec(&mut exth_recs, 100, b"Frank Herbert");
            push_rec(&mut exth_recs, 104, b"978-0-441-17271-9");
            push_rec(&mut exth_recs, 113, b"B00B7NPRY8");
            push_rec(&mut exth_recs, 503, b"Dune");

            let mobi_hdr_len = 232usize;
            let mut rec0 = vec![0u8; 16 + mobi_hdr_len];
            rec0[16..20].copy_from_slice(b"MOBI");
            rec0[20..24].copy_from_slice(&(mobi_hdr_len as u32).to_be_bytes());
            rec0[128..132].copy_from_slice(&0x40u32.to_be_bytes()); // EXTH flag

            rec0.extend_from_slice(b"EXTH");
            rec0.extend_from_slice(&((12 + exth_recs.len()) as u32).to_be_bytes());
            rec0.extend_from_slice(&4u32.to_be_bytes()); // 4 records
            rec0.extend_from_slice(&exth_recs);

            let mut pdb = vec![0u8; 78 + 8];
            pdb[0..4].copy_from_slice(b"Dune");
            pdb[76..78].copy_from_slice(&1u16.to_be_bytes()); // 1 record
            pdb[78..82].copy_from_slice(&86u32.to_be_bytes()); // rec0 offset
            pdb.extend_from_slice(&rec0);
            fs::write(&mobi_path, pdb).unwrap();
        }
        let mobi_info = inspect_source(&mobi_path, &root.join("inspect-mobi")).unwrap();
        assert_eq!(mobi_info.title, "Dune");
        assert_eq!(mobi_info.author, "Frank Herbert");
        assert_eq!(mobi_info.isbn, "9780441172719");
        assert_eq!(mobi_info.asin, "B00B7NPRY8");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn full_featured_reflowable_epub_emits_all_kfx_extensions_and_sidecars() {
        use crate::engine::{ion::IonValue, kfx::KfxContainer};
        use image::{ImageFormat, Rgb, RgbImage};
        use std::io::Cursor;

        let root = std::env::temp_dir().join(format!("kt-rich-epub-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let epub_path = root.join("kitchen-sink.epub");

        // Build a synthetic JPEG cover + large figure + minimal valid TTF font header
        let cov_img = RgbImage::from_pixel(600, 900, Rgb([25, 60, 120]));
        let mut cov_bytes = Vec::new();
        cov_img
            .write_to(&mut Cursor::new(&mut cov_bytes), ImageFormat::Jpeg)
            .unwrap();
        let fig_img = RgbImage::from_pixel(640, 480, Rgb([180, 140, 80]));
        let mut fig_bytes = Vec::new();
        fig_img
            .write_to(&mut Cursor::new(&mut fig_bytes), ImageFormat::Jpeg)
            .unwrap();
        let mut fake_ttf = vec![0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x10];
        fake_ttf.extend_from_slice(&[0u8; 64]);

        {
            let file = fs::File::create(&epub_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zip.start_file("META-INF/container.xml", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0"?>
                <container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
                  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
                </container>"#,
            )
            .unwrap();

            zip.start_file("OEBPS/content.opf", opts).unwrap();
            zip.write_all(
                br##"<?xml version="1.0"?>
                <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
                  <metadata>
                    <dc:title id="t1">The Grand KFX Atlas</dc:title>
                    <meta refines="#t1" property="file-as">Grand KFX Atlas, The</meta>
                    <dc:creator id="a1">Elena Vance</dc:creator>
                    <meta refines="#a1" property="file-as">Vance, Elena</meta>
                    <dc:creator id="i1">Sora Takahashi</dc:creator>
                    <meta refines="#i1" property="role">ill</meta>
                    <dc:publisher>Kindle Thing Press</dc:publisher>
                    <dc:description>&lt;p&gt;A &lt;b&gt;comprehensive&lt;/b&gt; KFX test volume.&lt;/p&gt;</dc:description>
                    <dc:date>2026-05-01</dc:date>
                    <dc:language>en-US</dc:language>
                    <dc:identifier id="asin">amazon:B09TEST123</dc:identifier>
                  </metadata>
                  <manifest>
                    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
                    <item id="css" href="style.css" media-type="text/css"/>
                    <item id="font0" href="fonts/custom.ttf" media-type="font/ttf"/>
                    <item id="cov" href="images/cover.jpg" media-type="image/jpeg" properties="cover-image"/>
                    <item id="fig1" href="images/diagram.jpg" media-type="image/jpeg"/>
                    <item id="title" href="title.xhtml" media-type="application/xhtml+xml"/>
                    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
                  </manifest>
                  <spine>
                    <itemref idref="title"/>
                    <itemref idref="ch1"/>
                  </spine>
                </package>"##,
            )
            .unwrap();

            zip.start_file("OEBPS/style.css", opts).unwrap();
            zip.write_all(
                br#"
                @font-face {
                  font-family: "Atlas Serif";
                  font-weight: 400;
                  font-style: normal;
                  src: url("fonts/custom.ttf");
                }
                p.dropcap::first-letter { float: left; font-size: 3em; }
                p.lead::first-line { font-variant: small-caps; }
                .callout {
                  font-family: "Atlas Serif", serif;
                  color: #112233;
                  background: linear-gradient(to bottom right, #eef2ff 0%, #c8d8ff 100%);
                  border: 1.5pt solid #335599;
                  border-radius: 6pt;
                  padding: 8pt 10pt;
                  box-shadow: 2pt 2pt 4pt rgba(0, 0, 0, 0.25);
                  page-break-inside: avoid;
                  hyphens: auto;
                }
                .sidebar {
                  background-color: #f1f5f9;
                  border: 1pt solid #64748b;
                  border-radius: 5pt;
                  padding: 6pt 8pt;
                }
                .fancy { font-variant: small-caps; letter-spacing: 0.08em; text-decoration: overline; white-space: nowrap; word-break: break-all; }
                .float-fig { float: left; }
                "#,
            )
            .unwrap();

            zip.start_file("OEBPS/nav.xhtml", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0"?>
                <html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
                <body>
                  <nav epub:type="toc"><ol><li><a href="ch1.xhtml#c1">Chapter One</a></li></ol></nav>
                  <nav epub:type="page-list"><ol>
                    <li><a href="ch1.xhtml#p1">1</a></li>
                    <li><a href="ch1.xhtml#p2">2</a></li>
                  </ol></nav>
                  <nav epub:type="landmarks"><ol>
                    <li><a epub:type="titlepage" href="title.xhtml">Title Page</a></li>
                    <li><a epub:type="bodymatter" href="ch1.xhtml#c1">Start Reading</a></li>
                  </ol></nav>
                </body></html>"#,
            )
            .unwrap();

            zip.start_file("OEBPS/title.xhtml", opts).unwrap();
            zip.write_all(
                b"<html><body><h1>The Grand KFX Atlas</h1><p>By Elena Vance</p></body></html>",
            )
            .unwrap();

            zip.start_file("OEBPS/ch1.xhtml", opts).unwrap();
            zip.write_all(
                r##"<?xml version="1.0"?>
                <html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
                <head><link rel="stylesheet" href="style.css"/></head>
                <body>
                  <h1 id="c1" data-kindle-bg="images/diagram.jpg">Chapter One</h1>
                  <p id="p1" class="dropcap lead">In the storm, Kaladin Stormblessed felt a profound melancholy yet remained tenacious<a epub:type="noteref" href="#fn1">1</a>. Later, Kaladin Stormblessed spoke with Dalinar Kholin about <ruby><rb>漢字</rb><rp>(</rp><rt>かんじ</rt><rp>)</rp></ruby> and the ubiquitous storm.</p>
                  <p id="p2" class="callout">Even Kaladin Stormblessed saw Dalinar Kholin was <span class="fancy">magnanimous</span> and sagacious across Roshar in ephemeral silence. <bdi dir="rtl">سلام</bdi></p>
                  <aside class="sidebar"><p>Sidebar note about Roshar.</p></aside>
                  <figure>
                    <img class="float-fig" src="images/diagram.jpg" alt="Atmospheric chart"/>
                    <figcaption>Figure 1: Atmospheric Storm Chart</figcaption>
                  </figure>
                  <svg viewBox="0 0 100 60" width="100" height="60" aria-label="Triangle Diagram">
                    <polygon points="10,50 50,10 90,50" fill="#224488" stroke="#000" stroke-width="2"/>
                  </svg>
                  <math display="block"><msup><mi>E</mi><mn>2</mn></msup><mo>=</mo><mfrac><mi>a</mi><mi>b</mi></mfrac></math>
                  <ol type="I"><li>First Roman item</li><li>Second Roman item</li></ol>
                  <table style="border-collapse: collapse">
                    <caption>Table 1: Storm Metrics</caption>
                    <thead><tr><th colspan="2">Summary</th></tr></thead>
                    <tbody><tr><td>Wind</td><td>120 kt</td></tr></tbody>
                  </table>
                  <aside id="fn1" epub:type="footnote"><p>1. A native Kindle popup footnote.</p></aside>
                </body></html>"##
                    .as_bytes(),
            )
            .unwrap();

            zip.start_file("OEBPS/fonts/custom.ttf", opts).unwrap();
            zip.write_all(&fake_ttf).unwrap();
            zip.start_file("OEBPS/images/cover.jpg", opts).unwrap();
            zip.write_all(&cov_bytes).unwrap();
            zip.start_file("OEBPS/images/diagram.jpg", opts).unwrap();
            zip.write_all(&fig_bytes).unwrap();
            zip.finish().unwrap();
        }

        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: epub_path,
            title: "The Grand KFX Atlas".into(),
            author: "Elena Vance".into(),
            asin: "B09TEST123".into(),
            ..Default::default()
        };
        let out_dir = root.join("out");
        let res = convert(&job, &out_dir, |_, _, _| {}).unwrap();
        let data = fs::read(&res.output).unwrap();
        let kfx = KfxContainer::deserialize(&data).unwrap();

        // Verify $262 embedded font + $418 raw font
        assert!(kfx.entities.iter().any(|e| e.ftype == 262));
        assert!(kfx.entities.iter().any(|e| e.ftype == 418));
        // Verify $692 path_bundle (for inline SVG KVG + MathML)
        assert!(kfx.entities.iter().any(|e| e.ftype == 692));
        // Verify $756 ruby_content
        assert!(kfx.entities.iter().any(|e| e.ftype == 756));
        // Verify $585 features: yj_ruby, yj_mathml, yj_table, yj.illustrated_layout
        let feats_ion = kfx
            .root_ion(585)
            .unwrap()
            .field(590)
            .unwrap()
            .as_list()
            .unwrap();
        let feat_names: Vec<&str> = feats_ion
            .iter()
            .filter_map(|f| f.field(492).and_then(IonValue::as_str))
            .collect();
        assert!(feat_names.contains(&"yj_ruby"));
        assert!(feat_names.contains(&"yj_mathml"));
        assert!(feat_names.contains(&"yj_table"));
        assert!(feat_names.contains(&"yj.illustrated_layout"));
        // Verify $490 rich metadata & book_navigation.pages
        let cats = kfx
            .root_ion(490)
            .unwrap()
            .field(491)
            .unwrap()
            .as_list()
            .unwrap();
        let title_cat = cats
            .iter()
            .find(|c| c.field(495).and_then(IonValue::as_str) == Some("kindle_title_metadata"))
            .unwrap();
        let title_entries = title_cat.field(258).unwrap().as_list().unwrap();
        let meta_val = |key: &str| {
            title_entries
                .iter()
                .find(|e| e.field(492).and_then(IonValue::as_str) == Some(key))
                .and_then(|e| e.field(307).and_then(IonValue::as_str))
        };
        assert_eq!(meta_val("publisher"), Some("Kindle Thing Press"));
        assert_eq!(meta_val("illustrator"), Some("Sora Takahashi"));
        assert_eq!(meta_val("issue_date"), Some("2026-05-01"));
        assert_eq!(
            meta_val("title_pronunciation"),
            Some("Grand KFX Atlas, The")
        );
        assert_eq!(meta_val("author_pronunciation"), Some("Vance, Elena"));
        assert_eq!(meta_val("cde_content_type"), Some("EBOK"));
        assert!(
            !cats
                .iter()
                .any(|c| { c.field(495).and_then(IonValue::as_str) == Some("book_navigation") }),
            "$490 must not emit synthetic book_navigation category"
        );
        // Verify $389 nav containers include page_list ($237) and landmarks ($236 with $400 loi & $401 lot)
        let nav_orders = kfx.root_ion(389).unwrap().as_list().unwrap();
        let nav_list = nav_orders[0].field(392).unwrap().as_list().unwrap();
        let nav_types: Vec<u32> = nav_list
            .iter()
            .filter_map(|nc| {
                let inner = match nc {
                    IonValue::Annotated(_, b) => b.as_ref(),
                    o => o,
                };
                inner.field(235).and_then(IonValue::as_symbol)
            })
            .collect();
        assert!(nav_types.contains(&237), "missing $237 page_list");
        assert!(nav_types.contains(&236), "missing $236 landmarks");
        let landmarks_nc = nav_list
            .iter()
            .map(|nc| match nc {
                IonValue::Annotated(_, b) => b.as_ref(),
                o => o,
            })
            .find(|nc| nc.field(235).and_then(IonValue::as_symbol) == Some(236))
            .unwrap();
        let lm_kinds: Vec<u32> = landmarks_nc
            .field(247)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .filter_map(|u| {
                let inner = match u {
                    IonValue::Annotated(_, b) => b.as_ref(),
                    o => o,
                };
                inner.field(238).and_then(IonValue::as_symbol)
            })
            .collect();
        assert!(lm_kinds.contains(&400), "missing $400 loi landmark");
        assert!(lm_kinds.contains(&401), "missing $401 lot landmark");
        assert!(
            !lm_kinds.contains(&408),
            "invalid $408 End-of-Book landmark must not be emitted"
        );
        // Verify $538 accessibility semantic_groups ($855/$856)
        assert!(kfx.root_ion(538).unwrap().field(855).is_some());

        // Deep Ion audit of storylines ($259), styles ($157), sections ($260), and full KFX spec invariants
        assert_kfx_spec_invariants(&kfx);
        let stories: Vec<&IonValue> = kfx
            .entities
            .iter()
            .filter(|e| e.ftype == 259)
            .filter_map(|e| match &e.payload {
                crate::engine::kfx::EntityPayload::Ion(v) => Some(v),
                _ => None,
            })
            .collect();
        let styles: Vec<&IonValue> = kfx
            .entities
            .iter()
            .filter(|e| e.ftype == 157)
            .filter_map(|e| match &e.payload {
                crate::engine::kfx::EntityPayload::Ion(v) => Some(v),
                _ => None,
            })
            .collect();
        let sections: Vec<&IonValue> = kfx
            .entities
            .iter()
            .filter(|e| e.ftype == 260)
            .filter_map(|e| match &e.payload {
                crate::engine::kfx::EntityPayload::Ion(v) => Some(v),
                _ => None,
            })
            .collect();

        // Storyline assertions: popup noteref ($616:$617), footnote target ($615:$281 + $183:$455),
        // sidebar ($615:$280), caption ($615:$453), ruby ($757/$758), KVG ($159:$272),
        // MathML ($615:$688 & $615:$689), pan-zoom ($684:$441), upper-roman list ($100:$345), table metadata ($821)
        assert!(
            stories.iter().any(|s| ion_has_field_sym(s, 616, 617)),
            "missing $616:$617 footnote popup ref"
        );
        assert!(
            stories
                .iter()
                .any(|s| ion_has_field_sym(s, 615, 281) && ion_has_field_sym(s, 183, 455)),
            "missing $615:$281 + $183:$455 footnote target"
        );
        assert!(
            stories.iter().any(|s| ion_has_field_sym(s, 615, 280)),
            "missing $615:$280 sidebar"
        );
        assert!(
            stories.iter().any(|s| ion_has_field_sym(s, 615, 453)),
            "missing $615:$453 caption"
        );
        assert!(
            stories
                .iter()
                .any(|s| ion_has_field(s, 757) && ion_has_field(s, 758)),
            "missing $757/$758 ruby reference in storyline"
        );
        let ruby_entity = kfx
            .entities
            .iter()
            .find(|e| e.ftype == 756)
            .and_then(|e| match &e.payload {
                crate::engine::kfx::EntityPayload::Ion(v) => Some(v),
                _ => None,
            })
            .unwrap();
        assert!(
            ion_contains_string(ruby_entity, "かんじ"),
            "ruby_content $756 missing furigana text かんじ"
        );
        assert!(
            stories.iter().any(|s| ion_has_field_sym(s, 159, 272)),
            "missing $159:$272 KVG vector graphic in storyline"
        );
        assert!(
            stories
                .iter()
                .any(|s| ion_has_field_sym(s, 615, 688) && ion_has_field_sym(s, 615, 689)),
            "missing $615:$688/$689 MathML in storyline"
        );
        assert!(
            stories.iter().any(|s| ion_has_field_sym(s, 684, 441)),
            "missing $684:$441 pan_zoom_viewer"
        );
        assert!(
            stories.iter().any(|s| ion_has_field_sym(s, 100, 345)),
            "missing $100:$345 upper-roman list style"
        );
        assert!(
            stories.iter().any(|s| ion_has_field(s, 821)),
            "missing $821 table_metadata"
        );

        // Style assertions: drop cap ($125/$126), first-line small caps ($622/$623),
        // rasterized gradient background ($479/$482/$483/$484:$487, no broken $71),
        // rounded borders ($459-$462), shadow ($496), colspan ($148:2), float ($140:$59),
        // overline ($554), nowrap ($45:true, no invalid $716:$715), word-break ($569:$570), bidi isolate ($674:$676)
        assert!(
            styles
                .iter()
                .any(|s| ion_has_field(s, 125) && ion_has_field(s, 126)),
            "missing $125/$126 drop cap style"
        );
        assert!(
            styles
                .iter()
                .any(|s| ion_has_field(s, 622) && ion_has_field(s, 623)),
            "missing $622/$623 first-line small caps style"
        );
        assert!(
            styles.iter().any(|s| {
                ion_has_field(s, 479)
                    && ion_has_field(s, 482)
                    && ion_has_field(s, 483)
                    && ion_has_field_sym(s, 484, 487)
            }),
            "missing $479/$482/$483/$484:$487 rasterized gradient background_image style"
        );
        assert!(
            styles.iter().any(|s| ion_has_field(s, 71)),
            "expected native $71 fill_gradient on $157 style for linear/radial CSS gradient"
        );
        assert!(
            kfx.entities.iter().any(|e| e.ftype == 263),
            "expected top-level $263 gradient entity"
        );
        assert!(
            styles
                .iter()
                .any(|s| (459..=462).all(|sid| ion_has_field(s, sid))),
            "missing $459-$462 border-radius styles"
        );
        assert!(
            styles.iter().any(|s| ion_has_field(s, 496)),
            "missing $496 box-shadow style"
        );
        assert!(
            styles
                .iter()
                .any(|s| s.field(148).and_then(IonValue::as_i64) == Some(2)),
            "missing $148 colspan=2 style"
        );
        assert!(
            styles.iter().any(|s| ion_has_field_sym(s, 140, 59)),
            "missing $140:$59 float-left style"
        );
        assert!(
            styles.iter().any(|s| ion_has_field_sym(s, 554, 328)),
            "missing $554 overline style"
        );
        assert!(
            styles
                .iter()
                .any(|s| matches!(s.field(45), Some(IonValue::Bool(true)))),
            "missing $45:true white-space nowrap (no_break) style"
        );
        assert!(
            !styles.iter().any(|s| ion_has_field(s, 716)),
            "invalid $716:$715 must not be emitted on $157 styles"
        );
        assert!(
            styles.iter().any(|s| ion_has_field_sym(s, 569, 570)),
            "missing $569:$570 word-break break-all style"
        );
        assert!(
            styles.iter().any(|s| ion_has_field_sym(s, 674, 676)),
            "missing $674:$676 bidi isolate style"
        );
        // Illustrated Layout full-bleed `$141` page template (`$56: 100%`, `$57: 100%`, `$156: $324`,
        // `$645`, child `$157: s_il_body` with `$639..$642: 100`)
        assert!(
            sections
                .iter()
                .any(|s| ion_has_field(s, 645) && ion_has_field(s, 56) && ion_has_field(s, 57)),
            "missing Amazon full-bleed Illustrated Layout page template in $260 section"
        );
        assert!(
            styles
                .iter()
                .any(|s| s.field(639) == Some(&IonValue::dec_int(100)) && ion_has_field(s, 52)),
            "missing s_il_body $157 style with +100% user margins and top clearance"
        );

        // Verify generated sidecars (lockscreen cover thumbnail + X-Ray .asc + Word Wise .kll)
        let sidecars_dir = out_dir.join("sidecars");
        assert!(
            sidecars_dir
                .join("thumbnail_B09TEST123_EBOK_portrait.jpg")
                .is_file()
        );
        assert!(sidecars_dir.join("XRAY.entities.B09TEST123.asc").is_file());
        assert!(
            sidecars_dir
                .join("LanguageLayer.en.B09TEST123.kll")
                .is_file()
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn converts_cbt_tar_archive_with_rich_comic_info_and_pdf_print_replica() {
        use crate::engine::{ion::IonValue, kfx::KfxContainer};
        use image::{ImageFormat, Rgb, RgbImage};
        use std::io::Cursor;

        let root = std::env::temp_dir().join(format!("kt-cbt-pdf-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();

        // 1. Build a .cbt (TAR) comic archive with rich ComicInfo.xml + 3 pages
        let cbt_path = root.join("sample-manga.cbt");
        let make_tar_entry = |name: &str, data: &[u8], out: &mut Vec<u8>| {
            let mut hdr = [0u8; 512];
            hdr[..name.len()].copy_from_slice(name.as_bytes());
            hdr[100..107].copy_from_slice(b"0000644");
            let sz = format!("{:011o}", data.len());
            hdr[124..135].copy_from_slice(sz.as_bytes());
            hdr[156] = b'0';
            hdr[257..263].copy_from_slice(b"ustar\0");
            hdr[263..265].copy_from_slice(b"00");
            hdr[148..156].fill(b' ');
            let cksum: u32 = hdr.iter().map(|&b| b as u32).sum();
            let cs = format!("{cksum:06o}\0 ");
            hdr[148..156].copy_from_slice(cs.as_bytes());
            out.extend_from_slice(&hdr);
            out.extend_from_slice(data);
            let pad = (512 - (data.len() % 512)) % 512;
            out.resize(out.len() + pad, 0);
        };
        let mut tar_bytes = Vec::new();
        let comic_xml = br#"<?xml version="1.0"?>
            <ComicInfo>
              <Series>Blade of Dawn</Series>
              <Number>03</Number>
              <Writer>Kenji Sato</Writer>
              <Penciller>Aoi Mori</Penciller>
              <Publisher>Shonen Test</Publisher>
              <Summary>Epic samurai adventure.</Summary>
              <Year>2025</Year><Month>4</Month><Day>12</Day>
              <Manga>YesAndRightToLeft</Manga>
              <LanguageISO>ja</LanguageISO>
            </ComicInfo>"#;
        make_tar_entry("ComicInfo.xml", comic_xml, &mut tar_bytes);
        for p in 1..=3u8 {
            let img = RgbImage::from_pixel(600, 900, Rgb([230, 220 - p * 20, 210]));
            let mut jpg = Vec::new();
            img.write_to(&mut Cursor::new(&mut jpg), ImageFormat::Jpeg)
                .unwrap();
            make_tar_entry(&format!("00{p}.jpg"), &jpg, &mut tar_bytes);
        }
        tar_bytes.resize(tar_bytes.len() + 1024, 0);
        fs::write(&cbt_path, &tar_bytes).unwrap();

        let info = inspect_source(&cbt_path, &root.join("insp-cbt")).unwrap();
        assert_eq!(info.kind, "comic");
        assert_eq!(info.title, "sample-manga");
        assert_eq!(info.author, "Kenji Sato");
        assert_eq!(info.direction, "rtl");
        assert_eq!(info.pages, 3);

        let cbt_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: cbt_path,
            title: info.title,
            author: info.author,
            direction: "rtl".into(),
            facing_pages: true,
            thumbnails: true,
            auto_contrast: true,
            ..Default::default()
        };
        let cbt_res = convert(&cbt_job, &root.join("out-cbt"), |_, _, _| {}).unwrap();
        assert_eq!(cbt_res.pages, 3);
        let cbt_kfx = KfxContainer::deserialize(&fs::read(&cbt_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&cbt_kfx);
        let cats = cbt_kfx
            .root_ion(490)
            .unwrap()
            .field(491)
            .unwrap()
            .as_list()
            .unwrap();
        let title_cat = cats
            .iter()
            .find(|c| c.field(495).and_then(IonValue::as_str) == Some("kindle_title_metadata"))
            .unwrap();
        let entries = title_cat.field(258).unwrap().as_list().unwrap();
        assert!(entries.iter().any(|e| {
            e.field(492).and_then(IonValue::as_str) == Some("publisher")
                && e.field(307).and_then(IonValue::as_str) == Some("Shonen Test")
        }));
        assert!(entries.iter().any(|e| {
            e.field(492).and_then(IonValue::as_str) == Some("issue_date")
                && e.field(307).and_then(IonValue::as_str) == Some("2025-04-12")
        }));

        // 2. Build a minimal PDF and convert through books::inspect_source + books::convert
        let pdf_path = root.join("manual.pdf");
        let pdf_bytes = b"%PDF-1.4\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >> endobj\n\
4 0 obj << /Title (Field Guide) /Author (Ada Lovelace) >> endobj\n\
trailer << /Root 1 0 R /Info 4 0 R >>\n%%EOF\n";
        fs::write(&pdf_path, pdf_bytes).unwrap();
        let pdf_info = inspect_source(&pdf_path, &root.join("insp-pdf")).unwrap();
        assert_eq!(pdf_info.title, "Field Guide");
        assert_eq!(pdf_info.author, "Ada Lovelace");
        assert_eq!(pdf_info.pages, 1);

        let pdf_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: pdf_path,
            title: pdf_info.title,
            author: pdf_info.author,
            ..Default::default()
        };
        let pdf_res = convert(&pdf_job, &root.join("out-pdf"), |_, _, _| {}).unwrap();
        assert_eq!(pdf_res.pages, 1);
        let pdf_kfx = KfxContainer::deserialize(&fs::read(&pdf_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&pdf_kfx);
        let pdf_feats = pdf_kfx
            .root_ion(585)
            .unwrap()
            .field(590)
            .unwrap()
            .as_list()
            .unwrap();
        assert!(
            pdf_feats
                .iter()
                .any(|f| f.field(492).and_then(IonValue::as_str) == Some("yj_pdf_support"))
        );
        assert!(
            pdf_feats
                .iter()
                .any(|f| f.field(492).and_then(IonValue::as_str) == Some("yj_textbook"))
        );
        assert!(
            !pdf_feats.iter().any(|f| {
                f.field(492).and_then(IonValue::as_str) == Some("yj_pdf_backed_fixed_layout")
            }),
            "Print Replica (yj_fixed_layout: 2) must not emit yj_pdf_backed_fixed_layout v2.0"
        );

        let _ = fs::remove_dir_all(root);
    }

    // ---- Pure-Rust KFX structural spec self-auditor (mirrors kfxlib invariants) ----

    fn ion_has_field(val: &crate::engine::ion::IonValue, sid: u32) -> bool {
        use crate::engine::ion::IonValue;
        match val {
            IonValue::Struct(fields) => fields
                .iter()
                .any(|(k, v)| *k == sid || ion_has_field(v, sid)),
            IonValue::List(items) | IonValue::SExp(items) => {
                items.iter().any(|v| ion_has_field(v, sid))
            }
            IonValue::Annotated(_, inner) => ion_has_field(inner, sid),
            _ => false,
        }
    }

    fn ion_has_field_sym(val: &crate::engine::ion::IonValue, sid: u32, target_sym: u32) -> bool {
        use crate::engine::ion::IonValue;
        match val {
            IonValue::Struct(fields) => fields.iter().any(|(k, v)| {
                (*k == sid && v.as_symbol() == Some(target_sym))
                    || ion_has_field_sym(v, sid, target_sym)
            }),
            IonValue::List(items) | IonValue::SExp(items) => {
                items.iter().any(|v| ion_has_field_sym(v, sid, target_sym))
            }
            IonValue::Annotated(_, inner) => ion_has_field_sym(inner, sid, target_sym),
            _ => false,
        }
    }

    fn ion_contains_string(val: &crate::engine::ion::IonValue, needle: &str) -> bool {
        use crate::engine::ion::IonValue;
        match val {
            IonValue::String(s) => s.contains(needle),
            IonValue::Struct(fields) => fields.iter().any(|(_, v)| ion_contains_string(v, needle)),
            IonValue::List(items) | IonValue::SExp(items) => {
                items.iter().any(|v| ion_contains_string(v, needle))
            }
            IonValue::Annotated(_, inner) => ion_contains_string(inner, needle),
            _ => false,
        }
    }

    fn collect_field_symbols(
        val: &crate::engine::ion::IonValue,
        sid: u32,
        out: &mut std::collections::BTreeSet<u32>,
    ) {
        use crate::engine::ion::IonValue;
        match val {
            IonValue::Struct(fields) => {
                for (k, v) in fields {
                    if *k == sid
                        && let Some(sym) = v.as_symbol()
                    {
                        out.insert(sym);
                    }
                    collect_field_symbols(v, sid, out);
                }
            }
            IonValue::List(items) | IonValue::SExp(items) => {
                for item in items {
                    collect_field_symbols(item, sid, out);
                }
            }
            IonValue::Annotated(_, inner) => collect_field_symbols(inner, sid, out),
            _ => {}
        }
    }

    fn assert_kfx_spec_invariants(kfx: &crate::engine::kfx::KfxContainer) {
        use crate::engine::{ion::IonValue, kfx::EntityPayload};
        use std::collections::{BTreeSet, HashMap, HashSet};

        // 1. Required root fragments must be present for every CONT .kfx container
        for req_ftype in [585u32, 490, 258, 538, 389, 264, 265, 419] {
            assert!(
                kfx.root_ion(req_ftype).is_some(),
                "KFX container missing required root entity ${req_ftype}"
            );
        }

        // 2. Feature flags and $550 location_map rules
        let feats_list = kfx
            .root_ion(585)
            .unwrap()
            .field(590)
            .and_then(IonValue::as_list)
            .expect("$585 missing $590 features list");
        let is_pdf_replica = feats_list
            .iter()
            .any(|f| f.field(492).and_then(IonValue::as_str) == Some("yj_pdf_support"));
        assert!(
            !feats_list.iter().any(|f| {
                f.field(492).and_then(IonValue::as_str) == Some("yj_pdf_backed_fixed_layout")
            }),
            "$585 must never emit unsupported yj_pdf_backed_fixed_layout"
        );
        assert_eq!(
            kfx.root_ion(550).is_some(),
            !is_pdf_replica,
            "$550 location_map presence mismatch (is_pdf_replica={is_pdf_replica})"
        );

        // 2b. $490 must not emit synthetic book_navigation category or non-standard title keys
        if let Some(cats) = kfx
            .root_ion(490)
            .and_then(|m| m.field(491))
            .and_then(IonValue::as_list)
        {
            for cat in cats {
                let cat_name = cat.field(495).and_then(IonValue::as_str).unwrap_or("");
                assert_ne!(
                    cat_name, "book_navigation",
                    "$490 must not emit synthetic book_navigation category"
                );
                if cat_name == "kindle_title_metadata"
                    && let Some(entries) = cat.field(258).and_then(IonValue::as_list)
                {
                    for entry in entries {
                        if let Some(key) = entry.field(492).and_then(IonValue::as_str) {
                            assert!(
                                !matches!(
                                    key,
                                    "title_sort"
                                        | "author_sort"
                                        | "series_name"
                                        | "series_position"
                                        | "subject"
                                ),
                                "non-standard $490 kindle_title_metadata key: {key}"
                            );
                        }
                    }
                }
            }
        }

        // 3. $593 format_capabilities must declare kfxgen.textBlock v1 iff any $145 content entity exists
        let has_content_145 = kfx.entities.iter().any(|e| e.ftype == 145);
        let has_textblock_cap = kfx.format_capabilities.as_list().is_some_and(|caps| {
            caps.iter().any(|c| {
                c.field(492).and_then(IonValue::as_str) == Some("kfxgen.textBlock")
                    && c.field(5).and_then(IonValue::as_i64) == Some(1)
            })
        });
        assert_eq!(
            has_textblock_cap, has_content_145,
            "kfxgen.textBlock capability ({has_textblock_cap}) must match presence of $145 content entities ({has_content_145})"
        );

        // 4. Index sections, storylines, resources, fonts, raw media, raw fonts
        let mut sections_set = HashSet::new();
        let mut storylines_set = HashSet::new();
        let mut resources_set = HashSet::new();
        let mut raw_media_set = HashSet::new();
        let mut raw_fonts_set = HashSet::new();

        for ent in &kfx.entities {
            match ent.ftype {
                260 => {
                    if let Some(fid) = ent.fid {
                        sections_set.insert(fid);
                    }
                }
                259 => {
                    if let Some(fid) = ent.fid {
                        storylines_set.insert(fid);
                    }
                }
                164 => {
                    if let Some(fid) = ent.fid {
                        resources_set.insert(fid);
                    }
                }
                417 => {
                    if let Some(fid) = ent.fid {
                        let non_empty = match &ent.payload {
                            EntityPayload::Raw(b) => !b.is_empty(),
                            EntityPayload::RawBlob(b) => !b.is_empty(),
                            EntityPayload::Ion(_) | EntityPayload::EncodedIon(_) => false,
                        };
                        assert!(non_empty, "empty $417 raw media entity fid={fid}");
                        raw_media_set.insert(fid);
                    }
                }
                418 => {
                    if let Some(fid) = ent.fid {
                        let non_empty = match &ent.payload {
                            EntityPayload::Raw(b) => !b.is_empty(),
                            EntityPayload::RawBlob(b) => !b.is_empty(),
                            EntityPayload::Ion(_) | EntityPayload::EncodedIon(_) => false,
                        };
                        assert!(non_empty, "empty $418 raw font entity fid={fid}");
                        raw_fonts_set.insert(fid);
                    }
                }
                _ => {}
            }
        }

        // 5. Every $260 section references at most 1 distinct $259 storyline across its $141 templates
        for ent in kfx.entities.iter().filter(|e| e.ftype == 260) {
            let EntityPayload::Ion(val) = &ent.payload else {
                panic!("$260 section must be Ion");
            };
            let templates = val
                .field(141)
                .and_then(IonValue::as_list)
                .expect("$260 section missing $141 page_templates");
            assert!(!templates.is_empty(), "$260 section has empty $141");
            let mut story_refs = BTreeSet::new();
            for tpl in templates {
                collect_field_symbols(tpl, 176, &mut story_refs);
            }
            assert!(
                story_refs.len() <= 1,
                "$260 section {:?} references multiple storylines: {story_refs:?}",
                ent.fid
            );
            for story_sid in story_refs {
                assert!(
                    storylines_set.contains(&story_sid),
                    "$260 section references missing $259 storyline sid={story_sid}"
                );
            }
            // Amazon KFX layout invariants:
            // - `$156: $438` (`facing_page`) MUST have no `$66`/`$67`/`$140` on PT and EXACTLY 2 `scale_fit` children in `$259`.
            // - `$656: true` (`yj.enable_connected_dps`) MUST use `$156: $323` and EXACTLY 1 `scale_fit` child in `$259`.
            for tpl in templates {
                let layout = tpl.field(156).and_then(IonValue::as_symbol);
                if layout == Some(438) {
                    assert!(
                        tpl.field(66).is_none()
                            && tpl.field(67).is_none()
                            && tpl.field(140).is_none(),
                        "$438 facing_page PT must not carry $66/$67/$140"
                    );
                    let story_sid = tpl.field(176).and_then(IonValue::as_symbol).unwrap();
                    let story = kfx.entity_ion(259, story_sid).unwrap();
                    let children = story.field(146).and_then(IonValue::as_list).unwrap();
                    assert_eq!(
                        children.len(),
                        2,
                        "$438 facing_page storyline must have exactly 2 children"
                    );
                    for child in children {
                        assert_eq!(
                            child.field(156).and_then(IonValue::as_symbol),
                            Some(326),
                            "$438 child must use $326 scale_fit"
                        );
                    }
                } else if tpl.field(656) == Some(&IonValue::Bool(true)) {
                    assert_eq!(
                        layout,
                        Some(323),
                        "Connected Page Spread ($656) PT must use $323 vertical"
                    );
                    let story_sid = tpl.field(176).and_then(IonValue::as_symbol).unwrap();
                    let story = kfx.entity_ion(259, story_sid).unwrap();
                    let children = story.field(146).and_then(IonValue::as_list).unwrap();
                    assert_eq!(
                        children.len(),
                        1,
                        "Connected Page Spread storyline must have exactly 1 child"
                    );
                }
            }
        }

        // 6. Every $164 external_resource ($165, $636 tiles, $214 thumb) and $262 font resolves cleanly
        for ent in kfx.entities.iter().filter(|e| e.ftype == 164) {
            let EntityPayload::Ion(val) = &ent.payload else {
                panic!("$164 resource must be Ion");
            };
            if let Some(loc) = val.field(165).and_then(IonValue::as_str) {
                let raw_sid = kfx
                    .symtab
                    .lookup(loc)
                    .unwrap_or_else(|| panic!("$164 location '{loc}' missing from symtab"));
                assert!(
                    raw_media_set.contains(&raw_sid),
                    "$164 location '{loc}' missing $417 raw media entity"
                );
            }
            if let Some(rows) = val.field(636).and_then(IonValue::as_list) {
                assert!(!rows.is_empty(), "$164 $636 yj.tiles must not be empty");
                for row in rows {
                    let cols = row.as_list().expect("$636 row must be list");
                    for cell in cols {
                        let loc = cell.as_str().expect("$636 tile ref must be string");
                        let raw_sid = kfx
                            .symtab
                            .lookup(loc)
                            .unwrap_or_else(|| panic!("$636 tile '{loc}' missing from symtab"));
                        assert!(
                            raw_media_set.contains(&raw_sid),
                            "$636 tile '{loc}' missing $417 raw media entity"
                        );
                    }
                }
            }
            if let Some(variants) = val.field(635).and_then(IonValue::as_list) {
                assert!(
                    val.field(165).is_some(),
                    "$164 with $635 yj.variants must also keep an SD $165 fallback"
                );
                for v in variants {
                    let v_sid = v
                        .as_symbol()
                        .expect("$635 yj.variants entry must be a symbol");
                    assert!(
                        resources_set.contains(&v_sid),
                        "$635 variant sid={v_sid} missing $164 resource"
                    );
                }
            }
            if let Some(thumb) = val.field(214) {
                let inner = match thumb {
                    IonValue::Annotated(_, b) => b.as_ref(),
                    o => o,
                };
                let t_sid = inner
                    .as_symbol()
                    .expect("$214 thumbnail reference must be a symbol");
                assert!(
                    resources_set.contains(&t_sid),
                    "$214 thumbnail sid={t_sid} missing $164 resource"
                );
            }
        }
        for ent in kfx.entities.iter().filter(|e| e.ftype == 262) {
            assert!(
                ent.fid.is_none(),
                "$262 font must be a root fragment (fid: None)"
            );
            let EntityPayload::Ion(val) = &ent.payload else {
                panic!("$262 font must be Ion");
            };
            assert!(
                val.field(160).is_none() && val.field(161).is_none(),
                "$262 font must omit non-standard $160 and bogus $161 fields"
            );
            let loc = val
                .field(165)
                .and_then(IonValue::as_str)
                .expect("$262 font missing $165 location");
            assert!(
                loc.starts_with("resource/font"),
                "$262 font $165 location must use resource/fontN.ext, got '{loc}'"
            );
            let raw_sid = kfx
                .symtab
                .lookup(loc)
                .unwrap_or_else(|| panic!("$262 font location '{loc}' missing from symtab"));
            assert!(
                raw_fonts_set.contains(&raw_sid),
                "$262 font location '{loc}' missing $418 raw font entity"
            );
        }

        // 7. Reading orders ($538.$169) <-> position maps ($264/$265/$550 or $611/$609) <-> $389 book_navigation
        let reading_orders = kfx
            .root_ion(538)
            .unwrap()
            .field(169)
            .and_then(IonValue::as_list)
            .expect("$538 missing $169 reading_orders");
        assert!(!reading_orders.is_empty(), "$169 reading_orders is empty");

        let mut expected_sec_order: Vec<u32> = Vec::new();
        let mut expected_order_names: Vec<u32> = Vec::new();
        for ro in reading_orders {
            let ro_name = ro
                .field(178)
                .and_then(IonValue::as_symbol)
                .expect("reading order missing $178 name");
            expected_order_names.push(ro_name);
            let secs = ro
                .field(170)
                .and_then(IonValue::as_list)
                .expect("reading order missing $170 sections");
            assert!(!secs.is_empty(), "reading order {ro_name} has 0 sections");
            for s in secs {
                let sec_sid = s.as_symbol().expect("section entry must be symbol");
                assert!(
                    sections_set.contains(&sec_sid),
                    "$169 references missing $260 section sid={sec_sid}"
                );
                expected_sec_order.push(sec_sid);
            }
        }

        let pos_map = kfx
            .root_ion(264)
            .unwrap()
            .as_list()
            .expect("$264 position_map must be list");
        let pos_map_secs: Vec<u32> = pos_map
            .iter()
            .map(|e| {
                e.field(174)
                    .and_then(IonValue::as_symbol)
                    .expect("$264 entry missing $174 section_name")
            })
            .collect();
        assert_eq!(
            pos_map_secs, expected_sec_order,
            "$264 position_map section sequence must match $169 reading_orders exactly"
        );

        let mut all_pos_eids = HashSet::new();
        for entry in pos_map {
            let eids = entry
                .field(181)
                .and_then(IonValue::as_list)
                .expect("$264 entry missing $181 contains list");
            for item in eids {
                let eid = item
                    .as_i64()
                    .or_else(|| item.field(155).and_then(IonValue::as_i64))
                    .expect("$264 $181 element must have EID");
                assert!(
                    all_pos_eids.insert(eid),
                    "duplicate EID {eid} in $264 position_map"
                );
            }
        }

        let pid_map = kfx
            .root_ion(265)
            .unwrap()
            .as_list()
            .expect("$265 position_id_map must be list");
        assert!(
            pid_map.len() >= 2,
            "$265 position_id_map must have at least 1 entry + sentinel"
        );
        let mut prev_pid: Option<i64> = None;
        let mut eid_to_pid: HashMap<i64, i64> = HashMap::new();
        for (idx, row) in pid_map.iter().enumerate() {
            let pid = row
                .field(184)
                .and_then(IonValue::as_i64)
                .expect("$265 missing $184 pid");
            let eid = row
                .field(185)
                .and_then(IonValue::as_i64)
                .expect("$265 missing $185 eid");
            if let Some(prev) = prev_pid {
                assert!(
                    pid >= prev,
                    "$265 PIDs must be non-decreasing ({prev} -> {pid})"
                );
            } else {
                assert_eq!(pid, 0, "$265 must start at PID 0");
            }
            prev_pid = Some(pid);
            if idx + 1 == pid_map.len() {
                assert_eq!(eid, 0, "$265 final sentinel must have EID 0");
            } else {
                assert!(
                    all_pos_eids.contains(&eid),
                    "$265 references EID {eid} missing from $264 position_map"
                );
                eid_to_pid.entry(eid).or_insert(pid);
            }
        }

        // C3 invariant: $550 location_map must never jump backward in PID order
        if let Some(loc_map) = kfx.root_ion(550).and_then(IonValue::as_list) {
            for ro_loc in loc_map {
                if let Some(locs) = ro_loc.field(182).and_then(IonValue::as_list) {
                    let mut prev_loc_pid: Option<i64> = None;
                    for loc in locs {
                        if let Some(eid) = loc.field(155).and_then(IonValue::as_i64)
                            && let Some(&base_pid) = eid_to_pid.get(&eid)
                        {
                            let off = loc.field(143).and_then(IonValue::as_i64).unwrap_or(0);
                            let abs_pid = base_pid + off;
                            if let Some(prev) = prev_loc_pid {
                                assert!(
                                    abs_pid >= prev,
                                    "$550 location_map jumped backward in PID ({prev} -> {abs_pid})"
                                );
                            }
                            prev_loc_pid = Some(abs_pid);
                        }
                    }
                }
            }
        }

        // 8. $389 book_navigation covers every reading order and uses only valid nav_type symbols
        let nav_orders = kfx
            .root_ion(389)
            .unwrap()
            .as_list()
            .expect("$389 book_navigation must be list");
        let nav_order_names: Vec<u32> = nav_orders
            .iter()
            .filter_map(|o| o.field(178).and_then(IonValue::as_symbol))
            .collect();
        for ro_name in expected_order_names {
            assert!(
                nav_order_names.contains(&ro_name),
                "$389 book_navigation missing reading order ${ro_name}"
            );
        }
        const VALID_NAV_TYPES: &[u32] = &[212, 236, 237, 213, 214, 798];
        for nav_order in nav_orders {
            if let Some(containers) = nav_order.field(392).and_then(IonValue::as_list) {
                for nc in containers {
                    let inner = match nc {
                        IonValue::Annotated(_, b) => b.as_ref(),
                        o => o,
                    };
                    let ntype = inner
                        .field(235)
                        .and_then(IonValue::as_symbol)
                        .expect("nav container missing $235 nav_type");
                    assert!(
                        VALID_NAV_TYPES.contains(&ntype),
                        "invalid top-level $235 nav_type: ${ntype}"
                    );
                }
            }
        }
    }

    #[test]
    fn japanese_vertical_mixed_writing_and_arabic_rtl_epubs_compile_cleanly() {
        use crate::engine::{ion::IonValue, kfx::KfxContainer};
        use std::io::Write as _;

        let root = temp_dir("cjk-rtl-epub");
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);

        // 1. Japanese vertical + mixed horizontal writing + tate-chu-yoko + emphasis dots + ruby
        let ja_epub = root.join("japanese-vertical.epub");
        {
            let mut zip = zip::ZipWriter::new(fs::File::create(&ja_epub).unwrap());
            zip.start_file("META-INF/container.xml", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            )
            .unwrap();
            zip.start_file("OEBPS/content.opf", opts).unwrap();
            zip.write_all(
                r#"<?xml version="1.0"?>
                <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
                  <metadata>
                    <dc:title>縦書きの物語</dc:title>
                    <dc:creator>夏目漱石</dc:creator>
                    <dc:language>ja</dc:language>
                  </metadata>
                  <manifest>
                    <item id="css" href="style.css" media-type="text/css"/>
                    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
                  </manifest>
                  <spine page-progression-direction="rtl">
                    <itemref idref="ch1"/>
                  </spine>
                </package>"#
                    .as_bytes(),
            )
            .unwrap();
            zip.start_file("OEBPS/style.css", opts).unwrap();
            zip.write_all(
                br#"
                body { writing-mode: vertical-rl; }
                .horiz { writing-mode: horizontal-tb; }
                .tcy { text-combine-upright: all; }
                .emph { text-emphasis-style: filled sesame; }
                "#,
            )
            .unwrap();
            zip.start_file("OEBPS/ch1.xhtml", opts).unwrap();
            zip.write_all(
                r#"<?xml version="1.0" encoding="UTF-8"?>
                <html xmlns="http://www.w3.org/1999/xhtml">
                <head><link rel="stylesheet" href="style.css"/></head>
                <body>
                  <p><ruby><rb>東京</rb><rt>とうきょう</rt></ruby>の<span class="tcy">24</span>時間は<span class="emph">静か</span>だった。</p>
                  <p class="horiz">Horizontal English footnote inside vertical Japanese book.</p>
                </body></html>"#
                    .as_bytes(),
            )
            .unwrap();
            zip.finish().unwrap();
        }

        let ja_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: ja_epub,
            title: "縦書きの物語".into(),
            author: "夏目漱石".into(),
            ..Default::default()
        };
        let ja_res = convert(&ja_job, &root.join("out-ja"), |_, _, _| {}).unwrap();
        let ja_kfx = KfxContainer::deserialize(&fs::read(&ja_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&ja_kfx);

        let ja_feats: Vec<&str> = ja_kfx
            .root_ion(585)
            .unwrap()
            .field(590)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .filter_map(|f| f.field(492).and_then(IonValue::as_str))
            .collect();
        assert!(
            ja_feats.contains(&"jp-reflow-language"),
            "feats={ja_feats:?}"
        );
        assert!(
            ja_feats.contains(&"jpvertical-reflow-language"),
            "feats={ja_feats:?}"
        );
        assert!(
            ja_feats.contains(&"yj_mixed_writing_mode"),
            "feats={ja_feats:?}"
        );
        assert!(ja_feats.contains(&"yj_ruby"), "feats={ja_feats:?}");
        assert_eq!(
            ja_kfx
                .root_ion(538)
                .unwrap()
                .field(560)
                .and_then(IonValue::as_symbol),
            Some(559),
            "Japanese vertical book should have $560: $559 (vertical_rl)"
        );
        assert_eq!(
            ja_kfx
                .root_ion(538)
                .unwrap()
                .field(192)
                .and_then(IonValue::as_symbol),
            Some(376),
            "Japanese vertical book inline progression should be $192: $376 (ltr)"
        );
        let ja_styles: Vec<&IonValue> = ja_kfx
            .entities
            .iter()
            .filter(|e| e.ftype == 157)
            .filter_map(|e| match &e.payload {
                crate::engine::kfx::EntityPayload::Ion(v) => Some(v),
                _ => None,
            })
            .collect();
        assert!(
            ja_styles.iter().any(|s| ion_has_field(s, 560)),
            "missing $560 writing_mode in Japanese vertical styles"
        );
        assert!(
            ja_styles.iter().any(|s| ion_has_field_sym(s, 707, 383)),
            "missing $707:$383 tate-chu-yoko in Japanese styles"
        );
        assert!(
            ja_styles.iter().any(|s| ion_has_field(s, 717)),
            "missing $717 text-emphasis-style in Japanese styles"
        );

        // 2. Arabic RTL EPUB
        let ar_epub = root.join("arabic-rtl.epub");
        {
            let mut zip = zip::ZipWriter::new(fs::File::create(&ar_epub).unwrap());
            zip.start_file("META-INF/container.xml", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            )
            .unwrap();
            zip.start_file("OEBPS/content.opf", opts).unwrap();
            zip.write_all(
                r#"<?xml version="1.0"?>
                <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
                  <metadata>
                    <dc:title>رحلة في الصحراء</dc:title>
                    <dc:creator>كاتب تجريبي</dc:creator>
                    <dc:language>ar</dc:language>
                  </metadata>
                  <manifest>
                    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
                  </manifest>
                  <spine page-progression-direction="rtl">
                    <itemref idref="ch1"/>
                  </spine>
                </package>"#
                    .as_bytes(),
            )
            .unwrap();
            zip.start_file("OEBPS/ch1.xhtml", opts).unwrap();
            zip.write_all(
                r#"<?xml version="1.0" encoding="UTF-8"?>
                <html xmlns="http://www.w3.org/1999/xhtml" dir="rtl" lang="ar">
                <body><h1>الفصل الأول</h1><p dir="rtl">مرحبا بالعالم في هذا الكتاب الرقمي.</p></body></html>"#
                    .as_bytes(),
            )
            .unwrap();
            zip.finish().unwrap();
        }

        let ar_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: ar_epub,
            title: "رحلة في الصحراء".into(),
            author: "كاتب تجريبي".into(),
            ..Default::default()
        };
        let ar_res = convert(&ar_job, &root.join("out-ar"), |_, _, _| {}).unwrap();
        let ar_kfx = KfxContainer::deserialize(&fs::read(&ar_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&ar_kfx);

        let ar_feats: Vec<&str> = ar_kfx
            .root_ion(585)
            .unwrap()
            .field(590)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .filter_map(|f| f.field(492).and_then(IonValue::as_str))
            .collect();
        assert!(
            ar_feats.contains(&"ar-reflow-language"),
            "feats={ar_feats:?}"
        );
        assert_eq!(
            ar_kfx
                .root_ion(538)
                .unwrap()
                .field(192)
                .and_then(IonValue::as_symbol),
            Some(375),
            "Arabic RTL book should have $192: $375 (rtl)"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn auto_routes_fixed_layout_epub_dictionary_epub_and_palmdoc_mobi_through_books_convert() {
        use crate::engine::{images::encode_opaque_jpeg_rgb, ion::IonValue, kfx::KfxContainer};
        use image::{Rgb, RgbImage};
        use std::io::Write as _;

        let root = temp_dir("auto-route");
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let page_jpg =
            encode_opaque_jpeg_rgb(&RgbImage::from_pixel(600, 800, Rgb([210, 225, 240])), 85)
                .unwrap();

        // 1. Fixed-Layout EPUB (pre-paginated + Region Magnification)
        let fxl_epub = root.join("fxl.epub");
        {
            let mut zip = zip::ZipWriter::new(fs::File::create(&fxl_epub).unwrap());
            zip.start_file("META-INF/container.xml", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            )
            .unwrap();
            zip.start_file("OEBPS/content.opf", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0"?>
                <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
                  <metadata>
                    <dc:title>Fixed Layout Kids Book</dc:title>
                    <dc:creator>Visual Artist</dc:creator>
                    <dc:language>en</dc:language>
                    <meta property="rendition:layout">pre-paginated</meta>
                    <meta name="RegionMagnification" content="true"/>
                  </metadata>
                  <manifest>
                    <item id="p1" href="p1.xhtml" media-type="application/xhtml+xml"/>
                    <item id="img1" href="img1.jpg" media-type="image/jpeg"/>
                  </manifest>
                  <spine><itemref idref="p1"/></spine>
                </package>"#,
            )
            .unwrap();
            zip.start_file("OEBPS/p1.xhtml", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0"?>
                <html xmlns="http://www.w3.org/1999/xhtml">
                <head><meta name="viewport" content="width=600, height=800"/></head>
                <body>
                  <img src="img1.jpg" width="600" height="800"/>
                  <a class="app-amzn-magnify" data-app-amzn-magnify='{"targetId":"pop1","sourceId":"pop1","ordinal":1}' style="left:50px;top:50px;width:240px;height:120px;"></a>
                  <div id="pop1" style="left:50px;top:50px;width:240px;height:120px;">Hello, zoomed world!</div>
                </body></html>"#,
            )
            .unwrap();
            zip.start_file("OEBPS/img1.jpg", opts).unwrap();
            zip.write_all(&page_jpg).unwrap();
            zip.finish().unwrap();
        }
        let fxl_info = inspect_source(&fxl_epub, &root.join("insp-fxl")).unwrap();
        let fxl_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: fxl_epub,
            title: fxl_info.title,
            author: fxl_info.author,
            ..Default::default()
        };
        let mut fxl_prog = Vec::new();
        let fxl_res = convert(&fxl_job, &root.join("out-fxl"), |_, _, p| fxl_prog.push(p)).unwrap();
        assert!(fxl_res.output.ends_with("book.kfx"));
        assert!((fxl_prog.last().copied().unwrap_or(0.0) - 1.0).abs() < 1e-5);
        for w in fxl_prog.windows(2) {
            assert!(w[1] >= w[0], "FXL progress moved backward: {w:?}");
        }
        let fxl_kfx = KfxContainer::deserialize(&fs::read(&fxl_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&fxl_kfx);
        let fxl_feats: Vec<&str> = fxl_kfx
            .root_ion(585)
            .unwrap()
            .field(590)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .filter_map(|f| f.field(492).and_then(IonValue::as_str))
            .collect();
        assert!(
            fxl_feats.iter().any(|f| f.contains("fixed_layout")),
            "expected fixed layout feature, got {fxl_feats:?}"
        );

        // 2. Kindle Dictionary EPUB (<DictionaryInLanguage> + <idx:entry>)
        let dict_epub = root.join("lexicon.epub");
        {
            let mut zip = zip::ZipWriter::new(fs::File::create(&dict_epub).unwrap());
            zip.start_file("META-INF/container.xml", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            )
            .unwrap();
            zip.start_file("OEBPS/content.opf", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0"?>
                <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
                  <metadata>
                    <dc:title>Mini Pocket Lexicon</dc:title>
                    <dc:creator>Lexicographer</dc:creator>
                    <dc:language>en</dc:language>
                    <x-metadata>
                      <DictionaryInLanguage>en</DictionaryInLanguage>
                      <DictionaryOutLanguage>en</DictionaryOutLanguage>
                    </x-metadata>
                  </metadata>
                  <manifest>
                    <item id="d1" href="entries.xhtml" media-type="application/xhtml+xml"/>
                  </manifest>
                  <spine><itemref idref="d1"/></spine>
                </package>"#,
            )
            .unwrap();
            zip.start_file("OEBPS/entries.xhtml", opts).unwrap();
            zip.write_all(
                br#"<?xml version="1.0"?>
                <html xmlns="http://www.w3.org/1999/xhtml" xmlns:idx="www.mobipocket.com">
                <body>
                  <idx:entry>
                    <idx:orth value="luminescent">luminescent
                      <idx:infl><idx:iform value="luminescence"/></idx:infl>
                    </idx:orth>
                    <p>Emitting light not caused by heat.</p>
                  </idx:entry>
                  <idx:entry>
                    <idx:orth value="zephyr">zephyr
                      <idx:infl><idx:iform value="zephyrs"/></idx:infl>
                    </idx:orth>
                    <p>A soft, gentle breeze.</p>
                  </idx:entry>
                </body></html>"#,
            )
            .unwrap();
            zip.finish().unwrap();
        }
        let dict_info = inspect_source(&dict_epub, &root.join("insp-dict")).unwrap();
        let dict_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: dict_epub,
            title: dict_info.title,
            author: dict_info.author,
            ..Default::default()
        };
        let mut dict_prog = Vec::new();
        let dict_res = convert(&dict_job, &root.join("out-dict"), |_, _, p| {
            dict_prog.push(p)
        })
        .unwrap();
        assert!(dict_res.output.ends_with("book.kfx"));
        assert!((dict_prog.last().copied().unwrap_or(0.0) - 1.0).abs() < 1e-5);
        for w in dict_prog.windows(2) {
            assert!(w[1] >= w[0], "Dict progress moved backward: {w:?}");
        }
        let dict_kfx = KfxContainer::deserialize(&fs::read(&dict_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&dict_kfx);
        let dict_rules_sid = dict_kfx
            .symtab
            .lookup("dictionary_rules")
            .expect("missing dictionary_rules symbol");
        assert!(
            dict_kfx
                .entities
                .iter()
                .any(|e| e.ftype == 597 && e.fid == Some(dict_rules_sid))
        );
        assert!(dict_kfx.root_ion(264).is_some());
        assert!(dict_kfx.root_ion(265).is_some());
        assert!(dict_kfx.root_ion(550).is_some());
        assert!(dict_kfx.symtab.lookup("yj.dictionary.term").is_some());
        assert!(!dict_kfx.entities.iter().any(|e| e.ftype == 266));
        let dict_feats: Vec<&str> = dict_kfx
            .root_ion(585)
            .unwrap()
            .field(590)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .filter_map(|f| f.field(492).and_then(IonValue::as_str))
            .collect();
        assert!(
            dict_feats.contains(&"yj_dictionary"),
            "feats={dict_feats:?}"
        );

        // 3. PalmDOC-compressed MOBI with real HTML + embedded JPEG compiles all the way to book.kfx
        let mobi_path = root.join("palmdoc-novel.mobi");
        {
            let html = "<html><body><h1>Chapter 1</h1><p>Beneath the waves.</p><img recindex=\"00001\"/><mbp:pagebreak/><h1>Chapter 2</h1><p>The coral reef.</p></body></html>";
            let mut compressed = Vec::new();
            for chunk in html.as_bytes().chunks(8) {
                compressed.push(chunk.len() as u8);
                compressed.extend_from_slice(chunk);
            }
            let mut exth_body = Vec::new();
            let mut push_exth = |rtype: u32, val: &[u8]| {
                exth_body.extend_from_slice(&rtype.to_be_bytes());
                exth_body.extend_from_slice(&((8 + val.len()) as u32).to_be_bytes());
                exth_body.extend_from_slice(val);
            };
            push_exth(100, b"Jules Verne");
            push_exth(201, &0u32.to_be_bytes());
            push_exth(503, b"Nautilus Journal");
            let mut exth = Vec::new();
            exth.extend_from_slice(b"EXTH");
            exth.extend_from_slice(&((12 + exth_body.len()) as u32).to_be_bytes());
            exth.extend_from_slice(&3u32.to_be_bytes());
            exth.extend_from_slice(&exth_body);

            let mut rec0 = vec![0u8; 16 + 232];
            rec0[0..2].copy_from_slice(&2u16.to_be_bytes()); // PalmDOC
            rec0[4..8].copy_from_slice(&(html.len() as u32).to_be_bytes());
            rec0[8..10].copy_from_slice(&1u16.to_be_bytes());
            rec0[10..12].copy_from_slice(&4096u16.to_be_bytes());
            rec0[16..20].copy_from_slice(b"MOBI");
            rec0[20..24].copy_from_slice(&232u32.to_be_bytes());
            rec0[28..32].copy_from_slice(&65001u32.to_be_bytes());
            rec0[108..112].copy_from_slice(&2u32.to_be_bytes());
            rec0[128..132].copy_from_slice(&0x40u32.to_be_bytes());
            rec0.extend_from_slice(&exth);

            let records: [&[u8]; 3] = [&rec0, &compressed, &page_jpg];
            let mut pdb = vec![0u8; 78 + records.len() * 8];
            pdb[0..10].copy_from_slice(b"Nautilus\0\0");
            pdb[76..78].copy_from_slice(&(records.len() as u16).to_be_bytes());
            let mut off = pdb.len() as u32;
            for (i, rec) in records.iter().enumerate() {
                let b = 78 + i * 8;
                pdb[b..b + 4].copy_from_slice(&off.to_be_bytes());
                off += rec.len() as u32;
            }
            for rec in records {
                pdb.extend_from_slice(rec);
            }
            fs::write(&mobi_path, &pdb).unwrap();
        }
        let mobi_info = inspect_source(&mobi_path, &root.join("insp-mobi")).unwrap();
        assert_eq!(mobi_info.title, "Nautilus Journal");
        assert_eq!(mobi_info.author, "Jules Verne");
        let mobi_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: mobi_path,
            title: mobi_info.title,
            author: mobi_info.author,
            ..Default::default()
        };
        let mut mobi_prog = Vec::new();
        let mobi_res = convert(&mobi_job, &root.join("out-mobi"), |_, _, p| {
            mobi_prog.push(p)
        })
        .unwrap();
        assert!(
            mobi_res.output.ends_with("book.kfx"),
            "PalmDOC MOBI should compile to native KFX, got {}",
            mobi_res.output
        );
        assert!((mobi_prog.last().copied().unwrap_or(0.0) - 1.0).abs() < 1e-5);
        for w in mobi_prog.windows(2) {
            assert!(w[1] >= w[0], "MOBI->KFX progress moved backward: {w:?}");
        }
        let mobi_kfx = KfxContainer::deserialize(&fs::read(&mobi_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&mobi_kfx);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn mtp_copy_uploads_lockscreen_thumbnail_and_sdr_xray_wordwise_sidecars() {
        #[derive(Default)]
        struct SidecarMtpState {
            has_system_folder: bool,
            next_handle: u64,
            subfolders: HashMap<(u64, String), u64>,
            files: HashMap<(u64, String), (u64, Vec<u8>)>,
            puts: usize,
        }

        struct SidecarMtpSession {
            state: Arc<Mutex<SidecarMtpState>>,
        }

        impl DeviceSession for SidecarMtpSession {
            fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
                Ok(42)
            }
            fn ensure_subfolder(&mut self, parent: u64, name: &str) -> Result<Option<u64>> {
                let mut st = self.state.lock().unwrap();
                if let Some(&h) = st.subfolders.get(&(parent, name.to_owned())) {
                    return Ok(Some(h));
                }
                st.next_handle += 1;
                let h = 1000 + st.next_handle;
                st.subfolders.insert((parent, name.to_owned()), h);
                Ok(Some(h))
            }
            fn ensure_system_thumbnails_folder(&mut self) -> Result<Option<u64>> {
                let st = self.state.lock().unwrap();
                if st.has_system_folder {
                    Ok(Some(99))
                } else {
                    Ok(None)
                }
            }
            fn find_file(&mut self, folder: u64, filename: &str) -> Result<Option<u64>> {
                Ok(self
                    .state
                    .lock()
                    .unwrap()
                    .files
                    .get(&(folder, filename.to_owned()))
                    .map(|(h, _)| *h))
            }
            fn put_file(
                &mut self,
                folder: u64,
                filename: &str,
                source: &Path,
                size: u64,
                on_progress: &mut (dyn FnMut(u64, u64) + Send),
            ) -> Result<u64> {
                let mut st = self.state.lock().unwrap();
                st.puts += 1;
                st.next_handle += 1;
                let h = 5000 + st.next_handle;
                let data = fs::read(source)?;
                on_progress(size, size.max(1));
                st.files.insert((folder, filename.to_owned()), (h, data));
                Ok(h)
            }
            fn get_file_size(&mut self, handle: u64) -> Result<u64> {
                let st = self.state.lock().unwrap();
                let (_, data) = st
                    .files
                    .values()
                    .find(|(h, _)| *h == handle)
                    .ok_or_else(|| anyhow::anyhow!("missing handle"))?;
                Ok(data.len() as u64)
            }
            fn close(&mut self) -> Result<()> {
                Ok(())
            }
        }

        let root = temp_dir("mtp-sidecars");
        let kfx_path = root.join("book.kfx");
        let payload = b"synthetic-kfx-main-book-payload";
        fs::write(&kfx_path, payload).unwrap();

        let sidecars_dir = root.join("sidecars");
        fs::create_dir_all(&sidecars_dir).unwrap();
        fs::write(
            sidecars_dir.join("thumbnail_B09TEST123_EBOK_portrait.jpg"),
            b"JPEG_THUMB",
        )
        .unwrap();
        fs::write(
            sidecars_dir.join("XRAY.entities.B09TEST123.asc"),
            b"SQLITE_XRAY",
        )
        .unwrap();
        fs::write(
            sidecars_dir.join("LanguageLayer.en.B09TEST123.kll"),
            b"SQLITE_WORDWISE",
        )
        .unwrap();
        fs::write(sidecars_dir.join("ignored.tmp"), b"SHOULD_NOT_UPLOAD").unwrap();

        let hash = "abcdef0123456789abcdef0123456789abcdef01";
        let size = payload.len() as u64;

        // 1. With system/thumbnails present: uploads main KFX + lockscreen thumb + .sdr X-Ray + Word Wise
        let state = Arc::new(Mutex::new(SidecarMtpState {
            has_system_folder: true,
            ..Default::default()
        }));
        let mut dev = KindleDevice::with_session(
            Box::new(SidecarMtpSession {
                state: Arc::clone(&state),
            }),
            "Kindle Paperwhite",
        );
        let mut prog = Vec::new();
        dev.copy(&kfx_path, hash, size, "Atlas Book", |_, _, p| prog.push(p))
            .unwrap();
        for w in prog.windows(2) {
            assert!(w[1] >= w[0], "MTP sidecar progress moved backward: {w:?}");
        }
        assert!((prog.last().copied().unwrap_or(0.0) - 1.0).abs() < 1e-5);

        {
            let st = state.lock().unwrap();
            assert_eq!(st.puts, 4, "expected main book + 3 sidecars uploaded");
            assert!(
                st.files
                    .contains_key(&(42, "Atlas Book-abcdef0123456789.kfx".into()))
            );
            assert!(
                st.files
                    .contains_key(&(99, "thumbnail_B09TEST123_EBOK_portrait.jpg".into()))
            );
            let sdr_handle = *st
                .subfolders
                .get(&(42, "Atlas Book-abcdef0123456789.sdr".into()))
                .expect("missing .sdr subfolder");
            assert!(
                st.files
                    .contains_key(&(sdr_handle, "XRAY.entities.B09TEST123.asc".into()))
            );
            assert!(
                st.files
                    .contains_key(&(sdr_handle, "LanguageLayer.en.B09TEST123.kll".into()))
            );
            assert!(!st.files.keys().any(|(_, n)| n == "ignored.tmp"));
        }

        // Repeat copy deduplicates both main book AND every sidecar
        dev.copy(&kfx_path, hash, size, "Atlas Book", |_, _, _| {})
            .unwrap();
        assert_eq!(
            state.lock().unwrap().puts,
            4,
            "repeat MTP copy must deduplicate main KFX and all sidecars"
        );

        // 2. Without system/thumbnails folder: succeeds cleanly and still uploads main KFX + .sdr sidecars
        let state_no_sys = Arc::new(Mutex::new(SidecarMtpState {
            has_system_folder: false,
            ..Default::default()
        }));
        let mut dev2 = KindleDevice::with_session(
            Box::new(SidecarMtpSession {
                state: Arc::clone(&state_no_sys),
            }),
            "Kindle Scribe",
        );
        dev2.copy(&kfx_path, hash, size, "Atlas Book", |_, _, _| {})
            .unwrap();
        assert_eq!(
            state_no_sys.lock().unwrap().puts,
            3,
            "without system/ folder should upload main book + 2 .sdr sidecars cleanly"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn new_comic_settings_each_bust_conversion_cache() {
        use crate::engine::kfx::KfxContainer;
        use crate::settings::ComicPanelMode;
        use std::collections::HashSet;

        let root = temp_dir("comic-cache-bust");
        let comic = root.join("comic");
        copy_dir(&fixtures_dir().join("comic-pages"), &comic);
        let out_dir = root.join("out");

        let base = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: comic,
            title: "Cache Bust Manga".into(),
            author: "Tester".into(),
            direction: "rtl".into(),
            compress: true,
            ..Default::default()
        };

        let first = convert(&base, &out_dir, |_, _, _| {}).unwrap();
        assert!(!first.cached);
        let repeat = convert(&base, &out_dir, |_, _, _| {}).unwrap();
        assert!(repeat.cached);
        assert_eq!(repeat.fingerprint, first.fingerprint);

        let mut seen_fps = HashSet::new();
        seen_fps.insert(first.fingerprint.clone());

        type JobMutator = fn(&mut ConvertJob);
        let variants: [(&str, JobMutator); 9] = [
            ("panel_mode=GuidedView", |j| {
                j.panel_mode = ComicPanelMode::GuidedView
            }),
            ("panel_mode=Off", |j| j.panel_mode = ComicPanelMode::Off),
            ("facing_pages=true", |j| j.facing_pages = true),
            ("webtoon_scroll=true", |j| j.webtoon_scroll = true),
            ("hdv_tiles=true", |j| j.hdv_tiles = true),
            ("thumbnails=true", |j| j.thumbnails = true),
            ("auto_contrast=true", |j| j.auto_contrast = true),
            ("clean_scans=false", |j| j.clean_scans = false),
            ("one_bit_bw=true", |j| j.one_bit_bw = true),
        ];

        for (label, mutate) in variants {
            let mut job = base.clone();
            mutate(&mut job);
            let res = convert(&job, &out_dir, |_, _, _| {}).unwrap();
            assert!(
                !res.cached,
                "changing {label} failed to bust conversion cache!"
            );
            assert!(
                seen_fps.insert(res.fingerprint.clone()),
                "changing {label} produced duplicate fingerprint!"
            );
            let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
            assert_kfx_spec_invariants(&kfx);
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn converts_native_cbr_rar5_and_cb7_lzma2_and_misnamed_archives_to_validated_kfx() {
        use crate::engine::{ion::IonValue, kfx::KfxContainer};
        use image::{ImageFormat, Rgb, RgbImage};
        use std::io::{Cursor, Write as _};

        let root = temp_dir("native-cbr-cb7");
        let make_page = |r: u8, g: u8, b: u8| -> Vec<u8> {
            let img = RgbImage::from_pixel(600, 900, Rgb([r, g, b]));
            let mut jpg = Vec::new();
            img.write_to(&mut Cursor::new(&mut jpg), ImageFormat::Jpeg)
                .unwrap();
            jpg
        };
        let p1 = make_page(230, 190, 180);
        let p2 = make_page(180, 220, 190);
        let p3 = make_page(180, 195, 230);

        // 1. Real solid RAR5 .cbr with ComicInfo.xml -> inspect_source + convert -> KFX
        let cbr_path = root.join("vagabond-vol1.cbr");
        {
            let xml = br#"<?xml version="1.0"?>
                <ComicInfo>
                  <Writer>Takehiko Inoue</Writer>
                  <Publisher>Kodansha</Publisher>
                  <Manga>YesAndRightToLeft</Manga>
                </ComicInfo>"#;
            let mut b = rars::Builder::new(rars::ArchiveVersion::Rar50)
                .compression_level(Some(3))
                .solid(true);
            b.add_bytes(b"ComicInfo.xml".to_vec(), xml.to_vec(), None, None)
                .unwrap();
            b.add_bytes(b"ch1/001.jpg".to_vec(), p1.clone(), None, None)
                .unwrap();
            b.add_bytes(b"ch1/002.jpg".to_vec(), p2.clone(), None, None)
                .unwrap();
            b.add_bytes(b"ch1/003.jpg".to_vec(), p3.clone(), None, None)
                .unwrap();
            b.write_to_path(&cbr_path, None).unwrap();
        }

        let cbr_info = inspect_source(&cbr_path, &root.join("insp-cbr")).unwrap();
        assert_eq!(cbr_info.kind, "comic");
        assert_eq!(cbr_info.author, "Takehiko Inoue");
        assert_eq!(cbr_info.direction, "rtl");
        assert_eq!(cbr_info.pages, 3);
        assert!(Path::new(&cbr_info.cover).is_file());

        let cbr_out = root.join("out-cbr");
        let cbr_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: cbr_path.clone(),
            title: cbr_info.title,
            author: cbr_info.author,
            direction: cbr_info.direction,
            facing_pages: true,
            thumbnails: true,
            ..Default::default()
        };
        let mut cbr_prog = Vec::new();
        let cbr_res = convert(&cbr_job, &cbr_out, |_, msg, p| {
            cbr_prog.push((msg.to_owned(), p));
        })
        .unwrap();
        assert_eq!(cbr_res.pages, 3);
        assert!(
            cbr_prog.iter().any(|(m, _)| m.contains("Unpacking")),
            "expected unpacking progress for .cbr, got {cbr_prog:?}"
        );
        for w in cbr_prog.windows(2) {
            assert!(w[1].1 >= w[0].1, ".cbr progress moved backward: {w:?}");
        }
        assert!((cbr_prog.last().unwrap().1 - 1.0).abs() < 1e-5);
        // No leftover temp extract-* folder
        assert!(
            !fs::read_dir(&cbr_out)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with("extract-"))
        );
        let cbr_kfx = KfxContainer::deserialize(&fs::read(&cbr_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&cbr_kfx);
        let cats = cbr_kfx
            .root_ion(490)
            .unwrap()
            .field(491)
            .unwrap()
            .as_list()
            .unwrap();
        let title_entries = cats
            .iter()
            .find(|c| c.field(495).and_then(IonValue::as_str) == Some("kindle_title_metadata"))
            .unwrap()
            .field(258)
            .unwrap()
            .as_list()
            .unwrap();
        assert!(title_entries.iter().any(|e| {
            e.field(492).and_then(IonValue::as_str) == Some("publisher")
                && e.field(307).and_then(IonValue::as_str) == Some("Kodansha")
        }));

        // 2. Real LZMA2 .cb7 with ComicInfo.xml -> inspect_source + convert -> KFX
        let cb7_path = root.join("hellboy-issue1.cb7");
        {
            let xml = br#"<?xml version="1.0"?>
                <ComicInfo>
                  <Writer>Mike Mignola</Writer>
                  <Publisher>Dark Horse</Publisher>
                  <Manga>No</Manga>
                </ComicInfo>"#;
            let mut sz = sevenz_rust2::ArchiveWriter::create(&cb7_path).unwrap();
            sz.push_archive_entry(
                sevenz_rust2::ArchiveEntry::new_file("ComicInfo.xml"),
                Some(Cursor::new(&xml[..])),
            )
            .unwrap();
            sz.push_archive_entry(
                sevenz_rust2::ArchiveEntry::new_file("001.jpg"),
                Some(Cursor::new(&p1)),
            )
            .unwrap();
            sz.push_archive_entry(
                sevenz_rust2::ArchiveEntry::new_file("002.jpg"),
                Some(Cursor::new(&p2)),
            )
            .unwrap();
            sz.push_archive_entry(
                sevenz_rust2::ArchiveEntry::new_file("003.jpg"),
                Some(Cursor::new(&p3)),
            )
            .unwrap();
            sz.finish().unwrap();
        }

        let cb7_info = inspect_source(&cb7_path, &root.join("insp-cb7")).unwrap();
        assert_eq!(cb7_info.kind, "comic");
        assert_eq!(cb7_info.author, "Mike Mignola");
        assert_eq!(cb7_info.direction, "ltr");
        assert_eq!(cb7_info.pages, 3);
        assert!(Path::new(&cb7_info.cover).is_file());

        let cb7_out = root.join("out-cb7");
        let cb7_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: cb7_path,
            title: cb7_info.title,
            author: cb7_info.author,
            direction: cb7_info.direction,
            ..Default::default()
        };
        let mut cb7_prog = Vec::new();
        let cb7_res = convert(&cb7_job, &cb7_out, |_, _, p| cb7_prog.push(p)).unwrap();
        assert_eq!(cb7_res.pages, 3);
        for w in cb7_prog.windows(2) {
            assert!(w[1] >= w[0], ".cb7 progress moved backward: {w:?}");
        }
        assert!((cb7_prog.last().copied().unwrap_or(0.0) - 1.0).abs() < 1e-5);
        assert!(
            !fs::read_dir(&cb7_out)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with("extract-"))
        );
        let cb7_kfx = KfxContainer::deserialize(&fs::read(&cb7_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&cb7_kfx);

        // 3. Misnamed archives: RAR5 file renamed .cbz AND ZIP file renamed .cbr both convert cleanly
        let rar_as_cbz = root.join("misnamed-rar.cbz");
        fs::copy(&cbr_path, &rar_as_cbz).unwrap();
        let mis1_info = inspect_source(&rar_as_cbz, &root.join("insp-mis1")).unwrap();
        assert_eq!(mis1_info.pages, 3);
        let mis1_res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: rar_as_cbz,
                title: mis1_info.title,
                author: mis1_info.author,
                direction: mis1_info.direction,
                ..Default::default()
            },
            &root.join("out-mis1"),
            |_, _, _| {},
        )
        .unwrap();
        assert_eq!(mis1_res.pages, 3);
        assert_kfx_spec_invariants(
            &KfxContainer::deserialize(&fs::read(&mis1_res.output).unwrap()).unwrap(),
        );

        let zip_as_cbr = root.join("misnamed-zip.cbr");
        {
            let mut zw = zip::ZipWriter::new(fs::File::create(&zip_as_cbr).unwrap());
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("001.jpg", opts).unwrap();
            zw.write_all(&p1).unwrap();
            zw.start_file("002.jpg", opts).unwrap();
            zw.write_all(&p2).unwrap();
            zw.finish().unwrap();
        }
        let mis2_info = inspect_source(&zip_as_cbr, &root.join("insp-mis2")).unwrap();
        assert_eq!(mis2_info.pages, 2);
        let mis2_res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: zip_as_cbr,
                title: mis2_info.title,
                author: mis2_info.author,
                direction: "ltr".into(),
                ..Default::default()
            },
            &root.join("out-mis2"),
            |_, _, _| {},
        )
        .unwrap();
        assert_eq!(mis2_res.pages, 2);
        assert_kfx_spec_invariants(
            &KfxContainer::deserialize(&fs::read(&mis2_res.output).unwrap()).unwrap(),
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn converts_fb2_docx_odt_markdown_html_rtf_txt_and_azw_to_full_featured_kfx_with_sidecars() {
        use crate::engine::{images::encode_opaque_jpeg_rgb, ion::IonValue, kfx::KfxContainer};
        use image::{Rgb, RgbImage};
        use std::io::Write as _;

        let root = temp_dir("all-doc-formats");
        let jpg_bytes =
            encode_opaque_jpeg_rgb(&RgbImage::from_pixel(300, 450, Rgb([45, 95, 165])), 85)
                .unwrap();

        let b64_encode = |data: &[u8]| -> String {
            const TBL: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
            for chunk in data.chunks(3) {
                let b0 = chunk[0] as u32;
                let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
                let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
                let n = (b0 << 16) | (b1 << 8) | b2;
                out.push(TBL[((n >> 18) & 63) as usize] as char);
                out.push(TBL[((n >> 12) & 63) as usize] as char);
                out.push(if chunk.len() > 1 {
                    TBL[((n >> 6) & 63) as usize] as char
                } else {
                    '='
                });
                out.push(if chunk.len() > 2 {
                    TBL[(n & 63) as usize] as char
                } else {
                    '='
                });
            }
            out
        };
        let jpg_b64 = b64_encode(&jpg_bytes);

        let rich_prose = "In the storm, Kaladin Stormblessed felt a profound melancholy yet remained tenacious. Later, Kaladin Stormblessed spoke with Dalinar Kholin about the ubiquitous threat. Even Kaladin Stormblessed saw Dalinar Kholin was magnanimous and sagacious across Roshar in ephemeral silence.";
        let zip_opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);

        fn kfx_stories(kfx: &KfxContainer) -> Vec<&IonValue> {
            kfx.entities
                .iter()
                .filter(|e| e.ftype == 259)
                .filter_map(|e| match &e.payload {
                    crate::engine::kfx::EntityPayload::Ion(v) => Some(v),
                    _ => None,
                })
                .collect()
        }
        fn kfx_styles(kfx: &KfxContainer) -> Vec<&IonValue> {
            kfx.entities
                .iter()
                .filter(|e| e.ftype == 157)
                .filter_map(|e| match &e.payload {
                    crate::engine::kfx::EntityPayload::Ion(v) => Some(v),
                    _ => None,
                })
                .collect()
        }
        fn kfx_feat_names(kfx: &KfxContainer) -> Vec<&str> {
            kfx.root_ion(585)
                .unwrap()
                .field(590)
                .unwrap()
                .as_list()
                .unwrap()
                .iter()
                .filter_map(|f| f.field(492).and_then(IonValue::as_str))
                .collect()
        }

        // 1. FictionBook 2.0 (.fb2 AND .fb2.zip) -> popup footnotes, cover, table, X-Ray, Word Wise
        let fb2_xml = format!(
            r##"<?xml version="1.0" encoding="UTF-8"?>
            <FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0" xmlns:l="http://www.w3.org/1999/xlink">
              <description>
                <title-info>
                  <author><first-name>Fyodor</first-name><last-name>Dostoevsky</last-name></author>
                  <book-title>Storm Chronicle FB2</book-title>
                  <lang>en</lang>
                  <coverpage><image l:href="#cov.jpg"/></coverpage>
                </title-info>
                <publish-info>
                  <publisher>FB2 Press</publisher>
                  <isbn>9780765326355</isbn>
                </publish-info>
              </description>
              <body>
                <section>
                  <title><p>Chapter One</p></title>
                  <epigraph><p>An opening epigraph.</p></epigraph>
                  <p>{rich_prose}<a l:href="#n1" type="note">[1]</a></p>
                  <table><tr><th>Metric</th><th>Value</th></tr><tr><td>Wind</td><td>90 kt</td></tr></table>
                </section>
              </body>
              <body name="notes">
                <section id="n1"><p>Native FB2 popup footnote body.</p></section>
              </body>
              <binary id="cov.jpg" content-type="image/jpeg">{jpg_b64}</binary>
            </FictionBook>"##
        );
        let fb2_path = root.join("chronicle.fb2");
        fs::write(&fb2_path, fb2_xml.as_bytes()).unwrap();
        let fb2_zip_path = root.join("chronicle.fb2.zip");
        {
            let mut z = zip::ZipWriter::new(fs::File::create(&fb2_zip_path).unwrap());
            z.start_file("chronicle.fb2", zip_opts).unwrap();
            z.write_all(fb2_xml.as_bytes()).unwrap();
            z.finish().unwrap();
        }
        for (label, path) in [("fb2", &fb2_path), ("fb2zip", &fb2_zip_path)] {
            let info = inspect_source(path, &root.join(format!("insp-{label}"))).unwrap();
            assert_eq!(info.title, "Storm Chronicle FB2");
            assert_eq!(info.author, "Fyodor Dostoevsky");
            assert_eq!(info.isbn, "9780765326355");
            assert!(Path::new(&info.cover).is_file());
            let out = root.join(format!("out-{label}"));
            let res = convert(
                &ConvertJob {
                    id: Uuid::new_v4().to_string(),
                    source: path.clone(),
                    title: info.title,
                    author: info.author,
                    asin: "B09FB2TEST".into(),
                    ..Default::default()
                },
                &out,
                |_, _, _| {},
            )
            .unwrap();
            let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
            assert_kfx_spec_invariants(&kfx);
            let stories = kfx_stories(&kfx);
            assert!(
                stories.iter().any(|s| ion_has_field_sym(s, 616, 617)),
                "{label} missing popup noteref"
            );
            assert!(
                stories.iter().any(|s| ion_has_field_sym(s, 615, 281)),
                "{label} missing footnote target"
            );
            assert!(
                stories.iter().any(|s| ion_has_field(s, 821)),
                "{label} missing table metadata"
            );
            assert!(
                out.join("sidecars/thumbnail_B09FB2TEST_EBOK_portrait.jpg")
                    .is_file()
            );
            assert!(out.join("sidecars/XRAY.entities.B09FB2TEST.asc").is_file());
            assert!(
                out.join("sidecars/LanguageLayer.en.B09FB2TEST.kll")
                    .is_file()
            );
        }

        // 2. Microsoft Word (.docx) -> headings, lists, colspan table, image, popup footnote, sidecars
        let docx_path = root.join("manuscript.docx");
        {
            let mut z = zip::ZipWriter::new(fs::File::create(&docx_path).unwrap());
            z.start_file("docProps/core.xml", zip_opts).unwrap();
            z.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
                <cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/">
                  <dc:title>DOCX Manuscript</dc:title>
                  <dc:creator>Ada Vance</dc:creator>
                </cp:coreProperties>"#,
            )
            .unwrap();
            z.start_file("word/_rels/document.xml.rels", zip_opts)
                .unwrap();
            z.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
                <Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
                  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/cover.jpg"/>
                </Relationships>"#,
            )
            .unwrap();
            z.start_file("word/footnotes.xml", zip_opts).unwrap();
            z.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
                <w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
                  <w:footnote w:id="1"><w:p><w:r><w:t>Word native popup footnote.</w:t></w:r></w:p></w:footnote>
                </w:footnotes>"#,
            )
            .unwrap();
            z.start_file("word/document.xml", zip_opts).unwrap();
            let doc_xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
                <w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
                  <w:body>
                    <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Chapter One</w:t></w:r></w:p>
                    <w:p><w:r><w:t>{rich_prose}</w:t></w:r><w:r><w:footnoteReference w:id="1"/></w:r></w:p>
                    <w:p><w:r><w:drawing><a:blip r:embed="rId1"/></w:drawing></w:r></w:p>
                    <w:tbl>
                      <w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Merged Header</w:t></w:r></w:p></w:tc></w:tr>
                      <w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr>
                    </w:tbl>
                  </w:body>
                </w:document>"#
            );
            z.write_all(doc_xml.as_bytes()).unwrap();
            z.start_file("word/media/cover.jpg", zip_opts).unwrap();
            z.write_all(&jpg_bytes).unwrap();
            z.finish().unwrap();
        }
        let docx_info = inspect_source(&docx_path, &root.join("insp-docx")).unwrap();
        assert_eq!(docx_info.title, "DOCX Manuscript");
        assert_eq!(docx_info.author, "Ada Vance");
        assert!(Path::new(&docx_info.cover).is_file());
        let docx_out = root.join("out-docx");
        let docx_res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: docx_path,
                title: docx_info.title,
                author: docx_info.author,
                asin: "B09DOCXTST".into(),
                ..Default::default()
            },
            &docx_out,
            |_, _, _| {},
        )
        .unwrap();
        let docx_kfx = KfxContainer::deserialize(&fs::read(&docx_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&docx_kfx);
        assert!(
            kfx_stories(&docx_kfx)
                .iter()
                .any(|s| ion_has_field_sym(s, 616, 617))
        );
        assert!(
            kfx_stories(&docx_kfx)
                .iter()
                .any(|s| ion_has_field_sym(s, 615, 281))
        );
        assert!(
            kfx_styles(&docx_kfx)
                .iter()
                .any(|s| s.field(148).and_then(IonValue::as_i64) == Some(2))
        );
        assert!(
            docx_out
                .join("sidecars/XRAY.entities.B09DOCXTST.asc")
                .is_file()
        );
        assert!(
            docx_out
                .join("sidecars/LanguageLayer.en.B09DOCXTST.kll")
                .is_file()
        );

        // 3. OpenDocument Text (.odt) -> popup footnote, colspan table, image
        let odt_path = root.join("essay.odt");
        {
            let mut z = zip::ZipWriter::new(fs::File::create(&odt_path).unwrap());
            z.start_file("meta.xml", zip_opts).unwrap();
            z.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
                <office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/">
                  <office:meta><dc:title>ODT Essay</dc:title><dc:creator>Linus Reader</dc:creator></office:meta>
                </office:document-meta>"#,
            )
            .unwrap();
            z.start_file("content.xml", zip_opts).unwrap();
            let odt_xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
                <office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:xlink="http://www.w3.org/1999/xlink">
                  <office:body><office:text>
                    <text:h text:outline-level="1">Part One</text:h>
                    <text:p>{rich_prose}<text:note text:id="ftn1" text:note-class="footnote"><text:note-citation>1</text:note-citation><text:note-body><text:p>ODT popup footnote.</text:p></text:note-body></text:note></text:p>
                    <text:p><draw:frame><draw:image xlink:href="Pictures/fig.jpg"/></draw:frame></text:p>
                    <table:table>
                      <table:table-row><table:table-cell table:number-columns-spanned="2"><text:p>Span</text:p></table:table-cell></table:table-row>
                      <table:table-row><table:table-cell><text:p>1</text:p></table:table-cell><table:table-cell><text:p>2</text:p></table:table-cell></table:table-row>
                    </table:table>
                  </office:text></office:body>
                </office:document-content>"#
            );
            z.write_all(odt_xml.as_bytes()).unwrap();
            z.start_file("Pictures/fig.jpg", zip_opts).unwrap();
            z.write_all(&jpg_bytes).unwrap();
            z.finish().unwrap();
        }
        let odt_info = inspect_source(&odt_path, &root.join("insp-odt")).unwrap();
        assert_eq!(odt_info.title, "ODT Essay");
        assert_eq!(odt_info.author, "Linus Reader");
        let odt_res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: odt_path,
                title: odt_info.title,
                author: odt_info.author,
                ..Default::default()
            },
            &root.join("out-odt"),
            |_, _, _| {},
        )
        .unwrap();
        let odt_kfx = KfxContainer::deserialize(&fs::read(&odt_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&odt_kfx);
        assert!(
            kfx_stories(&odt_kfx)
                .iter()
                .any(|s| ion_has_field_sym(s, 616, 617))
        );
        assert!(
            kfx_styles(&odt_kfx)
                .iter()
                .any(|s| s.field(148).and_then(IonValue::as_i64) == Some(2))
        );

        // 4. Markdown (.md) -> YAML frontmatter, MathML $$...$$, GFM table, popup footnote, cover, sidecars
        let md_dir = root.join("md-src");
        fs::create_dir_all(&md_dir).unwrap();
        fs::write(md_dir.join("cover.jpg"), &jpg_bytes).unwrap();
        let md_path = md_dir.join("notes.md");
        fs::write(
            &md_path,
            format!(
                "---\ntitle: Markdown Physics\nauthor: Richard Guide\npublisher: MD Press\ncover: cover.jpg\n---\n\n# Chapter 1\n\n{rich_prose}[^1]\n\n$$E^2 = \\frac{{a}}{{b}}$$\n\n| Var | Meaning |\n| --- | --- |\n| E | Energy |\n\n[^1]: Native Markdown popup footnote.\n"
            ),
        )
        .unwrap();
        let md_info = inspect_source(&md_path, &root.join("insp-md")).unwrap();
        assert_eq!(md_info.title, "Markdown Physics");
        assert_eq!(md_info.author, "Richard Guide");
        assert!(Path::new(&md_info.cover).is_file());
        let md_out = root.join("out-md");
        let md_res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: md_path,
                title: md_info.title,
                author: md_info.author,
                asin: "B09MDTEST1".into(),
                ..Default::default()
            },
            &md_out,
            |_, _, _| {},
        )
        .unwrap();
        let md_kfx = KfxContainer::deserialize(&fs::read(&md_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&md_kfx);
        assert!(kfx_feat_names(&md_kfx).contains(&"yj_mathml"));
        assert!(
            kfx_stories(&md_kfx)
                .iter()
                .any(|s| ion_has_field_sym(s, 616, 617))
        );
        assert!(kfx_stories(&md_kfx).iter().any(|s| ion_has_field(s, 821)));
        assert!(
            md_out
                .join("sidecars/thumbnail_B09MDTEST1_EBOK_portrait.jpg")
                .is_file()
        );
        assert!(
            md_out
                .join("sidecars/XRAY.entities.B09MDTEST1.asc")
                .is_file()
        );
        assert!(
            md_out
                .join("sidecars/LanguageLayer.en.B09MDTEST1.kll")
                .is_file()
        );

        // 5. HTML (.html) -> inline SVG (KVG), MathML, Ruby, data-URI image, popup footnote
        let html_path = root.join("article.html");
        fs::write(
            &html_path,
            format!(
                r##"<!DOCTYPE html>
                <html lang="en" xmlns:epub="http://www.idpf.org/2007/ops">
                <head><title>Rich Web Article</title><meta name="author" content="Web Author"/></head>
                <body>
                  <h1>Introduction</h1>
                  <p>{rich_prose} <ruby><rb>漢字</rb><rt>かんじ</rt></ruby><a epub:type="noteref" href="#hfn1">1</a></p>
                  <img src="data:image/jpeg;base64,{jpg_b64}" alt="Cover"/>
                  <svg viewBox="0 0 100 50" width="100" height="50"><rect x="5" y="5" width="90" height="40" fill="#224488"/></svg>
                  <math display="block"><mfrac><mi>x</mi><mi>y</mi></mfrac></math>
                  <aside id="hfn1" epub:type="footnote"><p>HTML popup note.</p></aside>
                </body></html>"##
            ),
        )
        .unwrap();
        let html_info = inspect_source(&html_path, &root.join("insp-html")).unwrap();
        assert_eq!(html_info.title, "Rich Web Article");
        assert_eq!(html_info.author, "Web Author");
        let html_res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: html_path,
                title: html_info.title,
                author: html_info.author,
                ..Default::default()
            },
            &root.join("out-html"),
            |_, _, _| {},
        )
        .unwrap();
        let html_kfx = KfxContainer::deserialize(&fs::read(&html_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&html_kfx);
        assert!(kfx_feat_names(&html_kfx).contains(&"yj_ruby"));
        assert!(kfx_feat_names(&html_kfx).contains(&"yj_mathml"));
        assert!(
            kfx_stories(&html_kfx)
                .iter()
                .any(|s| ion_has_field_sym(s, 159, 272))
        );
        assert!(
            kfx_stories(&html_kfx)
                .iter()
                .any(|s| ion_has_field_sym(s, 616, 617))
        );

        // 6. RTF (.rtf) -> \info metadata, \scaps, \footnote popup, \pict\jpegblip image
        let hex_jpg: String = jpg_bytes.iter().map(|b| format!("{b:02x}")).collect();
        let rtf_path = root.join("draft.rtf");
        fs::write(
            &rtf_path,
            format!(
                r#"{{\rtf1\ansi\deff0{{\info{{\title RTF Novel}}{{\author Clara Quill}}}}\fs36\b Chapter 1\b0\fs24\par {rich_prose}{{\*\footnote RTF popup note.}}\par {{\scaps Small Caps Text}}\par {{\pict\jpegblip {hex_jpg}}}\par }}"#
            ),
        )
        .unwrap();
        let rtf_info = inspect_source(&rtf_path, &root.join("insp-rtf")).unwrap();
        assert_eq!(rtf_info.title, "RTF Novel");
        assert_eq!(rtf_info.author, "Clara Quill");
        let rtf_res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: rtf_path,
                title: rtf_info.title,
                author: rtf_info.author,
                ..Default::default()
            },
            &root.join("out-rtf"),
            |_, _, _| {},
        )
        .unwrap();
        let rtf_kfx = KfxContainer::deserialize(&fs::read(&rtf_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&rtf_kfx);
        assert!(
            kfx_stories(&rtf_kfx)
                .iter()
                .any(|s| ion_has_field_sym(s, 616, 617))
        );
        assert!(rtf_kfx.entities.iter().any(|e| e.ftype == 164));

        // 7. Plain Text (.txt) -> Gutenberg header, chapter detection, drop caps, X-Ray + Word Wise
        let txt_path = root.join("gutenberg.txt");
        fs::write(
            &txt_path,
            format!(
                "Title: Plain Text Odyssey\nAuthor: Homer Classic\nLanguage: English\n\n*** START OF THE PROJECT GUTENBERG EBOOK ***\n\nCHAPTER 1\n\n{rich_prose}\n\n***\n\nSecond scene paragraph.\n\nCHAPTER 2\n\nThe journey continued across the wide sea.\n\n*** END OF THE PROJECT GUTENBERG EBOOK ***\n"
            ),
        )
        .unwrap();
        let txt_info = inspect_source(&txt_path, &root.join("insp-txt")).unwrap();
        assert_eq!(txt_info.title, "Plain Text Odyssey");
        assert_eq!(txt_info.author, "Homer Classic");
        let txt_out = root.join("out-txt");
        let txt_res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: txt_path,
                title: txt_info.title,
                author: txt_info.author,
                asin: "B09TXTTST1".into(),
                ..Default::default()
            },
            &txt_out,
            |_, _, _| {},
        )
        .unwrap();
        let txt_kfx = KfxContainer::deserialize(&fs::read(&txt_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&txt_kfx);
        assert!(kfx_styles(&txt_kfx).iter().any(|s| ion_has_field(s, 125)));
        assert!(
            txt_out
                .join("sidecars/XRAY.entities.B09TXTTST1.asc")
                .is_file()
        );
        assert!(
            txt_out
                .join("sidecars/LanguageLayer.en.B09TXTTST1.kll")
                .is_file()
        );

        // 8. AZW/MOBI sidecar parity -> book.kfx + X-Ray + Word Wise + Lockscreen Cover
        let azw_path = root.join("voyage.azw");
        {
            let html = format!(
                "<html><body><h1>Chapter 1</h1><p>{rich_prose}</p><img recindex=\"00001\"/></body></html>"
            );
            let mut compressed = Vec::new();
            for chunk in html.as_bytes().chunks(8) {
                compressed.push(chunk.len() as u8);
                compressed.extend_from_slice(chunk);
            }
            let mut exth_body = Vec::new();
            let mut push_exth = |rtype: u32, val: &[u8]| {
                exth_body.extend_from_slice(&rtype.to_be_bytes());
                exth_body.extend_from_slice(&((8 + val.len()) as u32).to_be_bytes());
                exth_body.extend_from_slice(val);
            };
            push_exth(100, b"Jules Verne");
            push_exth(201, &0u32.to_be_bytes());
            push_exth(503, b"AZW Sidecar Test");
            let mut exth = Vec::new();
            exth.extend_from_slice(b"EXTH");
            exth.extend_from_slice(&((12 + exth_body.len()) as u32).to_be_bytes());
            exth.extend_from_slice(&3u32.to_be_bytes());
            exth.extend_from_slice(&exth_body);
            let mut rec0 = vec![0u8; 16 + 232];
            rec0[0..2].copy_from_slice(&2u16.to_be_bytes());
            rec0[4..8].copy_from_slice(&(html.len() as u32).to_be_bytes());
            rec0[8..10].copy_from_slice(&1u16.to_be_bytes());
            rec0[10..12].copy_from_slice(&4096u16.to_be_bytes());
            rec0[16..20].copy_from_slice(b"MOBI");
            rec0[20..24].copy_from_slice(&232u32.to_be_bytes());
            rec0[28..32].copy_from_slice(&65001u32.to_be_bytes());
            rec0[108..112].copy_from_slice(&2u32.to_be_bytes());
            rec0[128..132].copy_from_slice(&0x40u32.to_be_bytes());
            rec0.extend_from_slice(&exth);
            let records: [&[u8]; 3] = [&rec0, &compressed, &jpg_bytes];
            let mut pdb = vec![0u8; 78 + records.len() * 8];
            pdb[0..8].copy_from_slice(b"AZWTest\0");
            pdb[76..78].copy_from_slice(&(records.len() as u16).to_be_bytes());
            let mut off = pdb.len() as u32;
            for (i, rec) in records.iter().enumerate() {
                let b = 78 + i * 8;
                pdb[b..b + 4].copy_from_slice(&off.to_be_bytes());
                off += rec.len() as u32;
            }
            for rec in records {
                pdb.extend_from_slice(rec);
            }
            fs::write(&azw_path, &pdb).unwrap();
        }
        let azw_out = root.join("out-azw");
        let azw_res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: azw_path,
                title: "AZW Sidecar Test".into(),
                author: "Jules Verne".into(),
                asin: "B09AZWTST1".into(),
                ..Default::default()
            },
            &azw_out,
            |_, _, _| {},
        )
        .unwrap();
        assert!(azw_res.output.ends_with("book.kfx"));
        assert_kfx_spec_invariants(
            &KfxContainer::deserialize(&fs::read(&azw_res.output).unwrap()).unwrap(),
        );
        assert!(
            azw_out
                .join("sidecars/thumbnail_B09AZWTST1_EBOK_portrait.jpg")
                .is_file()
        );
        assert!(
            azw_out
                .join("sidecars/XRAY.entities.B09AZWTST1.asc")
                .is_file()
        );
        assert!(
            azw_out
                .join("sidecars/LanguageLayer.en.B09AZWTST1.kll")
                .is_file()
        );

        // 8. LaTeX (.tex), Org-mode (.org), AsciiDoc (.adoc) -> MathML, popup footnotes, tables, auto-covers, X-Ray, Word Wise
        let tex_path = root.join("relativity.tex");
        fs::write(
            &tex_path,
            format!(
                "\\documentclass{{book}}\n\\title{{Relativity Notes}}\n\\author{{Albert Einstein}}\n\\begin{{document}}\n\\chapter{{Spacetime}}\n{rich_prose} Energy satisfies $E = mc^2$\\footnote{{Mass-energy equivalence.}}.\n\\begin{{equation}}\n\\frac{{dx}}{{dt}} = v\n\\end{{equation}}\n\\begin{{tabular}}{{ll}}\nTerm & Value \\\\\nSpeed & c \\\\\n\\end{{tabular}}\n\\end{{document}}\n"
            ),
        )
        .unwrap();
        let org_path = root.join("handbook.org");
        fs::write(
            &org_path,
            format!(
                "#+TITLE: Systems Notes\n#+AUTHOR: Ada Lovelace\n#+SERIES: Engineering\n#+VOLUME: 2\n\n* Architecture\n{rich_prose} *Important* idea[fn:o1] with $\\alpha + \\beta$.\n\n| Layer | Role |\n|-------+------|\n| Core  | KFX  |\n\n[fn:o1] Org mode popup footnote.\n"
            ),
        )
        .unwrap();
        let adoc_path = root.join("compilers.adoc");
        fs::write(
            &adoc_path,
            format!(
                "= Compiler Craft\nGrace Hopper\n:series: Systems Craft\n:volume: 1\n\n== Scanners\n\n{rich_prose} Uses *finite* automatafootnote:[Deterministic transitions.] and stem:[\\frac{{1}}{{n}}].\n\nNOTE: Keep parsers streaming.\n\n|===\n| Stage | Output\n| Lexer | Tokens\n|===\n"
            ),
        )
        .unwrap();

        for (label, path, expected_title, asin_code) in [
            ("tex", tex_path, "Relativity Notes", "B09TEXTST1"),
            ("org", org_path, "Systems Notes", "B09ORGTST1"),
            ("adoc", adoc_path, "Compiler Craft", "B09ADOCTST"),
        ] {
            let info = inspect_source(&path, &root.join(format!("insp-{label}"))).unwrap();
            assert_eq!(info.title, expected_title, "{label} title");
            assert!(
                !info.cover.is_empty(),
                "{label} should auto-generate preview cover"
            );
            let out_dir = root.join(format!("out-{label}"));
            let res = convert(
                &ConvertJob {
                    id: Uuid::new_v4().to_string(),
                    source: path,
                    title: info.title,
                    author: info.author,
                    series: info.series,
                    series_index: info.series_index,
                    asin: asin_code.into(),
                    auto_generate_covers: true,
                    ..Default::default()
                },
                &out_dir,
                |_, _, _| {},
            )
            .unwrap();
            let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
            assert_kfx_spec_invariants(&kfx);
            assert!(
                kfx_stories(&kfx)
                    .iter()
                    .any(|s| ion_has_field_sym(s, 616, 617)),
                "{label} must emit popup footnote trigger"
            );
            assert!(
                kfx_stories(&kfx).iter().any(|s| ion_has_field(s, 821)),
                "{label} must emit KVG MathML"
            );
            assert!(
                kfx_feat_names(&kfx).contains(&"yj_table"),
                "{label} must declare yj_table"
            );
            assert!(
                out_dir
                    .join(format!("sidecars/thumbnail_{asin_code}_EBOK_portrait.jpg"))
                    .is_file(),
                "{label} must emit auto-generated lockscreen cover thumbnail"
            );
            assert!(
                out_dir
                    .join(format!("sidecars/XRAY.entities.{asin_code}.asc"))
                    .is_file(),
                "{label} must emit X-Ray sidecar"
            );
            assert!(
                out_dir
                    .join(format!("sidecars/LanguageLayer.en.{asin_code}.kll"))
                    .is_file(),
                "{label} must emit Word Wise sidecar"
            );
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn converts_pdf_reflow_with_flate_stream_outlines_and_embedded_cover() {
        use crate::engine::kfx::KfxContainer;
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write as _;

        let root = temp_dir("pdf-reflow");
        let pdf_path = root.join("paper.pdf");

        let cover_img = image::RgbImage::from_pixel(120, 180, image::Rgb([35, 85, 145]));
        let cover_jpg = crate::engine::images::encode_opaque_jpeg_rgb(&cover_img, 85).unwrap();

        let stream_text = b"BT /F1 12 Tf 72 720 Td (Kaladin Stormblessed walked across Roshar in melancholy yet remained tenacious.) Tj 0 -30 Td (Later, Kaladin Stormblessed met Dalinar Kholin about the ubiquitous storm and ephemeral silence.) Tj 0 -30 Td (Even Kaladin Stormblessed knew Dalinar Kholin was magnanimous and sagacious.) Tj ET";
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(stream_text).unwrap();
        let flate_stream = encoder.finish().unwrap();

        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n");
        pdf.extend_from_slice(
            b"1 0 obj << /Type /Catalog /Pages 2 0 R /Outlines 8 0 R >> endobj\n",
        );
        pdf.extend_from_slice(
            b"2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >> endobj\n",
        );
        pdf.extend_from_slice(
            b"3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /XObject << /Im0 5 0 R >> >> >> endobj\n",
        );
        pdf.extend_from_slice(
            format!(
                "4 0 obj << /Filter /FlateDecode /Length {} >> stream\n",
                flate_stream.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&flate_stream);
        pdf.extend_from_slice(b"\nendstream endobj\n");
        pdf.extend_from_slice(
            format!(
                "5 0 obj << /Type /XObject /Subtype /Image /Width 120 /Height 180 /Filter /DCTDecode /Length {} >> stream\n",
                cover_jpg.len()
            )
            .as_bytes(),
        );
        pdf.extend_from_slice(&cover_jpg);
        pdf.extend_from_slice(b"\nendstream endobj\n");
        pdf.extend_from_slice(
            b"6 0 obj << /Title (Stormlight Paper) /Author (Brandon Sanderson) >> endobj\n",
        );
        pdf.extend_from_slice(b"8 0 obj << /Type /Outlines /First 9 0 R >> endobj\n");
        pdf.extend_from_slice(b"9 0 obj << /Title (Chapter One) /Dest [3 0 R /Fit] >> endobj\n");
        pdf.extend_from_slice(b"trailer << /Root 1 0 R /Info 6 0 R >>\n%%EOF\n");
        fs::write(&pdf_path, &pdf).unwrap();

        // Inspect should extract embedded JPEG cover from Page 1
        let info = inspect_source(&pdf_path, &root.join("insp")).unwrap();
        assert_eq!(info.title, "Stormlight Paper");
        assert!(!info.cover.is_empty());
        assert!(Path::new(&info.cover).is_file());

        // Reflow mode should compile /FlateDecode text into Enhanced-Typesetting Reflowable KFX + sidecars
        let reflow_out = root.join("out-reflow");
        let res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: pdf_path.clone(),
                title: info.title.clone(),
                author: info.author.clone(),
                asin: "B09PDFRFL1".into(),
                pdf_reflow: true,
                auto_generate_covers: true,
                ..Default::default()
            },
            &reflow_out,
            |_, _, _| {},
        )
        .unwrap();
        let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&kfx);
        assert!(
            reflow_out
                .join("sidecars/XRAY.entities.B09PDFRFL1.asc")
                .is_file()
        );
        assert!(
            reflow_out
                .join("sidecars/LanguageLayer.en.B09PDFRFL1.kll")
                .is_file()
        );

        // Print Replica mode (pdf_reflow: false) should ALSO emit lockscreen cover thumbnail sidecar
        let pr_out = root.join("out-pr");
        let pr_res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: pdf_path,
                title: info.title,
                author: info.author,
                asin: "B09PDFPR01".into(),
                pdf_reflow: false,
                auto_generate_covers: true,
                ..Default::default()
            },
            &pr_out,
            |_, _, _| {},
        )
        .unwrap();
        assert!(Path::new(&pr_res.output).is_file());
        assert!(
            pr_out
                .join("sidecars/thumbnail_B09PDFPR01_EBOK_portrait.jpg")
                .is_file()
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn emits_series_metadata_custom_cover_and_exports_kfx_sidecar_bundle() {
        use crate::engine::{ion::IonValue, kfx::KfxContainer};
        let root = temp_dir("series-export");
        let md_path = root.join("way_of_kings.md");
        fs::write(
            &md_path,
            "# Prelude\n\nIn the storm, Kaladin Stormblessed felt melancholy yet remained tenacious. Later, Kaladin Stormblessed spoke with Dalinar Kholin about the ubiquitous storm and ephemeral silence. Even Kaladin Stormblessed saw Dalinar Kholin was magnanimous and sagacious across Roshar.\n",
        )
        .unwrap();

        let custom_cov_path = root.join("my_cover.jpg");
        let cov_img = image::RgbImage::from_pixel(300, 450, image::Rgb([180, 45, 55]));
        fs::write(
            &custom_cov_path,
            crate::engine::images::encode_opaque_jpeg_rgb(&cov_img, 85).unwrap(),
        )
        .unwrap();

        let book_out = root.join("out-book");
        let res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: md_path,
                title: "The Way of Kings".into(),
                author: "Brandon Sanderson".into(),
                series: "The Stormlight Archive".into(),
                series_index: "1".into(),
                asin: "B09SERIEST".into(),
                custom_cover: Some(custom_cov_path.clone()),
                auto_generate_covers: true,
                ..Default::default()
            },
            &book_out,
            |_, _, _| {},
        )
        .unwrap();

        let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&kfx);

        // Verify $490 book_metadata contains standard title/author/ASIN and omits non-standard series keys
        let meta = kfx.root_ion(490).expect("$490 metadata must exist");
        let mut found_title = None;
        let mut found_series = None;
        let mut found_pos = None;
        if let Some(cats) = meta.field(491).and_then(IonValue::as_list) {
            for cat in cats {
                if let Some(entries) = cat.field(258).and_then(IonValue::as_list) {
                    for entry in entries {
                        let k = entry.field(492).and_then(IonValue::as_str);
                        let v = entry.field(307).and_then(IonValue::as_str);
                        if k == Some("title") {
                            found_title = v.map(str::to_owned);
                        } else if k == Some("series_name") {
                            found_series = v.map(str::to_owned);
                        } else if k == Some("series_position") {
                            found_pos = v.map(str::to_owned);
                        }
                    }
                }
            }
        }
        assert_eq!(found_title.as_deref(), Some("The Way of Kings"));
        assert_eq!(found_series, None);
        assert_eq!(found_pos, None);

        // Verify export_book_bundle exports KFX + .sdr (X-Ray + Word Wise) + lockscreen thumbnail
        let export_dir = root.join("exported");
        let exported =
            export_book_bundle(Path::new(&res.output), &export_dir, "The Way of Kings").unwrap();
        assert!(exported.is_file());
        assert!(
            export_dir
                .join("The Way of Kings.sdr/XRAY.entities.B09SERIEST.asc")
                .is_file()
        );
        assert!(
            export_dir
                .join("The Way of Kings.sdr/LanguageLayer.en.B09SERIEST.kll")
                .is_file()
        );
        assert!(
            export_dir
                .join("thumbnail_B09SERIEST_EBOK_portrait.jpg")
                .is_file()
        );

        // Verify Series metadata on Comic KFX too
        let comic_dir = root.join("sample-comic");
        fs::create_dir_all(&comic_dir).unwrap();
        let page_img = image::RgbImage::from_pixel(400, 600, image::Rgb([240, 240, 240]));
        fs::write(
            comic_dir.join("001.jpg"),
            crate::engine::images::encode_opaque_jpeg_rgb(&page_img, 85).unwrap(),
        )
        .unwrap();
        let comic_out = root.join("out-comic");
        let comic_res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: comic_dir,
                title: "Akira Vol. 1".into(),
                author: "Katsuhiro Otomo".into(),
                series: "Akira".into(),
                series_index: "1".into(),
                direction: "rtl".into(),
                custom_cover: Some(custom_cov_path),
                ..Default::default()
            },
            &comic_out,
            |_, _, _| {},
        )
        .unwrap();
        let comic_kfx = KfxContainer::deserialize(&fs::read(&comic_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&comic_kfx);
        let comic_meta = comic_kfx.root_ion(490).unwrap();
        let mut comic_title = None;
        let mut comic_series = None;
        if let Some(cats) = comic_meta.field(491).and_then(IonValue::as_list) {
            for cat in cats {
                if let Some(entries) = cat.field(258).and_then(IonValue::as_list) {
                    for entry in entries {
                        let k = entry.field(492).and_then(IonValue::as_str);
                        let v = entry.field(307).and_then(IonValue::as_str);
                        if k == Some("title") {
                            comic_title = v.map(str::to_owned);
                        } else if k == Some("series_name") {
                            comic_series = v.map(str::to_owned);
                        }
                    }
                }
            }
        }
        assert_eq!(comic_title.as_deref(), Some("Akira Vol. 1"));
        assert_eq!(comic_series, None);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn device_manager_lists_deletes_installs_fonts_and_extracts_clippings() {
        #[derive(Default)]
        struct MgrState {
            next_handle: u64,
            // folder_handle -> Vec<(handle, name, size, is_dir)>
            folders: HashMap<u64, Vec<(u64, String, u64, bool)>>,
            root_folders: HashMap<String, u64>,
            deleted: Vec<u64>,
            clippings_bytes: Option<Vec<u8>>,
        }
        struct MgrSession(Arc<Mutex<MgrState>>);
        impl DeviceSession for MgrSession {
            fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
                Ok(10)
            }
            fn ensure_root_folder(&mut self, name: &str) -> Result<Option<u64>> {
                let mut st = self.0.lock().unwrap();
                if let Some(&h) = st.root_folders.get(name) {
                    return Ok(Some(h));
                }
                st.next_handle += 1;
                let h = st.next_handle;
                st.root_folders.insert(name.to_owned(), h);
                st.folders.entry(h).or_default();
                Ok(Some(h))
            }
            fn storage_info(&mut self) -> Result<Option<device::KindleStorageSummary>> {
                Ok(Some(device::KindleStorageSummary {
                    free_bytes: 12_000_000_000,
                    total_bytes: 16_000_000_000,
                }))
            }
            fn list_folder_entries(
                &mut self,
                folder: u64,
            ) -> Result<Vec<(u64, String, u64, bool)>> {
                Ok(self
                    .0
                    .lock()
                    .unwrap()
                    .folders
                    .get(&folder)
                    .cloned()
                    .unwrap_or_default())
            }
            fn delete_object(&mut self, handle: u64) -> Result<()> {
                let mut st = self.0.lock().unwrap();
                st.deleted.push(handle);
                for list in st.folders.values_mut() {
                    list.retain(|(h, _, _, _)| *h != handle);
                }
                Ok(())
            }
            fn download_documents_file(&mut self, filename: &str) -> Result<Option<Vec<u8>>> {
                if filename == "My Clippings.txt" {
                    Ok(self.0.lock().unwrap().clippings_bytes.clone())
                } else {
                    Ok(None)
                }
            }
            fn find_file(&mut self, folder: u64, filename: &str) -> Result<Option<u64>> {
                Ok(self
                    .0
                    .lock()
                    .unwrap()
                    .folders
                    .get(&folder)
                    .and_then(|entries| {
                        entries
                            .iter()
                            .find(|(_, n, _, _)| n == filename)
                            .map(|(h, _, _, _)| *h)
                    }))
            }
            fn put_file(
                &mut self,
                folder: u64,
                filename: &str,
                _source: &Path,
                size: u64,
                _on_progress: &mut (dyn FnMut(u64, u64) + Send),
            ) -> Result<u64> {
                let mut st = self.0.lock().unwrap();
                st.next_handle += 1;
                let h = st.next_handle;
                st.folders
                    .entry(folder)
                    .or_default()
                    .push((h, filename.to_owned(), size, false));
                Ok(h)
            }
            fn get_file_size(&mut self, _handle: u64) -> Result<u64> {
                Ok(0)
            }
            fn close(&mut self) -> Result<()> {
                Ok(())
            }
        }

        let root = temp_dir("dev-mgr");
        let state = Arc::new(Mutex::new(MgrState {
            next_handle: 100,
            folders: HashMap::from([
                (
                    10,
                    vec![
                        (20, "Dune-abc.kfx".into(), 2_500_000, false),
                        (21, "Dune-abc.sdr".into(), 0, true),
                        (22, "Akira-def.kfx".into(), 50_000_000, false),
                    ],
                ),
                (21, vec![(30, "XRAY.entities.B001.asc".into(), 4096, false)]),
            ]),
            root_folders: HashMap::new(),
            deleted: Vec::new(),
            clippings_bytes: Some(
                b"Dune (Frank Herbert)\r\n- Your Highlight on page 12 | location 180-185 | Added on Friday, May 1, 2026 9:00:00 AM\r\n\r\nFear is the mind-killer.\r\n==========\r\n"
                    .to_vec(),
            ),
        }));

        let mut dev =
            KindleDevice::with_session(Box::new(MgrSession(state.clone())), "Mock Kindle");

        // 1. Storage + List
        let storage = dev.refresh_storage().unwrap().unwrap();
        assert_eq!(storage.free_bytes, 12_000_000_000);
        let books = dev.list_books().unwrap();
        assert_eq!(books.len(), 2);

        // 2. Delete book + verify matching .sdr folder AND its child X-Ray file were deleted
        dev.delete_book("Dune-abc.kfx").unwrap();
        let books_after = dev.list_books().unwrap();
        assert_eq!(books_after.len(), 1);
        assert_eq!(books_after[0].filename, "Akira-def.kfx");
        let deleted = state.lock().unwrap().deleted.clone();
        assert!(deleted.contains(&20) && deleted.contains(&21) && deleted.contains(&30));

        // 3. Install fonts: valid TTF + valid OTF accepted, corrupt file rejected, duplicate skipped
        let ttf = root.join("Bookerly.ttf");
        let otf = root.join("Literata.otf");
        let bad = root.join("Fake.ttf");
        fs::write(&ttf, b"\x00\x01\x00\x00dummyttf").unwrap();
        fs::write(&otf, b"OTTOdummyotf").unwrap();
        fs::write(&bad, b"NOTAFONT").unwrap();
        let installed = dev.install_fonts(&[ttf.clone(), otf, bad]).unwrap();
        assert_eq!(installed, 2);
        let reinstalled = dev.install_fonts(&[ttf]).unwrap();
        assert_eq!(reinstalled, 0);

        // 4. Read My Clippings.txt & export Markdown + JSON
        let raw_clip = dev.read_clippings_text().unwrap().unwrap();
        let parsed = clippings::parse_clippings(&raw_clip);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].title, "Dune");
        let md = clippings::export_clippings_markdown(&parsed);
        assert!(md.contains("Fear is the mind-killer."));
        let json = clippings::export_clippings_json(&parsed).unwrap();
        assert!(json.contains("Frank Herbert"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn typography_presets_and_custom_css_compile_into_kfx_and_bust_cache() {
        use super::kfx::{EntityPayload, KfxContainer};
        let root = temp_dir("typography-kfx");
        let md_path = root.join("chapter.md");
        fs::write(
            &md_path,
            "# Chapter One\n\n\
             Once upon a time in Arrakis, Paul Atreides walked across the endless golden desert.\n\n\
             The sand stretched beyond the horizon with remarkable stillness.\n\n\
             > Fear is the mind-killer.\n\n\
             Use `cargo test --locked` to check every invariant:\n\n\
             ```rust\nfn main() { println!(\"hello\"); }\n```\n",
        )
        .unwrap();

        let out_dir = root.join("out");
        let job_id = Uuid::new_v4().to_string();

        // 1. Novel preset: line-height 1.5, text-indent 1.2em, auto drop-caps on chapter opener
        let novel_job = ConvertJob {
            id: job_id.clone(),
            source: md_path.clone(),
            title: "Typography Novel".into(),
            author: "Frank Herbert".into(),
            direction: "ltr".into(),
            typography: typography::TypographyConfig::from_preset(typography::ReadingPreset::Novel),
            ..Default::default()
        };
        let res_novel = convert(&novel_job, &out_dir, |_, _, _| {}).unwrap();
        assert!(!res_novel.cached);
        let kfx_novel = KfxContainer::deserialize(&fs::read(&res_novel.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&kfx_novel);

        let mut has_lh_150 = false;
        let mut has_indent_120 = false;
        let mut has_dropcap = false;
        for ent in &kfx_novel.entities {
            if ent.ftype == 157
                && let EntityPayload::Ion(val) = &ent.payload
            {
                if let Some(lh) = val.field(42).and_then(|m| m.field(307))
                    && format!("{lh:?}").contains("15")
                {
                    has_lh_150 = true;
                }
                if let Some(ind) = val.field(36).and_then(|m| m.field(307))
                    && format!("{ind:?}").contains("12")
                {
                    has_indent_120 = true;
                }
                if val.field(125).is_some() && val.field(126).is_some() {
                    has_dropcap = true;
                }
            }
        }
        assert!(
            has_lh_150,
            "Novel preset must emit line-height 1.5 into KFX $157"
        );
        assert!(
            has_indent_120,
            "Novel preset must emit text-indent 1.2em into KFX $157"
        );
        assert!(
            has_dropcap,
            "Novel preset must emit auto drop caps ($125/$126) on chapter opener"
        );

        // 2. Identical typography hits the cache
        let res_novel_cached = convert(&novel_job, &out_dir, |_, _, _| {}).unwrap();
        assert!(res_novel_cached.cached);

        // 3. Accessible preset + custom CSS busts the cache and emits letter-spacing ($32) & 1.75x lh
        let mut acc_typo =
            typography::TypographyConfig::from_preset(typography::ReadingPreset::Accessible);
        acc_typo.custom_css = "blockquote { font-style: italic; }".into();
        let acc_job = ConvertJob {
            typography: acc_typo,
            ..novel_job
        };
        let res_acc = convert(&acc_job, &out_dir, |_, _, _| {}).unwrap();
        assert!(
            !res_acc.cached,
            "Changing typography config must bust the KFX cache"
        );
        let kfx_acc = KfxContainer::deserialize(&fs::read(&res_acc.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&kfx_acc);
        let has_letter_spacing = kfx_acc.entities.iter().any(|e| {
            e.ftype == 157 && matches!(&e.payload, EntityPayload::Ion(v) if v.field(32).is_some())
        });
        assert!(
            has_letter_spacing,
            "Accessible preset must emit letter-spacing ($32) into KFX $157"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn calibre_folder_and_sibling_sidecar_flow_into_kfx_and_lockscreen_cover() {
        use super::kfx::KfxContainer;
        let root = temp_dir("calibre-e2e");
        let lib_root = root.join("Calibre Library");
        let book_dir = lib_root.join("Brandon Sanderson").join("Mistborn (42)");
        fs::create_dir_all(&book_dir).unwrap();
        fs::write(lib_root.join("metadata.db"), b"SQLite format 3\0").unwrap();

        let md_file = book_dir.join("Mistborn.md");
        fs::write(
            &md_file,
            "# Prologue\n\n\
             Ash fell from the sky over Luthadel as Kelsier watched the mists swirl around Kelsier.\n\n\
             Vin stepped out into the evening air beside Kelsier and gazed toward the Keep.\n",
        )
        .unwrap();

        let cov_img = image::RgbImage::from_pixel(300, 450, image::Rgb([40, 60, 120]));
        let cov_bytes = crate::engine::images::encode_opaque_jpeg_rgb(&cov_img, 88).unwrap();
        fs::write(book_dir.join("cover.jpg"), &cov_bytes).unwrap();

        fs::write(
            book_dir.join("metadata.opf"),
            r##"<?xml version='1.0' encoding='utf-8'?>
<package xmlns="http://www.idpf.org/2007/opf" unique-identifier="uuid_id" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
    <dc:title>The Final Empire</dc:title>
    <dc:creator opf:role="aut">Brandon Sanderson</dc:creator>
    <dc:identifier opf:scheme="ISBN">9780765311788</dc:identifier>
    <dc:identifier opf:scheme="AMAZON">B002GYI9C4</dc:identifier>
    <dc:subject>Fantasy</dc:subject>
    <dc:subject>Epic</dc:subject>
    <meta name="calibre:series" content="Mistborn"/>
    <meta name="calibre:series_index" content="1"/>
    <meta name="calibre:rating" content="10"/>
  </metadata>
</package>"##,
        )
        .unwrap();

        assert!(calibre::is_calibre_library_root(&lib_root));
        assert!(calibre::is_calibre_book_folder(&book_dir));

        let scanned = calibre::scan_calibre_library(&lib_root, |_, _| {}).unwrap();
        assert_eq!(scanned.len(), 1);
        assert_eq!(scanned[0].title, "The Final Empire");
        assert_eq!(scanned[0].rating, Some(5));
        assert_eq!(
            calibre::search_calibre_books(&scanned, "mistborn sanderson").len(),
            1
        );

        // 1. Inspecting the Calibre book folder directly yields rich OPF metadata + cover.jpg
        let folder_inspect = inspect_source(&book_dir, &root.join("insp-folder")).unwrap();
        assert_eq!(folder_inspect.kind, "book");
        assert_eq!(folder_inspect.title, "The Final Empire");
        assert_eq!(folder_inspect.author, "Brandon Sanderson");
        assert_eq!(folder_inspect.series, "Mistborn");
        assert_eq!(folder_inspect.series_index, "1");
        assert_eq!(folder_inspect.isbn, "9780765311788");
        assert_eq!(folder_inspect.asin, "B002GYI9C4");
        assert!(folder_inspect.custom_cover.is_some());

        // 2. Inspecting the single .md file inside the Calibre folder enriches from sibling OPF
        let file_inspect = inspect_source(&md_file, &root.join("insp-file")).unwrap();
        assert_eq!(file_inspect.author, "Brandon Sanderson");
        assert_eq!(file_inspect.series, "Mistborn");
        assert_eq!(file_inspect.asin, "B002GYI9C4");
        assert!(file_inspect.custom_cover.is_some());

        // 3. Converting the Calibre book folder directly produces valid KFX + lockscreen cover sidecar
        let conv_dir = root.join("out-calibre");
        let res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: book_dir,
                title: folder_inspect.title,
                author: folder_inspect.author,
                series: folder_inspect.series,
                series_index: folder_inspect.series_index,
                isbn: folder_inspect.isbn,
                asin: folder_inspect.asin,
                custom_cover: folder_inspect.custom_cover,
                direction: "ltr".into(),
                ..Default::default()
            },
            &conv_dir,
            |_, _, _| {},
        )
        .unwrap();
        let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&kfx);
        assert!(
            conv_dir
                .join("sidecars/thumbnail_B002GYI9C4_EBOK_portrait.jpg")
                .is_file()
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn usb_mass_storage_kindle_session_copy_list_delete_fonts_and_clippings() {
        let root = temp_dir("ums-kindle");
        let vol = root.join("Kindle");
        fs::create_dir_all(vol.join("documents")).unwrap();
        fs::create_dir_all(vol.join("system/thumbnails")).unwrap();
        fs::write(
            vol.join("system/version.txt"),
            "Kindle 5.19.2 (467076 040)\n",
        )
        .unwrap();
        fs::write(
            vol.join("documents/My Clippings.txt"),
            "Dune (Frank Herbert)\r\n- Your Highlight on page 12 | location 180-185 | Added on Friday, May 1, 2026 9:00:00 AM\r\n\r\nThe spice must flow.\r\n==========\r\n",
        )
        .unwrap();

        assert!(device::is_kindle_volume_dir(&vol));
        assert!(!device::is_kindle_volume_dir(&root));

        let session = device::UsbMassStorageSession::open(vol.clone()).unwrap();
        let mut dev = KindleDevice::with_session(Box::new(session), "Kindle");

        // Prepare a converted book + sidecars to copy onto the volume
        let local_book_dir = root.join("local-book");
        fs::create_dir_all(local_book_dir.join("sidecars")).unwrap();
        let kfx_src = local_book_dir.join("book.kfx");
        let kfx_payload = b"CONTfake-kfx-payload-for-mass-storage-test";
        fs::write(&kfx_src, kfx_payload).unwrap();
        fs::write(
            local_book_dir.join("sidecars/thumbnail_B00TESTUMS_EBOK_portrait.jpg"),
            b"\xff\xd8\xff\xe0dummyjpg",
        )
        .unwrap();
        fs::write(
            local_book_dir.join("sidecars/XRAY.entities.B00TESTUMS.asc"),
            b"SQLite format 3\0",
        )
        .unwrap();

        let receipt = dev
            .copy(
                &kfx_src,
                "abcdef1234567890abcdef",
                kfx_payload.len() as u64,
                "Paperwhite Test",
                |_, _, _| {},
            )
            .unwrap();
        assert_eq!(receipt.bytes, kfx_payload.len() as u64);

        let copied_kfx = vol.join("documents/Kindle Thing/Paperwhite Test-abcdef1234567890.kfx");
        let copied_sdr = vol
            .join("documents/Kindle Thing/Paperwhite Test-abcdef1234567890.sdr/XRAY.entities.B00TESTUMS.asc");
        let copied_thumb = vol.join("system/thumbnails/thumbnail_B00TESTUMS_EBOK_portrait.jpg");
        assert!(copied_kfx.is_file());
        assert!(copied_sdr.is_file());
        assert!(copied_thumb.is_file());

        // List books
        let listed = dev.list_books().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].filename, "Paperwhite Test-abcdef1234567890.kfx");
        assert_eq!(listed[0].size, kfx_payload.len() as u64);

        // Install fonts
        let ttf = root.join("Literata.ttf");
        let invalid = root.join("Bad.ttf");
        fs::write(&ttf, b"\x00\x01\x00\x00dummyttf").unwrap();
        fs::write(&invalid, b"NOPE").unwrap();
        assert_eq!(dev.install_fonts(&[ttf, invalid]).unwrap(), 1);
        assert!(vol.join("fonts/Literata.ttf").is_file());

        // Read clippings
        let clip_text = dev.read_clippings_text().unwrap().unwrap();
        assert!(clip_text.contains("The spice must flow."));

        // Delete book removes both .kfx and .sdr folder
        dev.delete_book("Paperwhite Test-abcdef1234567890.kfx")
            .unwrap();
        assert!(!copied_kfx.exists());
        assert!(!copied_sdr.exists());
        assert!(dev.list_books().unwrap().is_empty());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn fast_lane_inspects_multiple_sources_concurrently() {
        let root = temp_dir("fast-lane");
        let (engine, events) = Engine::start(&root).unwrap();
        let src = fixtures_dir().join("comic-pages");
        let ids: Vec<String> = (0..4).map(|_| Uuid::new_v4().to_string()).collect();
        for id in &ids {
            engine
                .send(Request::Inspect {
                    id: id.clone(),
                    source: src.clone(),
                })
                .unwrap();
        }

        let mut inspected = std::collections::HashSet::new();
        while inspected.len() < ids.len() {
            match events.recv_blocking().expect("engine channel closed") {
                Event::Inspected { id, info, .. } => {
                    assert_eq!(info.pages, 3);
                    inspected.insert(id);
                }
                Event::Error { id, message, .. } => {
                    panic!("Inspect failed for {id:?}: {message}");
                }
                _ => {}
            }
        }
        assert_eq!(inspected.len(), ids.len());

        engine.send(Request::Shutdown).unwrap();
        while let Ok(ev) = events.recv_blocking() {
            if matches!(ev, Event::Closed) {
                break;
            }
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn engine_handles_cancellation_fast_lane_and_split_requests() {
        let root = temp_dir("engine-wave2b");
        let (engine, events) = Engine::start(&root).unwrap();
        assert!(matches!(events.recv_blocking().unwrap(), Event::Hello));

        // 1. A stale Cancel sent *before* Run must NOT poison a subsequent Run/Retry for that id,
        //    while cancelling queued Run & SplitComicVolume jobs behind an active job cancels them
        //    cleanly without producing output.
        let retry_run_id = Uuid::new_v4().to_string();
        let cancelled_run_id = Uuid::new_v4().to_string();
        let cancelled_split_id = Uuid::new_v4().to_string();
        let cancelled_split_dir = root.join("split-cancelled");

        // Stale cancel before Run (simulates a late cancel arriving after an earlier attempt ended)
        engine
            .send(Request::Cancel {
                id: retry_run_id.clone(),
            })
            .unwrap();
        // Start retry_run_id on the worker thread, then immediately queue & cancel the next two jobs
        engine
            .send(Request::Run {
                job: ConvertJob {
                    id: retry_run_id.clone(),
                    source: fixtures_dir().join("ordinary-book.epub"),
                    title: "Retried Book".into(),
                    author: "Tester".into(),
                    direction: "ltr".into(),
                    compress: true,
                    ..Default::default()
                },
                copy: false,
                folder_layout: crate::settings::DeviceFolderLayout::Flat,
            })
            .unwrap();
        engine
            .send(Request::Run {
                job: ConvertJob {
                    id: cancelled_run_id.clone(),
                    source: fixtures_dir().join("ordinary-book.epub"),
                    title: "Cancelled Book".into(),
                    author: "Tester".into(),
                    direction: "ltr".into(),
                    compress: true,
                    ..Default::default()
                },
                copy: false,
                folder_layout: crate::settings::DeviceFolderLayout::Flat,
            })
            .unwrap();
        engine
            .send(Request::Cancel {
                id: cancelled_run_id.clone(),
            })
            .unwrap();
        engine
            .send(Request::SplitComicVolume {
                id: cancelled_split_id.clone(),
                source: fixtures_dir().join("comic-pages"),
                dest_dir: cancelled_split_dir.clone(),
                base_name: "Cancelled Comic".into(),
                mode: splitter::SplitMode::MaxPages(2),
                trim_leading: 0,
                trim_trailing: 0,
            })
            .unwrap();
        engine
            .send(Request::Cancel {
                id: cancelled_split_id.clone(),
            })
            .unwrap();

        let mut retry_done = false;
        let mut run_cancelled = false;
        let mut split_cancelled = false;
        while !(retry_done && run_cancelled && split_cancelled) {
            match events.recv_blocking().expect("engine channel closed") {
                Event::Device { .. } | Event::Progress { .. } => continue,
                Event::Converted { id, .. } if id == retry_run_id => continue,
                Event::Finished { id, .. } if id == retry_run_id => retry_done = true,
                Event::Cancelled { id } if id == cancelled_run_id => run_cancelled = true,
                Event::Cancelled { id } if id == cancelled_split_id => split_cancelled = true,
                other => panic!("unexpected event while verifying cancellation: {other:?}"),
            }
        }
        assert!(
            root.join("books")
                .join(&retry_run_id)
                .join("book.kfx")
                .exists()
        );
        assert!(
            !root
                .join("books")
                .join(&cancelled_run_id)
                .join("book.kfx")
                .exists()
        );
        assert!(!cancelled_split_dir.exists());

        // 3. Active SplitComicVolume splits comic fixture into two CBZ volumes
        let split_id = Uuid::new_v4().to_string();
        let split_dir = root.join("split-out");
        engine
            .send(Request::SplitComicVolume {
                id: split_id.clone(),
                source: fixtures_dir().join("comic-pages"),
                dest_dir: split_dir,
                base_name: "Test Comic".into(),
                mode: splitter::SplitMode::MaxPages(2),
                trim_leading: 0,
                trim_trailing: 0,
            })
            .unwrap();
        loop {
            match events.recv_blocking().expect("engine channel closed") {
                Event::SplitFinished {
                    id,
                    output_paths,
                    part_page_counts,
                } if id == split_id => {
                    assert_eq!(output_paths.len(), 2);
                    assert_eq!(part_page_counts, vec![2, 1]);
                    assert!(output_paths.iter().all(|p| p.is_file()));
                    break;
                }
                Event::Device { .. } | Event::TaskProgress { .. } => continue,
                other => panic!("expected SplitFinished, got {other:?}"),
            }
        }

        // 4. FastLane TOC inspection, SDR listing, sidecar write, and vocab/clippings exports
        let toc_id = Uuid::new_v4().to_string();
        let sidecar_src = root.join("sidecar-book.epub");
        fs::write(&sidecar_src, b"placeholder").unwrap();
        let vocab_dir = root.join("vocab-export");
        let clip_dir = root.join("clip-export");

        engine
            .send(Request::InspectBookToc {
                id: toc_id.clone(),
                source: fixtures_dir().join("ordinary-book.epub"),
            })
            .unwrap();
        engine.send(Request::ListSdrBackups).unwrap();
        engine
            .send(Request::WriteMetadataSidecar {
                id: Uuid::new_v4().to_string(),
                source: sidecar_src,
                is_comic: false,
                meta: metadata::SidecarMetadata {
                    title: "Sidecar Test".into(),
                    author: "Test Author".into(),
                    ..Default::default()
                },
            })
            .unwrap();
        engine
            .send(Request::ExportVocab {
                entries: vec![vocab::VocabEntry {
                    id: "v1".into(),
                    word: "ephemeral".into(),
                    stem: "ephemeral".into(),
                    lang: "en".into(),
                    usage: "An ephemeral moment.".into(),
                    book_title: "Dune".into(),
                    authors: "Frank Herbert".into(),
                    timestamp_ms: 1_700_000_000_000,
                    mastered: false,
                }],
                dest_dir: vocab_dir.clone(),
            })
            .unwrap();
        engine
            .send(Request::ExportClippingsData {
                books: vec![clippings::BookClippings {
                    title: "Dune".into(),
                    author: "Frank Herbert".into(),
                    entries: vec![clippings::ClippingEntry {
                        book_title: "Dune".into(),
                        author: "Frank Herbert".into(),
                        kind: clippings::ClippingKind::Highlight,
                        page: Some("10".into()),
                        location: Some("100-102".into()),
                        location_start: Some(100),
                        added_on: None,
                        body: "Fear is the mind-killer.".into(),
                    }],
                }],
                dest_dir: clip_dir.clone(),
            })
            .unwrap();

        let mut saw_toc = false;
        let mut saw_sdrs = false;
        let mut saw_sidecar = false;
        let mut saw_vocab = false;
        let mut saw_clippings = false;
        while !(saw_toc && saw_sdrs && saw_sidecar && saw_vocab && saw_clippings) {
            match events.recv_blocking().expect("engine channel closed") {
                Event::BookTocReady { id, toc, .. } if id == toc_id => {
                    assert!(!toc.is_empty());
                    saw_toc = true;
                }
                Event::SdrBackupsListed { backups } => {
                    assert!(backups.is_empty());
                    saw_sdrs = true;
                }
                Event::SidecarWritten { path, .. } => {
                    assert!(
                        path.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n == "sidecar-book.opf"),
                        "unexpected sidecar path: {}",
                        path.display()
                    );
                    assert!(root.join("sidecar-book.opf").is_file());
                    saw_sidecar = true;
                }
                Event::VocabExported { count, dest_dir } => {
                    assert_eq!(count, 1);
                    assert_eq!(dest_dir, vocab_dir);
                    assert!(vocab_dir.join("Kindle Vocabulary (Anki).tsv").is_file());
                    saw_vocab = true;
                }
                Event::ClippingsExported {
                    count,
                    book_count,
                    dest_dir,
                } => {
                    assert_eq!(count, 1);
                    assert_eq!(book_count, 1);
                    assert_eq!(dest_dir, clip_dir);
                    assert!(clip_dir.join("Kindle Highlights (Readwise).csv").is_file());
                    saw_clippings = true;
                }
                Event::Device { .. } => {}
                other => panic!("unexpected event: {other:?}"),
            }
        }

        engine.send(Request::Shutdown).unwrap();
        while let Ok(ev) = events.recv_blocking() {
            if matches!(ev, Event::Closed) {
                break;
            }
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn pdf_comic_autodetects_converts_previews_splits_and_merges() {
        use crate::{
            engine::{
                images::{cbz_image_entries, encode_opaque_jpeg_rgb},
                ion::IonValue,
                kfx::KfxContainer,
                merger::merge_comic_chapters_to_cbz,
                preview::{ComicPreviewRequest, render_comic_page_preview},
                splitter::{SplitMode, split_comic_into_cbz_volumes},
            },
            settings::ComicPanelMode,
        };
        use image::{Rgb, RgbImage};

        let root = temp_dir("pdf-comic-e2e");
        let pdf_path = root.join("Humble Space Saga Issue 01.pdf");

        let make_stream_obj = |extra_dict: &str, data: &[u8]| -> Vec<u8> {
            let mut v = format!("<< {extra_dict} /Length {} >>\nstream\n", data.len()).into_bytes();
            v.extend_from_slice(data);
            v.extend_from_slice(b"\nendstream");
            v
        };
        let build_pdf = |objs: &[(u32, Vec<u8>)], root_id: u32, info_id: Option<u32>| -> Vec<u8> {
            let max_id = objs.iter().map(|(id, _)| *id).max().unwrap_or(0) as usize;
            let mut offsets = vec![0usize; max_id + 1];
            let mut out = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
            for (id, body) in objs {
                offsets[*id as usize] = out.len();
                out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
                out.extend_from_slice(body);
                out.extend_from_slice(b"\nendobj\n");
            }
            let xref_off = out.len();
            out.extend_from_slice(format!("xref\n0 {}\n", max_id + 1).as_bytes());
            out.extend_from_slice(b"0000000000 65535 f \n");
            for &off in &offsets[1..] {
                if off == 0 {
                    out.extend_from_slice(b"0000000000 65535 f \n");
                } else {
                    out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
                }
            }
            let info_part = info_id.map_or(String::new(), |i| format!(" /Info {i} 0 R"));
            out.extend_from_slice(
                format!(
                    "trailer\n<< /Size {} /Root {root_id} 0 R{info_part} >>\nstartxref\n{xref_off}\n%%EOF\n",
                    max_id + 1
                )
                .as_bytes(),
            );
            out
        };

        // Draw 6 distinct colorful 4-panel comic pages (600x900) so Guided View & LTR detection trigger.
        let palette: [[u8; 3]; 6] = [
            [210, 55, 55],
            [50, 175, 80],
            [55, 95, 215],
            [225, 165, 45],
            [175, 65, 200],
            [45, 180, 190],
        ];
        let mut objs: Vec<(u32, Vec<u8>)> = vec![
            (
                1,
                b"<< /Type /Catalog /Pages 2 0 R /Outlines 3 0 R >>".to_vec(),
            ),
            (
                2,
                b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R] /Count 6 /MediaBox [0 0 600 900] >>"
                    .to_vec(),
            ),
            (3, b"<< /Type /Outlines /First 4 0 R >>".to_vec()),
            (
                4,
                b"<< /Title (Issue 1: Opening) /Dest [10 0 R /Fit] /Next 5 0 R >>".to_vec(),
            ),
            (
                5,
                b"<< /Title (Issue 2: Climax) /Dest [13 0 R /Fit] >>".to_vec(),
            ),
            (
                6,
                b"<< /Title (Humble Space Saga) /Author (Fiona Artist) >>".to_vec(),
            ),
        ];

        for (i, &accent) in palette.iter().enumerate() {
            let mut img = RgbImage::from_pixel(600, 900, Rgb([255, 255, 255]));
            for (px, py, pw, ph) in [
                (30u32, 30u32, 255u32, 405u32),
                (315, 30, 255, 405),
                (30, 465, 255, 405),
                (315, 465, 255, 405),
            ] {
                for y in py..py + ph {
                    for x in px..px + pw {
                        let border =
                            x < px + 5 || x >= px + pw - 5 || y < py + 5 || y >= py + ph - 5;
                        img.put_pixel(
                            x,
                            y,
                            if border {
                                Rgb([10, 10, 10])
                            } else {
                                Rgb(accent)
                            },
                        );
                    }
                }
            }
            let jpg = encode_opaque_jpeg_rgb(&img, 88).unwrap();
            let page_obj = 10 + i as u32;
            let content_obj = 20 + i as u32;
            let img_obj = 30 + i as u32;
            objs.push((
                page_obj,
                format!(
                    "<< /Type /Page /Parent 2 0 R /Contents {content_obj} 0 R /Resources << /XObject << /Im0 {img_obj} 0 R >> >> >>"
                )
                .into_bytes(),
            ));
            objs.push((
                content_obj,
                make_stream_obj("", b"q 600 0 0 900 0 0 cm /Im0 Do Q"),
            ));
            objs.push((
                img_obj,
                make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 600 /Height 900 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                    &jpg,
                ),
            ));
        }

        let pdf_bytes = build_pdf(&objs, 1, Some(6));
        fs::write(&pdf_path, &pdf_bytes).unwrap();

        // 1. Inspect auto-detects comic PDF, direction, page count, and cover JPEG
        let info = inspect_source(&pdf_path, &root.join("insp")).unwrap();
        assert_eq!(info.kind, "comic");
        assert!(info.pdf_detected_comic);
        assert_eq!(info.pages, 6);
        assert_eq!(info.direction, "ltr");
        assert_eq!(info.title, "Humble Space Saga");
        assert_eq!(info.author, "Fiona Artist");
        assert!(!info.cover.is_empty());
        assert!(Path::new(&info.cover).is_file());

        // 2. Convert with pdf_comic: true -> valid Comic KFX with Guided View & PDF outline chapters
        let out_dir = root.join("out");
        let comic_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: pdf_path.clone(),
            title: info.title.clone(),
            author: info.author.clone(),
            direction: info.direction.clone(),
            compress: true,
            panel_mode: ComicPanelMode::GuidedView,
            pdf_comic: true,
            ..Default::default()
        };
        let comic_res = convert(&comic_job, &out_dir, |_, _, _| {}).unwrap();
        assert!(comic_res.validated);
        assert_eq!(comic_res.pages, 6);

        let feat_names = |kfx: &KfxContainer| -> Vec<String> {
            kfx.root_ion(585)
                .and_then(|f| f.field(590))
                .and_then(IonValue::as_list)
                .map(|list| {
                    list.iter()
                        .filter_map(|e| e.field(492).and_then(IonValue::as_str).map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        };
        let comic_kfx = KfxContainer::deserialize(&fs::read(&comic_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&comic_kfx);
        let comic_feats = feat_names(&comic_kfx);
        assert!(
            comic_feats.iter().any(|f| f == "yj_non_pdf_fixed_layout"),
            "expected comic KFX feature, got {comic_feats:?}"
        );
        assert!(
            !comic_feats.iter().any(|f| f == "yj_pdf_support"),
            "comic PDF must not compile as Print Replica: {comic_feats:?}"
        );
        assert!(
            comic_feats.iter().any(|f| f == "yj_publisher_panels"),
            "expected Guided View panels on comic PDF, got {comic_feats:?}"
        );

        fn unwrap_ann(v: &IonValue) -> &IonValue {
            match v {
                IonValue::Annotated(_, inner) => inner.as_ref(),
                other => other,
            }
        }
        let mut toc_labels = Vec::new();
        if let Some(IonValue::List(orders)) = comic_kfx.root_ion(389) {
            for order in orders {
                if let Some(IonValue::List(containers)) = order.field(392) {
                    for cont in containers {
                        let cont = unwrap_ann(cont);
                        if cont.field(235).and_then(IonValue::as_symbol) == Some(212)
                            && let Some(IonValue::List(units)) = cont.field(247)
                        {
                            for unit in units {
                                if let Some(lbl) = unwrap_ann(unit)
                                    .field(241)
                                    .and_then(|r| r.field(244))
                                    .and_then(IonValue::as_str)
                                {
                                    toc_labels.push(lbl.to_owned());
                                }
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(toc_labels, vec!["Issue 1: Opening", "Issue 2: Climax"]);

        // 3. Live preview renders page 0 and page 3 of the comic PDF
        let prev0 = render_comic_page_preview(
            &pdf_path,
            &ComicPreviewRequest {
                page_index: 0,
                rtl: false,
                panel_mode: ComicPanelMode::GuidedView,
                apply_filters: true,
                show_panel_boxes: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(prev0.page_index, 0);
        assert_eq!(prev0.total_pages, 6);
        assert!(prev0.preview_jpeg.starts_with(&[0xFF, 0xD8, 0xFF]));

        let prev3 = render_comic_page_preview(
            &pdf_path,
            &ComicPreviewRequest {
                page_index: 3,
                rtl: false,
                panel_mode: ComicPanelMode::GuidedView,
                apply_filters: true,
                show_panel_boxes: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(prev3.page_index, 3);
        assert_eq!(prev3.total_pages, 6);
        assert!(prev3.preview_jpeg.starts_with(&[0xFF, 0xD8, 0xFF]));
        assert_ne!(prev0.preview_jpeg, prev3.preview_jpeg);

        // 4. Splitter splits the 6-page comic PDF into two 3-page CBZ volumes
        let split_res = split_comic_into_cbz_volumes(
            &pdf_path,
            &root.join("split"),
            "Humble Space Saga",
            SplitMode::MaxPages(3),
            0,
            0,
            None,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(split_res.output_paths.len(), 2);
        assert_eq!(split_res.part_page_counts, vec![3, 3]);
        for part in &split_res.output_paths {
            assert!(part.is_file());
            assert_eq!(cbz_image_entries(part).unwrap().len(), 3);
        }

        // 5. Merger merges two 6-page comic PDFs into one 12-page multi-chapter CBZ
        let pdf_path2 = root.join("Humble Space Saga Issue 02.pdf");
        fs::copy(&pdf_path, &pdf_path2).unwrap();
        let merged_cbz = root.join("Humble Space Saga Omnibus.cbz");
        let merged_pages = merge_comic_chapters_to_cbz(
            &[pdf_path.clone(), pdf_path2],
            &merged_cbz,
            "Humble Space Saga Omnibus",
            "Fiona Artist",
            Some("Humble Space Saga"),
            Some("1"),
            "ltr",
            |_, _| {},
        )
        .unwrap();
        assert_eq!(merged_pages, 12);
        let merged_entries = cbz_image_entries(&merged_cbz).unwrap();
        assert_eq!(merged_entries.len(), 12);
        assert!(merged_entries[0].starts_with("001 - "));
        assert!(merged_entries[6].starts_with("002 - "));

        // 6. Toggling pdf_comic: false on the same PDF busts cache and outputs Print Replica
        let mut pr_job = comic_job;
        pr_job.pdf_comic = false;
        let pr_res = convert(&pr_job, &out_dir, |_, _, _| {}).unwrap();
        assert!(!pr_res.cached, "toggling pdf_comic must bust cache");
        assert_ne!(pr_res.fingerprint, comic_res.fingerprint);
        assert_eq!(pr_res.pages, 6);
        let pr_kfx = KfxContainer::deserialize(&fs::read(&pr_res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&pr_kfx);
        let pr_feats = feat_names(&pr_kfx);
        assert!(
            pr_feats.iter().any(|f| f == "yj_pdf_support"),
            "expected Print Replica yj_pdf_support feature when pdf_comic=false, got {pr_feats:?}"
        );
        assert!(
            !pr_feats.iter().any(|f| f == "yj_pdf_backed_fixed_layout"),
            "Print Replica must not emit unsupported yj_pdf_backed_fixed_layout: {pr_feats:?}"
        );
        assert!(!pr_feats.iter().any(|f| f == "yj_non_pdf_fixed_layout"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn scan_cleanup_fixes_death_note_style_blacks_and_off_white_paper_on_colorsoft() {
        use crate::{
            engine::images::{
                ComicPageInputs, ImageOptions, encode_opaque_jpeg_rgb, prepare_comic_into_spool,
            },
            settings::KindleModel,
        };
        use image::{ColorType, Rgb, RgbImage};

        let root = temp_dir("scan-cleanup-colorsoft");
        let comic = root.join("Death Note Synthetic");
        fs::create_dir_all(&comic).unwrap();

        // Page 0 (Cover): Full-color beige parchment illustration (Death Note Vol 7 cover style)
        let cover = RgbImage::from_fn(256, 384, |x, y| {
            if !(24..232).contains(&x) || !(24..360).contains(&y) {
                Rgb([201, 194, 183])
            } else if x < 128 && y < 192 {
                Rgb([205, 50, 45])
            } else if x >= 128 && y < 192 {
                Rgb([40, 95, 190])
            } else if x < 128 {
                Rgb([220, 175, 55])
            } else {
                Rgb([35, 95, 55])
            }
        });
        let p0 = comic.join("01-cover.jpg");
        fs::write(&p0, encode_opaque_jpeg_rgb(&cover, 95).unwrap()).unwrap();

        // Page 1: Washed-out CMYK RGB(50, 55, 55) blacks + midtone screentone + RGB(254, 255, 254) paper
        let washed = RgbImage::from_fn(256, 384, |_, y| {
            if y < 76 {
                Rgb([50, 55, 55])
            } else if y < 152 {
                Rgb([150, 150, 150])
            } else {
                Rgb([254, 255, 254])
            }
        });
        let p1 = comic.join("02-cmyk-washed.jpg");
        fs::write(&p1, encode_opaque_jpeg_rgb(&washed, 95).unwrap()).unwrap();

        // Page 2: Off-white gray RGB(226, 226, 226) paper + dark ink
        let gray_paper = RgbImage::from_fn(256, 384, |_, y| {
            if y < 76 {
                Rgb([4, 4, 4])
            } else if y < 136 {
                Rgb([128, 128, 128])
            } else {
                Rgb([226, 226, 226])
            }
        });
        let p2 = comic.join("03-gray-paper.jpg");
        fs::write(&p2, encode_opaque_jpeg_rgb(&gray_paper, 95).unwrap()).unwrap();

        // Page 3: Yellowed paper RGB(238, 226, 200) + washed-out ink RGB(45, 42, 38)
        let yellowed = RgbImage::from_fn(256, 384, |_, y| {
            if y < 76 {
                Rgb([45, 42, 38])
            } else if y < 136 {
                Rgb([140, 132, 118])
            } else {
                Rgb([238, 226, 200])
            }
        });
        let p3 = comic.join("04-yellowed.jpg");
        fs::write(&p3, encode_opaque_jpeg_rgb(&yellowed, 95).unwrap()).unwrap();

        let paths = vec![p0, p1, p2, p3];
        let opts = ImageOptions {
            compress: true,
            kindle_model: KindleModel::ScribeColorsoft,
            clean_scans: true,
            ..Default::default()
        };
        let pages = prepare_comic_into_spool(
            ComicPageInputs::Folder {
                root: &comic,
                paths: &paths,
            },
            &opts,
            None,
            |_| {},
        )
        .unwrap();
        assert_eq!(pages.len(), 4);

        // Cover stays full-color RGB and beige parchment border is NOT bleached to white
        assert!(pages[0].color);
        let cov_dec = image::load_from_memory(&pages[0].blob.read_bytes().unwrap()).unwrap();
        assert_eq!(cov_dec.color(), ColorType::Rgb8);
        let [cr, cg, cb] = cov_dec.to_rgb8().get_pixel(8, 8).0;
        assert!(
            (185..=218).contains(&cr)
                && (178..=210).contains(&cg)
                && (168..=198).contains(&cb)
                && cr > cb,
            "cover parchment was bleached or distorted: [{cr}, {cg}, {cb}]"
        );

        // Pages 1, 2, 3 all neutralize & clean to grayscale L8 on Scribe Colorsoft with true black/white
        for (idx, label) in [(1, "cmyk-washed"), (2, "gray-paper"), (3, "yellowed")] {
            assert!(
                !pages[idx].color,
                "page {idx} ({label}) should become grayscale L8 after scan cleanup"
            );
            let dec = image::load_from_memory(&pages[idx].blob.read_bytes().unwrap()).unwrap();
            assert_eq!(
                dec.color(),
                ColorType::L8,
                "page {idx} ({label}) must encode as L8 grayscale JPEG"
            );
            let luma = dec.to_luma8();
            let ink = luma.get_pixel(128, 30).0[0];
            let paper = luma.get_pixel(128, 300).0[0];
            assert!(
                ink <= 3,
                "page {idx} ({label}) ink not pulled to true black: {ink}"
            );
            assert!(
                paper >= 252,
                "page {idx} ({label}) paper not pulled to true white: {paper}"
            );
        }

        // Midtone screentone on Page 1 must be preserved (not crushed or blown out)
        let p1_luma = image::load_from_memory(&pages[1].blob.read_bytes().unwrap())
            .unwrap()
            .to_luma8();
        let mid = p1_luma.get_pixel(128, 110).0[0];
        assert!(
            (95..=165).contains(&mid),
            "page 1 screentone midtone distorted: {mid}"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn comic_folder_with_comic_info_xml_converts_cleanly_and_busts_cache() {
        let root = temp_dir("comic-folder-xml");
        let comic_dir = root.join("manga-folder");
        fs::create_dir_all(&comic_dir).unwrap();
        for i in 1..=3u8 {
            let img = image::RgbImage::from_pixel(256, 384, image::Rgb([i * 60, 200, 180]));
            let bytes = images::encode_opaque_jpeg_rgb(&img, 90).unwrap();
            fs::write(comic_dir.join(format!("{i:03}.jpg")), bytes).unwrap();
        }
        let ci_path = comic_dir.join("ComicInfo.xml");
        fs::write(
            &ci_path,
            "<ComicInfo><Title>Folder Test</Title><Manga>Yes</Manga></ComicInfo>",
        )
        .unwrap();

        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: comic_dir.clone(),
            title: "Folder Test".into(),
            author: "Author".into(),
            direction: "rtl".into(),
            ..Default::default()
        };
        let first = books::convert(&job, &root, |_, _, _| {}).unwrap();
        assert_eq!(first.pages, 3);
        assert!(Path::new(&first.output).is_file());

        // Modifying ComicInfo.xml must bust the conversion cache without attempting to decode it as an image
        fs::write(
            &ci_path,
            "<ComicInfo><Title>Folder Test Revised</Title><Manga>Yes</Manga></ComicInfo>",
        )
        .unwrap();
        let second = books::convert(&job, &root, |_, _, _| {}).unwrap();
        assert_eq!(second.pages, 3);
        assert_ne!(second.fingerprint, first.fingerprint);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn epub_deeply_nested_dom_does_not_overflow_stack_and_strips_unsafe_links() {
        use std::io::Write as _;
        let root = temp_dir("deep-dom-regression");
        let epub_path = root.join("deep.epub");

        let mut body = String::from("<h1>Deep Nesting Test</h1>");
        for _ in 0..400 {
            body.push_str("<div>");
        }
        body.push_str(
            r#"<p>Leaf survives 400 nested divs with <a href="javascript:alert(1)">unsafe</a> link.</p>"#,
        );
        for _ in 0..400 {
            body.push_str("</div>");
        }
        for _ in 0..32 {
            body.push_str("<ul><li>");
        }
        body.push_str("Deep list leaf item");
        for _ in 0..32 {
            body.push_str("</li></ul>");
        }
        let ch1 = format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Deep</title></head><body>{body}</body></html>"#
        );

        let file = fs::File::create(&epub_path).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zw.start_file("mimetype", stored).unwrap();
        zw.write_all(b"application/epub+zip").unwrap();
        let defl = zip::write::SimpleFileOptions::default();
        zw.start_file("META-INF/container.xml", defl).unwrap();
        zw.write_all(
            br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        )
        .unwrap();
        zw.start_file("OEBPS/content.opf", defl).unwrap();
        zw.write_all(
            br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">deep-dom</dc:identifier><dc:title>Deep DOM</dc:title><dc:language>en</dc:language></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
        )
        .unwrap();
        zw.start_file("OEBPS/ch1.xhtml", defl).unwrap();
        zw.write_all(ch1.as_bytes()).unwrap();
        zw.finish().unwrap();

        let job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: epub_path,
            title: "Deep DOM".into(),
            author: "Tester".into(),
            direction: "ltr".into(),
            ..Default::default()
        };
        let res = books::convert(&job, &root, |_, _, _| {}).unwrap();
        let kfx_bytes = fs::read(&res.output).unwrap();
        let lossy = String::from_utf8_lossy(&kfx_bytes);
        assert!(lossy.contains("Leaf survives 400 nested divs"));
        assert!(lossy.contains("Deep list leaf item"));
        assert!(!lossy.contains("javascript:"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn cbz_image_entries_rejects_windows_drive_and_traversal_paths() {
        use std::io::Write as _;
        let root = temp_dir("cbz-traversal-regression");
        let cbz_path = root.join("traversal.cbz");
        let file = fs::File::create(&cbz_path).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        for name in [
            "../../etc/evil.jpg",
            "/abs/evil.jpg",
            r"C:\windows\evil.jpg",
            "sub/../../../escape.png",
            "__MACOSX/._01.jpg",
            ".hidden/02.jpg",
            "safe/01.jpg",
            "safe/02.png",
        ] {
            zw.start_file(name, opts).unwrap();
            zw.write_all(b"dummy").unwrap();
        }
        zw.finish().unwrap();

        let entries = images::cbz_image_entries(&cbz_path).unwrap();
        assert_eq!(entries, vec!["safe/01.jpg", "safe/02.png"]);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn lightweight_semaphore_caps_concurrent_large_inspects() {
        use std::sync::atomic::AtomicUsize;

        let sem = Arc::new(LightweightSemaphore::new(2));
        let active = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..6 {
            let s = Arc::clone(&sem);
            let act = Arc::clone(&active);
            let max = Arc::clone(&max_seen);
            handles.push(std::thread::spawn(move || {
                let _permit = s.acquire();
                let cur = act.fetch_add(1, Ordering::SeqCst) + 1;
                max.fetch_max(cur, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(20));
                act.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert!(max_seen.load(Ordering::SeqCst) <= 2);
        assert!(max_seen.load(Ordering::SeqCst) >= 1);
    }

    #[test]
    fn engine_coalesces_rapid_comic_preview_requests_on_single_worker() {
        let root = temp_dir("preview-coalesce");
        let (engine, events) = Engine::start(&root).unwrap();
        assert!(matches!(events.recv_blocking().unwrap(), Event::Hello));

        let book_id = Uuid::new_v4().to_string();
        let comic_src = fixtures_dir().join("comic-pages");
        let total_ticks = 15u64;
        for req_id in 1..=total_ticks {
            engine
                .send(Request::PreviewComicPage {
                    book_id: book_id.clone(),
                    request_id: req_id,
                    source: comic_src.clone(),
                    request: preview::ComicPreviewRequest {
                        page_index: (req_id as usize) % 3,
                        ..Default::default()
                    },
                })
                .unwrap();
        }

        let mut received_ids = Vec::new();
        loop {
            match events.recv_blocking().expect("engine channel closed") {
                Event::ComicPreviewReady {
                    book_id: got_id,
                    request_id,
                    preview_jpeg,
                    ..
                } => {
                    assert_eq!(got_id, book_id);
                    assert!(preview_jpeg.starts_with(&[0xFF, 0xD8, 0xFF]));
                    if let Some(&prev) = received_ids.last() {
                        assert!(
                            request_id > prev,
                            "preview frames arrived out of order: {prev} -> {request_id}"
                        );
                    }
                    received_ids.push(request_id);
                    if request_id == total_ticks {
                        break;
                    }
                }
                Event::ComicPreviewError { message, .. } => {
                    panic!("unexpected preview error: {message}");
                }
                _ => {}
            }
        }
        assert_eq!(received_ids.last().copied(), Some(total_ticks));

        drop(engine);
        while let Ok(ev) = events.recv_blocking() {
            if matches!(ev, Event::Closed) {
                break;
            }
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn engine_pipelines_conversion_with_usb_copy_and_serializes_usb_ops() {
        use device::DeviceSession;
        use std::time::{Duration, Instant};

        struct SlowMockSession {
            in_use: Arc<AtomicBool>,
            next_handle: u64,
            files: HashMap<u64, (String, u64)>,
            first_copy_gate: Arc<(Mutex<bool>, Condvar)>,
            first_copy_waited: bool,
        }

        impl SlowMockSession {
            fn enter(&self) -> impl Drop + use<> {
                assert!(
                    !self.in_use.swap(true, Ordering::SeqCst),
                    "concurrent DeviceSession access detected!"
                );
                struct Guard(Arc<AtomicBool>);
                impl Drop for Guard {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::SeqCst);
                    }
                }
                Guard(Arc::clone(&self.in_use))
            }
        }

        impl DeviceSession for SlowMockSession {
            fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
                let _g = self.enter();
                Ok(1)
            }
            fn list_folder_entries(
                &mut self,
                folder: u64,
            ) -> Result<Vec<(u64, String, u64, bool)>> {
                let _g = self.enter();
                if folder != 1 {
                    return Ok(Vec::new());
                }
                Ok(self
                    .files
                    .iter()
                    .map(|(&h, (n, sz))| (h, n.clone(), *sz, false))
                    .collect())
            }
            fn delete_object(&mut self, handle: u64) -> Result<()> {
                let _g = self.enter();
                self.files.remove(&handle);
                Ok(())
            }
            fn find_file(&mut self, folder: u64, filename: &str) -> Result<Option<u64>> {
                let _g = self.enter();
                if folder != 1 {
                    return Ok(None);
                }
                Ok(self
                    .files
                    .iter()
                    .find(|(_, (n, _))| n.eq_ignore_ascii_case(filename))
                    .map(|(&h, _)| h))
            }
            fn put_file(
                &mut self,
                folder: u64,
                filename: &str,
                source: &Path,
                size: u64,
                on_progress: &mut (dyn FnMut(u64, u64) + Send),
            ) -> Result<u64> {
                self.put_file_cancellable(folder, filename, source, size, None, on_progress)
            }
            fn put_file_cancellable(
                &mut self,
                _folder: u64,
                filename: &str,
                _source: &Path,
                size: u64,
                cancel: Option<&AtomicBool>,
                on_progress: &mut (dyn FnMut(u64, u64) + Send),
            ) -> Result<u64> {
                let _g = self.enter();
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    bail!("Transfer cancelled.");
                }
                if !self.first_copy_waited && filename.ends_with(".kfx") {
                    self.first_copy_waited = true;
                    let (lock, cv) = &*self.first_copy_gate;
                    let guard = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let _ =
                        cv.wait_timeout_while(guard, Duration::from_secs(10), |&mut done| !done);
                }
                on_progress(size, size);
                self.next_handle += 1;
                let h = self.next_handle;
                self.files.insert(h, (filename.to_owned(), size));
                Ok(h)
            }
            fn get_file_size(&mut self, handle: u64) -> Result<u64> {
                let _g = self.enter();
                Ok(self.files.get(&handle).map(|(_, sz)| *sz).unwrap_or(0))
            }
            fn close(&mut self) -> Result<()> {
                let _g = self.enter();
                Ok(())
            }
        }

        let root = temp_dir("engine-pipeline");
        let first_copy_gate = Arc::new((Mutex::new(false), Condvar::new()));
        let mock = SlowMockSession {
            in_use: Arc::new(AtomicBool::new(false)),
            next_handle: 10,
            files: HashMap::new(),
            first_copy_gate: Arc::clone(&first_copy_gate),
            first_copy_waited: false,
        };
        let device = KindleDevice::with_session(Box::new(mock), "Mock Kindle");
        let (engine, events) = Engine::start_with_device(&root, device).unwrap();
        assert!(matches!(events.recv_blocking().unwrap(), Event::Hello));

        let ids: Vec<String> = (0..3).map(|_| Uuid::new_v4().to_string()).collect();
        for (i, id) in ids.iter().enumerate() {
            engine
                .send(Request::Run {
                    job: ConvertJob {
                        id: id.clone(),
                        source: fixtures_dir().join("ordinary-book.epub"),
                        title: format!("Pipeline Book {}", i + 1),
                        author: "Tester".into(),
                        direction: "ltr".into(),
                        compress: true,
                        ..Default::default()
                    },
                    copy: true,
                    folder_layout: crate::settings::DeviceFolderLayout::Flat,
                })
                .unwrap();
        }
        // Immediately queue a ListDeviceBooks behind the batch; USB worker must serialize it
        // after all 3 copies complete.
        engine.send(Request::ListDeviceBooks).unwrap();

        let mut converted_at: HashMap<String, Instant> = HashMap::new();
        let mut finished_at: HashMap<String, Instant> = HashMap::new();
        let mut finished_order = Vec::new();
        let mut listed_books = Vec::new();
        let mut listed_done = false;

        while !(finished_order.len() == 3 && listed_done) {
            match events.recv_blocking().expect("engine channel closed") {
                Event::Converted { id, .. } => {
                    let now = Instant::now();
                    if id == ids[1] {
                        let (lock, cv) = &*first_copy_gate;
                        let mut released = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        *released = true;
                        cv.notify_all();
                    }
                    converted_at.insert(id, now);
                }
                Event::Finished { id, copied } => {
                    assert!(copied);
                    finished_at.insert(id.clone(), Instant::now());
                    finished_order.push(id);
                }
                Event::DeviceBooksBatch { books, done, .. } => {
                    listed_books.extend(books);
                    if done {
                        listed_done = true;
                    }
                }
                Event::Error { id, message, .. } => {
                    panic!("unexpected pipeline error (id={id:?}): {message}");
                }
                _ => {}
            }
        }

        // Strict FIFO copy completion order
        assert_eq!(finished_order, ids);
        // Pipelining proof: Book 2 finished converting while Book 1 was still copying over USB!
        assert!(
            converted_at[&ids[1]] < finished_at[&ids[0]],
            "expected Book 2 conversion to overlap Book 1 USB copy"
        );
        // transfer.json written for every book
        for id in &ids {
            assert!(root.join("books").join(id).join("transfer.json").is_file());
        }
        // Serialized ListDeviceBooks saw all 3 copied books
        assert_eq!(listed_books.len(), 3);

        // Background ExportBook works concurrently without blocking
        let export_dir = root.join("exported");
        engine
            .send(Request::ExportBook {
                id: ids[0].clone(),
                output: root.join("books").join(&ids[0]).join("book.kfx"),
                dest_dir: export_dir,
                title: "Pipeline Book 1".into(),
            })
            .unwrap();
        loop {
            match events.recv_blocking().expect("engine channel closed") {
                Event::ExportFinished { exported_path } => {
                    assert!(exported_path.is_file());
                    break;
                }
                Event::Error { message, .. } => panic!("ExportBook failed: {message}"),
                _ => {}
            }
        }

        drop(engine);
        while let Ok(ev) = events.recv_blocking() {
            if matches!(ev, Event::Closed) {
                break;
            }
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn engine_cancels_in_flight_and_queued_usb_copies_cleanly() {
        use device::DeviceSession;
        use std::time::{Duration, Instant};

        struct CancellableCopySession {
            next_handle: u64,
            sizes: HashMap<u64, u64>,
        }

        impl DeviceSession for CancellableCopySession {
            fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
                Ok(1)
            }
            fn find_file(&mut self, _folder: u64, _filename: &str) -> Result<Option<u64>> {
                Ok(None)
            }
            fn put_file(
                &mut self,
                folder: u64,
                filename: &str,
                source: &Path,
                size: u64,
                on_progress: &mut (dyn FnMut(u64, u64) + Send),
            ) -> Result<u64> {
                self.put_file_cancellable(folder, filename, source, size, None, on_progress)
            }
            fn put_file_cancellable(
                &mut self,
                _folder: u64,
                _filename: &str,
                _source: &Path,
                size: u64,
                cancel: Option<&AtomicBool>,
                on_progress: &mut (dyn FnMut(u64, u64) + Send),
            ) -> Result<u64> {
                on_progress(1, size.max(1));
                let start = Instant::now();
                while start.elapsed() < Duration::from_millis(250) {
                    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                        bail!("Transfer cancelled.");
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    bail!("Transfer cancelled.");
                }
                on_progress(size, size);
                self.next_handle += 1;
                let h = self.next_handle;
                self.sizes.insert(h, size);
                Ok(h)
            }
            fn get_file_size(&mut self, handle: u64) -> Result<u64> {
                Ok(self.sizes.get(&handle).copied().unwrap_or(0))
            }
            fn close(&mut self) -> Result<()> {
                Ok(())
            }
        }

        let root = temp_dir("engine-usb-cancel");
        let device = KindleDevice::with_session(
            Box::new(CancellableCopySession {
                next_handle: 10,
                sizes: HashMap::new(),
            }),
            "Mock Kindle",
        );
        let (engine, events) = Engine::start_with_device(&root, device).unwrap();
        assert!(matches!(events.recv_blocking().unwrap(), Event::Hello));

        let b1 = Uuid::new_v4().to_string();
        let b2 = Uuid::new_v4().to_string();
        let b3 = Uuid::new_v4().to_string();
        let b4 = Uuid::new_v4().to_string();
        for (idx, id) in [&b1, &b2, &b3].iter().enumerate() {
            engine
                .send(Request::Run {
                    job: ConvertJob {
                        id: (*id).clone(),
                        source: fixtures_dir().join("ordinary-book.epub"),
                        title: format!("Cancel Pipeline Book {}", idx + 1),
                        author: "Tester".into(),
                        direction: "ltr".into(),
                        compress: true,
                        ..Default::default()
                    },
                    copy: true,
                    folder_layout: crate::settings::DeviceFolderLayout::Flat,
                })
                .unwrap();
        }

        // Phase 1: Cancel B2 while B1 is actively copying; B1 & B3 must still finish cleanly
        // while B2 emits Event::Cancelled without touching the session or writing transfer.json.
        let mut cancel_b2_sent = false;
        let mut b1_finished = false;
        let mut b2_cancelled = false;
        let mut b3_finished = false;
        while !(b1_finished && b2_cancelled && b3_finished) {
            match events.recv_blocking().expect("engine channel closed") {
                Event::Progress {
                    id,
                    stage: Stage::Copying,
                    ..
                } if id == b1 && !cancel_b2_sent => {
                    cancel_b2_sent = true;
                    engine.send(Request::Cancel { id: b2.clone() }).unwrap();
                }
                Event::Finished { id, copied } if id == b1 => {
                    assert!(copied);
                    b1_finished = true;
                }
                Event::Cancelled { id } if id == b2 => b2_cancelled = true,
                Event::Finished { id, copied } if id == b3 => {
                    assert!(copied);
                    b3_finished = true;
                }
                Event::Error { id, message, .. } => {
                    panic!("unexpected error in phase 1 (id={id:?}): {message}");
                }
                _ => {}
            }
        }

        assert!(root.join("books").join(&b1).join("transfer.json").is_file());
        assert!(!root.join("books").join(&b2).join("transfer.json").exists());
        assert!(root.join("books").join(&b3).join("transfer.json").is_file());

        // Phase 2: Cancel B4 mid-flight while it is actively copying on the USB worker.
        engine
            .send(Request::Run {
                job: ConvertJob {
                    id: b4.clone(),
                    source: fixtures_dir().join("ordinary-book.epub"),
                    title: "Cancel Mid Copy Book".into(),
                    author: "Tester".into(),
                    direction: "ltr".into(),
                    compress: true,
                    ..Default::default()
                },
                copy: true,
                folder_layout: crate::settings::DeviceFolderLayout::Flat,
            })
            .unwrap();
        let mut cancel_b4_sent = false;
        loop {
            match events.recv_blocking().expect("engine channel closed") {
                Event::Progress {
                    id,
                    stage: Stage::Copying,
                    ..
                } if id == b4 && !cancel_b4_sent => {
                    cancel_b4_sent = true;
                    engine.send(Request::Cancel { id: b4.clone() }).unwrap();
                }
                Event::Cancelled { id } if id == b4 => break,
                Event::Error { id, message, .. } => {
                    panic!("unexpected error in phase 2 (id={id:?}): {message}");
                }
                _ => {}
            }
        }
        assert!(!root.join("books").join(&b4).join("transfer.json").exists());

        drop(engine);
        while let Ok(ev) = events.recv_blocking() {
            if matches!(ev, Event::Closed) {
                break;
            }
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn every_conversion_pipeline_emits_granular_monotonic_progress() {
        let root = std::env::temp_dir().join(format!("kt-progress-vis-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();

        let assert_monotonic = |label: &str, events: &[(String, String, f32)]| {
            assert!(
                events.len() >= 5,
                "{label}: expected rich progress updates, got {events:?}"
            );
            for w in events.windows(2) {
                assert!(
                    w[1].2 >= w[0].2,
                    "{label}: progress moved backward: {:?} -> {:?}",
                    w[0],
                    w[1]
                );
            }
            assert!(
                (events.last().unwrap().2 - 1.0).abs() < 1e-5,
                "{label}: expected final progress 1.0, got {:?}",
                events.last()
            );
        };

        // 1. Reflowable EPUB (with chapters, sidecars, streaming KFX)
        let mut epub_events = Vec::new();
        let epub_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: fixtures_dir().join("ordinary-book.epub"),
            title: "Progress EPUB".into(),
            author: "Tester".into(),
            direction: "ltr".into(),
            compress: true,
            ..Default::default()
        };
        let epub_res = convert(&epub_job, &root.join("epub-out"), |st, msg, frac| {
            epub_events.push((st.to_owned(), msg.to_owned(), frac));
        })
        .unwrap();
        assert_monotonic("epub", &epub_events);
        assert!(
            epub_events
                .iter()
                .any(|(_, m, _)| m.contains("Converting chapter"))
        );
        assert!(
            epub_events
                .iter()
                .any(|(_, m, _)| m.contains("Finalizing chapter"))
        );
        assert!(
            epub_events
                .iter()
                .any(|(_, m, _)| m.contains("Streaming KFX"))
        );

        // 2. KFX passthrough
        let mut kfx_events = Vec::new();
        let kfx_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: PathBuf::from(&epub_res.output),
            title: "Progress KFX".into(),
            author: "Tester".into(),
            direction: "ltr".into(),
            compress: true,
            ..Default::default()
        };
        convert(&kfx_job, &root.join("kfx-out"), |st, msg, frac| {
            kfx_events.push((st.to_owned(), msg.to_owned(), frac));
        })
        .unwrap();
        assert_monotonic("kfx", &kfx_events);
        assert!(
            kfx_events
                .iter()
                .any(|(_, m, _)| m.contains("Checking KFX structure"))
        );
        assert!(
            kfx_events
                .iter()
                .any(|(_, m, _)| m.contains("Staging KFX book"))
        );

        // 3. Markdown document -> staged EPUB -> KFX
        let md_path = root.join("sample.md");
        fs::write(
            &md_path,
            "# Chapter One\n\nSome prose with *emphasis* and details.\n\n# Chapter Two\n\nMore content here.\n",
        )
        .unwrap();
        let mut doc_events = Vec::new();
        let doc_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: md_path,
            title: "Progress MD".into(),
            author: "Tester".into(),
            direction: "ltr".into(),
            compress: true,
            ..Default::default()
        };
        convert(&doc_job, &root.join("doc-out"), |st, msg, frac| {
            doc_events.push((st.to_owned(), msg.to_owned(), frac));
        })
        .unwrap();
        assert_monotonic("markdown", &doc_events);
        assert!(
            doc_events
                .iter()
                .any(|(_, m, _)| m.contains("Parsing Markdown"))
        );
        assert!(doc_events.iter().any(|(_, m, _)| m.contains("Staging")));
        assert!(
            doc_events
                .iter()
                .any(|(_, m, _)| m.contains("Streaming KFX"))
        );

        // 4. Synthetic 2-page PDF: both Print Replica AND Reflowable PDF modes
        let pdf_path = root.join("sample.pdf");
        let build_two_page_pdf = || -> Vec<u8> {
            let mut buf = Vec::new();
            buf.extend_from_slice(b"%PDF-1.4\n");
            let mut offs = Vec::new();
            let push_obj = |b: &mut Vec<u8>, o: &mut Vec<usize>, body: &str| {
                o.push(b.len());
                b.extend_from_slice(body.as_bytes());
            };
            push_obj(
                &mut buf,
                &mut offs,
                "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
            );
            push_obj(
                &mut buf,
                &mut offs,
                "2 0 obj\n<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>\nendobj\n",
            );
            push_obj(
                &mut buf,
                &mut offs,
                "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 7 0 R >> >> /Contents 4 0 R >>\nendobj\n",
            );
            let s1 =
                "BT /F1 12 Tf 72 720 Td (Chapter One: First page of synthetic PDF text.) Tj ET";
            push_obj(
                &mut buf,
                &mut offs,
                &format!(
                    "4 0 obj\n<< /Length {} >>\nstream\n{s1}\nendstream\nendobj\n",
                    s1.len()
                ),
            );
            push_obj(
                &mut buf,
                &mut offs,
                "5 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 7 0 R >> >> /Contents 6 0 R >>\nendobj\n",
            );
            let s2 = "BT /F1 12 Tf 72 720 Td (Second page of synthetic PDF text for reflowable mode.) Tj ET";
            push_obj(
                &mut buf,
                &mut offs,
                &format!(
                    "6 0 obj\n<< /Length {} >>\nstream\n{s2}\nendstream\nendobj\n",
                    s2.len()
                ),
            );
            push_obj(
                &mut buf,
                &mut offs,
                "7 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
            );
            let xref_pos = buf.len();
            buf.extend_from_slice(
                format!("xref\n0 {}\n0000000000 65535 f \n", offs.len() + 1).as_bytes(),
            );
            for o in &offs {
                buf.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
            }
            buf.extend_from_slice(
                format!(
                    "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
                    offs.len() + 1
                )
                .as_bytes(),
            );
            buf
        };
        fs::write(&pdf_path, build_two_page_pdf()).unwrap();

        let mut pr_events = Vec::new();
        let pr_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: pdf_path.clone(),
            title: "Progress Print Replica".into(),
            author: "Tester".into(),
            direction: "ltr".into(),
            compress: true,
            pdf_comic: false,
            pdf_reflow: false,
            ..Default::default()
        };
        convert(&pr_job, &root.join("pr-out"), |st, msg, frac| {
            pr_events.push((st.to_owned(), msg.to_owned(), frac));
        })
        .unwrap();
        assert_monotonic("print_replica_pdf", &pr_events);
        assert!(
            pr_events
                .iter()
                .any(|(_, m, _)| m.contains("Rendering Print Replica"))
        );
        assert!(
            pr_events
                .iter()
                .any(|(_, m, _)| m.contains("Building Print Replica PDF"))
        );
        assert!(
            pr_events
                .iter()
                .any(|(_, m, _)| m.contains("Streaming Print Replica KFX"))
        );

        let mut rf_events = Vec::new();
        let rf_job = ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: pdf_path,
            title: "Progress Reflow PDF".into(),
            author: "Tester".into(),
            direction: "ltr".into(),
            compress: true,
            pdf_comic: false,
            pdf_reflow: true,
            ..Default::default()
        };
        convert(&rf_job, &root.join("rf-out"), |st, msg, frac| {
            rf_events.push((st.to_owned(), msg.to_owned(), frac));
        })
        .unwrap();
        assert_monotonic("reflow_pdf", &rf_events);
        assert!(
            rf_events
                .iter()
                .any(|(_, m, _)| m.contains("Extracting PDF text"))
        );
        assert!(
            rf_events
                .iter()
                .any(|(_, m, _)| m.contains("Reconstructing PDF"))
        );
        assert!(
            rf_events
                .iter()
                .any(|(_, m, _)| m.contains("Streaming KFX"))
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn webtoon_scroll_default_applies_only_to_tall_webtoon_strips() {
        use crate::engine::{ion::IonValue, kfx::KfxContainer};
        use image::{ImageFormat, Rgb, RgbImage};
        use std::io::Cursor;

        let root = temp_dir("webtoon-scroll-default-scope");
        let manga_dir = root.join("normal-manga");
        let webtoon_dir = root.join("tall-webtoon");
        fs::create_dir_all(&manga_dir).unwrap();
        fs::create_dir_all(&webtoon_dir).unwrap();

        let write_jpg = |path: &Path, w: u32, h: u32, rgb: [u8; 3]| {
            let img = RgbImage::from_pixel(w, h, Rgb(rgb));
            let mut buf = Vec::new();
            img.write_to(&mut Cursor::new(&mut buf), ImageFormat::Jpeg)
                .unwrap();
            fs::write(path, buf).unwrap();
        };
        write_jpg(&manga_dir.join("01.jpg"), 800, 1200, [240, 240, 240]);
        write_jpg(&manga_dir.join("02.jpg"), 800, 1200, [235, 235, 235]);
        write_jpg(&webtoon_dir.join("01.jpg"), 800, 2400, [240, 220, 200]);
        write_jpg(&webtoon_dir.join("02.jpg"), 800, 2400, [200, 220, 240]);

        let settings = crate::settings::Settings::default();
        assert!(settings.webtoon_scroll);
        assert!(settings.hdv_tiles);
        assert!(settings.auto_contrast);

        let has_scroll_feature = |kfx_path: &Path| -> bool {
            let c = KfxContainer::deserialize(&fs::read(kfx_path).unwrap()).unwrap();
            c.root_ion(585)
                .and_then(|v| v.field(590))
                .and_then(IonValue::as_list)
                .is_some_and(|list| {
                    list.iter().any(|entry| {
                        entry.field(492).and_then(IonValue::as_str)
                            == Some("yj_forced_continuous_scroll")
                    })
                })
        };

        let mut manga_book = crate::model::Book::new(manga_dir);
        manga_book.kind = "comic".into();
        manga_book.title = "Normal Manga".into();
        let manga_job = manga_book.to_convert_job_for_model(&settings, None);
        let manga_res = convert(&manga_job, &root.join("manga-out"), |_, _, _| {}).unwrap();
        assert!(
            !has_scroll_feature(Path::new(&manga_res.output)),
            "normal 2:3 comic must not be forced into vertical continuous scroll"
        );

        let mut webtoon_book = crate::model::Book::new(webtoon_dir);
        webtoon_book.kind = "comic".into();
        webtoon_book.title = "Tall Webtoon".into();
        webtoon_book.direction = "ltr".into();
        let webtoon_job = webtoon_book.to_convert_job_for_model(&settings, None);
        let webtoon_res = convert(&webtoon_job, &root.join("webtoon-out"), |_, _, _| {}).unwrap();
        assert!(
            has_scroll_feature(Path::new(&webtoon_res.output)),
            "tall vertical webtoon strip must automatically enable native vertical scroll"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn series_grouping_plugboard_orders_series_across_formats_and_respects_cache_and_m7() {
        use crate::engine::{
            books::inspect_source,
            ion::IonValue,
            kfx::KfxContainer,
            metadata::{SidecarMetadata, write_metadata_sidecar},
        };
        use crate::settings::SeriesTitleFormat;
        use std::io::Write as _;

        let root = temp_dir("series-grouping-e2e");

        let read_kfx_title_meta =
            |kfx_path: &Path| -> (Option<String>, Option<String>, Vec<String>) {
                let kfx = KfxContainer::deserialize(&fs::read(kfx_path).unwrap()).unwrap();
                assert_kfx_spec_invariants(&kfx);
                let meta = kfx.root_ion(490).expect("$490 metadata");
                let mut title = None;
                let mut title_pron = None;
                let mut keys = Vec::new();
                if let Some(cats) = meta.field(491).and_then(IonValue::as_list) {
                    for cat in cats {
                        if cat.field(495).and_then(IonValue::as_str)
                            == Some("kindle_title_metadata")
                            && let Some(entries) = cat.field(258).and_then(IonValue::as_list)
                        {
                            for entry in entries {
                                let k = entry.field(492).and_then(IonValue::as_str).unwrap_or("");
                                let v = entry.field(307).and_then(IonValue::as_str);
                                keys.push(k.to_owned());
                                if k == "title" {
                                    title = v.map(str::to_owned);
                                } else if k == "title_pronunciation" {
                                    title_pron = v.map(str::to_owned);
                                }
                            }
                        }
                    }
                }
                (title, title_pron, keys)
            };

        // 1. EPUB with embedded opf:file-as AND two EPUB 3 collections (`set` before `series`)
        let epub_path = root.join("way_of_kings.epub");
        {
            let f = fs::File::create(&epub_path).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let defl = zip::write::SimpleFileOptions::default();
            z.start_file("mimetype", stored).unwrap();
            z.write_all(b"application/epub+zip").unwrap();
            z.start_file("META-INF/container.xml", defl).unwrap();
            z.write_all(
                br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            )
            .unwrap();
            z.start_file("OEBPS/content.opf", defl).unwrap();
            z.write_all(
                br##"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf" version="3.0">
  <metadata>
    <dc:title opf:file-as="Way of Kings, The">The Way of Kings</dc:title>
    <dc:creator>Brandon Sanderson</dc:creator>
    <dc:language>en</dc:language>
    <meta property="belongs-to-collection" id="set1">Tor Fantasy Box</meta>
    <meta refines="#set1" property="collection-type">set</meta>
    <meta refines="#set1" property="group-position">99</meta>
    <meta property="belongs-to-collection" id="ser1">The Stormlight Archive</meta>
    <meta refines="#ser1" property="collection-type">series</meta>
    <meta refines="#ser1" property="group-position">01.0</meta>
  </metadata>
  <manifest>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine><itemref idref="ch1"/></spine>
</package>"##,
            )
            .unwrap();
            z.start_file("OEBPS/ch1.xhtml", defl).unwrap();
            z.write_all(
                br#"<?xml version="1.0" encoding="utf-8"?><html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Prelude</h1><p>Life before death, strength before weakness, journey before destination.</p></body></html>"#,
            )
            .unwrap();
            z.finish().unwrap();
        }

        let inspected = inspect_source(&epub_path, &root.join("inspect-epub")).unwrap();
        assert_eq!(inspected.title, "The Way of Kings");
        assert_eq!(inspected.series, "The Stormlight Archive");
        assert_eq!(inspected.series_index, "1");
        assert_eq!(inspected.sort_title, "Way of Kings, The");

        let job_id = Uuid::new_v4().to_string();
        let out_dir = root.join("epub-out");
        let make_job = |fmt: SeriesTitleFormat, custom_sort: Option<&str>| ConvertJob {
            id: job_id.clone(),
            source: epub_path.clone(),
            title: inspected.title.clone(),
            author: inspected.author.clone(),
            series: inspected.series.clone(),
            series_index: inspected.series_index.clone(),
            series_title_format: fmt,
            sort_title: custom_sort
                .map(str::to_owned)
                .unwrap_or_else(|| inspected.sort_title.clone()),
            ..Default::default()
        };

        // SortOnly (default): clean title + series-aware title_pronunciation (overrides embedded opf:file-as!)
        let r_sort = convert(
            &make_job(SeriesTitleFormat::SortOnly, None),
            &out_dir,
            |_, _, _| {},
        )
        .unwrap();
        assert!(!r_sort.cached);
        let (t, tp, keys) = read_kfx_title_meta(Path::new(&r_sort.output));
        assert_eq!(t.as_deref(), Some("The Way of Kings"));
        assert_eq!(
            tp.as_deref(),
            Some("Stormlight Archive, The 0001.00 - Way of Kings, The")
        );
        assert!(
            !keys
                .iter()
                .any(|k| k == "series_name" || k == "series_position")
        );

        // Changing series_title_format to PrefixSeries must invalidate cache and update title
        let r_pre = convert(
            &make_job(SeriesTitleFormat::PrefixSeries, None),
            &out_dir,
            |_, _, _| {},
        )
        .unwrap();
        assert!(
            !r_pre.cached,
            "changing series_title_format must invalidate KFX cache fingerprint"
        );
        let (t, tp, _) = read_kfx_title_meta(Path::new(&r_pre.output));
        assert_eq!(
            t.as_deref(),
            Some("The Stormlight Archive 01 - The Way of Kings")
        );
        assert_eq!(
            tp.as_deref(),
            Some("Stormlight Archive, The 0001.00 - Way of Kings, The")
        );
        assert_eq!(r_pre.title, "The Stormlight Archive 01 - The Way of Kings");

        // SuffixSeries
        let r_suf = convert(
            &make_job(SeriesTitleFormat::SuffixSeries, None),
            &out_dir,
            |_, _, _| {},
        )
        .unwrap();
        assert!(!r_suf.cached);
        let (t, tp, _) = read_kfx_title_meta(Path::new(&r_suf.output));
        assert_eq!(
            t.as_deref(),
            Some("The Way of Kings (The Stormlight Archive #1)")
        );
        assert_eq!(
            tp.as_deref(),
            Some("Stormlight Archive, The 0001.00 - Way of Kings, The")
        );

        // Off
        let r_off = convert(
            &make_job(SeriesTitleFormat::Off, None),
            &out_dir,
            |_, _, _| {},
        )
        .unwrap();
        assert!(!r_off.cached);
        let (t, tp, _) = read_kfx_title_meta(Path::new(&r_off.output));
        assert_eq!(t.as_deref(), Some("The Way of Kings"));
        assert_eq!(tp.as_deref(), Some("Way of Kings, The"));

        // Manual sort_title override is preserved
        let r_manual = convert(
            &make_job(SeriesTitleFormat::PrefixSeries, Some("Cosmere 001")),
            &out_dir,
            |_, _, _| {},
        )
        .unwrap();
        let (t, tp, _) = read_kfx_title_meta(Path::new(&r_manual.output));
        assert_eq!(
            t.as_deref(),
            Some("The Stormlight Archive 01 - The Way of Kings")
        );
        assert_eq!(tp.as_deref(), Some("Cosmere 001"));

        // 2. Verify multi-volume series ordering across #1, #2, #2.5, #10
        let md_path = root.join("chapter.md");
        fs::write(
            &md_path,
            "# Chapter 1\n\nStormlight shines across Roshar.\n",
        )
        .unwrap();
        let mut sort_entries: Vec<(String, &str)> = Vec::new();
        for (title, idx) in [
            ("Book Ten", "10"),
            ("Words of Radiance", "2"),
            ("Edgedancer", "2.5"),
            ("The Way of Kings", "1"),
        ] {
            let res = convert(
                &ConvertJob {
                    id: Uuid::new_v4().to_string(),
                    source: md_path.clone(),
                    title: title.into(),
                    author: "Brandon Sanderson".into(),
                    series: "The Stormlight Archive".into(),
                    series_index: idx.into(),
                    series_title_format: SeriesTitleFormat::SortOnly,
                    ..Default::default()
                },
                &root.join(format!("order-{idx}")),
                |_, _, _| {},
            )
            .unwrap();
            let (_, tp, _) = read_kfx_title_meta(Path::new(&res.output));
            sort_entries.push((tp.expect("title_pronunciation"), idx));
        }
        sort_entries.sort_by(|a, b| a.0.cmp(&b.0));
        let ordered_indices: Vec<&str> = sort_entries.iter().map(|(_, idx)| *idx).collect();
        assert_eq!(ordered_indices, vec!["1", "2", "2.5", "10"]);

        // 3. Comic CBZ: <Number> wins over <Volume> even when <Volume> appears first,
        //    sibling {stem}.ComicInfo.xml merges cleanly, and PrefixSeries avoids duplication
        let cbz_path = root.join("Akira Vol. 2.cbz");
        {
            let f = fs::File::create(&cbz_path).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default();
            let img = image::RgbImage::from_pixel(400, 600, image::Rgb([230, 230, 230]));
            let jpg = crate::engine::images::encode_opaque_jpeg_rgb(&img, 85).unwrap();
            z.start_file("001.jpg", opt).unwrap();
            z.write_all(&jpg).unwrap();
            z.start_file("ComicInfo.xml", opt).unwrap();
            z.write_all(
                br#"<?xml version="1.0"?><ComicInfo><Title>Akira Vol. 2</Title><Series>Akira</Series><Volume>1985</Volume><Number>02</Number><Manga>YesAndRightToLeft</Manga></ComicInfo>"#,
            )
            .unwrap();
            z.finish().unwrap();
        }
        let ci_inspected = inspect_source(&cbz_path, &root.join("inspect-cbz")).unwrap();
        assert_eq!(ci_inspected.series, "Akira");
        assert_eq!(
            ci_inspected.series_index, "2",
            "<Number> must beat <Volume> regardless of XML order"
        );

        // Write a sibling {stem}.ComicInfo.xml overriding series_index to 10 (even though embedded ComicInfo exists)
        fs::write(
            root.join("Akira Vol. 2.ComicInfo.xml"),
            r#"<?xml version="1.0"?><ComicInfo><Series>Akira</Series><Number>10</Number></ComicInfo>"#,
        )
        .unwrap();
        let ci_sibling = inspect_source(&cbz_path, &root.join("inspect-cbz-sib")).unwrap();
        assert_eq!(ci_sibling.series, "Akira");
        assert_eq!(ci_sibling.series_index, "10");
        assert_eq!(ci_sibling.direction, "rtl"); // preserved from embedded ComicInfo.xml!

        let comic_res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: cbz_path,
                title: "Akira Vol. 2".into(),
                author: "Katsuhiro Otomo".into(),
                series: "Akira".into(),
                series_index: "2".into(),
                series_title_format: SeriesTitleFormat::PrefixSeries,
                direction: "rtl".into(),
                ..Default::default()
            },
            &root.join("cbz-out"),
            |_, _, _| {},
        )
        .unwrap();
        let (ct, ctp, ckeys) = read_kfx_title_meta(Path::new(&comic_res.output));
        assert_eq!(ct.as_deref(), Some("Akira Vol. 2"));
        assert_eq!(ctp.as_deref(), Some("Akira 0002.00 - Akira Vol. 2"));
        assert!(
            !ckeys
                .iter()
                .any(|k| k == "series_name" || k == "series_position")
        );

        // 4. Standalone EPUB with sibling {stem}.opf sidecar written by write_metadata_sidecar
        let sidecar_epub = root.join("standalone_book.epub");
        fs::copy(&epub_path, &sidecar_epub).unwrap();
        write_metadata_sidecar(
            &sidecar_epub,
            false,
            &SidecarMetadata {
                title: "Oathbringer".into(),
                author: "Brandon Sanderson".into(),
                series: "The Stormlight Archive".into(),
                series_index: "3".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let reloaded = inspect_source(&sidecar_epub, &root.join("inspect-sidecar")).unwrap();
        assert_eq!(reloaded.title, "Oathbringer");
        assert_eq!(reloaded.series, "The Stormlight Archive");
        assert_eq!(reloaded.series_index, "3");

        let _ = fs::remove_dir_all(root);
    }
}
