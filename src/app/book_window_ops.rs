use super::*;

impl KindleThing {
    pub(super) fn book_details_snapshot(&self, id: &str) -> Option<BookDetailsSnapshot> {
        let book = self.books.iter().find(|b| b.id == id)?.clone();
        let source_ext = book_source_ext(&book);
        let (toc, toc_loaded) = match self.book_toc_cache.get(&book.id) {
            Some((entries, _)) => (entries.clone(), true),
            None => (Vec::new(), false),
        };
        let toc_loading = self.book_toc_loading.contains(&book.id);
        let is_active = self.active.as_deref() == Some(book.id.as_str())
            || self.splitting_id.as_deref() == Some(book.id.as_str());
        Some(BookDetailsSnapshot {
            is_active,
            any_active: self.active.is_some() || self.splitting_id.is_some(),
            engine_ready: self.engine_ready(),
            settings: self.settings.clone(),
            detected_model: self.detected_kindle_model,
            toc,
            toc_loaded,
            toc_loading,
            source_ext,
            book,
        })
    }

    fn maybe_autoload_book_toc(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.engine_ready()
            || self.book_toc_cache.contains_key(id)
            || self.book_toc_loading.contains(id)
        {
            return;
        }
        let should_load = self.books.iter().find(|b| b.id == id).is_some_and(|book| {
            book.kind != "comic" && book_source_ext(book).eq_ignore_ascii_case("epub")
        });
        if should_load {
            self.inspect_book_toc(id, cx);
        }
    }

    pub(super) fn open_book_details_window(&mut self, id: String, cx: &mut Context<Self>) {
        if self.book_window_opening {
            return;
        }
        self.maybe_autoload_book_toc(&id, cx);
        self.book_window_opening = true;
        cx.spawn(async move |this, cx| {
            let Ok((existing_win, snapshot)) = this.read_with(cx, |app, _| {
                (app.book_window.clone(), app.book_details_snapshot(&id))
            }) else {
                return;
            };
            let Some(snapshot) = snapshot else {
                let _ = this.update(cx, |app, _| app.book_window_opening = false);
                return;
            };

            if let Some((win_handle, view)) = existing_win {
                let snap_clone = snapshot.clone();
                let reused = win_handle.update(cx, |_, window, cx| {
                    view.update(cx, |win_view, cx| {
                        win_view.load_book(snap_clone, window, cx);
                    });
                    window.activate_window();
                });
                if reused.is_ok() {
                    let _ = this.update(cx, |app, _| {
                        app.book_window_id = Some(id);
                        app.book_window_opening = false;
                    });
                    return;
                }
                let _ = this.update(cx, |app, _| {
                    app.book_window = None;
                    app.book_window_id = None;
                });
            }

            let parent = this.clone();
            let win_title = if snapshot.book.title.trim().is_empty() {
                "Book details".to_owned()
            } else {
                snapshot.book.title.clone()
            };
            let opened = cx.update(|cx| {
                let bounds = Bounds::centered(None, size(px(640.), px(740.)), cx);
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        window_min_size: Some(size(px(520.), px(560.))),
                        titlebar: Some(TitlebarOptions {
                            title: Some(win_title.into()),
                            ..TitleBar::title_bar_options()
                        }),
                        ..TitleBar::window_options()
                    },
                    cx,
                    move |window, cx| {
                        cx.new(|cx| BookDetailsWindow::new(parent, snapshot, window, cx))
                    },
                )
            });
            let _ = this.update(cx, |app, cx| {
                app.book_window_opening = false;
                match opened {
                    Ok(handle) => {
                        app.book_window = Some(handle);
                        app.book_window_id = Some(id);
                    }
                    Err(err) => {
                        app.notice = Some(format!("Couldn't open book details window: {err}"));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn sync_book_window_progress(
        &mut self,
        id: &str,
        status: Status,
        progress: f32,
        message: String,
        cx: &mut Context<Self>,
    ) {
        if self.book_window_id.as_deref() != Some(id) {
            return;
        }
        let Some((win_handle, view)) = self.book_window.clone() else {
            return;
        };
        let is_active =
            self.active.as_deref() == Some(id) || self.splitting_id.as_deref() == Some(id);
        let any_active = self.active.is_some() || self.splitting_id.is_some();
        cx.spawn(async move |this, cx| {
            if win_handle
                .update(cx, |_, _, cx| {
                    view.update(cx, |win, cx| {
                        win.sync_progress(status, progress, message, is_active, any_active, cx);
                    });
                })
                .is_err()
            {
                let _ = this.update(cx, |app, _| {
                    app.book_window = None;
                    app.book_window_id = None;
                });
            }
        })
        .detach();
    }

    pub(super) fn sync_book_window(&mut self, sync_inputs: bool, cx: &mut Context<Self>) {
        self.sync_book_window_for(None, sync_inputs, cx);
    }

    pub(super) fn sync_book_window_for(
        &mut self,
        only_book_id: Option<&str>,
        sync_inputs: bool,
        cx: &mut Context<Self>,
    ) {
        if self.book_window.is_none() {
            return;
        }
        if let Some(target_id) = only_book_id
            && self.book_window_id.as_deref() != Some(target_id)
        {
            return;
        }
        cx.spawn(async move |this, cx| {
            let Ok(Some((win_handle, view))) = this.read_with(cx, |app, _| app.book_window.clone())
            else {
                return;
            };
            let book_id = view.read_with(cx, |win, _| win.book_id.clone());
            let Ok(snapshot) = this.read_with(cx, |app, _| app.book_details_snapshot(&book_id))
            else {
                return;
            };
            if win_handle
                .update(cx, |_, window, cx| {
                    view.update(cx, |win, cx| {
                        win.sync_from_parent(snapshot, sync_inputs, window, cx);
                    });
                })
                .is_err()
            {
                let _ = this.update(cx, |app, _| {
                    app.book_window = None;
                    app.book_window_id = None;
                });
            }
        })
        .detach();
    }

    pub(super) fn sync_book_window_lookup(
        &mut self,
        id: &str,
        author: Option<String>,
        isbn: Option<String>,
        asin: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.book_window.is_none() {
            return;
        }
        let target_id = id.to_owned();
        cx.spawn(async move |this, cx| {
            let Ok(Some((win_handle, view))) = this.read_with(cx, |app, _| app.book_window.clone())
            else {
                return;
            };
            let current_id = view.read_with(cx, |win, _| win.book_id.clone());
            if current_id != target_id {
                return;
            }
            let Ok(snapshot) = this.read_with(cx, |app, _| app.book_details_snapshot(&target_id))
            else {
                return;
            };
            if win_handle
                .update(cx, |_, window, cx| {
                    view.update(cx, |win, cx| {
                        win.sync_lookup_fields(snapshot, author, isbn, asin, window, cx);
                    });
                })
                .is_err()
            {
                let _ = this.update(cx, |app, _| {
                    app.book_window = None;
                    app.book_window_id = None;
                });
            }
        })
        .detach();
    }

    pub(super) fn apply_book_metadata_edit_in_memory(
        &mut self,
        book_id: &str,
        edit: BookMetadataEdit,
    ) -> bool {
        let Some(book) = self.books.iter_mut().find(|book| {
            book.id == book_id
                && self.active.as_deref() != Some(book.id.as_str())
                && book.editable()
        }) else {
            return false;
        };
        let old_title = book.title.clone();
        let old_author = book.author.clone();
        let old_sort_title = book.sort_title.clone();
        let old_author_sort = book.author_sort.clone();
        let title_changed = old_title != edit.title;
        let author_changed = old_author != edit.author;
        let series_changed = book.series != edit.series || book.series_index != edit.series_index;
        let isbn_changed = book.isbn != edit.isbn;
        let asin_changed = book.asin != edit.asin;
        let effective_asin_changed = crate::engine::metadata::normalize_asin(&book.asin)
            != crate::engine::metadata::normalize_asin(&edit.asin);
        let next_sort_title = if title_changed
            && edit.sort_title == old_sort_title
            && crate::engine::metadata::is_default_sort_title(&old_title, &old_sort_title)
        {
            crate::engine::metadata::compute_sort_title(&edit.title)
        } else {
            edit.sort_title
        };
        let next_author_sort = if author_changed
            && edit.author_sort == old_author_sort
            && (old_author_sort.trim().is_empty()
                || old_author_sort.trim().eq_ignore_ascii_case(
                    &crate::engine::metadata::compute_author_sort(&old_author),
                )
                || old_author_sort
                    .trim()
                    .eq_ignore_ascii_case(old_author.trim()))
        {
            crate::engine::metadata::compute_author_sort(&edit.author)
        } else {
            edit.author_sort
        };
        let extra_meta_changed = book.description != edit.description
            || book.publisher != edit.publisher
            || book.pub_date != edit.pub_date
            || book.language != edit.language
            || book.tags != edit.tags
            || book.sort_title != next_sort_title
            || book.author_sort != next_author_sort;
        let output_meta_changed =
            title_changed || author_changed || series_changed || extra_meta_changed;
        if !(output_meta_changed || isbn_changed || asin_changed) {
            return false;
        }
        book.title = edit.title;
        if author_changed {
            book.author = edit.author;
            book.author_edited = true;
        }
        if series_changed {
            book.series = edit.series;
            book.series_index = edit.series_index;
            book.series_edited = true;
        }
        if isbn_changed {
            book.isbn = edit.isbn;
            book.isbn_edited = true;
            book.isbn_pending_lookup = true;
        }
        if asin_changed {
            book.asin = edit.asin;
            book.asin_edited = true;
        }
        book.description = edit.description;
        book.publisher = edit.publisher;
        book.pub_date = edit.pub_date;
        book.language = edit.language;
        book.tags = edit.tags;
        book.sort_title = next_sort_title;
        book.author_sort = next_author_sort;
        if output_meta_changed || effective_asin_changed {
            book.invalidate_output_on_edit();
        }
        true
    }

    pub(super) fn apply_book_metadata_edit_full(
        &mut self,
        book_id: &str,
        edit: BookMetadataEdit,
        persist_now: bool,
        cx: &mut Context<Self>,
    ) {
        let changed = self.apply_book_metadata_edit_in_memory(book_id, edit);
        let mut auto_lookup: Option<(String, String, String, String, String)> = None;
        if persist_now
            && let Some(book) = self.books.iter_mut().find(|book| {
                book.id == book_id
                    && self.active.as_deref() != Some(book.id.as_str())
                    && book.editable()
            })
            && book.isbn_pending_lookup
        {
            book.isbn_pending_lookup = false;
            if !book.lookup_pending
                && book.asin.trim().is_empty()
                && crate::engine::metadata::normalize_isbn(&book.isbn).is_some()
            {
                book.lookup_pending = true;
                book.manual_lookup = true;
                book.asin_edited = false;
                auto_lookup = Some((
                    book.id.clone(),
                    book.title.clone(),
                    book.author.clone(),
                    book.isbn.clone(),
                    book.asin.clone(),
                ));
            }
        }
        let lookup_triggered = auto_lookup.is_some();
        if let Some((id, title, author, isbn, asin)) = auto_lookup
            && !self.send(Request::LookupMetadata {
                id: id.clone(),
                title,
                author,
                isbn,
                asin,
            })
            && let Some(book) = self.books.iter_mut().find(|book| book.id == id)
        {
            book.lookup_pending = false;
            book.manual_lookup = false;
        }
        if changed {
            self.invalidate_book_caches();
            self.sync_preview_window(cx);
        }
        if persist_now {
            self.persist();
        }
        if lookup_triggered {
            self.sync_book_window(false, cx);
        }
        if changed || lookup_triggered {
            cx.notify();
        }
    }
}
