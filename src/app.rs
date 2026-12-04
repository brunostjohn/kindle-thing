mod details;
mod events;
mod ui;

use crate::{
    appearance::Appearance,
    engine::Engine,
    model::{Book, Status, restore_books},
};
use gpui_kit::{
    component::input::{InputEvent, InputState},
    *,
};
use serde_json::{Value, json};
use std::{collections::VecDeque, path::PathBuf};

pub struct KindleThing {
    books: Vec<Book>,
    appearance: Appearance,
    selected: Option<String>,
    completed_view: bool,
    root: PathBuf,
    engine: Option<Engine>,
    engine_ready: bool,
    connected: bool,
    device_busy: bool,
    device_name: String,
    notice: Option<String>,
    active: Option<String>,
    pending: VecDeque<String>,
    batch_total: usize,
    batch_completed: usize,
    running: bool,
    copy_mode: bool,
    title_input: Entity<InputState>,
    author_input: Entity<InputState>,
    focus: FocusHandle,
    _instance_lock: std::fs::File,
    _subscriptions: Vec<Subscription>,
}

impl KindleThing {
    pub fn new(
        root: PathBuf,
        imports: Vec<PathBuf>,
        instance_lock: std::fs::File,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (books, notice) = match restore_books(&root.join("queue.json")) {
            Ok(books) => (books, None),
            Err(error) => {
                let backup = root.join(format!("queue-unreadable-{}.json", uuid::Uuid::new_v4()));
                if std::fs::copy(root.join("queue.json"), &backup).is_err() {
                    panic!("Could not preserve the unreadable queue: {error}");
                }
                (
                    Vec::new(),
                    Some(format!(
                        "Couldn't read the saved queue: {error}. A backup was saved as {}.",
                        backup.display()
                    )),
                )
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
                cx.subscribe_in(input, window, |this, _, event, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.save_metadata(cx);
                    }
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
            engine_ready: false,
            connected: false,
            device_busy: false,
            device_name: "Kindle Scribe".into(),
            notice: notice.or(appearance_notice),
            active: None,
            pending: VecDeque::new(),
            batch_total: 0,
            batch_completed: 0,
            running: false,
            copy_mode: true,
            title_input,
            author_input,
            focus,
            _instance_lock: instance_lock,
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
                app.notice = Some(error.to_string());
            }
        }
        if !imports.is_empty() {
            app.import_paths(imports, window, cx);
        }
        app
    }

    pub fn can_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.active.is_some() {
            self.running = false;
            self.pending.clear();
            self.notice =
                Some("Finishing this book safely. Close the window once it finishes.".into());
            cx.notify();
            false
        } else {
            true
        }
    }

    fn send(&mut self, request: Value) -> bool {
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

    fn import_paths(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.completed_view = false;
        for source in paths {
            let source = match source.canonicalize() {
                Ok(source) => crate::platform::clean_path(source),
                Err(error) => {
                    self.notice = Some(format!("Couldn't read {}: {error}", source.display()));
                    continue;
                }
            };
            if let Some(existing) = self.books.iter().find(|book| book.source == source) {
                self.select(existing.id.clone(), window, cx);
                continue;
            }
            let mut book = Book::new(source);
            let identity = book.id.clone();
            if !self.send(json!({"op":"inspect", "id":book.id, "source":book.source})) {
                book.status = Status::Failed;
                book.message = "The conversion engine is unavailable.".into();
            }
            self.books.push(book);
            self.select(identity, window, cx);
        }
        self.persist();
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

    fn save_metadata(&mut self, cx: &mut Context<Self>) {
        let title = self.title_input.read(cx).value().to_string();
        let author = self.author_input.read(cx).value().to_string();
        if let Some(book) = self.books.iter_mut().find(|book| {
            Some(&book.id) == self.selected.as_ref()
                && Some(&book.id) != self.active.as_ref()
                && book.editable()
        }) {
            book.title = title;
            book.author = author;
            self.persist();
            cx.notify();
        }
    }

    fn start_batch(&mut self, copy: bool, cx: &mut Context<Self>) {
        if self.active.is_some() || !self.engine_ready {
            return;
        }
        self.copy_mode = copy;
        self.notice = None;
        self.pending = self
            .books
            .iter()
            .filter(|book| {
                !book.kind.is_empty()
                    && matches!(book.status, Status::Queued | Status::Failed | Status::Ready)
                    && (copy || book.status != Status::Ready)
            })
            .map(|book| book.id.clone())
            .collect();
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
        if let Some(identity) = self.pending.pop_front() {
            if let Some(book) = self.books.iter_mut().find(|book| book.id == identity) {
                if book.title.trim().is_empty() {
                    book.status = Status::Failed;
                    book.message = "Add a title before converting.".into();
                    self.dispatch_next(cx);
                    return;
                }
                book.status = Status::Converting;
                book.progress = 0.01;
                book.message = "Starting conversion".into();
                let request = json!({"op":"run", "id":identity, "job":book, "copy":self.copy_mode});
                if self.send(request) {
                    self.active = Some(identity);
                } else {
                    self.running = false;
                }
            }
        } else {
            self.running = false;
            self.batch_total = 0;
            self.batch_completed = 0;
            if self.books.iter().any(|book| book.status == Status::Failed) {
                self.notice =
                    Some("Some books need attention. Select one to see what happened.".into());
            }
        }
        self.persist();
        cx.notify();
    }

    fn device_action(&mut self, disconnect: bool, cx: &mut Context<Self>) {
        if self.active.is_some() || self.device_busy {
            return;
        }
        self.notice = None;
        self.device_busy =
            self.send(json!({"op":if disconnect { "disconnect" } else { "connect" }}));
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

    fn open_folder(&self, path: &std::path::Path) {
        crate::platform::open_folder(path);
    }

    fn reveal(&self, path: &std::path::Path) {
        crate::platform::reveal_path(path);
    }
}
