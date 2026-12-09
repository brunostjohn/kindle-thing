use super::*;

impl KindleThing {
    pub(super) fn open_or_pick_calibre(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.calibre_root.is_some() && !self.calibre_books.is_empty() {
            self.calibre_view = true;
            self.device_view = false;
            self.settings_view = false;
            self.reader_notes_view = false;
            self.online_search_view = false;
            cx.notify();
            return;
        }
        #[cfg(feature = "fake-ui")]
        {
            self.scan_calibre_library(self.root.join("Calibre Library"), window, cx);
        }
        #[cfg(not(feature = "fake-ui"))]
        {
            if let Some(saved) = self.settings.calibre_library_path.clone()
                && crate::engine::calibre::is_calibre_library_root(&saved)
            {
                self.scan_calibre_library(saved, window, cx);
                return;
            }
            if let Some(home) = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
            {
                let default_lib = home.join("Calibre Library");
                if crate::engine::calibre::is_calibre_library_root(&default_lib) {
                    self.scan_calibre_library(default_lib, window, cx);
                    return;
                }
            }
            self.pick_calibre_library(window, cx);
        }
    }

    pub(super) fn pick_calibre_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            let rx = crate::platform::prompt_for_filtered_folders(
                "Open",
                false,
                crate::platform::FolderFilterKind::CalibreLibrary,
            );
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Some(paths)) = rx.recv().await
                    && let Some(root) = paths.into_iter().next()
                {
                    let _ = this.update_in(cx, |view, window, cx| {
                        view.scan_calibre_library(root, window, cx);
                    });
                }
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let picker = cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some("Open".into()),
            });
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Ok(Some(paths))) = picker.await
                    && let Some(root) = paths.into_iter().next()
                {
                    let _ = this.update_in(cx, |view, window, cx| {
                        view.scan_calibre_library(root, window, cx);
                    });
                }
            })
            .detach();
        }
    }

    pub(super) fn scan_calibre_library(
        &mut self,
        root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() {
            if self.engine_state == EngineState::Starting {
                self.pending_calibre_scan = Some(root);
            }
            return;
        }
        self.pending_calibre_scan = None;
        self.calibre_scan_gen = self.calibre_scan_gen.wrapping_add(1);
        let scan_id = self.calibre_scan_gen;
        self.calibre_view = true;
        self.device_view = false;
        self.settings_view = false;
        self.reader_notes_view = false;
        self.online_search_view = false;
        self.calibre_loading = true;
        self.calibre_books.clear();
        self.selected_calibre_dirs.clear();
        self.selection_anchor = None;
        self.focused_row_index = None;
        self.calibre_total_candidates = 0;
        self.calibre_root = Some(root.clone());
        self.calibre_scroll.scroll_to_top();
        self.invalidate_calibre_cache();
        self.calibre_search_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        if !self.send(Request::ScanCalibreLibrary { scan_id, root }) {
            self.calibre_loading = false;
        }
        cx.notify();
    }

    pub(super) fn is_calibre_entry_in_queue(&self, entry: &CalibreBookEntry) -> bool {
        self.queued_sources.contains(&entry.book_dir)
            || self.queued_sources.contains(&entry.primary_file)
    }

    pub(super) fn import_filtered_calibre_entries(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_calibre_cache(cx);
        let entries: Vec<CalibreBookEntry> = self
            .calibre_cache
            .indices
            .iter()
            .filter_map(|&ix| self.calibre_books.get(ix))
            .filter(|entry| !self.is_calibre_entry_in_queue(entry))
            .cloned()
            .collect();
        self.import_calibre_entries(entries, false, window, cx);
    }

    pub(super) fn import_calibre_entries(
        &mut self,
        entries: Vec<CalibreBookEntry>,
        stay_in_calibre: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if entries.is_empty() {
            return;
        }
        let mut real_paths: Vec<PathBuf> = Vec::new();
        let mut synthetic_count = 0usize;
        for entry in entries {
            if self.is_calibre_entry_in_queue(&entry) {
                continue;
            }
            if crate::engine::calibre::is_calibre_book_folder(&entry.book_dir) {
                real_paths.push(entry.book_dir);
            } else {
                // Synthetic Calibre entry (e.g. Fake UI mode demo library)
                let author_disp = entry.author_display();
                let src = entry.primary_file;
                let mut book = Book::new(src);
                book.kind =
                    if matches!(entry.primary_format.as_str(), "cbz" | "cbr" | "cb7" | "cbt") {
                        "comic".into()
                    } else {
                        "book".into()
                    };
                book.title = entry.title;
                book.author = author_disp;
                book.sort_title = entry
                    .sort_title
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| crate::engine::metadata::compute_sort_title(&book.title));
                book.author_sort = crate::engine::metadata::compute_author_sort(&book.author);
                book.series = entry.series.unwrap_or_default();
                book.series_index = entry.series_index.unwrap_or_default();
                book.isbn = entry.isbn.unwrap_or_default();
                book.asin = entry.asin.unwrap_or_default();
                book.direction = if book.kind == "comic" { "rtl" } else { "ltr" }.into();
                book.pages = if book.kind == "comic" { 240 } else { 0 };
                book.source_bytes = std::fs::metadata(&book.source)
                    .map(|m| m.len())
                    .unwrap_or(2_400_000);
                book.cover = entry.cover_path.clone();
                book.custom_cover = entry.cover_path;
                book.status = Status::Queued;
                book.message = "Imported from Calibre".into();
                self.books.push(book);
                synthetic_count += 1;
            }
        }
        if !real_paths.is_empty() {
            let count = real_paths.len();
            self.import_paths(real_paths, window, cx);
            if stay_in_calibre {
                self.calibre_view = true;
            }
            self.notice = Some(format!(
                "Added {count} book{} from Calibre to your queue.",
                if count == 1 { "" } else { "s" }
            ));
            cx.notify();
        } else if synthetic_count > 0 {
            self.invalidate_book_caches();
            self.persist();
            if !stay_in_calibre {
                self.calibre_view = false;
                self.completed_view = false;
            }
            self.notice = Some(format!(
                "Added {synthetic_count} book{} from Calibre to your queue.",
                if synthetic_count == 1 { "" } else { "s" }
            ));
            cx.notify();
        }
    }

    pub(super) fn add_calibre_book_by_dir(
        &mut self,
        book_dir: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self
            .calibre_books
            .iter()
            .find(|e| e.book_dir.to_string_lossy() == book_dir)
            .cloned()
        {
            self.import_calibre_entries(vec![entry], true, window, cx);
        }
    }

    pub(super) fn reveal_calibre_book_by_dir(&self, book_dir: &str) {
        if let Some(entry) = self
            .calibre_books
            .iter()
            .find(|e| e.book_dir.to_string_lossy() == book_dir)
        {
            if entry.book_dir.exists() {
                crate::platform::reveal_path(&entry.book_dir);
            } else {
                crate::platform::reveal_path(&entry.primary_file);
            }
        }
    }
}
