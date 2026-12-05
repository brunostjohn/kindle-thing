use super::components::CachedBookCoverView;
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
                            .gap_2p5()
                            .mb_5()
                            .child(
                                div()
                                    .id("details-cover-box")
                                    .rounded_md()
                                    .border_1()
                                    .border_color(colors.border)
                                    .overflow_hidden()
                                    .when(editable, |el| {
                                        el.cursor_pointer()
                                            .hover(move |s| s.border_color(colors.ring))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.pick_custom_cover(window, cx)
                                            }))
                                    })
                                    .child(
                                        self.book_cover_view
                                            .clone()
                                            .cached(CachedBookCoverView::cache_style()),
                                    ),
                            )
                            .when(editable, |view| {
                                let has_isbn = !book.isbn.trim().is_empty();
                                let has_custom = book.custom_cover.is_some();
                                view.child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .justify_center()
                                        .gap_1p5()
                                        .child(
                                            Button::new("pick-custom-cover")
                                                .outline()
                                                .small()
                                                .icon(I::Image)
                                                .label("Replace")
                                                .tooltip("Choose custom cover image")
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
                                .child(self.comic_preview_card(cx)),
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
                                        .label("Export KFX")
                                        .tooltip("Export converted KFX and sidecars to a folder")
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

    fn comic_preview_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let engine_ready = self.engine_ready();

        div()
            .mt_3()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(colors.border)
            .bg(colors.secondary)
            .flex()
            .flex_wrap()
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
                Button::new("preview-open-window")
                    .outline()
                    .small()
                    .icon(I::Eye)
                    .label("Preview")
                    .tooltip("Open comic page & Guided View preview in a new window")
                    .disabled(!engine_ready)
                    .on_click(cx.listener(|this, _, _, cx| this.open_comic_preview_window(cx))),
            )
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
