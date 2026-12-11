use super::super::*;
use super::EventOutcome;

impl KindleThing {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_device_event(
        &mut self,
        detected: bool,
        connected: bool,
        name: String,
        serial: Option<String>,
        released: bool,
        free_bytes: Option<u64>,
        total_bytes: Option<u64>,
        detected_model: Option<KindleModel>,
        supports_system_thumbnails: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        let mut out = EventOutcome::default();
        let was_online = self.is_device_online();
        let model_changed = self.detected_kindle_model != detected_model;
        let incoming_serial = if detected { serial } else { None };
        let serial_changed = incoming_serial.is_some() && self.device_serial != incoming_serial;
        self.device_detected = detected;
        self.connected = connected;
        self.device_name = name;
        self.device_serial = incoming_serial.clone();
        self.detected_kindle_model = detected_model;
        self.device_supports_system_thumbnails = if connected {
            supports_system_thumbnails
        } else {
            None
        };
        self.device_action = None;
        self.device_free_bytes = free_bytes;
        self.device_total_bytes = total_bytes;
        if !detected {
            self.active_profile_name = None;
        } else if serial_changed && let Some(ref s) = incoming_serial {
            if let Some(profile_name) = self.settings.apply_device_profile(s) {
                self.active_profile_name = Some(profile_name.clone());
                self.sync_kindle_model_select(window, cx);
                self.persist_settings();
                self.invalidate_ready_comics();
                self.notice = Some(format!("Switched to Kindle profile \"{profile_name}\"."));
            } else {
                self.active_profile_name = None;
            }
        } else if self.active_profile_name.is_none()
            && let Some(ref s) = incoming_serial
            && let Some(prof) = self.settings.find_profile_by_serial(s)
        {
            self.active_profile_name = Some(prof.display_name.clone());
        }
        if !connected {
            let had_device_books = !self.device_books.is_empty();
            self.clear_remote_covers(cx);
            self.selected_device_paths.clear();
            self.device_books.clear();
            self.device_loading = false;
            self.pdoc_upgrade_scanning = false;
            self.close_pdoc_upgrade_modal();
            self.invalidate_device_cache();
            if had_device_books {
                self.invalidate_book_caches();
            }
        }
        if released {
            self.device_ejected = detected;
        } else if connected || !detected {
            self.device_ejected = false;
        }
        let is_online = self.is_device_online();
        if is_online && !was_online && self.active.is_none() {
            if self.device_view && !self.device_loading {
                self.refresh_device_manager(cx);
                self.refresh_sdr_backups(cx);
                out.dispatched = self.engine_ready();
            } else if self.reader_notes_view
                && !self.reader_notes.loading
                && !self.reader_notes.loaded_once
            {
                self.refresh_reader_notes(cx);
                out.dispatched = self.engine_ready();
            }
        }
        self.sync_book_window(false, cx);
        if model_changed {
            self.sync_preview_window(cx);
        }
        out
    }

    pub(super) fn on_reader_notes_loaded(
        &mut self,
        clippings: Vec<crate::engine::clippings::BookClippings>,
        vocab: Vec<crate::engine::vocab::VocabEntry>,
        cx: &App,
    ) -> EventOutcome {
        self.reader_notes.loading = false;
        self.reader_notes.loaded_once = true;
        let query = self.reader_notes.search_input.read(cx).value();
        self.reader_notes.set_data(clippings, vocab, &query);
        EventOutcome::default()
    }

    pub(super) fn on_vocab_exported(&mut self, count: usize, dest_dir: PathBuf) -> EventOutcome {
        self.notice = Some(format!(
            "Exported {count} vocabulary {} (Anki TSV, CSV, Markdown, JSON) to {}",
            if count == 1 { "word" } else { "words" },
            dest_dir.display()
        ));
        crate::platform::open_folder(&dest_dir);
        EventOutcome::default()
    }

    pub(super) fn on_sdr_backup_finished(
        &mut self,
        summary: crate::engine::sdr_backup::SdrBackupSummary,
        all_backups: Vec<crate::engine::sdr_backup::SdrBackupSummary>,
    ) -> EventOutcome {
        self.sdr_busy = false;
        self.sdr_backups = all_backups;
        self.notice = Some(format!(
            "Backed up reading state for {} book{} ({} files, {}).",
            summary.book_count,
            if summary.book_count == 1 { "" } else { "s" },
            summary.file_count,
            crate::model::human_bytes(summary.total_bytes)
        ));
        EventOutcome::default()
    }

    pub(super) fn on_sdr_backups_listed(
        &mut self,
        backups: Vec<crate::engine::sdr_backup::SdrBackupSummary>,
    ) -> EventOutcome {
        self.sdr_backups = backups;
        EventOutcome::default()
    }

    pub(super) fn on_device_books_batch(
        &mut self,
        mut books: Vec<crate::engine::device::RemoteBookEntry>,
        free_bytes: Option<u64>,
        total_bytes: Option<u64>,
        reset: bool,
        done: bool,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        if reset {
            self.clear_remote_covers(cx);
            self.selected_device_paths.clear();
            self.device_books.clear();
            self.device_scroll.scroll_to_top();
        }
        let raw_covers: Vec<(u64, Vec<u8>)> = books
            .iter_mut()
            .filter_map(|entry| entry.cover_jpeg.take().map(|bytes| (entry.handle, bytes)))
            .collect();
        if !raw_covers.is_empty() {
            self.decode_remote_covers_for_batch(&raw_covers, cx);
        }
        self.device_books.extend(books);
        self.device_free_bytes = free_bytes;
        self.device_total_bytes = total_bytes;
        self.device_loading = !done;
        if done {
            self.invalidate_device_cache();
        } else {
            self.invalidate_device_list_only();
        }
        EventOutcome::default()
    }

    pub(super) fn on_device_action_done(&mut self, message: String) -> EventOutcome {
        self.device_loading = false;
        self.sdr_busy = false;
        self.notice = Some(message);
        EventOutcome::default()
    }

    pub(super) fn on_device_metadata_updated(
        &mut self,
        report: crate::engine::device::DeviceMetadataUpdateReport,
    ) -> EventOutcome {
        self.device_loading = false;
        let mut msg = if report.updated == 0 {
            "No books were updated on your Kindle.".to_owned()
        } else if report.updated == 1 {
            "Updated metadata on 1 book directly on your Kindle.".to_owned()
        } else {
            format!(
                "Updated metadata on {} books directly on your Kindle.",
                report.updated
            )
        };
        if report.skipped > 0 {
            if let Some(first_err) = report.errors.first() {
                msg.push_str(&format!(" Skipped {} ({first_err}).", report.skipped));
            } else {
                msg.push_str(&format!(" Skipped {}.", report.skipped));
            }
        }
        self.notice = Some(msg);
        EventOutcome::default()
    }

    pub(super) fn on_pdoc_to_ebok_plan_ready(
        &mut self,
        request_id: u64,
        plan: crate::engine::pdoc_upgrade::PdocUpgradePlan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        if request_id != self.pdoc_upgrade_req_gen {
            return EventOutcome::SILENT;
        }
        self.pdoc_upgrade_scanning = false;
        if plan.items.is_empty() {
            self.notice = Some("All DRM-free KFX books here are already EBOK.".into());
        } else {
            self.notice = None;
            self.open_pdoc_upgrade_modal(plan, window, cx);
        }
        EventOutcome::default()
    }

    pub(super) fn on_device_book_cover_swapped(
        &mut self,
        documents_path: String,
        cover_jpeg: Vec<u8>,
        meta: crate::engine::kfx::KfxBookMetadata,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        self.device_loading = false;
        let mut matched_handle = None;
        let mut display_title = meta.title.clone();
        if let Some(entry) = self.device_books.iter_mut().find(|e| {
            e.documents_path.eq_ignore_ascii_case(&documents_path)
                || e.relative_path.eq_ignore_ascii_case(&documents_path)
                || e.filename.eq_ignore_ascii_case(&documents_path)
        }) {
            matched_handle = Some(entry.handle);
            if display_title.trim().is_empty() {
                display_title = entry.title.clone();
            }
            if !meta.asin.trim().is_empty() && entry.asin.is_none() {
                entry.asin = Some(meta.asin);
            }
        }
        if let Some(handle) = matched_handle {
            if let Some(prev) = self.remote_cover_images.remove(&handle) {
                cx.drop_image(prev, None);
            }
            self.decode_remote_covers_for_batch(&[(handle, cover_jpeg)], cx);
        }
        self.notice = Some(if display_title.trim().is_empty() {
            "Updated cover & lockscreen thumbnail on your Kindle.".into()
        } else {
            format!(
                "Updated cover & lockscreen thumbnail for \"{}\" on your Kindle.",
                display_title.trim()
            )
        });
        EventOutcome::default()
    }

    pub(super) fn on_device_books_pulled(
        &mut self,
        books: Vec<crate::engine::device::PulledDeviceBook>,
        errors: Vec<String>,
        cx: &mut Context<Self>,
    ) -> EventOutcome {
        self.device_loading = false;
        let pulled_count = books.len();
        for pulled in books {
            self.import_pulled_device_book(pulled, cx);
        }
        if pulled_count > 0 {
            self.device_view = false;
            self.completed_view = false;
            self.settings_view = false;
            self.calibre_view = false;
            self.reader_notes_view = false;
            self.online_search_view = false;
            let mut msg = format!(
                "Pulled {pulled_count} book{} from your Kindle for reprocessing. Copying back will replace the original in-place.",
                if pulled_count == 1 { "" } else { "s" }
            );
            if let Some(first_err) = errors.first() {
                msg.push_str(&format!(" ({})", first_err));
            }
            self.notice = Some(msg);
        } else if let Some(first_err) = errors.first() {
            self.notice = Some(first_err.clone());
        } else {
            self.notice = Some("No eligible books were pulled from your Kindle.".into());
        }
        EventOutcome::default()
    }

    pub(super) fn on_clippings_exported(
        &mut self,
        count: usize,
        book_count: usize,
        dest_dir: PathBuf,
    ) -> EventOutcome {
        self.notice = Some(format!(
            "Exported {count} highlights across {book_count} book{} to {}",
            if book_count == 1 { "" } else { "s" },
            dest_dir.display()
        ));
        crate::platform::open_folder(&dest_dir);
        EventOutcome::default()
    }
}
