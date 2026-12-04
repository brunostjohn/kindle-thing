use super::*;

impl KindleThing {
    pub(super) fn handle_event(
        &mut self,
        event: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = event["event"].as_str().unwrap_or("");
        let identity = event["id"].as_str().unwrap_or("").to_string();
        match kind {
            "hello" => {
                self.engine_ready = event["kfx"].as_bool().unwrap_or(true);
            }
            "device" => {
                self.connected = event["connected"].as_bool().unwrap_or(false);
                self.device_name = event["name"].as_str().unwrap_or("Kindle Scribe").into();
                self.device_busy = false;
                if event["released"] == true {
                    self.notice = Some("Kindle released. You can unplug it now.".into());
                }
            }
            "inspected" => {
                if let Some(book) = self.books.iter_mut().find(|book| book.id == identity) {
                    book.kind = event["kind"].as_str().unwrap_or("book").into();
                    book.title = event["title"].as_str().unwrap_or(&book.title).into();
                    book.author = event["author"].as_str().unwrap_or("").into();
                    book.pages = event["pages"].as_u64().unwrap_or(0) as usize;
                    book.source_bytes = event["source_bytes"].as_u64().unwrap_or(0);
                    book.cover = event["cover"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from);
                    book.status = Status::Queued;
                    book.message = "Ready when you are".into();
                }
                if self.selected.as_ref() == Some(&identity) {
                    self.select(identity.clone(), window, cx);
                }
                if self.running {
                    self.pending.push_back(identity);
                    self.batch_total += 1;
                }
            }
            "progress" => {
                if let Some(book) = self.books.iter_mut().find(|book| book.id == identity) {
                    book.status = match event["stage"].as_str() {
                        Some("copying") => Status::Copying,
                        Some("verifying") => Status::Verifying,
                        Some("ready") => Status::Ready,
                        _ => Status::Converting,
                    };
                    book.progress = event["progress"].as_f64().unwrap_or(0.0) as f32;
                    book.message = event["message"].as_str().unwrap_or("").into();
                }
            }
            "converted" => {
                if let Some(book) = self.books.iter_mut().find(|book| book.id == identity) {
                    book.output = event["output"].as_str().map(PathBuf::from);
                    book.output_bytes = event["bytes"].as_u64().unwrap_or(0);
                    if let Some(cover) = event["cover"].as_str() {
                        book.cover = Some(cover.into());
                    }
                }
            }
            "finished" => {
                if let Some(book) = self.books.iter_mut().find(|book| book.id == identity) {
                    book.status = if event["copied"] == true {
                        Status::Complete
                    } else {
                        Status::Ready
                    };
                    book.progress = 1.0;
                    book.message = if event["copied"] == true {
                        "Copied and verified on Kindle"
                    } else {
                        "Converted and ready. Connect your Kindle to copy."
                    }
                    .into();
                }
                if self.active.as_ref() == Some(&identity) {
                    self.batch_completed = self.batch_completed.saturating_add(1);
                }
                self.active = None;
                self.dispatch_next(cx);
            }
            "error" => {
                let message = event["message"]
                    .as_str()
                    .unwrap_or("Something went wrong. Try again.")
                    .to_string();
                if let Some(book) = self.books.iter_mut().find(|book| book.id == identity) {
                    book.status = Status::Failed;
                    book.message = message;
                } else {
                    self.notice = Some(message);
                    self.device_busy = false;
                }
                if self.active.as_ref() == Some(&identity) {
                    self.batch_completed = self.batch_completed.saturating_add(1);
                    self.active = None;
                    self.dispatch_next(cx);
                }
            }
            "fatal" | "closed" => {
                self.engine_ready = false;
                self.connected = false;
                self.running = false;
                if let Some(identity) = self.active.take() {
                    if let Some(book) = self.books.iter_mut().find(|book| book.id == identity) {
                        book.status = Status::Failed;
                        book.message = "The engine stopped. Reopen the app to retry.".into();
                    }
                }
                if kind == "fatal" {
                    self.notice = Some(
                        event["message"]
                            .as_str()
                            .unwrap_or("The engine stopped.")
                            .into(),
                    );
                }
            }
            _ => {}
        }
        if kind != "progress" {
            self.persist();
        }
        cx.notify();
    }
}
