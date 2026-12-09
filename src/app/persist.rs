use super::KindleThing;
use crate::{engine::Request, model::Book, settings::Settings};
use std::{path::PathBuf, sync::Arc};

struct PersistMailbox {
    queue: Option<Vec<Book>>,
    settings: Option<Settings>,
    in_flight: bool,
    shutdown: bool,
}

/// Coalescing background persistence worker so `queue.json` & `settings.json` serialization
/// and `sync_all()` never stall the 120Hz GPUI main thread, while still guaranteeing a
/// synchronous `flush()` before window close / Drop.
pub(super) struct PersistWorker {
    state: Arc<(
        std::sync::Mutex<PersistMailbox>,
        std::sync::Condvar,
        std::sync::Condvar,
    )>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl PersistWorker {
    pub(super) fn new(root: PathBuf) -> Self {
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

    pub(super) fn schedule_queue(&self, books: Vec<Book>) {
        let (lock, wake_cv, _) = &*self.state;
        let mut mb = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        mb.queue = Some(books);
        wake_cv.notify_one();
    }

    pub(super) fn schedule_settings(&self, settings: Settings) {
        let (lock, wake_cv, _) = &*self.state;
        let mut mb = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        mb.settings = Some(settings);
        wake_cv.notify_one();
    }

    pub(super) fn flush(&self) {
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

impl KindleThing {
    pub(super) fn send(&mut self, request: Request) -> bool {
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

    pub(super) fn persist(&mut self) {
        self.persist_dirty = false;
        self.persist_gen = self.persist_gen.wrapping_add(1);
        self.persist_worker.schedule_queue(self.books.clone());
    }

    /// Coalesce rapid queue persistence requests (e.g., burst inspection/lookup events)
    /// into a single `books.clone()` + disk write after 250ms of quiet.
    pub(super) fn schedule_persist(&mut self, cx: &mut gpui_kit::Context<Self>) {
        self.persist_dirty = true;
        self.persist_gen = self.persist_gen.wrapping_add(1);
        let generation = self.persist_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            let _ = this.update(cx, |view, _| {
                if view.persist_dirty && view.persist_gen == generation {
                    view.persist();
                }
            });
        })
        .detach();
    }

    pub(super) fn persist_settings(&mut self) {
        self.persist_worker.schedule_settings(self.settings.clone());
    }
}
