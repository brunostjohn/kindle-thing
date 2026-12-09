use super::*;

impl KindleThing {
    pub(super) fn comic_render_signature(&self, book: &Book) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (book.direction == "rtl").hash(&mut hasher);
        std::mem::discriminant(&book.panel_mode.unwrap_or(self.settings.panel_mode))
            .hash(&mut hasher);
        book.overrides
            .crop_margins
            .unwrap_or(self.settings.crop_margins)
            .hash(&mut hasher);
        let effective_model = book
            .overrides
            .kindle_model
            .unwrap_or(self.settings.kindle_model)
            .resolve(self.detected_kindle_model);
        book.overrides
            .rainbow_eraser
            .unwrap_or_else(|| self.settings.rainbow_eraser && effective_model.is_color())
            .hash(&mut hasher);
        book.overrides
            .clean_scans
            .unwrap_or(self.settings.clean_scans)
            .hash(&mut hasher);
        book.overrides
            .one_bit_bw
            .unwrap_or(self.settings.one_bit_bw)
            .hash(&mut hasher);
        book.overrides
            .four_bit_png
            .unwrap_or(self.settings.four_bit_png)
            .hash(&mut hasher);
        book.overrides
            .smart_bw_compression
            .unwrap_or(self.settings.smart_bw_compression)
            .hash(&mut hasher);
        book.overrides
            .ink_weight
            .unwrap_or(self.settings.ink_weight)
            .as_str()
            .hash(&mut hasher);
        book.overrides
            .color_profile
            .unwrap_or(self.settings.color_profile)
            .resolve(effective_model)
            .hash(&mut hasher);
        book.overrides
            .local_contrast
            .unwrap_or(self.settings.local_contrast)
            .hash(&mut hasher);
        book.overrides
            .auto_deskew
            .unwrap_or(self.settings.auto_deskew)
            .hash(&mut hasher);
        book.overrides
            .auto_stitch_spreads
            .unwrap_or(self.settings.auto_stitch_spreads)
            .hash(&mut hasher);
        book.overrides
            .auto_contrast
            .unwrap_or(self.settings.auto_contrast)
            .hash(&mut hasher);
        book.overrides
            .comic_sharpen
            .unwrap_or(self.settings.comic_sharpen)
            .as_str()
            .hash(&mut hasher);
        book.overrides
            .comic_gamma_pct
            .unwrap_or(self.settings.comic_gamma_pct)
            .clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT)
            .hash(&mut hasher);
        book.overrides
            .kindle_model
            .unwrap_or(self.settings.kindle_model)
            .resolve(self.detected_kindle_model)
            .as_str()
            .hash(&mut hasher);
        book.compress.hash(&mut hasher);
        hasher.finish()
    }

    pub(super) fn comic_preview_init(&self, id: &str) -> Option<ComicPreviewInit> {
        let book = self
            .books
            .iter()
            .find(|b| b.id == id && b.kind == "comic")?;
        Some(ComicPreviewInit {
            book_id: book.id.clone(),
            book_title: book.title.clone(),
            total_pages: book.pages,
            sharpen: book
                .overrides
                .comic_sharpen
                .unwrap_or(self.settings.comic_sharpen),
            gamma_pct: book
                .overrides
                .comic_gamma_pct
                .unwrap_or(self.settings.comic_gamma_pct)
                .clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT),
            clean_scans: book
                .overrides
                .clean_scans
                .unwrap_or(self.settings.clean_scans),
            one_bit_bw: book
                .overrides
                .one_bit_bw
                .unwrap_or(self.settings.one_bit_bw),
            four_bit_png: book
                .overrides
                .four_bit_png
                .unwrap_or(self.settings.four_bit_png),
            color_profile: book
                .overrides
                .color_profile
                .unwrap_or(self.settings.color_profile),
            auto_stitch_spreads: book
                .overrides
                .auto_stitch_spreads
                .unwrap_or(self.settings.auto_stitch_spreads),
            trim_leading: book.trim_leading_pages,
            trim_trailing: book.trim_trailing_pages,
            editable: book.editable()
                && self.active.as_deref() != Some(book.id.as_str())
                && self.splitting_id.as_deref() != Some(book.id.as_str()),
            render_signature: self.comic_render_signature(book),
        })
    }

    pub(super) fn sync_preview_window(&mut self, cx: &mut Context<Self>) {
        self.sync_book_preview_window(cx);
        if self.preview_window.is_none() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let Ok(Some((win_handle, view))) =
                this.read_with(cx, |app, _| app.preview_window.clone())
            else {
                return;
            };
            let book_id = view.read_with(cx, |win, _| win.book_id.clone());
            let Ok(init) = this.read_with(cx, |app, _| app.comic_preview_init(&book_id)) else {
                return;
            };
            let Some(init) = init else {
                let _ = win_handle.update(cx, |_, window, cx| {
                    view.update(cx, |win, cx| win.clear_resources(cx));
                    window.remove_window();
                });
                let _ = this.update(cx, |app, _| app.preview_window = None);
                return;
            };
            if win_handle
                .update(cx, |_, window, cx| {
                    view.update(cx, |win, cx| {
                        win.sync_book_state(
                            &init.book_id,
                            &init.book_title,
                            init.total_pages,
                            init.sharpen,
                            init.gamma_pct,
                            init.clean_scans,
                            init.one_bit_bw,
                            init.four_bit_png,
                            init.color_profile,
                            init.auto_stitch_spreads,
                            init.trim_leading,
                            init.trim_trailing,
                            init.editable,
                            init.render_signature,
                            window,
                            cx,
                        );
                    });
                })
                .is_err()
            {
                let _ = this.update(cx, |app, _| app.preview_window = None);
            }
        })
        .detach();
    }

    pub(super) fn open_comic_preview_window_for(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.preview_window_opening {
            return;
        }
        self.preview_window_opening = true;
        let target_id = id.to_owned();
        cx.spawn(async move |this, cx| {
            let Ok((existing_win, init)) = this.read_with(cx, |app, _| {
                (
                    app.preview_window.clone(),
                    app.comic_preview_init(&target_id),
                )
            }) else {
                return;
            };
            let Some(init) = init else {
                let _ = this.update(cx, |app, _| app.preview_window_opening = false);
                return;
            };
            let book_id = init.book_id.clone();

            if let Some((win_handle, view)) = existing_win {
                let init_u = init.clone();
                let reused = win_handle.update(cx, |_, window, cx| {
                    let state =
                        view.update(cx, |win_view, cx| win_view.load_book(init_u, window, cx));
                    window.activate_window();
                    state
                });
                if let Ok((request_id, page_index, apply_filters, show_panels, soft_proof)) = reused
                {
                    let sent = this
                        .update(cx, |app, cx| {
                            app.preview_window_opening = false;
                            app.request_comic_preview_for_book(
                                &book_id,
                                request_id,
                                page_index,
                                apply_filters,
                                show_panels,
                                soft_proof,
                                cx,
                            )
                        })
                        .unwrap_or(false);
                    if !sent {
                        let _ = win_handle.update(cx, |_, _, cx| {
                            view.update(cx, |win, cx| win.set_loading_failed(cx));
                        });
                    }
                    return;
                }
                let _ = this.update(cx, |app, _| app.preview_window = None);
            }

            let parent = this.clone();
            let win_title = if init.book_title.trim().is_empty() {
                "Comic · Preview".to_owned()
            } else {
                format!("{} · Preview", init.book_title.trim())
            };
            let opened = cx.update(|cx| {
                let bounds = Bounds::centered(None, size(px(760.), px(860.)), cx);
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        window_min_size: Some(size(px(520.), px(620.))),
                        titlebar: Some(TitlebarOptions {
                            title: Some(win_title.into()),
                            ..TitleBar::title_bar_options()
                        }),
                        ..TitleBar::window_options()
                    },
                    cx,
                    move |window, cx| {
                        cx.new(|cx| ComicPreviewWindow::new(parent, init, window, cx))
                    },
                )
            });
            let opened_req = match opened {
                Ok((win_handle, view)) => {
                    let req_id = win_handle
                        .update(cx, |_, _, cx| {
                            view.update(cx, |win, cx| win.begin_request(cx))
                        })
                        .ok();
                    let sent = this
                        .update(cx, |app, cx| {
                            app.preview_window_opening = false;
                            app.preview_window = Some((win_handle, view.clone()));
                            if let Some(request_id) = req_id {
                                app.request_comic_preview_for_book(
                                    &book_id,
                                    request_id,
                                    0,
                                    true,
                                    true,
                                    PreviewSoftProof::Off,
                                    cx,
                                )
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false);
                    Some((win_handle, view, sent))
                }
                Err(err) => {
                    let _ = this.update(cx, |app, cx| {
                        app.preview_window_opening = false;
                        app.notice = Some(format!("Couldn't open preview window: {err}"));
                        cx.notify();
                    });
                    None
                }
            };
            if let Some((win_handle, view, false)) = opened_req {
                let _ = win_handle.update(cx, |_, _, cx| {
                    view.update(cx, |win, cx| win.set_loading_failed(cx));
                });
            }
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn request_comic_preview_for_book(
        &mut self,
        book_id: &str,
        request_id: u64,
        page_index: usize,
        apply_filters: bool,
        show_panel_boxes: bool,
        soft_proof: PreviewSoftProof,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.engine_ready() {
            return false;
        }
        let Some(book) = self
            .books
            .iter()
            .find(|b| b.id == book_id && b.kind == "comic")
        else {
            return false;
        };
        let source = book.source.clone();
        let clamped = if book.pages > 0 {
            page_index.min(book.pages - 1)
        } else {
            page_index
        };
        let effective_model = book
            .overrides
            .kindle_model
            .unwrap_or(self.settings.kindle_model)
            .resolve(self.detected_kindle_model);
        let req = crate::engine::preview::ComicPreviewRequest {
            page_index: clamped,
            rtl: book.direction == "rtl",
            panel_mode: book.panel_mode.unwrap_or(self.settings.panel_mode),
            crop_margins: book
                .overrides
                .crop_margins
                .unwrap_or(self.settings.crop_margins),
            rainbow_eraser: book
                .overrides
                .rainbow_eraser
                .unwrap_or_else(|| self.settings.rainbow_eraser && effective_model.is_color()),
            clean_scans: book
                .overrides
                .clean_scans
                .unwrap_or(self.settings.clean_scans),
            one_bit_bw: book
                .overrides
                .one_bit_bw
                .unwrap_or(self.settings.one_bit_bw),
            four_bit_png: book
                .overrides
                .four_bit_png
                .unwrap_or(self.settings.four_bit_png),
            smart_bw_compression: book
                .overrides
                .smart_bw_compression
                .unwrap_or(self.settings.smart_bw_compression),
            ink_weight: book
                .overrides
                .ink_weight
                .unwrap_or(self.settings.ink_weight),
            color_profile: book
                .overrides
                .color_profile
                .unwrap_or(self.settings.color_profile),
            local_contrast: book
                .overrides
                .local_contrast
                .unwrap_or(self.settings.local_contrast),
            auto_deskew: book
                .overrides
                .auto_deskew
                .unwrap_or(self.settings.auto_deskew),
            soft_proof,
            auto_stitch_spreads: book
                .overrides
                .auto_stitch_spreads
                .unwrap_or(self.settings.auto_stitch_spreads),
            auto_contrast: book
                .overrides
                .auto_contrast
                .unwrap_or(self.settings.auto_contrast),
            comic_sharpen: book
                .overrides
                .comic_sharpen
                .unwrap_or(self.settings.comic_sharpen),
            comic_gamma_pct: book
                .overrides
                .comic_gamma_pct
                .unwrap_or(self.settings.comic_gamma_pct)
                .clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT),
            kindle_model: effective_model,
            compress: book.compress,
            apply_filters,
            show_panel_boxes,
        };
        let sent = self.send(Request::PreviewComicPage {
            book_id: book_id.to_owned(),
            request_id,
            source,
            request: req,
        });
        if !sent {
            cx.notify();
        }
        sent
    }
}
