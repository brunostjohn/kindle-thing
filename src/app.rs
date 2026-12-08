mod actions;
mod book_preview_window;
mod book_window;
mod command_palette;
mod components;
mod cover_cache;
mod events;
mod metadata_modal;
mod online_search_view;
mod preset_window;
mod preview_window;
mod reader_notes_view;
mod ui;
mod window_vlist;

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
        ComicPanelMode, ComicSharpen, DeviceFolderLayout, KindleModel, MAX_COMIC_GAMMA_PCT,
        MAX_PARALLEL_DOWNLOADS, MAX_WORDWISE_DIFFICULTY, MIN_COMIC_GAMMA_PCT,
        MIN_PARALLEL_DOWNLOADS, MIN_WORDWISE_DIFFICULTY, PdfMode, SavedTypographyPreset,
        SeriesTitleFormat, Settings, SpreadMode,
    },
    updater::{self, UpdateEvent, UpdateState},
};
#[cfg(not(feature = "fake-ui"))]
use crate::{model::restore_books, platform::InstanceIpcGuard};
use book_preview_window::{BookPreviewInit, BookPreviewWindow};
use book_window::{BookDetailsSnapshot, BookDetailsWindow, BookMetadataEdit};
use command_palette::{
    CommandPaletteState, PaletteAction, PaletteItem, build_palette_items, filter_palette_items,
};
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
use preset_window::PresetEditorWindow;
use preview_window::{ComicPreviewInit, ComicPreviewWindow};
#[allow(unused_imports)]
use reader_notes_view::ReaderNotesTab;
use reader_notes_view::{ReaderNotesState, VocabFilter};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};
use window_vlist::{StickyScrollHandle, sticky_virtual_page};

const MAX_IN_FLIGHT_INSPECTS: usize = 4;
const MAX_REMOTE_COVER_CACHE: usize = 256;

type BookTocCacheEntry = (
    Vec<crate::engine::typography::TocEntry>,
    Option<crate::engine::typography::LiveBookExcerpt>,
);

struct VirtualListCache {
    indices: Rc<Vec<usize>>,
    /// Per-row height class: `0` = standard row, `1` = tall/active row.
    item_kinds: Rc<Vec<u8>>,
    dirty: bool,
}

impl VirtualListCache {
    fn new() -> Self {
        Self {
            indices: Rc::new(Vec::new()),
            item_kinds: Rc::new(Vec::new()),
            dirty: true,
        }
    }

    fn invalidate(&mut self) {
        self.dirty = true;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EngineState {
    Starting,
    Ready,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeviceAction {
    Connecting,
    Ejecting,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum DeviceProgressFilter {
    #[default]
    All,
    Reading,
    Finished,
}

impl DeviceProgressFilter {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Reading => "Reading",
            Self::Finished => "Finished",
        }
    }
}

#[cfg(feature = "fake-ui")]
struct FakeSandboxGuard(PathBuf);

#[cfg(feature = "fake-ui")]
impl Drop for FakeSandboxGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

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
    device_free_bytes: Option<u64>,
    device_total_bytes: Option<u64>,
    device_books: Vec<crate::engine::device::RemoteBookEntry>,
    device_index: RemoteDeviceIndex,
    local_library_index: LocalLibraryIndex,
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
    #[cfg(not(feature = "fake-ui"))]
    _instance_lock: Option<std::fs::File>,
    #[cfg(not(feature = "fake-ui"))]
    _ipc_guard: Option<InstanceIpcGuard>,
    #[cfg(feature = "fake-ui")]
    _fake_sandbox: FakeSandboxGuard,
    _subscriptions: Vec<Subscription>,
}

pub(super) const SELECTION_BAR_ENTER_MS: u64 = 180;
pub(super) const SELECTION_BAR_EXIT_MS: u64 = 150;
pub(super) const SELECTION_BAR_EXIT_UNMOUNT_MS: u64 = 165;

#[derive(Clone, Debug)]
pub(super) enum SelectionBarSnapshot {
    Queue {
        count: usize,
        ids: Vec<String>,
        eligible_copy: bool,
        needs_convert: bool,
        editable_count: usize,
        editable_books: usize,
        can_merge: bool,
        failed_count: usize,
        removable_count: usize,
    },
    Completed {
        count: usize,
    },
    Device {
        count: usize,
        reprocessable_count: usize,
        pdoc_count: usize,
    },
    Calibre {
        count: usize,
    },
}

#[derive(Default)]
pub(super) struct SelectionBarAnimState {
    pub(super) bar_id: Option<&'static str>,
    pub(super) open: bool,
    pub(super) closing: bool,
    pub(super) anim_gen: u64,
    pub(super) snapshot: Option<SelectionBarSnapshot>,
}

pub(super) fn is_device_book_reprocessable(entry: &crate::engine::device::RemoteBookEntry) -> bool {
    !entry.is_drm_protected
        && (entry.is_comic
            || matches!(
                entry.format.to_ascii_uppercase().as_str(),
                "EPUB" | "PDF" | "AZW3" | "MOBI" | "AZW" | "PRC" | "TXT"
            ))
}

struct PersistMailbox {
    queue: Option<Vec<Book>>,
    settings: Option<Settings>,
    in_flight: bool,
    shutdown: bool,
}

/// Coalescing background persistence worker so `queue.json` & `settings.json` serialization
/// and `sync_all()` never stall the 120Hz GPUI main thread, while still guaranteeing a
/// synchronous `flush()` before window close / Drop.
struct PersistWorker {
    state: Arc<(
        std::sync::Mutex<PersistMailbox>,
        std::sync::Condvar,
        std::sync::Condvar,
    )>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl PersistWorker {
    fn new(root: PathBuf) -> Self {
        let state = Arc::new((
            std::sync::Mutex::new(PersistMailbox {
                queue: None,
                settings: None,
                in_flight: false,
                shutdown: false,
            }),
            std::sync::Condvar::new(),
            std::sync::Condvar::new(),
        ));
        let worker_state = Arc::clone(&state);
        let thread = std::thread::Builder::new()
            .name("kindle-thing-persist".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                use std::io::Write as _;
                let (lock, wake_cv, idle_cv) = &*worker_state;
                loop {
                    let (books_opt, settings_opt) = {
                        let mut mb = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        while mb.queue.is_none() && mb.settings.is_none() && !mb.shutdown {
                            mb = wake_cv
                                .wait(mb)
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                        if mb.queue.is_none() && mb.settings.is_none() && mb.shutdown {
                            break;
                        }
                        mb.in_flight = true;
                        (mb.queue.take(), mb.settings.take())
                    };

                    if let Some(settings) = settings_opt {
                        let _ = settings.save(&root);
                    }
                    if let Some(books) = books_opt {
                        let _ = (|| -> anyhow::Result<()> {
                            std::fs::create_dir_all(&root)?;
                            let temporary = root.join(format!(
                                "queue.{}.tmp",
                                &uuid::Uuid::new_v4().simple().to_string()[..8]
                            ));
                            let payload = serde_json::to_vec_pretty(&books)?;
                            let write_res = (|| -> std::io::Result<()> {
                                let mut file = std::fs::File::create(&temporary)?;
                                file.write_all(&payload)?;
                                file.sync_all()?;
                                Ok(())
                            })();
                            if let Err(err) = write_res {
                                let _ = std::fs::remove_file(&temporary);
                                return Err(err.into());
                            }
                            if let Err(err) =
                                crate::platform::replace_file(&temporary, &root.join("queue.json"))
                            {
                                let _ = std::fs::remove_file(&temporary);
                                return Err(err.into());
                            }
                            Ok(())
                        })();
                    }

                    let mut mb = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    mb.in_flight = false;
                    if mb.queue.is_none() && mb.settings.is_none() {
                        idle_cv.notify_all();
                    }
                }
            })
            .ok();
        Self { state, thread }
    }

    fn schedule_queue(&self, books: Vec<Book>) {
        let (lock, wake_cv, _) = &*self.state;
        let mut mb = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        mb.queue = Some(books);
        wake_cv.notify_one();
    }

    fn schedule_settings(&self, settings: Settings) {
        let (lock, wake_cv, _) = &*self.state;
        let mut mb = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        mb.settings = Some(settings);
        wake_cv.notify_one();
    }

    fn flush(&self) {
        if self.thread.is_none() {
            return;
        }
        let (lock, _, idle_cv) = &*self.state;
        let mut mb = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while mb.queue.is_some() || mb.settings.is_some() || mb.in_flight {
            mb = idle_cv
                .wait(mb)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

impl Drop for PersistWorker {
    fn drop(&mut self) {
        {
            let (lock, wake_cv, _) = &*self.state;
            let mut mb = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mb.shutdown = true;
            wake_cv.notify_one();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn coalesce_engine_events(events: Vec<crate::engine::Event>) -> Vec<crate::engine::Event> {
    use crate::engine::Event;
    if events.len() <= 1 {
        return events;
    }
    let last_dl_idx = events
        .iter()
        .rposition(|e| matches!(e, Event::DownloadQueueUpdated { .. }));
    let mut last_search_idx: HashMap<u64, usize> = HashMap::new();
    for (i, ev) in events.iter().enumerate() {
        if let Event::OnlineSearchReady { results } = ev {
            last_search_idx.insert(results.search_id, i);
        }
    }
    // For Progress events, drop an earlier Progress for `id` if a later Progress for `id`
    // appears before any non-Progress event for that `id`.
    let mut keep = vec![true; events.len()];
    let mut last_progress_by_id: HashMap<&str, usize> = HashMap::new();
    for (i, ev) in events.iter().enumerate() {
        match ev {
            Event::Progress { id, .. } => {
                if let Some(prev_i) = last_progress_by_id.insert(id.as_str(), i) {
                    keep[prev_i] = false;
                }
            }
            Event::Converted { id, .. }
            | Event::Finished { id, .. }
            | Event::Cancelled { id }
            | Event::Inspected { id, .. } => {
                last_progress_by_id.remove(id.as_str());
            }
            Event::Error { id: Some(id), .. } => {
                last_progress_by_id.remove(id.as_str());
            }
            _ => {}
        }
    }
    let mut out = Vec::with_capacity(events.len());
    for (i, ev) in events.into_iter().enumerate() {
        if !keep[i] {
            continue;
        }
        if matches!(ev, Event::DownloadQueueUpdated { .. }) && Some(i) != last_dl_idx {
            continue;
        }
        if let Event::OnlineSearchReady { ref results } = ev
            && last_search_idx.get(&results.search_id).copied() != Some(i)
        {
            continue;
        }
        out.push(ev);
    }
    out
}

impl KindleThing {
    pub fn new(
        root: PathBuf,
        imports: Vec<PathBuf>,
        incoming: async_channel::Receiver<Vec<PathBuf>>,
        #[cfg(not(feature = "fake-ui"))] instance_lock: std::fs::File,
        #[cfg(not(feature = "fake-ui"))] ipc_guard: Option<InstanceIpcGuard>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(feature = "fake-ui")]
        let (books, notice) = (crate::engine::fake::seed_sample_books(&root), None);
        #[cfg(not(feature = "fake-ui"))]
        let (books, notice) = match restore_books(&root.join("queue.json")) {
            Ok(books) => (books, None),
            Err(error) => {
                let backup = root.join(format!("queue-unreadable-{}.json", uuid::Uuid::new_v4()));
                let notice = match std::fs::copy(root.join("queue.json"), &backup) {
                    Ok(_) => format!(
                        "Couldn't read the saved queue: {error}. A backup was saved as {}.",
                        backup.display()
                    ),
                    Err(copy_err) => format!(
                        "Couldn't read the saved queue ({error}) or back it up ({copy_err}). Starting with an empty queue."
                    ),
                };
                (Vec::new(), Some(notice))
            }
        };
        let (settings, settings_notice) = match Settings::load(&root) {
            Ok(value) => (value, None),
            Err(error) => (
                Settings::default(),
                Some(format!("Couldn't read saved settings: {error}")),
            ),
        };
        appearance::setup_menus(cx);
        appearance::apply_system(window, cx);
        let url_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://example.com/article"));
        let queue_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search queue by title, author, series, or preset…")
        });
        let completed_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search completed books…"));
        let device_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search books on Kindle…"));
        let calibre_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search title, author, series, or tag…")
        });
        let preset_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search presets…"));
        let title_bar_parent = cx.entity().downgrade();
        let title_bar_view = cx.new(|_| CachedTitleBarView::new(title_bar_parent.clone()));
        let settings_header_view = cx.new(|_| CachedSettingsHeaderView::new(title_bar_parent));
        let mut subscriptions = Vec::new();
        subscriptions.push(
            cx.subscribe_in(&url_input, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_web_article_url(window, cx);
                }
            }),
        );
        subscriptions.push(cx.subscribe_in(
            &queue_search_input,
            window,
            |this, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.focused_row_index = None;
                    this.selection_anchor = None;
                    this.queue_cache.invalidate();
                    this.queue_scroll.scroll_to_list_top();
                    cx.notify();
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &completed_search_input,
            window,
            |this, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.focused_row_index = None;
                    this.selection_anchor = None;
                    this.completed_cache.invalidate();
                    this.completed_scroll.scroll_to_list_top();
                    cx.notify();
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &device_search_input,
            window,
            |this, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.focused_row_index = None;
                    this.selection_anchor = None;
                    this.device_cache.invalidate();
                    this.device_scroll.scroll_to_list_top();
                    cx.notify();
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &calibre_search_input,
            window,
            |this, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.focused_row_index = None;
                    this.selection_anchor = None;
                    this.calibre_cache.invalidate();
                    this.calibre_scroll.scroll_to_list_top();
                    cx.notify();
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &preset_search_input,
            window,
            |this, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.presets_cache.invalidate();
                    this.presets_scroll.scroll_to_list_top();
                    cx.notify();
                }
            },
        ));
        let command_palette = CommandPaletteState::new(window, cx);
        subscriptions.push(cx.subscribe_in(
            &command_palette.search_input,
            window,
            |this, _, event, window, cx| match event {
                InputEvent::Change => {
                    this.command_palette.selected_index = 0;
                    window_vlist::scroll_handle_to_top(&this.command_palette.scroll_handle);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    if this.command_palette.open {
                        let items = this.filtered_palette_items(cx);
                        if !items.is_empty() {
                            let idx = this.command_palette.clamped_selection(items.len());
                            let action = items[idx].action.clone();
                            this.execute_palette_action(action, window, cx);
                        }
                    }
                }
                InputEvent::Focus | InputEvent::Blur => {}
            },
        ));
        let reader_notes = ReaderNotesState::new(window, cx);
        let online_search = OnlineSearchState::new(&root, window, cx);
        let zlib_session = ZlibSession::load(&root);
        let initial_zlib_domain = if !settings.zlib_domain.trim().is_empty() {
            settings.zlib_domain.clone()
        } else {
            zlib_session.domain.clone()
        };
        let initial_zlib_email = if !settings.zlib_email.trim().is_empty() {
            settings.zlib_email.clone()
        } else {
            zlib_session.email.clone()
        };
        let zlib_domain_input = cx.new(|cx| {
            let mut input =
                InputState::new(window, cx).placeholder("Auto-detect or https://z-lib.sk");
            if !initial_zlib_domain.is_empty() {
                input.set_value(initial_zlib_domain, window, cx);
            }
            input
        });
        let zlib_email_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Email address");
            if !initial_zlib_email.is_empty() {
                input.set_value(initial_zlib_email, window, cx);
            }
            input
        });
        let zlib_password_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Password");
            input.set_masked(true, window, cx);
            input
        });
        let zlib_userid_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("remix_userid");
            if !zlib_session.user_id.is_empty() {
                input.set_value(zlib_session.user_id.clone(), window, cx);
            }
            input
        });
        let zlib_userkey_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("remix_userkey");
            input.set_masked(true, window, cx);
            input
        });
        subscriptions.push(cx.subscribe_in(
            &online_search.search_input,
            window,
            |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_online_search(cx);
                }
            },
        ));
        subscriptions.push(
            cx.subscribe_in(&zlib_domain_input, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.save_zlib_domain(cx);
                }
            }),
        );
        subscriptions.push(cx.subscribe_in(
            &zlib_password_input,
            window,
            |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_zlib_login(window, cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &zlib_userkey_input,
            window,
            |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_zlib_session_keys(window, cx);
                }
            },
        ));
        let initial_model_ix = KindleModel::all()
            .iter()
            .position(|&m| m == settings.kindle_model)
            .map(|row| IndexPath::default().row(row));
        let kindle_model_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(SettingsKindleModelItem::all()),
                initial_model_ix,
                window,
                cx,
            )
        });
        subscriptions.push(cx.subscribe_in(
            &kindle_model_select,
            window,
            |this, _, event, _, cx| {
                if let SelectEvent::Confirm(Some(model)) = event {
                    this.set_kindle_model(*model, cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &reader_notes.search_input,
            window,
            |this, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    window_vlist::scroll_handle_to_top(&this.reader_notes.scroll_handle);
                    cx.notify();
                }
            },
        ));
        let theme_weak = cx.entity().downgrade();
        subscriptions.push(window.observe_window_appearance(move |window, cx| {
            let _ = theme_weak.update(cx, |this, cx| {
                appearance::apply_system(window, cx);
                this.title_bar_view.update(cx, |_, cx| cx.notify());
                this.settings_header_view.update(cx, |_, cx| cx.notify());
                cx.notify();
            });
        }));
        let weak = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_, cx| {
            weak.update(cx, |this, cx| this.can_close(cx))
                .unwrap_or(true)
        });
        let main_window = window.window_handle();
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        #[cfg(feature = "fake-ui")]
        let fake_sandbox = FakeSandboxGuard(root.clone());
        let mut app = Self {
            main_window,
            books,
            settings,
            completed_view: false,
            device_view: false,
            calibre_view: false,
            settings_view: false,
            reader_notes_view: false,
            online_search_view: false,
            root: root.clone(),
            #[cfg(feature = "fake-ui")]
            fake_sample_seq: 0,
            #[cfg(feature = "fake-ui")]
            show_fps: true,
            engine: None,
            engine_state: EngineState::Starting,
            device_detected: false,
            connected: false,
            device_ejected: false,
            device_action: None,
            device_name: "Your Kindle".into(),
            device_serial: None,
            active_profile_name: None,
            detected_kindle_model: None,
            device_free_bytes: None,
            device_total_bytes: None,
            device_books: Vec::new(),
            device_index: RemoteDeviceIndex::default(),
            local_library_index: LocalLibraryIndex::default(),
            device_progress_filter: DeviceProgressFilter::All,
            device_loading: false,
            device_search_input,
            remote_cover_images: HashMap::new(),
            remote_cover_gen: 0,
            calibre_root: None,
            calibre_books: Vec::new(),
            calibre_total_candidates: 0,
            calibre_loading: false,
            calibre_scan_gen: 0,
            pending_calibre_scan: None,
            calibre_search_input,
            calibre_unqueued_count: 0,
            queue_search_input,
            completed_search_input,
            preset_search_input,
            kindle_model_select,
            queue_scroll: StickyScrollHandle::new(),
            completed_scroll: StickyScrollHandle::new(),
            device_scroll: StickyScrollHandle::new(),
            calibre_scroll: StickyScrollHandle::new(),
            presets_scroll: StickyScrollHandle::new(),
            queue_cache: VirtualListCache::new(),
            completed_cache: VirtualListCache::new(),
            device_cache: VirtualListCache::new(),
            calibre_cache: VirtualListCache::new(),
            presets_cache: VirtualListCache::new(),
            queued_sources: HashSet::new(),
            queued_count: 0,
            completed_count: 0,
            eligible_for_batch: false,
            needs_conversion: false,
            mergeable_comics: 0,
            mergeable_docs: 0,
            selected_queue_ids: HashSet::new(),
            selected_completed_ids: HashSet::new(),
            selected_calibre_dirs: HashSet::new(),
            selected_device_paths: HashSet::new(),
            selection_anchor: None,
            focused_row_index: None,
            command_palette,
            metadata_modal: None,
            metadata_modal_subs: Vec::new(),
            meta_search_gen: 0,
            cover_search_gen: 0,
            bulk_modal: None,
            bulk_modal_subs: Vec::new(),
            device_meta_modal: None,
            device_meta_modal_subs: Vec::new(),
            auto_group_modal: None,
            pdoc_upgrade_modal: None,
            pdoc_upgrade_modal_subs: Vec::new(),
            pdoc_upgrade_scanning: false,
            pdoc_upgrade_req_gen: 0,
            reader_notes,
            online_search,
            zlib_session,
            zlib_auth_busy: false,
            zlib_auth_error: None,
            zlib_show_cookie_login: false,
            zlib_probing_domains: false,
            zlib_domain_probes: Vec::new(),
            zlib_domain_input,
            zlib_email_input,
            zlib_password_input,
            zlib_userid_input,
            zlib_userkey_input,
            pending_download_prefills: HashMap::new(),
            pending_lookup_counts: HashMap::new(),
            persist_worker: PersistWorker::new(root),
            sdr_backups: Vec::new(),
            sdr_busy: false,
            book_toc_cache: HashMap::new(),
            book_toc_loading: HashSet::new(),
            pending_live_preview_book_id: None,
            cover_cache: CoverThumbCache::new(),
            pending_inspects: VecDeque::new(),
            in_flight_inspects: HashSet::new(),
            title_bar_view,
            settings_header_view,
            selection_bar_anim: SelectionBarAnimState::default(),
            notice: notice.or(settings_notice),
            active: None,
            last_progress_notify: None,
            cancelling_id: None,
            splitting_id: None,
            pending: VecDeque::new(),
            batch_total: 0,
            batch_completed: 0,
            running: false,
            copy_mode: true,
            url_input,
            url_bar_open: false,
            url_importing: false,
            book_window: None,
            book_window_id: None,
            book_window_opening: false,
            preset_window: None,
            preset_window_opening: false,
            preview_window: None,
            preview_window_opening: false,
            book_preview_window: None,
            book_preview_window_opening: false,
            focus,
            update_state: UpdateState::Idle,
            update_cancel: None,
            update_restart_path: None,
            update_generation: 0,
            #[cfg(not(feature = "fake-ui"))]
            _instance_lock: Some(instance_lock),
            #[cfg(not(feature = "fake-ui"))]
            _ipc_guard: ipc_guard,
            #[cfg(feature = "fake-ui")]
            _fake_sandbox: fake_sandbox,
            _subscriptions: subscriptions,
        };
        #[cfg(feature = "fake-ui")]
        let engine_start = Engine::start_fake(&app.root);
        #[cfg(not(feature = "fake-ui"))]
        let engine_start = Engine::start(&app.root);
        match engine_start {
            Ok((engine, receiver)) => {
                app.engine = Some(engine);
                cx.spawn_in(window, async move |this, cx| {
                    while let Ok(first) = receiver.recv().await {
                        let mut batch = Vec::with_capacity(16);
                        batch.push(first);
                        while batch.len() < 64
                            && let Ok(next) = receiver.try_recv()
                        {
                            batch.push(next);
                        }
                        let coalesced = coalesce_engine_events(batch);
                        if this
                            .update_in(cx, |view, window, cx| {
                                view.handle_events_batch(coalesced, window, cx)
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(error) => {
                app.engine_state = EngineState::Stopped;
                app.notice = Some(error.to_string());
            }
        }
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(paths) = incoming.recv().await {
                if this
                    .update_in(cx, |view, window, cx| {
                        window.activate_window();
                        cx.activate(true);
                        if !paths.is_empty() {
                            view.import_paths(paths, window, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        app.invalidate_book_caches();
        if !imports.is_empty() {
            app.import_paths(imports, window, cx);
        }
        #[cfg(not(feature = "fake-ui"))]
        app.start_update(true, window, cx);
        app
    }

    fn engine_ready(&self) -> bool {
        self.engine_state == EngineState::Ready
    }

    fn device_busy(&self) -> bool {
        self.device_action.is_some()
    }

    pub(super) fn is_device_online(&self) -> bool {
        self.connected || (self.device_detected && !self.device_ejected)
    }

    pub(super) fn has_open_modal(&self) -> bool {
        self.command_palette.open
            || self.metadata_modal.is_some()
            || self.bulk_modal.is_some()
            || self.device_meta_modal.is_some()
            || self.auto_group_modal.is_some()
            || self.pdoc_upgrade_modal.is_some()
    }

    pub(super) fn on_book_window_closed(&mut self) {
        self.book_window = None;
        self.book_window_id = None;
        crate::platform::release_unused_heap_memory();
    }

    pub(super) fn on_preset_window_closed(&mut self) {
        self.preset_window = None;
        crate::platform::release_unused_heap_memory();
    }

    pub(super) fn on_preview_window_closed(&mut self) {
        self.preview_window = None;
        crate::platform::release_unused_heap_memory();
    }

    pub(super) fn on_book_preview_window_closed(&mut self) {
        self.book_preview_window = None;
        crate::platform::release_unused_heap_memory();
    }

    /// Exit Online Search / Downloads and immediately release decoded online cover textures
    /// (they reload in <1ms from disk cache if the user re-opens Online Search) to keep idle RSS low.
    pub(super) fn leave_online_search(&mut self, cx: &mut Context<Self>) {
        let was_open = self.online_search_view;
        self.online_search_view = false;
        self.online_search.show_downloads = false;
        if was_open {
            self.online_search.release_idle_memory(cx);
            crate::platform::release_unused_heap_memory();
        }
    }

    pub fn can_close(&mut self, cx: &mut Context<Self>) -> bool {
        if matches!(self.update_state, UpdateState::Installing { .. }) {
            self.notice =
                Some("Finishing update installation. Wait a moment before closing.".into());
            cx.notify();
            return false;
        }
        if self.splitting_id.is_some() {
            self.notice =
                Some("Finishing comic volume split. Wait a moment before closing.".into());
            cx.notify();
            return false;
        }
        if self.active.is_some() {
            self.notice = Some(if self.running {
                "A book is still in progress. Click \"Stop after this book\" or wait for it to finish before closing."
                    .into()
            } else {
                "Finishing this book safely. Close the window once it finishes.".into()
            });
            cx.notify();
            false
        } else {
            // Synchronously flush unsaved edits from secondary windows directly to disk BEFORE
            // allowing the app to close/quit, without re-entering `KindleThing`.
            let book_win = self.book_window.take();
            self.book_window_id = None;
            let preset_win = self.preset_window.take();
            let preview_win = self.preview_window.take();
            let book_preview_win = self.book_preview_window.take();

            let mut need_persist_books = false;
            let mut need_persist_settings = false;

            if let Some((_, ref view)) = book_win {
                let pending_edit = view.update(cx, |win, cx| {
                    let edit = win.take_pending_dirty_edit(cx);
                    win.clear_resources(cx);
                    edit
                });
                if let Some((book_id, edit)) = pending_edit
                    && self.apply_book_metadata_edit_in_memory(&book_id, edit)
                {
                    need_persist_books = true;
                }
            }
            if let Some((_, ref view)) = preset_win {
                let pending_preset = view.update(cx, |win, cx| {
                    let pending = win.take_pending_preset_on_close(cx);
                    win.clear_resources(cx);
                    pending
                });
                if let Some((preset, assign_book)) = pending_preset {
                    let books_changed =
                        self.upsert_typography_preset_in_memory(preset, assign_book);
                    need_persist_settings = true;
                    if books_changed {
                        need_persist_books = true;
                    }
                }
            }
            if let Some((_, ref view)) = preview_win {
                view.update(cx, |win, cx| win.clear_resources(cx));
            }
            if let Some((_, ref view)) = book_preview_win {
                view.update(cx, |win, cx| win.clear_resources(cx));
            }

            if need_persist_settings {
                self.persist_settings();
            }
            if need_persist_books {
                self.persist();
            }
            self.persist_worker.flush();

            self.cover_cache.clear(cx);
            self.online_search.cover_cache.clear(cx);
            self.clear_remote_covers(cx);

            if book_win.is_some()
                || preset_win.is_some()
                || preview_win.is_some()
                || book_preview_win.is_some()
            {
                cx.spawn(async move |_, cx| {
                    if let Some((win_handle, _)) = book_win {
                        let _ = win_handle.update(cx, |_, window, _| window.remove_window());
                    }
                    if let Some((win_handle, _)) = preset_win {
                        let _ = win_handle.update(cx, |_, window, _| window.remove_window());
                    }
                    if let Some((win_handle, _)) = preview_win {
                        let _ = win_handle.update(cx, |_, window, _| window.remove_window());
                    }
                    if let Some((win_handle, _)) = book_preview_win {
                        let _ = win_handle.update(cx, |_, window, _| window.remove_window());
                    }
                })
                .detach();
            }
            true
        }
    }

    fn send(&mut self, request: Request) -> bool {
        let result = self
            .engine
            .as_ref()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "The conversion engine is unavailable. Reopen Kindle Thing to retry."
                )
            })
            .and_then(|engine| engine.send(request));
        match result {
            Ok(()) => true,
            Err(error) => {
                self.notice = Some(error.to_string());
                false
            }
        }
    }

    fn persist(&mut self) {
        self.persist_worker.schedule_queue(self.books.clone());
    }

    pub(super) fn cover_thumb_for(
        &mut self,
        path: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        path.and_then(|p| self.cover_cache.get_or_request(p, cx))
    }

    pub(super) fn prefetch_cover_thumb(&mut self, path: Option<&Path>, cx: &mut Context<Self>) {
        if let Some(p) = path {
            self.cover_cache.prefetch(p, cx);
        }
    }

    pub(super) fn clear_remote_covers(&mut self, cx: &mut Context<Self>) {
        self.remote_cover_gen = self.remote_cover_gen.wrapping_add(1);
        for (_, img) in self.remote_cover_images.drain() {
            cx.drop_image(img, None);
        }
    }

    pub(super) fn decode_remote_covers_for_batch(
        &mut self,
        entries: &[(u64, Vec<u8>)],
        cx: &mut Context<Self>,
    ) {
        if entries.is_empty() || self.remote_cover_images.len() >= MAX_REMOTE_COVER_CACHE {
            return;
        }
        let remaining = MAX_REMOTE_COVER_CACHE.saturating_sub(self.remote_cover_images.len());
        let batch: Vec<(u64, Vec<u8>)> = entries
            .iter()
            .filter(|(handle, bytes)| {
                !bytes.is_empty() && !self.remote_cover_images.contains_key(handle)
            })
            .take(remaining)
            .cloned()
            .collect();
        if batch.is_empty() {
            return;
        }
        let generation = self.remote_cover_gen;
        cx.spawn(async move |this, cx| {
            let decoded: Vec<(u64, Arc<RenderImage>)> = cx
                .background_executor()
                .spawn(async move {
                    batch
                        .into_iter()
                        .filter_map(|(handle, bytes)| {
                            components::decode_downscaled_render_image_bytes(&bytes, 84, 116)
                                .map(|img| (handle, img))
                        })
                        .collect()
                })
                .await;
            if decoded.is_empty() {
                return;
            }
            let _ = this.update(cx, |app, cx| {
                if app.remote_cover_gen != generation {
                    for (_, img) in decoded {
                        cx.drop_image(img, None);
                    }
                    return;
                }
                let mut inserted = false;
                for (handle, img) in decoded {
                    if app.remote_cover_images.len() >= MAX_REMOTE_COVER_CACHE
                        && !app.remote_cover_images.contains_key(&handle)
                    {
                        cx.drop_image(img, None);
                        continue;
                    }
                    if let Some(prev) = app.remote_cover_images.insert(handle, img) {
                        cx.drop_image(prev, None);
                    }
                    inserted = true;
                }
                if inserted {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn match_book_on_kindle(&self, book: &Book) -> Option<&DeviceBookMatch> {
        self.device_index.find_match_with_series(
            &book.title,
            &book.author,
            &book.asin,
            &book.series,
            &book.series_index,
        )
    }

    pub(super) fn match_calibre_entry_on_kindle(
        &self,
        entry: &CalibreBookEntry,
    ) -> Option<&DeviceBookMatch> {
        if self.device_index.is_empty() {
            return None;
        }
        let author = entry.author_display();
        let asin = entry.asin.as_deref().unwrap_or("");
        let series = entry.series.as_deref().unwrap_or("");
        let series_index = entry.series_index.as_deref().unwrap_or("");
        self.device_index
            .find_match_with_series(&entry.title, &author, asin, series, series_index)
    }

    pub(super) fn match_online_book_on_kindle(&self, book: &ZlibBook) -> Option<&DeviceBookMatch> {
        self.device_index.find_match_with_series(
            &book.title,
            &book.author,
            "",
            &book.series,
            &book.volume,
        )
    }

    pub(super) fn is_online_book_in_queue(&self, book: &ZlibBook) -> bool {
        self.local_library_index
            .has_match(&book.title, &book.author, "", &book.isbn)
    }

    pub(super) fn match_comic_volume_on_kindle(
        &self,
        series_title: &str,
        vol_title: &str,
        vol_num: &str,
    ) -> Option<&DeviceBookMatch> {
        self.device_index
            .find_match_with_series(vol_title, "", "", series_title, vol_num)
            .or_else(|| {
                if !series_title.trim().is_empty() && !vol_num.trim().is_empty() {
                    self.device_index.find_match(
                        &format!("{} Vol. {}", series_title.trim(), vol_num.trim()),
                        "",
                        "",
                    )
                } else {
                    None
                }
            })
    }

    pub(super) fn is_comic_volume_in_queue(
        &self,
        series_title: &str,
        vol_title: &str,
        vol_num: &str,
    ) -> bool {
        self.local_library_index.has_match(vol_title, "", "", "")
            || (!series_title.trim().is_empty()
                && !vol_num.trim().is_empty()
                && self.local_library_index.has_match(
                    &format!("{} Vol. {}", series_title.trim(), vol_num.trim()),
                    "",
                    "",
                    "",
                ))
    }

    pub(super) fn is_book_duplicate_in_queue(&self, book: &Book) -> bool {
        self.local_library_index.is_duplicate_in_queue(book)
    }

    pub(super) fn invalidate_book_caches(&mut self) {
        self.queue_cache.invalidate();
        self.completed_cache.invalidate();
        self.calibre_cache.invalidate();
        self.queued_sources.clear();
        self.queued_sources.reserve(self.books.len());
        let mut completed = 0usize;
        let mut eligible = false;
        let mut needs_conv = false;
        let mut mergeable_comics = 0usize;
        let mut mergeable_docs = 0usize;
        for book in &mut self.books {
            if book.cached_source_ext.is_none() {
                book.cached_source_ext = Some(resolved_source_extension(&book.source));
            }
            self.queued_sources.insert(book.source.clone());
            if book.status == Status::Complete {
                completed += 1;
                continue;
            }
            if !book.kind.is_empty() {
                if matches!(book.status, Status::Queued | Status::Ready | Status::Failed) {
                    eligible = true;
                }
                if matches!(book.status, Status::Queued | Status::Failed) {
                    needs_conv = true;
                }
                if book.kind == "comic" {
                    mergeable_comics += 1;
                } else if book.kind == "book"
                    && crate::engine::doc_formats::detect_doc_format(&book.source).is_some()
                {
                    mergeable_docs += 1;
                }
            }
        }
        self.completed_count = completed;
        self.queued_count = self.books.len() - completed;
        self.eligible_for_batch = eligible;
        self.needs_conversion = needs_conv;
        self.mergeable_comics = mergeable_comics;
        self.mergeable_docs = mergeable_docs;
        self.local_library_index = LocalLibraryIndex::from_books(&self.books);
    }

    pub(super) fn invalidate_device_cache(&mut self) {
        self.device_cache.invalidate();
        self.device_index = RemoteDeviceIndex::from_books(&self.device_books);
    }

    pub(super) fn invalidate_calibre_cache(&mut self) {
        self.calibre_cache.invalidate();
    }

    pub(super) fn invalidate_presets_cache(&mut self) {
        self.presets_cache.invalidate();
        self.queue_cache.invalidate();
        self.completed_cache.invalidate();
    }

    pub(super) fn ensure_queue_cache(&mut self, cx: &App) {
        if !self.queue_cache.dirty {
            return;
        }
        let query = self.queue_search_input.read(cx).value();
        let tokens = search_tokens(&query);
        let mut indices = Vec::new();
        let mut kinds = Vec::new();
        for (ix, book) in self.books.iter().enumerate() {
            if book.status == Status::Complete {
                continue;
            }
            let preset_name = book
                .typography_preset_id
                .as_deref()
                .and_then(|pid| self.settings.preset_by_id(pid))
                .map(|p| p.name.as_str());
            if !book_matches_tokens(book, preset_name, &tokens) {
                continue;
            }
            let kind = u8::from(book.status.active() && book.status != Status::Inspecting);
            indices.push(ix);
            kinds.push(kind);
        }
        self.queue_cache.indices = Rc::new(indices);
        self.queue_cache.item_kinds = Rc::new(kinds);
        self.queue_cache.dirty = false;
    }

    pub(super) fn ensure_completed_cache(&mut self, cx: &App) {
        if !self.completed_cache.dirty {
            return;
        }
        let query = self.completed_search_input.read(cx).value();
        let tokens = search_tokens(&query);
        let mut indices = Vec::new();
        for (ix, book) in self.books.iter().enumerate() {
            if book.status != Status::Complete {
                continue;
            }
            let preset_name = book
                .typography_preset_id
                .as_deref()
                .and_then(|pid| self.settings.preset_by_id(pid))
                .map(|p| p.name.as_str());
            if !book_matches_tokens(book, preset_name, &tokens) {
                continue;
            }
            indices.push(ix);
        }
        let kinds = vec![0u8; indices.len()];
        self.completed_cache.indices = Rc::new(indices);
        self.completed_cache.item_kinds = Rc::new(kinds);
        self.completed_cache.dirty = false;
    }

    pub(super) fn ensure_device_cache(&mut self, cx: &App) {
        if !self.device_cache.dirty {
            return;
        }
        let query = self.device_search_input.read(cx).value();
        let tokens = search_tokens(&query);
        let mut indices = Vec::new();
        for (ix, entry) in self.device_books.iter().enumerate() {
            match self.device_progress_filter {
                DeviceProgressFilter::All => {}
                DeviceProgressFilter::Reading => {
                    let is_reading = !entry.is_finished
                        && (entry.has_opened || entry.reading_progress_pct.is_some_and(|p| p > 0));
                    if !is_reading {
                        continue;
                    }
                }
                DeviceProgressFilter::Finished => {
                    if !entry.is_finished {
                        continue;
                    }
                }
            }
            if !tokens.is_empty() {
                let filename = entry.filename.to_lowercase();
                let title = entry.title.to_lowercase();
                let author = entry.author.to_lowercase();
                let series = entry.series.to_lowercase();
                let publisher = entry.publisher.to_lowercase();
                let relative_path = entry.relative_path.to_lowercase();
                let documents_path = entry.documents_path.to_lowercase();
                let format = entry.format.to_lowercase();
                if !tokens.iter().all(|tok| {
                    let t = tok.as_str();
                    filename.contains(t)
                        || title.contains(t)
                        || author.contains(t)
                        || series.contains(t)
                        || publisher.contains(t)
                        || relative_path.contains(t)
                        || documents_path.contains(t)
                        || format.contains(t)
                        || entry.tags.iter().any(|tag| tag.to_lowercase().contains(t))
                }) {
                    continue;
                }
            }
            indices.push(ix);
        }
        let kinds = vec![0u8; indices.len()];
        self.device_cache.indices = Rc::new(indices);
        self.device_cache.item_kinds = Rc::new(kinds);
        self.device_cache.dirty = false;
    }

    pub(super) fn ensure_calibre_cache(&mut self, cx: &App) {
        if !self.calibre_cache.dirty {
            return;
        }
        let query = self.calibre_search_input.read(cx).value();
        let indices =
            crate::engine::calibre::search_calibre_book_indices(&self.calibre_books, &query);
        let unqueued = indices
            .iter()
            .filter(|&&ix| !self.is_calibre_entry_in_queue(&self.calibre_books[ix]))
            .count();
        let kinds = vec![0u8; indices.len()];
        self.calibre_unqueued_count = unqueued;
        self.calibre_cache.indices = Rc::new(indices);
        self.calibre_cache.item_kinds = Rc::new(kinds);
        self.calibre_cache.dirty = false;
    }

    pub(super) fn ensure_presets_cache(&mut self, cx: &App) {
        if !self.presets_cache.dirty {
            return;
        }
        let query = self.preset_search_input.read(cx).value();
        let tokens = search_tokens(&query);
        let mut indices = Vec::new();
        for (ix, preset) in self.settings.typography_presets.iter().enumerate() {
            if !preset_matches_tokens(preset, &tokens) {
                continue;
            }
            indices.push(ix);
        }
        let kinds = vec![0u8; indices.len()];
        self.presets_cache.indices = Rc::new(indices);
        self.presets_cache.item_kinds = Rc::new(kinds);
        self.presets_cache.dirty = false;
    }

    fn enqueue_inspect(&mut self, id: String, source: PathBuf) {
        self.pending_inspects.push_back((id, source));
        self.pump_inspects();
    }

    pub(super) fn pump_inspects(&mut self) {
        while self.in_flight_inspects.len() < MAX_IN_FLIGHT_INSPECTS {
            let Some((id, source)) = self.pending_inspects.pop_front() else {
                break;
            };
            if !self.books.iter().any(|b| b.id == id) {
                continue;
            }
            if self.send(Request::Inspect {
                id: id.clone(),
                source,
            }) {
                self.in_flight_inspects.insert(id);
            } else {
                if let Some(book) = self.books.iter_mut().find(|b| b.id == id) {
                    book.status = Status::Failed;
                    book.message = "The conversion engine is unavailable.".into();
                }
                self.invalidate_book_caches();
            }
        }
    }

    pub(super) fn finish_inspect(&mut self, id: &str) {
        if self.in_flight_inspects.remove(id) {
            self.pump_inspects();
        }
    }

    fn import_paths(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let mut last_target: Option<(String, bool)> = None;
        let mut added_any = false;
        let mut calibre_lib_to_open: Option<PathBuf> = None;

        // Expand folders that contain book files (or comic/Calibre subfolders) when they are not
        // themselves a Calibre library root, Calibre book folder, or comic image folder.
        let mut expanded_paths: Vec<PathBuf> = Vec::with_capacity(paths.len());
        for raw_source in paths {
            let source = match raw_source.canonicalize() {
                Ok(source) => crate::platform::clean_path(source),
                Err(error) => {
                    self.notice = Some(format!("Couldn't read {}: {error}", raw_source.display()));
                    continue;
                }
            };
            if source.is_dir() {
                if !crate::engine::calibre::is_calibre_book_folder(&source)
                    && crate::engine::calibre::is_calibre_library_root(&source)
                {
                    calibre_lib_to_open = Some(source);
                    continue;
                }
                if !crate::engine::calibre::is_calibre_book_folder(&source)
                    && crate::engine::images::image_paths(&source).is_err()
                {
                    let mut children: Vec<PathBuf> = std::fs::read_dir(&source)
                        .ok()
                        .into_iter()
                        .flatten()
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            if p.is_file() {
                                crate::platform::path_matches_allowed_suffixes(
                                    p,
                                    crate::platform::SUPPORTED_BOOK_SUFFIXES,
                                )
                            } else if p.is_dir() {
                                crate::engine::calibre::is_calibre_book_folder(p)
                                    || crate::engine::images::image_paths(p).is_ok()
                            } else {
                                false
                            }
                        })
                        .collect();
                    children.sort_by(|a, b| {
                        a.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_lowercase()
                            .cmp(
                                &b.file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .to_lowercase(),
                            )
                    });
                    if !children.is_empty() {
                        for child in children {
                            if let Ok(canon) = child.canonicalize() {
                                expanded_paths.push(crate::platform::clean_path(canon));
                            }
                        }
                        continue;
                    }
                }
            }
            expanded_paths.push(source);
        }

        for source in expanded_paths {
            if self.queued_sources.contains(&source)
                && let Some(existing) = self.books.iter().find(|book| book.source == source)
            {
                last_target = Some((existing.id.clone(), existing.status == Status::Complete));
                continue;
            }
            let book = Book::new(source.clone());
            let identity = book.id.clone();
            self.queued_sources.insert(source.clone());
            self.books.push(book);
            self.enqueue_inspect(identity.clone(), source);
            added_any = true;
            last_target = Some((identity, false));
        }
        if let Some((_identity, is_complete)) = last_target {
            self.settings_view = false;
            self.device_view = false;
            self.calibre_view = false;
            self.reader_notes_view = false;
            self.online_search_view = false;
            self.completed_view = !added_any && is_complete;
        } else if let Some(lib_root) = calibre_lib_to_open {
            self.scan_calibre_library(lib_root, window, cx);
            return;
        }
        if added_any {
            self.invalidate_book_caches();
            self.persist();
        }
        cx.notify();
    }

    pub(super) fn import_pulled_device_book(
        &mut self,
        pulled: crate::engine::device::PulledDeviceBook,
        cx: &mut Context<Self>,
    ) {
        let source = crate::platform::clean_path(pulled.local_path);
        if self.queued_sources.contains(&source) {
            return;
        }
        let prefill = DownloadedBookPrefill {
            title: pulled.meta.title,
            author: pulled.meta.author,
            series: pulled.meta.series,
            series_index: pulled.meta.series_index,
            isbn: String::new(),
            asin: pulled.meta.asin.unwrap_or_default(),
            description: pulled.meta.description,
            publisher: pulled.meta.publisher,
            pub_date: pulled.meta.pub_date,
            language: pulled.meta.language,
            tags: pulled.meta.tags,
            cover_path: None,
            direction: (!pulled.meta.direction.trim().is_empty())
                .then(|| pulled.meta.direction.clone()),
        };
        self.pending_download_prefills
            .insert(source.clone(), prefill);
        let mut book = Book::new(source.clone());
        book.device_origin_path = Some(pulled.origin_documents_path);
        if !pulled.meta.direction.trim().is_empty() {
            book.direction = pulled.meta.direction;
        }
        let identity = book.id.clone();
        self.queued_sources.insert(source.clone());
        self.books.push(book);
        self.enqueue_inspect(identity, source);
        self.invalidate_book_caches();
        self.persist();
        cx.notify();
    }

    pub(super) fn import_downloaded_book(
        &mut self,
        path: PathBuf,
        prefill: Option<DownloadedBookPrefill>,
        cx: &mut Context<Self>,
    ) {
        // `OnlineManager` already canonicalizes downloaded paths off-thread before emitting
        // `OnlineDownloadCompleted`, avoiding any blocking filesystem syscall on the GPUI thread.
        let source = crate::platform::clean_path(path);
        if self.queued_sources.contains(&source) {
            return;
        }
        if let Some(prefill) = prefill {
            self.pending_download_prefills
                .insert(source.clone(), prefill);
        }
        let book = Book::new(source.clone());
        let identity = book.id.clone();
        self.queued_sources.insert(source.clone());
        self.books.push(book);
        self.enqueue_inspect(identity, source);
        self.invalidate_book_caches();
        self.persist();
        cx.notify();
    }

    pub(super) fn pick_files_or_folders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            let rx = crate::platform::prompt_for_books_or_folders(
                "Add",
                true,
                crate::platform::SUPPORTED_BOOK_SUFFIXES,
            );
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Some(paths)) = rx.recv().await
                    && !paths.is_empty()
                {
                    let _ =
                        this.update_in(cx, |view, window, cx| view.import_paths(paths, window, cx));
                }
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let picker = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: true,
                multiple: true,
                prompt: Some("Add".into()),
            });
            cx.spawn_in(window, async move |this, cx| match picker.await {
                Ok(Ok(Some(paths))) => {
                    let _ =
                        this.update_in(cx, |view, window, cx| view.import_paths(paths, window, cx));
                }
                Ok(Err(error)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.notice = Some(error.to_string());
                        cx.notify();
                    });
                }
                _ => {}
            })
            .detach();
        }
    }

    #[allow(dead_code)]
    fn pick(&mut self, folders: bool, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            let rx = if folders {
                crate::platform::prompt_for_filtered_folders(
                    "Add",
                    true,
                    crate::platform::FolderFilterKind::ComicFolder,
                )
            } else {
                crate::platform::prompt_for_filtered_files(
                    "Add",
                    true,
                    crate::platform::SUPPORTED_BOOK_SUFFIXES,
                )
            };
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Some(paths)) = rx.recv().await
                    && !paths.is_empty()
                {
                    let _ =
                        this.update_in(cx, |view, window, cx| view.import_paths(paths, window, cx));
                }
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let picker = cx.prompt_for_paths(PathPromptOptions {
                files: !folders,
                directories: folders,
                multiple: true,
                prompt: Some("Add".into()),
            });
            cx.spawn_in(window, async move |this, cx| match picker.await {
                Ok(Ok(Some(paths))) => {
                    let _ =
                        this.update_in(cx, |view, window, cx| view.import_paths(paths, window, cx));
                }
                Ok(Err(error)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.notice = Some(error.to_string());
                        cx.notify();
                    });
                }
                _ => {}
            })
            .detach();
        }
    }

    fn book_details_snapshot(&self, id: &str) -> Option<BookDetailsSnapshot> {
        let book = self.books.iter().find(|b| b.id == id)?.clone();
        let source_ext = book_source_ext(&book);
        let (toc, toc_loaded) = match self.book_toc_cache.get(&book.id) {
            Some((entries, _)) => (entries.clone(), true),
            None => (Vec::new(), false),
        };
        let toc_loading = self.book_toc_loading.contains(&book.id);
        let is_active = self.active.as_deref() == Some(book.id.as_str())
            || self.splitting_id.as_deref() == Some(book.id.as_str());
        Some(BookDetailsSnapshot {
            is_active,
            any_active: self.active.is_some() || self.splitting_id.is_some(),
            engine_ready: self.engine_ready(),
            settings: self.settings.clone(),
            detected_model: self.detected_kindle_model,
            toc,
            toc_loaded,
            toc_loading,
            source_ext,
            book,
        })
    }

    pub(super) fn open_book_details_window(&mut self, id: String, cx: &mut Context<Self>) {
        if self.book_window_opening {
            return;
        }
        self.book_window_opening = true;
        cx.spawn(async move |this, cx| {
            let Ok((existing_win, snapshot)) = this.read_with(cx, |app, _| {
                (app.book_window.clone(), app.book_details_snapshot(&id))
            }) else {
                return;
            };
            let Some(snapshot) = snapshot else {
                let _ = this.update(cx, |app, _| app.book_window_opening = false);
                return;
            };

            if let Some((win_handle, view)) = existing_win {
                let snap_clone = snapshot.clone();
                let reused = win_handle.update(cx, |_, window, cx| {
                    view.update(cx, |win_view, cx| {
                        win_view.load_book(snap_clone, window, cx);
                    });
                    window.activate_window();
                });
                if reused.is_ok() {
                    let _ = this.update(cx, |app, _| {
                        app.book_window_id = Some(id);
                        app.book_window_opening = false;
                    });
                    return;
                }
                let _ = this.update(cx, |app, _| {
                    app.book_window = None;
                    app.book_window_id = None;
                });
            }

            let parent = this.clone();
            let win_title = if snapshot.book.title.trim().is_empty() {
                "Book details".to_owned()
            } else {
                snapshot.book.title.clone()
            };
            let opened = cx.update(|cx| {
                let bounds = Bounds::centered(None, size(px(640.), px(740.)), cx);
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        window_min_size: Some(size(px(520.), px(560.))),
                        titlebar: Some(TitlebarOptions {
                            title: Some(win_title.into()),
                            ..TitleBar::title_bar_options()
                        }),
                        ..TitleBar::window_options()
                    },
                    cx,
                    move |window, cx| {
                        cx.new(|cx| BookDetailsWindow::new(parent, snapshot, window, cx))
                    },
                )
            });
            let _ = this.update(cx, |app, cx| {
                app.book_window_opening = false;
                match opened {
                    Ok(handle) => {
                        app.book_window = Some(handle);
                        app.book_window_id = Some(id);
                    }
                    Err(err) => {
                        app.notice = Some(format!("Couldn't open book details window: {err}"));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn sync_book_window(&mut self, sync_inputs: bool, cx: &mut Context<Self>) {
        self.sync_book_window_for(None, sync_inputs, cx);
    }

    pub(super) fn sync_book_window_for(
        &mut self,
        only_book_id: Option<&str>,
        sync_inputs: bool,
        cx: &mut Context<Self>,
    ) {
        if self.book_window.is_none() {
            return;
        }
        if let Some(target_id) = only_book_id
            && self.book_window_id.as_deref() != Some(target_id)
        {
            return;
        }
        cx.spawn(async move |this, cx| {
            let Ok(Some((win_handle, view))) = this.read_with(cx, |app, _| app.book_window.clone())
            else {
                return;
            };
            let book_id = view.read_with(cx, |win, _| win.book_id.clone());
            let Ok(snapshot) = this.read_with(cx, |app, _| app.book_details_snapshot(&book_id))
            else {
                return;
            };
            if win_handle
                .update(cx, |_, window, cx| {
                    view.update(cx, |win, cx| {
                        win.sync_from_parent(snapshot, sync_inputs, window, cx);
                    });
                })
                .is_err()
            {
                let _ = this.update(cx, |app, _| {
                    app.book_window = None;
                    app.book_window_id = None;
                });
            }
        })
        .detach();
    }

    pub(super) fn sync_book_window_lookup(
        &mut self,
        id: &str,
        author: Option<String>,
        isbn: Option<String>,
        asin: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.book_window.is_none() {
            return;
        }
        let target_id = id.to_owned();
        cx.spawn(async move |this, cx| {
            let Ok(Some((win_handle, view))) = this.read_with(cx, |app, _| app.book_window.clone())
            else {
                return;
            };
            let current_id = view.read_with(cx, |win, _| win.book_id.clone());
            if current_id != target_id {
                return;
            }
            let Ok(snapshot) = this.read_with(cx, |app, _| app.book_details_snapshot(&target_id))
            else {
                return;
            };
            if win_handle
                .update(cx, |_, window, cx| {
                    view.update(cx, |win, cx| {
                        win.sync_lookup_fields(snapshot, author, isbn, asin, window, cx);
                    });
                })
                .is_err()
            {
                let _ = this.update(cx, |app, _| {
                    app.book_window = None;
                    app.book_window_id = None;
                });
            }
        })
        .detach();
    }

    fn apply_book_metadata_edit_in_memory(
        &mut self,
        book_id: &str,
        edit: BookMetadataEdit,
    ) -> bool {
        let Some(book) = self.books.iter_mut().find(|book| {
            book.id == book_id
                && self.active.as_deref() != Some(book.id.as_str())
                && book.editable()
        }) else {
            return false;
        };
        let old_title = book.title.clone();
        let old_author = book.author.clone();
        let old_sort_title = book.sort_title.clone();
        let old_author_sort = book.author_sort.clone();
        let title_changed = old_title != edit.title;
        let author_changed = old_author != edit.author;
        let series_changed = book.series != edit.series || book.series_index != edit.series_index;
        let isbn_changed = book.isbn != edit.isbn;
        let asin_changed = book.asin != edit.asin;
        let effective_asin_changed = crate::engine::metadata::normalize_asin(&book.asin)
            != crate::engine::metadata::normalize_asin(&edit.asin);
        let next_sort_title = if title_changed
            && edit.sort_title == old_sort_title
            && crate::engine::metadata::is_default_sort_title(&old_title, &old_sort_title)
        {
            crate::engine::metadata::compute_sort_title(&edit.title)
        } else {
            edit.sort_title
        };
        let next_author_sort = if author_changed
            && edit.author_sort == old_author_sort
            && (old_author_sort.trim().is_empty()
                || old_author_sort.trim().eq_ignore_ascii_case(
                    &crate::engine::metadata::compute_author_sort(&old_author),
                )
                || old_author_sort
                    .trim()
                    .eq_ignore_ascii_case(old_author.trim()))
        {
            crate::engine::metadata::compute_author_sort(&edit.author)
        } else {
            edit.author_sort
        };
        let extra_meta_changed = book.description != edit.description
            || book.publisher != edit.publisher
            || book.pub_date != edit.pub_date
            || book.language != edit.language
            || book.tags != edit.tags
            || book.sort_title != next_sort_title
            || book.author_sort != next_author_sort;
        let output_meta_changed =
            title_changed || author_changed || series_changed || extra_meta_changed;
        if !(output_meta_changed || isbn_changed || asin_changed) {
            return false;
        }
        book.title = edit.title;
        if author_changed {
            book.author = edit.author;
            book.author_edited = true;
        }
        if series_changed {
            book.series = edit.series;
            book.series_index = edit.series_index;
            book.series_edited = true;
        }
        if isbn_changed {
            book.isbn = edit.isbn;
            book.isbn_edited = true;
            book.isbn_pending_lookup = true;
        }
        if asin_changed {
            book.asin = edit.asin;
            book.asin_edited = true;
        }
        book.description = edit.description;
        book.publisher = edit.publisher;
        book.pub_date = edit.pub_date;
        book.language = edit.language;
        book.tags = edit.tags;
        book.sort_title = next_sort_title;
        book.author_sort = next_author_sort;
        if output_meta_changed || effective_asin_changed {
            book.invalidate_output_on_edit();
        }
        true
    }

    pub(super) fn apply_book_metadata_edit_full(
        &mut self,
        book_id: &str,
        edit: BookMetadataEdit,
        persist_now: bool,
        cx: &mut Context<Self>,
    ) {
        let changed = self.apply_book_metadata_edit_in_memory(book_id, edit);
        let mut auto_lookup: Option<(String, String, String, String, String)> = None;
        if persist_now
            && let Some(book) = self.books.iter_mut().find(|book| {
                book.id == book_id
                    && self.active.as_deref() != Some(book.id.as_str())
                    && book.editable()
            })
            && book.isbn_pending_lookup
        {
            book.isbn_pending_lookup = false;
            if !book.lookup_pending
                && book.asin.trim().is_empty()
                && crate::engine::metadata::normalize_isbn(&book.isbn).is_some()
            {
                book.lookup_pending = true;
                book.manual_lookup = true;
                book.asin_edited = false;
                auto_lookup = Some((
                    book.id.clone(),
                    book.title.clone(),
                    book.author.clone(),
                    book.isbn.clone(),
                    book.asin.clone(),
                ));
            }
        }
        let lookup_triggered = auto_lookup.is_some();
        if let Some((id, title, author, isbn, asin)) = auto_lookup
            && !self.send(Request::LookupMetadata {
                id: id.clone(),
                title,
                author,
                isbn,
                asin,
            })
            && let Some(book) = self.books.iter_mut().find(|book| book.id == id)
        {
            book.lookup_pending = false;
            book.manual_lookup = false;
        }
        if changed {
            self.invalidate_book_caches();
            self.sync_preview_window(cx);
        }
        if persist_now {
            self.persist();
        }
        if lookup_triggered {
            self.sync_book_window(false, cx);
        }
        if changed || lookup_triggered {
            cx.notify();
        }
    }

    pub(super) fn update_book_overrides(
        &mut self,
        book_id: &str,
        mut overrides: BookOverrides,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref mut g) = overrides.comic_gamma_pct {
            *g = (*g).clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT);
        }
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            book.id == book_id
                && self.active.as_deref() != Some(book.id.as_str())
                && self.splitting_id.as_deref() != Some(book.id.as_str())
                && book.editable()
        }) {
            if book.overrides.pdf_mode != overrides.pdf_mode {
                overrides.pdf_reflow = None;
            }
            let is_pdf = book_is_pdf(book);
            let overrides_changed = book.overrides != overrides;
            if overrides_changed {
                book.overrides = overrides;
            }
            let mut kind_changed = false;
            if is_pdf {
                let effective = book.effective_pdf_mode(&self.settings);
                let next_kind = if effective == PdfMode::Comic {
                    "comic"
                } else {
                    "book"
                };
                if book.kind != next_kind {
                    book.kind = next_kind.into();
                    if effective != PdfMode::Comic {
                        book.direction = "ltr".into();
                    }
                    kind_changed = true;
                }
            }
            if overrides_changed || kind_changed {
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(crate) fn set_book_pdf_mode(
        &mut self,
        id: &str,
        mode: Option<PdfMode>,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            book.id == id
                && self.active.as_deref() != Some(book.id.as_str())
                && self.splitting_id.as_deref() != Some(book.id.as_str())
                && book.editable()
                && book_is_pdf(book)
        }) {
            let prev_mode = book.overrides.pdf_mode;
            let prev_reflow = book.overrides.pdf_reflow;
            book.overrides.pdf_mode = mode;
            book.overrides.pdf_reflow = None;
            let effective = book.effective_pdf_mode(&self.settings);
            let next_kind = if effective == PdfMode::Comic {
                "comic"
            } else {
                "book"
            };
            let kind_changed = book.kind != next_kind;
            if prev_mode != mode || prev_reflow.is_some() || kind_changed {
                book.kind = next_kind.into();
                if effective != PdfMode::Comic {
                    book.direction = "ltr".into();
                }
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window_for(Some(id), false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(super) fn set_book_comic_trim(
        &mut self,
        book_id: &str,
        trim_leading: usize,
        trim_trailing: usize,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            book.id == book_id
                && self.active.as_deref() != Some(book.id.as_str())
                && book.editable()
                && book.kind == "comic"
        }) {
            let (lead, trail) = if book.pages > 0 {
                let max_trim = book.pages.saturating_sub(1);
                let lead = trim_leading.min(max_trim);
                let trail = trim_trailing.min(max_trim.saturating_sub(lead));
                (lead, trail)
            } else {
                (trim_leading, trim_trailing)
            };
            if book.trim_leading_pages != lead || book.trim_trailing_pages != trail {
                book.trim_leading_pages = lead;
                book.trim_trailing_pages = trail;
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(super) fn set_book_comic_image_overrides(
        &mut self,
        book_id: &str,
        sharpen: Option<ComicSharpen>,
        gamma_pct: Option<u16>,
        cx: &mut Context<Self>,
    ) {
        let clamped_gamma = gamma_pct.map(|g| g.clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT));
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            book.id == book_id
                && self.active.as_deref() != Some(book.id.as_str())
                && book.editable()
                && book.kind == "comic"
        }) {
            if let Some(s) = sharpen
                && book.overrides.comic_sharpen != Some(s)
            {
                book.overrides.comic_sharpen = Some(s);
                changed = true;
            }
            if let Some(g) = clamped_gamma
                && book.overrides.comic_gamma_pct != Some(g)
            {
                book.overrides.comic_gamma_pct = Some(g);
                changed = true;
            }
            if changed {
                book.invalidate_output_on_edit();
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window_for(Some(book_id), false, cx);
            cx.notify();
        }
    }

    pub(crate) fn set_book_comic_clean_scans(
        &mut self,
        id: &str,
        clean_scans: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let desired = if clean_scans == self.settings.clean_scans {
            None
        } else {
            Some(clean_scans)
        };
        let Some(book) = self.books.iter_mut().find(|book| {
            book.id == id
                && book.kind == "comic"
                && book.editable()
                && self.active.as_deref() != Some(book.id.as_str())
                && self.splitting_id.as_deref() != Some(book.id.as_str())
        }) else {
            return false;
        };
        if book.overrides.clean_scans != desired {
            book.overrides.clean_scans = desired;
            book.invalidate_output_on_edit();
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window_for(Some(id), false, cx);
            cx.notify();
        }
        true
    }

    pub(crate) fn set_book_comic_one_bit_bw(
        &mut self,
        id: &str,
        one_bit_bw: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let desired = if one_bit_bw == self.settings.one_bit_bw {
            None
        } else {
            Some(one_bit_bw)
        };
        let Some(book) = self.books.iter_mut().find(|book| {
            book.id == id
                && book.kind == "comic"
                && book.editable()
                && self.active.as_deref() != Some(book.id.as_str())
                && self.splitting_id.as_deref() != Some(book.id.as_str())
        }) else {
            return false;
        };
        if book.overrides.one_bit_bw != desired {
            book.overrides.one_bit_bw = desired;
            book.invalidate_output_on_edit();
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window_for(Some(id), false, cx);
            cx.notify();
        }
        true
    }

    pub(crate) fn set_book_comic_auto_stitch_spreads(
        &mut self,
        id: &str,
        auto_stitch: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let desired = if auto_stitch == self.settings.auto_stitch_spreads {
            None
        } else {
            Some(auto_stitch)
        };
        let Some(book) = self.books.iter_mut().find(|book| {
            book.id == id
                && book.kind == "comic"
                && book.editable()
                && self.active.as_deref() != Some(book.id.as_str())
                && self.splitting_id.as_deref() != Some(book.id.as_str())
        }) else {
            return false;
        };
        if book.overrides.auto_stitch_spreads != desired {
            book.overrides.auto_stitch_spreads = desired;
            book.invalidate_output_on_edit();
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window_for(Some(id), false, cx);
            cx.notify();
        }
        true
    }

    pub(super) fn toggle_book_upgrade_replace(
        &mut self,
        book_id: &str,
        documents_path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(book) = self.books.iter_mut().find(|b| {
            b.id == book_id && b.editable() && self.active.as_deref() != Some(b.id.as_str())
        }) {
            if book.device_origin_path == documents_path {
                book.device_origin_path = None;
                self.notice = Some(format!(
                    "\"{}\" will be copied as a new KFX alongside the existing book.",
                    book.title
                ));
            } else {
                book.device_origin_path = documents_path;
                self.notice = Some(format!(
                    "\"{}\" will replace the older format on Kindle in-place (keeping .sdr progress).",
                    book.title
                ));
            }
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window_for(Some(book_id), false, cx);
            cx.notify();
        }
    }

    pub(super) fn set_comic_page_as_cover(
        &mut self,
        book_id: &str,
        page_index: usize,
        crop_to_kindle: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.engine_ready() {
            return false;
        }
        let target = self
            .books
            .iter()
            .find(|b| {
                b.id == book_id
                    && b.kind == "comic"
                    && b.editable()
                    && self.active.as_deref() != Some(b.id.as_str())
            })
            .map(|b| (b.id.clone(), b.source.clone()));
        if let Some((id, source)) = target {
            let sent = self.send(Request::SetComicPageAsCover {
                id,
                source,
                page_index,
                crop_to_kindle,
            });
            if sent {
                self.notice = Some(format!("Setting page {} as cover…", page_index + 1));
            }
            cx.notify();
            return sent;
        }
        false
    }

    pub(super) fn close_metadata_modal(&mut self) {
        self.metadata_modal = None;
        self.metadata_modal_subs.clear();
    }

    pub(super) fn close_bulk_modal(&mut self) {
        self.bulk_modal = None;
        self.bulk_modal_subs.clear();
    }

    pub(super) fn close_device_metadata_modal(&mut self) {
        self.device_meta_modal = None;
        self.device_meta_modal_subs.clear();
    }

    pub(super) fn close_auto_group_modal(&mut self) {
        self.auto_group_modal = None;
    }

    pub(super) fn close_pdoc_upgrade_modal(&mut self) {
        self.pdoc_upgrade_modal = None;
        self.pdoc_upgrade_modal_subs.clear();
    }

    pub(super) fn set_device_progress_filter(
        &mut self,
        filter: DeviceProgressFilter,
        cx: &mut Context<Self>,
    ) {
        if self.device_progress_filter != filter {
            self.device_progress_filter = filter;
            self.focused_row_index = None;
            self.selection_anchor = None;
            self.device_cache.invalidate();
            self.device_scroll.scroll_to_list_top();
            cx.notify();
        }
    }

    pub(super) fn clean_up_finished_device_books(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() || self.device_loading {
            return;
        }
        let finished: Vec<String> = self
            .device_books
            .iter()
            .filter(|e| e.is_finished)
            .map(device_entry_key)
            .collect();
        if finished.is_empty() {
            self.notice = Some("No finished books found on your Kindle.".into());
            cx.notify();
            return;
        }
        let count = finished.len();
        self.device_loading = true;
        if self.send(Request::CleanUpFinishedDeviceBooks {
            filenames: finished,
        }) {
            self.notice = Some(format!(
                "Backing up .sdr reading state & cleaning up {count} finished book{}…",
                if count == 1 { "" } else { "s" }
            ));
        } else {
            self.device_loading = false;
        }
        cx.notify();
    }

    pub(super) fn open_auto_group_modal(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() || self.device_loading {
            return;
        }
        let format = self.settings.series_title_format;
        let plan = crate::engine::auto_group::build_auto_group_plan(&self.device_books, format);
        self.close_metadata_modal();
        self.close_bulk_modal();
        self.close_device_metadata_modal();
        self.close_pdoc_upgrade_modal();
        self.command_palette.close_immediate();
        self.auto_group_modal = Some(AutoGroupModalState {
            plan,
            format,
            scroll_handle: ScrollHandle::new(),
        });
        cx.notify();
    }

    pub(super) fn apply_auto_group_modal(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.auto_group_modal.as_ref() else {
            return;
        };
        let patches = crate::engine::auto_group::collect_selected_patches(&modal.plan);
        if patches.is_empty() {
            return;
        }
        let count = patches.len();
        self.close_auto_group_modal();
        self.device_loading = true;
        if self.send(Request::UpdateDeviceBooksMetadataBatch { patches }) {
            self.notice = Some(format!(
                "Auto-grouping {count} book{} on your Kindle…",
                if count == 1 { "" } else { "s" }
            ));
        } else {
            self.device_loading = false;
        }
        cx.notify();
    }

    fn collect_pdoc_local_hints(&self) -> Vec<crate::engine::pdoc_upgrade::PdocLocalHint> {
        let mut hints = Vec::new();
        for book in &self.books {
            if let Some(asin) = crate::engine::metadata::normalize_asin(&book.asin) {
                hints.push(crate::engine::pdoc_upgrade::PdocLocalHint {
                    title: book.title.clone(),
                    author: book.author.clone(),
                    series: book.series.clone(),
                    series_index: book.series_index.clone(),
                    asin,
                    isbn: book.isbn.clone(),
                    publisher: book.publisher.clone(),
                    source_label: "Kindle Thing Queue".to_owned(),
                });
            }
        }
        for entry in &self.calibre_books {
            if let Some(asin) = entry
                .asin
                .as_deref()
                .and_then(crate::engine::metadata::normalize_asin)
            {
                hints.push(crate::engine::pdoc_upgrade::PdocLocalHint {
                    title: entry.title.clone(),
                    author: entry.author_display(),
                    series: entry.series.clone().unwrap_or_default(),
                    series_index: entry.series_index.clone().unwrap_or_default(),
                    asin,
                    isbn: entry.isbn.clone().unwrap_or_default(),
                    publisher: entry.publisher.clone().unwrap_or_default(),
                    source_label: "Calibre Library".to_owned(),
                });
            }
        }
        hints
    }

    pub(super) fn start_pdoc_to_ebok_upgrade(
        &mut self,
        target_paths: Option<Vec<String>>,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready()
            || self.active.is_some()
            || self.device_loading
            || self.pdoc_upgrade_scanning
        {
            return;
        }
        let eligible_count = self
            .device_books
            .iter()
            .filter(|entry| {
                if !crate::engine::pdoc_upgrade::is_pdoc_kfx_entry(entry) {
                    return false;
                }
                match target_paths.as_deref() {
                    Some(paths) => {
                        let key = device_entry_key(entry);
                        paths.iter().any(|p| {
                            p.eq_ignore_ascii_case(&key)
                                || p.eq_ignore_ascii_case(&entry.documents_path)
                                || p.eq_ignore_ascii_case(&entry.relative_path)
                                || p.eq_ignore_ascii_case(&entry.filename)
                        })
                    }
                    None => true,
                }
            })
            .count();
        if eligible_count == 0 {
            self.notice = Some("All DRM-free KFX books here are already EBOK.".into());
            cx.notify();
            return;
        }

        let books_light: Vec<crate::engine::device::RemoteBookEntry> = self
            .device_books
            .iter()
            .map(|b| {
                let mut cloned = b.clone();
                cloned.cover_jpeg = None;
                cloned
            })
            .collect();
        let local_hints = self.collect_pdoc_local_hints();
        self.pdoc_upgrade_req_gen = self.pdoc_upgrade_req_gen.wrapping_add(1);
        let request_id = self.pdoc_upgrade_req_gen;
        self.pdoc_upgrade_scanning = true;
        if self.send(Request::PreparePdocToEbokUpgrade {
            request_id,
            books: books_light,
            target_paths,
            local_hints,
        }) {
            self.notice = Some(format!(
                "Matching Kindle ASINs for {eligible_count} PDOC {}…",
                if eligible_count == 1 { "book" } else { "books" }
            ));
        } else {
            self.pdoc_upgrade_scanning = false;
        }
        cx.notify();
    }

    pub(super) fn start_pdoc_to_ebok_upgrade_selected(&mut self, cx: &mut Context<Self>) {
        if self.selected_device_paths.is_empty() {
            return;
        }
        let targets: Vec<String> = self
            .device_books
            .iter()
            .filter(|e| {
                self.selected_device_paths.contains(&device_entry_key(e))
                    && crate::engine::pdoc_upgrade::is_pdoc_kfx_entry(e)
            })
            .map(device_entry_key)
            .collect();
        if targets.is_empty() {
            self.notice = Some("None of the selected books are DRM-free PDOC KFX files.".into());
            cx.notify();
            return;
        }
        self.start_pdoc_to_ebok_upgrade(Some(targets), cx);
    }

    pub(super) fn open_pdoc_upgrade_modal(
        &mut self,
        plan: crate::engine::pdoc_upgrade::PdocUpgradePlan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut asin_inputs = Vec::with_capacity(plan.items.len());
        let mut subs = Vec::with_capacity(plan.items.len());
        for (ix, item) in plan.items.iter().enumerate() {
            let initial = item.proposed_asin.clone().unwrap_or_default();
            let input = cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder("B0… or Amazon URL");
                if !initial.is_empty() {
                    state.set_value(initial, window, cx);
                }
                state
            });
            subs.push(cx.subscribe_in(
                &input,
                window,
                move |this, entity, ev: &InputEvent, _window, cx| {
                    if matches!(ev, InputEvent::Change) {
                        let raw = entity.read(cx).value().to_string();
                        if let Some(modal) = this.pdoc_upgrade_modal.as_mut() {
                            crate::engine::pdoc_upgrade::apply_manual_asin_override(
                                &mut modal.plan,
                                ix,
                                &raw,
                            );
                            cx.notify();
                        }
                    }
                },
            ));
            asin_inputs.push(input);
        }

        self.close_metadata_modal();
        self.close_bulk_modal();
        self.close_device_metadata_modal();
        self.close_auto_group_modal();
        self.close_pdoc_upgrade_modal();
        self.command_palette.close_immediate();
        self.pdoc_upgrade_modal_subs = subs;
        self.pdoc_upgrade_modal = Some(PdocUpgradeModalState {
            plan,
            asin_inputs,
            scroll_handle: ScrollHandle::new(),
        });
        cx.notify();
    }

    pub(super) fn apply_pdoc_upgrade_modal(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.pdoc_upgrade_modal.as_ref() else {
            return;
        };
        let patches = crate::engine::pdoc_upgrade::collect_selected_pdoc_patches(&modal.plan);
        if patches.is_empty() {
            return;
        }
        let count = patches.len();
        self.close_pdoc_upgrade_modal();
        self.device_loading = true;
        if self.send(Request::UpdateDeviceBooksMetadataBatch { patches }) {
            self.notice = Some(format!(
                "Upgrading {count} PDOC {} to EBOK & refreshing cover thumbnails…",
                if count == 1 { "book" } else { "books" }
            ));
        } else {
            self.device_loading = false;
        }
        cx.notify();
    }

    pub(super) fn pick_swap_device_cover(
        &mut self,
        documents_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() || self.active.is_some() || self.device_loading {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            let rx = crate::platform::prompt_for_filtered_files(
                "Choose Cover",
                false,
                crate::platform::SUPPORTED_COVER_SUFFIXES,
            );
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Some(paths)) = rx.recv().await
                    && let Some(path) = paths.into_iter().next()
                {
                    let _ = this.update(cx, |view, cx| {
                        view.swap_device_book_cover_from_path(documents_path, path, cx);
                    });
                }
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let picker = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("Choose Cover".into()),
            });
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Ok(Some(paths))) = picker.await
                    && let Some(path) = paths.into_iter().next()
                {
                    let _ = this.update(cx, |view, cx| {
                        view.swap_device_book_cover_from_path(documents_path, path, cx);
                    });
                }
            })
            .detach();
        }
    }

    fn swap_device_book_cover_from_path(
        &mut self,
        documents_path: String,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() || self.active.is_some() || self.device_loading {
            return;
        }
        self.device_loading = true;
        self.notice = Some("Reading cover image…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let read_res = cx
                .background_executor()
                .spawn(async move { std::fs::read(&path) })
                .await;
            let _ = this.update(cx, |app, cx| match read_res {
                Ok(cover_bytes) => {
                    if app.send(Request::SwapDeviceBookCover {
                        documents_path,
                        cover_bytes,
                    }) {
                        app.notice =
                            Some("Swapping cover & lockscreen thumbnail on Kindle…".into());
                    } else {
                        app.device_loading = false;
                    }
                    cx.notify();
                }
                Err(err) => {
                    app.device_loading = false;
                    app.notice = Some(format!("Couldn't read cover image: {err}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn sync_kindle_model_select(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = KindleModel::all()
            .iter()
            .position(|&m| m == self.settings.kindle_model)
        {
            self.kindle_model_select.update(cx, |sel, cx| {
                sel.set_selected_index(Some(IndexPath::default().row(row)), window, cx);
            });
        }
    }

    pub(super) fn save_current_kindle_profile(&mut self, cx: &mut Context<Self>) {
        let Some(serial) = self.device_serial.clone() else {
            self.notice = Some("Connect a Kindle over USB to save a device profile.".into());
            cx.notify();
            return;
        };
        let label = self
            .detected_kindle_model
            .filter(|m| *m != KindleModel::Auto)
            .map(|m| m.label().to_owned())
            .unwrap_or_else(|| self.device_name.clone());
        if let Some(profile) =
            self.settings
                .upsert_profile_from_current(&serial, &label, self.detected_kindle_model)
        {
            self.active_profile_name = Some(profile.display_name.clone());
            self.persist_settings();
            self.notice = Some(format!(
                "Saved Kindle profile \"{}\" — settings will auto-switch whenever this Kindle connects.",
                profile.display_name
            ));
            cx.notify();
        }
    }

    pub(super) fn apply_saved_kindle_profile(
        &mut self,
        serial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(name) = self.settings.apply_device_profile(serial) {
            self.active_profile_name = Some(name.clone());
            self.sync_kindle_model_select(window, cx);
            self.persist_settings();
            self.invalidate_ready_comics();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            self.notice = Some(format!("Applied Kindle profile \"{name}\"."));
            cx.notify();
        }
    }

    pub(super) fn delete_saved_kindle_profile(&mut self, id: &str, cx: &mut Context<Self>) {
        let deleted_matches_active = self
            .settings
            .device_profiles
            .iter()
            .find(|p| p.id == id)
            .is_some_and(|p| {
                self.device_serial
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(&p.serial))
            });
        if self.settings.delete_device_profile(id) {
            if deleted_matches_active {
                self.active_profile_name = None;
            }
            self.persist_settings();
            self.notice = Some("Deleted Kindle device profile.".into());
            cx.notify();
        }
    }

    pub(super) fn open_device_metadata_modal_for(
        &mut self,
        targets: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if targets.is_empty()
            || !self.engine_ready()
            || self.active.is_some()
            || self.device_loading
        {
            return;
        }
        let matched: Vec<&crate::engine::device::RemoteBookEntry> = self
            .device_books
            .iter()
            .filter(|entry| {
                let key = device_entry_key(entry);
                targets.iter().any(|t| {
                    t.eq_ignore_ascii_case(&key)
                        || t.eq_ignore_ascii_case(&entry.documents_path)
                        || t.eq_ignore_ascii_case(&entry.relative_path)
                        || t.eq_ignore_ascii_case(&entry.filename)
                })
            })
            .collect();
        if matched.is_empty() {
            return;
        }

        let ordered_targets: Vec<String> = matched.iter().map(|e| device_entry_key(e)).collect();
        let is_single = matched.len() == 1;
        let mut kfx_editable_count = 0usize;
        let mut non_kfx_count = 0usize;
        let mut drm_count = 0usize;
        for entry in &matched {
            if entry.is_drm_protected {
                drm_count += 1;
            } else if !entry.format.eq_ignore_ascii_case("KFX") {
                non_kfx_count += 1;
            } else {
                kfx_editable_count += 1;
            }
        }

        let shared_str = |f: fn(&crate::engine::device::RemoteBookEntry) -> &str| -> String {
            let first = f(matched[0]).trim();
            if !first.is_empty() && matched.iter().all(|e| f(e).trim() == first) {
                first.to_owned()
            } else {
                String::new()
            }
        };

        let init_title = if is_single {
            matched[0].title.clone()
        } else {
            String::new()
        };
        let init_author = shared_str(|e| &e.author);
        let init_series = shared_str(|e| &e.series);
        let init_series_idx = if is_single {
            matched[0].series_index.clone()
        } else {
            String::new()
        };
        let init_tags = if is_single {
            matched[0].tags.join(", ")
        } else {
            let first = matched[0].tags.join(", ");
            if !first.is_empty() && matched.iter().all(|e| e.tags.join(", ") == first) {
                first
            } else {
                String::new()
            }
        };
        let init_publisher = shared_str(|e| &e.publisher);
        let init_language = shared_str(|e| &e.language);
        let init_asin = if is_single {
            matched[0].asin.clone().unwrap_or_default()
        } else {
            String::new()
        };

        let make_input = |val: String,
                          placeholder: &'static str,
                          window: &mut Window,
                          cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder(placeholder);
                if !val.is_empty() {
                    state.set_value(val, window, cx);
                }
                state
            })
        };

        let title_input = make_input(init_title, "Book title", window, cx);
        let author_input = make_input(init_author, "Author (use ; for multiple)", window, cx);
        let series_input = make_input(
            init_series,
            "Series name (leave blank to clear)",
            window,
            cx,
        );
        let series_index_input = make_input(init_series_idx, "#", window, cx);
        let tags_input = make_input(init_tags, "e.g. Manga, Sci-Fi, Favorites", window, cx);
        let publisher_input = make_input(init_publisher, "Publisher", window, cx);
        let language_input = make_input(init_language, "en", window, cx);
        let asin_input = make_input(init_asin, "B0… (leave blank for PDOC)", window, cx);

        let mut subs = Vec::new();
        for input in [
            &title_input,
            &author_input,
            &series_input,
            &series_index_input,
            &tags_input,
            &publisher_input,
            &language_input,
            &asin_input,
        ] {
            subs.push(
                cx.subscribe_in(input, window, |this, _, ev: &InputEvent, window, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. }) {
                        this.apply_device_metadata_modal(cx);
                        this.focus.focus(window, cx);
                    }
                }),
            );
        }

        if is_single {
            title_input.update(cx, |input, cx| input.focus(window, cx));
        } else {
            series_input.update(cx, |input, cx| input.focus(window, cx));
        }

        self.close_metadata_modal();
        self.close_bulk_modal();
        self.close_device_metadata_modal();
        self.close_auto_group_modal();
        self.close_pdoc_upgrade_modal();
        self.command_palette.close_immediate();
        self.device_meta_modal_subs = subs;
        self.device_meta_modal = Some(DeviceMetadataModalState {
            targets: ordered_targets,
            kfx_editable_count,
            non_kfx_count,
            drm_count,
            is_single,
            apply_title: is_single,
            apply_author: is_single,
            apply_series: true,
            apply_tags: is_single,
            apply_publisher: false,
            apply_language: false,
            apply_asin: false,
            auto_number_series: !is_single && kfx_editable_count > 1,
            start_index: 1,
            series_title_format: self.settings.series_title_format,
            organize_folders: false,
            folder_layout: self.settings.device_folder_layout,
            title_input,
            author_input,
            series_input,
            series_index_input,
            tags_input,
            publisher_input,
            language_input,
            asin_input,
        });
        cx.notify();
    }

    pub(super) fn open_device_metadata_modal_for_selected(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets: Vec<String> = self
            .device_books
            .iter()
            .map(device_entry_key)
            .filter(|k| self.selected_device_paths.contains(k))
            .collect();
        self.open_device_metadata_modal_for(targets, window, cx);
    }

    pub(super) fn apply_device_metadata_modal(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.device_meta_modal.as_ref() else {
            return;
        };
        if modal.kfx_editable_count == 0 || !modal.has_any_change() {
            return;
        }
        let mut patch = crate::engine::kfx::KfxMetadataPatch::default();
        if modal.is_single && modal.apply_title {
            let val = modal.title_input.read(cx).value().trim().to_owned();
            if !val.is_empty() {
                patch.title = Some(val);
            }
        }
        if modal.apply_author {
            patch.author = Some(modal.author_input.read(cx).value().trim().to_owned());
        }
        if modal.apply_series {
            patch.series = Some(modal.series_input.read(cx).value().trim().to_owned());
            if modal.is_single {
                patch.series_index =
                    Some(modal.series_index_input.read(cx).value().trim().to_owned());
            }
            patch.series_title_format = Some(modal.series_title_format);
        } else if modal.auto_number_series {
            patch.series_title_format = Some(modal.series_title_format);
        }
        if modal.apply_tags {
            let raw = modal.tags_input.read(cx).value();
            let tags: Vec<String> = raw
                .split([',', ';'])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            patch.tags = Some(tags);
        }
        if modal.apply_publisher {
            patch.publisher = Some(modal.publisher_input.read(cx).value().trim().to_owned());
        }
        if modal.apply_language {
            let raw = modal.language_input.read(cx).value();
            let code = components::canonical_language_code(&raw);
            patch.language = Some(code);
        }
        if modal.is_single && modal.apply_asin {
            patch.asin = Some(modal.asin_input.read(cx).value().trim().to_owned());
        }

        let options = crate::engine::device::DeviceMetadataUpdateOptions {
            targets: modal.targets.clone(),
            patch,
            auto_number_series: !modal.is_single && modal.auto_number_series,
            start_index: modal.start_index.max(1),
            organize_folder_layout: modal.organize_folders.then_some(modal.folder_layout),
        };
        let count = modal.kfx_editable_count;
        self.close_device_metadata_modal();
        self.device_loading = true;
        if self.send(Request::UpdateDeviceBooksMetadata { options }) {
            self.notice = Some(format!(
                "Updating metadata on {count} book{} on your Kindle…",
                if count == 1 { "" } else { "s" }
            ));
        } else {
            self.device_loading = false;
        }
        cx.notify();
    }

    pub(super) fn reprocess_device_books(&mut self, targets: Vec<String>, cx: &mut Context<Self>) {
        if targets.is_empty()
            || !self.engine_ready()
            || self.active.is_some()
            || self.device_loading
        {
            return;
        }
        let count = targets.len();
        self.device_loading = true;
        if self.send(Request::PullDeviceBooksForReprocess { targets }) {
            self.notice = Some(format!(
                "Pulling {count} book{} from your Kindle for reprocessing…",
                if count == 1 { "" } else { "s" }
            ));
        } else {
            self.device_loading = false;
        }
        cx.notify();
    }

    pub(super) fn bulk_reprocess_selected_device_books(&mut self, cx: &mut Context<Self>) {
        let targets: Vec<String> = self
            .device_books
            .iter()
            .filter(|entry| is_device_book_reprocessable(entry))
            .map(device_entry_key)
            .filter(|k| self.selected_device_paths.contains(k))
            .collect();
        self.selected_device_paths.clear();
        self.selection_anchor = None;
        self.focused_row_index = None;
        self.reprocess_device_books(targets, cx);
    }

    pub(super) fn reprocess_all_device_books(&mut self, cx: &mut Context<Self>) {
        let targets: Vec<String> = self
            .device_books
            .iter()
            .filter(|entry| is_device_book_reprocessable(entry))
            .map(device_entry_key)
            .collect();
        self.selected_device_paths.clear();
        self.selection_anchor = None;
        self.focused_row_index = None;
        self.reprocess_device_books(targets, cx);
    }

    pub(super) fn open_metadata_match_modal(
        &mut self,
        book_id: &str,
        start_on_covers: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() || !self.is_book_editable_now(book_id) {
            return;
        }
        let target_id = book_id.to_owned();
        let main_window = self.main_window;
        cx.spawn(async move |this, cx| {
            let _ = main_window.update(cx, |_, window, cx| {
                let _ = this.update(cx, |app, cx| {
                    app.open_metadata_match_modal_in(&target_id, start_on_covers, window, cx);
                });
                window.activate_window();
            });
        })
        .detach();
    }

    pub(super) fn open_metadata_match_modal_in(
        &mut self,
        book_id: &str,
        start_on_covers: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() {
            return;
        }
        let Some(book) = self
            .books
            .iter()
            .find(|b| {
                b.id == book_id && b.editable() && self.active.as_deref() != Some(b.id.as_str())
            })
            .cloned()
        else {
            return;
        };
        self.command_palette.close_immediate();
        self.close_bulk_modal();
        let state = MetadataMatchModalState::new(&book, start_on_covers, window, cx);
        let mut subs = Vec::with_capacity(3);
        for input in [&state.title_input, &state.author_input, &state.isbn_input] {
            subs.push(cx.subscribe_in(input, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.trigger_metadata_modal_search(cx);
                }
            }));
        }
        self.metadata_modal_subs = subs;
        self.metadata_modal = Some(state);
        self.trigger_metadata_modal_search(cx);
    }

    pub(super) fn trigger_metadata_modal_search(&mut self, cx: &mut Context<Self>) {
        let Some((book_id, is_comic, tab, title, author, isbn)) =
            self.metadata_modal.as_ref().map(|m| {
                (
                    m.book_id.clone(),
                    m.is_comic,
                    m.active_tab,
                    m.title_input.read(cx).value().trim().to_owned(),
                    m.author_input.read(cx).value().trim().to_owned(),
                    m.isbn_input.read(cx).value().trim().to_owned(),
                )
            })
        else {
            return;
        };
        if !self.engine_ready() {
            if let Some(m) = self.metadata_modal.as_mut() {
                m.loading_meta = false;
                m.loading_covers = false;
            }
            cx.notify();
            return;
        }
        match tab {
            MetadataModalTab::Metadata => {
                self.meta_search_gen = self.meta_search_gen.wrapping_add(1);
                let search_id = self.meta_search_gen;
                if let Some(m) = self.metadata_modal.as_mut() {
                    m.loading_meta = true;
                }
                let sent = self.send(Request::SearchMetadata {
                    id: book_id,
                    search_id,
                    query: crate::engine::metadata::MetadataSearchQuery {
                        title,
                        author,
                        isbn,
                        is_comic,
                    },
                });
                if !sent && let Some(m) = self.metadata_modal.as_mut() {
                    m.loading_meta = false;
                }
            }
            MetadataModalTab::Covers => {
                self.cover_search_gen = self.cover_search_gen.wrapping_add(1);
                let search_id = self.cover_search_gen;
                if let Some(m) = self.metadata_modal.as_mut() {
                    m.loading_covers = true;
                }
                let sent = self.send(Request::FetchCoverCandidates {
                    id: book_id,
                    search_id,
                    title,
                    author,
                    isbn,
                    is_comic,
                });
                if !sent && let Some(m) = self.metadata_modal.as_mut() {
                    m.loading_covers = false;
                }
            }
        }
        cx.notify();
    }

    pub(super) fn switch_metadata_modal_tab(
        &mut self,
        tab: MetadataModalTab,
        cx: &mut Context<Self>,
    ) {
        let Some(modal) = self.metadata_modal.as_mut() else {
            return;
        };
        if modal.active_tab == tab {
            return;
        }
        modal.active_tab = tab;
        let should_search = match tab {
            MetadataModalTab::Covers => modal.cover_candidates.is_empty() && !modal.loading_covers,
            MetadataModalTab::Metadata => modal.candidates.is_empty() && !modal.loading_meta,
        };
        if should_search {
            self.trigger_metadata_modal_search(cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn apply_metadata_modal_selection(&mut self, cx: &mut Context<Self>) {
        let Some((book_id, candidate, fields, crop_to_kindle)) =
            self.metadata_modal.as_ref().and_then(|modal| {
                modal.selected().cloned().map(|cand| {
                    (
                        modal.book_id.clone(),
                        cand,
                        modal.fields.clone(),
                        modal.crop_cover_to_kindle,
                    )
                })
            })
        else {
            return;
        };
        let cover_url = if let Some(book) = self.books.iter_mut().find(|b| {
            b.id == book_id && b.editable() && self.active.as_deref() != Some(b.id.as_str())
        }) {
            apply_candidate_to_book(book, &candidate, &fields)
        } else {
            self.close_metadata_modal();
            cx.notify();
            return;
        };
        self.close_metadata_modal();
        self.invalidate_book_caches();
        self.persist();
        self.sync_book_window_for(Some(&book_id), true, cx);
        self.sync_preview_window(cx);
        if let Some(url) = cover_url
            && self.engine_ready()
        {
            if self.send(Request::ApplyCoverUrl {
                id: book_id,
                url,
                crop_to_kindle,
            }) {
                self.notice = Some("Metadata applied · downloading matched cover…".into());
            }
        } else {
            self.notice = Some("Metadata applied.".into());
        }
        cx.notify();
    }

    pub(super) fn apply_cover_url_for_book(
        &mut self,
        book_id: &str,
        url: String,
        crop_to_kindle: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() || !self.is_book_editable_now(book_id) {
            return;
        }
        self.close_metadata_modal();
        if self.send(Request::ApplyCoverUrl {
            id: book_id.to_owned(),
            url,
            crop_to_kindle,
        }) {
            self.notice = Some("Downloading cover…".into());
        }
        cx.notify();
    }

    pub(super) fn crop_book_cover_to_kindle(&mut self, book_id: &str, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        let cover_path = self
            .books
            .iter()
            .find(|b| {
                b.id == book_id && b.editable() && self.active.as_deref() != Some(b.id.as_str())
            })
            .and_then(|b| {
                b.custom_cover
                    .as_ref()
                    .filter(|p| p.is_file())
                    .or_else(|| b.cover.as_ref().filter(|p| p.is_file()))
                    .cloned()
            });
        let Some(path) = cover_path else {
            self.notice = Some("This book doesn't have a cover image to crop.".into());
            cx.notify();
            return;
        };
        let id = book_id.to_owned();
        self.notice = Some("Cropping cover to Kindle 2:3 ratio…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let read_res = cx
                .background_executor()
                .spawn(async move { std::fs::read(&path) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if !app.is_book_editable_now(&id) {
                    return;
                }
                match read_res {
                    Ok(bytes) if !bytes.is_empty() => {
                        app.send(Request::ApplyCoverBytes {
                            id,
                            bytes,
                            crop_to_kindle: true,
                        });
                        cx.notify();
                    }
                    Ok(_) => {
                        app.notice = Some("The cover file is empty.".into());
                        cx.notify();
                    }
                    Err(err) => {
                        app.notice = Some(format!("Couldn't read cover image: {err}"));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn apply_clipboard_cover_payload(
        &mut self,
        id: String,
        payload: crate::platform::ClipboardPayload,
        cx: &mut Context<Self>,
    ) {
        if !self.is_book_editable_now(&id) {
            return;
        }
        match payload {
            crate::platform::ClipboardPayload::ImageBytes(bytes) => {
                if self.send(Request::ApplyCoverBytes {
                    id,
                    bytes,
                    crop_to_kindle: true,
                }) {
                    self.notice = Some("Applying cover image from clipboard…".into());
                }
                cx.notify();
            }
            crate::platform::ClipboardPayload::Files(paths) => {
                if let Some(path) = paths
                    .into_iter()
                    .find(|p| p.is_file() && is_cover_image_path(p))
                {
                    self.apply_custom_cover(&id, path, cx);
                } else {
                    self.notice = Some("Clipboard does not contain an image or image URL.".into());
                    cx.notify();
                }
            }
            crate::platform::ClipboardPayload::Url(url) => {
                if self.send(Request::ApplyCoverUrl {
                    id,
                    url,
                    crop_to_kindle: true,
                }) {
                    self.notice = Some("Downloading cover image from clipboard URL…".into());
                }
                cx.notify();
            }
            crate::platform::ClipboardPayload::Empty => {
                self.notice = Some("Clipboard does not contain an image or image URL.".into());
                cx.notify();
            }
        }
    }

    pub(super) fn paste_cover_for_book(&mut self, book_id: &str, cx: &mut Context<Self>) {
        if !self.engine_ready() || !self.is_book_editable_now(book_id) {
            return;
        }
        let id = book_id.to_owned();
        if !crate::platform::read_system_clipboard_needs_background() {
            let payload = crate::platform::read_system_clipboard();
            self.apply_clipboard_cover_payload(id, payload, cx);
            return;
        }
        cx.spawn(async move |this, cx| {
            let payload = cx
                .background_executor()
                .spawn(async move { crate::platform::read_system_clipboard() })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.apply_clipboard_cover_payload(id, payload, cx);
            });
        })
        .detach();
    }

    pub(super) fn write_metadata_sidecar(&mut self, book_id: &str, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        let target = self
            .books
            .iter()
            .find(|b| b.id == book_id && !b.kind.is_empty())
            .map(|book| {
                let meta = crate::engine::metadata::SidecarMetadata {
                    title: book.title.clone(),
                    author: book.author.clone(),
                    series: book.series.clone(),
                    series_index: book.series_index.clone(),
                    isbn: book.isbn.clone(),
                    asin: book.asin.clone(),
                    description: book.description.clone(),
                    publisher: book.publisher.clone(),
                    pub_date: book.pub_date.clone(),
                    language: book.language.clone(),
                    tags: book.tags.clone(),
                    sort_title: book.sort_title.clone(),
                    author_sort: book.author_sort.clone(),
                    direction: book.direction.clone(),
                };
                (
                    book.id.clone(),
                    book.source.clone(),
                    book.kind == "comic",
                    meta,
                )
            });
        if let Some((id, source, is_comic, meta)) = target {
            if self.send(Request::WriteMetadataSidecar {
                id,
                source,
                is_comic,
                meta,
            }) {
                self.notice = Some("Saving metadata sidecar…".into());
            }
            cx.notify();
        }
    }

    pub(super) fn split_comic_volume(
        &mut self,
        book_id: &str,
        mode: crate::engine::splitter::SplitMode,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() || self.active.is_some() || self.splitting_id.is_some() {
            return;
        }
        let target = self
            .books
            .iter()
            .find(|b| b.id == book_id && b.kind == "comic" && b.editable())
            .map(|book| {
                let dest_dir = book
                    .source
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| self.root.join("splits"));
                let raw_name = if !book.title.trim().is_empty() {
                    book.title.trim().to_owned()
                } else {
                    book.source
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Comic")
                        .to_owned()
                };
                let base_name = sanitize_file_base_name(&raw_name);
                (
                    book.id.clone(),
                    book.source.clone(),
                    dest_dir,
                    base_name,
                    book.trim_leading_pages,
                    book.trim_trailing_pages,
                )
            });
        if let Some((id, source, dest_dir, base_name, trim_leading, trim_trailing)) = target {
            if self.send(Request::SplitComicVolume {
                id: id.clone(),
                source,
                dest_dir,
                base_name,
                mode,
                trim_leading,
                trim_trailing,
            }) {
                self.splitting_id = Some(id);
                self.notice = Some("Splitting comic volume…".into());
                self.sync_book_window(false, cx);
            }
            cx.notify();
        }
    }

    pub(super) fn inspect_book_toc(&mut self, book_id: &str, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.book_toc_loading.contains(book_id) {
            return;
        }
        let Some(source) = self
            .books
            .iter()
            .find(|b| b.id == book_id)
            .map(|b| b.source.clone())
        else {
            return;
        };
        self.book_toc_loading.insert(book_id.to_owned());
        if !self.send(Request::InspectBookToc {
            id: book_id.to_owned(),
            source,
        }) {
            self.book_toc_loading.remove(book_id);
        }
        self.sync_book_window_for(Some(book_id), false, cx);
        cx.notify();
    }

    pub(super) fn open_live_typography_preview_for_book(
        &mut self,
        book_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some((preset_id, assign_to_book_id)) =
            self.books.iter().find(|b| b.id == book_id).map(|book| {
                let preset_id = book.typography_preset_id.clone();
                let assign = if preset_id.is_none()
                    && book.editable()
                    && book.kind != "comic"
                    && self.active.as_deref() != Some(book.id.as_str())
                {
                    Some(book.id.clone())
                } else {
                    None
                };
                (preset_id, assign)
            })
        else {
            return;
        };
        if let Some((_, cached_excerpt)) = self.book_toc_cache.get(book_id).cloned() {
            self.pending_live_preview_book_id = None;
            self.open_preset_editor_window_with_excerpt(
                preset_id,
                assign_to_book_id,
                cached_excerpt,
                cx,
            );
        } else {
            self.pending_live_preview_book_id = Some(book_id.to_owned());
            self.open_preset_editor_window_with_excerpt(preset_id, assign_to_book_id, None, cx);
            self.inspect_book_toc(book_id, cx);
        }
    }

    pub(super) fn cancel_active_job(&mut self, cx: &mut Context<Self>) {
        if let Some(active_id) = self.active.clone() {
            if self.cancelling_id.as_deref() == Some(active_id.as_str()) {
                return;
            }
            self.cancelling_id = Some(active_id.clone());
            self.running = false;
            let cleared_pending = self.pending.len();
            self.pending.clear();
            self.batch_total = self.batch_total.saturating_sub(cleared_pending);
            if let Some(book) = self.books.iter_mut().find(|b| b.id == active_id) {
                book.message = "Cancelling…".into();
            }
            if !self.send(Request::Cancel { id: active_id }) {
                self.cancelling_id = None;
            }
            self.sync_book_window(false, cx);
            cx.notify();
        } else if let Some(split_id) = self.splitting_id.clone() {
            if self.cancelling_id.as_deref() == Some(split_id.as_str()) {
                return;
            }
            self.cancelling_id = Some(split_id.clone());
            if !self.send(Request::Cancel { id: split_id }) {
                self.cancelling_id = None;
            }
            cx.notify();
        }
    }

    fn is_book_editable_now(&self, id: &str) -> bool {
        self.active.as_deref() != Some(id)
            && self.splitting_id.as_deref() != Some(id)
            && self
                .books
                .iter()
                .find(|b| b.id == id)
                .is_some_and(Book::editable)
    }

    pub(super) fn lookup_book_metadata(&mut self, book_id: &str, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        let target = self
            .books
            .iter_mut()
            .find(|book| {
                book.id == book_id
                    && self.active.as_deref() != Some(book.id.as_str())
                    && book.editable()
                    && !book.lookup_pending
            })
            .map(|book| {
                book.lookup_pending = true;
                book.manual_lookup = true;
                book.isbn_pending_lookup = false;
                if book.author.trim().is_empty() {
                    book.author_edited = false;
                }
                if book.isbn.trim().is_empty() {
                    book.isbn_edited = false;
                }
                if book.asin.trim().is_empty() {
                    book.asin_edited = false;
                }
                (
                    book.id.clone(),
                    book.title.clone(),
                    book.author.clone(),
                    book.isbn.clone(),
                    book.asin.clone(),
                )
            });
        if let Some((id, title, author, isbn, asin)) = target {
            if !self.send(Request::LookupMetadata {
                id: id.clone(),
                title,
                author,
                isbn,
                asin,
            }) && let Some(book) = self.books.iter_mut().find(|book| book.id == id)
            {
                book.lookup_pending = false;
                book.manual_lookup = false;
            }
            self.sync_book_window(false, cx);
            cx.notify();
        }
    }

    pub(super) fn assign_book_typography_preset(
        &mut self,
        book_id: &str,
        preset_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let valid_preset = preset_id.filter(|pid| self.settings.preset_by_id(pid).is_some());
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|b| {
            b.id == book_id
                && self.active.as_deref() != Some(b.id.as_str())
                && b.editable()
                && b.kind != "comic"
        }) && book.typography_preset_id != valid_preset
        {
            book.typography_preset_id = valid_preset;
            book.invalidate_output_on_edit();
            changed = true;
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(super) fn set_book_direction(
        &mut self,
        book_id: &str,
        direction: &str,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            book.id == book_id
                && self.active.as_deref() != Some(book.id.as_str())
                && book.editable()
        }) && book.direction != direction
        {
            book.direction = direction.into();
            book.invalidate_output_on_edit();
            changed = true;
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(super) fn toggle_book_compression(&mut self, book_id: &str, cx: &mut Context<Self>) {
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            book.id == book_id
                && self.active.as_deref() != Some(book.id.as_str())
                && book.editable()
        }) {
            book.compress = !book.compress;
            book.invalidate_output_on_edit();
            changed = true;
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(super) fn retry_book(&mut self, identity: &str, cx: &mut Context<Self>) {
        if self.active.is_some() || !self.engine_ready() {
            return;
        }
        let inspect_target = {
            let Some(book) = self.books.iter_mut().find(|book| book.id == identity) else {
                return;
            };
            if book.kind.is_empty() {
                book.status = Status::Inspecting;
                book.progress = 0.0;
                book.message = "Reading book details".into();
                Some(book.source.clone())
            } else {
                None
            }
        };
        if let Some(source) = inspect_target {
            self.enqueue_inspect(identity.to_owned(), source);
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            cx.notify();
        } else {
            let has_output = self
                .books
                .iter()
                .find(|book| book.id == identity)
                .is_some_and(|book| book.output.is_some());
            self.pending = VecDeque::from([identity.to_owned()]);
            self.batch_total = 1;
            self.batch_completed = 0;
            self.copy_mode = self.copy_mode || has_output;
            self.running = true;
            self.dispatch_next(cx);
        }
    }

    fn start_batch(&mut self, copy: bool, cx: &mut Context<Self>) {
        if self.active.is_some() || !self.engine_ready() {
            return;
        }
        let pending: VecDeque<String> = self
            .books
            .iter()
            .filter(|book| {
                !book.kind.is_empty()
                    && matches!(book.status, Status::Queued | Status::Failed | Status::Ready)
                    && (copy || book.status != Status::Ready)
            })
            .map(|book| book.id.clone())
            .collect();
        if pending.is_empty() {
            return;
        }
        self.copy_mode = copy;
        self.notice = None;
        self.pending = pending;
        self.batch_total = self.pending.len();
        self.batch_completed = 0;
        self.running = true;
        self.dispatch_next(cx);
    }

    fn dispatch_next(&mut self, cx: &mut Context<Self>) {
        if self.active.is_some() {
            return;
        }
        self.cancelling_id = None;
        if !self.running {
            self.batch_total = 0;
            self.batch_completed = 0;
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
            return;
        }
        while let Some(identity) = self.pending.pop_front() {
            let job = {
                let Some(book) = self.books.iter_mut().find(|book| book.id == identity) else {
                    continue;
                };
                if book.title.trim().is_empty() {
                    book.status = Status::Failed;
                    book.progress = 0.0;
                    book.message = "Add a title before converting.".into();
                    self.batch_completed = self.batch_completed.saturating_add(1);
                    continue;
                }
                book.status = Status::Converting;
                book.progress = 0.01;
                book.message = "Starting conversion".into();
                book.to_convert_job_for_model(&self.settings, self.detected_kindle_model)
            };
            let request = Request::Run {
                job,
                copy: self.copy_mode,
                folder_layout: self.settings.device_folder_layout,
            };
            if self.send(request) {
                self.active = Some(identity);
                self.cancelling_id = None;
            } else {
                if let Some(book) = self.books.iter_mut().find(|book| book.id == identity) {
                    book.status = Status::Failed;
                    book.progress = 0.0;
                    book.message = "The conversion engine is unavailable.".into();
                }
                self.running = false;
                self.pending.clear();
            }
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
            return;
        }
        self.running = false;
        self.cancelling_id = None;
        self.batch_total = 0;
        self.batch_completed = 0;
        self.invalidate_book_caches();
        self.persist();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(super) fn remove_book(&mut self, identity: &str, cx: &mut Context<Self>) {
        if self.active.as_deref() == Some(identity)
            || self.splitting_id.as_deref() == Some(identity)
        {
            return;
        }
        let Some(target_book) = self.books.iter().find(|b| b.id == identity) else {
            return;
        };
        if target_book.status.active() {
            return;
        }
        let removed_cover = target_book.cover.clone();
        let removed_source = target_book.source.clone();
        if let Some(cov) = removed_cover {
            self.cover_cache.invalidate(&cov, cx);
        }
        self.pending_download_prefills.remove(&removed_source);
        self.pending_lookup_counts.remove(identity);
        self.pending_inspects.retain(|(id, _)| id != identity);
        // Never remove `identity` from `in_flight_inspects` here — `finish_inspect` frees the slot
        // once the worker replies so concurrency remains strictly bounded and pending inspects pump.
        self.selected_queue_ids.remove(identity);
        self.selected_completed_ids.remove(identity);
        self.selection_anchor = None;
        self.focused_row_index = None;
        self.book_toc_cache.remove(identity);
        self.book_toc_loading.remove(identity);
        if self.pending_live_preview_book_id.as_deref() == Some(identity) {
            self.pending_live_preview_book_id = None;
        }
        if self
            .metadata_modal
            .as_ref()
            .is_some_and(|m| m.book_id == identity)
        {
            self.close_metadata_modal();
        }
        let before_pending = self.pending.len();
        self.pending.retain(|id| id != identity);
        let removed_pending = before_pending - self.pending.len();
        self.batch_total = self.batch_total.saturating_sub(removed_pending);
        self.books.retain(|book| book.id != identity);
        if uuid::Uuid::parse_str(identity).is_ok() {
            let rm_dir = self.root.join("books").join(identity);
            cx.background_executor()
                .spawn(async move {
                    let _ = std::fs::remove_dir_all(rm_dir);
                })
                .detach();
        }
        self.invalidate_book_caches();
        self.persist();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(super) fn requeue_book(
        &mut self,
        identity: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active.as_deref() == Some(identity) {
            return;
        }
        if let Some(book) = self.books.iter_mut().find(|book| book.id == identity) {
            book.status = Status::Queued;
            book.progress = 0.0;
            book.message = "Ready when you are".into();
        } else {
            return;
        }
        self.selected_completed_ids.remove(identity);
        self.completed_view = false;
        self.invalidate_book_caches();
        self.persist();
        self.sync_book_window_for(Some(identity), true, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    fn device_action(&mut self, disconnect: bool, cx: &mut Context<Self>) {
        if self.active.is_some() || self.device_busy() {
            return;
        }
        self.notice = None;
        let (action, request) = if disconnect {
            (DeviceAction::Ejecting, Request::Disconnect)
        } else {
            (DeviceAction::Connecting, Request::Connect)
        };
        if self.send(request) {
            self.device_action = Some(action);
        }
        cx.notify();
    }

    fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_view = true;
        cx.notify();
    }

    fn toggle_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings_view {
            self.close_settings(cx);
        } else {
            self.open_settings(cx);
        }
    }

    fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_view = false;
        cx.notify();
    }

    fn toggle_pdf_reflow(&mut self, cx: &mut Context<Self>) {
        self.settings.pdf_reflow = !self.settings.pdf_reflow;
        self.persist_settings();
        let auto_detect_comics = self.settings.auto_detect_pdf_comics;
        let mut changed = false;
        for book in &mut self.books {
            if book.status == Status::Ready
                && self.active.as_deref() != Some(book.id.as_str())
                && book.overrides.pdf_mode.is_none()
                && book.overrides.pdf_reflow.is_none()
                && !(book.pdf_detected_comic && auto_detect_comics)
                && book_is_pdf(book)
            {
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
        }
        self.sync_book_window(false, cx);
        cx.notify();
    }

    pub(crate) fn toggle_auto_detect_pdf_comics(&mut self, cx: &mut Context<Self>) {
        self.settings.auto_detect_pdf_comics = !self.settings.auto_detect_pdf_comics;
        self.persist_settings();
        let auto_detect = self.settings.auto_detect_pdf_comics;
        let mut changed = false;
        for book in &mut self.books {
            if book.editable()
                && self.active.as_deref() != Some(book.id.as_str())
                && self.splitting_id.as_deref() != Some(book.id.as_str())
                && book_is_pdf(book)
                && book.pdf_detected_comic
                && book.overrides.pdf_mode.is_none()
                && book.overrides.pdf_reflow.is_none()
            {
                book.kind = if auto_detect {
                    "comic".into()
                } else {
                    "book".into()
                };
                if !auto_detect {
                    book.direction = "ltr".into();
                }
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
        } else {
            self.sync_book_window(false, cx);
        }
        cx.notify();
    }

    fn toggle_auto_generate_covers(&mut self, cx: &mut Context<Self>) {
        self.settings.auto_generate_covers = !self.settings.auto_generate_covers;
        self.persist_settings();
        let mut changed = false;
        for book in &mut self.books {
            if book.status == Status::Ready
                && self.active.as_deref() != Some(book.id.as_str())
                && book.kind != "comic"
                && book.custom_cover.is_none()
                && !self
                    .root
                    .join("books")
                    .join(&book.id)
                    .join("cover-thumb.jpg")
                    .is_file()
            {
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
        }
        self.sync_book_window(false, cx);
        cx.notify();
    }

    pub(super) fn open_preset_editor_window(
        &mut self,
        preset_id: Option<String>,
        assign_to_book_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.pending_live_preview_book_id = None;
        self.open_preset_editor_window_with_excerpt(preset_id, assign_to_book_id, None, cx);
    }

    fn open_preset_editor_window_with_excerpt(
        &mut self,
        preset_id: Option<String>,
        assign_to_book_id: Option<String>,
        initial_excerpt: Option<crate::engine::typography::LiveBookExcerpt>,
        cx: &mut Context<Self>,
    ) {
        if self.preset_window_opening {
            return;
        }
        self.preset_window_opening = true;
        cx.spawn(async move |this, cx| {
            let Ok((existing_win, existing)) = this.read_with(cx, |app, _| {
                let existing = preset_id
                    .as_deref()
                    .and_then(|id| app.settings.preset_by_id(id).cloned());
                (app.preset_window.clone(), existing)
            }) else {
                return;
            };

            if let Some((win_handle, view)) = existing_win {
                let existing_u = existing.clone();
                let assign_u = assign_to_book_id.clone();
                let excerpt_u = initial_excerpt.clone();
                let reused = win_handle.update(cx, |_, window, cx| {
                    view.update(cx, |win, cx| {
                        win.load_preset(existing_u, assign_u, window, cx);
                        win.set_book_excerpt(excerpt_u, cx);
                    });
                    window.activate_window();
                });
                if reused.is_ok() {
                    let _ = this.update(cx, |app, _| app.preset_window_opening = false);
                    return;
                }
                let _ = this.update(cx, |app, _| app.preset_window = None);
            }

            let parent = this.clone();
            let win_title = existing
                .as_ref()
                .map(|p| format!("{} · Preset", p.name))
                .unwrap_or_else(|| "New preset".to_owned());
            let opened = cx.update(|cx| {
                let bounds = Bounds::centered(None, size(px(760.), px(780.)), cx);
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        window_min_size: Some(size(px(580.), px(600.))),
                        titlebar: Some(TitlebarOptions {
                            title: Some(win_title.into()),
                            ..TitleBar::title_bar_options()
                        }),
                        ..TitleBar::window_options()
                    },
                    cx,
                    move |window, cx| {
                        cx.new(|cx| {
                            let mut win = PresetEditorWindow::new(
                                parent,
                                existing,
                                assign_to_book_id,
                                window,
                                cx,
                            );
                            if initial_excerpt.is_some() {
                                win.set_book_excerpt(initial_excerpt, cx);
                            }
                            win
                        })
                    },
                )
            });
            let late_excerpt = this
                .update(cx, |app, cx| {
                    app.preset_window_opening = false;
                    match opened {
                        Ok(handle) => {
                            app.preset_window = Some(handle.clone());
                            // If `Event::BookTocReady` arrived while the window was opening,
                            // deliver the cached excerpt immediately.
                            if let Some(book_id) = app.pending_live_preview_book_id.as_deref()
                                && let Some((_, cached_excerpt)) =
                                    app.book_toc_cache.get(book_id).cloned()
                            {
                                app.pending_live_preview_book_id = None;
                                return Some((handle, cached_excerpt));
                            }
                            None
                        }
                        Err(err) => {
                            app.notice = Some(format!("Couldn't open preset editor: {err}"));
                            cx.notify();
                            None
                        }
                    }
                })
                .ok()
                .flatten();
            if let Some(((win_handle, view), excerpt)) = late_excerpt {
                let _ = win_handle.update(cx, |_, _, cx| {
                    view.update(cx, |win, cx| win.set_book_excerpt(excerpt, cx));
                });
            }
        })
        .detach();
    }

    fn upsert_typography_preset_in_memory(
        &mut self,
        preset: SavedTypographyPreset,
        assign_to_book_id: Option<String>,
    ) -> bool {
        let preset_id = preset.id.clone();
        if let Some(existing) = self
            .settings
            .typography_presets
            .iter_mut()
            .find(|p| p.id == preset.id)
        {
            *existing = preset;
        } else {
            self.settings.typography_presets.push(preset);
        }

        let mut books_changed = false;
        if let Some(book_id) = assign_to_book_id
            && let Some(book) = self.books.iter_mut().find(|b| {
                b.id == book_id
                    && self.active.as_deref() != Some(b.id.as_str())
                    && b.editable()
                    && b.kind != "comic"
            })
        {
            book.typography_preset_id = Some(preset_id.clone());
            book.invalidate_output_on_edit();
            books_changed = true;
        }
        for book in &mut self.books {
            if book.typography_preset_id.as_deref() == Some(preset_id.as_str())
                && self.active.as_deref() != Some(book.id.as_str())
                && book.status == Status::Ready
            {
                book.invalidate_output_on_edit();
                books_changed = true;
            }
        }
        books_changed
    }

    pub(super) fn upsert_typography_preset(
        &mut self,
        preset: SavedTypographyPreset,
        assign_to_book_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let books_changed = self.upsert_typography_preset_in_memory(preset, assign_to_book_id);
        self.persist_settings();
        if books_changed {
            self.persist();
        }
        self.invalidate_presets_cache();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(super) fn duplicate_typography_preset(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(src) = self.settings.preset_by_id(id).cloned() else {
            return;
        };
        let copy = SavedTypographyPreset::new(format!("{} Copy", src.name), src.typography);
        self.settings.typography_presets.push(copy);
        self.persist_settings();
        self.invalidate_presets_cache();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(super) fn delete_typography_preset(&mut self, id: &str, cx: &mut Context<Self>) {
        let before = self.settings.typography_presets.len();
        self.settings.typography_presets.retain(|p| p.id != id);
        if self.settings.typography_presets.len() == before {
            return;
        }
        self.persist_settings();

        if self.preset_window.is_some() {
            let deleted_id = id.to_owned();
            cx.spawn(async move |this, cx| {
                let Ok(Some((win_handle, view))) =
                    this.read_with(cx, |app, _| app.preset_window.clone())
                else {
                    return;
                };
                if view.read_with(cx, |win, _| win.preset_id == deleted_id) {
                    let _ = win_handle.update(cx, |_, window, _| window.remove_window());
                    let _ = this.update(cx, |app, _| app.preset_window = None);
                }
            })
            .detach();
        }

        let mut books_changed = false;
        for book in &mut self.books {
            if book.typography_preset_id.as_deref() == Some(id) {
                book.typography_preset_id = None;
                if self.active.as_deref() != Some(book.id.as_str()) && book.status == Status::Ready
                {
                    book.invalidate_output_on_edit();
                }
                books_changed = true;
            }
        }
        if books_changed {
            self.persist();
        }
        self.invalidate_presets_cache();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    fn open_or_pick_calibre(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.calibre_root.is_some() && !self.calibre_books.is_empty() {
            self.calibre_view = true;
            self.device_view = false;
            self.settings_view = false;
            self.reader_notes_view = false;
            self.online_search_view = false;
            cx.notify();
            return;
        }
        #[cfg(feature = "fake-ui")]
        {
            self.scan_calibre_library(self.root.join("Calibre Library"), window, cx);
        }
        #[cfg(not(feature = "fake-ui"))]
        {
            if let Some(saved) = self.settings.calibre_library_path.clone()
                && crate::engine::calibre::is_calibre_library_root(&saved)
            {
                self.scan_calibre_library(saved, window, cx);
                return;
            }
            if let Some(home) = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
            {
                let default_lib = home.join("Calibre Library");
                if crate::engine::calibre::is_calibre_library_root(&default_lib) {
                    self.scan_calibre_library(default_lib, window, cx);
                    return;
                }
            }
            self.pick_calibre_library(window, cx);
        }
    }

    fn pick_calibre_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            let rx = crate::platform::prompt_for_filtered_folders(
                "Open",
                false,
                crate::platform::FolderFilterKind::CalibreLibrary,
            );
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Some(paths)) = rx.recv().await
                    && let Some(root) = paths.into_iter().next()
                {
                    let _ = this.update_in(cx, |view, window, cx| {
                        view.scan_calibre_library(root, window, cx);
                    });
                }
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let picker = cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some("Open".into()),
            });
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Ok(Some(paths))) = picker.await
                    && let Some(root) = paths.into_iter().next()
                {
                    let _ = this.update_in(cx, |view, window, cx| {
                        view.scan_calibre_library(root, window, cx);
                    });
                }
            })
            .detach();
        }
    }

    fn scan_calibre_library(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            if self.engine_state == EngineState::Starting {
                self.pending_calibre_scan = Some(root);
            }
            return;
        }
        self.pending_calibre_scan = None;
        self.calibre_scan_gen = self.calibre_scan_gen.wrapping_add(1);
        let scan_id = self.calibre_scan_gen;
        self.calibre_view = true;
        self.device_view = false;
        self.settings_view = false;
        self.reader_notes_view = false;
        self.online_search_view = false;
        self.calibre_loading = true;
        self.calibre_books.clear();
        self.selected_calibre_dirs.clear();
        self.selection_anchor = None;
        self.focused_row_index = None;
        self.calibre_total_candidates = 0;
        self.calibre_root = Some(root.clone());
        self.calibre_scroll.scroll_to_top();
        self.invalidate_calibre_cache();
        self.calibre_search_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        if !self.send(Request::ScanCalibreLibrary { scan_id, root }) {
            self.calibre_loading = false;
        }
        cx.notify();
    }

    fn is_calibre_entry_in_queue(&self, entry: &CalibreBookEntry) -> bool {
        self.queued_sources.contains(&entry.book_dir)
            || self.queued_sources.contains(&entry.primary_file)
    }

    fn import_filtered_calibre_entries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_calibre_cache(cx);
        let entries: Vec<CalibreBookEntry> = self
            .calibre_cache
            .indices
            .iter()
            .filter_map(|&ix| self.calibre_books.get(ix))
            .filter(|entry| !self.is_calibre_entry_in_queue(entry))
            .cloned()
            .collect();
        self.import_calibre_entries(entries, false, window, cx);
    }

    fn import_calibre_entries(
        &mut self,
        entries: Vec<CalibreBookEntry>,
        stay_in_calibre: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if entries.is_empty() {
            return;
        }
        let mut real_paths: Vec<PathBuf> = Vec::new();
        let mut synthetic_count = 0usize;
        for entry in entries {
            if self.is_calibre_entry_in_queue(&entry) {
                continue;
            }
            if crate::engine::calibre::is_calibre_book_folder(&entry.book_dir) {
                real_paths.push(entry.book_dir);
            } else {
                // Synthetic Calibre entry (e.g. Fake UI mode demo library)
                let author_disp = entry.author_display();
                let src = entry.primary_file;
                let mut book = Book::new(src);
                book.kind =
                    if matches!(entry.primary_format.as_str(), "cbz" | "cbr" | "cb7" | "cbt") {
                        "comic".into()
                    } else {
                        "book".into()
                    };
                book.title = entry.title;
                book.author = author_disp;
                book.sort_title = entry
                    .sort_title
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| crate::engine::metadata::compute_sort_title(&book.title));
                book.author_sort = crate::engine::metadata::compute_author_sort(&book.author);
                book.series = entry.series.unwrap_or_default();
                book.series_index = entry.series_index.unwrap_or_default();
                book.isbn = entry.isbn.unwrap_or_default();
                book.asin = entry.asin.unwrap_or_default();
                book.direction = if book.kind == "comic" { "rtl" } else { "ltr" }.into();
                book.pages = if book.kind == "comic" { 240 } else { 0 };
                book.source_bytes = std::fs::metadata(&book.source)
                    .map(|m| m.len())
                    .unwrap_or(2_400_000);
                book.cover = entry.cover_path.clone();
                book.custom_cover = entry.cover_path;
                book.status = Status::Queued;
                book.message = "Imported from Calibre".into();
                self.books.push(book);
                synthetic_count += 1;
            }
        }
        if !real_paths.is_empty() {
            let count = real_paths.len();
            self.import_paths(real_paths, window, cx);
            if stay_in_calibre {
                self.calibre_view = true;
            }
            self.notice = Some(format!(
                "Added {count} book{} from Calibre to your queue.",
                if count == 1 { "" } else { "s" }
            ));
            cx.notify();
        } else if synthetic_count > 0 {
            self.invalidate_book_caches();
            self.persist();
            if !stay_in_calibre {
                self.calibre_view = false;
                self.completed_view = false;
            }
            self.notice = Some(format!(
                "Added {synthetic_count} book{} from Calibre to your queue.",
                if synthetic_count == 1 { "" } else { "s" }
            ));
            cx.notify();
        }
    }

    pub(super) fn pick_custom_cover_for_book(
        &mut self,
        book_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_os = "macos")]
        {
            let rx = crate::platform::prompt_for_filtered_files(
                "Choose",
                false,
                crate::platform::SUPPORTED_COVER_SUFFIXES,
            );
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Some(paths)) = rx.recv().await
                    && let Some(path) = paths.into_iter().next()
                {
                    let _ = this.update(cx, |view, cx| {
                        view.apply_custom_cover(&book_id, path, cx);
                    });
                }
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let picker = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("Choose".into()),
            });
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Ok(Some(paths))) = picker.await
                    && let Some(path) = paths.into_iter().next()
                {
                    let _ = this.update(cx, |view, cx| {
                        view.apply_custom_cover(&book_id, path, cx);
                    });
                }
            })
            .detach();
        }
    }

    fn apply_custom_cover(&mut self, book_id: &str, path: PathBuf, cx: &mut Context<Self>) {
        if !self.is_book_editable_now(book_id) || uuid::Uuid::parse_str(book_id).is_err() {
            return;
        }
        let cov_bytes = match crate::engine::covers::load_custom_cover_jpeg(&path) {
            Ok(b) => b,
            Err(err) => {
                self.notice = Some(err.to_string());
                cx.notify();
                return;
            }
        };
        let folder = self.root.join("books").join(book_id);
        let _ = std::fs::create_dir_all(&folder);
        if let Ok(rd) = std::fs::read_dir(&folder) {
            for entry in rd.flatten() {
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("custom-cover") && n.ends_with(".jpg"))
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        let thumb_path = folder.join(format!(
            "custom-cover-{}.jpg",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ));
        if std::fs::write(&thumb_path, &cov_bytes).is_err() {
            self.notice = Some("Couldn't save custom cover image.".into());
            cx.notify();
            return;
        }
        if let Some(book) = self.books.iter_mut().find(|b| b.id == book_id)
            && book.editable()
            && self.active.as_deref() != Some(book_id)
        {
            if let Some(prev) = book.cover.clone() {
                self.cover_cache.invalidate(&prev, cx);
            }
            book.custom_cover = Some(path);
            book.cover = Some(thumb_path);
            book.invalidate_output_on_edit();
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window_for(Some(book_id), false, cx);
            cx.notify();
        }
    }

    pub(super) fn clear_custom_cover_for_book(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.is_book_editable_now(id) {
            return;
        }
        let folder = self.root.join("books").join(id);
        let restored_thumb = folder.join("cover-thumb.jpg");
        let restored_cover = restored_thumb.is_file().then_some(restored_thumb);
        if let Some(book) = self.books.iter_mut().find(|b| b.id == id)
            && book.editable()
            && self.active.as_deref() != Some(id)
        {
            if let Some(prev) = book.cover.clone() {
                self.cover_cache.invalidate(&prev, cx);
            }
            book.custom_cover = None;
            book.cover = restored_cover;
            book.invalidate_output_on_edit();
            if uuid::Uuid::parse_str(id).is_ok()
                && let Ok(rd) = std::fs::read_dir(&folder)
            {
                for entry in rd.flatten() {
                    if entry
                        .file_name()
                        .to_str()
                        .is_some_and(|n| n.starts_with("custom-cover") && n.ends_with(".jpg"))
                    {
                        let _ = std::fs::remove_file(entry.path());
                    }
                }
            }
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window_for(Some(id), false, cx);
            cx.notify();
        }
    }

    #[allow(dead_code)]
    pub(super) fn fetch_open_library_cover_for_book(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        let target = self
            .books
            .iter()
            .find(|b| b.id == id && b.editable())
            .filter(|b| !b.isbn.trim().is_empty())
            .map(|b| (b.id.clone(), b.isbn.clone()));
        if let Some((id, isbn)) = target {
            self.notice = Some(format!("Fetching cover for ISBN {isbn}…"));
            self.send(Request::FetchOpenLibraryCover { id, isbn });
            cx.notify();
        }
    }

    pub(super) fn export_book_by_id(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((output, title)) = self
            .books
            .iter()
            .find(|b| b.id == id)
            .and_then(|b| b.output.clone().map(|out| (out, b.title.clone())))
        else {
            return;
        };
        self.pick_export_book(id.to_owned(), output, title, window, cx);
    }

    pub(super) fn reveal_book_output(&self, id: &str) {
        if let Some(output) = self
            .books
            .iter()
            .find(|b| b.id == id)
            .and_then(|b| b.output.as_ref())
        {
            crate::platform::reveal_path(output);
        }
    }

    pub(super) fn reveal_book_source(&self, id: &str) {
        if let Some(book) = self.books.iter().find(|b| b.id == id) {
            crate::platform::reveal_path(&book.source);
        }
    }

    pub(super) fn add_calibre_book_by_dir(
        &mut self,
        book_dir: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self
            .calibre_books
            .iter()
            .find(|e| e.book_dir.to_string_lossy() == book_dir)
            .cloned()
        {
            self.import_calibre_entries(vec![entry], true, window, cx);
        }
    }

    pub(super) fn reveal_calibre_book_by_dir(&self, book_dir: &str) {
        if let Some(entry) = self
            .calibre_books
            .iter()
            .find(|e| e.book_dir.to_string_lossy() == book_dir)
        {
            if entry.book_dir.exists() {
                crate::platform::reveal_path(&entry.book_dir);
            } else {
                crate::platform::reveal_path(&entry.primary_file);
            }
        }
    }

    pub(super) fn pick_export_book(
        &mut self,
        id: String,
        output: PathBuf,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Export".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picker.await
                && let Some(dest_dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |view, cx| {
                    view.send(Request::ExportBook {
                        id,
                        output,
                        dest_dir,
                        title,
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn toggle_url_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.url_bar_open = !self.url_bar_open;
        if self.url_bar_open {
            self.url_input
                .update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    fn submit_web_article_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.url_input.read(cx).value().trim().to_owned();
        if url.is_empty() || self.url_importing || !self.engine_ready() {
            return;
        }
        self.url_importing = true;
        self.notice = Some(format!("Fetching article from {url}…"));
        if self.send(Request::ImportWebArticle { url }) {
            self.url_input
                .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        } else {
            self.url_importing = false;
        }
        cx.notify();
    }

    fn dispatch_merge_books(
        &mut self,
        matching_indices: &[usize],
        is_comic: bool,
        cx: &mut Context<Self>,
    ) {
        if matching_indices.len() < 2 {
            return;
        }
        let first = &self.books[matching_indices[0]];
        let title = if !first.series.trim().is_empty() {
            format!("{} — Collected Volume", first.series.trim())
        } else {
            format!(
                "{} — Anthology ({} parts)",
                first.title.trim(),
                matching_indices.len()
            )
        };
        let author = first.author.clone();
        let series = first.series.clone();
        let volume = first.series_index.clone();
        let direction = first.direction.clone();
        let paths: Vec<PathBuf> = matching_indices
            .iter()
            .map(|&ix| self.books[ix].source.clone())
            .collect();
        self.notice = Some(format!(
            "Merging {} {} into one volume…",
            paths.len(),
            if is_comic { "comics" } else { "documents" }
        ));
        self.send(Request::MergeBooks {
            paths,
            title,
            author,
            series,
            volume,
            direction,
            is_comic,
        });
        cx.notify();
    }

    fn merge_queued_books(&mut self, is_comic: bool, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() {
            return;
        }
        let matching: Vec<usize> = self
            .books
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                b.status != Status::Complete
                    && !b.kind.is_empty()
                    && (if is_comic {
                        b.kind == "comic"
                    } else {
                        b.kind == "book"
                            && crate::engine::doc_formats::detect_doc_format(&b.source).is_some()
                    })
            })
            .map(|(ix, _)| ix)
            .collect();
        self.dispatch_merge_books(&matching, is_comic, cx);
    }

    fn comic_render_signature(&self, book: &Book) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (book.direction == "rtl").hash(&mut hasher);
        std::mem::discriminant(&book.panel_mode.unwrap_or(self.settings.panel_mode))
            .hash(&mut hasher);
        book.overrides
            .crop_margins
            .unwrap_or(self.settings.crop_margins)
            .hash(&mut hasher);
        let effective_model = book
            .overrides
            .kindle_model
            .unwrap_or(self.settings.kindle_model)
            .resolve(self.detected_kindle_model);
        book.overrides
            .rainbow_eraser
            .unwrap_or_else(|| self.settings.rainbow_eraser && effective_model.is_color())
            .hash(&mut hasher);
        book.overrides
            .clean_scans
            .unwrap_or(self.settings.clean_scans)
            .hash(&mut hasher);
        book.overrides
            .one_bit_bw
            .unwrap_or(self.settings.one_bit_bw)
            .hash(&mut hasher);
        book.overrides
            .auto_stitch_spreads
            .unwrap_or(self.settings.auto_stitch_spreads)
            .hash(&mut hasher);
        book.overrides
            .auto_contrast
            .unwrap_or(self.settings.auto_contrast)
            .hash(&mut hasher);
        book.overrides
            .comic_sharpen
            .unwrap_or(self.settings.comic_sharpen)
            .as_str()
            .hash(&mut hasher);
        book.overrides
            .comic_gamma_pct
            .unwrap_or(self.settings.comic_gamma_pct)
            .clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT)
            .hash(&mut hasher);
        book.overrides
            .kindle_model
            .unwrap_or(self.settings.kindle_model)
            .resolve(self.detected_kindle_model)
            .as_str()
            .hash(&mut hasher);
        book.compress.hash(&mut hasher);
        hasher.finish()
    }

    fn comic_preview_init(&self, id: &str) -> Option<ComicPreviewInit> {
        let book = self
            .books
            .iter()
            .find(|b| b.id == id && b.kind == "comic")?;
        Some(ComicPreviewInit {
            book_id: book.id.clone(),
            book_title: book.title.clone(),
            total_pages: book.pages,
            sharpen: book
                .overrides
                .comic_sharpen
                .unwrap_or(self.settings.comic_sharpen),
            gamma_pct: book
                .overrides
                .comic_gamma_pct
                .unwrap_or(self.settings.comic_gamma_pct)
                .clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT),
            clean_scans: book
                .overrides
                .clean_scans
                .unwrap_or(self.settings.clean_scans),
            one_bit_bw: book
                .overrides
                .one_bit_bw
                .unwrap_or(self.settings.one_bit_bw),
            auto_stitch_spreads: book
                .overrides
                .auto_stitch_spreads
                .unwrap_or(self.settings.auto_stitch_spreads),
            trim_leading: book.trim_leading_pages,
            trim_trailing: book.trim_trailing_pages,
            editable: book.editable()
                && self.active.as_deref() != Some(book.id.as_str())
                && self.splitting_id.as_deref() != Some(book.id.as_str()),
            render_signature: self.comic_render_signature(book),
        })
    }

    pub(super) fn sync_preview_window(&mut self, cx: &mut Context<Self>) {
        self.sync_book_preview_window(cx);
        if self.preview_window.is_none() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let Ok(Some((win_handle, view))) =
                this.read_with(cx, |app, _| app.preview_window.clone())
            else {
                return;
            };
            let book_id = view.read_with(cx, |win, _| win.book_id.clone());
            let Ok(init) = this.read_with(cx, |app, _| app.comic_preview_init(&book_id)) else {
                return;
            };
            let Some(init) = init else {
                let _ = win_handle.update(cx, |_, window, cx| {
                    view.update(cx, |win, cx| win.clear_resources(cx));
                    window.remove_window();
                });
                let _ = this.update(cx, |app, _| app.preview_window = None);
                return;
            };
            if win_handle
                .update(cx, |_, window, cx| {
                    view.update(cx, |win, cx| {
                        win.sync_book_state(
                            &init.book_id,
                            &init.book_title,
                            init.total_pages,
                            init.sharpen,
                            init.gamma_pct,
                            init.clean_scans,
                            init.one_bit_bw,
                            init.auto_stitch_spreads,
                            init.trim_leading,
                            init.trim_trailing,
                            init.editable,
                            init.render_signature,
                            window,
                            cx,
                        );
                    });
                })
                .is_err()
            {
                let _ = this.update(cx, |app, _| app.preview_window = None);
            }
        })
        .detach();
    }

    pub(super) fn open_comic_preview_window_for(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.preview_window_opening {
            return;
        }
        self.preview_window_opening = true;
        let target_id = id.to_owned();
        cx.spawn(async move |this, cx| {
            let Ok((existing_win, init)) = this.read_with(cx, |app, _| {
                (
                    app.preview_window.clone(),
                    app.comic_preview_init(&target_id),
                )
            }) else {
                return;
            };
            let Some(init) = init else {
                let _ = this.update(cx, |app, _| app.preview_window_opening = false);
                return;
            };
            let book_id = init.book_id.clone();

            if let Some((win_handle, view)) = existing_win {
                let init_u = init.clone();
                let reused = win_handle.update(cx, |_, window, cx| {
                    let state =
                        view.update(cx, |win_view, cx| win_view.load_book(init_u, window, cx));
                    window.activate_window();
                    state
                });
                if let Ok((request_id, page_index, apply_filters, show_panels)) = reused {
                    let sent = this
                        .update(cx, |app, cx| {
                            app.preview_window_opening = false;
                            app.request_comic_preview_for_book(
                                &book_id,
                                request_id,
                                page_index,
                                apply_filters,
                                show_panels,
                                cx,
                            )
                        })
                        .unwrap_or(false);
                    if !sent {
                        let _ = win_handle.update(cx, |_, _, cx| {
                            view.update(cx, |win, cx| win.set_loading_failed(cx));
                        });
                    }
                    return;
                }
                let _ = this.update(cx, |app, _| app.preview_window = None);
            }

            let parent = this.clone();
            let win_title = if init.book_title.trim().is_empty() {
                "Comic · Preview".to_owned()
            } else {
                format!("{} · Preview", init.book_title.trim())
            };
            let opened = cx.update(|cx| {
                let bounds = Bounds::centered(None, size(px(760.), px(860.)), cx);
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        window_min_size: Some(size(px(520.), px(620.))),
                        titlebar: Some(TitlebarOptions {
                            title: Some(win_title.into()),
                            ..TitleBar::title_bar_options()
                        }),
                        ..TitleBar::window_options()
                    },
                    cx,
                    move |window, cx| {
                        cx.new(|cx| ComicPreviewWindow::new(parent, init, window, cx))
                    },
                )
            });
            let opened_req = match opened {
                Ok((win_handle, view)) => {
                    let req_id = win_handle
                        .update(cx, |_, _, cx| {
                            view.update(cx, |win, cx| win.begin_request(cx))
                        })
                        .ok();
                    let sent = this
                        .update(cx, |app, cx| {
                            app.preview_window_opening = false;
                            app.preview_window = Some((win_handle, view.clone()));
                            if let Some(request_id) = req_id {
                                app.request_comic_preview_for_book(
                                    &book_id, request_id, 0, true, true, cx,
                                )
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false);
                    Some((win_handle, view, sent))
                }
                Err(err) => {
                    let _ = this.update(cx, |app, cx| {
                        app.preview_window_opening = false;
                        app.notice = Some(format!("Couldn't open preview window: {err}"));
                        cx.notify();
                    });
                    None
                }
            };
            if let Some((win_handle, view, false)) = opened_req {
                let _ = win_handle.update(cx, |_, _, cx| {
                    view.update(cx, |win, cx| win.set_loading_failed(cx));
                });
            }
        })
        .detach();
    }

    pub(super) fn request_comic_preview_for_book(
        &mut self,
        book_id: &str,
        request_id: u64,
        page_index: usize,
        apply_filters: bool,
        show_panel_boxes: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.engine_ready() {
            return false;
        }
        let Some(book) = self
            .books
            .iter()
            .find(|b| b.id == book_id && b.kind == "comic")
        else {
            return false;
        };
        let source = book.source.clone();
        let clamped = if book.pages > 0 {
            page_index.min(book.pages - 1)
        } else {
            page_index
        };
        let effective_model = book
            .overrides
            .kindle_model
            .unwrap_or(self.settings.kindle_model)
            .resolve(self.detected_kindle_model);
        let req = crate::engine::preview::ComicPreviewRequest {
            page_index: clamped,
            rtl: book.direction == "rtl",
            panel_mode: book.panel_mode.unwrap_or(self.settings.panel_mode),
            crop_margins: book
                .overrides
                .crop_margins
                .unwrap_or(self.settings.crop_margins),
            rainbow_eraser: book
                .overrides
                .rainbow_eraser
                .unwrap_or_else(|| self.settings.rainbow_eraser && effective_model.is_color()),
            clean_scans: book
                .overrides
                .clean_scans
                .unwrap_or(self.settings.clean_scans),
            one_bit_bw: book
                .overrides
                .one_bit_bw
                .unwrap_or(self.settings.one_bit_bw),
            auto_stitch_spreads: book
                .overrides
                .auto_stitch_spreads
                .unwrap_or(self.settings.auto_stitch_spreads),
            auto_contrast: book
                .overrides
                .auto_contrast
                .unwrap_or(self.settings.auto_contrast),
            comic_sharpen: book
                .overrides
                .comic_sharpen
                .unwrap_or(self.settings.comic_sharpen),
            comic_gamma_pct: book
                .overrides
                .comic_gamma_pct
                .unwrap_or(self.settings.comic_gamma_pct)
                .clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT),
            kindle_model: effective_model,
            compress: book.compress,
            apply_filters,
            show_panel_boxes,
        };
        let sent = self.send(Request::PreviewComicPage {
            book_id: book_id.to_owned(),
            request_id,
            source,
            request: req,
        });
        cx.notify();
        sent
    }

    fn book_render_signature(&self, book: &Book) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        book.source.hash(&mut hasher);
        book.title.hash(&mut hasher);
        book.author.hash(&mut hasher);
        book.series.hash(&mut hasher);
        book.series_index.hash(&mut hasher);
        book.custom_cover.hash(&mut hasher);
        book.effective_pdf_mode(&self.settings).hash(&mut hasher);
        self.settings.auto_generate_covers.hash(&mut hasher);
        book.overrides
            .kindle_model
            .unwrap_or(self.settings.kindle_model)
            .resolve(self.detected_kindle_model)
            .as_str()
            .hash(&mut hasher);
        self.settings
            .typography_for_preset(book.typography_preset_id.as_deref())
            .fingerprint()
            .hash(&mut hasher);
        hasher.finish()
    }

    fn book_preview_init(&self, id: &str) -> Option<BookPreviewInit> {
        let book = self
            .books
            .iter()
            .find(|b| b.id == id && b.kind != "comic")?;
        let kindle_model = book
            .overrides
            .kindle_model
            .unwrap_or(self.settings.kindle_model)
            .resolve(self.detected_kindle_model);
        let typography = self
            .settings
            .typography_for_preset(book.typography_preset_id.as_deref());
        let is_pdf = book
            .source
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
        Some(BookPreviewInit {
            book_id: book.id.clone(),
            book_title: book.title.clone(),
            is_pdf,
            pdf_mode: book.effective_pdf_mode(&self.settings),
            kindle_model,
            typography,
            active_preset_id: book.typography_preset_id.clone(),
            presets: self.settings.typography_presets.clone(),
            editable: book.editable()
                && self.active.as_deref() != Some(book.id.as_str())
                && self.splitting_id.as_deref() != Some(book.id.as_str()),
            render_signature: self.book_render_signature(book),
        })
    }

    pub(super) fn sync_book_preview_window(&mut self, cx: &mut Context<Self>) {
        if self.book_preview_window.is_none() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let Ok(Some((win_handle, view))) =
                this.read_with(cx, |app, _| app.book_preview_window.clone())
            else {
                return;
            };
            let book_id = view.read_with(cx, |win, _| win.book_id.clone());
            let Ok(init) = this.read_with(cx, |app, _| app.book_preview_init(&book_id)) else {
                return;
            };
            let Some(init) = init else {
                let _ = win_handle.update(cx, |_, window, cx| {
                    view.update(cx, |win, cx| win.clear_resources(cx));
                    window.remove_window();
                });
                let _ = this.update(cx, |app, _| app.book_preview_window = None);
                return;
            };
            if win_handle
                .update(cx, |_, window, cx| {
                    view.update(cx, |win, cx| {
                        win.sync_book_state(init, window, cx);
                    });
                })
                .is_err()
            {
                let _ = this.update(cx, |app, _| app.book_preview_window = None);
            }
        })
        .detach();
    }

    pub(super) fn open_preview_window_for(&mut self, id: &str, cx: &mut Context<Self>) {
        let is_comic = self
            .books
            .iter()
            .find(|b| b.id == id)
            .is_some_and(|b| b.kind == "comic");
        if is_comic {
            self.open_comic_preview_window_for(id, cx);
        } else {
            self.open_book_preview_window_for(id, cx);
        }
    }

    pub(super) fn open_book_preview_window_for(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.book_preview_window_opening {
            return;
        }
        self.book_preview_window_opening = true;
        let target_id = id.to_owned();
        cx.spawn(async move |this, cx| {
            let Ok((existing_win, init)) = this.read_with(cx, |app, _| {
                (
                    app.book_preview_window.clone(),
                    app.book_preview_init(&target_id),
                )
            }) else {
                return;
            };
            let Some(init) = init else {
                let _ = this.update(cx, |app, _| app.book_preview_window_opening = false);
                return;
            };
            let book_id = init.book_id.clone();

            if let Some((win_handle, view)) = existing_win {
                let init_u = init.clone();
                let reused = win_handle.update(cx, |_, window, cx| {
                    let state =
                        view.update(cx, |win_view, cx| win_view.load_book(init_u, window, cx));
                    window.activate_window();
                    state
                });
                if let Ok((request_id, section_index, apply_processing)) = reused {
                    let sent = this
                        .update(cx, |app, cx| {
                            app.book_preview_window_opening = false;
                            app.request_book_preview_for_book(
                                &book_id,
                                request_id,
                                section_index,
                                apply_processing,
                                cx,
                            )
                        })
                        .unwrap_or(false);
                    if !sent {
                        let _ = win_handle.update(cx, |_, _, cx| {
                            view.update(cx, |win, cx| win.set_loading_failed(cx));
                        });
                    }
                    return;
                }
                let _ = this.update(cx, |app, _| app.book_preview_window = None);
            }

            let parent = this.clone();
            let win_title = if init.book_title.trim().is_empty() {
                "Book · Preview".to_owned()
            } else {
                format!("{} · Preview", init.book_title.trim())
            };
            let opened = cx.update(|cx| {
                let bounds = Bounds::centered(None, size(px(760.), px(860.)), cx);
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        window_min_size: Some(size(px(560.), px(660.))),
                        titlebar: Some(TitlebarOptions {
                            title: Some(win_title.into()),
                            ..TitleBar::title_bar_options()
                        }),
                        ..TitleBar::window_options()
                    },
                    cx,
                    move |window, cx| cx.new(|cx| BookPreviewWindow::new(parent, init, window, cx)),
                )
            });
            let opened_req = match opened {
                Ok((win_handle, view)) => {
                    let req_id = win_handle
                        .update(cx, |_, _, cx| {
                            view.update(cx, |win, cx| win.begin_request(cx))
                        })
                        .ok();
                    let sent = this
                        .update(cx, |app, cx| {
                            app.book_preview_window_opening = false;
                            app.book_preview_window = Some((win_handle, view.clone()));
                            if let Some(request_id) = req_id {
                                app.request_book_preview_for_book(
                                    &book_id, request_id, None, true, cx,
                                )
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false);
                    Some((win_handle, view, sent))
                }
                Err(err) => {
                    let _ = this.update(cx, |app, cx| {
                        app.book_preview_window_opening = false;
                        app.notice = Some(format!("Couldn't open preview window: {err}"));
                        cx.notify();
                    });
                    None
                }
            };
            if let Some((win_handle, view, false)) = opened_req {
                let _ = win_handle.update(cx, |_, _, cx| {
                    view.update(cx, |win, cx| win.set_loading_failed(cx));
                });
            }
        })
        .detach();
    }

    pub(super) fn request_book_preview_for_book(
        &mut self,
        book_id: &str,
        request_id: u64,
        section_index: Option<usize>,
        apply_processing: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.engine_ready() {
            return false;
        }
        let Some(book) = self
            .books
            .iter()
            .find(|b| b.id == book_id && b.kind != "comic")
        else {
            return false;
        };
        let source = book.source.clone();
        let kindle_model = book
            .overrides
            .kindle_model
            .unwrap_or(self.settings.kindle_model)
            .resolve(self.detected_kindle_model);
        let typography = self
            .settings
            .typography_for_preset(book.typography_preset_id.as_deref());
        let req = crate::engine::book_preview::BookPreviewRequest {
            section_index,
            typography,
            apply_processing,
            kindle_model,
            pdf_mode: book.effective_pdf_mode(&self.settings),
            auto_generate_covers: self.settings.auto_generate_covers,
            title: book.title.clone(),
            author: book.author.clone(),
            series: book.series.clone(),
            series_index: book.series_index.clone(),
            custom_cover: book.custom_cover.clone(),
        };
        let sent = self.send(Request::PreviewBookPage {
            book_id: book_id.to_owned(),
            request_id,
            source,
            request: req,
        });
        cx.notify();
        sent
    }

    fn refresh_device_manager(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() {
            return;
        }
        self.device_loading = true;
        if !self.send(Request::ListDeviceBooks) {
            self.device_loading = false;
        }
        cx.notify();
    }

    fn delete_device_book(&mut self, filename: String, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() || self.device_loading {
            return;
        }
        self.selected_device_paths.remove(&filename);
        self.selection_anchor = None;
        self.focused_row_index = None;
        self.device_loading = true;
        if !self.send(Request::DeleteDeviceBook { filename }) {
            self.device_loading = false;
        }
        cx.notify();
    }

    pub(super) fn open_device_view(&mut self, cx: &mut Context<Self>) {
        self.device_view = true;
        self.calibre_view = false;
        self.settings_view = false;
        self.reader_notes_view = false;
        self.online_search_view = false;
        self.selection_anchor = None;
        self.focused_row_index = None;
        self.refresh_sdr_backups(cx);
        if self.is_device_online() && !self.device_loading && self.active.is_none() {
            self.refresh_device_manager(cx);
            return;
        }
        cx.notify();
    }

    pub(super) fn open_reader_notes_view(&mut self, cx: &mut Context<Self>) {
        self.reader_notes_view = true;
        self.settings_view = false;
        self.calibre_view = false;
        self.device_view = false;
        self.online_search_view = false;
        self.selection_anchor = None;
        self.focused_row_index = None;
        if self.is_device_online()
            && !self.reader_notes.loaded_once
            && !self.reader_notes.loading
            && self.active.is_none()
            && self.engine_ready()
        {
            self.refresh_reader_notes(cx);
            return;
        }
        cx.notify();
    }

    // ========================================================================
    // Online Book & Comic Search, Downloads, and Z-Library Settings
    // ========================================================================

    pub(super) fn open_online_search(
        &mut self,
        tab: Option<OnlineSearchTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.online_search_view = true;
        self.online_search.show_downloads = false;
        self.settings_view = false;
        self.calibre_view = false;
        self.device_view = false;
        self.reader_notes_view = false;
        self.selection_anchor = None;
        self.focused_row_index = None;
        if let Some(tab) = tab {
            self.online_search.active_tab = tab;
            self.online_search.rebuild_search_rows();
        }
        if self.online_search.detail.is_none() {
            self.online_search
                .search_input
                .update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn open_online_downloads(&mut self, cx: &mut Context<Self>) {
        self.online_search_view = true;
        self.online_search.show_downloads = true;
        self.settings_view = false;
        self.calibre_view = false;
        self.device_view = false;
        self.reader_notes_view = false;
        self.selection_anchor = None;
        self.focused_row_index = None;
        self.online_search.rebuild_downloads_kinds();
        cx.notify();
    }

    pub(super) fn submit_online_search(&mut self, cx: &mut Context<Self>) {
        let query = self
            .online_search
            .search_input
            .read(cx)
            .value()
            .trim()
            .to_owned();
        if query.is_empty() || !self.engine_ready() {
            return;
        }
        self.online_search.search_gen = self.online_search.search_gen.wrapping_add(1);
        let search_id = self.online_search.search_gen;
        self.online_search.loading = true;
        self.online_search.show_downloads = false;
        self.online_search.detail = None;
        self.online_search.results = None;
        self.online_search.rebuild_search_rows();
        self.online_search.results_scroll.scroll_to_top();
        if !self.send(Request::OnlineSearch { search_id, query }) {
            self.online_search.loading = false;
        }
        cx.notify();
    }

    pub(super) fn open_online_comic_series(
        &mut self,
        series: ComicSeriesResult,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() {
            return;
        }
        self.online_search.detail_gen = self.online_search.detail_gen.wrapping_add(1);
        let request_id = self.online_search.detail_gen;
        self.online_search.show_downloads = false;
        self.online_search.detail = Some(OnlineDetailView::ComicSeries {
            series: series.clone(),
            loading: true,
            details: None,
            error: None,
            expanded_volume: None,
        });
        self.online_search.rebuild_detail_rows();
        self.online_search.detail_scroll.scroll_to_top();
        if !self.send(Request::LoadComicSeriesDetails { request_id, series })
            && let Some(OnlineDetailView::ComicSeries { loading, error, .. }) =
                self.online_search.detail.as_mut()
        {
            *loading = false;
            *error = Some("The conversion engine is unavailable.".into());
        }
        cx.notify();
    }

    pub(super) fn open_online_book_series(
        &mut self,
        series_name: String,
        author: String,
        language: String,
        seed_books: Vec<ZlibBook>,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() {
            return;
        }
        self.online_search.detail_gen = self.online_search.detail_gen.wrapping_add(1);
        let request_id = self.online_search.detail_gen;
        self.online_search.show_downloads = false;
        self.online_search.detail = Some(OnlineDetailView::BookSeries {
            series_name: series_name.clone(),
            author: author.clone(),
            language: language.clone(),
            loading: true,
            group: None,
            error: None,
        });
        self.online_search.rebuild_detail_rows();
        self.online_search.detail_scroll.scroll_to_top();
        if !self.send(Request::LoadBookSeriesDetails {
            request_id,
            series_name,
            author,
            language,
            seed_books,
        }) && let Some(OnlineDetailView::BookSeries { loading, error, .. }) =
            self.online_search.detail.as_mut()
        {
            *loading = false;
            *error = Some("The conversion engine is unavailable.".into());
        }
        cx.notify();
    }

    pub(super) fn enqueue_online_book(&mut self, book: ZlibBook, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        self.send(Request::DownloadBook { book });
        cx.notify();
    }

    pub(super) fn enqueue_online_book_series(
        &mut self,
        series_name: String,
        author: String,
        language: String,
        seed_books: Vec<ZlibBook>,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() {
            return;
        }
        self.send(Request::DownloadBookSeries {
            series_name,
            author,
            language,
            seed_books,
        });
        cx.notify();
    }

    pub(super) fn enqueue_online_comic_volume(
        &mut self,
        series: ComicSeriesResult,
        volume: ComicVolume,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() {
            return;
        }
        self.send(Request::DownloadComicVolume { series, volume });
        cx.notify();
    }

    pub(super) fn enqueue_online_comic_series(
        &mut self,
        series: ComicSeriesResult,
        volumes: Option<Vec<ComicVolume>>,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() {
            return;
        }
        self.send(Request::DownloadComicSeries { series, volumes });
        cx.notify();
    }

    pub(super) fn save_zlib_domain(&mut self, cx: &mut Context<Self>) {
        let raw = self.zlib_domain_input.read(cx).value().trim().to_owned();
        if !raw.is_empty() && crate::engine::zlibrary::normalize_domain(&raw).is_none() {
            self.zlib_auth_error = Some(
                "Invalid Z-Library URL. Enter a domain like https://z-lib.sk or leave blank for Auto."
                    .into(),
            );
            cx.notify();
            return;
        }
        let normalized = crate::engine::zlibrary::normalize_domain(&raw).unwrap_or_default();
        self.zlib_auth_error = None;
        self.settings.zlib_domain = normalized.clone();
        self.persist_settings();
        if self.engine_ready() {
            self.send(Request::ZlibConfigure {
                domain: normalized.clone(),
                max_parallel_downloads: self.settings.max_parallel_downloads,
            });
        }
        self.notice = Some(if normalized.is_empty() {
            "Z-Library mirror set to automatic selection.".into()
        } else {
            format!("Z-Library mirror set to {normalized}.")
        });
        cx.notify();
    }

    pub(super) fn select_zlib_domain(
        &mut self,
        domain: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.zlib_domain_input
            .update(cx, |input, cx| input.set_value(domain.clone(), window, cx));
        self.save_zlib_domain(cx);
    }

    pub(super) fn submit_zlib_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.zlib_auth_busy || !self.engine_ready() {
            return;
        }
        let email = self.zlib_email_input.read(cx).value().trim().to_owned();
        let password = self.zlib_password_input.read(cx).value().to_string();
        let domain = self.zlib_domain_input.read(cx).value().trim().to_owned();
        if email.is_empty() || password.is_empty() {
            self.zlib_auth_error = Some("Enter both your Z-Library email and password.".into());
            cx.notify();
            return;
        }
        self.zlib_auth_busy = true;
        self.zlib_auth_error = None;
        self.settings.zlib_email = email.clone();
        self.persist_settings();
        // Clear plaintext password from the input immediately after handing it off to the engine.
        self.zlib_password_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        if !self.send(Request::ZlibLogin {
            email,
            password,
            domain,
        }) {
            self.zlib_auth_busy = false;
        }
        cx.notify();
    }

    pub(super) fn submit_zlib_session_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.zlib_auth_busy || !self.engine_ready() {
            return;
        }
        let user_id = self.zlib_userid_input.read(cx).value().trim().to_owned();
        let user_key = self.zlib_userkey_input.read(cx).value().trim().to_owned();
        let domain = self.zlib_domain_input.read(cx).value().trim().to_owned();
        if user_id.is_empty() || user_key.is_empty() {
            self.zlib_auth_error =
                Some("Enter both remix_userid and remix_userkey from your browser cookies.".into());
            cx.notify();
            return;
        }
        self.zlib_auth_busy = true;
        self.zlib_auth_error = None;
        self.zlib_userkey_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        if !self.send(Request::ZlibLoginSessionKeys {
            user_id,
            user_key,
            domain,
        }) {
            self.zlib_auth_busy = false;
        }
        cx.notify();
    }

    pub(super) fn logout_zlib(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        self.zlib_auth_busy = false;
        self.zlib_auth_error = None;
        self.send(Request::ZlibLogout);
        cx.notify();
    }

    pub(super) fn refresh_zlib_profile(&mut self, cx: &mut Context<Self>) {
        if self.zlib_auth_busy || !self.engine_ready() {
            return;
        }
        self.zlib_auth_busy = true;
        self.zlib_auth_error = None;
        if !self.send(Request::ZlibRefreshProfile) {
            self.zlib_auth_busy = false;
        }
        cx.notify();
    }

    pub(super) fn probe_zlib_domains(&mut self, cx: &mut Context<Self>) {
        if self.zlib_probing_domains || !self.engine_ready() {
            return;
        }
        let custom_domain = self.zlib_domain_input.read(cx).value().trim().to_owned();
        self.zlib_probing_domains = true;
        if !self.send(Request::ZlibProbeDomains { custom_domain }) {
            self.zlib_probing_domains = false;
        }
        cx.notify();
    }

    pub(super) fn set_max_parallel_downloads(&mut self, n: usize, cx: &mut Context<Self>) {
        let clamped = n.clamp(MIN_PARALLEL_DOWNLOADS, MAX_PARALLEL_DOWNLOADS);
        if self.settings.max_parallel_downloads != clamped {
            self.settings.max_parallel_downloads = clamped;
            self.persist_settings();
            if self.engine_ready() {
                self.send(Request::ZlibConfigure {
                    domain: self.settings.zlib_domain.clone(),
                    max_parallel_downloads: clamped,
                });
            }
            cx.notify();
        }
    }

    pub(super) fn refresh_reader_notes(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() || self.reader_notes.loading {
            return;
        }
        self.reader_notes.loading = true;
        if !self.send(Request::LoadClippingsAndVocab) {
            self.reader_notes.loading = false;
        }
        cx.notify();
    }

    pub(super) fn pick_export_reader_clippings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() {
            return;
        }
        let query = self.reader_notes.search_input.read(cx).value();
        let books = if query.trim().is_empty() {
            self.reader_notes.clippings.clone()
        } else {
            crate::engine::clippings::filter_clippings(&self.reader_notes.clippings, &query)
        };
        if books.is_empty() {
            self.notice = Some("No highlights or notes to export.".into());
            cx.notify();
            return;
        }
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Export".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picker.await
                && let Some(dest_dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |view, cx| {
                    view.notice = Some("Exporting highlights…".into());
                    view.send(Request::ExportClippingsData { books, dest_dir });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn pick_export_reader_vocab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        let query = self.reader_notes.search_input.read(cx).value();
        let indices = reader_notes_view::filtered_vocab_indices(
            &self.reader_notes.vocab,
            &query,
            self.reader_notes.vocab_filter,
        );
        let entries: Vec<crate::engine::vocab::VocabEntry> = indices
            .into_iter()
            .filter_map(|ix| self.reader_notes.vocab.get(ix).cloned())
            .collect();
        if entries.is_empty() {
            self.notice = Some(
                if self.reader_notes.vocab_filter != VocabFilter::All || !query.trim().is_empty() {
                    "No vocabulary entries match the active filter."
                } else {
                    "No vocabulary entries to export."
                }
                .into(),
            );
            cx.notify();
            return;
        }
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Export".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picker.await
                && let Some(dest_dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |view, cx| {
                    view.notice = Some("Exporting vocabulary…".into());
                    view.send(Request::ExportVocab { entries, dest_dir });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn refresh_sdr_backups(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        self.send(Request::ListSdrBackups);
        cx.notify();
    }

    pub(super) fn backup_device_sdrs(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() || self.sdr_busy {
            return;
        }
        self.sdr_busy = true;
        self.notice = Some("Backing up Kindle .sdr reading state…".into());
        if !self.send(Request::BackupDeviceSdrs) {
            self.sdr_busy = false;
        }
        cx.notify();
    }

    pub(super) fn restore_device_sdrs(&mut self, backup_dir: PathBuf, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() || self.sdr_busy {
            return;
        }
        self.sdr_busy = true;
        self.notice = Some("Restoring Kindle .sdr reading state…".into());
        if !self.send(Request::RestoreDeviceSdrs { backup_dir }) {
            self.sdr_busy = false;
        }
        cx.notify();
    }

    // ========================================================================
    // Multi-Select, Bulk Actions & Clipboard Paste
    // ========================================================================

    pub(super) fn toggle_queue_selection(
        &mut self,
        row_ix: usize,
        book_id: String,
        modifiers: Modifiers,
        completed: bool,
        cx: &mut Context<Self>,
    ) {
        if completed {
            self.ensure_completed_cache(cx);
        } else {
            self.ensure_queue_cache(cx);
        }
        if modifiers.shift {
            let anchor = self.selection_anchor.unwrap_or(row_ix);
            let (start, end) = if anchor <= row_ix {
                (anchor, row_ix)
            } else {
                (row_ix, anchor)
            };
            let indices = if completed {
                self.completed_cache.indices.clone()
            } else {
                self.queue_cache.indices.clone()
            };
            let set = if completed {
                &mut self.selected_completed_ids
            } else {
                &mut self.selected_queue_ids
            };
            for &book_ix in indices
                .iter()
                .skip(start)
                .take(end.saturating_sub(start).saturating_add(1))
            {
                if let Some(book) = self.books.get(book_ix) {
                    set.insert(book.id.clone());
                }
            }
            self.selection_anchor = Some(anchor);
        } else {
            let set = if completed {
                &mut self.selected_completed_ids
            } else {
                &mut self.selected_queue_ids
            };
            if !set.remove(&book_id) {
                set.insert(book_id);
            }
            self.selection_anchor = Some(row_ix);
        }
        self.focused_row_index = Some(row_ix);
        cx.notify();
    }

    pub(super) fn clear_current_selection(&mut self, cx: &mut Context<Self>) {
        if self.settings_view || self.reader_notes_view || self.online_search_view {
            return;
        }
        if self.device_view {
            self.selected_device_paths.clear();
        } else if self.calibre_view {
            self.selected_calibre_dirs.clear();
        } else if self.completed_view {
            self.selected_completed_ids.clear();
        } else {
            self.selected_queue_ids.clear();
        }
        self.selection_anchor = None;
        cx.notify();
    }

    pub(super) fn selected_active_book_ids(&self) -> Vec<String> {
        if self.settings_view
            || self.device_view
            || self.calibre_view
            || self.reader_notes_view
            || self.online_search_view
        {
            return Vec::new();
        }
        let set = if self.completed_view {
            &self.selected_completed_ids
        } else {
            &self.selected_queue_ids
        };
        if set.is_empty() {
            return Vec::new();
        }
        self.books
            .iter()
            .filter(|b| {
                let in_view = if self.completed_view {
                    b.status == Status::Complete
                } else {
                    b.status != Status::Complete
                };
                in_view && set.contains(&b.id)
            })
            .map(|b| b.id.clone())
            .collect()
    }

    pub(super) fn start_batch_for_ids(
        &mut self,
        ids: Vec<String>,
        copy: bool,
        cx: &mut Context<Self>,
    ) {
        if self.active.is_some() || !self.engine_ready() || ids.is_empty() {
            return;
        }
        let targets: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let pending: VecDeque<String> = self
            .books
            .iter()
            .filter(|book| {
                targets.contains(book.id.as_str())
                    && !book.kind.is_empty()
                    && matches!(book.status, Status::Queued | Status::Failed | Status::Ready)
                    && (copy || book.status != Status::Ready)
            })
            .map(|book| book.id.clone())
            .collect();
        if pending.is_empty() {
            return;
        }
        self.copy_mode = copy;
        self.notice = None;
        self.pending = pending;
        self.batch_total = self.pending.len();
        self.batch_completed = 0;
        self.running = true;
        self.dispatch_next(cx);
    }

    pub(super) fn bulk_retry_selected(&mut self, cx: &mut Context<Self>) {
        if self.active.is_some() || !self.engine_ready() {
            return;
        }
        let selected_ids = self.selected_active_book_ids();
        if selected_ids.is_empty() {
            return;
        }
        let targets: HashSet<&str> = selected_ids.iter().map(String::as_str).collect();
        let mut inspect_targets: Vec<(String, PathBuf)> = Vec::new();
        let mut convert_ids: Vec<String> = Vec::new();
        let mut any_has_output = false;
        for book in &mut self.books {
            if !targets.contains(book.id.as_str()) || book.status != Status::Failed {
                continue;
            }
            if book.kind.is_empty() {
                book.status = Status::Inspecting;
                book.progress = 0.0;
                book.message = "Reading book details".into();
                inspect_targets.push((book.id.clone(), book.source.clone()));
            } else {
                if book.output.is_some() {
                    any_has_output = true;
                }
                convert_ids.push(book.id.clone());
            }
        }
        let had_inspects = !inspect_targets.is_empty();
        for (id, source) in inspect_targets {
            self.enqueue_inspect(id, source);
        }
        if had_inspects {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
        }
        if !convert_ids.is_empty() {
            let copy = self.copy_mode || any_has_output;
            self.start_batch_for_ids(convert_ids, copy, cx);
        } else if had_inspects {
            cx.notify();
        }
    }

    pub(super) fn bulk_remove_selected(&mut self, cx: &mut Context<Self>) {
        let selected_ids = self.selected_active_book_ids();
        if selected_ids.is_empty() {
            return;
        }
        let selected_set: HashSet<&str> = selected_ids.iter().map(String::as_str).collect();
        let remove_ids: HashSet<String> = self
            .books
            .iter()
            .filter(|b| {
                selected_set.contains(b.id.as_str())
                    && !b.status.active()
                    && self.active.as_deref() != Some(b.id.as_str())
                    && self.splitting_id.as_deref() != Some(b.id.as_str())
            })
            .map(|b| b.id.clone())
            .collect();
        if remove_ids.is_empty() {
            return;
        }
        let removed_covers: Vec<PathBuf> = self
            .books
            .iter()
            .filter(|b| remove_ids.contains(&b.id))
            .filter_map(|b| b.cover.clone())
            .collect();
        for cov in removed_covers {
            self.cover_cache.invalidate(&cov, cx);
        }
        self.pending_inspects
            .retain(|(id, _)| !remove_ids.contains(id));
        for id in &remove_ids {
            // Leave `in_flight_inspects` intact; `finish_inspect` frees slots when workers finish.
            self.selected_queue_ids.remove(id);
            self.selected_completed_ids.remove(id);
            self.book_toc_cache.remove(id);
            self.book_toc_loading.remove(id);
            if uuid::Uuid::parse_str(id).is_ok() {
                let _ = std::fs::remove_dir_all(self.root.join("books").join(id));
            }
        }
        if self
            .pending_live_preview_book_id
            .as_ref()
            .is_some_and(|id| remove_ids.contains(id))
        {
            self.pending_live_preview_book_id = None;
        }
        if self
            .metadata_modal
            .as_ref()
            .is_some_and(|m| remove_ids.contains(&m.book_id))
        {
            self.close_metadata_modal();
        }
        let before_pending = self.pending.len();
        self.pending.retain(|id| !remove_ids.contains(id));
        let removed_pending = before_pending - self.pending.len();
        self.batch_total = self.batch_total.saturating_sub(removed_pending);
        self.books.retain(|book| !remove_ids.contains(&book.id));
        self.selection_anchor = None;
        self.focused_row_index = None;
        self.invalidate_book_caches();
        self.persist();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(super) fn bulk_assign_preset_to_selected(
        &mut self,
        preset_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let valid_preset = preset_id.filter(|pid| self.settings.preset_by_id(pid).is_some());
        let selected_ids = self.selected_active_book_ids();
        if selected_ids.is_empty() {
            return;
        }
        let targets: HashSet<&str> = selected_ids.iter().map(String::as_str).collect();
        let mut changed = 0usize;
        for book in &mut self.books {
            if targets.contains(book.id.as_str())
                && self.active.as_deref() != Some(book.id.as_str())
                && book.editable()
                && book.kind != "comic"
                && book.typography_preset_id != valid_preset
            {
                book.typography_preset_id = valid_preset.clone();
                book.invalidate_output_on_edit();
                changed += 1;
            }
        }
        if changed > 0 {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            self.notice = Some(format!(
                "Updated reading preset on {changed} book{}.",
                if changed == 1 { "" } else { "s" }
            ));
            cx.notify();
        }
    }

    pub(super) fn bulk_merge_selected(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() {
            return;
        }
        let selected_ids = self.selected_active_book_ids();
        if selected_ids.len() < 2 {
            self.notice = Some("Select at least 2 comics or 2 documents to merge.".into());
            cx.notify();
            return;
        }
        let targets: HashSet<&str> = selected_ids.iter().map(String::as_str).collect();
        let comics: Vec<usize> = self
            .books
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                targets.contains(b.id.as_str()) && b.status != Status::Complete && b.kind == "comic"
            })
            .map(|(ix, _)| ix)
            .collect();
        if comics.len() >= 2 {
            self.dispatch_merge_books(&comics, true, cx);
            return;
        }
        let docs: Vec<usize> = self
            .books
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                targets.contains(b.id.as_str())
                    && b.status != Status::Complete
                    && b.kind == "book"
                    && crate::engine::doc_formats::detect_doc_format(&b.source).is_some()
            })
            .map(|(ix, _)| ix)
            .collect();
        if docs.len() >= 2 {
            self.dispatch_merge_books(&docs, false, cx);
        } else {
            self.notice =
                Some("Select at least 2 comics or 2 convertible documents to merge.".into());
            cx.notify();
        }
    }

    pub(super) fn open_bulk_metadata_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editable_ids: Vec<String> = self
            .selected_active_book_ids()
            .into_iter()
            .filter(|id| self.is_book_editable_now(id))
            .collect();
        if editable_ids.is_empty() {
            self.notice = Some("Select editable queued books to bulk edit.".into());
            cx.notify();
            return;
        }
        self.command_palette.close_immediate();
        self.close_metadata_modal();
        let state = BulkMetadataModalState::new(&self.books, editable_ids, window, cx);
        let sub_author =
            cx.subscribe_in(&state.author_input, window, |this, input, event, _, cx| {
                if matches!(event, InputEvent::Change)
                    && !input.read(cx).value().trim().is_empty()
                    && let Some(modal) = this.bulk_modal.as_mut()
                    && !modal.apply_author
                {
                    modal.apply_author = true;
                    cx.notify();
                }
            });
        let sub_series =
            cx.subscribe_in(&state.series_input, window, |this, input, event, _, cx| {
                if matches!(event, InputEvent::Change)
                    && !input.read(cx).value().trim().is_empty()
                    && let Some(modal) = this.bulk_modal.as_mut()
                    && !modal.apply_series
                {
                    modal.apply_series = true;
                    cx.notify();
                }
            });
        self.bulk_modal_subs = vec![sub_author, sub_series];
        self.bulk_modal = Some(state);
        cx.notify();
    }

    pub(super) fn apply_bulk_metadata_modal(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.bulk_modal.take() else {
            return;
        };
        self.bulk_modal_subs.clear();
        let author_val = modal
            .apply_author
            .then(|| modal.author_input.read(cx).value().to_string());
        let series_val = modal
            .apply_series
            .then(|| modal.series_input.read(cx).value().to_string());
        let auto_number_start = modal.auto_number_volumes.then_some(modal.start_volume);
        let preset_override = modal.apply_preset.then(|| {
            modal
                .preset_id
                .filter(|pid| self.settings.preset_by_id(pid).is_some())
        });
        let active_id = self.active.clone();
        let split_id = self.splitting_id.clone();
        let target_ids: Vec<String> = modal
            .book_ids
            .into_iter()
            .filter(|id| {
                active_id.as_deref() != Some(id.as_str())
                    && split_id.as_deref() != Some(id.as_str())
            })
            .collect();
        let modified = apply_bulk_metadata_to_books(
            &mut self.books,
            &target_ids,
            author_val.as_deref(),
            series_val.as_deref(),
            auto_number_start,
            modal.direction.as_deref(),
            modal.panel_mode,
            preset_override,
        );
        if modified > 0 {
            let sync_open_inputs = self
                .book_window_id
                .as_deref()
                .is_some_and(|wid| target_ids.iter().any(|t| t == wid));
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(sync_open_inputs, cx);
            self.sync_preview_window(cx);
            self.notice = Some(format!(
                "Updated metadata on {modified} book{}.",
                if modified == 1 { "" } else { "s" }
            ));
        }
        cx.notify();
    }

    pub(super) fn toggle_calibre_selection(
        &mut self,
        row_ix: usize,
        book_dir: PathBuf,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        self.ensure_calibre_cache(cx);
        if modifiers.shift {
            let anchor = self.selection_anchor.unwrap_or(row_ix);
            let (start, end) = if anchor <= row_ix {
                (anchor, row_ix)
            } else {
                (row_ix, anchor)
            };
            let indices = self.calibre_cache.indices.clone();
            for &book_ix in indices
                .iter()
                .skip(start)
                .take(end.saturating_sub(start).saturating_add(1))
            {
                if let Some(entry) = self.calibre_books.get(book_ix) {
                    self.selected_calibre_dirs.insert(entry.book_dir.clone());
                }
            }
            self.selection_anchor = Some(anchor);
        } else {
            if !self.selected_calibre_dirs.remove(&book_dir) {
                self.selected_calibre_dirs.insert(book_dir);
            }
            self.selection_anchor = Some(row_ix);
        }
        self.focused_row_index = Some(row_ix);
        cx.notify();
    }

    pub(super) fn import_selected_calibre_entries(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_calibre_dirs.is_empty() {
            return;
        }
        let entries: Vec<CalibreBookEntry> = self
            .calibre_books
            .iter()
            .filter(|entry| {
                self.selected_calibre_dirs.contains(&entry.book_dir)
                    && !self.is_calibre_entry_in_queue(entry)
            })
            .cloned()
            .collect();
        self.selected_calibre_dirs.clear();
        self.selection_anchor = None;
        if entries.is_empty() {
            self.notice = Some("All selected Calibre books are already in your queue.".into());
            cx.notify();
        } else {
            self.import_calibre_entries(entries, true, window, cx);
        }
    }

    pub(super) fn toggle_device_selection(
        &mut self,
        row_ix: usize,
        key: String,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        self.ensure_device_cache(cx);
        if modifiers.shift {
            let anchor = self.selection_anchor.unwrap_or(row_ix);
            let (start, end) = if anchor <= row_ix {
                (anchor, row_ix)
            } else {
                (row_ix, anchor)
            };
            let indices = self.device_cache.indices.clone();
            for &entry_ix in indices
                .iter()
                .skip(start)
                .take(end.saturating_sub(start).saturating_add(1))
            {
                if let Some(entry) = self.device_books.get(entry_ix) {
                    self.selected_device_paths.insert(device_entry_key(entry));
                }
            }
            self.selection_anchor = Some(anchor);
        } else {
            if !self.selected_device_paths.remove(&key) {
                self.selected_device_paths.insert(key);
            }
            self.selection_anchor = Some(row_ix);
        }
        self.focused_row_index = Some(row_ix);
        cx.notify();
    }

    pub(super) fn bulk_delete_selected_device_books(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready()
            || self.active.is_some()
            || self.device_loading
            || self.selected_device_paths.is_empty()
        {
            return;
        }
        let keys: Vec<String> = self
            .device_books
            .iter()
            .map(device_entry_key)
            .filter(|key| self.selected_device_paths.contains(key))
            .collect();
        self.selected_device_paths.clear();
        self.selection_anchor = None;
        self.focused_row_index = None;
        if keys.is_empty() {
            cx.notify();
            return;
        }
        let count = keys.len();
        self.device_loading = true;
        if self.send(Request::DeleteDeviceBooks { filenames: keys }) {
            self.notice = Some(format!(
                "Removing {count} book{} from your Kindle…",
                if count == 1 { "" } else { "s" }
            ));
        } else {
            self.device_loading = false;
        }
        cx.notify();
    }

    fn on_queue_view(&self) -> bool {
        !self.completed_view
            && !self.device_view
            && !self.calibre_view
            && !self.settings_view
            && !self.reader_notes_view
            && !self.online_search_view
    }

    fn paste_cover_target_book_id(&mut self, cx: &App) -> Option<String> {
        if self.on_queue_view() {
            if self.selected_queue_ids.len() == 1
                && let Some(id) = self.selected_queue_ids.iter().next()
                && self.is_book_editable_now(id)
            {
                return Some(id.clone());
            }
            if let Some(row_ix) = self.focused_row_index {
                self.ensure_queue_cache(cx);
                if let Some(&book_ix) = self.queue_cache.indices.get(row_ix)
                    && let Some(book) = self.books.get(book_ix)
                    && book.editable()
                    && self.active.as_deref() != Some(book.id.as_str())
                {
                    return Some(book.id.clone());
                }
            }
        }
        if let Some(id) = self.book_window_id.as_deref()
            && self.is_book_editable_now(id)
        {
            return Some(id.to_owned());
        }
        None
    }

    fn apply_clipboard_payload(
        &mut self,
        payload: crate::platform::ClipboardPayload,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match payload {
            crate::platform::ClipboardPayload::Files(paths) => {
                if paths.is_empty() {
                    self.notice =
                        Some("Clipboard has no files, URL, or cover image to paste.".into());
                    cx.notify();
                } else {
                    self.import_paths(paths, window, cx);
                }
            }
            crate::platform::ClipboardPayload::Url(url) => {
                self.url_input
                    .update(cx, |input, cx| input.set_value(url, window, cx));
                self.submit_web_article_url(window, cx);
            }
            crate::platform::ClipboardPayload::ImageBytes(bytes) => {
                if let Some(book_id) = self.paste_cover_target_book_id(cx) {
                    if self.engine_ready()
                        && self.send(Request::ApplyCoverBytes {
                            id: book_id,
                            bytes,
                            crop_to_kindle: true,
                        })
                    {
                        self.notice = Some("Pasted cover image onto book.".into());
                    }
                } else {
                    self.notice = Some("Select a book first to paste a cover image.".into());
                }
                cx.notify();
            }
            crate::platform::ClipboardPayload::Empty => {
                self.notice = Some("Clipboard has no files, URL, or cover image to paste.".into());
                cx.notify();
            }
        }
    }

    pub(super) fn paste_from_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !crate::platform::read_system_clipboard_needs_background() {
            let payload = crate::platform::read_system_clipboard();
            self.apply_clipboard_payload(payload, window, cx);
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let payload = cx
                .background_executor()
                .spawn(async move { crate::platform::read_system_clipboard() })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.apply_clipboard_payload(payload, window, cx);
            });
        })
        .detach();
    }

    // ========================================================================
    // Command Palette & Keyboard Shortcuts
    // ========================================================================

    pub(super) fn close_command_palette(&mut self, cx: &mut Context<Self>) {
        if let Some(generation) = self.command_palette.begin_close(cx.reduce_motion()) {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(
                        command_palette::PALETTE_EXIT_UNMOUNT_MS,
                    ))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.command_palette.finish_close(generation) {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    pub(super) fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.command_palette.open {
            self.close_command_palette(cx);
            self.focus.focus(window, cx);
        } else {
            self.close_metadata_modal();
            self.close_bulk_modal();
            self.close_device_metadata_modal();
            self.command_palette.open_and_focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn filtered_palette_items(&self, cx: &App) -> Vec<PaletteItem> {
        let selected_editable_count = if !self.on_queue_view() || self.selected_queue_ids.is_empty()
        {
            0
        } else {
            self.books
                .iter()
                .filter(|b| {
                    b.status != Status::Complete
                        && b.editable()
                        && self.active.as_deref() != Some(b.id.as_str())
                        && self.splitting_id.as_deref() != Some(b.id.as_str())
                        && self.selected_queue_ids.contains(&b.id)
                })
                .count()
        };
        let items = build_palette_items(
            &self.books,
            &self.settings.typography_presets,
            self.is_device_online(),
            self.active.is_some(),
            selected_editable_count,
        );
        let query = self.command_palette.search_input.read(cx).value();
        filter_palette_items(&items, &query)
    }

    pub(super) fn execute_palette_action(
        &mut self,
        action: PaletteAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_command_palette(cx);
        self.focus.focus(window, cx);
        match action {
            PaletteAction::SwitchToQueue => {
                self.settings_view = false;
                self.device_view = false;
                self.calibre_view = false;
                self.reader_notes_view = false;
                self.online_search_view = false;
                self.completed_view = false;
                self.selection_anchor = None;
                self.focused_row_index = None;
                cx.notify();
            }
            PaletteAction::SwitchToCompleted => {
                self.settings_view = false;
                self.device_view = false;
                self.calibre_view = false;
                self.reader_notes_view = false;
                self.online_search_view = false;
                self.completed_view = true;
                self.selection_anchor = None;
                self.focused_row_index = None;
                cx.notify();
            }
            PaletteAction::SwitchToDevice => {
                self.open_device_view(cx);
            }
            PaletteAction::SwitchToCalibre => {
                self.reader_notes_view = false;
                self.online_search_view = false;
                self.selection_anchor = None;
                self.focused_row_index = None;
                self.open_or_pick_calibre(window, cx);
            }
            PaletteAction::SwitchToReaderNotes => {
                self.open_reader_notes_view(cx);
            }
            PaletteAction::OpenOnlineSearch => {
                self.open_online_search(Some(OnlineSearchTab::All), window, cx);
            }
            PaletteAction::OpenDownloadsQueue => {
                self.open_online_downloads(cx);
            }
            PaletteAction::OpenSettings => {
                self.open_settings(cx);
            }
            PaletteAction::AddFilesOrFolders => {
                self.pick_files_or_folders(window, cx);
            }
            PaletteAction::ToggleWebUrlBar => {
                self.settings_view = false;
                self.device_view = false;
                self.calibre_view = false;
                self.reader_notes_view = false;
                self.online_search_view = false;
                self.completed_view = false;
                self.toggle_url_bar(window, cx);
            }
            PaletteAction::PasteFromClipboard => {
                self.paste_from_clipboard(window, cx);
            }
            PaletteAction::ConvertAndCopyAll => {
                self.start_batch(true, cx);
            }
            PaletteAction::ConvertOnlyAll => {
                self.start_batch(false, cx);
            }
            PaletteAction::CancelActiveJob => {
                self.cancel_active_job(cx);
            }
            PaletteAction::BackupSdrs => {
                self.backup_device_sdrs(cx);
            }
            PaletteAction::LoadHighlightsAndVocab => {
                self.open_reader_notes_view(cx);
                self.refresh_reader_notes(cx);
            }
            PaletteAction::NewTypographyPreset => {
                self.open_preset_editor_window(None, None, cx);
            }
            PaletteAction::BulkEditSelected => {
                self.open_bulk_metadata_modal(window, cx);
            }
            PaletteAction::OpenBookDetails(id) => {
                self.open_book_details_window(id, cx);
            }
            PaletteAction::MatchBookMetadata(id) => {
                self.open_metadata_match_modal_in(&id, false, window, cx);
            }
            PaletteAction::PreviewComicBook(id) => {
                self.open_comic_preview_window_for(&id, cx);
            }
            PaletteAction::PreviewBook(id) => {
                self.open_book_preview_window_for(&id, cx);
            }
            PaletteAction::EditPreset(id) => {
                self.open_preset_editor_window(Some(id), None, cx);
            }
        }
    }

    pub(super) fn focus_active_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.command_palette.open {
            self.command_palette
                .search_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else if let Some(ref modal) = self.metadata_modal {
            modal
                .title_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else if let Some(ref bulk) = self.bulk_modal {
            bulk.author_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else if self.settings_view {
            self.preset_search_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else if self.online_search_view {
            self.online_search
                .search_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else if self.reader_notes_view {
            self.reader_notes
                .search_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else if self.device_view {
            self.device_search_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else if self.calibre_view {
            self.calibre_search_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else if self.completed_view {
            self.completed_search_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else {
            self.queue_search_input
                .update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn handle_select_all(&mut self, cx: &mut Context<Self>) {
        if self.command_palette.open
            || self.metadata_modal.is_some()
            || self.bulk_modal.is_some()
            || self.settings_view
            || self.reader_notes_view
            || self.online_search_view
        {
            return;
        }
        if self.device_view {
            self.ensure_device_cache(cx);
            let indices = self.device_cache.indices.clone();
            for &ix in indices.iter() {
                if let Some(entry) = self.device_books.get(ix) {
                    self.selected_device_paths.insert(device_entry_key(entry));
                }
            }
        } else if self.calibre_view {
            self.ensure_calibre_cache(cx);
            let indices = self.calibre_cache.indices.clone();
            for &ix in indices.iter() {
                if let Some(entry) = self.calibre_books.get(ix) {
                    self.selected_calibre_dirs.insert(entry.book_dir.clone());
                }
            }
        } else if self.completed_view {
            self.ensure_completed_cache(cx);
            let indices = self.completed_cache.indices.clone();
            for &ix in indices.iter() {
                if let Some(book) = self.books.get(ix) {
                    self.selected_completed_ids.insert(book.id.clone());
                }
            }
        } else {
            self.ensure_queue_cache(cx);
            let indices = self.queue_cache.indices.clone();
            for &ix in indices.iter() {
                if let Some(book) = self.books.get(ix) {
                    self.selected_queue_ids.insert(book.id.clone());
                }
            }
        }
        cx.notify();
    }

    pub(super) fn handle_preview_selected(&mut self, cx: &mut Context<Self>) {
        if self.command_palette.open
            || self.metadata_modal.is_some()
            || self.bulk_modal.is_some()
            || self.settings_view
            || self.device_view
            || self.calibre_view
            || self.reader_notes_view
            || self.online_search_view
        {
            return;
        }
        let mut target: Option<(String, bool)> = None;
        if let Some(row_ix) = self.focused_row_index {
            let book_ix = if self.completed_view {
                self.ensure_completed_cache(cx);
                self.completed_cache.indices.get(row_ix).copied()
            } else {
                self.ensure_queue_cache(cx);
                self.queue_cache.indices.get(row_ix).copied()
            };
            if let Some(ix) = book_ix
                && let Some(book) = self.books.get(ix)
            {
                target = Some((book.id.clone(), book.kind == "comic"));
            }
        }
        if target.is_none()
            && let Some(first_id) = self.selected_active_book_ids().into_iter().next()
            && let Some(book) = self.books.iter().find(|b| b.id == first_id)
        {
            target = Some((book.id.clone(), book.kind == "comic"));
        }
        if let Some((id, is_comic)) = target {
            if is_comic {
                self.open_comic_preview_window_for(&id, cx);
            } else {
                self.open_book_preview_window_for(&id, cx);
            }
        }
    }

    pub(super) fn handle_delete_selected(&mut self, cx: &mut Context<Self>) {
        if self.command_palette.open
            || self.metadata_modal.is_some()
            || self.bulk_modal.is_some()
            || self.settings_view
            || self.calibre_view
            || self.reader_notes_view
            || self.online_search_view
        {
            return;
        }
        if self.device_view {
            if !self.selected_device_paths.is_empty() {
                self.bulk_delete_selected_device_books(cx);
            } else if let Some(row_ix) = self.focused_row_index {
                self.ensure_device_cache(cx);
                if let Some(&entry_ix) = self.device_cache.indices.get(row_ix)
                    && let Some(entry) = self.device_books.get(entry_ix)
                {
                    let key = device_entry_key(entry);
                    self.delete_device_book(key, cx);
                }
            }
            return;
        }
        if !self.selected_active_book_ids().is_empty() {
            self.bulk_remove_selected(cx);
        } else if let Some(row_ix) = self.focused_row_index {
            let book_ix = if self.completed_view {
                self.ensure_completed_cache(cx);
                self.completed_cache.indices.get(row_ix).copied()
            } else {
                self.ensure_queue_cache(cx);
                self.queue_cache.indices.get(row_ix).copied()
            };
            if let Some(ix) = book_ix
                && let Some(book) = self.books.get(ix)
                && !book.status.active()
                && self.active.as_deref() != Some(book.id.as_str())
                && self.splitting_id.as_deref() != Some(book.id.as_str())
            {
                let id = book.id.clone();
                self.remove_book(&id, cx);
            }
        }
    }

    pub(super) fn handle_move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.command_palette.open {
            let len = self.filtered_palette_items(cx).len();
            if delta < 0 {
                self.command_palette.move_up(len);
            } else if delta > 0 {
                self.command_palette.move_down(len);
            }
            cx.notify();
            return;
        }
        if let Some(ref mut modal) = self.metadata_modal {
            if modal.active_tab == MetadataModalTab::Metadata && !modal.candidates.is_empty() {
                let len = modal.candidates.len();
                modal.selected_candidate = if delta < 0 {
                    command_palette::step_selection_up(modal.selected_candidate, len)
                } else if delta > 0 {
                    command_palette::step_selection_down(modal.selected_candidate, len)
                } else {
                    modal.selected_candidate
                };
                modal
                    .candidates_scroll
                    .scroll_to_item(modal.selected_candidate);
                cx.notify();
            }
            return;
        }
        if self.bulk_modal.is_some() {
            return;
        }
        if self.settings_view {
            let step = px(80.);
            self.presets_scroll
                .scroll_by(if delta < 0 { step } else { -step });
            cx.notify();
            return;
        }
        if self.reader_notes_view {
            let step = px(80.);
            window_vlist::scroll_handle_by(
                &self.reader_notes.scroll_handle,
                if delta < 0 { step } else { -step },
            );
            cx.notify();
            return;
        }
        if self.online_search_view {
            let step = px(80.);
            self.online_search
                .active_scroll_handle()
                .scroll_by(if delta < 0 { step } else { -step });
            cx.notify();
            return;
        }
        let len = if self.device_view {
            self.ensure_device_cache(cx);
            self.device_cache.indices.len()
        } else if self.calibre_view {
            self.ensure_calibre_cache(cx);
            self.calibre_cache.indices.len()
        } else if self.completed_view {
            self.ensure_completed_cache(cx);
            self.completed_cache.indices.len()
        } else {
            self.ensure_queue_cache(cx);
            self.queue_cache.indices.len()
        };
        if len == 0 {
            self.focused_row_index = None;
            cx.notify();
            return;
        }
        let step = delta.unsigned_abs();
        let next = match self.focused_row_index {
            None => {
                if delta < 0 {
                    len - 1
                } else {
                    0
                }
            }
            Some(cur) => {
                if delta < 0 {
                    cur.saturating_sub(step).min(len - 1)
                } else {
                    cur.saturating_add(step).min(len - 1)
                }
            }
        };
        self.focused_row_index = Some(next);
        if self.device_view {
            self.device_scroll.scroll_to_item(next);
        } else if self.calibre_view {
            self.calibre_scroll.scroll_to_item(next);
        } else if self.completed_view {
            self.completed_scroll.scroll_to_item(next);
        } else {
            self.queue_scroll.scroll_to_item(next);
        }
        cx.notify();
    }

    pub(super) fn handle_scroll_page(&mut self, down: bool, cx: &mut Context<Self>) {
        if self.command_palette.open || self.metadata_modal.is_some() || self.bulk_modal.is_some() {
            return;
        }
        if self.settings_view {
            self.presets_scroll.scroll_page(down);
        } else if self.online_search_view {
            self.online_search.active_scroll_handle().scroll_page(down);
        } else if self.reader_notes_view {
            window_vlist::scroll_handle_page(&self.reader_notes.scroll_handle, down);
        } else if self.device_view {
            self.device_scroll.scroll_page(down);
        } else if self.calibre_view {
            self.calibre_scroll.scroll_page(down);
        } else if self.completed_view {
            self.completed_scroll.scroll_page(down);
        } else {
            self.queue_scroll.scroll_page(down);
        }
        cx.notify();
    }

    pub(super) fn handle_scroll_edge(&mut self, to_bottom: bool, cx: &mut Context<Self>) {
        if self.command_palette.open || self.metadata_modal.is_some() || self.bulk_modal.is_some() {
            return;
        }
        if self.settings_view {
            if to_bottom {
                self.presets_scroll.scroll_to_bottom();
            } else {
                self.presets_scroll.scroll_to_top();
            }
        } else if self.online_search_view {
            let handle = self.online_search.active_scroll_handle();
            if to_bottom {
                handle.scroll_to_bottom();
            } else {
                handle.scroll_to_top();
            }
        } else if self.reader_notes_view {
            if to_bottom {
                window_vlist::scroll_handle_to_bottom(&self.reader_notes.scroll_handle);
            } else {
                window_vlist::scroll_handle_to_top(&self.reader_notes.scroll_handle);
            }
        } else {
            let handle = if self.device_view {
                &self.device_scroll
            } else if self.calibre_view {
                &self.calibre_scroll
            } else if self.completed_view {
                &self.completed_scroll
            } else {
                &self.queue_scroll
            };
            if to_bottom {
                handle.scroll_to_bottom();
            } else {
                handle.scroll_to_top();
            }
        }
        cx.notify();
    }

    pub(super) fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.command_palette.open {
            self.close_command_palette(cx);
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.metadata_modal.is_some() {
            self.close_metadata_modal();
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.bulk_modal.is_some() {
            self.close_bulk_modal();
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.device_meta_modal.is_some() {
            self.close_device_metadata_modal();
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.auto_group_modal.is_some() {
            self.close_auto_group_modal();
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.pdoc_upgrade_modal.is_some() {
            self.close_pdoc_upgrade_modal();
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.url_bar_open && self.on_queue_view() {
            self.url_bar_open = false;
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        let search_focused = [
            &self.queue_search_input,
            &self.completed_search_input,
            &self.device_search_input,
            &self.calibre_search_input,
            &self.preset_search_input,
            &self.reader_notes.search_input,
            &self.online_search.search_input,
            &self.zlib_domain_input,
            &self.zlib_email_input,
            &self.zlib_password_input,
            &self.zlib_userid_input,
            &self.zlib_userkey_input,
            &self.url_input,
        ]
        .iter()
        .any(|input| input.read(cx).focus_handle(cx).is_focused(window));
        if search_focused {
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.online_search_view && self.online_search.show_downloads {
            self.online_search.show_downloads = false;
            self.online_search_view = false;
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.online_search_view && self.online_search.detail.is_some() {
            self.online_search.detail = None;
            self.online_search.results_scroll.scroll_to_top();
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        let has_selection =
            if self.settings_view || self.reader_notes_view || self.online_search_view {
                false
            } else if self.device_view {
                !self.selected_device_paths.is_empty()
            } else if self.calibre_view {
                !self.selected_calibre_dirs.is_empty()
            } else if self.completed_view {
                !self.selected_completed_ids.is_empty()
            } else {
                !self.selected_queue_ids.is_empty()
            };
        if has_selection {
            self.clear_current_selection(cx);
            return;
        }
        if self.reader_notes_view
            || self.settings_view
            || self.device_view
            || self.calibre_view
            || self.online_search_view
        {
            self.reader_notes_view = false;
            self.settings_view = false;
            self.device_view = false;
            self.calibre_view = false;
            self.online_search_view = false;
            self.selection_anchor = None;
            self.focused_row_index = None;
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.focused_row_index.is_some() {
            self.focused_row_index = None;
            cx.notify();
        }
    }

    pub(super) fn handle_convert_all_shortcut(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready()
            || self.active.is_some()
            || self.command_palette.open
            || self.metadata_modal.is_some()
            || self.bulk_modal.is_some()
        {
            return;
        }
        let copy = self.is_device_online();
        if !self.completed_view
            && !self.device_view
            && !self.calibre_view
            && !self.settings_view
            && !self.reader_notes_view
            && !self.online_search_view
            && !self.selected_queue_ids.is_empty()
        {
            let ids = self.selected_active_book_ids();
            if !ids.is_empty() {
                self.start_batch_for_ids(ids, copy, cx);
                return;
            }
        }
        self.start_batch(copy, cx);
    }

    fn pick_install_fonts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            let rx = crate::platform::prompt_for_filtered_files(
                "Install",
                true,
                crate::platform::SUPPORTED_FONT_SUFFIXES,
            );
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Some(paths)) = rx.recv().await
                    && !paths.is_empty()
                {
                    let _ = this.update(cx, |view, cx| {
                        view.notice = Some("Installing custom fonts onto your Kindle…".into());
                        view.send(Request::InstallDeviceFonts { paths });
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let picker = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: true,
                prompt: Some("Install".into()),
            });
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Ok(Some(paths))) = picker.await
                    && !paths.is_empty()
                {
                    let _ = this.update(cx, |view, cx| {
                        view.notice = Some("Installing custom fonts onto your Kindle…".into());
                        view.send(Request::InstallDeviceFonts { paths });
                        cx.notify();
                    });
                }
            })
            .detach();
        }
    }

    fn pick_extract_clippings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Save".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picker.await
                && let Some(dest_dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |view, cx| {
                    view.notice = Some("Extracting My Clippings.txt from your Kindle…".into());
                    view.send(Request::ExtractDeviceClippings { dest_dir });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn persist_settings(&mut self) {
        self.persist_worker.schedule_settings(self.settings.clone());
    }

    fn invalidate_ready_comics(&mut self) {
        let mut changed = false;
        for book in &mut self.books {
            if book.kind == "comic"
                && self.active.as_deref() != Some(book.id.as_str())
                && book.status == Status::Ready
            {
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
        }
    }

    pub(super) fn set_kindle_model(&mut self, model: KindleModel, cx: &mut Context<Self>) {
        if self.settings.kindle_model != model {
            self.settings.kindle_model = model;
            self.persist_settings();
            let mut changed = false;
            for book in &mut self.books {
                if book.status == Status::Ready
                    && self.active.as_deref() != Some(book.id.as_str())
                    && book.overrides.kindle_model.is_none()
                    && (book.kind == "comic" || book_is_pdf(book))
                {
                    book.invalidate_output_on_edit();
                    changed = true;
                }
            }
            if changed {
                self.invalidate_book_caches();
                self.persist();
            }
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(super) fn set_series_title_format(
        &mut self,
        format: SeriesTitleFormat,
        cx: &mut Context<Self>,
    ) {
        if self.settings.series_title_format != format {
            self.settings.series_title_format = format;
            self.persist_settings();
            let mut changed = false;
            for book in &mut self.books {
                if book.status == Status::Ready
                    && self.active.as_deref() != Some(book.id.as_str())
                    && !book.series.trim().is_empty()
                {
                    book.invalidate_output_on_edit();
                    changed = true;
                }
            }
            if changed {
                self.invalidate_book_caches();
                self.persist();
            }
            self.sync_book_window(false, cx);
            cx.notify();
        }
    }

    pub(super) fn set_device_folder_layout(
        &mut self,
        layout: DeviceFolderLayout,
        cx: &mut Context<Self>,
    ) {
        if self.settings.device_folder_layout != layout {
            self.settings.device_folder_layout = layout;
            self.persist_settings();
            cx.notify();
        }
    }

    pub(super) fn set_comic_sharpen(&mut self, sharpen: ComicSharpen, cx: &mut Context<Self>) {
        if self.settings.comic_sharpen != sharpen {
            self.settings.comic_sharpen = sharpen;
            self.persist_settings();
            self.invalidate_ready_comics();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(super) fn set_comic_gamma_pct(&mut self, pct: u16, cx: &mut Context<Self>) {
        let clamped = pct.clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT);
        if self.settings.comic_gamma_pct != clamped {
            self.settings.comic_gamma_pct = clamped;
            self.persist_settings();
            self.invalidate_ready_comics();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    fn set_spread_mode(&mut self, mode: SpreadMode, cx: &mut Context<Self>) {
        if self.settings.spread_mode != mode {
            self.settings.spread_mode = mode;
            self.persist_settings();
            self.invalidate_ready_comics();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    fn toggle_crop_margins(&mut self, cx: &mut Context<Self>) {
        self.settings.crop_margins = !self.settings.crop_margins;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    fn toggle_slice_webtoons(&mut self, cx: &mut Context<Self>) {
        self.settings.slice_webtoons = !self.settings.slice_webtoons;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    fn toggle_rainbow_eraser(&mut self, cx: &mut Context<Self>) {
        self.settings.rainbow_eraser = !self.settings.rainbow_eraser;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(crate) fn toggle_clean_scans(&mut self, cx: &mut Context<Self>) {
        self.settings.clean_scans = !self.settings.clean_scans;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(crate) fn toggle_one_bit_bw(&mut self, cx: &mut Context<Self>) {
        self.settings.one_bit_bw = !self.settings.one_bit_bw;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(crate) fn toggle_auto_stitch_spreads(&mut self, cx: &mut Context<Self>) {
        self.settings.auto_stitch_spreads = !self.settings.auto_stitch_spreads;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    fn invalidate_ready_non_comic_books(&mut self) {
        let mut changed = false;
        for book in &mut self.books {
            if book.status == Status::Ready
                && self.active.as_deref() != Some(book.id.as_str())
                && book.kind != "comic"
            {
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
        }
    }

    pub(crate) fn toggle_generate_xray(&mut self, cx: &mut Context<Self>) {
        self.settings.generate_xray = !self.settings.generate_xray;
        self.persist_settings();
        self.invalidate_ready_non_comic_books();
        self.sync_book_window(false, cx);
        cx.notify();
    }

    pub(crate) fn toggle_generate_wordwise(&mut self, cx: &mut Context<Self>) {
        self.settings.generate_wordwise = !self.settings.generate_wordwise;
        self.persist_settings();
        self.invalidate_ready_non_comic_books();
        self.sync_book_window(false, cx);
        cx.notify();
    }

    pub(crate) fn set_wordwise_difficulty(&mut self, level: u8, cx: &mut Context<Self>) {
        let clamped = level.clamp(MIN_WORDWISE_DIFFICULTY, MAX_WORDWISE_DIFFICULTY);
        if self.settings.wordwise_difficulty != clamped {
            self.settings.wordwise_difficulty = clamped;
            self.persist_settings();
            self.invalidate_ready_non_comic_books();
            self.sync_book_window(false, cx);
            cx.notify();
        }
    }

    fn set_panel_mode(&mut self, mode: ComicPanelMode, cx: &mut Context<Self>) {
        if self.settings.panel_mode != mode {
            self.settings.panel_mode = mode;
            self.persist_settings();
            self.invalidate_ready_comics();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    fn toggle_facing_pages(&mut self, cx: &mut Context<Self>) {
        self.settings.facing_pages = !self.settings.facing_pages;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        cx.notify();
    }

    fn toggle_webtoon_scroll(&mut self, cx: &mut Context<Self>) {
        self.settings.webtoon_scroll = !self.settings.webtoon_scroll;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        cx.notify();
    }

    fn toggle_hdv_tiles(&mut self, cx: &mut Context<Self>) {
        self.settings.hdv_tiles = !self.settings.hdv_tiles;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        cx.notify();
    }

    fn toggle_thumbnails(&mut self, cx: &mut Context<Self>) {
        self.settings.thumbnails = !self.settings.thumbnails;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        cx.notify();
    }

    fn toggle_auto_contrast(&mut self, cx: &mut Context<Self>) {
        self.settings.auto_contrast = !self.settings.auto_contrast;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(super) fn set_book_panel_mode_for(
        &mut self,
        id: &str,
        mode: ComicPanelMode,
        cx: &mut Context<Self>,
    ) {
        if self.active.as_deref() == Some(id) {
            return;
        }
        let default_mode = self.settings.panel_mode;
        if let Some(book) = self.books.iter_mut().find(|b| b.id == id)
            && book.editable()
            && book.panel_mode.unwrap_or(default_mode) != mode
        {
            book.panel_mode = Some(mode);
            book.invalidate_output_on_edit();
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window_for(Some(id), false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    fn start_update(&mut self, silent: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.update_state.is_busy()
            || matches!(
                self.update_state,
                UpdateState::ManagedExternally { .. } | UpdateState::ReadyToRestart { .. }
            )
        {
            return;
        }
        self.update_generation = self.update_generation.wrapping_add(1);
        let generation = self.update_generation;
        let cancel = updater::new_cancel_token();
        self.update_cancel = Some(cancel.clone());
        self.update_restart_path = None;
        if !silent {
            self.update_state = UpdateState::Checking;
            cx.notify();
        }
        let receiver = updater::spawn_update(self.root.join("updates"), cancel);
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = receiver.recv().await {
                let mut stop = false;
                let updated = this.update(cx, |view, cx| {
                    if view.update_generation != generation {
                        stop = true;
                        return;
                    }
                    match event {
                        UpdateEvent::ManagedExternally { label, command } => {
                            view.update_cancel = None;
                            view.update_state = UpdateState::ManagedExternally { label, command };
                            stop = true;
                        }
                        UpdateEvent::UpToDate => {
                            view.update_cancel = None;
                            view.update_state = UpdateState::UpToDate;
                            stop = true;
                        }
                        UpdateEvent::Downloading {
                            version,
                            done,
                            total,
                        } => {
                            view.update_state = UpdateState::Downloading {
                                version,
                                done,
                                total,
                            };
                        }
                        UpdateEvent::Installing { version } => {
                            view.update_cancel = None;
                            view.update_state = UpdateState::Installing { version };
                        }
                        UpdateEvent::ReadyToRestart {
                            version,
                            restart_path,
                        } => {
                            view.update_cancel = None;
                            view.update_restart_path = restart_path;
                            view.update_state = UpdateState::ReadyToRestart { version };
                            stop = true;
                        }
                        UpdateEvent::Failed(message) => {
                            view.update_cancel = None;
                            view.update_state = if silent {
                                UpdateState::Idle
                            } else {
                                UpdateState::Error(message)
                            };
                            stop = true;
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() || stop {
                    break;
                }
            }
        })
        .detach();
    }

    fn restart_to_update(&mut self, cx: &mut Context<Self>) {
        if !self.can_close(cx) {
            return;
        }
        #[cfg(feature = "fake-ui")]
        {
            let version = match &self.update_state {
                UpdateState::ReadyToRestart { version } => version.clone(),
                _ => return,
            };
            self.update_state = UpdateState::UpToDate;
            self.update_restart_path = None;
            self.notice = Some(format!("Simulated restart into Kindle Thing v{version}."));
            cx.notify();
        }
        #[cfg(not(feature = "fake-ui"))]
        {
            if !matches!(self.update_state, UpdateState::ReadyToRestart { .. }) {
                return;
            }
            self._ipc_guard = None;
            self._instance_lock = None;
            if let Some(path) = self.update_restart_path.take() {
                cx.set_restart_path(path);
            }
            cx.restart();
        }
    }

    fn open_output_folder(&self) {
        let dir = self.root.join("books");
        let _ = std::fs::create_dir_all(&dir);
        crate::platform::open_folder(&dir);
    }

    fn reveal_logs(&self) {
        let log = self.root.join("engine.log");
        if log.exists() {
            crate::platform::reveal_path(&log);
        } else {
            let _ = std::fs::create_dir_all(&self.root);
            crate::platform::open_folder(&self.root);
        }
    }

    #[cfg(feature = "fake-ui")]
    fn toggle_fps(&mut self, cx: &mut Context<Self>) {
        self.show_fps = !self.show_fps;
        cx.notify();
    }

    #[cfg(feature = "fake-ui")]
    fn fake_toggle_usb(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        let next = !self.device_detected;
        self.send(Request::FakeSetPlugged(next));
        cx.notify();
    }

    #[cfg(feature = "fake-ui")]
    fn fake_add_sample(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let seq = self.fake_sample_seq;
        self.fake_sample_seq = self.fake_sample_seq.saturating_add(1);
        let path = crate::engine::fake::create_extra_sample_source(&self.root, seq);
        self.import_paths(vec![path], window, cx);
    }

    #[cfg(feature = "fake-ui")]
    fn fake_reset(&mut self, cx: &mut Context<Self>) {
        if self.active.is_some() || self.splitting_id.is_some() {
            return;
        }
        if let Some(cancel) = self.update_cancel.take() {
            cancel.cancel();
        }
        self.update_generation = self.update_generation.wrapping_add(1);
        self.update_state = UpdateState::Idle;
        self.update_restart_path = None;
        let _ = std::fs::remove_dir_all(self.root.join("books"));
        let _ = std::fs::remove_dir_all(self.root.join("fake-sources"));
        let _ = std::fs::remove_dir_all(self.root.join("fake-covers"));
        let _ = std::fs::remove_dir_all(self.root.join("fake-calibre"));
        let _ = std::fs::remove_dir_all(self.root.join("sdr-backups"));
        self.cover_cache.clear(cx);
        self.online_search.cover_cache.clear(cx);
        self.online_search.results = None;
        self.online_search.detail = None;
        self.online_search.downloads = crate::engine::downloads::DownloadQueueSnapshot::default();
        self.online_search.rebuild_search_rows();
        self.online_search.rebuild_detail_rows();
        self.online_search.rebuild_downloads_kinds();
        self.online_search.loading = false;
        self.online_search.show_downloads = false;
        self.online_search_view = false;
        self.zlib_session = ZlibSession::default();
        self.zlib_auth_busy = false;
        self.zlib_auth_error = None;
        self.zlib_domain_probes.clear();
        self.pending_download_prefills.clear();
        self.pending_lookup_counts.clear();
        self.clear_remote_covers(cx);
        self.pending_inspects.clear();
        self.in_flight_inspects.clear();
        self.selected_queue_ids.clear();
        self.selected_completed_ids.clear();
        self.selected_calibre_dirs.clear();
        self.selected_device_paths.clear();
        self.selection_anchor = None;
        self.focused_row_index = None;
        self.close_metadata_modal();
        self.close_bulk_modal();
        self.close_device_metadata_modal();
        self.command_palette.close_immediate();
        self.books = crate::engine::fake::seed_sample_books(&self.root);
        self.completed_view = false;
        self.device_view = false;
        self.calibre_view = false;
        self.reader_notes_view = false;
        self.device_books.clear();
        self.device_loading = false;
        self.calibre_root = None;
        self.calibre_books.clear();
        self.calibre_total_candidates = 0;
        self.calibre_loading = false;
        self.pending_calibre_scan = None;
        self.reader_notes.loading = false;
        self.reader_notes.loaded_once = false;
        self.reader_notes.clippings.clear();
        self.reader_notes.vocab.clear();
        self.sdr_backups.clear();
        self.sdr_busy = false;
        self.book_toc_cache.clear();
        self.book_toc_loading.clear();
        self.pending_live_preview_book_id = None;
        self.cancelling_id = None;
        self.splitting_id = None;
        self.notice = None;
        self.fake_sample_seq = 0;
        self.invalidate_book_caches();
        self.invalidate_device_cache();
        self.invalidate_calibre_cache();
        self.persist();
        self.sync_book_window(true, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }
}

fn book_source_ext(book: &Book) -> String {
    if let Some(ref ext) = book.cached_source_ext {
        return ext.clone();
    }
    resolved_source_extension(&book.source)
}

fn book_is_pdf(book: &Book) -> bool {
    if let Some(ref ext) = book.cached_source_ext {
        return ext == "pdf";
    }
    resolved_source_extension(&book.source) == "pdf"
}

fn resolved_source_extension(source: &Path) -> String {
    if source.is_dir()
        && crate::engine::calibre::is_calibre_book_folder(source)
        && let Ok(entry) = crate::engine::calibre::parse_calibre_book_folder(source)
    {
        return entry
            .primary_file
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
    }
    source
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

pub(super) fn device_entry_key(entry: &crate::engine::device::RemoteBookEntry) -> String {
    if !entry.documents_path.is_empty() {
        entry.documents_path.clone()
    } else if !entry.relative_path.is_empty() {
        entry.relative_path.clone()
    } else {
        entry.filename.clone()
    }
}

fn is_cover_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "webp" | "gif"
            )
        })
}

fn sanitize_file_base_name(raw: &str) -> String {
    let filtered: String = raw
        .chars()
        .map(|c| {
            if matches!(
                c,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0'
            ) || c.is_control()
            {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = filtered.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches([' ', '.']);
    let truncated: String = trimmed.chars().take(80).collect();
    let clean = truncated.trim_matches([' ', '.']);
    if clean.is_empty() {
        "Comic".to_owned()
    } else {
        clean.to_owned()
    }
}

fn normalize_match_key(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn remote_filename_stem(filename: &str) -> &str {
    let leaf = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    let stem = match leaf.rsplit_once('.') {
        Some((s, ext)) if !s.is_empty() && !ext.is_empty() => s,
        _ => leaf,
    };
    if let Some((prefix, suffix)) = stem.rsplit_once('-')
        && !prefix.is_empty()
        && suffix.len() == 16
        && suffix.bytes().all(|b| b.is_ascii_hexdigit())
    {
        prefix
    } else {
        stem
    }
}

fn author_match_tokens(raw: &str) -> Vec<String> {
    raw.split(|c: char| !c.is_alphanumeric())
        .filter(|tok| tok.chars().count() >= 2)
        .map(str::to_lowercase)
        .collect()
}

fn authors_loosely_match(a: &str, b: &str) -> bool {
    let norm_a = normalize_match_key(a);
    let norm_b = normalize_match_key(b);
    if norm_a.is_empty() || norm_b.is_empty() {
        return true;
    }
    if norm_a == norm_b || norm_a.contains(&norm_b) || norm_b.contains(&norm_a) {
        return true;
    }
    let tok_a = author_match_tokens(a);
    let tok_b = author_match_tokens(b);
    if tok_a.is_empty() || tok_b.is_empty() {
        return norm_a == norm_b;
    }
    let (shorter, longer) = if tok_a.len() <= tok_b.len() {
        (&tok_a, &tok_b)
    } else {
        (&tok_b, &tok_a)
    };
    shorter.iter().all(|t| longer.contains(t))
}

/// Details about a matching book already stored on the connected Kindle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DeviceBookMatch {
    pub documents_path: String,
    pub format: String,
    pub is_drm_protected: bool,
    pub is_kfx: bool,
}

impl DeviceBookMatch {
    pub(super) fn is_upgradeable_to_kfx(&self) -> bool {
        !self.is_kfx
            && !self.is_drm_protected
            && matches!(
                self.format.as_str(),
                "MOBI" | "AZW3" | "AZW" | "PRC" | "EPUB" | "PDF" | "TXT"
            )
    }

    fn priority(&self) -> u8 {
        if self.is_kfx && !self.is_drm_protected {
            4
        } else if self.is_upgradeable_to_kfx() {
            3
        } else if self.is_kfx {
            2
        } else {
            1
        }
    }
}

/// Pre-indexed remote Kindle library lookup built once per device refresh so per-row
/// "On Kindle" & "Upgrade MOBI → KFX" checks run in O(1) hash lookups instead of O(N_device) scans.
#[derive(Default)]
struct RemoteDeviceIndex {
    asins: rustc_hash::FxHashMap<String, DeviceBookMatch>,
    by_title: rustc_hash::FxHashMap<String, Vec<(String, DeviceBookMatch)>>,
}

impl RemoteDeviceIndex {
    fn from_books(remote_books: &[crate::engine::device::RemoteBookEntry]) -> Self {
        let mut asins: rustc_hash::FxHashMap<String, DeviceBookMatch> =
            rustc_hash::FxHashMap::default();
        let mut by_title: rustc_hash::FxHashMap<String, Vec<(String, DeviceBookMatch)>> =
            rustc_hash::FxHashMap::default();
        asins.reserve(remote_books.len());
        by_title.reserve(remote_books.len());
        for entry in remote_books {
            let fmt = entry.format.trim().to_ascii_uppercase();
            let info = DeviceBookMatch {
                documents_path: device_entry_key(entry),
                is_kfx: fmt == "KFX",
                format: fmt,
                is_drm_protected: entry.is_drm_protected,
            };
            if let Some(norm_asin) = entry
                .asin
                .as_deref()
                .and_then(crate::engine::metadata::normalize_asin)
            {
                let replace = asins
                    .get(&norm_asin)
                    .is_none_or(|prev| info.priority() > prev.priority());
                if replace {
                    asins.insert(norm_asin, info.clone());
                }
            }
            let remote_title_raw = if entry.title.trim().is_empty() {
                remote_filename_stem(&entry.filename)
            } else {
                entry.title.as_str()
            };
            let norm_title = normalize_match_key(remote_title_raw);
            if !norm_title.is_empty() {
                by_title
                    .entry(norm_title)
                    .or_default()
                    .push((entry.author.clone(), info));
            }
        }
        Self { asins, by_title }
    }

    fn is_empty(&self) -> bool {
        self.asins.is_empty() && self.by_title.is_empty()
    }

    fn find_match(&self, title: &str, author: &str, asin: &str) -> Option<&DeviceBookMatch> {
        if self.is_empty() {
            return None;
        }
        if let Some(target_asin) = crate::engine::metadata::normalize_asin(asin)
            && let Some(m) = self.asins.get(target_asin.as_str())
        {
            return Some(m);
        }
        let norm_title = normalize_match_key(title);
        if norm_title.is_empty() {
            return None;
        }
        let entries = self.by_title.get(&norm_title)?;
        let has_author = !author.trim().is_empty();
        entries
            .iter()
            .filter(|(remote_author, _)| {
                !has_author
                    || remote_author.trim().is_empty()
                    || authors_loosely_match(author, remote_author)
            })
            .max_by_key(|(_, m)| m.priority())
            .map(|(_, m)| m)
    }

    fn find_match_with_series(
        &self,
        title: &str,
        author: &str,
        asin: &str,
        series: &str,
        series_index: &str,
    ) -> Option<&DeviceBookMatch> {
        if let Some(m) = self.find_match(title, author, asin) {
            return Some(m);
        }
        if series.trim().is_empty() {
            return None;
        }
        for fmt in [
            SeriesTitleFormat::PrefixSeries,
            SeriesTitleFormat::SuffixSeries,
        ] {
            let (formatted_title, _) = crate::engine::metadata::resolve_series_kfx_metadata(
                title,
                "",
                series,
                series_index,
                fmt,
            );
            if formatted_title != title.trim()
                && let Some(m) = self.find_match(&formatted_title, author, asin)
            {
                return Some(m);
            }
        }
        None
    }

    #[cfg(test)]
    fn matches(&self, title: &str, author: &str, asin: &str) -> bool {
        self.find_match(title, author, asin).is_some()
    }

    #[cfg(test)]
    fn matches_with_series(
        &self,
        title: &str,
        author: &str,
        asin: &str,
        series: &str,
        series_index: &str,
    ) -> bool {
        self.find_match_with_series(title, author, asin, series, series_index)
            .is_some()
    }
}

/// Pre-indexed local queue lookup built inside `invalidate_book_caches` so duplicate checks
/// and Online Search "In Queue" badges run in O(1) hash lookups.
#[derive(Default)]
struct LocalLibraryIndex {
    /// Active (non-complete) queue counts by normalized ASIN.
    queue_asins: rustc_hash::FxHashMap<String, usize>,
    /// Active (non-complete) queue counts by normalized ISBN.
    queue_isbns: rustc_hash::FxHashMap<String, usize>,
    /// Active (non-complete) queue entries `(book_id, author)` by normalized title.
    queue_by_title: rustc_hash::FxHashMap<String, Vec<(String, String)>>,
    /// All known books (queue + completed) for Online Search "In Queue" detection.
    all_asins: rustc_hash::FxHashSet<String>,
    all_isbns: rustc_hash::FxHashSet<String>,
    all_by_title: rustc_hash::FxHashMap<String, Vec<String>>,
}

impl LocalLibraryIndex {
    fn from_books(books: &[Book]) -> Self {
        let mut idx = Self::default();
        for book in books {
            let norm_asin = crate::engine::metadata::normalize_asin(&book.asin);
            let norm_isbn = crate::engine::metadata::normalize_isbn(&book.isbn);
            let norm_title = normalize_match_key(&book.title);
            let is_active_queue = book.status != Status::Complete;
            if let Some(a) = norm_asin {
                if is_active_queue {
                    *idx.queue_asins.entry(a.clone()).or_insert(0) += 1;
                }
                idx.all_asins.insert(a);
            }
            if let Some(i) = norm_isbn {
                if is_active_queue {
                    *idx.queue_isbns.entry(i.clone()).or_insert(0) += 1;
                }
                idx.all_isbns.insert(i);
            }
            if !norm_title.is_empty() {
                if is_active_queue {
                    idx.queue_by_title
                        .entry(norm_title.clone())
                        .or_default()
                        .push((book.id.clone(), book.author.clone()));
                }
                idx.all_by_title
                    .entry(norm_title)
                    .or_default()
                    .push(book.author.clone());
            }
        }
        idx
    }

    fn is_duplicate_in_queue(&self, book: &Book) -> bool {
        if book.status == Status::Complete {
            return false;
        }
        if let Some(a) = crate::engine::metadata::normalize_asin(&book.asin)
            && self.queue_asins.get(&a).copied().unwrap_or(0) > 1
        {
            return true;
        }
        if let Some(i) = crate::engine::metadata::normalize_isbn(&book.isbn)
            && self.queue_isbns.get(&i).copied().unwrap_or(0) > 1
        {
            return true;
        }
        let norm_title = normalize_match_key(&book.title);
        if norm_title.is_empty() {
            return false;
        }
        let Some(entries) = self.queue_by_title.get(&norm_title) else {
            return false;
        };
        if entries.len() <= 1 {
            return false;
        }
        let has_author = !book.author.trim().is_empty();
        entries.iter().any(|(other_id, other_author)| {
            other_id != &book.id
                && (!has_author
                    || other_author.trim().is_empty()
                    || authors_loosely_match(&book.author, other_author))
        })
    }

    fn has_match(&self, title: &str, author: &str, asin: &str, isbn: &str) -> bool {
        if let Some(a) = crate::engine::metadata::normalize_asin(asin)
            && self.all_asins.contains(&a)
        {
            return true;
        }
        if let Some(i) = crate::engine::metadata::normalize_isbn(isbn)
            && self.all_isbns.contains(&i)
        {
            return true;
        }
        let norm_title = normalize_match_key(title);
        if norm_title.is_empty() {
            return false;
        }
        let Some(authors) = self.all_by_title.get(&norm_title) else {
            return false;
        };
        let has_author = !author.trim().is_empty();
        authors.iter().any(|existing_author| {
            !has_author
                || existing_author.trim().is_empty()
                || authors_loosely_match(author, existing_author)
        })
    }
}

#[cfg(test)]
pub(super) fn matches_remote_device_books(
    title: &str,
    author: &str,
    asin: &str,
    remote_books: &[crate::engine::device::RemoteBookEntry],
) -> bool {
    RemoteDeviceIndex::from_books(remote_books).matches(title, author, asin)
}

fn search_tokens(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|t| !t.is_empty())
        .collect()
}

fn book_matches_tokens(book: &Book, preset_name: Option<&str>, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let title = book.title.to_lowercase();
    let author = book.author.to_lowercase();
    let series = book.series.to_lowercase();
    let series_index =
        crate::engine::metadata::normalize_series_index(&book.series_index).to_lowercase();
    let isbn = book.isbn.to_lowercase();
    let asin = book.asin.to_lowercase();
    let publisher = book.publisher.to_lowercase();
    let language = book.language.to_lowercase();
    let tags: Vec<String> = book.tags.iter().map(|tag| tag.to_lowercase()).collect();
    let status = book.status.label().to_lowercase();
    let message = book.message.to_lowercase();
    let kind_label = if book.kind == "comic" {
        if book.direction == "rtl" {
            "manga comic"
        } else {
            "comic"
        }
    } else {
        "book"
    };
    let preset = preset_name.map(str::to_lowercase).unwrap_or_default();
    let source_name = book
        .source
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_lowercase)
        .unwrap_or_default();

    tokens.iter().all(|tok| {
        let t = tok.as_str();
        title.contains(t)
            || author.contains(t)
            || series.contains(t)
            || (!series_index.is_empty() && {
                let idx_tok = t.trim_start_matches('#');
                !idx_tok.is_empty() && series_index.contains(idx_tok)
            })
            || isbn.contains(t)
            || asin.contains(t)
            || publisher.contains(t)
            || language.contains(t)
            || tags.iter().any(|tag| tag.contains(t))
            || kind_label.contains(t)
            || status.contains(t)
            || message.contains(t)
            || preset.contains(t)
            || source_name.contains(t)
    })
}

fn preset_matches_tokens(preset: &SavedTypographyPreset, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let name = preset.name.to_lowercase();
    let summary = preset.summary().to_lowercase();
    let base = preset.typography.preset.label().to_lowercase();
    tokens.iter().all(|tok| {
        let t = tok.as_str();
        name.contains(t) || summary.contains(t) || base.contains(t)
    })
}

#[cfg(test)]
mod list_search_tests {
    use super::{
        book_matches_tokens, matches_remote_device_books, preset_matches_tokens, search_tokens,
    };
    use crate::{
        engine::{
            device::RemoteBookEntry,
            typography::{ReadingPreset, TypographyConfig},
        },
        model::Book,
        settings::SavedTypographyPreset,
    };
    use std::path::PathBuf;

    #[test]
    fn book_and_preset_search_support_multi_token_matching() {
        let mut book = Book::new(PathBuf::from("/tmp/dune.epub"));
        book.kind = "book".into();
        book.title = "Dune".into();
        book.author = "Frank Herbert".into();
        book.series = "Dune Chronicles".into();
        book.isbn = "9780441172719".into();
        book.asin = "B00B7NPRY8".into();
        book.publisher = "Ace Books".into();
        book.language = "en".into();
        book.tags = vec!["Science Fiction".into(), "Space Opera".into()];

        assert!(book_matches_tokens(&book, Some("Classic Novel"), &[]));
        assert!(book_matches_tokens(
            &book,
            Some("Classic Novel"),
            &search_tokens("frank novel")
        ));
        assert!(book_matches_tokens(
            &book,
            None,
            &search_tokens("b00b7npry8 chronicles")
        ));
        assert!(book_matches_tokens(
            &book,
            None,
            &search_tokens("ace opera")
        ));
        assert!(book_matches_tokens(
            &book,
            None,
            &search_tokens("science en")
        ));
        assert!(!book_matches_tokens(
            &book,
            Some("Classic Novel"),
            &search_tokens("frank manga")
        ));
        assert!(!book_matches_tokens(
            &book,
            None,
            &search_tokens("ace fantasy")
        ));

        let preset = SavedTypographyPreset::new(
            "Late Night Sci-Fi",
            TypographyConfig::from_preset(ReadingPreset::Novel),
        );
        assert!(preset_matches_tokens(
            &preset,
            &search_tokens("night novel")
        ));
        assert!(!preset_matches_tokens(&preset, &search_tokens("technical")));
    }

    #[test]
    fn matches_remote_device_books_handles_asin_title_author_filename_and_empty_guards() {
        let remote = vec![
            RemoteBookEntry {
                handle: 1,
                filename: "Dune-0123456789abcdef.kfx".into(),
                size: 1024,
                relative_path: "Frank Herbert/Dune-0123456789abcdef.kfx".into(),
                title: "Dune".into(),
                author: "Herbert, Frank".into(),
                format: "KFX".into(),
                asin: Some("B00B7NPRY8".into()),
                hash_prefix: Some("0123456789abcdef".into()),
                cover_jpeg: None,
                ..Default::default()
            },
            RemoteBookEntry {
                handle: 2,
                filename: "The_Hobbit-fedcba9876543210.kfx".into(),
                size: 2048,
                relative_path: "The_Hobbit-fedcba9876543210.kfx".into(),
                title: String::new(),
                author: String::new(),
                format: "KFX".into(),
                asin: None,
                hash_prefix: Some("fedcba9876543210".into()),
                cover_jpeg: None,
                ..Default::default()
            },
            RemoteBookEntry {
                handle: 3,
                filename: "Foundation.kfx".into(),
                size: 1500,
                relative_path: "Foundation.kfx".into(),
                title: "Foundation".into(),
                author: "Isaac Asimov".into(),
                format: "KFX".into(),
                asin: None,
                hash_prefix: None,
                cover_jpeg: None,
                ..Default::default()
            },
        ];

        // ASIN match (case-insensitive & even if title differs)
        assert!(matches_remote_device_books(
            "Dune (Deluxe Edition)",
            "Someone Else",
            "b00b7npry8",
            &remote
        ));

        // Title + author match across "First Last" vs "Last, First"
        assert!(matches_remote_device_books(
            "Dune!",
            "Frank Herbert",
            "",
            &remote
        ));

        // Filename stem fallback when remote title is empty (stripping Kindle Thing hash suffix)
        assert!(matches_remote_device_books(
            "The Hobbit",
            "J. R. R. Tolkien",
            "",
            &remote
        ));

        // Non-match when same title has a different author
        assert!(!matches_remote_device_books(
            "Foundation",
            "Jane Doe",
            "",
            &remote
        ));
        assert!(!matches_remote_device_books(
            "Dune",
            "Brian Herbert",
            "",
            &remote
        ));

        // Empty guards
        assert!(!matches_remote_device_books("", "", "", &remote));
        assert!(!matches_remote_device_books(
            "Dune",
            "Frank Herbert",
            "B00B7NPRY8",
            &[]
        ));

        // Matches formatted PrefixSeries and SuffixSeries KFX titles on Kindle
        let series_remote = vec![
            RemoteBookEntry {
                handle: 10,
                filename: "The Stormlight Archive 01 - The Way of Kings-aaaaaaaaaaaaaaaa.kfx"
                    .into(),
                size: 2048,
                relative_path: "The Stormlight Archive 01 - The Way of Kings-aaaaaaaaaaaaaaaa.kfx"
                    .into(),
                title: "The Stormlight Archive 01 - The Way of Kings".into(),
                author: "Brandon Sanderson".into(),
                format: "KFX".into(),
                asin: None,
                hash_prefix: None,
                cover_jpeg: None,
                ..Default::default()
            },
            RemoteBookEntry {
                handle: 11,
                filename: "Words of Radiance (The Stormlight Archive #2)-bbbbbbbbbbbbbbbb.kfx"
                    .into(),
                size: 2048,
                relative_path: "Words of Radiance (The Stormlight Archive #2)-bbbbbbbbbbbbbbbb.kfx"
                    .into(),
                title: "Words of Radiance (The Stormlight Archive #2)".into(),
                author: "Brandon Sanderson".into(),
                format: "KFX".into(),
                asin: None,
                hash_prefix: None,
                cover_jpeg: None,
                ..Default::default()
            },
        ];
        let idx = super::RemoteDeviceIndex::from_books(&series_remote);
        assert!(idx.matches_with_series(
            "The Way of Kings",
            "Brandon Sanderson",
            "",
            "The Stormlight Archive",
            "1",
        ));
        assert!(idx.matches_with_series(
            "Words of Radiance",
            "Brandon Sanderson",
            "",
            "The Stormlight Archive",
            "2",
        ));
        assert!(!idx.matches_with_series(
            "Oathbringer",
            "Brandon Sanderson",
            "",
            "The Stormlight Archive",
            "3",
        ));

        // Queue search also matches series_index tokens (`#3` and `3`)
        let mut s_book = Book::new(PathBuf::from("/tmp/oath.epub"));
        s_book.kind = "book".into();
        s_book.title = "Oathbringer".into();
        s_book.series = "The Stormlight Archive".into();
        s_book.series_index = "03.0".into();
        assert!(book_matches_tokens(
            &s_book,
            None,
            &search_tokens("stormlight #3")
        ));
        assert!(book_matches_tokens(
            &s_book,
            None,
            &search_tokens("stormlight 3")
        ));
        assert!(!book_matches_tokens(
            &s_book,
            None,
            &search_tokens("stormlight #4")
        ));
    }
}
