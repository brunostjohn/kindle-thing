mod details;
mod events;
mod ui;

#[cfg(not(feature = "fake-ui"))]
use crate::{model::restore_books, platform::InstanceIpcGuard};
use crate::{
    appearance,
    engine::{Engine, Request},
    model::{Book, Status},
    settings::{Settings, SpreadMode},
    updater::{self, UpdateEvent, UpdateState},
};
use gpui_kit::{
    component::input::{InputEvent, InputState},
    *,
};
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
    settings_view: bool,
    root: PathBuf,
    #[cfg(feature = "fake-ui")]
    fake_sample_seq: usize,
    engine: Option<Engine>,
    engine_state: EngineState,
    device_detected: bool,
    connected: bool,
    device_ejected: bool,
    device_action: Option<DeviceAction>,
    device_name: String,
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
        let mut subscriptions: Vec<_> = [&title_input, &author_input]
            .into_iter()
            .map(|input| {
                cx.subscribe_in(input, window, |this, _, event, _, cx| match event {
                    InputEvent::Change => this.save_metadata(false, cx),
                    InputEvent::Blur | InputEvent::PressEnter { .. } => {
                        this.save_metadata(true, cx)
                    }
                    InputEvent::Focus => {}
                })
            })
            .collect();
        let theme_weak = cx.entity().downgrade();
        subscriptions.push(window.observe_window_appearance(move |window, cx| {
            let _ = theme_weak.update(cx, |_, cx| {
                appearance::apply_system(window, cx);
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
            settings_view: false,
            root,
            #[cfg(feature = "fake-ui")]
            fake_sample_seq: 0,
            engine: None,
            engine_state: EngineState::Starting,
            device_detected: false,
            connected: false,
            device_ejected: false,
            device_action: None,
            device_name: "Your Kindle".into(),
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
            self.notice = Some("Finishing update installation. Wait a moment before closing.".into());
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
        for source in paths {
            let source = match source.canonicalize() {
                Ok(source) => crate::platform::clean_path(source),
                Err(error) => {
                    self.notice = Some(format!("Couldn't read {}: {error}", source.display()));
                    continue;
                }
            };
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
            self.completed_view = !added_any && is_complete;
            self.select(identity, window, cx);
        }
        if added_any {
            self.persist();
        }
        cx.notify();
    }

    fn pick(&mut self, folders: bool, window: &mut Window, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: !folders,
            directories: folders,
            multiple: true,
            prompt: Some(
                if folders {
                    "Choose comic folders"
                } else {
                    "Choose CBZ, EPUB, MOBI, AZW3, or KFX books"
                }
                .into(),
            ),
        });
        cx.spawn_in(window, async move |this, cx| match picker.await {
            Ok(Ok(Some(paths))) => {
                let _ = this.update_in(cx, |view, window, cx| view.import_paths(paths, window, cx));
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
        }
        cx.notify();
    }

    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.flush_metadata();
        self.selected = None;
        cx.notify();
    }

    fn save_metadata(&mut self, persist_now: bool, cx: &mut Context<Self>) {
        let title = self.title_input.read(cx).value().to_string();
        let author = self.author_input.read(cx).value().to_string();
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            Some(&book.id) == self.selected.as_ref()
                && Some(&book.id) != self.active.as_ref()
                && book.editable()
        }) {
            if book.title != title || book.author != author {
                book.title = title;
                book.author = author;
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.metadata_dirty = true;
            cx.notify();
        }
        if persist_now {
            self.flush_metadata();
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
        cx.notify();
    }

    fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_view = false;
        cx.notify();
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
        self.notice = None;
        self.fake_sample_seq = 0;
        self.persist();
        cx.notify();
    }

    fn reveal(&self, path: &std::path::Path) {
        crate::platform::reveal_path(path);
    }
}
