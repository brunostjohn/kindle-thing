use super::*;

impl KindleThing {
    pub(super) fn start_batch_for_ids(
        &mut self,
        ids: Vec<String>,
        copy: bool,
        cx: &mut Context<Self>,
    ) {
        if self.active.is_some() || !self.engine_ready() || ids.is_empty() {
            return;
        }
        let targets: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let pending: VecDeque<String> = self
            .books
            .iter()
            .filter(|book| {
                targets.contains(book.id.as_str())
                    && !book.kind.is_empty()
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

    pub(super) fn bulk_retry_selected(&mut self, cx: &mut Context<Self>) {
        if self.active.is_some() || !self.engine_ready() {
            return;
        }
        let selected_ids = self.selected_active_book_ids();
        if selected_ids.is_empty() {
            return;
        }
        let targets: HashSet<&str> = selected_ids.iter().map(String::as_str).collect();
        let mut inspect_targets: Vec<(String, PathBuf)> = Vec::new();
        let mut convert_ids: Vec<String> = Vec::new();
        let mut any_has_output = false;
        for book in &mut self.books {
            if !targets.contains(book.id.as_str()) || book.status != Status::Failed {
                continue;
            }
            if book.kind.is_empty() {
                book.status = Status::Inspecting;
                book.progress = 0.0;
                book.message = "Reading book details".into();
                inspect_targets.push((book.id.clone(), book.source.clone()));
            } else {
                if book.output.is_some() {
                    any_has_output = true;
                }
                convert_ids.push(book.id.clone());
            }
        }
        let had_inspects = !inspect_targets.is_empty();
        for (id, source) in inspect_targets {
            self.enqueue_inspect(id, source);
        }
        if had_inspects {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
        }
        if !convert_ids.is_empty() {
            let copy = self.copy_mode || any_has_output;
            self.start_batch_for_ids(convert_ids, copy, cx);
        } else if had_inspects {
            cx.notify();
        }
    }

    pub(super) fn bulk_remove_selected(&mut self, cx: &mut Context<Self>) {
        let selected_ids = self.selected_active_book_ids();
        if selected_ids.is_empty() {
            return;
        }
        let selected_set: HashSet<&str> = selected_ids.iter().map(String::as_str).collect();
        let remove_ids: HashSet<String> = self
            .books
            .iter()
            .filter(|b| {
                selected_set.contains(b.id.as_str())
                    && !b.status.active()
                    && self.active.as_deref() != Some(b.id.as_str())
                    && self.splitting_id.as_deref() != Some(b.id.as_str())
            })
            .map(|b| b.id.clone())
            .collect();
        if remove_ids.is_empty() {
            return;
        }
        let removed_covers: Vec<PathBuf> = self
            .books
            .iter()
            .filter(|b| remove_ids.contains(&b.id))
            .filter_map(|b| b.cover.clone())
            .collect();
        for cov in removed_covers {
            self.cover_cache.invalidate(&cov, cx);
        }
        self.pending_inspects
            .retain(|(id, _)| !remove_ids.contains(id));
        let mut rm_dirs = Vec::new();
        for id in &remove_ids {
            // Leave `in_flight_inspects` intact; `finish_inspect` frees slots when workers finish.
            self.selected_queue_ids.remove(id);
            self.selected_completed_ids.remove(id);
            self.book_toc_cache.remove(id);
            self.book_toc_loading.remove(id);
            if uuid::Uuid::parse_str(id).is_ok() {
                rm_dirs.push(self.root.join("books").join(id));
            }
        }
        if !rm_dirs.is_empty() {
            cx.background_executor()
                .spawn(async move {
                    for dir in rm_dirs {
                        let _ = std::fs::remove_dir_all(dir);
                    }
                })
                .detach();
        }
        if self
            .pending_live_preview_book_id
            .as_ref()
            .is_some_and(|id| remove_ids.contains(id))
        {
            self.pending_live_preview_book_id = None;
        }
        if self
            .metadata_modal
            .as_ref()
            .is_some_and(|m| remove_ids.contains(&m.book_id))
        {
            self.close_metadata_modal();
        }
        let before_pending = self.pending.len();
        self.pending.retain(|id| !remove_ids.contains(id));
        let removed_pending = before_pending - self.pending.len();
        self.batch_total = self.batch_total.saturating_sub(removed_pending);
        self.books.retain(|book| !remove_ids.contains(&book.id));
        self.selection_anchor = None;
        self.focused_row_index = None;
        self.invalidate_book_caches();
        self.persist();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(super) fn bulk_assign_preset_to_selected(
        &mut self,
        preset_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let valid_preset = preset_id.filter(|pid| self.settings.preset_by_id(pid).is_some());
        let selected_ids = self.selected_active_book_ids();
        if selected_ids.is_empty() {
            return;
        }
        let targets: HashSet<&str> = selected_ids.iter().map(String::as_str).collect();
        let mut changed = 0usize;
        for book in &mut self.books {
            if targets.contains(book.id.as_str())
                && self.active.as_deref() != Some(book.id.as_str())
                && book.editable()
                && book.kind != "comic"
                && book.typography_preset_id != valid_preset
            {
                book.typography_preset_id = valid_preset.clone();
                book.invalidate_output_on_edit();
                changed += 1;
            }
        }
        if changed > 0 {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            self.notice = Some(format!(
                "Updated reading preset on {changed} book{}.",
                if changed == 1 { "" } else { "s" }
            ));
            cx.notify();
        }
    }

    pub(super) fn bulk_merge_selected(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() {
            return;
        }
        let selected_ids = self.selected_active_book_ids();
        if selected_ids.len() < 2 {
            self.notice = Some("Select at least 2 comics or 2 documents to merge.".into());
            cx.notify();
            return;
        }
        let targets: HashSet<&str> = selected_ids.iter().map(String::as_str).collect();
        let comics: Vec<usize> = self
            .books
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                targets.contains(b.id.as_str()) && b.status != Status::Complete && b.kind == "comic"
            })
            .map(|(ix, _)| ix)
            .collect();
        if comics.len() >= 2 {
            self.dispatch_merge_books(&comics, true, cx);
            return;
        }
        let docs: Vec<usize> = self
            .books
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                targets.contains(b.id.as_str())
                    && b.status != Status::Complete
                    && b.kind == "book"
                    && crate::engine::doc_formats::detect_doc_format(&b.source).is_some()
            })
            .map(|(ix, _)| ix)
            .collect();
        if docs.len() >= 2 {
            self.dispatch_merge_books(&docs, false, cx);
        } else {
            self.notice =
                Some("Select at least 2 comics or 2 convertible documents to merge.".into());
            cx.notify();
        }
    }

    pub(super) fn open_bulk_metadata_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editable_ids: Vec<String> = self
            .selected_active_book_ids()
            .into_iter()
            .filter(|id| self.is_book_editable_now(id))
            .collect();
        if editable_ids.is_empty() {
            self.notice = Some("Select editable queued books to bulk edit.".into());
            cx.notify();
            return;
        }
        self.command_palette.close_immediate();
        self.close_metadata_modal();
        let state = BulkMetadataModalState::new(&self.books, editable_ids, window, cx);
        let sub_author =
            cx.subscribe_in(&state.author_input, window, |this, input, event, _, cx| {
                if matches!(event, InputEvent::Change)
                    && !input.read(cx).value().trim().is_empty()
                    && let Some(modal) = this.bulk_modal.as_mut()
                    && !modal.apply_author
                {
                    modal.apply_author = true;
                    cx.notify();
                }
            });
        let sub_series =
            cx.subscribe_in(&state.series_input, window, |this, input, event, _, cx| {
                if matches!(event, InputEvent::Change)
                    && !input.read(cx).value().trim().is_empty()
                    && let Some(modal) = this.bulk_modal.as_mut()
                    && !modal.apply_series
                {
                    modal.apply_series = true;
                    cx.notify();
                }
            });
        self.bulk_modal_subs = vec![sub_author, sub_series];
        self.bulk_modal = Some(state);
        cx.notify();
    }

    pub(super) fn apply_bulk_metadata_modal(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.bulk_modal.take() else {
            return;
        };
        self.bulk_modal_subs.clear();
        let author_val = modal
            .apply_author
            .then(|| modal.author_input.read(cx).value().to_string());
        let series_val = modal
            .apply_series
            .then(|| modal.series_input.read(cx).value().to_string());
        let auto_number_start = modal.auto_number_volumes.then_some(modal.start_volume);
        let preset_override = modal.apply_preset.then(|| {
            modal
                .preset_id
                .filter(|pid| self.settings.preset_by_id(pid).is_some())
        });
        let active_id = self.active.clone();
        let split_id = self.splitting_id.clone();
        let target_ids: Vec<String> = modal
            .book_ids
            .into_iter()
            .filter(|id| {
                active_id.as_deref() != Some(id.as_str())
                    && split_id.as_deref() != Some(id.as_str())
            })
            .collect();
        let modified = apply_bulk_metadata_to_books(
            &mut self.books,
            &target_ids,
            author_val.as_deref(),
            series_val.as_deref(),
            auto_number_start,
            modal.direction.as_deref(),
            modal.panel_mode,
            preset_override,
        );
        if modified > 0 {
            let sync_open_inputs = self
                .book_window_id
                .as_deref()
                .is_some_and(|wid| target_ids.iter().any(|t| t == wid));
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(sync_open_inputs, cx);
            self.sync_preview_window(cx);
            self.notice = Some(format!(
                "Updated metadata on {modified} book{}.",
                if modified == 1 { "" } else { "s" }
            ));
        }
        cx.notify();
    }
}
