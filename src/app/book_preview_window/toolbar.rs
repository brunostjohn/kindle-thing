use super::{
    BookPreviewWindow, DEFAULT_FONT_SCALE_PCT, FONT_SCALE_STEP, MAX_FONT_SCALE_PCT,
    MIN_FONT_SCALE_PCT,
};
use crate::{
    app::{components::SegmentedGroup, preview_window::shared},
    engine::{
        book_preview::BookPreviewContent,
        typography::{PreviewTheme, PreviewViewport},
    },
    settings::PdfMode,
};
use gpui_kit::{
    assets::IconName as I,
    component::{ActiveTheme as _, Sizable as _, button::Button, select::Select},
    prelude::FluentBuilder,
    *,
};

impl BookPreviewWindow {
    pub(super) fn render_nav_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.theme().colors;
        let loading = self.loading;
        let apply_processing = self.apply_processing;
        let section_index = self.section_index;
        let total_sections = self.total_sections.max(1);
        let pages_in_section = self.paginated_pages.len().max(1);
        let is_reflow = matches!(
            self.loaded_output.as_ref().map(|o| &o.content),
            Some(BookPreviewContent::Reflow { .. })
        );

        let prev_disabled = loading || (self.page_in_section == 0 && section_index == 0);
        let next_disabled = loading
            || ((if is_reflow {
                self.page_in_section + 1 >= pages_in_section
            } else {
                true
            }) && section_index + 1 >= total_sections);

        let indicator_label = match self.loaded_output.as_ref().map(|o| &o.content) {
            Some(BookPreviewContent::RasterPage { caption, .. }) => caption.clone(),
            Some(BookPreviewContent::Reflow { .. }) => {
                let p = self.page_in_section + 1;
                if total_sections > 1 {
                    let cover_offset =
                        usize::from(self.sections.first().is_some_and(|s| s.is_cover));
                    let ch_num = section_index.saturating_sub(cover_offset) + 1;
                    let ch_total = total_sections.saturating_sub(cover_offset).max(1);
                    format!("Page {p} of {pages_in_section} · Ch. {ch_num}/{ch_total}")
                } else {
                    format!("Page {p} of {pages_in_section}")
                }
            }
            None => "Loading…".to_owned(),
        };

        div()
            .px_5()
            .py_2p5()
            .flex_shrink_0()
            .border_b_1()
            .border_color(colors.border)
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(shared::nav_page_button(
                        "book-preview-prev",
                        I::ChevronLeft,
                        "Prev",
                        None,
                        prev_disabled,
                        |this: &mut Self, cx| this.go_prev_page(cx),
                        cx,
                    ))
                    .child(
                        div()
                            .px_2p5()
                            .child(shared::toolbar_label(indicator_label, colors)),
                    )
                    .child(shared::nav_page_button(
                        "book-preview-next",
                        I::ChevronRight,
                        "Next",
                        None,
                        next_disabled,
                        |this: &mut Self, cx| this.go_next_page(cx),
                        cx,
                    ))
                    .when(self.sections.len() > 1, |row| {
                        row.child(
                            div().ml_2().w(px(210.)).child(
                                Select::new(&self.chapter_select)
                                    .placeholder("Jump to chapter…")
                                    .search_placeholder("Search chapters…")
                                    .menu_width(px(280.))
                                    .accessibility_label("Chapter"),
                            ),
                        )
                    }),
            )
            .child(shared::toolbar_switch(
                "book-preview-processing",
                "Processed",
                apply_processing,
                false,
                "Apply book conversion processing",
                colors,
                |this: &mut Self, cx| {
                    let next = !this.apply_processing;
                    this.pending_open_at_last_page = false;
                    this.request_section(Some(this.section_index), next, cx);
                },
                cx,
            ))
    }

    pub(super) fn render_tools_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.theme().colors;
        let editable = self.editable;
        let is_pdf = self.is_pdf;
        let pdf_mode = self.pdf_mode;
        let is_print_replica = self
            .loaded_output
            .as_ref()
            .is_some_and(|o| o.is_pdf_print_replica || o.is_fixed_layout)
            || (is_pdf && pdf_mode == PdfMode::PrintReplica);
        let is_reflow = matches!(
            self.loaded_output.as_ref().map(|o| &o.content),
            Some(BookPreviewContent::Reflow { .. })
        );
        let viewport = self.viewport;
        let preview_theme = self.preview_theme;
        let font_scale_pct = self.font_scale_pct;

        let viewport_pills: Vec<_> = PreviewViewport::all()
            .iter()
            .copied()
            .map(|vp| {
                shared::toolbar_pill(
                    SharedString::from(format!("book-preview-vp-{}", vp.label())),
                    vp.label(),
                    viewport == vp,
                    true,
                    colors,
                    move |this: &mut Self, cx| {
                        if this.viewport != vp {
                            this.viewport = vp;
                            cx.notify();
                        }
                    },
                    cx,
                )
            })
            .collect();

        let theme_pills: Vec<_> = PreviewTheme::all()
            .iter()
            .copied()
            .map(|th| {
                let short = match th {
                    PreviewTheme::EInkLight => "Light",
                    PreviewTheme::EInkWarm => "Warm",
                    PreviewTheme::EInkDark => "Dark",
                };
                shared::toolbar_pill(
                    SharedString::from(format!("book-preview-theme-{short}")),
                    short,
                    preview_theme == th,
                    true,
                    colors,
                    move |this: &mut Self, cx| {
                        if this.preview_theme != th {
                            this.preview_theme = th;
                            cx.notify();
                        }
                    },
                    cx,
                )
            })
            .collect();

        let pdf_mode_pills: Vec<_> = [
            ("Print Replica", PdfMode::PrintReplica),
            ("Reflow", PdfMode::Reflow),
        ]
        .into_iter()
        .map(|(label, mode)| {
            shared::toolbar_pill(
                SharedString::from(format!("book-preview-pdf-{label}")),
                label,
                pdf_mode == mode,
                editable,
                colors,
                move |this: &mut Self, cx| {
                    if this.pdf_mode == mode {
                        return;
                    }
                    let book_id = this.book_id.clone();
                    let _ = this.parent.update(cx, |app, cx| {
                        app.set_book_pdf_mode(&book_id, Some(mode), cx);
                    });
                },
                cx,
            )
        })
        .collect();

        let font_stepper = shared::toolbar_stepper(
            "book-preview-font-dec",
            "book-preview-font-reset",
            "book-preview-font-inc",
            format!("{font_scale_pct}%"),
            px(42.),
            "Smaller text (-10%)",
            "Reset text size to 100%",
            "Larger text (+10%)",
            font_scale_pct <= MIN_FONT_SCALE_PCT,
            false,
            font_scale_pct >= MAX_FONT_SCALE_PCT,
            |this: &mut Self, cx| {
                this.font_scale_pct = this
                    .font_scale_pct
                    .saturating_sub(FONT_SCALE_STEP)
                    .max(MIN_FONT_SCALE_PCT);
                cx.notify();
            },
            |this: &mut Self, cx| {
                this.font_scale_pct = DEFAULT_FONT_SCALE_PCT;
                cx.notify();
            },
            |this: &mut Self, cx| {
                this.font_scale_pct = this
                    .font_scale_pct
                    .saturating_add(FONT_SCALE_STEP)
                    .min(MAX_FONT_SCALE_PCT);
                cx.notify();
            },
            cx,
        );

        shared::tools_bar_shell(colors)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .when(is_pdf, |row| {
                        row.child(shared::toolbar_labeled_control(
                            "PDF",
                            SegmentedGroup::new(pdf_mode_pills),
                            colors,
                        ))
                    })
                    .when(!is_print_replica, |row| {
                        let edit_preset_id = self.active_preset_id.clone();
                        let book_id_for_preset = self.book_id.clone();
                        row.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div().w(px(178.)).child(
                                        Select::new(&self.preset_select)
                                            .menu_width(px(240.))
                                            .disabled(!editable)
                                            .accessibility_label("Reading preset"),
                                    ),
                                )
                                .when(editable, |g| {
                                    g.child(
                                        Button::new("book-preview-edit-preset")
                                            .outline()
                                            .small()
                                            .icon(I::SlidersHorizontal)
                                            .tooltip(if edit_preset_id.is_some() {
                                                "Edit active reading preset"
                                            } else {
                                                "Create a reading preset for this book"
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let bid = book_id_for_preset.clone();
                                                let _ = this.parent.update(cx, |app, cx| {
                                                    app.open_live_typography_preview_for_book(
                                                        &bid, cx,
                                                    );
                                                });
                                            })),
                                    )
                                }),
                        )
                    })
                    .child(SegmentedGroup::new(viewport_pills)),
            )
            .when(is_reflow, |bar| {
                bar.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .child(SegmentedGroup::new(theme_pills))
                        .child(font_stepper),
                )
            })
    }
}
