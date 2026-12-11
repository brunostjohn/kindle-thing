//! Engine request commands and error scope classification.

use crate::{
    book_preview, books::ConvertJob, clippings, comics_online, device, kfx, metadata, pdoc_upgrade,
    preview, splitter, vocab, zlibrary,
};
use kt_core::settings::DeviceFolderLayout;
use std::path::PathBuf;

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
        folder_layout: DeviceFolderLayout,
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
        books: Vec<device::RemoteBookEntry>,
        target_paths: Option<Vec<String>>,
        local_hints: Vec<pdoc_upgrade::PdocLocalHint>,
        supports_system_thumbnails: Option<bool>,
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

impl Request {
    pub(crate) fn log_meta(&self) -> (&'static str, Option<String>, ErrorScope) {
        match self {
            Self::Connect => ("connect", None, ErrorScope::Device),
            Self::Disconnect => ("disconnect", None, ErrorScope::Device),
            Self::UsbChanged => ("usb_changed", None, ErrorScope::Device),
            #[cfg(feature = "fake-ui")]
            Self::FakeSetPlugged(_) => ("fake_set_plugged", None, ErrorScope::Device),
            Self::Inspect { id, .. } => ("inspect", Some(id.clone()), ErrorScope::Book),
            Self::LookupMetadata { id, .. } => {
                ("lookup_metadata", Some(id.clone()), ErrorScope::Metadata)
            }
            Self::FetchOpenLibraryCover { id, .. } => {
                ("fetch_cover", Some(id.clone()), ErrorScope::Cover)
            }
            Self::Run { job, .. } => ("run", Some(job.id.clone()), ErrorScope::Book),
            Self::Cancel { id } => ("cancel", Some(id.clone()), ErrorScope::Book),
            Self::SearchMetadata { id, .. } => {
                ("search_metadata", Some(id.clone()), ErrorScope::Metadata)
            }
            Self::FetchCoverCandidates { id, .. } => (
                "fetch_cover_candidates",
                Some(id.clone()),
                ErrorScope::Cover,
            ),
            Self::ApplyCoverUrl { id, .. } => {
                ("apply_cover_url", Some(id.clone()), ErrorScope::Cover)
            }
            Self::ApplyCoverBytes { id, .. } => {
                ("apply_cover_bytes", Some(id.clone()), ErrorScope::Cover)
            }
            Self::SetComicPageAsCover { id, .. } => (
                "set_comic_page_as_cover",
                Some(id.clone()),
                ErrorScope::Cover,
            ),
            Self::WriteMetadataSidecar { id, .. } => (
                "write_metadata_sidecar",
                Some(id.clone()),
                ErrorScope::Sidecar,
            ),
            Self::SplitComicVolume { id, .. } => {
                ("split_comic_volume", Some(id.clone()), ErrorScope::Split)
            }
            Self::InspectBookToc { id, .. } => {
                ("inspect_book_toc", Some(id.clone()), ErrorScope::Toc)
            }
            Self::LoadClippingsAndVocab => {
                ("load_clippings_and_vocab", None, ErrorScope::ReaderNotes)
            }
            Self::ExportVocab { .. } => ("export_vocab", None, ErrorScope::ReaderNotes),
            Self::ExportClippingsData { .. } => {
                ("export_clippings_data", None, ErrorScope::ReaderNotes)
            }
            Self::BackupDeviceSdrs => ("backup_device_sdrs", None, ErrorScope::Sdr),
            Self::RestoreDeviceSdrs { .. } => ("restore_device_sdrs", None, ErrorScope::Sdr),
            Self::ListSdrBackups => ("list_sdr_backups", None, ErrorScope::Sdr),
            Self::ExportBook { id, .. } => ("export", Some(id.clone()), ErrorScope::Book),
            Self::ImportWebArticle { .. } => ("import_web_article", None, ErrorScope::UrlImport),
            Self::MergeBooks { .. } => ("merge_books", None, ErrorScope::Merge),
            Self::PreviewComicPage { .. } => ("preview_comic_page", None, ErrorScope::General),
            Self::PreviewBookPage { .. } => ("preview_book_page", None, ErrorScope::General),
            Self::ListDeviceBooks => ("list_device_books", None, ErrorScope::Device),
            Self::DeleteDeviceBook { .. } => ("delete_device_book", None, ErrorScope::Device),
            Self::DeleteDeviceBooks { .. } => ("delete_device_books", None, ErrorScope::Device),
            Self::CleanUpFinishedDeviceBooks { .. } => {
                ("clean_up_finished_device_books", None, ErrorScope::Device)
            }
            Self::UpdateDeviceBooksMetadata { .. } => {
                ("update_device_books_metadata", None, ErrorScope::Device)
            }
            Self::UpdateDeviceBooksMetadataBatch { .. } => (
                "update_device_books_metadata_batch",
                None,
                ErrorScope::Device,
            ),
            Self::PreparePdocToEbokUpgrade { .. } => {
                ("prepare_pdoc_to_ebok_upgrade", None, ErrorScope::Metadata)
            }
            Self::SwapDeviceBookCover { .. } => ("swap_device_book_cover", None, ErrorScope::Cover),
            Self::PullDeviceBooksForReprocess { .. } => {
                ("pull_device_books_for_reprocess", None, ErrorScope::Device)
            }
            Self::InstallDeviceFonts { .. } => ("install_device_fonts", None, ErrorScope::Device),
            Self::ExtractDeviceClippings { .. } => {
                ("extract_device_clippings", None, ErrorScope::Device)
            }
            Self::ScanCalibreLibrary { .. } => ("scan_calibre_library", None, ErrorScope::Calibre),
            Self::ZlibConfigure { .. }
            | Self::ZlibLogin { .. }
            | Self::ZlibLoginSessionKeys { .. }
            | Self::ZlibRefreshProfile
            | Self::ZlibLogout
            | Self::ZlibProbeDomains { .. }
            | Self::OnlineSearch { .. }
            | Self::LoadComicSeriesDetails { .. }
            | Self::LoadBookSeriesDetails { .. }
            | Self::DownloadBook { .. }
            | Self::DownloadBookSeries { .. }
            | Self::DownloadComicVolume { .. }
            | Self::DownloadComicSeries { .. }
            | Self::CancelOnlineDownload { .. }
            | Self::CancelAllOnlineDownloads
            | Self::RetryOnlineDownload { .. }
            | Self::ClearFinishedOnlineDownloads => ("online", None, ErrorScope::General),
            Self::Shutdown => unreachable!(),
        }
    }
}
