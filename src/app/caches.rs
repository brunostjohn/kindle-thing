use super::*;

impl KindleThing {
    pub(super) fn clear_remote_covers(&mut self, cx: &mut Context<Self>) {
        self.remote_cover_gen = self.remote_cover_gen.wrapping_add(1);
        for (_, img) in self.remote_cover_images.drain() {
            cx.drop_image(img, None);
        }
    }

    pub(super) fn decode_remote_covers_for_batch(
        &mut self,
        entries: &[(u64, Vec<u8>)],
        cx: &mut Context<Self>,
    ) {
        if entries.is_empty() || self.remote_cover_images.len() >= MAX_REMOTE_COVER_CACHE {
            return;
        }
        let remaining = MAX_REMOTE_COVER_CACHE.saturating_sub(self.remote_cover_images.len());
        let batch: Vec<(u64, Vec<u8>)> = entries
            .iter()
            .filter(|(handle, bytes)| {
                !bytes.is_empty() && !self.remote_cover_images.contains_key(handle)
            })
            .take(remaining)
            .cloned()
            .collect();
        if batch.is_empty() {
            return;
        }
        let generation = self.remote_cover_gen;
        cx.spawn(async move |this, cx| {
            let decoded: Vec<(u64, Arc<RenderImage>)> = cx
                .background_executor()
                .spawn(async move {
                    batch
                        .into_iter()
                        .filter_map(|(handle, bytes)| {
                            components::decode_downscaled_render_image_bytes(&bytes, 84, 116)
                                .map(|img| (handle, img))
                        })
                        .collect()
                })
                .await;
            if decoded.is_empty() {
                return;
            }
            let _ = this.update(cx, |app, cx| {
                if app.remote_cover_gen != generation {
                    for (_, img) in decoded {
                        cx.drop_image(img, None);
                    }
                    return;
                }
                let mut inserted = false;
                for (handle, img) in decoded {
                    if app.remote_cover_images.len() >= MAX_REMOTE_COVER_CACHE
                        && !app.remote_cover_images.contains_key(&handle)
                    {
                        cx.drop_image(img, None);
                        continue;
                    }
                    if let Some(prev) = app.remote_cover_images.insert(handle, img) {
                        cx.drop_image(prev, None);
                    }
                    inserted = true;
                }
                if inserted {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn match_book_on_kindle(&self, book: &Book) -> Option<&DeviceBookMatch> {
        self.device_index.find_match_with_series(
            &book.title,
            &book.author,
            &book.asin,
            &book.series,
            &book.series_index,
        )
    }

    pub(super) fn match_calibre_entry_on_kindle(
        &self,
        entry: &CalibreBookEntry,
    ) -> Option<&DeviceBookMatch> {
        if self.device_index.is_empty() {
            return None;
        }
        let author = entry.author_display();
        let asin = entry.asin.as_deref().unwrap_or("");
        let series = entry.series.as_deref().unwrap_or("");
        let series_index = entry.series_index.as_deref().unwrap_or("");
        self.device_index
            .find_match_with_series(&entry.title, &author, asin, series, series_index)
    }

    pub(super) fn match_online_book_on_kindle(&self, book: &ZlibBook) -> Option<&DeviceBookMatch> {
        self.device_index.find_match_with_series(
            &book.title,
            &book.author,
            "",
            &book.series,
            &book.volume,
        )
    }

    pub(super) fn is_online_book_in_queue(&self, book: &ZlibBook) -> bool {
        self.local_library_index
            .has_match(&book.title, &book.author, "", &book.isbn)
    }

    pub(super) fn match_comic_volume_on_kindle(
        &self,
        series_title: &str,
        vol_title: &str,
        vol_num: &str,
    ) -> Option<&DeviceBookMatch> {
        self.device_index
            .find_match_with_series(vol_title, "", "", series_title, vol_num)
            .or_else(|| {
                if !series_title.trim().is_empty() && !vol_num.trim().is_empty() {
                    self.device_index.find_match(
                        &format!("{} Vol. {}", series_title.trim(), vol_num.trim()),
                        "",
                        "",
                    )
                } else {
                    None
                }
            })
    }

    pub(super) fn is_comic_volume_in_queue(
        &self,
        series_title: &str,
        vol_title: &str,
        vol_num: &str,
    ) -> bool {
        self.local_library_index.has_match(vol_title, "", "", "")
            || (!series_title.trim().is_empty()
                && !vol_num.trim().is_empty()
                && self.local_library_index.has_match(
                    &format!("{} Vol. {}", series_title.trim(), vol_num.trim()),
                    "",
                    "",
                    "",
                ))
    }

    pub(super) fn invalidate_book_caches(&mut self) {
        self.queue_cache.invalidate();
        self.completed_cache.invalidate();
        self.calibre_cache.invalidate();
        self.queued_sources.clear();
        self.queued_sources.reserve(self.books.len());
        let mut completed = 0usize;
        let mut eligible = false;
        let mut needs_conv = false;
        let mut mergeable_comics = 0usize;
        let mut mergeable_docs = 0usize;
        for book in &mut self.books {
            if book.cached_source_ext.is_none() {
                book.cached_source_ext = Some(resolved_source_extension(&book.source));
            }
            self.queued_sources.insert(book.source.clone());
            if book.status == Status::Complete {
                completed += 1;
                continue;
            }
            if !book.kind.is_empty() {
                if matches!(book.status, Status::Queued | Status::Ready | Status::Failed) {
                    eligible = true;
                }
                if matches!(book.status, Status::Queued | Status::Failed) {
                    needs_conv = true;
                }
                if book.kind == "comic" {
                    mergeable_comics += 1;
                } else if book.kind == "book"
                    && crate::engine::doc_formats::detect_doc_format(&book.source).is_some()
                {
                    mergeable_docs += 1;
                }
            }
        }
        self.completed_count = completed;
        self.queued_count = self.books.len() - completed;
        self.eligible_for_batch = eligible;
        self.needs_conversion = needs_conv;
        self.mergeable_comics = mergeable_comics;
        self.mergeable_docs = mergeable_docs;
        self.local_library_index = LocalLibraryIndex::from_books(&self.books);
        self.rebuild_book_match_caches();
    }

    pub(super) fn rebuild_book_match_caches(&mut self) {
        self.book_on_kindle.clear();
        self.book_is_duplicate.clear();
        self.book_on_kindle.reserve(self.books.len());
        self.book_is_duplicate.reserve(self.books.len());
        let has_device = !self.device_index.is_empty();
        for book in &self.books {
            if book.status == Status::Complete {
                self.book_on_kindle.push(None);
                self.book_is_duplicate.push(false);
            } else {
                let km = if has_device {
                    self.match_book_on_kindle(book).cloned()
                } else {
                    None
                };
                self.book_on_kindle.push(km);
                self.book_is_duplicate
                    .push(self.local_library_index.is_duplicate_in_queue(book));
            }
        }
    }

    fn compute_device_stats(&self) -> DeviceBooksStats {
        let mut stats = DeviceBooksStats::default();
        for entry in &self.device_books {
            if is_device_book_reprocessable(entry) {
                stats.reprocessable_total += 1;
            }
            if entry.is_finished {
                stats.finished_total += 1;
                stats.finished_bytes = stats.finished_bytes.saturating_add(entry.size);
            }
            if entry.format.eq_ignore_ascii_case("KFX") && !entry.is_drm_protected {
                stats.kfx_editable_total += 1;
            }
            if crate::engine::pdoc_upgrade::is_pdoc_kfx_entry(entry) {
                stats.pdoc_total += 1;
            }
        }
        stats
    }

    /// Lightweight invalidation during streaming `DeviceBooksBatch` updates:
    /// refreshes the visible device list and summary stats without rebuilding
    /// `RemoteDeviceIndex` or matching every queue/Calibre book until the final batch.
    pub(super) fn invalidate_device_list_only(&mut self) {
        self.device_cache.invalidate();
        self.device_stats = self.compute_device_stats();
    }

    pub(super) fn invalidate_device_cache(&mut self) {
        self.device_cache.invalidate();
        self.calibre_cache.invalidate();
        self.calibre_on_kindle_dirty = true;
        self.device_stats = self.compute_device_stats();
        self.device_index = RemoteDeviceIndex::from_books(&self.device_books);
        self.rebuild_book_match_caches();
    }

    pub(super) fn invalidate_calibre_cache(&mut self) {
        self.calibre_cache.invalidate();
        self.calibre_on_kindle_dirty = true;
    }

    pub(super) fn invalidate_presets_cache(&mut self) {
        self.presets_cache.invalidate();
        self.queue_cache.invalidate();
        self.completed_cache.invalidate();
    }

    pub(super) fn ensure_queue_cache(&mut self, cx: &App) {
        if !self.queue_cache.dirty {
            return;
        }
        let query = self.queue_search_input.read(cx).value();
        let tokens = search_tokens(&query);
        let mut indices = Vec::new();
        let mut kinds = Vec::new();
        for (ix, book) in self.books.iter().enumerate() {
            if book.status == Status::Complete {
                continue;
            }
            let preset_name = book
                .typography_preset_id
                .as_deref()
                .and_then(|pid| self.settings.preset_by_id(pid))
                .map(|p| p.name.as_str());
            if !book_matches_tokens(book, preset_name, &tokens) {
                continue;
            }
            let kind = u8::from(book.status.active() && book.status != Status::Inspecting);
            indices.push(ix);
            kinds.push(kind);
        }
        self.queue_cache.indices = Rc::new(indices);
        if *self.queue_cache.item_kinds != kinds {
            self.queue_cache.item_kinds = Rc::new(kinds);
        }
        self.queue_cache.dirty = false;
    }

    pub(super) fn ensure_completed_cache(&mut self, cx: &App) {
        if !self.completed_cache.dirty {
            return;
        }
        let query = self.completed_search_input.read(cx).value();
        let tokens = search_tokens(&query);
        let mut indices = Vec::new();
        for (ix, book) in self.books.iter().enumerate() {
            if book.status != Status::Complete {
                continue;
            }
            let preset_name = book
                .typography_preset_id
                .as_deref()
                .and_then(|pid| self.settings.preset_by_id(pid))
                .map(|p| p.name.as_str());
            if !book_matches_tokens(book, preset_name, &tokens) {
                continue;
            }
            indices.push(ix);
        }
        let kinds = vec![0u8; indices.len()];
        self.completed_cache.indices = Rc::new(indices);
        if *self.completed_cache.item_kinds != kinds {
            self.completed_cache.item_kinds = Rc::new(kinds);
        }
        self.completed_cache.dirty = false;
    }

    pub(super) fn ensure_device_cache(&mut self, cx: &App) {
        if !self.device_cache.dirty {
            return;
        }
        let query = self.device_search_input.read(cx).value();
        let tokens = search_tokens(&query);
        let mut indices = Vec::new();
        for (ix, entry) in self.device_books.iter().enumerate() {
            match self.device_progress_filter {
                DeviceProgressFilter::All => {}
                DeviceProgressFilter::Reading => {
                    let is_reading = !entry.is_finished
                        && (entry.has_opened || entry.reading_progress_pct.is_some_and(|p| p > 0));
                    if !is_reading {
                        continue;
                    }
                }
                DeviceProgressFilter::Finished => {
                    if !entry.is_finished {
                        continue;
                    }
                }
            }
            if !tokens.is_empty()
                && !tokens.iter().all(|tok| {
                    let t = tok.as_str();
                    kt_core::text::contains_ci(&entry.filename, t)
                        || kt_core::text::contains_ci(&entry.title, t)
                        || kt_core::text::contains_ci(&entry.author, t)
                        || kt_core::text::contains_ci(&entry.series, t)
                        || kt_core::text::contains_ci(&entry.publisher, t)
                        || kt_core::text::contains_ci(&entry.relative_path, t)
                        || kt_core::text::contains_ci(&entry.documents_path, t)
                        || kt_core::text::contains_ci(&entry.format, t)
                        || entry
                            .tags
                            .iter()
                            .any(|tag| kt_core::text::contains_ci(tag, t))
                })
            {
                continue;
            }
            indices.push(ix);
        }
        let kinds = vec![0u8; indices.len()];
        self.device_cache.indices = Rc::new(indices);
        if *self.device_cache.item_kinds != kinds {
            self.device_cache.item_kinds = Rc::new(kinds);
        }
        self.device_cache.dirty = false;
    }

    pub(super) fn ensure_calibre_cache(&mut self, cx: &App) {
        if !self.calibre_cache.dirty {
            return;
        }
        let query = self.calibre_search_input.read(cx).value();
        let indices =
            crate::engine::calibre::search_calibre_book_indices(&self.calibre_books, &query);
        let unqueued = indices
            .iter()
            .filter(|&&ix| !self.is_calibre_entry_in_queue(&self.calibre_books[ix]))
            .count();
        if self.calibre_on_kindle_dirty {
            self.calibre_on_kindle.clear();
            if !self.device_index.is_empty() && !self.calibre_books.is_empty() {
                self.calibre_on_kindle.reserve(self.calibre_books.len());
                for entry in &self.calibre_books {
                    self.calibre_on_kindle
                        .push(self.match_calibre_entry_on_kindle(entry).cloned());
                }
            }
            self.calibre_on_kindle_dirty = false;
        }
        let kinds = vec![0u8; indices.len()];
        self.calibre_unqueued_count = unqueued;
        self.calibre_cache.indices = Rc::new(indices);
        if *self.calibre_cache.item_kinds != kinds {
            self.calibre_cache.item_kinds = Rc::new(kinds);
        }
        self.calibre_cache.dirty = false;
    }

    pub(super) fn ensure_presets_cache(&mut self, cx: &App) {
        if !self.presets_cache.dirty {
            return;
        }
        let query = self.preset_search_input.read(cx).value();
        let tokens = search_tokens(&query);
        let mut indices = Vec::new();
        for (ix, preset) in self.settings.typography_presets.iter().enumerate() {
            if !preset_matches_tokens(preset, &tokens) {
                continue;
            }
            indices.push(ix);
        }
        let kinds = vec![0u8; indices.len()];
        self.presets_cache.indices = Rc::new(indices);
        if *self.presets_cache.item_kinds != kinds {
            self.presets_cache.item_kinds = Rc::new(kinds);
        }
        self.presets_cache.dirty = false;
    }
}
