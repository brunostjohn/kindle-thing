use super::ui::{icon, muted};
use super::*;
use crate::model::human_bytes;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, input::Input, *},
};

fn truncate_message(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

impl KindleThing {
    pub(super) fn max_details_width(window: &Window) -> f32 {
        let vp_w = f32::from(window.viewport_size().width);
        // Reserve enough horizontal space so the top bar & drop-zone never overflow or clip.
        let by_main_min = (vp_w - 540.0).max(240.0);
        let by_ratio = (vp_w * 0.44).max(240.0);
        by_main_min.min(by_ratio).clamp(240.0, 560.0)
    }

    pub(super) fn effective_details_width(&self, window: &Window) -> f32 {
        self.details_width
            .clamp(240.0, Self::max_details_width(window))
    }

    pub(super) fn details(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let Some(book) = self
            .books
            .iter()
            .find(|book| Some(&book.id) == self.selected.as_ref())
        else {
            return div().into_any_element();
        };
        let editable = book.editable() && self.active.as_ref() != Some(&book.id);
        let identity = book.id.clone();
        let retry_id = identity.clone();
        let requeue_id = identity.clone();
        let source = book.source.clone();
        let comic = book.kind == "comic";
        let engine_ready = self.engine_ready();
        let is_ebok = book.is_ebok();
        let lookup_pending = book.lookup_pending;
        let amazon_url =
            crate::engine::metadata::amazon_search_url(&book.title, &book.author, &book.isbn);

        let resizing = self.details_resizing.is_some();
        let panel_w = self.effective_details_width(window);

        div()
            .w(px(panel_w))
            .flex_shrink_0()
            .h_full()
            .flex()
            .relative()
            .child(
                div()
                    .id("details-resize-handle")
                    .w(px(6.))
                    .h_full()
                    .flex_shrink_0()
                    .cursor_col_resize()
                    .flex()
                    .justify_start()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            if event.click_count >= 2 {
                                this.details_width = 300.0;
                                this.details_resizing = None;
                            } else {
                                let cur = this.effective_details_width(window);
                                this.details_width = cur;
                                this.details_resizing = Some((f32::from(event.position.x), cur));
                            }
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .w(px(if resizing { 2. } else { 1. }))
                            .h_full()
                            .bg(if resizing { colors.ring } else { colors.border }),
                    ),
            )
            .child(
                div()
                    .id("details-scroll")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .p_5()
                    .pl_3p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .mb_5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Book details"),
                            )
                            .child(
                                Button::new("close-details")
                                    .ghost()
                                    .small()
                                    .icon(I::X)
                                    .tooltip("Close details")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.clear_selection(cx)),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_2()
                            .mb_5()
                            .child(
                                div()
                                    .w(px(100.))
                                    .h(px(140.))
                                    .rounded_md()
                                    .overflow_hidden()
                                    .bg(colors.muted)
                                    .when_some(book.cover.clone(), |view, path| {
                                        view.child(
                                            img(path).size_full().object_fit(ObjectFit::Contain),
                                        )
                                    }),
                            )
                            .when(editable, |view| {
                                let has_isbn = !book.isbn.trim().is_empty();
                                let has_custom = book.custom_cover.is_some();
                                view.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            Button::new("pick-custom-cover")
                                                .outline()
                                                .small()
                                                .icon(I::Image)
                                                .label("Cover…")
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.pick_custom_cover(window, cx)
                                                })),
                                        )
                                        .when(has_isbn, |row| {
                                            row.child(
                                                Button::new("fetch-ol-cover")
                                                    .outline()
                                                    .small()
                                                    .label("Fetch")
                                                    .tooltip("Download cover from Open Library")
                                                    .disabled(!engine_ready)
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.fetch_open_library_cover(cx)
                                                    })),
                                            )
                                        })
                                        .when(has_custom, |row| {
                                            row.child(
                                                Button::new("reset-custom-cover")
                                                    .ghost()
                                                    .small()
                                                    .icon(I::X)
                                                    .tooltip("Reset custom cover")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.clear_custom_cover(cx)
                                                    })),
                                            )
                                        }),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .mb_4()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("Title"),
                            )
                            .child(if editable {
                                Input::new(&self.title_input).into_any_element()
                            } else {
                                div().text_sm().child(book.title.clone()).into_any_element()
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .mb_4()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("Author"),
                            )
                            .child(if editable {
                                Input::new(&self.author_input).into_any_element()
                            } else {
                                div()
                                    .text_sm()
                                    .child(if book.author.is_empty() {
                                        "—".into()
                                    } else {
                                        book.author.clone()
                                    })
                                    .into_any_element()
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .mb_4()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("Series"),
                                    )
                                    .child(if editable {
                                        Input::new(&self.series_input).into_any_element()
                                    } else {
                                        div()
                                            .text_sm()
                                            .child(if book.series.is_empty() {
                                                "—".into()
                                            } else {
                                                book.series.clone()
                                            })
                                            .into_any_element()
                                    }),
                            )
                            .child(
                                div()
                                    .w(px(68.))
                                    .flex_shrink_0()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("Vol #"),
                                    )
                                    .child(if editable {
                                        Input::new(&self.series_index_input).into_any_element()
                                    } else {
                                        div()
                                            .text_sm()
                                            .child(if book.series_index.is_empty() {
                                                "—".into()
                                            } else {
                                                book.series_index.clone()
                                            })
                                            .into_any_element()
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .mb_4()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("ISBN"),
                            )
                            .child(if editable {
                                Input::new(&self.isbn_input).into_any_element()
                            } else {
                                div()
                                    .text_sm()
                                    .child(if book.isbn.is_empty() {
                                        "—".into()
                                    } else {
                                        book.isbn.clone()
                                    })
                                    .into_any_element()
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .mb_5()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("ASIN"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(if is_ebok && !lookup_pending {
                                                colors.success
                                            } else {
                                                colors.muted_foreground
                                            })
                                            .child(if lookup_pending {
                                                "Looking up…"
                                            } else if is_ebok {
                                                "Book · EBOK"
                                            } else {
                                                "Doc · PDOC"
                                            }),
                                    ),
                            )
                            .child(if editable {
                                Input::new(&self.asin_input).into_any_element()
                            } else {
                                div()
                                    .text_sm()
                                    .child(if book.asin.is_empty() {
                                        "—".into()
                                    } else {
                                        book.asin.clone()
                                    })
                                    .into_any_element()
                            })
                            .when(editable, |view| {
                                view.child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(
                                            Button::new("lookup-metadata")
                                                .outline()
                                                .small()
                                                .label(if lookup_pending {
                                                    "Looking up…"
                                                } else {
                                                    "Look up"
                                                })
                                                .disabled(lookup_pending || !engine_ready)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.lookup_selected_metadata(cx)
                                                })),
                                        )
                                        .child(
                                            Button::new("find-on-amazon")
                                                .ghost()
                                                .small()
                                                .label("Find on Amazon")
                                                .on_click(cx.listener(move |_, _, _, _| {
                                                    crate::platform::open_url(&amazon_url);
                                                })),
                                        ),
                                )
                            }),
                    )
                    .when(comic, |view| {
                        view.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_3()
                                .mb_5()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child("Reading direction"),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(
                                            Button::new("rtl")
                                                .outline()
                                                .small()
                                                .label("Right to left")
                                                .disabled(!editable)
                                                .when(book.direction == "rtl", |button| {
                                                    button.bg(colors.border)
                                                })
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.set_direction("rtl", cx)
                                                })),
                                        )
                                        .child(
                                            Button::new("ltr")
                                                .outline()
                                                .small()
                                                .label("Left to right")
                                                .disabled(!editable)
                                                .when(book.direction == "ltr", |button| {
                                                    button.bg(colors.border)
                                                })
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.set_direction("ltr", cx)
                                                })),
                                        ),
                                )
                                .child(
                                    div()
                                        .mt_2()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child("Panel view"),
                                )
                                .child({
                                    let effective_panel =
                                        book.panel_mode.unwrap_or(self.settings.panel_mode);
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(
                                            Button::new("panel-mode-virtual")
                                                .outline()
                                                .small()
                                                .label("Virtual")
                                                .disabled(!editable)
                                                .when(
                                                    effective_panel
                                                        == ComicPanelMode::VirtualPanels,
                                                    |button| button.bg(colors.border),
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.set_book_panel_mode(
                                                        ComicPanelMode::VirtualPanels,
                                                        cx,
                                                    )
                                                })),
                                        )
                                        .child(
                                            Button::new("panel-mode-guided")
                                                .outline()
                                                .small()
                                                .label("Guided")
                                                .disabled(!editable)
                                                .when(
                                                    effective_panel == ComicPanelMode::GuidedView,
                                                    |button| button.bg(colors.border),
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.set_book_panel_mode(
                                                        ComicPanelMode::GuidedView,
                                                        cx,
                                                    )
                                                })),
                                        )
                                        .child(
                                            Button::new("panel-mode-off")
                                                .outline()
                                                .small()
                                                .label("Off")
                                                .disabled(!editable)
                                                .when(
                                                    effective_panel == ComicPanelMode::Off,
                                                    |button| button.bg(colors.border),
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.set_book_panel_mode(
                                                        ComicPanelMode::Off,
                                                        cx,
                                                    )
                                                })),
                                        )
                                })
                                .child(
                                    div()
                                        .mt_2()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child("Image quality"),
                                )
                                .child(
                                    Button::new("compression")
                                        .outline()
                                        .small()
                                        .label(if book.compress {
                                            "Smart compression · on"
                                        } else {
                                            "Keep original JPEGs"
                                        })
                                        .disabled(!editable)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_compression(cx)
                                        })),
                                )
                                .child(self.comic_preview_card(book, panel_w, cx)),
                        )
                    })
                    .child(
                        div()
                            .border_t_1()
                            .border_color(colors.border)
                            .pt_4()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex()
                                            .gap_2()
                                            .items_center()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(icon(match book.status {
                                                Status::Complete => I::CircleCheck,
                                                Status::Failed => I::CircleAlert,
                                                _ => I::Info,
                                            }))
                                            .child(book.status.label()),
                                    )
                                    .when(
                                        book.status.active() && book.status != Status::Inspecting,
                                        |view| {
                                            let pct = (book.progress.clamp(0.0, 1.0) * 100.0)
                                                .round()
                                                as u32;
                                            view.child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(colors.foreground)
                                                    .child(format!("{pct}%")),
                                            )
                                        },
                                    ),
                            )
                            .when(
                                book.status.active() && book.status != Status::Inspecting,
                                |view| {
                                    view.child(
                                        div()
                                            .h(px(6.))
                                            .w_full()
                                            .rounded_full()
                                            .bg(colors.border)
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .h_full()
                                                    .w(relative(book.progress.clamp(0.0, 1.0)))
                                                    .rounded_full()
                                                    .bg(colors.foreground),
                                            ),
                                    )
                                },
                            )
                            .when(
                                (book.status == Status::Failed || book.status.active())
                                    && !book.message.is_empty(),
                                |view| {
                                    view.child(
                                        div()
                                            .text_sm()
                                            .text_color(if book.status == Status::Failed {
                                                colors.warning
                                            } else {
                                                colors.muted_foreground
                                            })
                                            .child(truncate_message(&book.message, 320)),
                                    )
                                },
                            )
                            .when(book.output_bytes > 0, |view| {
                                let format = book
                                    .output
                                    .as_ref()
                                    .and_then(|p| p.extension())
                                    .and_then(|e| e.to_str())
                                    .map(str::to_ascii_uppercase)
                                    .unwrap_or_else(|| "KFX".into());
                                view.child(muted(
                                    format!("{format} · {}", human_bytes(book.output_bytes)),
                                    cx,
                                ))
                            })
                            .when_some(book.output.clone(), |view, output| {
                                let export_id = book.id.clone();
                                let export_out = output.clone();
                                let export_title = book.title.clone();
                                view.child(
                                    Button::new("export-book-bundle")
                                        .outline()
                                        .small()
                                        .icon(I::Download)
                                        .label("Export KFX + sidecars…")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.pick_export_book(
                                                export_id.clone(),
                                                export_out.clone(),
                                                export_title.clone(),
                                                window,
                                                cx,
                                            )
                                        })),
                                )
                                .child(
                                    Button::new("reveal-output")
                                        .outline()
                                        .small()
                                        .icon(I::FolderOpen)
                                        .label("Show converted book")
                                        .on_click(
                                            cx.listener(move |this, _, _, _| this.reveal(&output)),
                                        ),
                                )
                            })
                            .when(book.status == Status::Failed, |view| {
                                view.child(
                                    Button::new("retry-book")
                                        .primary()
                                        .small()
                                        .label("Retry this book")
                                        .disabled(self.active.is_some() || !engine_ready)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.retry_book(&retry_id, cx)
                                        })),
                                )
                            })
                            .when(book.status == Status::Complete, |view| {
                                view.child(
                                    Button::new("requeue-book")
                                        .outline()
                                        .small()
                                        .label("Queue again")
                                        .disabled(self.active.as_ref() == Some(&requeue_id))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.requeue_book(&requeue_id, window, cx)
                                        })),
                                )
                            })
                            .child(
                                Button::new("source-folder")
                                    .ghost()
                                    .small()
                                    .justify_start()
                                    .label("Show source")
                                    .on_click(
                                        cx.listener(move |this, _, _, _| this.reveal(&source)),
                                    ),
                            )
                            .when(book.status == Status::Failed, |view| {
                                view.child(
                                    Button::new("logs-folder")
                                        .ghost()
                                        .small()
                                        .justify_start()
                                        .label("View conversion logs")
                                        .on_click(cx.listener(|this, _, _, _| this.reveal_logs())),
                                )
                            })
                            .when(
                                !book.status.active() && self.active.as_ref() != Some(&book.id),
                                |view| {
                                    view.child(
                                        Button::new("remove-book")
                                            .ghost()
                                            .small()
                                            .justify_start()
                                            .label("Remove from list")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.remove_book(&identity, cx)
                                            })),
                                    )
                                },
                            ),
                    ),
            )
            .into_any_element()
    }

    fn retry_book(&mut self, identity: &str, cx: &mut Context<Self>) {
        self.flush_metadata();
        if self.active.is_some() || !self.engine_ready() {
            return;
        }
        let inspect_target = {
            let Some(book) = self.books.iter_mut().find(|book| book.id == identity) else {
                return;
            };
            if book.kind.is_empty() {
                book.status = Status::Inspecting;
                book.progress = 0.0;
                book.message = "Reading book details".into();
                Some(book.source.clone())
            } else {
                None
            }
        };
        if let Some(source) = inspect_target {
            if !self.send(Request::Inspect {
                id: identity.to_owned(),
                source,
            }) && let Some(book) = self.books.iter_mut().find(|book| book.id == identity)
            {
                book.status = Status::Failed;
                book.message = "The conversion engine is unavailable.".into();
            }
            self.persist();
            cx.notify();
        } else {
            let has_output = self
                .books
                .iter()
                .find(|book| book.id == identity)
                .is_some_and(|book| book.output.is_some());
            self.pending = VecDeque::from([identity.to_owned()]);
            self.batch_total = 1;
            self.batch_completed = 0;
            self.copy_mode = self.copy_mode || has_output;
            self.running = true;
            self.dispatch_next(cx);
        }
    }

    fn set_direction(&mut self, direction: &str, cx: &mut Context<Self>) {
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            Some(&book.id) == self.selected.as_ref()
                && Some(&book.id) != self.active.as_ref()
                && book.editable()
        }) && book.direction != direction
        {
            book.direction = direction.into();
            book.invalidate_output_on_edit();
            changed = true;
        }
        if changed {
            self.persist();
            cx.notify();
        }
    }

    fn comic_preview_card(&self, book: &Book, panel_w: f32, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let active_preview = self.preview_state.as_ref().filter(|p| p.book_id == book.id);
        let cur_page = active_preview.map(|p| p.page_index).unwrap_or(0);
        let total_pages = active_preview
            .map(|p| p.total_pages)
            .unwrap_or(book.pages.max(1));
        let apply_filters = active_preview.map(|p| p.apply_filters).unwrap_or(true);
        let show_panels = active_preview.map(|p| p.show_panel_boxes).unwrap_or(true);
        let loading = active_preview.is_some_and(|p| p.loading);
        let engine_ready = self.engine_ready();

        div()
            .mt_3()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(colors.border)
            .bg(colors.secondary)
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Page & panel preview"),
                    )
                    .child(
                        Button::new("preview-load")
                            .outline()
                            .small()
                            .icon(I::Eye)
                            .label(if loading {
                                "Rendering…"
                            } else if active_preview.is_some() {
                                "Refresh"
                            } else {
                                "Preview"
                            })
                            .disabled(loading || !engine_ready)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.request_comic_preview(cur_page, apply_filters, show_panels, cx)
                            })),
                    ),
            )
            .when_some(active_preview.cloned(), |card, prev| {
                let can_prev = prev.page_index > 0 && !prev.loading;
                let can_next = prev.page_index + 1 < total_pages && !prev.loading;
                let preview_h = (panel_w * 1.05).clamp(240.0, 520.0);
                card.when_some(prev.preview_path.clone(), |c, path| {
                    c.child(
                        div()
                            .w_full()
                            .h(px(preview_h))
                            .rounded_sm()
                            .overflow_hidden()
                            .bg(colors.muted)
                            .child(img(path).size_full().object_fit(ObjectFit::Contain)),
                    )
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(
                            Button::new("preview-prev")
                                .outline()
                                .small()
                                .icon(I::ChevronLeft)
                                .disabled(!can_prev)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.request_comic_preview(
                                        prev.page_index.saturating_sub(1),
                                        prev.apply_filters,
                                        prev.show_panel_boxes,
                                        cx,
                                    )
                                })),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .child(format!("{} / {total_pages}", prev.page_index + 1)),
                        )
                        .child(
                            Button::new("preview-next")
                                .outline()
                                .small()
                                .icon(I::ChevronRight)
                                .disabled(!can_next)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.request_comic_preview(
                                        prev.page_index + 1,
                                        prev.apply_filters,
                                        prev.show_panel_boxes,
                                        cx,
                                    )
                                })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .gap_1p5()
                        .child(
                            Button::new("preview-toggle-panels")
                                .outline()
                                .small()
                                .label(if prev.show_panel_boxes {
                                    "Panels · on"
                                } else {
                                    "Panels · off"
                                })
                                .disabled(prev.loading)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.request_comic_preview(
                                        prev.page_index,
                                        prev.apply_filters,
                                        !prev.show_panel_boxes,
                                        cx,
                                    )
                                })),
                        )
                        .child(
                            Button::new("preview-toggle-filters")
                                .outline()
                                .small()
                                .label(if prev.apply_filters {
                                    "Filters · on"
                                } else {
                                    "Original"
                                })
                                .disabled(prev.loading)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.request_comic_preview(
                                        prev.page_index,
                                        !prev.apply_filters,
                                        prev.show_panel_boxes,
                                        cx,
                                    )
                                })),
                        ),
                )
                .when(prev.width > 0, |c| {
                    let crop_lbl = if prev.cropped { " · cropped" } else { "" };
                    c.child(
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child(format!(
                                "{}×{} · {} panels{crop_lbl}",
                                prev.width, prev.height, prev.panel_count
                            )),
                    )
                })
            })
            .into_any_element()
    }

    fn toggle_compression(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        if let Some(book) = self.books.iter_mut().find(|book| {
            Some(&book.id) == self.selected.as_ref()
                && Some(&book.id) != self.active.as_ref()
                && book.editable()
        }) {
            book.compress = !book.compress;
            book.invalidate_output_on_edit();
            changed = true;
        }
        if changed {
            self.persist();
            cx.notify();
        }
    }
}
