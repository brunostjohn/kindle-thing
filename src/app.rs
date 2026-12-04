mod details;
mod events;
mod ui;

use crate::{
    appearance::Appearance,
    engine::{Engine, Request},
    model::{Book, Status, restore_books},
    platform::InstanceIpcGuard,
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

pub struct KindleThing {
    books: Vec<Book>,
    appearance: Appearance,
    selected: Option<String>,
    completed_view: bool,
    root: PathBuf,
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
    _instance_lock: std::fs::File,
    _ipc_guard: Option<InstanceIpcGuard>,
    _subscriptions: Vec<Subscription>,
}

impl KindleThing {
    pub fn new(
        root: PathBuf,
        imports: Vec<PathBuf>,
        incoming: async_channel::Receiver<Vec<PathBuf>>,
        instance_lock: std::fs::File,
        ipc_guard: Option<InstanceIpcGuard>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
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
        let (appearance, appearance_notice) = match Appearance::load(&root) {
            Ok(value) => (value, None),
            Err(error) => (
                Appearance::System,
                Some(format!("Couldn't read appearance settings: {error}")),
            ),
        };
        appearance.apply(window, cx);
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
            let _ = theme_weak.update(cx, |this, cx| {
                if this.appearance == Appearance::System {
                    this.appearance.apply(window, cx);
                    cx.notify();
                }
            });
        }));
        let weak = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_, cx| {
            weak.update(cx, |this, cx| this.can_close(cx))
                .unwrap_or(true)
        });
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut app = Self {
            books,
            appearance,
            selected: None,
            completed_view: false,
            root,
            engine: None,
            engine_state: EngineState::Starting,
            device_detected: false,
            connected: false,
            device_ejected: false,
            device_action: None,
            device_name: "Your Kindle".into(),
            notice: notice.or(appearance_notice),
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
            _instance_lock: instance_lock,
            _ipc_guard: ipc_guard,
            _subscriptions: subscriptions,
        };
        match Engine::start(&app.root) {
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
                    "Choose EPUB, MOBI, AZW3, or KFX books"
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
                book.to_convert_job()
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
        if self.books.iter().any(|book| book.status == Status::Failed) {
            self.notice =
                Some("Some books need attention. Select one to see what happened.".into());
        }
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

    fn set_appearance(
        &mut self,
        appearance: Appearance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.appearance = appearance;
        appearance.apply(window, cx);
        if let Err(error) = appearance.save(&self.root) {
            self.notice = Some(format!("Couldn't save appearance: {error}"));
        }
        cx.notify();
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

    fn reveal(&self, path: &std::path::Path) {
        crate::platform::reveal_path(path);
    }
}
