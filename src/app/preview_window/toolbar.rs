use super::{ComicPreviewWindow, DEFAULT_GAMMA_PCT, GAMMA_STEP, shared};
use crate::{
    app::components::SegmentedGroup,
    settings::{
        ColorProfile, ComicSharpen, MAX_COMIC_GAMMA_PCT, MIN_COMIC_GAMMA_PCT, PreviewSoftProof,
    },
};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    prelude::FluentBuilder,
    *,
};

impl ComicPreviewWindow {
    pub(super) fn render_navigation_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.theme().colors;
        let can_prev = self.page_index > 0;
        let can_next = self.page_index + 1 < self.total_pages;
        let apply_filters = self.apply_filters;
        let show_panels = self.show_panel_boxes;

        div()
            .px_5()
            .py_3()
            .flex_shrink_0()
            .border_b_1()
            .border_color(colors.border)
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(shared::nav_page_button(
                        "preview-win-prev",
                        I::ChevronLeft,
                        "Prev",
                        Some("Previous page (←)"),
                        !can_prev,
                        |this: &mut Self, cx| {
                            this.request_page(
                                this.page_index.saturating_sub(1),
                                this.apply_filters,
                                this.show_panel_boxes,
                                cx,
                            );
                        },
                        cx,
                    ))
                    .child(div().px_2().child(shared::toolbar_label(
                        format!("Page {} of {}", self.page_index + 1, self.total_pages),
                        colors,
                    )))
                    .when_some(
                        self.apply_filters
                            .then_some(self.stitched_with_page)
                            .flatten(),
                        |bar, other_page| {
                            bar.child(
                                div()
                                    .px_2()
                                    .py(px(2.))
                                    .rounded_full()
                                    .bg(colors.success.opacity(0.14))
                                    .border_1()
                                    .border_color(colors.success.opacity(0.35))
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.success)
                                    .child(format!("Stitched with p. {}", other_page + 1)),
                            )
                        },
                    )
                    .child(shared::nav_page_button(
                        "preview-win-next",
                        I::ChevronRight,
                        "Next",
                        Some("Next page (→)"),
                        !can_next,
                        |this: &mut Self, cx| {
                            this.request_page(
                                this.page_index + 1,
                                this.apply_filters,
                                this.show_panel_boxes,
                                cx,
                            );
                        },
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(shared::toolbar_switch(
                        "preview-win-panels",
                        "Panels",
                        show_panels,
                        false,
                        "Show panel overlay boxes",
                        colors,
                        |this: &mut Self, cx| {
                            this.request_page(
                                this.page_index,
                                this.apply_filters,
                                !this.show_panel_boxes,
                                cx,
                            );
                        },
                        cx,
                    ))
                    .child(shared::toolbar_switch(
                        "preview-win-filters",
                        "Filters",
                        apply_filters,
                        false,
                        "Apply comic image filters",
                        colors,
                        |this: &mut Self, cx| {
                            this.request_page(
                                this.page_index,
                                !this.apply_filters,
                                this.show_panel_boxes,
                                cx,
                            );
                        },
                        cx,
                    )),
            )
    }

    pub(super) fn render_tools_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.theme().colors;
        let editable = self.editable;
        let sharpen = self.sharpen;
        let gamma_pct = self.gamma_pct;
        let clean_scans = self.clean_scans;
        let one_bit_bw = self.one_bit_bw;
        let four_bit_png = self.four_bit_png;
        let color_profile = self.color_profile;
        let soft_proof = self.soft_proof;
        let auto_stitch = self.auto_stitch_spreads;
        let page_index = self.page_index;
        let total_pages = self.total_pages;
        let trim_leading = self.trim_leading;
        let trim_trailing = self.trim_trailing;
        let has_trim = trim_leading > 0 || trim_trailing > 0;
        let candidate_trailing = total_pages.saturating_sub(1).saturating_sub(page_index);

        let trim_before_disabled = !editable
            || page_index == 0
            || page_index == trim_leading
            || page_index.saturating_add(trim_trailing) >= total_pages;
        let trim_after_disabled = !editable
            || page_index + 1 >= total_pages
            || candidate_trailing == trim_trailing
            || trim_leading.saturating_add(candidate_trailing) >= total_pages;

        let color_pills: Vec<_> = ColorProfile::all()
            .iter()
            .copied()
            .map(|profile| {
                shared::toolbar_pill(
                    SharedString::from(format!("preview-win-color-{}", profile.as_str())),
                    profile.label(),
                    color_profile == profile,
                    editable,
                    colors,
                    move |this: &mut Self, cx| this.set_color_profile(profile, cx),
                    cx,
                )
            })
            .collect();

        let proof_pills: Vec<_> = PreviewSoftProof::all()
            .iter()
            .copied()
            .map(|mode| {
                shared::toolbar_pill(
                    SharedString::from(format!("preview-win-proof-{}", mode.as_str())),
                    mode.label(),
                    soft_proof == mode,
                    true,
                    colors,
                    move |this: &mut Self, cx| this.set_soft_proof(mode, cx),
                    cx,
                )
            })
            .collect();

        let sharpen_pills: Vec<_> = ComicSharpen::all()
            .iter()
            .copied()
            .map(|mode| {
                shared::toolbar_pill(
                    SharedString::from(format!("preview-win-sharpen-{}", mode.as_str())),
                    mode.label(),
                    sharpen == mode,
                    editable,
                    colors,
                    move |this: &mut Self, cx| this.set_sharpen(mode, cx),
                    cx,
                )
            })
            .collect();

        let gamma_stepper = shared::toolbar_stepper(
            "preview-win-gamma-dec",
            "preview-win-gamma-reset",
            "preview-win-gamma-inc",
            format!("{gamma_pct}%"),
            px(44.),
            "Darker blacks & midtones (-10%)",
            "Reset gamma to 100%",
            "Brighter midtones (+10%)",
            !editable || gamma_pct <= MIN_COMIC_GAMMA_PCT,
            !editable,
            !editable || gamma_pct >= MAX_COMIC_GAMMA_PCT,
            |this: &mut Self, cx| {
                let next = this
                    .gamma_pct
                    .saturating_sub(GAMMA_STEP)
                    .max(MIN_COMIC_GAMMA_PCT);
                this.set_gamma(next, cx);
            },
            |this: &mut Self, cx| this.set_gamma(DEFAULT_GAMMA_PCT, cx),
            |this: &mut Self, cx| {
                let next = this
                    .gamma_pct
                    .saturating_add(GAMMA_STEP)
                    .min(MAX_COMIC_GAMMA_PCT);
                this.set_gamma(next, cx);
            },
            cx,
        );

        shared::tools_bar_shell(colors)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_4()
                    .child(shared::toolbar_labeled_control(
                        "Color",
                        SegmentedGroup::new(color_pills),
                        colors,
                    ))
                    .child(shared::toolbar_labeled_control(
                        "E-Ink Proof",
                        SegmentedGroup::new(proof_pills),
                        colors,
                    ))
                    .child(shared::toolbar_labeled_control(
                        "Sharpen",
                        SegmentedGroup::new(sharpen_pills),
                        colors,
                    ))
                    .child(shared::toolbar_labeled_control(
                        "Gamma",
                        gamma_stepper,
                        colors,
                    ))
                    .child(shared::toolbar_switch(
                        "preview-win-clean-scans",
                        "Clean scans",
                        clean_scans,
                        !editable,
                        "Clean comic scans (pure white paper & true blacks)",
                        colors,
                        |this: &mut Self, cx| {
                            let next = !this.clean_scans;
                            this.set_clean_scans(next, cx);
                        },
                        cx,
                    ))
                    .child(shared::toolbar_switch(
                        "preview-win-one-bit-bw",
                        "Force 1-bit",
                        one_bit_bw,
                        !editable,
                        "Force 1-bit B&W PNG on grayscale manga pages (overrides Smart compression)",
                        colors,
                        |this: &mut Self, cx| {
                            let next = !this.one_bit_bw;
                            this.set_one_bit_bw(next, cx);
                        },
                        cx,
                    ))
                    .child(shared::toolbar_switch(
                        "preview-win-four-bit-png",
                        "Force 4-bit",
                        four_bit_png,
                        !editable,
                        "Force lossless 4-bit 16-level E-Ink PNG on grayscale manga pages (overrides Smart compression)",
                        colors,
                        |this: &mut Self, cx| {
                            let next = !this.four_bit_png;
                            this.set_four_bit_png(next, cx);
                        },
                        cx,
                    ))
                    .child(shared::toolbar_switch(
                        "preview-win-auto-stitch",
                        "Auto-stitch",
                        auto_stitch,
                        !editable,
                        "Auto-stitch split double-page spreads",
                        colors,
                        |this: &mut Self, cx| {
                            let next = !this.auto_stitch_spreads;
                            this.set_auto_stitch_spreads(next, cx);
                        },
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("preview-win-set-cover")
                            .outline()
                            .small()
                            .icon(I::Image)
                            .label("Set as Cover")
                            .tooltip("Use this page as the book cover (cropped to 2:3)")
                            .disabled(!editable)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_current_page_as_cover(cx);
                            })),
                    )
                    .child(
                        Button::new("preview-win-trim-before")
                            .outline()
                            .small()
                            .icon(I::Scissors)
                            .label("Trim Before")
                            .tooltip("Skip all pages before this page during conversion")
                            .disabled(trim_before_disabled)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let next_leading = this.page_index;
                                let hint = if next_leading == 1 {
                                    "Trimmed first page".to_owned()
                                } else {
                                    format!("Trimmed first {next_leading} pages")
                                };
                                this.apply_trim(next_leading, this.trim_trailing, Some(hint), cx);
                            })),
                    )
                    .child(
                        Button::new("preview-win-trim-after")
                            .outline()
                            .small()
                            .icon(I::Scissors)
                            .label("Trim After")
                            .tooltip("Skip all pages after this page during conversion")
                            .disabled(trim_after_disabled)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let next_trailing = this
                                    .total_pages
                                    .saturating_sub(1)
                                    .saturating_sub(this.page_index);
                                let hint = if next_trailing == 1 {
                                    "Trimmed last page".to_owned()
                                } else {
                                    format!("Trimmed last {next_trailing} pages")
                                };
                                this.apply_trim(this.trim_leading, next_trailing, Some(hint), cx);
                            })),
                    )
                    .when(has_trim, |group| {
                        group.child(
                            Button::new("preview-win-reset-trim")
                                .ghost()
                                .small()
                                .icon(I::RotateCcw)
                                .label("Reset trim")
                                .tooltip("Keep all pages")
                                .disabled(!editable)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.apply_trim(0, 0, Some("Reset page trim".to_owned()), cx);
                                })),
                        )
                    }),
            )
    }
}
