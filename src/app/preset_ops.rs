use super::*;

impl KindleThing {
    pub(super) fn open_preset_editor_window(
        &mut self,
        preset_id: Option<String>,
        assign_to_book_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.pending_live_preview_book_id = None;
        self.open_preset_editor_window_with_excerpt(preset_id, assign_to_book_id, None, cx);
    }

    pub(super) fn open_preset_editor_window_with_excerpt(
        &mut self,
        preset_id: Option<String>,
        assign_to_book_id: Option<String>,
        initial_excerpt: Option<crate::engine::typography::LiveBookExcerpt>,
        cx: &mut Context<Self>,
    ) {
        if self.preset_window_opening {
            return;
        }
        self.preset_window_opening = true;
        cx.spawn(async move |this, cx| {
            let Ok((existing_win, existing)) = this.read_with(cx, |app, _| {
                let existing = preset_id
                    .as_deref()
                    .and_then(|id| app.settings.preset_by_id(id).cloned());
                (app.preset_window.clone(), existing)
            }) else {
                return;
            };

            if let Some((win_handle, view)) = existing_win {
                let existing_u = existing.clone();
                let assign_u = assign_to_book_id.clone();
                let excerpt_u = initial_excerpt.clone();
                let reused = win_handle.update(cx, |_, window, cx| {
                    view.update(cx, |win, cx| {
                        win.load_preset(existing_u, assign_u, window, cx);
                        win.set_book_excerpt(excerpt_u, cx);
                    });
                    window.activate_window();
                });
                if reused.is_ok() {
                    let _ = this.update(cx, |app, _| app.preset_window_opening = false);
                    return;
                }
                let _ = this.update(cx, |app, _| app.preset_window = None);
            }

            let parent = this.clone();
            let win_title = existing
                .as_ref()
                .map(|p| format!("{} · Preset", p.name))
                .unwrap_or_else(|| "New preset".to_owned());
            let opened = cx.update(|cx| {
                let bounds = Bounds::centered(None, size(px(760.), px(780.)), cx);
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        window_min_size: Some(size(px(580.), px(600.))),
                        titlebar: Some(TitlebarOptions {
                            title: Some(win_title.into()),
                            ..TitleBar::title_bar_options()
                        }),
                        ..TitleBar::window_options()
                    },
                    cx,
                    move |window, cx| {
                        cx.new(|cx| {
                            let mut win = PresetEditorWindow::new(
                                parent,
                                existing,
                                assign_to_book_id,
                                window,
                                cx,
                            );
                            if initial_excerpt.is_some() {
                                win.set_book_excerpt(initial_excerpt, cx);
                            }
                            win
                        })
                    },
                )
            });
            let late_excerpt = this
                .update(cx, |app, cx| {
                    app.preset_window_opening = false;
                    match opened {
                        Ok(handle) => {
                            app.preset_window = Some(handle.clone());
                            // If `Event::BookTocReady` arrived while the window was opening,
                            // deliver the cached excerpt immediately.
                            if let Some(book_id) = app.pending_live_preview_book_id.as_deref()
                                && let Some((_, cached_excerpt)) =
                                    app.book_toc_cache.get(book_id).cloned()
                            {
                                app.pending_live_preview_book_id = None;
                                return Some((handle, cached_excerpt));
                            }
                            None
                        }
                        Err(err) => {
                            app.notice = Some(format!("Couldn't open preset editor: {err}"));
                            cx.notify();
                            None
                        }
                    }
                })
                .ok()
                .flatten();
            if let Some(((win_handle, view), excerpt)) = late_excerpt {
                let _ = win_handle.update(cx, |_, _, cx| {
                    view.update(cx, |win, cx| win.set_book_excerpt(excerpt, cx));
                });
            }
        })
        .detach();
    }

    pub(super) fn upsert_typography_preset_in_memory(
        &mut self,
        preset: SavedTypographyPreset,
        assign_to_book_id: Option<String>,
    ) -> bool {
        let preset_id = preset.id.clone();
        if let Some(existing) = self
            .settings
            .typography_presets
            .iter_mut()
            .find(|p| p.id == preset.id)
        {
            *existing = preset;
        } else {
            self.settings.typography_presets.push(preset);
        }

        let mut books_changed = false;
        if let Some(book_id) = assign_to_book_id
            && let Some(book) = self.books.iter_mut().find(|b| {
                b.id == book_id
                    && self.active.as_deref() != Some(b.id.as_str())
                    && b.editable()
                    && b.kind != "comic"
            })
        {
            book.typography_preset_id = Some(preset_id.clone());
            book.invalidate_output_on_edit();
            books_changed = true;
        }
        for book in &mut self.books {
            if book.typography_preset_id.as_deref() == Some(preset_id.as_str())
                && self.active.as_deref() != Some(book.id.as_str())
                && book.status == Status::Ready
            {
                book.invalidate_output_on_edit();
                books_changed = true;
            }
        }
        books_changed
    }

    pub(super) fn upsert_typography_preset(
        &mut self,
        preset: SavedTypographyPreset,
        assign_to_book_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let books_changed = self.upsert_typography_preset_in_memory(preset, assign_to_book_id);
        self.persist_settings();
        if books_changed {
            self.persist();
        }
        self.invalidate_presets_cache();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(super) fn duplicate_typography_preset(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(src) = self.settings.preset_by_id(id).cloned() else {
            return;
        };
        let copy = SavedTypographyPreset::new(format!("{} Copy", src.name), src.typography);
        self.settings.typography_presets.push(copy);
        self.persist_settings();
        self.invalidate_presets_cache();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }

    pub(super) fn delete_typography_preset(&mut self, id: &str, cx: &mut Context<Self>) {
        let before = self.settings.typography_presets.len();
        self.settings.typography_presets.retain(|p| p.id != id);
        if self.settings.typography_presets.len() == before {
            return;
        }
        self.persist_settings();

        if self.preset_window.is_some() {
            let deleted_id = id.to_owned();
            cx.spawn(async move |this, cx| {
                let Ok(Some((win_handle, view))) =
                    this.read_with(cx, |app, _| app.preset_window.clone())
                else {
                    return;
                };
                if view.read_with(cx, |win, _| win.preset_id == deleted_id) {
                    let _ = win_handle.update(cx, |_, window, _| window.remove_window());
                    let _ = this.update(cx, |app, _| app.preset_window = None);
                }
            })
            .detach();
        }

        let mut books_changed = false;
        for book in &mut self.books {
            if book.typography_preset_id.as_deref() == Some(id) {
                book.typography_preset_id = None;
                if self.active.as_deref() != Some(book.id.as_str()) && book.status == Status::Ready
                {
                    book.invalidate_output_on_edit();
                }
                books_changed = true;
            }
        }
        if books_changed {
            self.persist();
        }
        self.invalidate_presets_cache();
        self.sync_book_window(false, cx);
        self.sync_preview_window(cx);
        cx.notify();
    }
}
