use super::*;

impl KindleThing {
    pub(super) fn open_auto_group_modal(&mut self, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() || self.device_loading {
            return;
        }
        let format = self.settings.series_title_format;
        let plan = crate::engine::auto_group::build_auto_group_plan(&self.device_books, format);
        self.close_metadata_modal();
        self.close_bulk_modal();
        self.close_device_metadata_modal();
        self.close_pdoc_upgrade_modal();
        self.command_palette.close_immediate();
        self.auto_group_modal = Some(AutoGroupModalState {
            plan,
            format,
            scroll_handle: ScrollHandle::new(),
        });
        cx.notify();
    }

    pub(super) fn apply_auto_group_modal(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.auto_group_modal.as_ref() else {
            return;
        };
        let patches = crate::engine::auto_group::collect_selected_patches(&modal.plan);
        if patches.is_empty() {
            return;
        }
        let count = patches.len();
        self.close_auto_group_modal();
        self.device_loading = true;
        if self.send(Request::UpdateDeviceBooksMetadataBatch { patches }) {
            self.notice = Some(format!(
                "Auto-grouping {count} book{} on your Kindle…",
                if count == 1 { "" } else { "s" }
            ));
        } else {
            self.device_loading = false;
        }
        cx.notify();
    }

    pub(super) fn collect_pdoc_local_hints(
        &self,
    ) -> Vec<crate::engine::pdoc_upgrade::PdocLocalHint> {
        let mut hints = Vec::new();
        for book in &self.books {
            if let Some(asin) = crate::engine::metadata::normalize_asin(&book.asin) {
                hints.push(crate::engine::pdoc_upgrade::PdocLocalHint {
                    title: book.title.clone(),
                    author: book.author.clone(),
                    series: book.series.clone(),
                    series_index: book.series_index.clone(),
                    asin,
                    isbn: book.isbn.clone(),
                    publisher: book.publisher.clone(),
                    source_label: "Kindle Thing Queue".to_owned(),
                });
            }
        }
        for entry in &self.calibre_books {
            if let Some(asin) = entry
                .asin
                .as_deref()
                .and_then(crate::engine::metadata::normalize_asin)
            {
                hints.push(crate::engine::pdoc_upgrade::PdocLocalHint {
                    title: entry.title.clone(),
                    author: entry.author_display(),
                    series: entry.series.clone().unwrap_or_default(),
                    series_index: entry.series_index.clone().unwrap_or_default(),
                    asin,
                    isbn: entry.isbn.clone().unwrap_or_default(),
                    publisher: entry.publisher.clone().unwrap_or_default(),
                    source_label: "Calibre Library".to_owned(),
                });
            }
        }
        hints
    }

    pub(super) fn start_pdoc_to_ebok_upgrade(
        &mut self,
        target_paths: Option<Vec<String>>,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready()
            || self.active.is_some()
            || self.device_loading
            || self.pdoc_upgrade_scanning
        {
            return;
        }
        let eligible_count = self
            .device_books
            .iter()
            .filter(|entry| {
                if !crate::engine::pdoc_upgrade::is_pdoc_kfx_entry(entry) {
                    return false;
                }
                match target_paths.as_deref() {
                    Some(paths) => {
                        let key = device_entry_key(entry);
                        paths.iter().any(|p| {
                            p.eq_ignore_ascii_case(&key)
                                || p.eq_ignore_ascii_case(&entry.documents_path)
                                || p.eq_ignore_ascii_case(&entry.relative_path)
                                || p.eq_ignore_ascii_case(&entry.filename)
                        })
                    }
                    None => true,
                }
            })
            .count();
        if eligible_count == 0 {
            self.notice = Some("All DRM-free KFX books here are already EBOK.".into());
            cx.notify();
            return;
        }

        let books_light: Vec<crate::engine::device::RemoteBookEntry> = self
            .device_books
            .iter()
            .map(|b| {
                let mut cloned = b.clone();
                cloned.cover_jpeg = None;
                cloned
            })
            .collect();
        let local_hints = self.collect_pdoc_local_hints();
        self.pdoc_upgrade_req_gen = self.pdoc_upgrade_req_gen.wrapping_add(1);
        let request_id = self.pdoc_upgrade_req_gen;
        self.pdoc_upgrade_scanning = true;
        if self.send(Request::PreparePdocToEbokUpgrade {
            request_id,
            books: books_light,
            target_paths,
            local_hints,
        }) {
            self.notice = Some(format!(
                "Matching Kindle ASINs for {eligible_count} PDOC {}…",
                if eligible_count == 1 { "book" } else { "books" }
            ));
        } else {
            self.pdoc_upgrade_scanning = false;
        }
        cx.notify();
    }

    pub(super) fn start_pdoc_to_ebok_upgrade_selected(&mut self, cx: &mut Context<Self>) {
        if self.selected_device_paths.is_empty() {
            return;
        }
        let targets: Vec<String> = self
            .device_books
            .iter()
            .filter(|e| {
                self.selected_device_paths.contains(&device_entry_key(e))
                    && crate::engine::pdoc_upgrade::is_pdoc_kfx_entry(e)
            })
            .map(device_entry_key)
            .collect();
        if targets.is_empty() {
            self.notice = Some("None of the selected books are DRM-free PDOC KFX files.".into());
            cx.notify();
            return;
        }
        self.start_pdoc_to_ebok_upgrade(Some(targets), cx);
    }

    pub(super) fn open_pdoc_upgrade_modal(
        &mut self,
        plan: crate::engine::pdoc_upgrade::PdocUpgradePlan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut asin_inputs = Vec::with_capacity(plan.items.len());
        let mut subs = Vec::with_capacity(plan.items.len());
        for (ix, item) in plan.items.iter().enumerate() {
            let initial = item.proposed_asin.clone().unwrap_or_default();
            let input = cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder("B0… or Amazon URL");
                if !initial.is_empty() {
                    state.set_value(initial, window, cx);
                }
                state
            });
            subs.push(cx.subscribe_in(
                &input,
                window,
                move |this, entity, ev: &InputEvent, _window, cx| {
                    if matches!(ev, InputEvent::Change) {
                        let raw = entity.read(cx).value().to_string();
                        if let Some(modal) = this.pdoc_upgrade_modal.as_mut() {
                            crate::engine::pdoc_upgrade::apply_manual_asin_override(
                                &mut modal.plan,
                                ix,
                                &raw,
                            );
                            cx.notify();
                        }
                    }
                },
            ));
            asin_inputs.push(input);
        }

        self.close_metadata_modal();
        self.close_bulk_modal();
        self.close_device_metadata_modal();
        self.close_auto_group_modal();
        self.close_pdoc_upgrade_modal();
        self.command_palette.close_immediate();
        self.pdoc_upgrade_modal_subs = subs;
        self.pdoc_upgrade_modal = Some(PdocUpgradeModalState {
            plan,
            asin_inputs,
            scroll_handle: ScrollHandle::new(),
        });
        cx.notify();
    }

    pub(super) fn apply_pdoc_upgrade_modal(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.pdoc_upgrade_modal.as_ref() else {
            return;
        };
        let patches = crate::engine::pdoc_upgrade::collect_selected_pdoc_patches(&modal.plan);
        if patches.is_empty() {
            return;
        }
        let count = patches.len();
        self.close_pdoc_upgrade_modal();
        self.device_loading = true;
        if self.send(Request::UpdateDeviceBooksMetadataBatch { patches }) {
            self.notice = Some(format!(
                "Upgrading {count} PDOC {} to EBOK & refreshing cover thumbnails…",
                if count == 1 { "book" } else { "books" }
            ));
        } else {
            self.device_loading = false;
        }
        cx.notify();
    }
}
