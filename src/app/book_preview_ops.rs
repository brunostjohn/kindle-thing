use super::*;

impl KindleThing {
    pub(super) fn book_render_signature(&self, book: &Book) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        book.source.hash(&mut hasher);
        book.title.hash(&mut hasher);
        book.author.hash(&mut hasher);
        book.series.hash(&mut hasher);
        book.series_index.hash(&mut hasher);
        book.custom_cover.hash(&mut hasher);
        book.effective_pdf_mode(&self.settings).hash(&mut hasher);
        self.settings.auto_generate_covers.hash(&mut hasher);
        book.overrides
            .kindle_model
            .unwrap_or(self.settings.kindle_model)
            .resolve(self.detected_kindle_model)
            .as_str()
            .hash(&mut hasher);
        self.settings
            .typography_for_preset(book.typography_preset_id.as_deref())
            .fingerprint()
            .hash(&mut hasher);
        hasher.finish()
    }

    pub(super) fn book_preview_init(&self, id: &str) -> Option<BookPreviewInit> {
        let book = self
            .books
            .iter()
            .find(|b| b.id == id && b.kind != "comic")?;
        let kindle_model = book
            .overrides
            .kindle_model
            .unwrap_or(self.settings.kindle_model)
            .resolve(self.detected_kindle_model);
        let typography = self
            .settings
            .typography_for_preset(book.typography_preset_id.as_deref());
        let is_pdf = book
            .source
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
        Some(BookPreviewInit {
            book_id: book.id.clone(),
            book_title: book.title.clone(),
            is_pdf,
            pdf_mode: book.effective_pdf_mode(&self.settings),
            kindle_model,
            typography,
            active_preset_id: book.typography_preset_id.clone(),
            presets: self.settings.typography_presets.clone(),
            editable: book.editable()
                && self.active.as_deref() != Some(book.id.as_str())
                && self.splitting_id.as_deref() != Some(book.id.as_str()),
            render_signature: self.book_render_signature(book),
        })
    }

    pub(super) fn sync_book_preview_window(&mut self, cx: &mut Context<Self>) {
        if self.book_preview_window.is_none() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let Ok(Some((win_handle, view))) =
                this.read_with(cx, |app, _| app.book_preview_window.clone())
            else {
                return;
            };
            let book_id = view.read_with(cx, |win, _| win.book_id.clone());
            let Ok(init) = this.read_with(cx, |app, _| app.book_preview_init(&book_id)) else {
                return;
            };
            let Some(init) = init else {
                let _ = win_handle.update(cx, |_, window, cx| {
                    view.update(cx, |win, cx| win.clear_resources(cx));
                    window.remove_window();
                });
                let _ = this.update(cx, |app, _| app.book_preview_window = None);
                return;
            };
            if win_handle
                .update(cx, |_, window, cx| {
                    view.update(cx, |win, cx| {
                        win.sync_book_state(init, window, cx);
                    });
                })
                .is_err()
            {
                let _ = this.update(cx, |app, _| app.book_preview_window = None);
            }
        })
        .detach();
    }

    pub(super) fn open_preview_window_for(&mut self, id: &str, cx: &mut Context<Self>) {
        let is_comic = self
            .books
            .iter()
            .find(|b| b.id == id)
            .is_some_and(|b| b.kind == "comic");
        if is_comic {
            self.open_comic_preview_window_for(id, cx);
        } else {
            self.open_book_preview_window_for(id, cx);
        }
    }

    pub(super) fn open_book_preview_window_for(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.engine_ready() || self.book_preview_window_opening {
            return;
        }
        self.book_preview_window_opening = true;
        let target_id = id.to_owned();
        cx.spawn(async move |this, cx| {
            let Ok((existing_win, init)) = this.read_with(cx, |app, _| {
                (
                    app.book_preview_window.clone(),
                    app.book_preview_init(&target_id),
                )
            }) else {
                return;
            };
            let Some(init) = init else {
                let _ = this.update(cx, |app, _| app.book_preview_window_opening = false);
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
                if let Ok((request_id, section_index, apply_processing)) = reused {
                    let sent = this
                        .update(cx, |app, cx| {
                            app.book_preview_window_opening = false;
                            app.request_book_preview_for_book(
                                &book_id,
                                request_id,
                                section_index,
                                apply_processing,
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
                let _ = this.update(cx, |app, _| app.book_preview_window = None);
            }

            let parent = this.clone();
            let win_title = if init.book_title.trim().is_empty() {
                "Book · Preview".to_owned()
            } else {
                format!("{} · Preview", init.book_title.trim())
            };
            let opened = cx.update(|cx| {
                let bounds = Bounds::centered(None, size(px(760.), px(860.)), cx);
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        window_min_size: Some(size(px(560.), px(660.))),
                        titlebar: Some(TitlebarOptions {
                            title: Some(win_title.into()),
                            ..TitleBar::title_bar_options()
                        }),
                        ..TitleBar::window_options()
                    },
                    cx,
                    move |window, cx| cx.new(|cx| BookPreviewWindow::new(parent, init, window, cx)),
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
                            app.book_preview_window_opening = false;
                            app.book_preview_window = Some((win_handle, view.clone()));
                            if let Some(request_id) = req_id {
                                app.request_book_preview_for_book(
                                    &book_id, request_id, None, true, cx,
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
                        app.book_preview_window_opening = false;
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

    pub(super) fn request_book_preview_for_book(
        &mut self,
        book_id: &str,
        request_id: u64,
        section_index: Option<usize>,
        apply_processing: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.engine_ready() {
            return false;
        }
        let Some(book) = self
            .books
            .iter()
            .find(|b| b.id == book_id && b.kind != "comic")
        else {
            return false;
        };
        let source = book.source.clone();
        let kindle_model = book
            .overrides
            .kindle_model
            .unwrap_or(self.settings.kindle_model)
            .resolve(self.detected_kindle_model);
        let typography = self
            .settings
            .typography_for_preset(book.typography_preset_id.as_deref());
        let req = crate::engine::book_preview::BookPreviewRequest {
            section_index,
            typography,
            apply_processing,
            kindle_model,
            pdf_mode: book.effective_pdf_mode(&self.settings),
            auto_generate_covers: self.settings.auto_generate_covers,
            title: book.title.clone(),
            author: book.author.clone(),
            series: book.series.clone(),
            series_index: book.series_index.clone(),
            custom_cover: book.custom_cover.clone(),
        };
        let sent = self.send(Request::PreviewBookPage {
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
