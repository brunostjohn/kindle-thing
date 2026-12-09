use super::*;

impl KindleThing {
    pub(super) fn close_metadata_modal(&mut self) {
        self.metadata_modal = None;
        self.metadata_modal_subs.clear();
    }

    pub(super) fn close_bulk_modal(&mut self) {
        self.bulk_modal = None;
        self.bulk_modal_subs.clear();
    }

    pub(super) fn close_device_metadata_modal(&mut self) {
        self.device_meta_modal = None;
        self.device_meta_modal_subs.clear();
    }

    pub(super) fn close_auto_group_modal(&mut self) {
        self.auto_group_modal = None;
    }

    pub(super) fn close_pdoc_upgrade_modal(&mut self) {
        self.pdoc_upgrade_modal = None;
        self.pdoc_upgrade_modal_subs.clear();
    }

    pub(super) fn open_metadata_match_modal(
        &mut self,
        book_id: &str,
        start_on_covers: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() || !self.is_book_editable_now(book_id) {
            return;
        }
        let target_id = book_id.to_owned();
        let main_window = self.main_window;
        cx.spawn(async move |this, cx| {
            let _ = main_window.update(cx, |_, window, cx| {
                let _ = this.update(cx, |app, cx| {
                    app.open_metadata_match_modal_in(&target_id, start_on_covers, window, cx);
                });
                window.activate_window();
            });
        })
        .detach();
    }

    pub(super) fn open_metadata_match_modal_in(
        &mut self,
        book_id: &str,
        start_on_covers: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.engine_ready() {
            return;
        }
        let Some(book) = self
            .books
            .iter()
            .find(|b| {
                b.id == book_id && b.editable() && self.active.as_deref() != Some(b.id.as_str())
            })
            .cloned()
        else {
            return;
        };
        self.command_palette.close_immediate();
        self.close_bulk_modal();
        let state = MetadataMatchModalState::new(&book, start_on_covers, window, cx);
        let mut subs = Vec::with_capacity(3);
        for input in [&state.title_input, &state.author_input, &state.isbn_input] {
            subs.push(cx.subscribe_in(input, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.trigger_metadata_modal_search(cx);
                }
            }));
        }
        self.metadata_modal_subs = subs;
        self.metadata_modal = Some(state);
        self.trigger_metadata_modal_search(cx);
    }

    pub(super) fn trigger_metadata_modal_search(&mut self, cx: &mut Context<Self>) {
        let Some((book_id, is_comic, tab, title, author, isbn)) =
            self.metadata_modal.as_ref().map(|m| {
                (
                    m.book_id.clone(),
                    m.is_comic,
                    m.active_tab,
                    m.title_input.read(cx).value().trim().to_owned(),
                    m.author_input.read(cx).value().trim().to_owned(),
                    m.isbn_input.read(cx).value().trim().to_owned(),
                )
            })
        else {
            return;
        };
        if !self.engine_ready() {
            if let Some(m) = self.metadata_modal.as_mut() {
                m.loading_meta = false;
                m.loading_covers = false;
            }
            cx.notify();
            return;
        }
        match tab {
            MetadataModalTab::Metadata => {
                self.meta_search_gen = self.meta_search_gen.wrapping_add(1);
                let search_id = self.meta_search_gen;
                if let Some(m) = self.metadata_modal.as_mut() {
                    m.loading_meta = true;
                }
                let sent = self.send(Request::SearchMetadata {
                    id: book_id,
                    search_id,
                    query: crate::engine::metadata::MetadataSearchQuery {
                        title,
                        author,
                        isbn,
                        is_comic,
                    },
                });
                if !sent && let Some(m) = self.metadata_modal.as_mut() {
                    m.loading_meta = false;
                }
            }
            MetadataModalTab::Covers => {
                self.cover_search_gen = self.cover_search_gen.wrapping_add(1);
                let search_id = self.cover_search_gen;
                if let Some(m) = self.metadata_modal.as_mut() {
                    m.loading_covers = true;
                }
                let sent = self.send(Request::FetchCoverCandidates {
                    id: book_id,
                    search_id,
                    title,
                    author,
                    isbn,
                    is_comic,
                });
                if !sent && let Some(m) = self.metadata_modal.as_mut() {
                    m.loading_covers = false;
                }
            }
        }
        cx.notify();
    }

    pub(super) fn switch_metadata_modal_tab(
        &mut self,
        tab: MetadataModalTab,
        cx: &mut Context<Self>,
    ) {
        let Some(modal) = self.metadata_modal.as_mut() else {
            return;
        };
        if modal.active_tab == tab {
            return;
        }
        modal.active_tab = tab;
        let should_search = match tab {
            MetadataModalTab::Covers => modal.cover_candidates.is_empty() && !modal.loading_covers,
            MetadataModalTab::Metadata => modal.candidates.is_empty() && !modal.loading_meta,
        };
        if should_search {
            self.trigger_metadata_modal_search(cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn apply_metadata_modal_selection(&mut self, cx: &mut Context<Self>) {
        let Some((book_id, candidate, fields, crop_to_kindle)) =
            self.metadata_modal.as_ref().and_then(|modal| {
                modal.selected().cloned().map(|cand| {
                    (
                        modal.book_id.clone(),
                        cand,
                        modal.fields.clone(),
                        modal.crop_cover_to_kindle,
                    )
                })
            })
        else {
            return;
        };
        let cover_url = if let Some(book) = self.books.iter_mut().find(|b| {
            b.id == book_id && b.editable() && self.active.as_deref() != Some(b.id.as_str())
        }) {
            apply_candidate_to_book(book, &candidate, &fields)
        } else {
            self.close_metadata_modal();
            cx.notify();
            return;
        };
        self.close_metadata_modal();
        self.invalidate_book_caches();
        self.persist();
        self.sync_book_window_for(Some(&book_id), true, cx);
        self.sync_preview_window(cx);
        if let Some(url) = cover_url
            && self.engine_ready()
        {
            if self.send(Request::ApplyCoverUrl {
                id: book_id,
                url,
                crop_to_kindle,
            }) {
                self.notice = Some("Metadata applied · downloading matched cover…".into());
            }
        } else {
            self.notice = Some("Metadata applied.".into());
        }
        cx.notify();
    }

    pub(super) fn write_metadata_sidecar(&mut self, book_id: &str, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        let target = self
            .books
            .iter()
            .find(|b| b.id == book_id && !b.kind.is_empty())
            .map(|book| {
                let meta = crate::engine::metadata::SidecarMetadata {
                    title: book.title.clone(),
                    author: book.author.clone(),
                    series: book.series.clone(),
                    series_index: book.series_index.clone(),
                    isbn: book.isbn.clone(),
                    asin: book.asin.clone(),
                    description: book.description.clone(),
                    publisher: book.publisher.clone(),
                    pub_date: book.pub_date.clone(),
                    language: book.language.clone(),
                    tags: book.tags.clone(),
                    sort_title: book.sort_title.clone(),
                    author_sort: book.author_sort.clone(),
                    direction: book.direction.clone(),
                };
                (
                    book.id.clone(),
                    book.source.clone(),
                    book.kind == "comic",
                    meta,
                )
            });
        if let Some((id, source, is_comic, meta)) = target {
            if self.send(Request::WriteMetadataSidecar {
                id,
                source,
                is_comic,
                meta,
            }) {
                self.notice = Some("Saving metadata sidecar…".into());
            }
            cx.notify();
        }
    }

    pub(super) fn lookup_book_metadata(&mut self, book_id: &str, cx: &mut Context<Self>) {
        if !self.engine_ready() {
            return;
        }
        let target = self
            .books
            .iter_mut()
            .find(|book| {
                book.id == book_id
                    && self.active.as_deref() != Some(book.id.as_str())
                    && book.editable()
                    && !book.lookup_pending
            })
            .map(|book| {
                book.lookup_pending = true;
                book.manual_lookup = true;
                book.isbn_pending_lookup = false;
                if book.author.trim().is_empty() {
                    book.author_edited = false;
                }
                if book.isbn.trim().is_empty() {
                    book.isbn_edited = false;
                }
                if book.asin.trim().is_empty() {
                    book.asin_edited = false;
                }
                (
                    book.id.clone(),
                    book.title.clone(),
                    book.author.clone(),
                    book.isbn.clone(),
                    book.asin.clone(),
                )
            });
        if let Some((id, title, author, isbn, asin)) = target {
            if !self.send(Request::LookupMetadata {
                id: id.clone(),
                title,
                author,
                isbn,
                asin,
            }) && let Some(book) = self.books.iter_mut().find(|book| book.id == id)
            {
                book.lookup_pending = false;
                book.manual_lookup = false;
            }
            self.sync_book_window(false, cx);
            cx.notify();
        }
    }
}
