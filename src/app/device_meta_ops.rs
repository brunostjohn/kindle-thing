use super::*;

impl KindleThing {
    pub(super) fn sync_kindle_model_select(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = KindleModel::all()
            .iter()
            .position(|&m| m == self.settings.kindle_model)
        {
            self.kindle_model_select.update(cx, |sel, cx| {
                sel.set_selected_index(Some(IndexPath::default().row(row)), window, cx);
            });
        }
    }

    pub(super) fn save_current_kindle_profile(&mut self, cx: &mut Context<Self>) {
        let Some(serial) = self.device_serial.clone() else {
            self.notice = Some("Connect a Kindle over USB to save a device profile.".into());
            cx.notify();
            return;
        };
        let label = self
            .detected_kindle_model
            .filter(|m| *m != KindleModel::Auto)
            .map(|m| m.label().to_owned())
            .unwrap_or_else(|| self.device_name.clone());
        if let Some(profile) =
            self.settings
                .upsert_profile_from_current(&serial, &label, self.detected_kindle_model)
        {
            self.active_profile_name = Some(profile.display_name.clone());
            self.persist_settings();
            self.notice = Some(format!(
                "Saved Kindle profile \"{}\" — settings will auto-switch whenever this Kindle connects.",
                profile.display_name
            ));
            cx.notify();
        }
    }

    pub(super) fn apply_saved_kindle_profile(
        &mut self,
        serial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(name) = self.settings.apply_device_profile(serial) {
            self.active_profile_name = Some(name.clone());
            self.sync_kindle_model_select(window, cx);
            self.persist_settings();
            self.invalidate_ready_comics();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            self.notice = Some(format!("Applied Kindle profile \"{name}\"."));
            cx.notify();
        }
    }

    pub(super) fn delete_saved_kindle_profile(&mut self, id: &str, cx: &mut Context<Self>) {
        let deleted_matches_active = self
            .settings
            .device_profiles
            .iter()
            .find(|p| p.id == id)
            .is_some_and(|p| {
                self.device_serial
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(&p.serial))
            });
        if self.settings.delete_device_profile(id) {
            if deleted_matches_active {
                self.active_profile_name = None;
            }
            self.persist_settings();
            self.notice = Some("Deleted Kindle device profile.".into());
            cx.notify();
        }
    }

    pub(super) fn open_device_metadata_modal_for(
        &mut self,
        targets: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if targets.is_empty()
            || !self.engine_ready()
            || self.active.is_some()
            || self.device_loading
        {
            return;
        }
        let matched: Vec<&crate::engine::device::RemoteBookEntry> = self
            .device_books
            .iter()
            .filter(|entry| {
                let key = device_entry_key(entry);
                targets.iter().any(|t| {
                    t.eq_ignore_ascii_case(key)
                        || t.eq_ignore_ascii_case(&entry.documents_path)
                        || t.eq_ignore_ascii_case(&entry.relative_path)
                        || t.eq_ignore_ascii_case(&entry.filename)
                })
            })
            .collect();
        if matched.is_empty() {
            return;
        }

        let ordered_targets: Vec<String> = matched
            .iter()
            .map(|e| device_entry_key(e).to_owned())
            .collect();
        let is_single = matched.len() == 1;
        let mut kfx_editable_count = 0usize;
        let mut non_kfx_count = 0usize;
        let mut drm_count = 0usize;
        for entry in &matched {
            if entry.is_drm_protected {
                drm_count += 1;
            } else if !entry.format.eq_ignore_ascii_case("KFX") {
                non_kfx_count += 1;
            } else {
                kfx_editable_count += 1;
            }
        }

        let shared_str = |f: fn(&crate::engine::device::RemoteBookEntry) -> &str| -> String {
            let first = f(matched[0]).trim();
            if !first.is_empty() && matched.iter().all(|e| f(e).trim() == first) {
                first.to_owned()
            } else {
                String::new()
            }
        };

        let init_title = if is_single {
            matched[0].title.clone()
        } else {
            String::new()
        };
        let init_author = shared_str(|e| &e.author);
        let init_series = shared_str(|e| &e.series);
        let init_series_idx = if is_single {
            matched[0].series_index.clone()
        } else {
            String::new()
        };
        let init_tags = if is_single {
            matched[0].tags.join(", ")
        } else {
            let first = matched[0].tags.join(", ");
            if !first.is_empty() && matched.iter().all(|e| e.tags.join(", ") == first) {
                first
            } else {
                String::new()
            }
        };
        let init_publisher = shared_str(|e| &e.publisher);
        let init_language = shared_str(|e| &e.language);
        let init_asin = if is_single {
            matched[0].asin.clone().unwrap_or_default()
        } else {
            String::new()
        };

        let make_input = |val: String,
                          placeholder: &'static str,
                          window: &mut Window,
                          cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder(placeholder);
                if !val.is_empty() {
                    state.set_value(val, window, cx);
                }
                state
            })
        };

        let title_input = make_input(init_title, "Book title", window, cx);
        let author_input = make_input(init_author, "Author (use ; for multiple)", window, cx);
        let series_input = make_input(
            init_series,
            "Series name (leave blank to clear)",
            window,
            cx,
        );
        let series_index_input = make_input(init_series_idx, "#", window, cx);
        let tags_input = make_input(init_tags, "e.g. Manga, Sci-Fi, Favorites", window, cx);
        let publisher_input = make_input(init_publisher, "Publisher", window, cx);
        let language_input = make_input(init_language, "en", window, cx);
        let asin_input = make_input(init_asin, "B0… (leave blank for PDOC)", window, cx);

        let mut subs = Vec::new();
        for input in [
            &title_input,
            &author_input,
            &series_input,
            &series_index_input,
            &tags_input,
            &publisher_input,
            &language_input,
            &asin_input,
        ] {
            subs.push(
                cx.subscribe_in(input, window, |this, _, ev: &InputEvent, window, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. }) {
                        this.apply_device_metadata_modal(cx);
                        this.focus.focus(window, cx);
                    }
                }),
            );
        }

        if is_single {
            title_input.update(cx, |input, cx| input.focus(window, cx));
        } else {
            series_input.update(cx, |input, cx| input.focus(window, cx));
        }

        self.close_metadata_modal();
        self.close_bulk_modal();
        self.close_device_metadata_modal();
        self.close_auto_group_modal();
        self.close_pdoc_upgrade_modal();
        self.command_palette.close_immediate();
        self.device_meta_modal_subs = subs;
        self.device_meta_modal = Some(DeviceMetadataModalState {
            targets: ordered_targets,
            kfx_editable_count,
            non_kfx_count,
            drm_count,
            is_single,
            apply_title: is_single,
            apply_author: is_single,
            apply_series: true,
            apply_tags: is_single,
            apply_publisher: false,
            apply_language: false,
            apply_asin: false,
            auto_number_series: !is_single && kfx_editable_count > 1,
            start_index: 1,
            series_title_format: self.settings.series_title_format,
            organize_folders: false,
            folder_layout: self.settings.device_folder_layout,
            title_input,
            author_input,
            series_input,
            series_index_input,
            tags_input,
            publisher_input,
            language_input,
            asin_input,
        });
        cx.notify();
    }

    pub(super) fn open_device_metadata_modal_for_selected(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets: Vec<String> = self
            .device_books
            .iter()
            .map(device_entry_key)
            .filter(|&k| self.selected_device_paths.contains(k))
            .map(str::to_owned)
            .collect();
        self.open_device_metadata_modal_for(targets, window, cx);
    }

    pub(super) fn apply_device_metadata_modal(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.device_meta_modal.as_ref() else {
            return;
        };
        if modal.kfx_editable_count == 0 || !modal.has_any_change() {
            return;
        }
        let mut patch = crate::engine::kfx::KfxMetadataPatch::default();
        if modal.is_single && modal.apply_title {
            let val = modal.title_input.read(cx).value().trim().to_owned();
            if !val.is_empty() {
                patch.title = Some(val);
            }
        }
        if modal.apply_author {
            patch.author = Some(modal.author_input.read(cx).value().trim().to_owned());
        }
        if modal.apply_series {
            patch.series = Some(modal.series_input.read(cx).value().trim().to_owned());
            if modal.is_single {
                patch.series_index =
                    Some(modal.series_index_input.read(cx).value().trim().to_owned());
            }
            patch.series_title_format = Some(modal.series_title_format);
        } else if modal.auto_number_series {
            patch.series_title_format = Some(modal.series_title_format);
        }
        if modal.apply_tags {
            let raw = modal.tags_input.read(cx).value();
            let tags: Vec<String> = raw
                .split([',', ';'])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            patch.tags = Some(tags);
        }
        if modal.apply_publisher {
            patch.publisher = Some(modal.publisher_input.read(cx).value().trim().to_owned());
        }
        if modal.apply_language {
            let raw = modal.language_input.read(cx).value();
            let code = components::canonical_language_code(&raw);
            patch.language = Some(code);
        }
        if modal.is_single && modal.apply_asin {
            patch.asin = Some(modal.asin_input.read(cx).value().trim().to_owned());
        }

        let options = crate::engine::device::DeviceMetadataUpdateOptions {
            targets: modal.targets.clone(),
            patch,
            auto_number_series: !modal.is_single && modal.auto_number_series,
            start_index: modal.start_index.max(1),
            organize_folder_layout: modal.organize_folders.then_some(modal.folder_layout),
        };
        let count = modal.kfx_editable_count;
        self.close_device_metadata_modal();
        self.device_loading = true;
        if self.send(Request::UpdateDeviceBooksMetadata { options }) {
            self.notice = Some(format!(
                "Updating metadata on {count} book{} on your Kindle…",
                if count == 1 { "" } else { "s" }
            ));
        } else {
            self.device_loading = false;
        }
        cx.notify();
    }
}
