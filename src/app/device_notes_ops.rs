use super::*;

impl KindleThing {
    pub(super) fn open_reader_notes_view(&mut self, cx: &mut Context<Self>) {
        self.reader_notes_view = true;
        self.settings_view = false;
        self.calibre_view = false;
        self.device_view = false;
        self.online_search_view = false;
        self.selection_anchor = None;
        self.focused_row_index = None;
        if self.is_device_online()
            && !self.reader_notes.loaded_once
            && !self.reader_notes.loading
            && self.active.is_none()
            && self.engine_ready()
        {
            self.refresh_reader_notes(cx);
            return;
        }
        cx.notify();
    }

    pub(super) fn refresh_reader_notes(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() || self.reader_notes.loading {
            return;
        }
        self.reader_notes.loading = true;
        if !self.send(Request::LoadClippingsAndVocab) {
            self.reader_notes.loading = false;
        }
        cx.notify();
    }

    pub(super) fn pick_export_reader_clippings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() {
            return;
        }
        let query = self.reader_notes.search_input.read(cx).value();
        let books = if query.trim().is_empty() {
            self.reader_notes.clippings.clone()
        } else {
            crate::engine::clippings::filter_clippings(&self.reader_notes.clippings, &query)
        };
        if books.is_empty() {
            self.notice = Some("No highlights or notes to export.".into());
            cx.notify();
            return;
        }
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
                    view.notice = Some("Exporting highlights…".into());
                    view.send(Request::ExportClippingsData { books, dest_dir });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn pick_export_reader_vocab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        let query = self.reader_notes.search_input.read(cx).value();
        let indices = reader_notes_view::filtered_vocab_indices(
            &self.reader_notes.vocab,
            &query,
            self.reader_notes.vocab_filter,
        );
        let entries: Vec<crate::engine::vocab::VocabEntry> = indices
            .into_iter()
            .filter_map(|ix| self.reader_notes.vocab.get(ix).cloned())
            .collect();
        if entries.is_empty() {
            self.notice = Some(
                if self.reader_notes.vocab_filter != VocabFilter::All || !query.trim().is_empty() {
                    "No vocabulary entries match the active filter."
                } else {
                    "No vocabulary entries to export."
                }
                .into(),
            );
            cx.notify();
            return;
        }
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
                    view.notice = Some("Exporting vocabulary…".into());
                    view.send(Request::ExportVocab { entries, dest_dir });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn refresh_sdr_backups(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        self.send(Request::ListSdrBackups);
        cx.notify();
    }

    pub(super) fn backup_device_sdrs(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() || self.sdr_busy {
            return;
        }
        self.sdr_busy = true;
        self.notice = Some("Backing up Kindle .sdr reading state…".into());
        if !self.send(Request::BackupDeviceSdrs) {
            self.sdr_busy = false;
        }
        cx.notify();
    }

    pub(super) fn restore_device_sdrs(&mut self, backup_dir: PathBuf, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() || self.sdr_busy {
            return;
        }
        self.sdr_busy = true;
        self.notice = Some("Restoring Kindle .sdr reading state…".into());
        if !self.send(Request::RestoreDeviceSdrs { backup_dir }) {
            self.sdr_busy = false;
        }
        cx.notify();
    }

    pub(super) fn pick_install_fonts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            let rx = crate::platform::prompt_for_filtered_files(
                "Install",
                true,
                crate::platform::SUPPORTED_FONT_SUFFIXES,
            );
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Some(paths)) = rx.recv().await
                    && !paths.is_empty()
                {
                    let _ = this.update(cx, |view, cx| {
                        view.notice = Some("Installing custom fonts onto your Kindle…".into());
                        view.send(Request::InstallDeviceFonts { paths });
                        cx.notify();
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
                multiple: true,
                prompt: Some("Install".into()),
            });
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Ok(Some(paths))) = picker.await
                    && !paths.is_empty()
                {
                    let _ = this.update(cx, |view, cx| {
                        view.notice = Some("Installing custom fonts onto your Kindle…".into());
                        view.send(Request::InstallDeviceFonts { paths });
                        cx.notify();
                    });
                }
            })
            .detach();
        }
    }

    pub(super) fn pick_extract_clippings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Save".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picker.await
                && let Some(dest_dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |view, cx| {
                    view.notice = Some("Extracting My Clippings.txt from your Kindle…".into());
                    view.send(Request::ExtractDeviceClippings { dest_dir });
                    cx.notify();
                });
            }
        })
        .detach();
    }
}
