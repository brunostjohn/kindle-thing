use super::*;

impl KindleThing {
    pub(super) fn device_action(&mut self, disconnect: bool, cx: &mut Context<Self>) {
        if self.active.is_some() || self.device_busy() {
            return;
        }
        self.notice = None;
        let (action, request) = if disconnect {
            (DeviceAction::Ejecting, Request::Disconnect)
        } else {
            (DeviceAction::Connecting, Request::Connect)
        };
        if self.send(request) {
            self.device_action = Some(action);
        }
        cx.notify();
    }

    pub(super) fn refresh_device_manager(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() {
            return;
        }
        self.device_loading = true;
        if !self.send(Request::ListDeviceBooks) {
            self.device_loading = false;
        }
        cx.notify();
    }

    pub(super) fn delete_device_book(&mut self, filename: String, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() || self.device_loading {
            return;
        }
        self.selected_device_paths.remove(&filename);
        self.selection_anchor = None;
        self.focused_row_index = None;
        self.device_loading = true;
        if !self.send(Request::DeleteDeviceBook { filename }) {
            self.device_loading = false;
        }
        cx.notify();
    }

    pub(super) fn open_device_view(&mut self, cx: &mut Context<Self>) {
        self.device_view = true;
        self.calibre_view = false;
        self.settings_view = false;
        self.reader_notes_view = false;
        self.online_search_view = false;
        self.selection_anchor = None;
        self.focused_row_index = None;
        self.refresh_sdr_backups(cx);
        if self.is_device_online() && !self.device_loading && self.active.is_none() {
            self.refresh_device_manager(cx);
            return;
        }
        cx.notify();
    }

    pub(super) fn set_device_progress_filter(
        &mut self,
        filter: DeviceProgressFilter,
        cx: &mut Context<Self>,
    ) {
        if self.device_progress_filter != filter {
            self.device_progress_filter = filter;
            self.focused_row_index = None;
            self.selection_anchor = None;
            self.device_cache.invalidate();
            self.device_scroll.scroll_to_list_top();
            cx.notify();
        }
    }

    pub(super) fn clean_up_finished_device_books(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() || self.device_loading {
            return;
        }
        let finished: Vec<String> = self
            .device_books
            .iter()
            .filter(|e| e.is_finished)
            .map(|e| device_entry_key(e).to_owned())
            .collect();
        if finished.is_empty() {
            self.notice = Some("No finished books found on your Kindle.".into());
            cx.notify();
            return;
        }
        let count = finished.len();
        self.device_loading = true;
        if self.send(Request::CleanUpFinishedDeviceBooks {
            filenames: finished,
        }) {
            self.notice = Some(format!(
                "Backing up .sdr reading state & cleaning up {count} finished book{}…",
                if count == 1 { "" } else { "s" }
            ));
        } else {
            self.device_loading = false;
        }
        cx.notify();
    }

    pub(super) fn reprocess_device_books(&mut self, targets: Vec<String>, cx: &mut Context<Self>) {
        if targets.is_empty()
            || !self.engine_ready()
            || self.active.is_some()
            || self.device_loading
        {
            return;
        }
        let count = targets.len();
        self.device_loading = true;
        if self.send(Request::PullDeviceBooksForReprocess { targets }) {
            self.notice = Some(format!(
                "Pulling {count} book{} from your Kindle for reprocessing…",
                if count == 1 { "" } else { "s" }
            ));
        } else {
            self.device_loading = false;
        }
        cx.notify();
    }

    pub(super) fn bulk_reprocess_selected_device_books(&mut self, cx: &mut Context<Self>) {
        let targets: Vec<String> = self
            .device_books
            .iter()
            .filter(|entry| is_device_book_reprocessable(entry))
            .map(device_entry_key)
            .filter(|&k| self.selected_device_paths.contains(k))
            .map(str::to_owned)
            .collect();
        self.selected_device_paths.clear();
        self.selection_anchor = None;
        self.focused_row_index = None;
        self.reprocess_device_books(targets, cx);
    }

    pub(super) fn reprocess_all_device_books(&mut self, cx: &mut Context<Self>) {
        let targets: Vec<String> = self
            .device_books
            .iter()
            .filter(|entry| is_device_book_reprocessable(entry))
            .map(|entry| device_entry_key(entry).to_owned())
            .collect();
        self.selected_device_paths.clear();
        self.selection_anchor = None;
        self.focused_row_index = None;
        self.reprocess_device_books(targets, cx);
    }

    pub(super) fn pick_swap_device_cover(
        &mut self,
        documents_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() || self.active.is_some() || self.device_loading {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            let rx = crate::platform::prompt_for_filtered_files(
                "Choose Cover",
                false,
                crate::platform::SUPPORTED_COVER_SUFFIXES,
            );
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Some(paths)) = rx.recv().await
                    && let Some(path) = paths.into_iter().next()
                {
                    let _ = this.update(cx, |view, cx| {
                        view.swap_device_book_cover_from_path(documents_path, path, cx);
                    });
                }
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let picker = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("Choose Cover".into()),
            });
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Ok(Some(paths))) = picker.await
                    && let Some(path) = paths.into_iter().next()
                {
                    let _ = this.update(cx, |view, cx| {
                        view.swap_device_book_cover_from_path(documents_path, path, cx);
                    });
                }
            })
            .detach();
        }
    }

    pub(super) fn swap_device_book_cover_from_path(
        &mut self,
        documents_path: String,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() || self.active.is_some() || self.device_loading {
            return;
        }
        self.device_loading = true;
        self.notice = Some("Reading cover image…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let read_res = cx
                .background_executor()
                .spawn(async move { std::fs::read(&path) })
                .await;
            let _ = this.update(cx, |app, cx| match read_res {
                Ok(cover_bytes) => {
                    if app.send(Request::SwapDeviceBookCover {
                        documents_path,
                        cover_bytes,
                    }) {
                        app.notice =
                            Some("Swapping cover & lockscreen thumbnail on Kindle…".into());
                    } else {
                        app.device_loading = false;
                    }
                    cx.notify();
                }
                Err(err) => {
                    app.device_loading = false;
                    app.notice = Some(format!("Couldn't read cover image: {err}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }
}
