mod components;
mod details;
mod events;
mod preview_window;
mod ui;

use crate::{
    appearance,
    engine::{
        Engine, Request,
        calibre::CalibreBookEntry,
        typography::{ReadingPreset, TypographyConfig},
    },
    model::{Book, Status},
    settings::{ComicPanelMode, Settings, SpreadMode},
    updater::{self, UpdateEvent, UpdateState},
};
#[cfg(not(feature = "fake-ui"))]
use crate::{model::restore_books, platform::InstanceIpcGuard};
use components::{CachedBookCoverView, CachedTitleBarView, CachedTypographyPreviewView};
use gpui_kit::{
    component::{
        TitleBar,
        input::{EditorState, InputEvent, InputState},
    },
    *,
};
use preview_window::ComicPreviewWindow;
use std::{collections::VecDeque, path::PathBuf};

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
    selected: Option<String>,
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
    calibre_root: Option<PathBuf>,
    calibre_books: Vec<CalibreBookEntry>,
    calibre_loading: bool,
    calibre_search_input: Entity<InputState>,
    custom_css_editor: Entity<EditorState>,
    title_bar_view: Entity<CachedTitleBarView>,
    typography_preview_view: Entity<CachedTypographyPreviewView>,
    book_cover_view: Entity<CachedBookCoverView>,
    notice: Option<String>,
    active: Option<String>,
    pending: VecDeque<String>,
    batch_total: usize,
    batch_completed: usize,
    running: bool,
    copy_mode: bool,
    metadata_dirty: bool,
    title_input: Entity<InputState>,
    author_input: Entity<InputState>,
    series_input: Entity<InputState>,
    series_index_input: Entity<InputState>,
    isbn_input: Entity<InputState>,
    asin_input: Entity<InputState>,
    url_input: Entity<InputState>,
    url_bar_open: bool,
    url_importing: bool,
    preview_window: Option<(AnyWindowHandle, Entity<ComicPreviewWindow>)>,
    details_width: f32,
    details_resizing: Option<(f32, f32)>,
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
        let title_input = cx.new(|cx| InputState::new(window, cx).placeholder("Book title"));
        let author_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Author (optional)"));
        let series_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Series name (optional)"));
        let series_index_input = cx.new(|cx| InputState::new(window, cx).placeholder("Vol #"));
        let isbn_input = cx.new(|cx| InputState::new(window, cx).placeholder("ISBN-13 or ISBN-10"));
        let asin_input = cx.new(|cx| InputState::new(window, cx).placeholder("B0… or Amazon URL"));
        let url_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://example.com/article"));
        let calibre_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search title, author, series, tag, ISBN, ASIN…")
        });
        let initial_custom_css = settings.typography.custom_css.clone();
        let custom_css_editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("css")
                .line_number(true)
                .soft_wrap(true)
                .placeholder("p {\n  hyphens: auto;\n}\n\nblockquote {\n  font-style: italic;\n}");
            if !initial_custom_css.is_empty() {
                state.set_value(initial_custom_css, window, cx);
            }
            state
        });
        let title_bar_parent = cx.entity().downgrade();
        let title_bar_view = cx.new(|_| CachedTitleBarView::new(title_bar_parent));
        let typography_preview_view = cx.new(|_| CachedTypographyPreviewView::new());
        let book_cover_view = cx.new(|_| CachedBookCoverView::new());
        let mut subscriptions: Vec<_> = [
            &title_input,
            &author_input,
            &series_input,
            &series_index_input,
            &isbn_input,
            &asin_input,
        ]
        .into_iter()
        .map(|input| {
            cx.subscribe_in(input, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.save_metadata(false, window, cx),
                InputEvent::Blur | InputEvent::PressEnter { .. } => {
                    this.save_metadata(true, window, cx)
                }
                InputEvent::Focus => {}
            })
        })
        .collect();
        subscriptions.push(
            cx.subscribe_in(&url_input, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_web_article_url(window, cx);
                }
            }),
        );
        subscriptions.push(
            cx.subscribe_in(&calibre_search_input, window, |_, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        );
        subscriptions.push(
            cx.subscribe_in(
                &custom_css_editor,
                window,
                |this, _, event, _, cx| match event {
                    InputEvent::Change => this.save_custom_css(false, cx),
                    InputEvent::Blur => this.save_custom_css(true, cx),
                    InputEvent::PressEnter { .. } | InputEvent::Focus => {}
                },
            ),
        );
        let theme_weak = cx.entity().downgrade();
        subscriptions.push(window.observe_window_appearance(move |window, cx| {
            let _ = theme_weak.update(cx, |this, cx| {
                appearance::apply_system(window, cx);
                this.title_bar_view.update(cx, |_, cx| cx.notify());
                this.typography_preview_view.update(cx, |_, cx| cx.notify());
                this.book_cover_view.update(cx, |_, cx| cx.notify());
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
            selected: None,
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
            calibre_root: None,
            calibre_books: Vec::new(),
            calibre_loading: false,
            calibre_search_input,
            custom_css_editor,
            title_bar_view,
            typography_preview_view,
            book_cover_view,
            notice: notice.or(settings_notice),
            active: None,
            pending: VecDeque::new(),
            batch_total: 0,
            batch_completed: 0,
            running: false,
            copy_mode: true,
            metadata_dirty: false,
            title_input,
            author_input,
            series_input,
            series_index_input,
            isbn_input,
            asin_input,
            url_input,
            url_bar_open: false,
            url_importing: false,
            preview_window: None,
            details_width: 300.0,
            details_resizing: None,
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
        self.flush_metadata();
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
            if let Some((win_handle, _)) = self.preview_window.take() {
                let _ = win_handle.update(cx, |_, window, _| window.remove_window());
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
        self.metadata_dirty = false;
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

    fn flush_metadata(&mut self) {
        if self.metadata_dirty {
            self.persist();
        }
    }

    fn import_paths(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_metadata();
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
            if let Some(existing) = self.books.iter().find(|book| book.source == source) {
                last_target = Some((existing.id.clone(), existing.status == Status::Complete));
                continue;
            }
            let mut book = Book::new(source);
            let identity = book.id.clone();
            if !self.send(Request::Inspect {
                id: book.id.clone(),
                source: book.source.clone(),
            }) {
                book.status = Status::Failed;
                book.message = "The conversion engine is unavailable.".into();
            }
            self.books.push(book);
            added_any = true;
            last_target = Some((identity, false));
        }
        if let Some((identity, is_complete)) = last_target {
            self.settings_view = false;
            self.device_view = false;
            self.calibre_view = false;
            self.completed_view = !added_any && is_complete;
            self.select(identity, window, cx);
        } else if let Some(lib_root) = calibre_lib_to_open {
            self.scan_calibre_library(lib_root, window, cx);
            return;
        }
        if added_any {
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

    pub(super) fn sync_selected_cover(&self, cx: &mut Context<Self>) {
        let cover = self
            .selected
            .as_ref()
            .and_then(|id| self.books.iter().find(|b| &b.id == id))
            .and_then(|b| b.cover.clone());
        self.book_cover_view
            .update(cx, |view, cx| view.set_cover(cover, cx));
    }

    fn select(&mut self, identity: String, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_metadata();
        self.selected = Some(identity.clone());
        if let Some(book) = self.books.iter().find(|book| book.id == identity) {
            self.title_input.update(cx, |input, cx| {
                input.set_value(book.title.clone(), window, cx)
            });
            self.author_input.update(cx, |input, cx| {
                input.set_value(book.author.clone(), window, cx)
            });
            self.series_input.update(cx, |input, cx| {
                input.set_value(book.series.clone(), window, cx)
            });
            self.series_index_input.update(cx, |input, cx| {
                input.set_value(book.series_index.clone(), window, cx)
            });
            self.isbn_input.update(cx, |input, cx| {
                input.set_value(book.isbn.clone(), window, cx)
            });
            self.asin_input.update(cx, |input, cx| {
                input.set_value(book.asin.clone(), window, cx)
            });
        }
        self.sync_selected_cover(cx);
        cx.notify();
    }

    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.flush_metadata();
        self.selected = None;
        self.sync_selected_cover(cx);
        cx.notify();
    }

    fn save_metadata(&mut self, persist_now: bool, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.title_input.read(cx).value().to_string();
        let author = self.author_input.read(cx).value().to_string();
        let series = self.series_input.read(cx).value().to_string();
        let series_index = self.series_index_input.read(cx).value().to_string();
        let mut isbn = self.isbn_input.read(cx).value().to_string();
        let mut asin = self.asin_input.read(cx).value().to_string();

        if persist_now {
            if let Some(norm_isbn) = crate::engine::metadata::normalize_isbn(&isbn)
                && norm_isbn != isbn
            {
                isbn = norm_isbn.clone();
                self.isbn_input
                    .update(cx, |input, cx| input.set_value(norm_isbn, window, cx));
            }
            if let Some(norm_asin) = crate::engine::metadata::normalize_asin(&asin)
                && norm_asin != asin
            {
                asin = norm_asin.clone();
                self.asin_input
                    .update(cx, |input, cx| input.set_value(norm_asin, window, cx));
            }
        }

        let mut changed = false;
        let mut auto_lookup: Option<(String, String, String, String, String)> = None;
        if let Some(book) = self.books.iter_mut().find(|book| {
            Some(&book.id) == self.selected.as_ref()
                && Some(&book.id) != self.active.as_ref()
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
            self.metadata_dirty = true;
        }
        if changed || lookup_triggered {
            cx.notify();
        }
        if persist_now {
            self.flush_metadata();
        }
    }

    fn lookup_selected_metadata(&mut self, cx: &mut Context<Self>) {
        self.flush_metadata();
        if !self.engine_ready() {
            return;
        }
        let target = self
            .books
            .iter_mut()
            .find(|book| {
                Some(&book.id) == self.selected.as_ref()
                    && Some(&book.id) != self.active.as_ref()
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
            cx.notify();
        }
    }

    fn start_batch(&mut self, copy: bool, cx: &mut Context<Self>) {
        self.flush_metadata();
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
            self.persist();
            cx.notify();
            return;
        }
        self.running = false;
        self.batch_total = 0;
        self.batch_completed = 0;
        self.persist();
        cx.notify();
    }

    fn remove_book(&mut self, identity: &str, cx: &mut Context<Self>) {
        self.flush_metadata();
        if self.active.as_deref() == Some(identity) {
            return;
        }
        let before_pending = self.pending.len();
        self.pending.retain(|id| id != identity);
        let removed_pending = before_pending - self.pending.len();
        self.batch_total = self.batch_total.saturating_sub(removed_pending);
        self.books.retain(|book| book.id != identity);
        if self.selected.as_deref() == Some(identity) {
            self.selected = None;
        }
        if uuid::Uuid::parse_str(identity).is_ok() {
            let _ = std::fs::remove_dir_all(self.root.join("books").join(identity));
        }
        self.persist();
        cx.notify();
    }

    fn requeue_book(&mut self, identity: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_metadata();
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
        self.select(identity.to_owned(), window, cx);
        self.persist();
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
        self.flush_metadata();
        self.selected = None;
        self.settings_view = true;
        if !self.typography_preview_view.read(cx).has_preview() {
            self.refresh_typography_preview(cx);
        }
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
        self.save_custom_css(true, cx);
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

    fn refresh_typography_preview(&mut self, cx: &mut Context<Self>) {
        let Ok(jpeg) = self.settings.typography.render_live_preview_jpeg() else {
            return;
        };
        let _ = std::fs::create_dir_all(&self.root);
        if let Ok(rd) = std::fs::read_dir(&self.root) {
            for e in rd.flatten() {
                if e.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("typography-preview-") && n.ends_with(".jpg"))
                {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        let path = self.root.join(format!(
            "typography-preview-{}.jpg",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ));
        if std::fs::write(&path, jpeg).is_ok() {
            self.typography_preview_view
                .update(cx, |view, cx| view.set_path(Some(path), cx));
        }
    }

    fn invalidate_ready_reflowable_books(&mut self) {
        let mut changed = false;
        for book in &mut self.books {
            if book.kind == "book"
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

    fn on_typography_changed(&mut self, cx: &mut Context<Self>) {
        self.persist_settings();
        self.refresh_typography_preview(cx);
        self.invalidate_ready_reflowable_books();
        cx.notify();
    }

    fn set_reading_preset(&mut self, preset: ReadingPreset, cx: &mut Context<Self>) {
        let kept_css = self.settings.typography.custom_css.clone();
        let mut next = TypographyConfig::from_preset(preset);
        next.custom_css = kept_css;
        if self.settings.typography != next {
            self.settings.typography = next;
            self.on_typography_changed(cx);
        }
    }

    fn set_typography_line_height(&mut self, pct: u16, cx: &mut Context<Self>) {
        if self.settings.typography.line_height_pct != pct {
            self.settings.typography.line_height_pct = pct;
            self.on_typography_changed(cx);
        }
    }

    fn set_typography_para_spacing(&mut self, pct: u16, cx: &mut Context<Self>) {
        if self.settings.typography.paragraph_spacing_pct != pct {
            self.settings.typography.paragraph_spacing_pct = pct;
            self.on_typography_changed(cx);
        }
    }

    fn set_typography_para_indent(&mut self, pct: u16, cx: &mut Context<Self>) {
        if self.settings.typography.paragraph_indent_pct != pct {
            self.settings.typography.paragraph_indent_pct = pct;
            self.on_typography_changed(cx);
        }
    }

    fn set_typography_justify(&mut self, justify: Option<bool>, cx: &mut Context<Self>) {
        if self.settings.typography.justify_text != justify {
            self.settings.typography.justify_text = justify;
            self.on_typography_changed(cx);
        }
    }

    fn toggle_typography_drop_caps(&mut self, cx: &mut Context<Self>) {
        self.settings.typography.drop_caps = !self.settings.typography.drop_caps;
        self.on_typography_changed(cx);
    }

    fn set_typography_letter_spacing(&mut self, milli_em: u16, cx: &mut Context<Self>) {
        if self.settings.typography.letter_spacing_milli_em != milli_em {
            self.settings.typography.letter_spacing_milli_em = milli_em;
            self.on_typography_changed(cx);
        }
    }

    fn set_typography_code_scale(&mut self, pct: u16, cx: &mut Context<Self>) {
        if self.settings.typography.code_font_scale_pct != pct {
            self.settings.typography.code_font_scale_pct = pct;
            self.on_typography_changed(cx);
        }
    }

    fn save_custom_css(&mut self, persist_now: bool, cx: &mut Context<Self>) {
        let raw = self.custom_css_editor.read(cx).value().to_string();
        if self.settings.typography.custom_css != raw {
            self.settings.typography.custom_css = raw;
            if persist_now {
                self.on_typography_changed(cx);
            } else {
                self.refresh_typography_preview(cx);
                cx.notify();
            }
        } else if persist_now {
            self.persist_settings();
        }
    }

    fn reset_typography(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.typography = TypographyConfig::default();
        self.custom_css_editor
            .update(cx, |editor, cx| editor.set_value(String::new(), window, cx));
        self.on_typography_changed(cx);
    }

    fn open_or_pick_calibre(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.calibre_root.is_some() && !self.calibre_books.is_empty() {
            self.flush_metadata();
            self.calibre_view = true;
            self.device_view = false;
            self.settings_view = false;
            self.selected = None;
            cx.notify();
            return;
        }
        self.pick_calibre_library(window, cx);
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
        self.flush_metadata();
        self.calibre_view = true;
        self.device_view = false;
        self.settings_view = false;
        self.selected = None;
        self.calibre_loading = true;
        self.calibre_root = Some(root.clone());
        self.calibre_search_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        if !self.send(Request::ScanCalibreLibrary { root }) {
            self.calibre_loading = false;
        }
        cx.notify();
    }

    fn is_calibre_entry_in_queue(&self, entry: &CalibreBookEntry) -> bool {
        let dir_canon = entry
            .book_dir
            .canonicalize()
            .map(crate::platform::clean_path)
            .unwrap_or_else(|_| entry.book_dir.clone());
        let file_canon = entry
            .primary_file
            .canonicalize()
            .map(crate::platform::clean_path)
            .unwrap_or_else(|_| entry.primary_file.clone());
        self.books
            .iter()
            .any(|b| b.source == dir_canon || b.source == file_canon)
    }

    fn import_calibre_entries(
        &mut self,
        entries: Vec<CalibreBookEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if entries.is_empty() {
            return;
        }
        let mut real_paths: Vec<PathBuf> = Vec::new();
        let mut synthetic_added = false;
        for entry in entries {
            if self.is_calibre_entry_in_queue(&entry) {
                continue;
            }
            if crate::engine::calibre::is_calibre_book_folder(&entry.book_dir) {
                real_paths.push(entry.book_dir);
            } else {
                // Synthetic Calibre entry (e.g. Fake UI mode demo library)
                let author_disp = entry.author_display();
                let src = entry
                    .primary_file
                    .canonicalize()
                    .map(crate::platform::clean_path)
                    .unwrap_or(entry.primary_file);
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
                book.direction = "ltr".into();
                book.source_bytes = std::fs::metadata(&book.source)
                    .map(|m| m.len())
                    .unwrap_or(2_400_000);
                book.cover = entry.cover_path.clone();
                book.custom_cover = entry.cover_path;
                book.status = Status::Queued;
                book.message = "Imported from Calibre".into();
                self.books.push(book);
                synthetic_added = true;
            }
        }
        if !real_paths.is_empty() {
            let count = real_paths.len();
            self.import_paths(real_paths, window, cx);
            self.notice = Some(format!(
                "Added {count} book{} from Calibre to your queue.",
                if count == 1 { "" } else { "s" }
            ));
        } else if synthetic_added {
            self.persist();
            self.calibre_view = false;
            self.completed_view = false;
            self.notice = Some("Added books from Calibre to your queue.".into());
            cx.notify();
        }
    }

    fn pick_custom_cover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(book_id) = self.selected.clone() else {
            return;
        };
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
            book.custom_cover = Some(path);
            book.cover = Some(thumb_path);
            book.invalidate_output_on_edit();
            self.sync_selected_cover(cx);
            self.persist();
            cx.notify();
        }
    }

    fn clear_custom_cover(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected.clone()
            && let Some(book) = self.books.iter_mut().find(|b| b.id == id)
            && book.editable()
        {
            book.custom_cover = None;
            book.invalidate_output_on_edit();
            self.sync_selected_cover(cx);
            self.persist();
            cx.notify();
        }
    }

    fn fetch_open_library_cover(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        let target = self
            .books
            .iter()
            .find(|b| Some(&b.id) == self.selected.as_ref() && b.editable())
            .filter(|b| !b.isbn.trim().is_empty())
            .map(|b| (b.id.clone(), b.isbn.clone()));
        if let Some((id, isbn)) = target {
            self.notice = Some(format!("Fetching cover for ISBN {isbn}…"));
            self.send(Request::FetchOpenLibraryCover { id, isbn });
            cx.notify();
        }
    }

    fn pick_export_book(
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

    fn open_comic_preview_window(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        let Some(book) = self
            .books
            .iter()
            .find(|b| Some(&b.id) == self.selected.as_ref() && b.kind == "comic")
        else {
            return;
        };
        let book_id = book.id.clone();
        let book_title = book.title.clone();
        let direction = book.direction.clone();
        let total_pages = book.pages.max(1);

        if let Some((win_handle, ref view)) = self.preview_window {
            let view = view.clone();
            let book_id_u = book_id.clone();
            let book_title_u = book_title.clone();
            let direction_u = direction.clone();
            let reused = win_handle.update(cx, |_, window, cx| {
                let win_title = format!("{book_title_u} · Preview");
                window.set_window_title(&win_title);
                let state = view.update(cx, |win_view, cx| {
                    win_view.load_book(book_id_u, book_title_u, direction_u, total_pages, cx)
                });
                window.activate_window();
                state
            });
            if let Ok((page_index, apply_filters, show_panels)) = reused {
                self.request_comic_preview_for_book(
                    &book_id,
                    page_index,
                    apply_filters,
                    show_panels,
                    cx,
                );
                return;
            }
            self.preview_window = None;
        }

        let parent = cx.entity().downgrade();
        let bounds = Bounds::centered(None, size(px(760.), px(860.)), cx);
        let win_title = format!("{book_title} · Preview");
        let book_id_w = book_id.clone();
        let opened = gpui_kit::open_window(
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
                        direction,
                        total_pages,
                        window,
                        cx,
                    )
                })
            },
        );
        match opened {
            Ok(handle) => {
                self.preview_window = Some(handle);
                self.request_comic_preview_for_book(&book_id, 0, true, true, cx);
            }
            Err(err) => {
                self.notice = Some(format!("Couldn't open preview window: {err}"));
                cx.notify();
            }
        }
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

    fn set_book_panel_mode(&mut self, mode: ComicPanelMode, cx: &mut Context<Self>) {
        let default_mode = self.settings.panel_mode;
        if let Some(id) = self.selected.clone()
            && let Some(book) = self.books.iter_mut().find(|b| b.id == id)
            && book.editable()
            && book.panel_mode.unwrap_or(default_mode) != mode
        {
            book.panel_mode = Some(mode);
            book.invalidate_output_on_edit();
            self.persist();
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
        self.books = crate::engine::fake::seed_sample_books(&self.root);
        self.selected = None;
        self.completed_view = false;
        self.device_view = false;
        self.calibre_view = false;
        self.notice = None;
        self.fake_sample_seq = 0;
        self.persist();
        cx.notify();
    }

    fn reveal(&self, path: &std::path::Path) {
        crate::platform::reveal_path(path);
    }
}
