use super::{BookDetailsWindow, MAX_TOC_ENTRIES};
use crate::{
    app::components::{MutedText, SectionCard, SegmentedGroup},
    model::Status,
    settings::{PdfMode, SavedTypographyPreset},
};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    prelude::FluentBuilder,
    *,
};

impl BookDetailsWindow {
    pub(super) fn render_pdf_mode_section(&self, editable: bool, cx: &Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let snap = &self.snapshot;
        let book = &snap.book;
        let overrides = &book.overrides;
        let effective = book.effective_pdf_mode(&snap.settings);

        let is_auto = overrides.pdf_mode.is_none() && overrides.pdf_reflow.is_none();
        let is_comic_mode = overrides.pdf_mode == Some(PdfMode::Comic);
        let is_print_replica = overrides.pdf_mode == Some(PdfMode::PrintReplica)
            || (overrides.pdf_mode.is_none() && overrides.pdf_reflow == Some(false));
        let is_reflow = overrides.pdf_mode == Some(PdfMode::Reflow)
            || (overrides.pdf_mode.is_none() && overrides.pdf_reflow == Some(true));

        let subtitle = if is_auto {
            if book.pdf_detected_comic && snap.settings.auto_detect_pdf_comics {
                "Auto-detected as Comic · switch anytime".to_owned()
            } else if book.pdf_detected_comic {
                format!(
                    "Using global default: {} (comic auto-detect is off)",
                    effective.label()
                )
            } else {
                format!(
                    "Using global default: {} · switch anytime",
                    effective.label()
                )
            }
        } else {
            match effective {
                PdfMode::Comic => {
                    "Treating PDF pages as comic panels with crop, cleanup & preview".to_owned()
                }
                PdfMode::PrintReplica => {
                    "Fixed-layout Print Replica preserving original PDF pages".to_owned()
                }
                PdfMode::Reflow => "Extracting text & chapters into reflowable KFX".to_owned(),
            }
        };

        let pdf_pills = [
            Self::render_pill(
                "book-win-pdf-mode-auto",
                "Auto",
                is_auto,
                editable,
                Box::new(|this, cx| this.set_pdf_mode(None, cx)),
                cx,
            ),
            Self::render_pill(
                "book-win-pdf-mode-comic",
                PdfMode::Comic.label(),
                is_comic_mode,
                editable,
                Box::new(|this, cx| this.set_pdf_mode(Some(PdfMode::Comic), cx)),
                cx,
            ),
            Self::render_pill(
                "book-win-pdf-mode-replica",
                PdfMode::PrintReplica.label(),
                is_print_replica,
                editable,
                Box::new(|this, cx| this.set_pdf_mode(Some(PdfMode::PrintReplica), cx)),
                cx,
            ),
            Self::render_pill(
                "book-win-pdf-mode-reflow",
                PdfMode::Reflow.label(),
                is_reflow,
                editable,
                Box::new(|this, cx| this.set_pdf_mode(Some(PdfMode::Reflow), cx)),
                cx,
            ),
        ];

        SectionCard::new(
            "PDF conversion",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .p_4()
                .flex()
                .flex_col()
                .gap_2p5()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child("PDF mode"),
                        )
                        .child(MutedText::new(subtitle)),
                )
                .child(SegmentedGroup::new(pdf_pills).wrap()),
        )
        .into_any_element()
    }

    pub(super) fn render_reading_preset_section(
        &self,
        editable: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let snap = &self.snapshot;
        let book = &snap.book;
        let engine_ready = snap.engine_ready;
        let book_id = book.id.clone();
        let assigned_preset = book
            .typography_preset_id
            .as_deref()
            .and_then(|pid| snap.settings.preset_by_id(pid));

        let preset_label = assigned_preset
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "None (Publisher defaults)".to_owned());
        let preset_summary = assigned_preset
            .map(SavedTypographyPreset::summary)
            .unwrap_or_else(|| "Preserves the book's original stylesheet unchanged.".to_owned());
        let edit_preset_id = assigned_preset.map(|p| p.id.clone());
        let book_id_for_new = book_id.clone();
        let book_id_for_preview = book_id;

        SectionCard::new(
            "Reading preset",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .p_4()
                .flex()
                .flex_col()
                .gap_2p5()
                .when(editable, |col| {
                    let id_preview = book_id_for_preview.clone();
                    col.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("book-win-preset-select")
                                    .flex_1()
                                    .min_w_0()
                                    .h_8()
                                    .px_3()
                                    .rounded(cx.theme().radius)
                                    .border_1()
                                    .border_color(colors.border)
                                    .bg(colors.background)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(colors.secondary_hover))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                                            this.show_preset_menu(ev.position, window, cx);
                                        }),
                                    )
                                    .child(div().text_sm().truncate().child(preset_label.clone()))
                                    .child(
                                        Icon::new(I::ChevronDown)
                                            .size_4()
                                            .text_color(colors.muted_foreground),
                                    ),
                            )
                            .when_some(edit_preset_id, |row, pid| {
                                row.child(
                                    Button::new("book-win-edit-preset")
                                        .outline()
                                        .icon(I::Pencil)
                                        .label("Edit")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let pid = pid.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.open_preset_editor_window(
                                                    Some(pid),
                                                    None,
                                                    cx,
                                                );
                                            });
                                        })),
                                )
                            })
                            .when(assigned_preset.is_none(), |row| {
                                row.child(
                                    Button::new("book-win-create-preset")
                                        .outline()
                                        .icon(I::Plus)
                                        .label("New preset")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let bid = book_id_for_new.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.open_preset_editor_window(None, Some(bid), cx);
                                            });
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(div().flex_1().min_w_0().child(MutedText::new(preset_summary)))
                            .child(
                                div().flex_shrink_0().child(
                                    Button::new("book-win-live-preview")
                                        .outline()
                                        .small()
                                        .icon(I::Eye)
                                        .label("Preview")
                                        .tooltip("Preview this book page-by-page with your conversion settings applied")
                                        .disabled(!engine_ready)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let id = id_preview.clone();
                                            let _ = this.parent.update(cx, |app, cx| {
                                                app.open_book_preview_window_for(&id, cx);
                                            });
                                        })),
                                ),
                            ),
                    )
                })
                .when(!editable, |col| {
                    let id_preview_ro = book_id_for_preview;
                    col.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(div().text_sm().child(preset_label))
                                    .when(book.status == Status::Complete, |c| {
                                        c.child(MutedText::new(
                                            "Queue again to change metadata or assign a different preset.",
                                        ))
                                    }),
                            )
                            .child(
                                Button::new("book-win-live-preview-ro")
                                    .outline()
                                    .small()
                                    .icon(I::Eye)
                                    .label("Preview")
                                    .tooltip("Preview this book page-by-page with your conversion settings applied")
                                    .disabled(!engine_ready)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let id = id_preview_ro.clone();
                                        let _ = this.parent.update(cx, |app, cx| {
                                            app.open_book_preview_window_for(&id, cx);
                                        });
                                    })),
                            ),
                    )
                }),
        )
        .into_any_element()
    }

    pub(super) fn render_toc_section(&self, cx: &Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let snap = &self.snapshot;
        let book_id = snap.book.id.clone();
        let toc_loaded = snap.toc_loaded;
        let toc_loading = snap.toc_loading;
        let total_entries = snap.toc.len();

        let header_caption = if toc_loading {
            "Loading table of contents…".to_owned()
        } else if toc_loaded {
            match total_entries {
                0 => "No chapters found".to_owned(),
                1 => "1 chapter".to_owned(),
                n => format!("{n} chapters"),
            }
        } else {
            "Inspect EPUB chapters and nesting".to_owned()
        };

        SectionCard::new(
            "Table of Contents",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .flex()
                .flex_col()
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .id("book-win-toc-header")
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .when(toc_loaded && !snap.toc.is_empty(), |el| {
                                    el.cursor_pointer().on_click(cx.listener(|this, _, _, cx| {
                                        this.toc_open = !this.toc_open;
                                        cx.notify();
                                    }))
                                })
                                .child(
                                    Icon::new(if toc_loaded && !snap.toc.is_empty() {
                                        if self.toc_open {
                                            I::ChevronDown
                                        } else {
                                            I::ChevronRight
                                        }
                                    } else {
                                        I::List
                                    })
                                    .size_4()
                                    .text_color(colors.muted_foreground),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .truncate()
                                        .child(header_caption),
                                ),
                        )
                        .when(!toc_loaded && !toc_loading, |row| {
                            let id_toc = book_id.clone();
                            row.child(
                                Button::new("book-win-load-toc")
                                    .outline()
                                    .small()
                                    .icon(I::List)
                                    .label("Load TOC")
                                    .disabled(!snap.engine_ready)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.toc_open = true;
                                        this.snapshot.toc_loading = true;
                                        let id = id_toc.clone();
                                        let _ = this.parent.update(cx, |app, cx| {
                                            app.inspect_book_toc(&id, cx);
                                        });
                                        cx.notify();
                                    })),
                            )
                        })
                        .when(toc_loaded && !snap.toc.is_empty(), |row| {
                            row.child(
                                Button::new("book-win-toggle-toc")
                                    .ghost()
                                    .small()
                                    .compact()
                                    .icon(if self.toc_open {
                                        I::ChevronDown
                                    } else {
                                        I::ChevronRight
                                    })
                                    .label(if self.toc_open { "Hide" } else { "Show" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toc_open = !this.toc_open;
                                        cx.notify();
                                    })),
                            )
                        }),
                )
                .when(self.toc_open && toc_loaded, |card| {
                    card.child(
                        div()
                            .border_t_1()
                            .border_color(colors.border)
                            .px_4()
                            .py_3()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .when(snap.toc.is_empty(), |list| {
                                list.child(MutedText::new("No Table of Contents entries found."))
                            })
                            .when(!snap.toc.is_empty(), |list| {
                                list.children(snap.toc.iter().take(MAX_TOC_ENTRIES).map(|entry| {
                                    let indent = px((entry.depth.min(4) as f32) * 14.0);
                                    let label = if entry.title.trim().is_empty() {
                                        entry.href.clone()
                                    } else {
                                        entry.title.clone()
                                    };
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .pl(indent)
                                        .py_0p5()
                                        .child(
                                            div()
                                                .text_xs()
                                                .truncate()
                                                .text_color(if entry.depth == 0 {
                                                    colors.foreground
                                                } else {
                                                    colors.muted_foreground
                                                })
                                                .when(entry.depth == 0, |el| {
                                                    el.font_weight(FontWeight::MEDIUM)
                                                })
                                                .child(label),
                                        )
                                }))
                                .when(total_entries > MAX_TOC_ENTRIES, |list| {
                                    list.child(
                                        div()
                                            .pt_1()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .child(format!(
                                                "Showing first {MAX_TOC_ENTRIES} of {total_entries} entries"
                                            )),
                                    )
                                })
                            }),
                    )
                }),
        )
        .into_any_element()
    }
}
