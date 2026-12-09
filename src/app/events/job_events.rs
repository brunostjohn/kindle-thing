use super::super::*;
use super::EventOutcome;
use crate::engine::Stage;

impl KindleThing {
    pub(super) fn on_progress(
        &mut self,
        id: String,
        stage: Stage,
        message: String,
        progress: f32,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        let mut out = EventOutcome::default();
        let mut status_changed = false;
        let mut phase_changed = false;
        let mut book_status = Status::Converting;
        let mut book_msg_for_win: Option<String> = None;
        if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
            let next_status = match stage {
                Stage::Copying => Status::Copying,
                Stage::Ready => Status::Ready,
                Stage::Converting => Status::Converting,
            };
            if book.status != next_status {
                book.status = next_status;
                status_changed = true;
            }
            book_status = book.status;
            // Flush repaints immediately when entering a new conversion phase (e.g.
            // preparing pages -> rendering popups -> streaming KFX) while still capping
            // same-phase counter ticks to ~30 Hz so GPUI never gets saturated.
            fn phase_prefix(s: &str) -> &str {
                let end = s
                    .find(|c: char| c.is_ascii_digit() || c == '(')
                    .unwrap_or(s.len());
                s[..end].trim_end_matches(|c: char| c.is_whitespace() || c == '·')
            }
            phase_changed = phase_prefix(&book.message) != phase_prefix(&message);
            book.progress = progress;
            if self.book_window_id.as_deref() == Some(id.as_str()) {
                book_msg_for_win = Some(message.clone());
            }
            book.message = message;
        }
        if self.active.as_deref() == Some(id.as_str()) {
            self.active_progress = progress.clamp(0.0, 1.0);
        }
        if status_changed {
            self.invalidate_book_caches();
        }
        let now = std::time::Instant::now();
        let is_endpoint = progress <= 0.001 || progress >= 0.999;
        let elapsed_ok = self
            .last_progress_notify
            .is_none_or(|prev| now.duration_since(prev).as_millis() >= 30);
        if status_changed || phase_changed || is_endpoint || elapsed_ok {
            self.last_progress_notify = Some(now);
            if status_changed {
                self.sync_book_window_for(Some(&id), false, cx);
            } else if let Some(msg) = book_msg_for_win {
                self.sync_book_window_progress(&id, book_status, progress, msg, cx);
            }
        } else {
            out.notify = false;
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_converted(
        &mut self,
        id: String,
        output: PathBuf,
        bytes: u64,
        cover: Option<PathBuf>,
        volume_count: usize,
        split_notice: Option<String>,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        let mut out = EventOutcome::default();
        if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
            book.output = Some(output);
            book.output_bytes = bytes;
            book.split_volume_count = (volume_count > 1).then_some(volume_count);
            if let Some(cover) = cover {
                if let Some(prev) = book.cover.clone()
                    && prev != cover
                {
                    self.cover_cache.invalidate(&prev, cx);
                }
                book.cover = Some(cover);
            }
            out.persist = true;
        }
        if let Some(notice) = split_notice {
            self.notice = Some(notice);
        }
        self.invalidate_book_caches();
        self.sync_book_window(false, cx);
        out
    }

    pub(super) fn on_finished(
        &mut self,
        id: String,
        copied: bool,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        let mut out = EventOutcome::default();
        if self.cancelling_id.as_deref() == Some(id.as_str()) {
            self.cancelling_id = None;
        }
        if copied {
            self.selected_queue_ids.remove(&id);
        }
        if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
            book.status = if copied {
                Status::Complete
            } else {
                Status::Ready
            };
            book.progress = 1.0;
            book.message = match (copied, book.split_volume_count.filter(|&n| n > 1)) {
                (true, Some(n)) => format!("Copied {n} Kindle-safe volumes"),
                (false, Some(n)) => {
                    format!("Split into {n} Kindle-safe volumes · ready to copy.")
                }
                (true, None) => "Copied to Kindle".into(),
                (false, None) => "Converted and ready. Plug in your Kindle to copy.".into(),
            };
            out.persist = true;
        }
        self.invalidate_book_caches();
        if self.active.as_ref() == Some(&id) {
            self.batch_completed = self.batch_completed.saturating_add(1);
            self.active = None;
            self.active_progress = 0.0;
            self.dispatch_next(cx);
            out.dispatched = true;
        }
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        let is_online = self.is_device_online();
        if copied && self.active.is_none() && self.device_view && is_online && !self.device_loading
        {
            self.refresh_device_manager(cx);
        }
        out
    }

    pub(super) fn on_cancelled(&mut self, id: String, cx: &mut Context<Self>) -> EventOutcome {
        let mut out = EventOutcome::default();
        if self.splitting_id.as_deref() == Some(id.as_str()) {
            self.splitting_id = None;
            if self.cancelling_id.as_deref() == Some(id.as_str()) {
                self.cancelling_id = None;
            }
            self.notice = Some("Cancelled volume split.".into());
            self.sync_book_window(false, cx);
        } else if self.active.as_deref() == Some(id.as_str()) {
            self.cancelling_id = None;
            if let Some(book) = self.books.iter_mut().find(|book| book.id == id) {
                book.status = if book.output.is_some() {
                    Status::Ready
                } else {
                    Status::Queued
                };
                book.progress = 0.0;
                book.message = "Cancelled.".into();
                out.persist = true;
            }
            self.active = None;
            self.active_progress = 0.0;
            self.running = false;
            self.pending.clear();
            self.batch_total = 0;
            self.batch_completed = 0;
            self.notice = Some("Cancelled active operation.".into());
            self.invalidate_book_caches();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
        }
        out
    }

    pub(super) fn on_split_finished(
        &mut self,
        id: String,
        output_paths: Vec<PathBuf>,
        part_page_counts: Vec<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        let mut out = EventOutcome::default();
        if self.splitting_id.as_deref() == Some(id.as_str()) {
            self.splitting_id = None;
        }
        if self.cancelling_id.as_deref() == Some(id.as_str()) {
            self.cancelling_id = None;
        }
        let part_count = output_paths.len();
        let total_pages: usize = part_page_counts.iter().sum();
        let title = self
            .books
            .iter()
            .find(|b| b.id == id)
            .map(|b| b.title.trim())
            .filter(|t| !t.is_empty())
            .map(|t| format!(" \"{t}\""))
            .unwrap_or_default();
        self.notice = Some(format!(
            "Split{title} into {part_count} CBZ volume{} ({total_pages} pages total) and added to queue.",
            if part_count == 1 { "" } else { "s" }
        ));
        self.sync_book_window(false, cx);
        if !output_paths.is_empty() {
            self.import_paths(output_paths, window, cx);
            out.dispatched = true;
        }
        out
    }

    pub(super) fn on_export_finished(&mut self, exported_path: PathBuf) -> EventOutcome {
        self.notice = Some(format!("Exported to {}", exported_path.display()));
        crate::platform::reveal_path(&exported_path);
        EventOutcome::default()
    }

    pub(super) fn on_staged_source_ready(
        &mut self,
        path: PathBuf,
        notice: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        self.url_importing = false;
        self.url_bar_open = false;
        self.notice = Some(notice);
        self.import_paths(vec![path], window, cx);
        EventOutcome {
            dispatched: true,
            ..EventOutcome::default()
        }
    }

    pub(super) fn on_task_progress(&mut self, message: String, progress: f32) -> EventOutcome {
        let pct = (progress.clamp(0.0, 1.0) * 100.0).round() as u32;
        let formatted = if pct > 0 && pct < 100 {
            format!("{message} ({pct}%)")
        } else {
            message
        };
        self.notice = Some(formatted);
        EventOutcome::default()
    }
}
