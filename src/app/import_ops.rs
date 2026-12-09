use super::*;

impl KindleThing {
    pub(super) fn enqueue_inspect(&mut self, id: String, source: PathBuf) {
        self.pending_inspects.push_back((id, source));
        self.pump_inspects();
    }

    pub(super) fn pump_inspects(&mut self) {
        while self.in_flight_inspects.len() < MAX_IN_FLIGHT_INSPECTS {
            let Some((id, source)) = self.pending_inspects.pop_front() else {
                break;
            };
            if !self.books.iter().any(|b| b.id == id) {
                continue;
            }
            if self.send(Request::Inspect {
                id: id.clone(),
                source,
            }) {
                self.in_flight_inspects.insert(id);
            } else {
                if let Some(book) = self.books.iter_mut().find(|b| b.id == id) {
                    book.status = Status::Failed;
                    book.message = "The conversion engine is unavailable.".into();
                }
                self.invalidate_book_caches();
            }
        }
    }

    pub(super) fn finish_inspect(&mut self, id: &str) {
        if self.in_flight_inspects.remove(id) {
            self.pump_inspects();
        }
    }

    pub(super) fn import_paths(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut last_target: Option<(String, bool)> = None;
        let mut added_any = false;
        let mut calibre_lib_to_open: Option<PathBuf> = None;

        // Expand folders that contain book files (or comic/Calibre subfolders) when they are not
        // themselves a Calibre library root, Calibre book folder, or comic image folder.
        let mut expanded_paths: Vec<PathBuf> = Vec::with_capacity(paths.len());
        for raw_source in paths {
            let source = match raw_source.canonicalize() {
                Ok(source) => crate::platform::clean_path(source),
                Err(error) => {
                    self.notice = Some(format!("Couldn't read {}: {error}", raw_source.display()));
                    continue;
                }
            };
            if source.is_dir() {
                if !crate::engine::calibre::is_calibre_book_folder(&source)
                    && crate::engine::calibre::is_calibre_library_root(&source)
                {
                    calibre_lib_to_open = Some(source);
                    continue;
                }
                if !crate::engine::calibre::is_calibre_book_folder(&source)
                    && crate::engine::images::image_paths(&source).is_err()
                {
                    let mut children: Vec<PathBuf> = std::fs::read_dir(&source)
                        .ok()
                        .into_iter()
                        .flatten()
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            if p.is_file() {
                                crate::platform::path_matches_allowed_suffixes(
                                    p,
                                    crate::platform::SUPPORTED_BOOK_SUFFIXES,
                                )
                            } else if p.is_dir() {
                                crate::engine::calibre::is_calibre_book_folder(p)
                                    || crate::engine::images::image_paths(p).is_ok()
                            } else {
                                false
                            }
                        })
                        .collect();
                    children.sort_by(|a, b| {
                        a.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_lowercase()
                            .cmp(
                                &b.file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .to_lowercase(),
                            )
                    });
                    if !children.is_empty() {
                        for child in children {
                            if let Ok(canon) = child.canonicalize() {
                                expanded_paths.push(crate::platform::clean_path(canon));
                            }
                        }
                        continue;
                    }
                }
            }
            expanded_paths.push(source);
        }

        for source in expanded_paths {
            if self.queued_sources.contains(&source)
                && let Some(existing) = self.books.iter().find(|book| book.source == source)
            {
                last_target = Some((existing.id.clone(), existing.status == Status::Complete));
                continue;
            }
            let book = Book::new(source.clone());
            let identity = book.id.clone();
            self.queued_sources.insert(source.clone());
            self.books.push(book);
            self.enqueue_inspect(identity.clone(), source);
            added_any = true;
            last_target = Some((identity, false));
        }
        if let Some((_identity, is_complete)) = last_target {
            self.settings_view = false;
            self.device_view = false;
            self.calibre_view = false;
            self.reader_notes_view = false;
            self.online_search_view = false;
            self.completed_view = !added_any && is_complete;
        } else if let Some(lib_root) = calibre_lib_to_open {
            self.scan_calibre_library(lib_root, window, cx);
            return;
        }
        if added_any {
            self.invalidate_book_caches();
            self.persist();
        }
        cx.notify();
    }

    pub(super) fn import_pulled_device_book(
        &mut self,
        pulled: crate::engine::device::PulledDeviceBook,
        cx: &mut Context<Self>,
    ) {
        let source = crate::platform::clean_path(pulled.local_path);
        if self.queued_sources.contains(&source) {
            return;
        }
        let prefill = DownloadedBookPrefill {
            title: pulled.meta.title,
            author: pulled.meta.author,
            series: pulled.meta.series,
            series_index: pulled.meta.series_index,
            isbn: String::new(),
            asin: pulled.meta.asin.unwrap_or_default(),
            description: pulled.meta.description,
            publisher: pulled.meta.publisher,
            pub_date: pulled.meta.pub_date,
            language: pulled.meta.language,
            tags: pulled.meta.tags,
            cover_path: None,
            direction: (!pulled.meta.direction.trim().is_empty())
                .then(|| pulled.meta.direction.clone()),
        };
        self.pending_download_prefills
            .insert(source.clone(), prefill);
        let mut book = Book::new(source.clone());
        book.device_origin_path = Some(pulled.origin_documents_path);
        if !pulled.meta.direction.trim().is_empty() {
            book.direction = pulled.meta.direction;
        }
        let identity = book.id.clone();
        self.queued_sources.insert(source.clone());
        self.books.push(book);
        self.enqueue_inspect(identity, source);
        self.invalidate_book_caches();
        self.persist();
        cx.notify();
    }

    pub(super) fn import_downloaded_book(
        &mut self,
        path: PathBuf,
        prefill: Option<DownloadedBookPrefill>,
        cx: &mut Context<Self>,
    ) {
        // `OnlineManager` already canonicalizes downloaded paths off-thread before emitting
        // `OnlineDownloadCompleted`, avoiding any blocking filesystem syscall on the GPUI thread.
        let source = crate::platform::clean_path(path);
        if self.queued_sources.contains(&source) {
            return;
        }
        if let Some(prefill) = prefill {
            self.pending_download_prefills
                .insert(source.clone(), prefill);
        }
        let book = Book::new(source.clone());
        let identity = book.id.clone();
        self.queued_sources.insert(source.clone());
        self.books.push(book);
        self.enqueue_inspect(identity, source);
        self.invalidate_book_caches();
        self.persist();
        cx.notify();
    }

    pub(super) fn pick_files_or_folders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            let rx = crate::platform::prompt_for_books_or_folders(
                "Add",
                true,
                crate::platform::SUPPORTED_BOOK_SUFFIXES,
            );
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Some(paths)) = rx.recv().await
                    && !paths.is_empty()
                {
                    let _ =
                        this.update_in(cx, |view, window, cx| view.import_paths(paths, window, cx));
                }
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let picker = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: true,
                multiple: true,
                prompt: Some("Add".into()),
            });
            cx.spawn_in(window, async move |this, cx| match picker.await {
                Ok(Ok(Some(paths))) => {
                    let _ =
                        this.update_in(cx, |view, window, cx| view.import_paths(paths, window, cx));
                }
                Ok(Err(error)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.notice = Some(error.to_string());
                        cx.notify();
                    });
                }
                _ => {}
            })
            .detach();
        }
    }

    #[allow(dead_code)]
    pub(super) fn pick(&mut self, folders: bool, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            let rx = if folders {
                crate::platform::prompt_for_filtered_folders(
                    "Add",
                    true,
                    crate::platform::FolderFilterKind::ComicFolder,
                )
            } else {
                crate::platform::prompt_for_filtered_files(
                    "Add",
                    true,
                    crate::platform::SUPPORTED_BOOK_SUFFIXES,
                )
            };
            cx.spawn_in(window, async move |this, cx| {
                if let Ok(Some(paths)) = rx.recv().await
                    && !paths.is_empty()
                {
                    let _ =
                        this.update_in(cx, |view, window, cx| view.import_paths(paths, window, cx));
                }
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let picker = cx.prompt_for_paths(PathPromptOptions {
                files: !folders,
                directories: folders,
                multiple: true,
                prompt: Some("Add".into()),
            });
            cx.spawn_in(window, async move |this, cx| match picker.await {
                Ok(Ok(Some(paths))) => {
                    let _ =
                        this.update_in(cx, |view, window, cx| view.import_paths(paths, window, cx));
                }
                Ok(Err(error)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.notice = Some(error.to_string());
                        cx.notify();
                    });
                }
                _ => {}
            })
            .detach();
        }
    }

    pub(super) fn toggle_url_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.url_bar_open = !self.url_bar_open;
        if self.url_bar_open {
            self.url_input
                .update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn submit_web_article_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.url_input.read(cx).value().trim().to_owned();
        if url.is_empty() || self.url_importing || !self.engine_ready() {
            return;
        }
        self.url_importing = true;
        self.notice = Some(format!("Fetching article from {url}…"));
        if self.send(Request::ImportWebArticle { url }) {
            self.url_input
                .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        } else {
            self.url_importing = false;
        }
        cx.notify();
    }

    pub(super) fn dispatch_merge_books(
        &mut self,
        matching_indices: &[usize],
        is_comic: bool,
        cx: &mut Context<Self>,
    ) {
        if matching_indices.len() < 2 {
            return;
        }
        let first = &self.books[matching_indices[0]];
        let title = if !first.series.trim().is_empty() {
            format!("{} — Collected Volume", first.series.trim())
        } else {
            format!(
                "{} — Anthology ({} parts)",
                first.title.trim(),
                matching_indices.len()
            )
        };
        let author = first.author.clone();
        let series = first.series.clone();
        let volume = first.series_index.clone();
        let direction = first.direction.clone();
        let paths: Vec<PathBuf> = matching_indices
            .iter()
            .map(|&ix| self.books[ix].source.clone())
            .collect();
        self.notice = Some(format!(
            "Merging {} {} into one volume…",
            paths.len(),
            if is_comic { "comics" } else { "documents" }
        ));
        self.send(Request::MergeBooks {
            paths,
            title,
            author,
            series,
            volume,
            direction,
            is_comic,
        });
        cx.notify();
    }

    pub(super) fn merge_queued_books(&mut self, is_comic: bool, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.active.is_some() {
            return;
        }
        let matching: Vec<usize> = self
            .books
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                b.status != Status::Complete
                    && !b.kind.is_empty()
                    && (if is_comic {
                        b.kind == "comic"
                    } else {
                        b.kind == "book"
                            && crate::engine::doc_formats::detect_doc_format(&b.source).is_some()
                    })
            })
            .map(|(ix, _)| ix)
            .collect();
        self.dispatch_merge_books(&matching, is_comic, cx);
    }
}
