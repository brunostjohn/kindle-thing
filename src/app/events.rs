use super::*;
use crate::engine::{Event, Stage};

impl KindleThing {
    pub(super) fn handle_event(
        &mut self,
        event: Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut should_persist = false;
        let mut dispatched = false;

        match event {
            Event::Hello => {
                self.engine_state = EngineState::Ready;
            }
            Event::Device {
                detected,
                connected,
                name,
                released,
            } => {
                self.device_detected = detected;
                self.connected = connected;
                self.device_name = name;
                self.device_action = None;
                if released {
                    self.device_ejected = detected;
                    self.notice = Some("Kindle released. You can unplug it now.".into());
                } else if connected || !detected {
                    self.device_ejected = false;
                    if !detected
                        && self
                            .notice
                            .as_deref()
                            .is_some_and(|n| n.starts_with("Kindle released."))
                    {
                        self.notice = None;
                    }
                }
            }
            Event::Inspected { id, info } => {
                if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
                    book.kind = info.kind;
                    if !info.title.is_empty() {
                        book.title = info.title;
                    }
                    book.author = info.author;
                    book.pages = info.pages;
                    book.source_bytes = info.source_bytes;
                    book.cover = (!info.cover.is_empty()).then(|| PathBuf::from(info.cover));
                    book.status = Status::Queued;
                    book.message = "Ready when you are".into();
                    should_persist = true;
                }
                if self.selected.as_ref() == Some(&id) {
                    self.select(id, window, cx);
                }
            }
            Event::Progress {
                id,
                stage,
                message,
                progress,
            } => {
                if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
                    book.status = match stage {
                        Stage::Copying => Status::Copying,
                        Stage::Ready => Status::Ready,
                        Stage::Converting => Status::Converting,
                    };
                    book.progress = progress;
                    book.message = message;
                }
            }
            Event::Converted {
                id,
                output,
                bytes,
                cover,
            } => {
                if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
                    book.output = Some(output);
                    book.output_bytes = bytes;
                    if let Some(cover) = cover {
                        book.cover = Some(cover);
                    }
                    should_persist = true;
                }
            }
            Event::Finished { id, copied } => {
                if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
                    book.status = if copied {
                        Status::Complete
                    } else {
                        Status::Ready
                    };
                    book.progress = 1.0;
                    book.message = if copied {
                        "Copied to Kindle"
                    } else {
                        "Converted and ready. Plug in your Kindle to copy."
                    }
                    .into();
                    should_persist = true;
                }
                if self.active.as_ref() == Some(&id) {
                    self.batch_completed = self.batch_completed.saturating_add(1);
                    self.active = None;
                    self.dispatch_next(cx);
                    dispatched = true;
                }
            }
            Event::Error { id, message } => {
                let matched_book = id.as_deref().and_then(|book_id| {
                    self.books.iter_mut().find(|book| book.id == book_id)
                });
                if let Some(book) = matched_book {
                    book.status = Status::Failed;
                    book.progress = 0.0;
                    book.message = message;
                    should_persist = true;
                } else {
                    self.notice = Some(message);
                    self.device_action = None;
                }
                if id.is_some() && self.active == id {
                    self.batch_completed = self.batch_completed.saturating_add(1);
                    self.active = None;
                    self.dispatch_next(cx);
                    dispatched = true;
                }
            }
            Event::Closed => {
                self.engine_state = EngineState::Stopped;
                self.device_detected = false;
                self.connected = false;
                self.device_ejected = false;
                self.device_action = None;
                self.running = false;
                self.pending.clear();
                if let Some(identity) = self.active.take() {
                    if let Some(book) = self.books.iter_mut().find(|book| book.id == identity) {
                        book.status = Status::Failed;
                        book.progress = 0.0;
                        book.message = "The engine stopped. Reopen the app to retry.".into();
                        should_persist = true;
                    }
                }
            }
        }

        if should_persist && !dispatched {
            self.persist();
        }
        if !dispatched {
            cx.notify();
        }
    }
}
