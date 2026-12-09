use super::*;

impl KindleThing {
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

    pub(super) fn start_batch(&mut self, copy: bool, cx: &mut Context<Self>) {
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

    pub(super) fn dispatch_next(&mut self, cx: &mut Context<Self>) {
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
                self.active_progress = 0.0;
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
}
