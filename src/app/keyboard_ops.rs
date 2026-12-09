use super::*;

impl KindleThing {
    pub(super) fn focus_active_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.command_palette.open {
            self.command_palette
                .search_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else if let Some(ref modal) = self.metadata_modal {
            modal
                .title_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else if let Some(ref bulk) = self.bulk_modal {
            bulk.author_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else if self.settings_view {
            self.preset_search_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else if self.online_search_view {
            self.online_search
                .search_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else if self.reader_notes_view {
            self.reader_notes
                .search_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else if self.device_view {
            self.device_search_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else if self.calibre_view {
            self.calibre_search_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else if self.completed_view {
            self.completed_search_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else {
            self.queue_search_input
                .update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn handle_select_all(&mut self, cx: &mut Context<Self>) {
        if self.command_palette.open
            || self.metadata_modal.is_some()
            || self.bulk_modal.is_some()
            || self.settings_view
            || self.reader_notes_view
            || self.online_search_view
        {
            return;
        }
        if self.device_view {
            self.ensure_device_cache(cx);
            let indices = self.device_cache.indices.clone();
            for &ix in indices.iter() {
                if let Some(entry) = self.device_books.get(ix) {
                    self.selected_device_paths
                        .insert(device_entry_key(entry).to_owned());
                }
            }
        } else if self.calibre_view {
            self.ensure_calibre_cache(cx);
            let indices = self.calibre_cache.indices.clone();
            for &ix in indices.iter() {
                if let Some(entry) = self.calibre_books.get(ix) {
                    self.selected_calibre_dirs.insert(entry.book_dir.clone());
                }
            }
        } else if self.completed_view {
            self.ensure_completed_cache(cx);
            let indices = self.completed_cache.indices.clone();
            for &ix in indices.iter() {
                if let Some(book) = self.books.get(ix) {
                    self.selected_completed_ids.insert(book.id.clone());
                }
            }
        } else {
            self.ensure_queue_cache(cx);
            let indices = self.queue_cache.indices.clone();
            for &ix in indices.iter() {
                if let Some(book) = self.books.get(ix) {
                    self.selected_queue_ids.insert(book.id.clone());
                }
            }
        }
        cx.notify();
    }

    pub(super) fn handle_preview_selected(&mut self, cx: &mut Context<Self>) {
        if self.command_palette.open
            || self.metadata_modal.is_some()
            || self.bulk_modal.is_some()
            || self.settings_view
            || self.device_view
            || self.calibre_view
            || self.reader_notes_view
            || self.online_search_view
        {
            return;
        }
        let mut target: Option<(String, bool)> = None;
        if let Some(row_ix) = self.focused_row_index {
            let book_ix = if self.completed_view {
                self.ensure_completed_cache(cx);
                self.completed_cache.indices.get(row_ix).copied()
            } else {
                self.ensure_queue_cache(cx);
                self.queue_cache.indices.get(row_ix).copied()
            };
            if let Some(ix) = book_ix
                && let Some(book) = self.books.get(ix)
            {
                target = Some((book.id.clone(), book.kind == "comic"));
            }
        }
        if target.is_none()
            && let Some(first_id) = self.selected_active_book_ids().into_iter().next()
            && let Some(book) = self.books.iter().find(|b| b.id == first_id)
        {
            target = Some((book.id.clone(), book.kind == "comic"));
        }
        if let Some((id, is_comic)) = target {
            if is_comic {
                self.open_comic_preview_window_for(&id, cx);
            } else {
                self.open_book_preview_window_for(&id, cx);
            }
        }
    }

    pub(super) fn handle_delete_selected(&mut self, cx: &mut Context<Self>) {
        if self.command_palette.open
            || self.metadata_modal.is_some()
            || self.bulk_modal.is_some()
            || self.settings_view
            || self.calibre_view
            || self.reader_notes_view
            || self.online_search_view
        {
            return;
        }
        if self.device_view {
            if !self.selected_device_paths.is_empty() {
                self.bulk_delete_selected_device_books(cx);
            } else if let Some(row_ix) = self.focused_row_index {
                self.ensure_device_cache(cx);
                if let Some(&entry_ix) = self.device_cache.indices.get(row_ix)
                    && let Some(entry) = self.device_books.get(entry_ix)
                {
                    let key = device_entry_key(entry).to_owned();
                    self.delete_device_book(key, cx);
                }
            }
            return;
        }
        if !self.selected_active_book_ids().is_empty() {
            self.bulk_remove_selected(cx);
        } else if let Some(row_ix) = self.focused_row_index {
            let book_ix = if self.completed_view {
                self.ensure_completed_cache(cx);
                self.completed_cache.indices.get(row_ix).copied()
            } else {
                self.ensure_queue_cache(cx);
                self.queue_cache.indices.get(row_ix).copied()
            };
            if let Some(ix) = book_ix
                && let Some(book) = self.books.get(ix)
                && !book.status.active()
                && self.active.as_deref() != Some(book.id.as_str())
                && self.splitting_id.as_deref() != Some(book.id.as_str())
            {
                let id = book.id.clone();
                self.remove_book(&id, cx);
            }
        }
    }

    pub(super) fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.command_palette.open {
            self.close_command_palette(cx);
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.metadata_modal.is_some() {
            self.close_metadata_modal();
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.bulk_modal.is_some() {
            self.close_bulk_modal();
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.device_meta_modal.is_some() {
            self.close_device_metadata_modal();
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.auto_group_modal.is_some() {
            self.close_auto_group_modal();
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.pdoc_upgrade_modal.is_some() {
            self.close_pdoc_upgrade_modal();
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.url_bar_open && self.on_queue_view() {
            self.url_bar_open = false;
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        let search_focused = [
            &self.queue_search_input,
            &self.completed_search_input,
            &self.device_search_input,
            &self.calibre_search_input,
            &self.preset_search_input,
            &self.reader_notes.search_input,
            &self.online_search.search_input,
            &self.zlib_domain_input,
            &self.zlib_email_input,
            &self.zlib_password_input,
            &self.zlib_userid_input,
            &self.zlib_userkey_input,
            &self.url_input,
        ]
        .iter()
        .any(|input| input.read(cx).focus_handle(cx).is_focused(window));
        if search_focused {
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.online_search_view && self.online_search.show_downloads {
            self.online_search.show_downloads = false;
            self.online_search_view = false;
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.online_search_view && self.online_search.detail.is_some() {
            self.online_search.detail = None;
            self.online_search.results_scroll.scroll_to_top();
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        let has_selection =
            if self.settings_view || self.reader_notes_view || self.online_search_view {
                false
            } else if self.device_view {
                !self.selected_device_paths.is_empty()
            } else if self.calibre_view {
                !self.selected_calibre_dirs.is_empty()
            } else if self.completed_view {
                !self.selected_completed_ids.is_empty()
            } else {
                !self.selected_queue_ids.is_empty()
            };
        if has_selection {
            self.clear_current_selection(cx);
            return;
        }
        if self.reader_notes_view
            || self.settings_view
            || self.device_view
            || self.calibre_view
            || self.online_search_view
        {
            self.reader_notes_view = false;
            self.settings_view = false;
            self.device_view = false;
            self.calibre_view = false;
            self.online_search_view = false;
            self.selection_anchor = None;
            self.focused_row_index = None;
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.focused_row_index.is_some() {
            self.focused_row_index = None;
            cx.notify();
        }
    }

    pub(super) fn handle_convert_all_shortcut(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready()
            || self.active.is_some()
            || self.command_palette.open
            || self.metadata_modal.is_some()
            || self.bulk_modal.is_some()
        {
            return;
        }
        let copy = self.is_device_online();
        if !self.completed_view
            && !self.device_view
            && !self.calibre_view
            && !self.settings_view
            && !self.reader_notes_view
            && !self.online_search_view
            && !self.selected_queue_ids.is_empty()
        {
            let ids = self.selected_active_book_ids();
            if !ids.is_empty() {
                self.start_batch_for_ids(ids, copy, cx);
                return;
            }
        }
        self.start_batch(copy, cx);
    }
}
