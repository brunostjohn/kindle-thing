use super::*;

impl KindleThing {
    pub(super) fn on_queue_view(&self) -> bool {
        !self.completed_view
            && !self.device_view
            && !self.calibre_view
            && !self.settings_view
            && !self.reader_notes_view
            && !self.online_search_view
    }

    pub(super) fn paste_cover_target_book_id(&mut self, cx: &App) -> Option<String> {
        if self.on_queue_view() {
            if self.selected_queue_ids.len() == 1
                && let Some(id) = self.selected_queue_ids.iter().next()
                && self.is_book_editable_now(id)
            {
                return Some(id.clone());
            }
            if let Some(row_ix) = self.focused_row_index {
                self.ensure_queue_cache(cx);
                if let Some(&book_ix) = self.queue_cache.indices.get(row_ix)
                    && let Some(book) = self.books.get(book_ix)
                    && book.editable()
                    && self.active.as_deref() != Some(book.id.as_str())
                {
                    return Some(book.id.clone());
                }
            }
        }
        if let Some(id) = self.book_window_id.as_deref()
            && self.is_book_editable_now(id)
        {
            return Some(id.to_owned());
        }
        None
    }

    pub(super) fn apply_clipboard_payload(
        &mut self,
        payload: crate::platform::ClipboardPayload,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match payload {
            crate::platform::ClipboardPayload::Files(paths) => {
                if paths.is_empty() {
                    self.notice =
                        Some("Clipboard has no files, URL, or cover image to paste.".into());
                    cx.notify();
                } else {
                    self.import_paths(paths, window, cx);
                }
            }
            crate::platform::ClipboardPayload::Url(url) => {
                self.url_input
                    .update(cx, |input, cx| input.set_value(url, window, cx));
                self.submit_web_article_url(window, cx);
            }
            crate::platform::ClipboardPayload::ImageBytes(bytes) => {
                if let Some(book_id) = self.paste_cover_target_book_id(cx) {
                    if self.engine_ready()
                        && self.send(Request::ApplyCoverBytes {
                            id: book_id,
                            bytes,
                            crop_to_kindle: true,
                        })
                    {
                        self.notice = Some("Pasted cover image onto book.".into());
                    }
                } else {
                    self.notice = Some("Select a book first to paste a cover image.".into());
                }
                cx.notify();
            }
            crate::platform::ClipboardPayload::Empty => {
                self.notice = Some("Clipboard has no files, URL, or cover image to paste.".into());
                cx.notify();
            }
        }
    }

    pub(super) fn paste_from_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !crate::platform::read_system_clipboard_needs_background() {
            let payload = crate::platform::read_system_clipboard();
            self.apply_clipboard_payload(payload, window, cx);
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let payload = cx
                .background_executor()
                .spawn(async move { crate::platform::read_system_clipboard() })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.apply_clipboard_payload(payload, window, cx);
            });
        })
        .detach();
    }

    pub(super) fn close_command_palette(&mut self, cx: &mut Context<Self>) {
        if let Some(generation) = self.command_palette.begin_close(cx.reduce_motion()) {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(
                        command_palette::PALETTE_EXIT_UNMOUNT_MS,
                    ))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.command_palette.finish_close(generation) {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    pub(super) fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.command_palette.open {
            self.close_command_palette(cx);
            self.focus.focus(window, cx);
        } else {
            self.close_metadata_modal();
            self.close_bulk_modal();
            self.close_device_metadata_modal();
            self.command_palette.open_and_focus(window, cx);
            self.rebuild_command_palette_items(cx);
        }
        cx.notify();
    }

    pub(super) fn rebuild_command_palette_items(&mut self, cx: &App) {
        let selected_editable_count = if !self.on_queue_view() || self.selected_queue_ids.is_empty()
        {
            0
        } else {
            self.books
                .iter()
                .filter(|b| {
                    b.status != Status::Complete
                        && b.editable()
                        && self.active.as_deref() != Some(b.id.as_str())
                        && self.splitting_id.as_deref() != Some(b.id.as_str())
                        && self.selected_queue_ids.contains(&b.id)
                })
                .count()
        };
        let items = build_palette_items(
            &self.books,
            &self.settings.typography_presets,
            self.is_device_online(),
            self.active.is_some(),
            selected_editable_count,
        );
        let query = self.command_palette.search_input.read(cx).value();
        self.command_palette.set_items(items, &query);
    }

    pub(super) fn execute_palette_action(
        &mut self,
        action: PaletteAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_command_palette(cx);
        self.focus.focus(window, cx);
        match action {
            PaletteAction::SwitchToQueue => {
                self.settings_view = false;
                self.device_view = false;
                self.calibre_view = false;
                self.reader_notes_view = false;
                self.online_search_view = false;
                self.completed_view = false;
                self.selection_anchor = None;
                self.focused_row_index = None;
                cx.notify();
            }
            PaletteAction::SwitchToCompleted => {
                self.settings_view = false;
                self.device_view = false;
                self.calibre_view = false;
                self.reader_notes_view = false;
                self.online_search_view = false;
                self.completed_view = true;
                self.selection_anchor = None;
                self.focused_row_index = None;
                cx.notify();
            }
            PaletteAction::SwitchToDevice => {
                self.open_device_view(cx);
            }
            PaletteAction::SwitchToCalibre => {
                self.reader_notes_view = false;
                self.online_search_view = false;
                self.selection_anchor = None;
                self.focused_row_index = None;
                self.open_or_pick_calibre(window, cx);
            }
            PaletteAction::SwitchToReaderNotes => {
                self.open_reader_notes_view(cx);
            }
            PaletteAction::OpenOnlineSearch => {
                self.open_online_search(Some(OnlineSearchTab::All), window, cx);
            }
            PaletteAction::OpenDownloadsQueue => {
                self.open_online_downloads(cx);
            }
            PaletteAction::OpenSettings => {
                self.open_settings(cx);
            }
            PaletteAction::AddFilesOrFolders => {
                self.pick_files_or_folders(window, cx);
            }
            PaletteAction::ToggleWebUrlBar => {
                self.settings_view = false;
                self.device_view = false;
                self.calibre_view = false;
                self.reader_notes_view = false;
                self.online_search_view = false;
                self.completed_view = false;
                self.toggle_url_bar(window, cx);
            }
            PaletteAction::PasteFromClipboard => {
                self.paste_from_clipboard(window, cx);
            }
            PaletteAction::ConvertAndCopyAll => {
                self.start_batch(true, cx);
            }
            PaletteAction::ConvertOnlyAll => {
                self.start_batch(false, cx);
            }
            PaletteAction::CancelActiveJob => {
                self.cancel_active_job(cx);
            }
            PaletteAction::BackupSdrs => {
                self.backup_device_sdrs(cx);
            }
            PaletteAction::LoadHighlightsAndVocab => {
                self.open_reader_notes_view(cx);
                self.refresh_reader_notes(cx);
            }
            PaletteAction::NewTypographyPreset => {
                self.open_preset_editor_window(None, None, cx);
            }
            PaletteAction::BulkEditSelected => {
                self.open_bulk_metadata_modal(window, cx);
            }
            PaletteAction::OpenBookDetails(id) => {
                self.open_book_details_window(id, cx);
            }
            PaletteAction::MatchBookMetadata(id) => {
                self.open_metadata_match_modal_in(&id, false, window, cx);
            }
            PaletteAction::PreviewComicBook(id) => {
                self.open_comic_preview_window_for(&id, cx);
            }
            PaletteAction::PreviewBook(id) => {
                self.open_book_preview_window_for(&id, cx);
            }
            PaletteAction::EditPreset(id) => {
                self.open_preset_editor_window(Some(id), None, cx);
            }
        }
    }
}
