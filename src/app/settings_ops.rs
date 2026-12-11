use super::*;

impl KindleThing {
    pub(super) fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.refresh_agent_cli_status();
        self.settings_view = true;
        cx.notify();
    }

    pub(super) fn toggle_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings_view {
            self.close_settings(cx);
        } else {
            self.open_settings(cx);
        }
    }

    pub(super) fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_view = false;
        cx.notify();
    }

    pub(super) fn toggle_pdf_reflow(&mut self, cx: &mut Context<Self>) {
        self.settings.pdf_reflow = !self.settings.pdf_reflow;
        self.persist_settings();
        let auto_detect_comics = self.settings.auto_detect_pdf_comics;
        let mut changed = false;
        for book in &mut self.books {
            if book.status == Status::Ready
                && self.active.as_deref() != Some(book.id.as_str())
                && book.overrides.pdf_mode.is_none()
                && book.overrides.pdf_reflow.is_none()
                && !(book.pdf_detected_comic && auto_detect_comics)
                && book_is_pdf(book)
            {
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
        }
        self.sync_book_window(false, cx);
        cx.notify();
    }

    pub(crate) fn toggle_auto_detect_pdf_comics(&mut self, cx: &mut Context<Self>) {
        self.settings.auto_detect_pdf_comics = !self.settings.auto_detect_pdf_comics;
        self.persist_settings();
        let auto_detect = self.settings.auto_detect_pdf_comics;
        let mut changed = false;
        for book in &mut self.books {
            if book.editable()
                && self.active.as_deref() != Some(book.id.as_str())
                && self.splitting_id.as_deref() != Some(book.id.as_str())
                && book_is_pdf(book)
                && book.pdf_detected_comic
                && book.overrides.pdf_mode.is_none()
                && book.overrides.pdf_reflow.is_none()
            {
                book.kind = if auto_detect {
                    "comic".into()
                } else {
                    "book".into()
                };
                if !auto_detect {
                    book.direction = "ltr".into();
                }
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
        } else {
            self.sync_book_window(false, cx);
        }
        cx.notify();
    }

    pub(super) fn toggle_auto_generate_covers(&mut self, cx: &mut Context<Self>) {
        self.settings.auto_generate_covers = !self.settings.auto_generate_covers;
        self.persist_settings();
        let mut changed = false;
        for book in &mut self.books {
            if book.status == Status::Ready
                && self.active.as_deref() != Some(book.id.as_str())
                && book.kind != "comic"
                && book.custom_cover.is_none()
                && book.cover.is_none()
            {
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
        }
        self.sync_book_window(false, cx);
        cx.notify();
    }

    pub(super) fn invalidate_ready_comics(&mut self) {
        let mut changed = false;
        for book in &mut self.books {
            if book.kind == "comic"
                && self.active.as_deref() != Some(book.id.as_str())
                && book.status == Status::Ready
            {
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
        }
    }

    pub(super) fn set_kindle_model(&mut self, model: KindleModel, cx: &mut Context<Self>) {
        if self.settings.kindle_model != model {
            self.settings.kindle_model = model;
            self.persist_settings();
            let mut changed = false;
            for book in &mut self.books {
                if book.status == Status::Ready
                    && self.active.as_deref() != Some(book.id.as_str())
                    && book.overrides.kindle_model.is_none()
                    && (book.kind == "comic" || book_is_pdf(book))
                {
                    book.invalidate_output_on_edit();
                    changed = true;
                }
            }
            if changed {
                self.invalidate_book_caches();
                self.persist();
            }
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(super) fn set_series_title_format(
        &mut self,
        format: SeriesTitleFormat,
        cx: &mut Context<Self>,
    ) {
        if self.settings.series_title_format != format {
            self.settings.series_title_format = format;
            self.persist_settings();
            let mut changed = false;
            for book in &mut self.books {
                if book.status == Status::Ready
                    && self.active.as_deref() != Some(book.id.as_str())
                    && !book.series.trim().is_empty()
                {
                    book.invalidate_output_on_edit();
                    changed = true;
                }
            }
            if changed {
                self.invalidate_book_caches();
                self.persist();
            }
            self.sync_book_window(false, cx);
            cx.notify();
        }
    }

    pub(super) fn set_device_folder_layout(
        &mut self,
        layout: DeviceFolderLayout,
        cx: &mut Context<Self>,
    ) {
        if self.settings.device_folder_layout != layout {
            self.settings.device_folder_layout = layout;
            self.persist_settings();
            cx.notify();
        }
    }

    pub(super) fn set_comic_sharpen(&mut self, sharpen: ComicSharpen, cx: &mut Context<Self>) {
        if self.settings.comic_sharpen != sharpen {
            self.settings.comic_sharpen = sharpen;
            self.persist_settings();
            self.invalidate_ready_comics();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(super) fn set_comic_gamma_pct(&mut self, pct: u16, cx: &mut Context<Self>) {
        let clamped = pct.clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT);
        if self.settings.comic_gamma_pct != clamped {
            self.settings.comic_gamma_pct = clamped;
            self.persist_settings();
            self.invalidate_ready_comics();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(super) fn set_spread_mode(&mut self, mode: SpreadMode, cx: &mut Context<Self>) {
        if self.settings.spread_mode != mode {
            self.settings.spread_mode = mode;
            self.persist_settings();
            self.invalidate_ready_comics();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(super) fn toggle_crop_margins(&mut self, cx: &mut Context<Self>) {
        self.settings.crop_margins = !self.settings.crop_margins;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(super) fn toggle_slice_webtoons(&mut self, cx: &mut Context<Self>) {
        self.settings.slice_webtoons = !self.settings.slice_webtoons;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(super) fn toggle_rainbow_eraser(&mut self, cx: &mut Context<Self>) {
        self.settings.rainbow_eraser = !self.settings.rainbow_eraser;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(crate) fn toggle_clean_scans(&mut self, cx: &mut Context<Self>) {
        self.settings.clean_scans = !self.settings.clean_scans;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(crate) fn toggle_one_bit_bw(&mut self, cx: &mut Context<Self>) {
        self.settings.one_bit_bw = !self.settings.one_bit_bw;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(crate) fn toggle_four_bit_png(&mut self, cx: &mut Context<Self>) {
        self.settings.four_bit_png = !self.settings.four_bit_png;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(crate) fn toggle_smart_bw_compression(&mut self, cx: &mut Context<Self>) {
        self.settings.smart_bw_compression = !self.settings.smart_bw_compression;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(crate) fn set_smart_compression_profile(
        &mut self,
        profile: SmartCompressionProfile,
        cx: &mut Context<Self>,
    ) {
        if self.settings.smart_compression_profile != profile {
            self.settings.smart_compression_profile = profile;
            self.persist_settings();
            self.invalidate_ready_comics();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(crate) fn set_ink_weight(&mut self, weight: InkWeight, cx: &mut Context<Self>) {
        if self.settings.ink_weight != weight {
            self.settings.ink_weight = weight;
            self.persist_settings();
            self.invalidate_ready_comics();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(crate) fn set_comic_upscale(&mut self, mode: ComicUpscale, cx: &mut Context<Self>) {
        if self.settings.comic_upscale != mode {
            self.settings.comic_upscale = mode;
            self.persist_settings();
            self.invalidate_ready_comics();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(crate) fn set_comic_ai_model(&mut self, model: ComicAiModel, cx: &mut Context<Self>) {
        if self.settings.comic_ai_model != model {
            self.settings.comic_ai_model = model;
            self.persist_settings();
            self.invalidate_ready_comics();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(crate) fn set_color_profile(&mut self, profile: ColorProfile, cx: &mut Context<Self>) {
        if self.settings.color_profile != profile {
            self.settings.color_profile = profile;
            self.persist_settings();
            self.invalidate_all_ready_books();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(crate) fn toggle_local_contrast(&mut self, cx: &mut Context<Self>) {
        self.settings.local_contrast = !self.settings.local_contrast;
        self.persist_settings();
        self.invalidate_all_ready_books();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(crate) fn toggle_auto_deskew(&mut self, cx: &mut Context<Self>) {
        self.settings.auto_deskew = !self.settings.auto_deskew;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(crate) fn toggle_auto_stitch_spreads(&mut self, cx: &mut Context<Self>) {
        self.settings.auto_stitch_spreads = !self.settings.auto_stitch_spreads;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(super) fn invalidate_all_ready_books(&mut self) {
        let mut changed = false;
        for book in &mut self.books {
            if book.status == Status::Ready && self.active.as_deref() != Some(book.id.as_str()) {
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
        }
    }

    pub(super) fn invalidate_ready_non_comic_books(&mut self) {
        let mut changed = false;
        for book in &mut self.books {
            if book.status == Status::Ready
                && self.active.as_deref() != Some(book.id.as_str())
                && book.kind != "comic"
            {
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
        }
    }

    pub(crate) fn toggle_generate_xray(&mut self, cx: &mut Context<Self>) {
        self.settings.generate_xray = !self.settings.generate_xray;
        self.persist_settings();
        self.invalidate_ready_non_comic_books();
        self.sync_book_window(false, cx);
        cx.notify();
    }

    pub(crate) fn toggle_generate_wordwise(&mut self, cx: &mut Context<Self>) {
        self.settings.generate_wordwise = !self.settings.generate_wordwise;
        self.persist_settings();
        self.invalidate_ready_non_comic_books();
        self.sync_book_window(false, cx);
        cx.notify();
    }

    pub(crate) fn set_wordwise_difficulty(&mut self, level: u8, cx: &mut Context<Self>) {
        let clamped = level.clamp(MIN_WORDWISE_DIFFICULTY, MAX_WORDWISE_DIFFICULTY);
        if self.settings.wordwise_difficulty != clamped {
            self.settings.wordwise_difficulty = clamped;
            self.persist_settings();
            self.invalidate_ready_non_comic_books();
            self.sync_book_window(false, cx);
            cx.notify();
        }
    }

    pub(super) fn set_panel_mode(&mut self, mode: ComicPanelMode, cx: &mut Context<Self>) {
        if self.settings.panel_mode != mode {
            self.settings.panel_mode = mode;
            self.persist_settings();
            self.invalidate_ready_comics();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(super) fn toggle_facing_pages(&mut self, cx: &mut Context<Self>) {
        self.settings.facing_pages = !self.settings.facing_pages;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        cx.notify();
    }

    pub(super) fn toggle_webtoon_scroll(&mut self, cx: &mut Context<Self>) {
        self.settings.webtoon_scroll = !self.settings.webtoon_scroll;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        cx.notify();
    }

    pub(super) fn toggle_hdv_tiles(&mut self, cx: &mut Context<Self>) {
        self.settings.hdv_tiles = !self.settings.hdv_tiles;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        cx.notify();
    }

    pub(super) fn toggle_thumbnails(&mut self, cx: &mut Context<Self>) {
        self.settings.thumbnails = !self.settings.thumbnails;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        cx.notify();
    }

    pub(super) fn toggle_auto_contrast(&mut self, cx: &mut Context<Self>) {
        self.settings.auto_contrast = !self.settings.auto_contrast;
        self.persist_settings();
        self.invalidate_ready_comics();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }
}
