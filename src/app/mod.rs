mod actions;
mod book_edit_ops;
mod book_preview_ops;
mod book_preview_window;
mod book_window;
mod book_window_ops;
mod bulk_ops;
mod caches;
mod calibre_ops;
mod components;
mod convert_ops;
mod cover_cache;
mod cover_ops;
mod device_meta_ops;
mod device_notes_ops;
mod device_ops;
mod device_pdoc_ops;
mod events;
mod import_ops;
mod init;
mod init_inputs;
mod keyboard_nav;
mod keyboard_ops;
mod lifecycle;
mod metadata_ops;
mod online_ops;
mod online_search_view;
mod palette_clipboard_ops;
mod persist;
mod preset_ops;
mod preset_window;
mod preview_ops;
mod preview_window;
mod search_filter;
mod search_index;
mod selection_ops;
mod settings_ops;
mod state;
#[cfg(test)]
mod tests;
mod ui;

pub(crate) use kt_ui_kit::{command_palette, metadata_modal, reader_notes_view, window_vlist};

use crate::{
    appearance,
    engine::{
        Engine, Request,
        calibre::CalibreBookEntry,
        comics_online::{ComicSeriesResult, ComicVolume},
        downloads::DownloadedBookPrefill,
        zlibrary::{ZlibBook, ZlibDomainProbe, ZlibSession},
    },
    model::{Book, BookOverrides, Status},
    settings::{
        ColorProfile, ComicAiModel, ComicPanelMode, ComicSharpen, ComicUpscale, DeviceFolderLayout,
        InkWeight, KindleModel, MAX_COMIC_GAMMA_PCT, MAX_PARALLEL_DOWNLOADS,
        MAX_WORDWISE_DIFFICULTY, MIN_COMIC_GAMMA_PCT, MIN_PARALLEL_DOWNLOADS,
        MIN_WORDWISE_DIFFICULTY, PdfMode, PreviewSoftProof, SavedTypographyPreset,
        SeriesTitleFormat, Settings, SmartCompressionProfile, SpreadMode,
    },
    updater::{self, UpdateEvent, UpdateState},
};
#[cfg(not(feature = "fake-ui"))]
use crate::{model::restore_books, platform::InstanceIpcGuard};
use book_preview_window::{BookPreviewInit, BookPreviewWindow};
use book_window::{BookDetailsSnapshot, BookDetailsWindow, BookMetadataEdit};
use command_palette::{CommandPaletteState, PaletteAction, build_palette_items};
use components::{CachedSettingsHeaderView, CachedTitleBarView, SettingsKindleModelItem};
use cover_cache::CoverThumbCache;
use gpui_kit::{
    component::{
        IndexPath, TitleBar,
        input::{InputEvent, InputState},
        select::{SearchableVec, SelectEvent, SelectState},
    },
    *,
};
use metadata_modal::{
    AutoGroupModalState, BulkMetadataModalState, DeviceMetadataModalState, MetadataMatchModalState,
    MetadataModalTab, PdocUpgradeModalState, apply_bulk_metadata_to_books, apply_candidate_to_book,
};
use online_search_view::{OnlineDetailView, OnlineSearchState, OnlineSearchTab};
use persist::PersistWorker;
use preset_window::PresetEditorWindow;
use preview_window::{ComicPreviewInit, ComicPreviewWindow};
#[allow(unused_imports)]
use reader_notes_view::ReaderNotesTab;
use reader_notes_view::{ReaderNotesState, VocabFilter};
use search_filter::{
    book_is_pdf, book_matches_tokens, book_source_ext, device_entry_key, is_cover_image_path,
    preset_matches_tokens, resolved_source_extension, sanitize_file_base_name, search_tokens,
};
#[cfg(test)]
use search_index::matches_remote_device_books;
use search_index::{DeviceBookMatch, LocalLibraryIndex, RemoteDeviceIndex};
#[cfg(feature = "fake-ui")]
use state::FakeSandboxGuard;
use state::{
    BookTocCacheEntry, DeviceAction, DeviceBooksStats, DeviceProgressFilter, EngineState,
    MAX_IN_FLIGHT_INSPECTS, MAX_REMOTE_COVER_CACHE, SELECTION_BAR_ENTER_MS, SELECTION_BAR_EXIT_MS,
    SELECTION_BAR_EXIT_UNMOUNT_MS, SelectionBarAnimState, SelectionBarSnapshot, VirtualListCache,
    coalesce_engine_events, is_device_book_reprocessable,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};
use window_vlist::{StickyScrollHandle, sticky_virtual_page};

pub struct KindleThing {
    main_window: AnyWindowHandle,
    books: Vec<Book>,
    settings: Settings,
    completed_view: bool,
    device_view: bool,
    calibre_view: bool,
    settings_view: bool,
    reader_notes_view: bool,
    online_search_view: bool,
    root: PathBuf,
    #[cfg(feature = "fake-ui")]
    fake_sample_seq: usize,
    #[cfg(feature = "fake-ui")]
    show_fps: bool,
    engine: Option<Engine>,
    engine_state: EngineState,
    device_detected: bool,
    connected: bool,
    device_ejected: bool,
    device_action: Option<DeviceAction>,
    device_name: String,
    device_serial: Option<String>,
    active_profile_name: Option<String>,
    detected_kindle_model: Option<KindleModel>,
    device_supports_system_thumbnails: Option<bool>,
    device_free_bytes: Option<u64>,
    device_total_bytes: Option<u64>,
    device_books: Vec<crate::engine::device::RemoteBookEntry>,
    device_stats: DeviceBooksStats,
    device_index: RemoteDeviceIndex,
    local_library_index: LocalLibraryIndex,
    book_on_kindle: Vec<Option<DeviceBookMatch>>,
    book_is_duplicate: Vec<bool>,
    calibre_on_kindle: Vec<Option<DeviceBookMatch>>,
    calibre_on_kindle_dirty: bool,
    device_progress_filter: DeviceProgressFilter,
    device_loading: bool,
    device_search_input: Entity<InputState>,
    remote_cover_images: HashMap<u64, Arc<RenderImage>>,
    remote_cover_gen: u64,
    calibre_root: Option<PathBuf>,
    calibre_books: Vec<CalibreBookEntry>,
    calibre_total_candidates: usize,
    calibre_loading: bool,
    calibre_scan_gen: u64,
    pending_calibre_scan: Option<PathBuf>,
    calibre_search_input: Entity<InputState>,
    calibre_unqueued_count: usize,
    queue_search_input: Entity<InputState>,
    completed_search_input: Entity<InputState>,
    preset_search_input: Entity<InputState>,
    kindle_model_select: Entity<SelectState<SearchableVec<SettingsKindleModelItem>>>,
    queue_scroll: StickyScrollHandle,
    completed_scroll: StickyScrollHandle,
    device_scroll: StickyScrollHandle,
    calibre_scroll: StickyScrollHandle,
    presets_scroll: StickyScrollHandle,
    queue_cache: VirtualListCache,
    completed_cache: VirtualListCache,
    device_cache: VirtualListCache,
    calibre_cache: VirtualListCache,
    presets_cache: VirtualListCache,
    queued_sources: HashSet<PathBuf>,
    queued_count: usize,
    completed_count: usize,
    eligible_for_batch: bool,
    needs_conversion: bool,
    mergeable_comics: usize,
    mergeable_docs: usize,
    selected_queue_ids: HashSet<String>,
    selected_completed_ids: HashSet<String>,
    selected_calibre_dirs: HashSet<PathBuf>,
    selected_device_paths: HashSet<String>,
    selection_anchor: Option<usize>,
    focused_row_index: Option<usize>,
    command_palette: CommandPaletteState,
    metadata_modal: Option<MetadataMatchModalState>,
    metadata_modal_subs: Vec<Subscription>,
    meta_search_gen: u64,
    cover_search_gen: u64,
    bulk_modal: Option<BulkMetadataModalState>,
    bulk_modal_subs: Vec<Subscription>,
    device_meta_modal: Option<DeviceMetadataModalState>,
    device_meta_modal_subs: Vec<Subscription>,
    auto_group_modal: Option<AutoGroupModalState>,
    pdoc_upgrade_modal: Option<PdocUpgradeModalState>,
    pdoc_upgrade_modal_subs: Vec<Subscription>,
    pdoc_upgrade_scanning: bool,
    pdoc_upgrade_req_gen: u64,
    reader_notes: ReaderNotesState,
    online_search: OnlineSearchState,
    zlib_session: ZlibSession,
    zlib_auth_busy: bool,
    zlib_auth_error: Option<String>,
    zlib_show_cookie_login: bool,
    zlib_probing_domains: bool,
    zlib_domain_probes: Vec<ZlibDomainProbe>,
    zlib_domain_input: Entity<InputState>,
    zlib_email_input: Entity<InputState>,
    zlib_password_input: Entity<InputState>,
    zlib_userid_input: Entity<InputState>,
    zlib_userkey_input: Entity<InputState>,
    pending_download_prefills: HashMap<PathBuf, DownloadedBookPrefill>,
    pending_lookup_counts: HashMap<String, u8>,
    persist_worker: PersistWorker,
    persist_dirty: bool,
    persist_gen: u64,
    sdr_backups: Vec<crate::engine::sdr_backup::SdrBackupSummary>,
    sdr_busy: bool,
    book_toc_cache: HashMap<String, BookTocCacheEntry>,
    book_toc_loading: HashSet<String>,
    pending_live_preview_book_id: Option<String>,
    cover_cache: CoverThumbCache,
    pending_inspects: VecDeque<(String, PathBuf)>,
    in_flight_inspects: HashSet<String>,
    title_bar_view: Entity<CachedTitleBarView>,
    settings_header_view: Entity<CachedSettingsHeaderView>,
    selection_bar_anim: SelectionBarAnimState,
    notice: Option<String>,
    active: Option<String>,
    active_progress: f32,
    last_progress_notify: Option<std::time::Instant>,
    cancelling_id: Option<String>,
    splitting_id: Option<String>,
    pending: VecDeque<String>,
    batch_total: usize,
    batch_completed: usize,
    running: bool,
    copy_mode: bool,
    url_input: Entity<InputState>,
    url_bar_open: bool,
    url_importing: bool,
    book_window: Option<(AnyWindowHandle, Entity<BookDetailsWindow>)>,
    book_window_id: Option<String>,
    book_window_opening: bool,
    preset_window: Option<(AnyWindowHandle, Entity<PresetEditorWindow>)>,
    preset_window_opening: bool,
    preview_window: Option<(AnyWindowHandle, Entity<ComicPreviewWindow>)>,
    preview_window_opening: bool,
    book_preview_window: Option<(AnyWindowHandle, Entity<BookPreviewWindow>)>,
    book_preview_window_opening: bool,
    focus: FocusHandle,
    update_state: UpdateState,
    update_cancel: Option<gpui_updater_core::CancelToken>,
    update_restart_path: Option<PathBuf>,
    update_generation: u64,
    agent_skill_status: kt_core::agent_skill::AgentSkillStatus,
    cli_install_status: kt_core::agent_skill::CliInstallStatus,
    agent_cli_feedback: Option<String>,
    #[cfg(not(feature = "fake-ui"))]
    _instance_lock: Option<std::fs::File>,
    #[cfg(not(feature = "fake-ui"))]
    _ipc_guard: Option<InstanceIpcGuard>,
    #[cfg(feature = "fake-ui")]
    _fake_sandbox: FakeSandboxGuard,
    _subscriptions: Vec<Subscription>,
}
