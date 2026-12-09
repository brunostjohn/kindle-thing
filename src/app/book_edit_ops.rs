use super::*;

impl KindleThing {
    pub(super) fn is_book_editable_now(&self, id: &str) -> bool {
        self.active.as_deref() != Some(id)
            && self.splitting_id.as_deref() != Some(id)
            && self
                .books
                .iter()
                .find(|b| b.id == id)
                .is_some_and(Book::editable)
    }

    pub(super) fn update_book_overrides(
        &mut self,
        book_id: &str,
        mut overrides: BookOverrides,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref mut g) = overrides.comic_gamma_pct {
            *g = (*g).clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT);
        }
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            book.id == book_id
                && self.active.as_deref() != Some(book.id.as_str())
                && self.splitting_id.as_deref() != Some(book.id.as_str())
                && book.editable()
        }) {
            if book.overrides.pdf_mode != overrides.pdf_mode {
                overrides.pdf_reflow = None;
            }
            let is_pdf = book_is_pdf(book);
            let overrides_changed = book.overrides != overrides;
            if overrides_changed {
                book.overrides = overrides;
            }
            let mut kind_changed = false;
            if is_pdf {
                let effective = book.effective_pdf_mode(&self.settings);
                let next_kind = if effective == PdfMode::Comic {
                    "comic"
                } else {
                    "book"
                };
                if book.kind != next_kind {
                    book.kind = next_kind.into();
                    if effective != PdfMode::Comic {
                        book.direction = "ltr".into();
                    }
                    kind_changed = true;
                }
            }
            if overrides_changed || kind_changed {
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(crate) fn set_book_pdf_mode(
        &mut self,
        id: &str,
        mode: Option<PdfMode>,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            book.id == id
                && self.active.as_deref() != Some(book.id.as_str())
                && self.splitting_id.as_deref() != Some(book.id.as_str())
                && book.editable()
                && book_is_pdf(book)
        }) {
            let prev_mode = book.overrides.pdf_mode;
            let prev_reflow = book.overrides.pdf_reflow;
            book.overrides.pdf_mode = mode;
            book.overrides.pdf_reflow = None;
            let effective = book.effective_pdf_mode(&self.settings);
            let next_kind = if effective == PdfMode::Comic {
                "comic"
            } else {
                "book"
            };
            let kind_changed = book.kind != next_kind;
            if prev_mode != mode || prev_reflow.is_some() || kind_changed {
                book.kind = next_kind.into();
                if effective != PdfMode::Comic {
                    book.direction = "ltr".into();
                }
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window_for(Some(id), false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(super) fn set_book_comic_trim(
        &mut self,
        book_id: &str,
        trim_leading: usize,
        trim_trailing: usize,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            book.id == book_id
                && self.active.as_deref() != Some(book.id.as_str())
                && book.editable()
                && book.kind == "comic"
        }) {
            let (lead, trail) = if book.pages > 0 {
                let max_trim = book.pages.saturating_sub(1);
                let lead = trim_leading.min(max_trim);
                let trail = trim_trailing.min(max_trim.saturating_sub(lead));
                (lead, trail)
            } else {
                (trim_leading, trim_trailing)
            };
            if book.trim_leading_pages != lead || book.trim_trailing_pages != trail {
                book.trim_leading_pages = lead;
                book.trim_trailing_pages = trail;
                book.invalidate_output_on_edit();
                changed = true;
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(super) fn set_book_comic_image_overrides(
        &mut self,
        book_id: &str,
        sharpen: Option<ComicSharpen>,
        gamma_pct: Option<u16>,
        cx: &mut Context<Self>,
    ) {
        let clamped_gamma = gamma_pct.map(|g| g.clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT));
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            book.id == book_id
                && self.active.as_deref() != Some(book.id.as_str())
                && book.editable()
                && book.kind == "comic"
        }) {
            if let Some(s) = sharpen
                && book.overrides.comic_sharpen != Some(s)
            {
                book.overrides.comic_sharpen = Some(s);
                changed = true;
            }
            if let Some(g) = clamped_gamma
                && book.overrides.comic_gamma_pct != Some(g)
            {
                book.overrides.comic_gamma_pct = Some(g);
                changed = true;
            }
            if changed {
                book.invalidate_output_on_edit();
            }
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window_for(Some(book_id), false, cx);
            cx.notify();
        }
    }

    fn set_book_comic_bool_override(
        &mut self,
        id: &str,
        value: bool,
        global_val: bool,
        field: impl FnOnce(&mut BookOverrides) -> &mut Option<bool>,
        cx: &mut Context<Self>,
    ) -> bool {
        let desired = if value == global_val {
            None
        } else {
            Some(value)
        };
        let Some(book) = self.books.iter_mut().find(|book| {
            book.id == id
                && book.kind == "comic"
                && book.editable()
                && self.active.as_deref() != Some(book.id.as_str())
                && self.splitting_id.as_deref() != Some(book.id.as_str())
        }) else {
            return false;
        };
        let slot = field(&mut book.overrides);
        if *slot != desired {
            *slot = desired;
            book.invalidate_output_on_edit();
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window_for(Some(id), false, cx);
            cx.notify();
        }
        true
    }

    pub(crate) fn set_book_comic_clean_scans(
        &mut self,
        id: &str,
        clean_scans: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let g = self.settings.clean_scans;
        self.set_book_comic_bool_override(id, clean_scans, g, |o| &mut o.clean_scans, cx)
    }

    pub(crate) fn set_book_comic_one_bit_bw(
        &mut self,
        id: &str,
        one_bit_bw: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let g = self.settings.one_bit_bw;
        self.set_book_comic_bool_override(id, one_bit_bw, g, |o| &mut o.one_bit_bw, cx)
    }

    pub(crate) fn set_book_comic_four_bit_png(
        &mut self,
        id: &str,
        four_bit_png: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let g = self.settings.four_bit_png;
        self.set_book_comic_bool_override(id, four_bit_png, g, |o| &mut o.four_bit_png, cx)
    }

    pub(crate) fn set_book_comic_color_profile(
        &mut self,
        id: &str,
        profile: ColorProfile,
        cx: &mut Context<Self>,
    ) -> bool {
        let desired = if profile == self.settings.color_profile {
            None
        } else {
            Some(profile)
        };
        let Some(book) = self.books.iter_mut().find(|book| {
            book.id == id
                && book.kind == "comic"
                && book.editable()
                && self.active.as_deref() != Some(book.id.as_str())
                && self.splitting_id.as_deref() != Some(book.id.as_str())
        }) else {
            return false;
        };
        if book.overrides.color_profile != desired {
            book.overrides.color_profile = desired;
            book.invalidate_output_on_edit();
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window_for(Some(id), false, cx);
            cx.notify();
        }
        true
    }

    pub(crate) fn set_book_comic_auto_stitch_spreads(
        &mut self,
        id: &str,
        auto_stitch: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let g = self.settings.auto_stitch_spreads;
        self.set_book_comic_bool_override(id, auto_stitch, g, |o| &mut o.auto_stitch_spreads, cx)
    }

    pub(super) fn toggle_book_upgrade_replace(
        &mut self,
        book_id: &str,
        documents_path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(book) = self.books.iter_mut().find(|b| {
            b.id == book_id && b.editable() && self.active.as_deref() != Some(b.id.as_str())
        }) {
            if book.device_origin_path == documents_path {
                book.device_origin_path = None;
                self.notice = Some(format!(
                    "\"{}\" will be copied as a new KFX alongside the existing book.",
                    book.title
                ));
            } else {
                book.device_origin_path = documents_path;
                self.notice = Some(format!(
                    "\"{}\" will replace the older format on Kindle in-place (keeping .sdr progress).",
                    book.title
                ));
            }
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window_for(Some(book_id), false, cx);
            cx.notify();
        }
    }

    pub(super) fn set_comic_page_as_cover(
        &mut self,
        book_id: &str,
        page_index: usize,
        crop_to_kindle: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.engine_ready() {
            return false;
        }
        let target = self
            .books
            .iter()
            .find(|b| {
                b.id == book_id
                    && b.kind == "comic"
                    && b.editable()
                    && self.active.as_deref() != Some(b.id.as_str())
            })
            .map(|b| (b.id.clone(), b.source.clone()));
        if let Some((id, source)) = target {
            let sent = self.send(Request::SetComicPageAsCover {
                id,
                source,
                page_index,
                crop_to_kindle,
            });
            if sent {
                self.notice = Some(format!("Setting page {} as cover…", page_index + 1));
            }
            cx.notify();
            return sent;
        }
        false
    }

    pub(super) fn set_book_panel_mode_for(
        &mut self,
        id: &str,
        mode: ComicPanelMode,
        cx: &mut Context<Self>,
    ) {
        if self.active.as_deref() == Some(id) {
            return;
        }
        let default_mode = self.settings.panel_mode;
        if let Some(book) = self.books.iter_mut().find(|b| b.id == id)
            && book.editable()
            && book.panel_mode.unwrap_or(default_mode) != mode
        {
            book.panel_mode = Some(mode);
            book.invalidate_output_on_edit();
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window_for(Some(id), false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(super) fn assign_book_typography_preset(
        &mut self,
        book_id: &str,
        preset_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let valid_preset = preset_id.filter(|pid| self.settings.preset_by_id(pid).is_some());
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|b| {
            b.id == book_id
                && self.active.as_deref() != Some(b.id.as_str())
                && b.editable()
                && b.kind != "comic"
        }) && book.typography_preset_id != valid_preset
        {
            book.typography_preset_id = valid_preset;
            book.invalidate_output_on_edit();
            changed = true;
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(super) fn set_book_direction(
        &mut self,
        book_id: &str,
        direction: &str,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            book.id == book_id
                && self.active.as_deref() != Some(book.id.as_str())
                && book.editable()
        }) && book.direction != direction
        {
            book.direction = direction.into();
            book.invalidate_output_on_edit();
            changed = true;
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }

    pub(super) fn toggle_book_compression(&mut self, book_id: &str, cx: &mut Context<Self>) {
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            book.id == book_id
                && self.active.as_deref() != Some(book.id.as_str())
                && book.editable()
        }) {
            book.compress = !book.compress;
            book.invalidate_output_on_edit();
            changed = true;
        }
        if changed {
            self.invalidate_book_caches();
            self.persist();
            self.sync_book_window(false, cx);
            self.sync_preview_window(cx);
            cx.notify();
        }
    }
}
