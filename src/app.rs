mod actions;
mod book_window;
mod components;
mod cover_cache;
mod events;
mod preset_window;
mod preview_window;
mod ui;
mod window_vlist;

use crate::{
    appearance,
    engine::{Engine, Request, calibre::CalibreBookEntry},
    model::{Book, Status},
    settings::{ComicPanelMode, SavedTypographyPreset, Settings, SpreadMode},
    updater::{self, UpdateEvent, UpdateState},
};
#[cfg(not(feature = "fake-ui"))]
use crate::{model::restore_books, platform::InstanceIpcGuard};
use book_window::{BookDetailsSnapshot, BookDetailsWindow};
use components::{CachedSettingsHeaderView, CachedTitleBarView};
use cover_cache::CoverThumbCache;
use gpui_kit::{
    component::{
        TitleBar,
        input::{InputEvent, InputState},
    },
    *,
};
use preset_window::PresetEditorWindow;
use preview_window::ComicPreviewWindow;
use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};
use window_vlist::{StickyScrollHandle, sticky_virtual_page};

const MAX_IN_FLIGHT_INSPECTS: usize = 4;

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

#[cfg(feature = "fake-ui")]
struct FakeSandboxGuard(PathBuf);

#[cfg(feature = "fake-ui")]
impl Drop for FakeSandboxGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct KindleThing {
    books: Vec<Book>,
    settings: Settings,
    completed_view: bool,
    device_view: bool,
    calibre_view: bool,
    settings_view: bool,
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
    device_free_bytes: Option<u64>,
    device_total_bytes: Option<u64>,
    device_books: Vec<crate::engine::device::RemoteBookEntry>,
    device_loading: bool,
    device_search_input: Entity<InputState>,
    calibre_root: Option<PathBuf>,
    calibre_books: Vec<CalibreBookEntry>,
    calibre_total_candidates: usize,
    calibre_loading: bool,
    calibre_search_input: Entity<InputState>,
    calibre_unqueued_count: usize,
    queue_search_input: Entity<InputState>,
    completed_search_input: Entity<InputState>,
    preset_search_input: Entity<InputState>,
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
    cover_cache: CoverThumbCache,
    pending_inspects: VecDeque<(String, PathBuf)>,
    in_flight_inspects: HashSet<String>,
    title_bar_view: Entity<CachedTitleBarView>,
    settings_header_view: Entity<CachedSettingsHeaderView>,
    notice: Option<String>,
    active: Option<String>,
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
    preset_window: Option<(AnyWindowHandle, Entity<PresetEditorWindow>)>,
    preview_window: Option<(AnyWindowHandle, Entity<ComicPreviewWindow>)>,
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
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        #[cfg(feature = "fake-ui")]
        let fake_sandbox = FakeSandboxGuard(root.clone());
        let mut app = Self {
            books,
            settings,
            completed_view: false,
            device_view: false,
            calibre_view: false,
            settings_view: false,
            root,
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
            device_free_bytes: None,
            device_total_bytes: None,
            device_books: Vec::new(),
            device_loading: false,
            device_search_input,
            calibre_root: None,
            calibre_books: Vec::new(),
            calibre_total_candidates: 0,
            calibre_loading: false,
            calibre_search_input,
            calibre_unqueued_count: 0,
            queue_search_input,
            completed_search_input,
            preset_search_input,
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
            cover_cache: CoverThumbCache::new(),
            pending_inspects: VecDeque::new(),
            in_flight_inspects: HashSet::new(),
            title_bar_view,
            settings_header_view,
            notice: notice.or(settings_notice),
            active: None,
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
            preset_window: None,
            preview_window: None,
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
                    while let Ok(event) = receiver.recv().await {
                        if this
                            .update_in(cx, |view, window, cx| view.handle_event(event, window, cx))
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

    pub fn can_close(&mut self, cx: &mut Context<Self>) -> bool {
        if matches!(self.update_state, UpdateState::Installing { .. }) {
            self.notice =
                Some("Finishing update installation. Wait a moment before closing.".into());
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
            self.cover_cache.clear(cx);
            let book_win = self.book_window.take();
            self.book_window_id = None;
            let preset_win = self.preset_window.take();
            let preview_win = self.preview_window.take();
            if book_win.is_some() || preset_win.is_some() || preview_win.is_some() {
                cx.spawn(async move |_, cx| {
                    if let Some((win_handle, view)) = book_win {
                        let _ = win_handle.update(cx, |_, window, cx| {
                            view.update(cx, |win, cx| win.flush_on_close(window, cx));
                            window.remove_window();
                        });
                    }
                    if let Some((win_handle, view)) = preset_win {
                        let _ = win_handle.update(cx, |_, window, cx| {
                            view.update(cx, |win, cx| win.auto_save_on_close(cx));
                            window.remove_window();
                        });
                    }
                    if let Some((win_handle, _)) = preview_win {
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
        let result = (|| -> anyhow::Result<()> {
            std::fs::create_dir_all(&self.root)?;
            let temporary = self.root.join("queue.tmp");
            std::fs::write(&temporary, serde_json::to_vec_pretty(&self.books)?)?;
            crate::platform::replace_file(&temporary, &self.root.join("queue.json"))?;
            Ok(())
        })();
        if let Err(error) = result {
            self.notice = Some(format!("Couldn't save the queue: {error}"));
        }
    }

    pub(super) fn cover_thumb_for(
        &mut self,
        path: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        path.and_then(|p| self.cover_cache.get_or_request(p, cx))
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
        for book in &self.books {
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
    }

    pub(super) fn invalidate_device_cache(&mut self) {
        self.device_cache.invalidate();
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
            if !tokens.is_empty() {
                let lower = entry.filename.to_lowercase();
                if !tokens.iter().all(|tok| lower.contains(tok.as_str())) {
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
        for source in paths {
            let source = match source.canonicalize() {
                Ok(source) => crate::platform::clean_path(source),
                Err(error) => {
                    self.notice = Some(format!("Couldn't read {}: {error}", source.display()));
                    continue;
                }
            };
            if source.is_dir()
                && !crate::engine::calibre::is_calibre_book_folder(&source)
                && crate::engine::calibre::is_calibre_library_root(&source)
            {
                calibre_lib_to_open = Some(source);
                continue;
            }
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
        Some(BookDetailsSnapshot {
            is_active: self.active.as_deref() == Some(book.id.as_str()),
            any_active: self.active.is_some(),
            engine_ready: self.engine_ready(),
            default_panel_mode: self.settings.panel_mode,
            presets: self.settings.typography_presets.clone(),
            book,
        })
    }

    pub(super) fn open_book_details_window(&mut self, id: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let Ok((existing_win, snapshot)) = this.read_with(cx, |app, _| {
                (app.book_window.clone(), app.book_details_snapshot(&id))
            }) else {
                return;
            };
            let Some(snapshot) = snapshot else {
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
                    let _ = this.update(cx, |app, _| app.book_window_id = Some(id));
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
            let _ = this.update(cx, |app, cx| match opened {
                Ok(handle) => {
                    app.book_window = Some(handle);
                    app.book_window_id = Some(id);
                }
                Err(err) => {
                    app.notice = Some(format!("Couldn't open book details window: {err}"));
                    cx.notify();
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
                let _ = this.update(cx, |app, _| app.book_window = None);
            }
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_book_metadata_edit(
        &mut self,
        book_id: &str,
        title: String,
        author: String,
        series: String,
        series_index: String,
        isbn: String,
        asin: String,
        persist_now: bool,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        let mut auto_lookup: Option<(String, String, String, String, String)> = None;
        if let Some(book) = self.books.iter_mut().find(|book| {
            book.id == book_id
                && self.active.as_deref() != Some(book.id.as_str())
                && book.editable()
        }) {
            let title_changed = book.title != title;
            let author_changed = book.author != author;
            let series_changed = book.series != series || book.series_index != series_index;
            let output_meta_changed = title_changed || author_changed || series_changed;
            let isbn_changed = book.isbn != isbn;
            let asin_changed = book.asin != asin;
            let effective_asin_changed = crate::engine::metadata::normalize_asin(&book.asin)
                != crate::engine::metadata::normalize_asin(&asin);

            if output_meta_changed || isbn_changed || asin_changed {
                book.title = title;
                if author_changed {
                    book.author = author;
                    book.author_edited = true;
                }
                if series_changed {
                    book.series = series;
                    book.series_index = series_index;
                    book.series_edited = true;
                }
                if isbn_changed {
                    book.isbn = isbn;
                    book.isbn_edited = true;
                    book.isbn_pending_lookup = true;
                }
                if asin_changed {
                    book.asin = asin;
                    book.asin_edited = true;
                }
                if output_meta_changed || effective_asin_changed {
                    book.invalidate_output_on_edit();
                }
                changed = true;
            }

            if persist_now && book.isbn_pending_lookup {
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
            self.persist();
            self.sync_book_window(false, cx);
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
        if !self.running {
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
                book.to_convert_job(&self.settings)
            };
            let request = Request::Run {
                job,
                copy: self.copy_mode,
            };
            if self.send(request) {
                self.active = Some(identity);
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
            cx.notify();
            return;
        }
        self.running = false;
        self.batch_total = 0;
        self.batch_completed = 0;
        self.invalidate_book_caches();
        self.persist();
        self.sync_book_window(false, cx);
        cx.notify();
    }

    pub(super) fn remove_book(&mut self, identity: &str, cx: &mut Context<Self>) {
        if self.active.as_deref() == Some(identity) {
            return;
        }
        let removed_cover = self
            .books
            .iter()
            .find(|b| b.id == identity)
            .and_then(|b| b.cover.clone());
        if let Some(cov) = removed_cover {
            self.cover_cache.invalidate(&cov, cx);
        }
        self.pending_inspects.retain(|(id, _)| id != identity);
        self.in_flight_inspects.remove(identity);
        let before_pending = self.pending.len();
        self.pending.retain(|id| id != identity);
        let removed_pending = before_pending - self.pending.len();
        self.batch_total = self.batch_total.saturating_sub(removed_pending);
        self.books.retain(|book| book.id != identity);
        if uuid::Uuid::parse_str(identity).is_ok() {
            let _ = std::fs::remove_dir_all(self.root.join("books").join(identity));
        }
        self.invalidate_book_caches();
        self.persist();
        self.sync_book_window(false, cx);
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
        self.completed_view = false;
        self.invalidate_book_caches();
        self.persist();
        self.sync_book_window(true, cx);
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
        let mut changed = false;
        for book in &mut self.books {
            if book.status == Status::Ready
                && self.active.as_deref() != Some(book.id.as_str())
                && book
                    .source
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
            {
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.persist();
        }
        cx.notify();
    }

    fn toggle_auto_generate_covers(&mut self, cx: &mut Context<Self>) {
        self.settings.auto_generate_covers = !self.settings.auto_generate_covers;
        self.persist_settings();
        cx.notify();
    }

    pub(super) fn open_preset_editor_window(
        &mut self,
        preset_id: Option<String>,
        assign_to_book_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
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
                let reused = win_handle.update(cx, |_, window, cx| {
                    view.update(cx, |win, cx| {
                        win.load_preset(existing_u, assign_u, window, cx);
                    });
                    window.activate_window();
                });
                if reused.is_ok() {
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
                            PresetEditorWindow::new(parent, existing, assign_to_book_id, window, cx)
                        })
                    },
                )
            });
            let _ = this.update(cx, |app, cx| match opened {
                Ok(handle) => app.preset_window = Some(handle),
                Err(err) => {
                    app.notice = Some(format!("Couldn't open preset editor: {err}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn upsert_typography_preset(
        &mut self,
        preset: SavedTypographyPreset,
        assign_to_book_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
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
        self.persist_settings();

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
        if books_changed {
            self.persist();
        }
        self.invalidate_presets_cache();
        self.sync_book_window(false, cx);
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
        cx.notify();
    }

    fn open_or_pick_calibre(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.calibre_root.is_some() && !self.calibre_books.is_empty() {
            self.calibre_view = true;
            self.device_view = false;
            self.settings_view = false;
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
            return;
        }
        self.calibre_view = true;
        self.device_view = false;
        self.settings_view = false;
        self.calibre_loading = true;
        self.calibre_books.clear();
        self.calibre_total_candidates = 0;
        self.calibre_root = Some(root.clone());
        self.calibre_scroll.scroll_to_top();
        self.invalidate_calibre_cache();
        self.calibre_search_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        if !self.send(Request::ScanCalibreLibrary { root }) {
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
        let folder = self.root.join("books").join(book_id);
        let _ = std::fs::create_dir_all(&folder);
        let thumb_path = folder.join(format!(
            "custom-cover-{}.jpg",
            &uuid::Uuid::new_v4().simple().to_string()[..6]
        ));
        let cov_bytes = match crate::engine::covers::load_custom_cover_jpeg(&path) {
            Ok(b) => b,
            Err(err) => {
                self.notice = Some(err.to_string());
                cx.notify();
                return;
            }
        };
        if std::fs::write(&thumb_path, &cov_bytes).is_err() {
            return;
        }
        if let Some(book) = self.books.iter_mut().find(|b| b.id == book_id)
            && book.editable()
        {
            if let Some(prev) = book.cover.clone() {
                self.cover_cache.invalidate(&prev, cx);
            }
            book.custom_cover = Some(path);
            book.cover = Some(thumb_path);
            book.invalidate_output_on_edit();
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            cx.notify();
        }
    }

    pub(super) fn clear_custom_cover_for_book(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(book) = self.books.iter_mut().find(|b| b.id == id)
            && book.editable()
        {
            if let Some(prev) = book.cover.clone() {
                self.cover_cache.invalidate(&prev, cx);
            }
            book.custom_cover = None;
            book.invalidate_output_on_edit();
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            cx.notify();
        }
    }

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

    fn merge_queued_books(&mut self, is_comic: bool, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() {
            return;
        }
        let matching: Vec<&Book> = self
            .books
            .iter()
            .filter(|b| {
                b.status != Status::Complete
                    && !b.kind.is_empty()
                    && (if is_comic {
                        b.kind == "comic"
                    } else {
                        b.kind == "book"
                            && crate::engine::doc_formats::detect_doc_format(&b.source).is_some()
                    })
            })
            .collect();
        if matching.len() < 2 {
            return;
        }
        let first = matching[0];
        let title = if !first.series.trim().is_empty() {
            format!("{} — Collected Volume", first.series.trim())
        } else {
            format!(
                "{} — Anthology ({} parts)",
                first.title.trim(),
                matching.len()
            )
        };
        let author = first.author.clone();
        let series = first.series.clone();
        let volume = first.series_index.clone();
        let direction = first.direction.clone();
        let paths: Vec<PathBuf> = matching.iter().map(|b| b.source.clone()).collect();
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

    pub(super) fn open_comic_preview_window_for(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        let target_id = id.to_owned();
        cx.spawn(async move |this, cx| {
            let Ok((existing_win, book_info)) = this.read_with(cx, |app, _| {
                let info = app
                    .books
                    .iter()
                    .find(|b| b.id == target_id && b.kind == "comic")
                    .map(|b| (b.id.clone(), b.title.clone(), b.pages.max(1)));
                (app.preview_window.clone(), info)
            }) else {
                return;
            };
            let Some((book_id, book_title, total_pages)) = book_info else {
                return;
            };

            if let Some((win_handle, view)) = existing_win {
                let book_id_u = book_id.clone();
                let book_title_u = book_title.clone();
                let reused = win_handle.update(cx, |_, window, cx| {
                    let win_title = format!("{book_title_u} · Preview");
                    window.set_window_title(&win_title);
                    let state = view.update(cx, |win_view, cx| {
                        win_view.load_book(book_id_u, book_title_u, total_pages, cx)
                    });
                    window.activate_window();
                    state
                });
                if let Ok((page_index, apply_filters, show_panels)) = reused {
                    let _ = this.update(cx, |app, cx| {
                        app.request_comic_preview_for_book(
                            &book_id,
                            page_index,
                            apply_filters,
                            show_panels,
                            cx,
                        );
                    });
                    return;
                }
                let _ = this.update(cx, |app, _| app.preview_window = None);
            }

            let parent = this.clone();
            let win_title = format!("{book_title} · Preview");
            let book_id_w = book_id.clone();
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
                        cx.new(|cx| {
                            ComicPreviewWindow::new(
                                parent,
                                book_id_w,
                                book_title,
                                total_pages,
                                window,
                                cx,
                            )
                        })
                    },
                )
            });
            let _ = this.update(cx, |app, cx| match opened {
                Ok(handle) => {
                    app.preview_window = Some(handle);
                    app.request_comic_preview_for_book(&book_id, 0, true, true, cx);
                }
                Err(err) => {
                    app.notice = Some(format!("Couldn't open preview window: {err}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn request_comic_preview_for_book(
        &mut self,
        book_id: &str,
        page_index: usize,
        apply_filters: bool,
        show_panel_boxes: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() {
            return;
        }
        let Some(book) = self
            .books
            .iter()
            .find(|b| b.id == book_id && b.kind == "comic")
        else {
            return;
        };
        let source = book.source.clone();
        let total = book.pages.max(1);
        let clamped = page_index.min(total - 1);
        let req = crate::engine::preview::ComicPreviewRequest {
            page_index: clamped,
            rtl: book.direction == "rtl",
            panel_mode: book.panel_mode.unwrap_or(self.settings.panel_mode),
            crop_margins: self.settings.crop_margins,
            rainbow_eraser: self.settings.rainbow_eraser,
            auto_contrast: self.settings.auto_contrast,
            apply_filters,
            show_panel_boxes,
        };
        self.send(Request::PreviewComicPage {
            book_id: book_id.to_owned(),
            source,
            request: req,
        });
        cx.notify();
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
        if !self.engine_ready() || self.active.is_some() {
            return;
        }
        self.device_loading = true;
        if !self.send(Request::DeleteDeviceBook { filename }) {
            self.device_loading = false;
        }
        cx.notify();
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
        if let Err(error) = self.settings.save(&self.root) {
            self.notice = Some(format!("Couldn't save settings: {error}"));
        }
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
            self.persist();
        }
    }

    fn set_spread_mode(&mut self, mode: SpreadMode, cx: &mut Context<Self>) {
        if self.settings.spread_mode != mode {
            self.settings.spread_mode = mode;
            self.persist_settings();
            self.invalidate_ready_comics();
            cx.notify();
        }
    }

    fn toggle_crop_margins(&mut self, cx: &mut Context<Self>) {
        self.settings.crop_margins = !self.settings.crop_margins;
        self.persist_settings();
        self.invalidate_ready_comics();
        cx.notify();
    }

    fn toggle_slice_webtoons(&mut self, cx: &mut Context<Self>) {
        self.settings.slice_webtoons = !self.settings.slice_webtoons;
        self.persist_settings();
        self.invalidate_ready_comics();
        cx.notify();
    }

    fn toggle_rainbow_eraser(&mut self, cx: &mut Context<Self>) {
        self.settings.rainbow_eraser = !self.settings.rainbow_eraser;
        self.persist_settings();
        self.invalidate_ready_comics();
        cx.notify();
    }

    fn set_panel_mode(&mut self, mode: ComicPanelMode, cx: &mut Context<Self>) {
        if self.settings.panel_mode != mode {
            self.settings.panel_mode = mode;
            self.persist_settings();
            self.invalidate_ready_comics();
            self.sync_book_window(false, cx);
            cx.notify();
        }
    }

    fn toggle_facing_pages(&mut self, cx: &mut Context<Self>) {
        self.settings.facing_pages = !self.settings.facing_pages;
        self.persist_settings();
        self.invalidate_ready_comics();
        cx.notify();
    }

    fn toggle_webtoon_scroll(&mut self, cx: &mut Context<Self>) {
        self.settings.webtoon_scroll = !self.settings.webtoon_scroll;
        self.persist_settings();
        self.invalidate_ready_comics();
        cx.notify();
    }

    fn toggle_hdv_tiles(&mut self, cx: &mut Context<Self>) {
        self.settings.hdv_tiles = !self.settings.hdv_tiles;
        self.persist_settings();
        self.invalidate_ready_comics();
        cx.notify();
    }

    fn toggle_thumbnails(&mut self, cx: &mut Context<Self>) {
        self.settings.thumbnails = !self.settings.thumbnails;
        self.persist_settings();
        self.invalidate_ready_comics();
        cx.notify();
    }

    fn toggle_auto_contrast(&mut self, cx: &mut Context<Self>) {
        self.settings.auto_contrast = !self.settings.auto_contrast;
        self.persist_settings();
        self.invalidate_ready_comics();
        cx.notify();
    }

    pub(super) fn set_book_panel_mode_for(
        &mut self,
        id: &str,
        mode: ComicPanelMode,
        cx: &mut Context<Self>,
    ) {
        let default_mode = self.settings.panel_mode;
        if let Some(book) = self.books.iter_mut().find(|b| b.id == id)
            && book.editable()
            && book.panel_mode.unwrap_or(default_mode) != mode
        {
            book.panel_mode = Some(mode);
            book.invalidate_output_on_edit();
            self.persist();
            self.sync_book_window(false, cx);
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
        if self.active.is_some() {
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
        self.cover_cache.clear(cx);
        self.pending_inspects.clear();
        self.in_flight_inspects.clear();
        self.books = crate::engine::fake::seed_sample_books(&self.root);
        self.completed_view = false;
        self.device_view = false;
        self.calibre_view = false;
        self.notice = None;
        self.fake_sample_seq = 0;
        self.invalidate_book_caches();
        self.persist();
        self.sync_book_window(true, cx);
        cx.notify();
    }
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
    let isbn = book.isbn.to_lowercase();
    let asin = book.asin.to_lowercase();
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
            || isbn.contains(t)
            || asin.contains(t)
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
    use super::{book_matches_tokens, preset_matches_tokens, search_tokens};
    use crate::{
        engine::typography::{ReadingPreset, TypographyConfig},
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
        assert!(!book_matches_tokens(
            &book,
            Some("Classic Novel"),
            &search_tokens("frank manga")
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
}
