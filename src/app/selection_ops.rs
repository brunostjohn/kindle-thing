use super::*;

impl KindleThing {
    pub(super) fn toggle_queue_selection(
        &mut self,
        row_ix: usize,
        book_id: String,
        modifiers: Modifiers,
        completed: bool,
        cx: &mut Context<Self>,
    ) {
        if completed {
            self.ensure_completed_cache(cx);
        } else {
            self.ensure_queue_cache(cx);
        }
        if modifiers.shift {
            let anchor = self.selection_anchor.unwrap_or(row_ix);
            let (start, end) = if anchor <= row_ix {
                (anchor, row_ix)
            } else {
                (row_ix, anchor)
            };
            let indices = if completed {
                self.completed_cache.indices.clone()
            } else {
                self.queue_cache.indices.clone()
            };
            let set = if completed {
                &mut self.selected_completed_ids
            } else {
                &mut self.selected_queue_ids
            };
            for &book_ix in indices
                .iter()
                .skip(start)
                .take(end.saturating_sub(start).saturating_add(1))
            {
                if let Some(book) = self.books.get(book_ix) {
                    set.insert(book.id.clone());
                }
            }
            self.selection_anchor = Some(anchor);
        } else {
            let set = if completed {
                &mut self.selected_completed_ids
            } else {
                &mut self.selected_queue_ids
            };
            if !set.remove(&book_id) {
                set.insert(book_id);
            }
            self.selection_anchor = Some(row_ix);
        }
        self.focused_row_index = Some(row_ix);
        cx.notify();
    }

    pub(super) fn clear_current_selection(&mut self, cx: &mut Context<Self>) {
        if self.settings_view || self.reader_notes_view || self.online_search_view {
            return;
        }
        if self.device_view {
            self.selected_device_paths.clear();
        } else if self.calibre_view {
            self.selected_calibre_dirs.clear();
        } else if self.completed_view {
            self.selected_completed_ids.clear();
        } else {
            self.selected_queue_ids.clear();
        }
        self.selection_anchor = None;
        cx.notify();
    }

    pub(super) fn selected_active_book_ids(&self) -> Vec<String> {
        if self.settings_view
            || self.device_view
            || self.calibre_view
            || self.reader_notes_view
            || self.online_search_view
        {
            return Vec::new();
        }
        let set = if self.completed_view {
            &self.selected_completed_ids
        } else {
            &self.selected_queue_ids
        };
        if set.is_empty() {
            return Vec::new();
        }
        self.books
            .iter()
            .filter(|b| {
                let in_view = if self.completed_view {
                    b.status == Status::Complete
                } else {
                    b.status != Status::Complete
                };
                in_view && set.contains(&b.id)
            })
            .map(|b| b.id.clone())
            .collect()
    }

    pub(super) fn toggle_calibre_selection(
        &mut self,
        row_ix: usize,
        book_dir: PathBuf,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        self.ensure_calibre_cache(cx);
        if modifiers.shift {
            let anchor = self.selection_anchor.unwrap_or(row_ix);
            let (start, end) = if anchor <= row_ix {
                (anchor, row_ix)
            } else {
                (row_ix, anchor)
            };
            let indices = self.calibre_cache.indices.clone();
            for &book_ix in indices
                .iter()
                .skip(start)
                .take(end.saturating_sub(start).saturating_add(1))
            {
                if let Some(entry) = self.calibre_books.get(book_ix) {
                    self.selected_calibre_dirs.insert(entry.book_dir.clone());
                }
            }
            self.selection_anchor = Some(anchor);
        } else {
            if !self.selected_calibre_dirs.remove(&book_dir) {
                self.selected_calibre_dirs.insert(book_dir);
            }
            self.selection_anchor = Some(row_ix);
        }
        self.focused_row_index = Some(row_ix);
        cx.notify();
    }

    pub(super) fn import_selected_calibre_entries(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_calibre_dirs.is_empty() {
            return;
        }
        let entries: Vec<CalibreBookEntry> = self
            .calibre_books
            .iter()
            .filter(|entry| {
                self.selected_calibre_dirs.contains(&entry.book_dir)
                    && !self.is_calibre_entry_in_queue(entry)
            })
            .cloned()
            .collect();
        self.selected_calibre_dirs.clear();
        self.selection_anchor = None;
        if entries.is_empty() {
            self.notice = Some("All selected Calibre books are already in your queue.".into());
            cx.notify();
        } else {
            self.import_calibre_entries(entries, true, window, cx);
        }
    }

    pub(super) fn toggle_device_selection(
        &mut self,
        row_ix: usize,
        key: String,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        self.ensure_device_cache(cx);
        if modifiers.shift {
            let anchor = self.selection_anchor.unwrap_or(row_ix);
            let (start, end) = if anchor <= row_ix {
                (anchor, row_ix)
            } else {
                (row_ix, anchor)
            };
            let indices = self.device_cache.indices.clone();
            for &entry_ix in indices
                .iter()
                .skip(start)
                .take(end.saturating_sub(start).saturating_add(1))
            {
                if let Some(entry) = self.device_books.get(entry_ix) {
                    self.selected_device_paths
                        .insert(device_entry_key(entry).to_owned());
                }
            }
            self.selection_anchor = Some(anchor);
        } else {
            if !self.selected_device_paths.remove(&key) {
                self.selected_device_paths.insert(key);
            }
            self.selection_anchor = Some(row_ix);
        }
        self.focused_row_index = Some(row_ix);
        cx.notify();
    }

    pub(super) fn bulk_delete_selected_device_books(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready()
            || self.active.is_some()
            || self.device_loading
            || self.selected_device_paths.is_empty()
        {
            return;
        }
        let keys: Vec<String> = self
            .device_books
            .iter()
            .map(device_entry_key)
            .filter(|&key| self.selected_device_paths.contains(key))
            .map(str::to_owned)
            .collect();
        self.selected_device_paths.clear();
        self.selection_anchor = None;
        self.focused_row_index = None;
        if keys.is_empty() {
            cx.notify();
            return;
        }
        let count = keys.len();
        self.device_loading = true;
        if self.send(Request::DeleteDeviceBooks { filenames: keys }) {
            self.notice = Some(format!(
                "Removing {count} book{} from your Kindle…",
                if count == 1 { "" } else { "s" }
            ));
        } else {
            self.device_loading = false;
        }
        cx.notify();
    }
}
