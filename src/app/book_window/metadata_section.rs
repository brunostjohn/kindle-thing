use super::BookDetailsWindow;
use crate::app::components::{CachedBookCoverView, SectionCard};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::Input,
    },
    prelude::FluentBuilder,
    *,
};

impl BookDetailsWindow {
    pub(super) fn render_metadata_section(&self, editable: bool, cx: &Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let snap = &self.snapshot;
        let book = &snap.book;
        let engine_ready = snap.engine_ready;
        let book_id = book.id.clone();
        let is_ebok = book.is_ebok();
        let invalid_asin = !book.asin.trim().is_empty() && !is_ebok;
        let lookup_pending = book.lookup_pending;
        let has_custom = book.custom_cover.is_some();
        let has_cover = book.cover.is_some();

        let field_label = |text: &'static str| {
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.muted_foreground)
                .child(text)
        };

        let readonly_value = |value: &str| {
            div().text_sm().child(if value.is_empty() {
                "—".to_owned()
            } else {
                value.to_owned()
            })
        };

        let paste_tooltip = if cfg!(target_os = "macos") {
            "Paste cover image from clipboard (⌘V)"
        } else {
            "Paste cover image from clipboard (Ctrl+V)"
        };

        let cover_col = {
            let id_box = book_id.clone();
            let id_pick = book_id.clone();
            let id_paste = book_id.clone();
            let id_reset = book_id.clone();
            let id_gallery = book_id.clone();
            let id_crop = book_id.clone();

            div()
                .flex_shrink_0()
                .min_w(px(152.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    div()
                        .id("book-win-cover-box")
                        .rounded_md()
                        .border_1()
                        .border_color(colors.border)
                        .overflow_hidden()
                        .when(editable, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.border_color(colors.ring))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let id = id_box.clone();
                                    let _ = this.parent.update(cx, |app, cx| {
                                        app.pick_custom_cover_for_book(id, window, cx);
                                    });
                                }))
                        })
                        .child(
                            self.cover_view
                                .clone()
                                .cached(CachedBookCoverView::cache_style()),
                        ),
                )
                .when(editable, |view| {
                    view.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .child(
                                Button::new("book-win-pick-cover")
                                    .outline()
                                    .small()
                                    .compact()
                                    .label("Replace")
                                    .tooltip("Choose custom cover image")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let id = id_pick.clone();
                                        let _ = this.parent.update(cx, |app, cx| {
                                            app.pick_custom_cover_for_book(id, window, cx);
                                        });
                                    })),
                            )
                            .child(
                                Button::new("book-win-paste-cover")
                                    .outline()
                                    .small()
                                    .compact()
                                    .icon(I::Clipboard)
                                    .label("Paste")
                                    .tooltip(paste_tooltip)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let id = id_paste.clone();
                                        let _ = this.parent.update(cx, |app, cx| {
                                            app.paste_cover_for_book(&id, cx);
                                        });
                                    })),
                            )
                            .when(has_custom, |row| {
                                row.child(
                                    Button::new("book-win-reset-cover")
                                        .ghost()
                                        .small()
                                        .compact()
                                        .icon(I::X)
                                        .tooltip("Reset custom cover")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let id = id_reset.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.clear_custom_cover_for_book(&id, cx);
                                            });
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .child(
                                Button::new("book-win-cover-gallery")
                                    .outline()
                                    .small()
                                    .compact()
                                    .icon(I::Image)
                                    .label("Gallery")
                                    .tooltip("Browse online covers for this book")
                                    .disabled(!engine_ready)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if this.metadata_dirty {
                                            this.save_metadata(true, window, cx);
                                        }
                                        let id = id_gallery.clone();
                                        let _ = this.parent.update(cx, |app, cx| {
                                            app.open_metadata_match_modal(&id, true, cx);
                                        });
                                    })),
                            )
                            .when(has_cover, |row| {
                                row.child(
                                    Button::new("book-win-crop-cover")
                                        .outline()
                                        .small()
                                        .compact()
                                        .icon(I::Crop)
                                        .label("Crop 2:3")
                                        .tooltip("Center-crop cover to Kindle 2:3 aspect ratio")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let id = id_crop.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.crop_book_cover_to_kindle(&id, cx);
                                            });
                                        })),
                                )
                            }),
                    )
                })
        };

        SectionCard::new(
            "Metadata",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .flex()
                .flex_col()
                .child(
                    div()
                        .p_4()
                        .flex()
                        .items_center()
                        .gap_5()
                        .child(cover_col)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_3()
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label("Title"))
                                        .child(if editable {
                                            Input::new(&self.title_input).into_any_element()
                                        } else {
                                            readonly_value(&book.title).into_any_element()
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label("Author"))
                                        .child(if editable {
                                            Input::new(&self.author_input).into_any_element()
                                        } else {
                                            readonly_value(&book.author).into_any_element()
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .gap_3()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .child(field_label("Series"))
                                                .child(if editable {
                                                    Input::new(&self.series_input)
                                                        .into_any_element()
                                                } else {
                                                    readonly_value(&book.series).into_any_element()
                                                }),
                                        )
                                        .child(
                                            div()
                                                .w(px(76.))
                                                .flex_shrink_0()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .child(field_label("Vol #"))
                                                .child(if editable {
                                                    Input::new(&self.series_index_input)
                                                        .into_any_element()
                                                } else {
                                                    readonly_value(&book.series_index)
                                                        .into_any_element()
                                                }),
                                        ),
                                ),
                        ),
                )
                .child(
                    div()
                        .border_t_1()
                        .border_color(colors.border)
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .gap_3()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label("ISBN"))
                                        .child(if editable {
                                            Input::new(&self.isbn_input).into_any_element()
                                        } else {
                                            readonly_value(&book.isbn).into_any_element()
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(field_label("ASIN"))
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(if lookup_pending {
                                                            colors.muted_foreground
                                                        } else if is_ebok {
                                                            colors.success
                                                        } else if invalid_asin {
                                                            colors.warning
                                                        } else {
                                                            colors.muted_foreground
                                                        })
                                                        .child(if lookup_pending {
                                                            "Looking up…"
                                                        } else if is_ebok {
                                                            "Book · EBOK"
                                                        } else if invalid_asin {
                                                            "Need Kindle B… ASIN"
                                                        } else {
                                                            "Doc · PDOC"
                                                        }),
                                                ),
                                        )
                                        .child(if editable {
                                            Input::new(&self.asin_input).into_any_element()
                                        } else {
                                            readonly_value(&book.asin).into_any_element()
                                        }),
                                ),
                        )
                        .when(editable, |sec| {
                            let id_match = book_id.clone();
                            let id_lookup = book_id.clone();
                            let id_sidecar = book_id.clone();
                            sec.child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Button::new("book-win-match-meta")
                                            .outline()
                                            .small()
                                            .icon(I::Sparkles)
                                            .label("Match Metadata…")
                                            .tooltip("Search online sources to match metadata and covers")
                                            .disabled(!engine_ready)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if this.metadata_dirty {
                                                    this.save_metadata(true, window, cx);
                                                }
                                                let id = id_match.clone();
                                                let _ = this.parent.update(cx, |app, cx| {
                                                    app.open_metadata_match_modal(&id, false, cx);
                                                });
                                            })),
                                    )
                                    .child(
                                        Button::new("book-win-lookup")
                                            .outline()
                                            .small()
                                            .label(if lookup_pending {
                                                "Looking up…"
                                            } else {
                                                "Quick Lookup"
                                            })
                                            .disabled(lookup_pending || !engine_ready)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if this.metadata_dirty {
                                                    this.save_metadata(true, window, cx);
                                                }
                                                let id = id_lookup.clone();
                                                let _ = this.parent.update(cx, |app, cx| {
                                                    app.lookup_book_metadata(&id, cx);
                                                });
                                            })),
                                    )
                                    .child(
                                        Button::new("book-win-save-sidecar")
                                            .outline()
                                            .small()
                                            .icon(I::Save)
                                            .label("Save Sidecar")
                                            .tooltip(
                                                "Write metadata to ComicInfo.xml or metadata.opf next to source",
                                            )
                                            .disabled(!engine_ready)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if this.metadata_dirty {
                                                    this.save_metadata(true, window, cx);
                                                }
                                                let id = id_sidecar.clone();
                                                let _ = this.parent.update(cx, |app, cx| {
                                                    app.write_metadata_sidecar(&id, cx);
                                                });
                                            })),
                                    )
                                    .child(
                                        Button::new("book-win-amazon")
                                            .ghost()
                                            .small()
                                            .label("Find on Amazon")
                                            .on_click(cx.listener(|this, _, _, _| {
                                                let b = &this.snapshot.book;
                                                let url =
                                                    crate::engine::metadata::amazon_search_url(
                                                        &b.title, &b.author, &b.isbn,
                                                    );
                                                crate::platform::open_url(&url);
                                            })),
                                    ),
                            )
                        }),
                )
                .child(self.render_more_metadata_section(editable, cx)),
        )
        .into_any_element()
    }
}
