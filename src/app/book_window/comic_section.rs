use super::{BookDetailsWindow, SPLIT_MODES};
use crate::{
    app::components::{MutedText, SectionCard, SegmentedGroup, SettingRow},
    settings::ComicPanelMode,
};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, button::Button, switch::Switch,
    },
    prelude::FluentBuilder,
    *,
};

impl BookDetailsWindow {
    pub(super) fn render_comic_section(&self, editable: bool, cx: &Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let snap = &self.snapshot;
        let book = &snap.book;
        let engine_ready = snap.engine_ready;
        let any_active = snap.any_active;
        let default_panel_mode = snap.settings.panel_mode;
        let effective_panel = book.panel_mode.unwrap_or(default_panel_mode);
        let book_id = book.id.clone();

        let id_rtl = book_id.clone();
        let id_ltr = book_id.clone();
        let id_pv = book_id.clone();
        let id_pg = book_id.clone();
        let id_po = book_id.clone();
        let id_comp = book_id.clone();
        let id_prev = book_id.clone();

        let dir_pills = [
            Self::render_pill(
                "book-win-rtl",
                "Right to left",
                book.direction == "rtl",
                editable,
                Box::new(move |this, cx| {
                    this.snapshot.book.direction = "rtl".into();
                    let id = id_rtl.clone();
                    let _ = this.parent.update(cx, |app, cx| {
                        app.set_book_direction(&id, "rtl", cx);
                    });
                    cx.notify();
                }),
                cx,
            ),
            Self::render_pill(
                "book-win-ltr",
                "Left to right",
                book.direction == "ltr",
                editable,
                Box::new(move |this, cx| {
                    this.snapshot.book.direction = "ltr".into();
                    let id = id_ltr.clone();
                    let _ = this.parent.update(cx, |app, cx| {
                        app.set_book_direction(&id, "ltr", cx);
                    });
                    cx.notify();
                }),
                cx,
            ),
        ];

        let panel_pills = [
            Self::render_pill(
                "book-win-panel-virtual",
                "Virtual",
                effective_panel == ComicPanelMode::VirtualPanels,
                editable,
                Box::new(move |this, cx| {
                    this.snapshot.book.panel_mode = Some(ComicPanelMode::VirtualPanels);
                    let id = id_pv.clone();
                    let _ = this.parent.update(cx, |app, cx| {
                        app.set_book_panel_mode_for(&id, ComicPanelMode::VirtualPanels, cx);
                    });
                    cx.notify();
                }),
                cx,
            ),
            Self::render_pill(
                "book-win-panel-guided",
                "Guided",
                effective_panel == ComicPanelMode::GuidedView,
                editable,
                Box::new(move |this, cx| {
                    this.snapshot.book.panel_mode = Some(ComicPanelMode::GuidedView);
                    let id = id_pg.clone();
                    let _ = this.parent.update(cx, |app, cx| {
                        app.set_book_panel_mode_for(&id, ComicPanelMode::GuidedView, cx);
                    });
                    cx.notify();
                }),
                cx,
            ),
            Self::render_pill(
                "book-win-panel-off",
                "Off",
                effective_panel == ComicPanelMode::Off,
                editable,
                Box::new(move |this, cx| {
                    this.snapshot.book.panel_mode = Some(ComicPanelMode::Off);
                    let id = id_po.clone();
                    let _ = this.parent.update(cx, |app, cx| {
                        app.set_book_panel_mode_for(&id, ComicPanelMode::Off, cx);
                    });
                    cx.notify();
                }),
                cx,
            ),
        ];

        let trim_lead = book.trim_leading_pages;
        let trim_trail = book.trim_trailing_pages;
        let can_add_trim =
            book.pages == 0 || trim_lead.saturating_add(trim_trail) < book.pages.saturating_sub(1);
        let trim_subtitle = if book.pages > 0 {
            let kept = book
                .pages
                .saturating_sub(trim_lead.saturating_add(trim_trail))
                .max(1);
            if book.pages == 1 {
                "Keeping 1 of 1 page".to_owned()
            } else {
                format!("Keeping {kept} of {} pages", book.pages)
            }
        } else {
            "Skip leading or trailing credit pages".to_owned()
        };

        let trimmer_controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child("Skip first"),
                    )
                    .child(
                        Button::new("book-win-trim-lead-dec")
                            .outline()
                            .small()
                            .compact()
                            .icon(I::Minus)
                            .tooltip("Decrease skipped leading pages")
                            .disabled(!editable || trim_lead == 0)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_comic_trim(trim_lead.saturating_sub(1), trim_trail, cx);
                            })),
                    )
                    .child(
                        div()
                            .min_w(px(24.))
                            .text_center()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child(trim_lead.to_string()),
                    )
                    .child(
                        Button::new("book-win-trim-lead-inc")
                            .outline()
                            .small()
                            .compact()
                            .icon(I::Plus)
                            .tooltip("Increase skipped leading pages")
                            .disabled(!editable || !can_add_trim)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_comic_trim(trim_lead.saturating_add(1), trim_trail, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child("Skip last"),
                    )
                    .child(
                        Button::new("book-win-trim-trail-dec")
                            .outline()
                            .small()
                            .compact()
                            .icon(I::Minus)
                            .tooltip("Decrease skipped trailing pages")
                            .disabled(!editable || trim_trail == 0)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_comic_trim(trim_lead, trim_trail.saturating_sub(1), cx);
                            })),
                    )
                    .child(
                        div()
                            .min_w(px(24.))
                            .text_center()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child(trim_trail.to_string()),
                    )
                    .child(
                        Button::new("book-win-trim-trail-inc")
                            .outline()
                            .small()
                            .compact()
                            .icon(I::Plus)
                            .tooltip("Increase skipped trailing pages")
                            .disabled(!editable || !can_add_trim)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_comic_trim(trim_lead, trim_trail.saturating_add(1), cx);
                            })),
                    ),
            );

        let preview_row = SettingRow::new(
            "Page & panel preview",
            "Inspect cropped pages and Guided View panels",
            Button::new("book-win-preview")
                .outline()
                .small()
                .icon(I::Eye)
                .label("Preview")
                .disabled(!engine_ready)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let id = id_prev.clone();
                    let _ = this.parent.update(cx, |app, cx| {
                        app.open_comic_preview_window_for(&id, cx);
                    });
                })),
        );
        let preview_row = if editable {
            preview_row
        } else {
            preview_row.last()
        };

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(SectionCard::new(
                "Comic options",
                div()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .flex()
                    .flex_col()
                    .child(SettingRow::new(
                        "Reading direction",
                        "Page turn order on Kindle",
                        SegmentedGroup::new(dir_pills),
                    ))
                    .child(SettingRow::new(
                        "Panel view",
                        "How panels advance when tapping",
                        SegmentedGroup::new(panel_pills),
                    ))
                    .child(SettingRow::new(
                        "Smart compression",
                        "Optimize images for smaller files while keeping art sharp",
                        Switch::new("book-win-compression")
                            .checked(book.compress)
                            .disabled(!editable)
                            .color(colors.primary)
                            .accessibility_label("Smart compression")
                            .on_change(cx.listener(move |this, _, _, cx| {
                                this.snapshot.book.compress = !this.snapshot.book.compress;
                                let id = id_comp.clone();
                                let _ = this.parent.update(cx, |app, cx| {
                                    app.toggle_book_compression(&id, cx);
                                });
                                cx.notify();
                            })),
                    ))
                    .child(
                        div()
                            .p_4()
                            .border_b_1()
                            .border_color(colors.border)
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
                                            .child("Page trimmer"),
                                    )
                                    .child(MutedText::new(trim_subtitle)),
                            )
                            .child(trimmer_controls),
                    )
                    .child(preview_row)
                    .when(editable, |card| {
                        let split_buttons = SPLIT_MODES.into_iter().map(|(btn_id, label, mode)| {
                            let id_split = book_id.clone();
                            Button::new(btn_id)
                                .outline()
                                .small()
                                .compact()
                                .label(label)
                                .disabled(!engine_ready || any_active)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.flush_on_close(window, cx);
                                    let id = id_split.clone();
                                    let _ = this.parent.update(cx, |app, cx| {
                                        app.split_comic_volume(&id, mode, cx);
                                    });
                                }))
                        });
                        card.child(
                            div()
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
                                                .flex()
                                                .items_center()
                                                .gap_1p5()
                                                .child(
                                                    Icon::new(I::Scissors)
                                                        .size_3p5()
                                                        .text_color(colors.muted_foreground),
                                                )
                                                .child(
                                                    div()
                                                        .text_sm()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .child("Split volume"),
                                                ),
                                        )
                                        .child(MutedText::new(
                                            "Split large comic archives into separate CBZ parts without re-encoding",
                                        )),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_1p5()
                                        .children(split_buttons),
                                ),
                        )
                    }),
            ))
            .child(
                div()
                    .px_1()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child("Reading presets apply to reflowable text books (EPUB, MOBI, PDF, etc.)."),
            )
            .into_any_element()
    }
}
