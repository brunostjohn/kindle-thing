use super::*;

impl KindleThing {
    pub(super) fn engine_ready(&self) -> bool {
        self.engine_state == EngineState::Ready
    }

    pub(super) fn device_busy(&self) -> bool {
        self.device_action.is_some()
    }

    pub(super) fn is_device_online(&self) -> bool {
        self.connected || (self.device_detected && !self.device_ejected)
    }

    pub(super) fn has_open_modal(&self) -> bool {
        self.command_palette.open
            || self.metadata_modal.is_some()
            || self.bulk_modal.is_some()
            || self.device_meta_modal.is_some()
            || self.auto_group_modal.is_some()
            || self.pdoc_upgrade_modal.is_some()
    }

    pub(super) fn on_book_window_closed(&mut self) {
        self.book_window = None;
        self.book_window_id = None;
        crate::platform::release_unused_heap_memory();
    }

    pub(super) fn on_preset_window_closed(&mut self) {
        self.preset_window = None;
        crate::platform::release_unused_heap_memory();
    }

    pub(super) fn on_preview_window_closed(&mut self) {
        self.preview_window = None;
        crate::platform::release_unused_heap_memory();
    }

    pub(super) fn on_book_preview_window_closed(&mut self) {
        self.book_preview_window = None;
        crate::platform::release_unused_heap_memory();
    }

    /// Exit Online Search / Downloads and immediately release decoded online cover textures
    /// (they reload in <1ms from disk cache if the user re-opens Online Search) to keep idle RSS low.
    pub(super) fn leave_online_search(&mut self, cx: &mut Context<Self>) {
        let was_open = self.online_search_view;
        self.online_search_view = false;
        self.online_search.show_downloads = false;
        if was_open {
            self.online_search.release_idle_memory(cx);
            crate::platform::release_unused_heap_memory();
        }
    }

    pub fn can_close(&mut self, cx: &mut Context<Self>) -> bool {
        if matches!(self.update_state, UpdateState::Installing { .. }) {
            self.notice =
                Some("Finishing update installation. Wait a moment before closing.".into());
            cx.notify();
            return false;
        }
        if self.splitting_id.is_some() {
            self.notice =
                Some("Finishing comic volume split. Wait a moment before closing.".into());
            cx.notify();
            return false;
        }
        if self.active.is_some() {
            self.notice = Some(if self.running {
                "A book is still in progress. Click \"Stop after this book\" or wait for it to finish before closing."
                    .into()
            } else {
                "Finishing this book safely. Close the window once it finishes.".into()
            });
            cx.notify();
            false
        } else {
            // Synchronously flush unsaved edits from secondary windows directly to disk BEFORE
            // allowing the app to close/quit, without re-entering `KindleThing`.
            let book_win = self.book_window.take();
            self.book_window_id = None;
            let preset_win = self.preset_window.take();
            let preview_win = self.preview_window.take();
            let book_preview_win = self.book_preview_window.take();

            let mut need_persist_books = false;
            let mut need_persist_settings = false;

            if let Some((_, ref view)) = book_win {
                let pending_edit = view.update(cx, |win, cx| {
                    let edit = win.take_pending_dirty_edit(cx);
                    win.clear_resources(cx);
                    edit
                });
                if let Some((book_id, edit)) = pending_edit
                    && self.apply_book_metadata_edit_in_memory(&book_id, edit)
                {
                    need_persist_books = true;
                }
            }
            if let Some((_, ref view)) = preset_win {
                let pending_preset = view.update(cx, |win, cx| {
                    let pending = win.take_pending_preset_on_close(cx);
                    win.clear_resources(cx);
                    pending
                });
                if let Some((preset, assign_book)) = pending_preset {
                    let books_changed =
                        self.upsert_typography_preset_in_memory(preset, assign_book);
                    need_persist_settings = true;
                    if books_changed {
                        need_persist_books = true;
                    }
                }
            }
            if let Some((_, ref view)) = preview_win {
                view.update(cx, |win, cx| win.clear_resources(cx));
            }
            if let Some((_, ref view)) = book_preview_win {
                view.update(cx, |win, cx| win.clear_resources(cx));
            }

            if need_persist_settings {
                self.persist_settings();
            }
            if need_persist_books || self.persist_dirty {
                self.persist();
            }
            self.persist_worker.flush();

            self.cover_cache.clear(cx);
            self.online_search.cover_cache.clear(cx);
            self.clear_remote_covers(cx);

            if book_win.is_some()
                || preset_win.is_some()
                || preview_win.is_some()
                || book_preview_win.is_some()
            {
                cx.spawn(async move |_, cx| {
                    if let Some((win_handle, _)) = book_win {
                        let _ = win_handle.update(cx, |_, window, _| window.remove_window());
                    }
                    if let Some((win_handle, _)) = preset_win {
                        let _ = win_handle.update(cx, |_, window, _| window.remove_window());
                    }
                    if let Some((win_handle, _)) = preview_win {
                        let _ = win_handle.update(cx, |_, window, _| window.remove_window());
                    }
                    if let Some((win_handle, _)) = book_preview_win {
                        let _ = win_handle.update(cx, |_, window, _| window.remove_window());
                    }
                })
                .detach();
            }
            true
        }
    }

    pub(super) fn start_update(
        &mut self,
        silent: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.update_state.is_busy()
            || matches!(
                self.update_state,
                UpdateState::ManagedExternally { .. } | UpdateState::ReadyToRestart { .. }
            )
        {
            return;
        }
        self.update_generation = self.update_generation.wrapping_add(1);
        let generation = self.update_generation;
        let cancel = updater::new_cancel_token();
        self.update_cancel = Some(cancel.clone());
        self.update_restart_path = None;
        if !silent {
            self.update_state = UpdateState::Checking;
            cx.notify();
        }
        let receiver = updater::spawn_update(self.root.join("updates"), cancel);
        cx.spawn_in(window, async move |this, cx| {
            let mut last_dl_notify: Option<std::time::Instant> = None;
            let mut last_dl_pct: Option<u32> = None;
            while let Ok(event) = receiver.recv().await {
                let mut stop = false;
                let updated = this.update(cx, |view, cx| {
                    if view.update_generation != generation {
                        stop = true;
                        return;
                    }
                    let mut should_notify = true;
                    match event {
                        UpdateEvent::ManagedExternally { label, command } => {
                            view.update_cancel = None;
                            view.update_state = UpdateState::ManagedExternally { label, command };
                            stop = true;
                        }
                        UpdateEvent::UpToDate => {
                            view.update_cancel = None;
                            view.update_state = UpdateState::UpToDate;
                            stop = true;
                        }
                        UpdateEvent::Downloading {
                            version,
                            done,
                            total,
                        } => {
                            let was_downloading =
                                matches!(view.update_state, UpdateState::Downloading { .. });
                            let pct = total.and_then(|t| {
                                (t > 0).then(|| (done.saturating_mul(100) / t).min(100) as u32)
                            });
                            let done_all = total.is_some_and(|t| done >= t);
                            view.update_state = UpdateState::Downloading {
                                version,
                                done,
                                total,
                            };
                            if !was_downloading {
                                last_dl_notify = Some(std::time::Instant::now());
                                last_dl_pct = pct;
                            } else if view.settings_view {
                                let due = done_all
                                    || pct != last_dl_pct
                                    || last_dl_notify.is_none_or(|prev| {
                                        prev.elapsed() >= Duration::from_millis(100)
                                    });
                                if due {
                                    last_dl_notify = Some(std::time::Instant::now());
                                    last_dl_pct = pct;
                                } else {
                                    should_notify = false;
                                }
                            } else {
                                should_notify = false;
                            }
                        }
                        UpdateEvent::Installing { version } => {
                            view.update_cancel = None;
                            view.update_state = UpdateState::Installing { version };
                        }
                        UpdateEvent::ReadyToRestart {
                            version,
                            restart_path,
                        } => {
                            view.update_cancel = None;
                            view.update_restart_path = restart_path;
                            view.update_state = UpdateState::ReadyToRestart { version };
                            stop = true;
                        }
                        UpdateEvent::Failed(message) => {
                            view.update_cancel = None;
                            view.update_state = if silent {
                                UpdateState::Idle
                            } else {
                                UpdateState::Error(message)
                            };
                            stop = true;
                        }
                    }
                    if should_notify {
                        cx.notify();
                    }
                });
                if updated.is_err() || stop {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn restart_to_update(&mut self, cx: &mut Context<Self>) {
        if !self.can_close(cx) {
            return;
        }
        #[cfg(feature = "fake-ui")]
        {
            let version = match &self.update_state {
                UpdateState::ReadyToRestart { version } => version.clone(),
                _ => return,
            };
            self.update_state = UpdateState::UpToDate;
            self.update_restart_path = None;
            self.notice = Some(format!("Simulated restart into Kindle Thing v{version}."));
            cx.notify();
        }
        #[cfg(not(feature = "fake-ui"))]
        {
            if !matches!(self.update_state, UpdateState::ReadyToRestart { .. }) {
                return;
            }
            self._ipc_guard = None;
            self._instance_lock = None;
            if let Some(path) = self.update_restart_path.take() {
                cx.set_restart_path(path);
            }
            cx.restart();
        }
    }

    pub(super) fn open_output_folder(&self) {
        let dir = self.root.join("books");
        let _ = std::fs::create_dir_all(&dir);
        crate::platform::open_folder(&dir);
    }

    pub(super) fn reveal_logs(&self) {
        let log = self.root.join("engine.log");
        if log.exists() {
            crate::platform::reveal_path(&log);
        } else {
            let _ = std::fs::create_dir_all(&self.root);
            crate::platform::open_folder(&self.root);
        }
    }

    #[cfg(feature = "fake-ui")]
    pub(super) fn toggle_fps(&mut self, cx: &mut Context<Self>) {
        self.show_fps = !self.show_fps;
        cx.notify();
    }

    #[cfg(feature = "fake-ui")]
    pub(super) fn fake_toggle_usb(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        let next = !self.device_detected;
        self.send(Request::FakeSetPlugged(next));
        cx.notify();
    }

    #[cfg(feature = "fake-ui")]
    pub(super) fn fake_add_sample(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let seq = self.fake_sample_seq;
        self.fake_sample_seq = self.fake_sample_seq.saturating_add(1);
        let path = crate::engine::fake::create_extra_sample_source(&self.root, seq);
        self.import_paths(vec![path], window, cx);
    }

    #[cfg(feature = "fake-ui")]
    pub(super) fn fake_reset(&mut self, cx: &mut Context<Self>) {
        if self.active.is_some() || self.splitting_id.is_some() {
            return;
        }
        if let Some(cancel) = self.update_cancel.take() {
            cancel.cancel();
        }
        self.update_generation = self.update_generation.wrapping_add(1);
        self.update_state = UpdateState::Idle;
        self.update_restart_path = None;
        let _ = std::fs::remove_dir_all(self.root.join("books"));
        let _ = std::fs::remove_dir_all(self.root.join("fake-sources"));
        let _ = std::fs::remove_dir_all(self.root.join("fake-covers"));
        let _ = std::fs::remove_dir_all(self.root.join("fake-calibre"));
        let _ = std::fs::remove_dir_all(self.root.join("sdr-backups"));
        self.cover_cache.clear(cx);
        self.online_search.cover_cache.clear(cx);
        self.online_search.results = None;
        self.online_search.detail = None;
        self.online_search.downloads = crate::engine::downloads::DownloadQueueSnapshot::default();
        self.online_search.rebuild_search_rows();
        self.online_search.rebuild_detail_rows();
        self.online_search.rebuild_downloads_kinds();
        self.online_search.loading = false;
        self.online_search.show_downloads = false;
        self.online_search_view = false;
        self.zlib_session = ZlibSession::default();
        self.zlib_auth_busy = false;
        self.zlib_auth_error = None;
        self.zlib_domain_probes.clear();
        self.pending_download_prefills.clear();
        self.pending_lookup_counts.clear();
        self.clear_remote_covers(cx);
        self.pending_inspects.clear();
        self.in_flight_inspects.clear();
        self.selected_queue_ids.clear();
        self.selected_completed_ids.clear();
        self.selected_calibre_dirs.clear();
        self.selected_device_paths.clear();
        self.selection_anchor = None;
        self.focused_row_index = None;
        self.close_metadata_modal();
        self.close_bulk_modal();
        self.close_device_metadata_modal();
        self.command_palette.close_immediate();
        self.books = crate::engine::fake::seed_sample_books(&self.root);
        self.completed_view = false;
        self.device_view = false;
        self.calibre_view = false;
        self.reader_notes_view = false;
        self.device_books.clear();
        self.device_loading = false;
        self.calibre_root = None;
        self.calibre_books.clear();
        self.calibre_total_candidates = 0;
        self.calibre_loading = false;
        self.pending_calibre_scan = None;
        self.reader_notes.clear_data();
        self.sdr_backups.clear();
        self.sdr_busy = false;
        self.book_toc_cache.clear();
        self.book_toc_loading.clear();
        self.pending_live_preview_book_id = None;
        self.cancelling_id = None;
        self.splitting_id = None;
        self.notice = None;
        self.fake_sample_seq = 0;
        self.invalidate_book_caches();
        self.invalidate_device_cache();
        self.invalidate_calibre_cache();
        self.persist();
        self.sync_book_window(true, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }
}
