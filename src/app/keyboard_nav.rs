use super::*;

impl KindleThing {
    pub(super) fn handle_move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.command_palette.open {
            let len = self.filtered_palette_items(cx).len();
            if delta < 0 {
                self.command_palette.move_up(len);
            } else if delta > 0 {
                self.command_palette.move_down(len);
            }
            cx.notify();
            return;
        }
        if let Some(ref mut modal) = self.metadata_modal {
            if modal.active_tab == MetadataModalTab::Metadata && !modal.candidates.is_empty() {
                let len = modal.candidates.len();
                modal.selected_candidate = if delta < 0 {
                    command_palette::step_selection_up(modal.selected_candidate, len)
                } else if delta > 0 {
                    command_palette::step_selection_down(modal.selected_candidate, len)
                } else {
                    modal.selected_candidate
                };
                modal
                    .candidates_scroll
                    .scroll_to_item(modal.selected_candidate);
                cx.notify();
            }
            return;
        }
        if self.bulk_modal.is_some() {
            return;
        }
        if self.settings_view {
            let step = px(80.);
            self.presets_scroll
                .scroll_by(if delta < 0 { step } else { -step });
            cx.notify();
            return;
        }
        if self.reader_notes_view {
            let step = px(80.);
            window_vlist::scroll_handle_by(
                &self.reader_notes.scroll_handle,
                if delta < 0 { step } else { -step },
            );
            cx.notify();
            return;
        }
        if self.online_search_view {
            let step = px(80.);
            self.online_search
                .active_scroll_handle()
                .scroll_by(if delta < 0 { step } else { -step });
            cx.notify();
            return;
        }
        let len = if self.device_view {
            self.ensure_device_cache(cx);
            self.device_cache.indices.len()
        } else if self.calibre_view {
            self.ensure_calibre_cache(cx);
            self.calibre_cache.indices.len()
        } else if self.completed_view {
            self.ensure_completed_cache(cx);
            self.completed_cache.indices.len()
        } else {
            self.ensure_queue_cache(cx);
            self.queue_cache.indices.len()
        };
        if len == 0 {
            self.focused_row_index = None;
            cx.notify();
            return;
        }
        let step = delta.unsigned_abs();
        let next = match self.focused_row_index {
            None => {
                if delta < 0 {
                    len - 1
                } else {
                    0
                }
            }
            Some(cur) => {
                if delta < 0 {
                    cur.saturating_sub(step).min(len - 1)
                } else {
                    cur.saturating_add(step).min(len - 1)
                }
            }
        };
        self.focused_row_index = Some(next);
        if self.device_view {
            self.device_scroll.scroll_to_item(next);
        } else if self.calibre_view {
            self.calibre_scroll.scroll_to_item(next);
        } else if self.completed_view {
            self.completed_scroll.scroll_to_item(next);
        } else {
            self.queue_scroll.scroll_to_item(next);
        }
        cx.notify();
    }

    pub(super) fn handle_scroll_page(&mut self, down: bool, cx: &mut Context<Self>) {
        if self.command_palette.open || self.metadata_modal.is_some() || self.bulk_modal.is_some() {
            return;
        }
        if self.settings_view {
            self.presets_scroll.scroll_page(down);
        } else if self.online_search_view {
            self.online_search.active_scroll_handle().scroll_page(down);
        } else if self.reader_notes_view {
            window_vlist::scroll_handle_page(&self.reader_notes.scroll_handle, down);
        } else if self.device_view {
            self.device_scroll.scroll_page(down);
        } else if self.calibre_view {
            self.calibre_scroll.scroll_page(down);
        } else if self.completed_view {
            self.completed_scroll.scroll_page(down);
        } else {
            self.queue_scroll.scroll_page(down);
        }
        cx.notify();
    }

    pub(super) fn handle_scroll_edge(&mut self, to_bottom: bool, cx: &mut Context<Self>) {
        if self.command_palette.open || self.metadata_modal.is_some() || self.bulk_modal.is_some() {
            return;
        }
        if self.settings_view {
            if to_bottom {
                self.presets_scroll.scroll_to_bottom();
            } else {
                self.presets_scroll.scroll_to_top();
            }
        } else if self.online_search_view {
            let handle = self.online_search.active_scroll_handle();
            if to_bottom {
                handle.scroll_to_bottom();
            } else {
                handle.scroll_to_top();
            }
        } else if self.reader_notes_view {
            if to_bottom {
                window_vlist::scroll_handle_to_bottom(&self.reader_notes.scroll_handle);
            } else {
                window_vlist::scroll_handle_to_top(&self.reader_notes.scroll_handle);
            }
        } else {
            let handle = if self.device_view {
                &self.device_scroll
            } else if self.calibre_view {
                &self.calibre_scroll
            } else if self.completed_view {
                &self.completed_scroll
            } else {
                &self.queue_scroll
            };
            if to_bottom {
                handle.scroll_to_bottom();
            } else {
                handle.scroll_to_top();
            }
        }
        cx.notify();
    }
}
