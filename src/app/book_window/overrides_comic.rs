use super::{BookDetailsWindow, BoolOverrideSpec, GAMMA_STEP_PCT, spread_mode_label};
use crate::{
    app::components::{MutedText, SegmentedGroup, SettingRow},
    settings::{
        ColorProfile, ComicSharpen, MAX_COMIC_GAMMA_PCT, MIN_COMIC_GAMMA_PCT,
        SmartCompressionProfile, SpreadMode,
    },
};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    *,
};

impl BookDetailsWindow {
    pub(super) fn append_comic_overrides(
        &self,
        col: Div,
        editable: bool,
        cx: &Context<Self>,
    ) -> Div {
        let colors = cx.theme().colors;
        let snap = &self.snapshot;
        let overrides = &snap.book.overrides;

        let mut spread_pills = vec![Self::render_pill(
            "book-win-ovr-spread-global",
            "Global",
            overrides.spread_mode.is_none(),
            editable,
            Box::new(|this, cx| this.update_overrides(cx, |o| o.spread_mode = None)),
            cx,
        )];
        for (pid, mode, label) in [
            ("book-win-ovr-spread-keep", SpreadMode::Keep, "Keep"),
            ("book-win-ovr-spread-split", SpreadMode::Split, "Split"),
            ("book-win-ovr-spread-rotate", SpreadMode::Rotate, "Rotate"),
            ("book-win-ovr-spread-both", SpreadMode::Both, "Split + Full"),
        ] {
            spread_pills.push(Self::render_pill(
                pid,
                label,
                overrides.spread_mode == Some(mode),
                editable,
                Box::new(move |this, cx| this.update_overrides(cx, |o| o.spread_mode = Some(mode))),
                cx,
            ));
        }

        let mut comp_pills = vec![Self::render_pill(
            "book-win-ovr-comp-global",
            "Global",
            overrides.smart_compression_profile.is_none(),
            editable,
            Box::new(|this, cx| this.update_overrides(cx, |o| o.smart_compression_profile = None)),
            cx,
        )];
        for &p in SmartCompressionProfile::all() {
            let pid = match p {
                SmartCompressionProfile::Default => "book-win-ovr-comp-default",
                SmartCompressionProfile::Crisp => "book-win-ovr-comp-crisp",
                SmartCompressionProfile::Compact => "book-win-ovr-comp-compact",
            };
            comp_pills.push(Self::render_pill(
                pid,
                p.label(),
                overrides.smart_compression_profile == Some(p),
                editable,
                Box::new(move |this, cx| {
                    this.update_overrides(cx, |o| o.smart_compression_profile = Some(p))
                }),
                cx,
            ));
        }

        let mut color_pills = Vec::with_capacity(ColorProfile::all().len() + 1);
        color_pills.push(Self::render_pill(
            "book-win-ovr-color-global",
            "Global",
            overrides.color_profile.is_none(),
            editable,
            Box::new(|this, cx| this.update_overrides(cx, |o| o.color_profile = None)),
            cx,
        ));
        for &profile in ColorProfile::all() {
            let pid = match profile {
                ColorProfile::Auto => "book-win-ovr-color-auto",
                ColorProfile::Standard => "book-win-ovr-color-standard",
                ColorProfile::Vivid => "book-win-ovr-color-vivid",
                ColorProfile::Hyper => "book-win-ovr-color-hyper",
            };
            color_pills.push(Self::render_pill(
                pid,
                profile.label(),
                overrides.color_profile == Some(profile),
                editable,
                Box::new(move |this, cx| {
                    this.update_overrides(cx, |o| o.color_profile = Some(profile))
                }),
                cx,
            ));
        }

        let mut sharpen_pills = Vec::with_capacity(ComicSharpen::all().len() + 1);
        sharpen_pills.push(Self::render_pill(
            "book-win-ovr-sharp-global",
            "Global",
            overrides.comic_sharpen.is_none(),
            editable,
            Box::new(|this, cx| this.update_overrides(cx, |o| o.comic_sharpen = None)),
            cx,
        ));
        for &level in ComicSharpen::all() {
            let pid = match level {
                ComicSharpen::Off => "book-win-ovr-sharp-off",
                ComicSharpen::Subtle => "book-win-ovr-sharp-subtle",
                ComicSharpen::Medium => "book-win-ovr-sharp-medium",
                ComicSharpen::Crisp => "book-win-ovr-sharp-crisp",
            };
            sharpen_pills.push(Self::render_pill(
                pid,
                level.label(),
                overrides.comic_sharpen == Some(level),
                editable,
                Box::new(move |this, cx| {
                    this.update_overrides(cx, |o| o.comic_sharpen = Some(level))
                }),
                cx,
            ));
        }

        let global_gamma = snap
            .settings
            .comic_gamma_pct
            .clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT);
        let gamma_control = match overrides.comic_gamma_pct {
            None => Button::new("book-win-ovr-gamma-enable")
                .outline()
                .small()
                .label(format!("Global ({global_gamma}%)"))
                .tooltip("Click to override gamma for this comic")
                .disabled(!editable)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.update_overrides(cx, |o| {
                        o.comic_gamma_pct = Some(global_gamma);
                    });
                }))
                .into_any_element(),
            Some(raw_gamma) => {
                let gamma = raw_gamma.clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT);
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Button::new("book-win-ovr-gamma-dec")
                            .outline()
                            .small()
                            .compact()
                            .icon(I::Minus)
                            .tooltip("Darken midtones & line art")
                            .disabled(!editable || gamma <= MIN_COMIC_GAMMA_PCT)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let next = gamma
                                    .saturating_sub(GAMMA_STEP_PCT)
                                    .max(MIN_COMIC_GAMMA_PCT);
                                this.update_overrides(cx, |o| {
                                    o.comic_gamma_pct = Some(next);
                                });
                            })),
                    )
                    .child(
                        div()
                            .min_w(px(40.))
                            .text_center()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child(format!("{gamma}%")),
                    )
                    .child(
                        Button::new("book-win-ovr-gamma-inc")
                            .outline()
                            .small()
                            .compact()
                            .icon(I::Plus)
                            .tooltip("Lighten midtones & shading")
                            .disabled(!editable || gamma >= MAX_COMIC_GAMMA_PCT)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let next = gamma
                                    .saturating_add(GAMMA_STEP_PCT)
                                    .min(MAX_COMIC_GAMMA_PCT);
                                this.update_overrides(cx, |o| {
                                    o.comic_gamma_pct = Some(next);
                                });
                            })),
                    )
                    .child(
                        Button::new("book-win-ovr-gamma-reset")
                            .ghost()
                            .small()
                            .compact()
                            .icon(I::RotateCcw)
                            .label("Reset")
                            .tooltip("Revert to global gamma setting")
                            .disabled(!editable)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.update_overrides(cx, |o| {
                                    o.comic_gamma_pct = None;
                                });
                            })),
                    )
                    .into_any_element()
            }
        };

        let bool_specs = [
            BoolOverrideSpec {
                ids: [
                    "book-win-ovr-crop-def",
                    "book-win-ovr-crop-on",
                    "book-win-ovr-crop-off",
                ],
                title: "Margin cropping",
                description: None,
                global_val: snap.settings.crop_margins,
                current: overrides.crop_margins,
                last: false,
                setter: |o, v| o.crop_margins = v,
            },
            BoolOverrideSpec {
                ids: [
                    "book-win-ovr-slice-def",
                    "book-win-ovr-slice-on",
                    "book-win-ovr-slice-off",
                ],
                title: "Webtoon strip slicing",
                description: None,
                global_val: snap.settings.slice_webtoons,
                current: overrides.slice_webtoons,
                last: false,
                setter: |o, v| o.slice_webtoons = v,
            },
            BoolOverrideSpec {
                ids: [
                    "book-win-ovr-rainbow-def",
                    "book-win-ovr-rainbow-on",
                    "book-win-ovr-rainbow-off",
                ],
                title: "Colorsoft rainbow eraser",
                description: None,
                global_val: snap.settings.rainbow_eraser,
                current: overrides.rainbow_eraser,
                last: false,
                setter: |o, v| o.rainbow_eraser = v,
            },
            BoolOverrideSpec {
                ids: [
                    "book-win-ovr-clean-scans-def",
                    "book-win-ovr-clean-scans-on",
                    "book-win-ovr-clean-scans-off",
                ],
                title: "Clean scans",
                description: Some("Pure white paper & true black ink"),
                global_val: snap.settings.clean_scans,
                current: overrides.clean_scans,
                last: false,
                setter: |o, v| o.clean_scans = v,
            },
            BoolOverrideSpec {
                ids: [
                    "book-win-ovr-smart-bw-def",
                    "book-win-ovr-smart-bw-on",
                    "book-win-ovr-smart-bw-off",
                ],
                title: "Smart compression",
                description: Some(
                    "Auto 1/2/4-bit & color PLTE PNG or adaptive Trellis JPEG per page",
                ),
                global_val: snap.settings.smart_bw_compression,
                current: overrides.smart_bw_compression,
                last: false,
                setter: |o, v| o.smart_bw_compression = v,
            },
            BoolOverrideSpec {
                ids: [
                    "book-win-ovr-one-bit-bw-def",
                    "book-win-ovr-one-bit-bw-on",
                    "book-win-ovr-one-bit-bw-off",
                ],
                title: "Force 1-bit B&W PNG",
                description: Some(
                    "Override Smart compression to force 1-bit PNG on B&W pages (~60–70% smaller; keeps color & covers)",
                ),
                global_val: snap.settings.one_bit_bw,
                current: overrides.one_bit_bw,
                last: false,
                setter: |o, v| o.one_bit_bw = v,
            },
            BoolOverrideSpec {
                ids: [
                    "book-win-ovr-four-bit-png-def",
                    "book-win-ovr-four-bit-png-on",
                    "book-win-ovr-four-bit-png-off",
                ],
                title: "Force 4-bit E-Ink PNG",
                description: Some(
                    "Override Smart compression to force 16-level E-Ink PNG on B&W pages (zero speech-bubble ringing)",
                ),
                global_val: snap.settings.four_bit_png,
                current: overrides.four_bit_png,
                last: false,
                setter: |o, v| o.four_bit_png = v,
            },
            BoolOverrideSpec {
                ids: [
                    "book-win-ovr-clarity-def",
                    "book-win-ovr-clarity-on",
                    "book-win-ovr-clarity-off",
                ],
                title: "Mid-radius Clarity",
                description: Some("Subtle local contrast on covers and color/shaded art"),
                global_val: snap.settings.local_contrast,
                current: overrides.local_contrast,
                last: false,
                setter: |o, v| o.local_contrast = v,
            },
            BoolOverrideSpec {
                ids: [
                    "book-win-ovr-deskew-def",
                    "book-win-ovr-deskew-on",
                    "book-win-ovr-deskew-off",
                ],
                title: "Auto-deskew scans",
                description: Some("Straighten crooked physical scans (±0.35°–3°)"),
                global_val: snap.settings.auto_deskew,
                current: overrides.auto_deskew,
                last: false,
                setter: |o, v| o.auto_deskew = v,
            },
            BoolOverrideSpec {
                ids: [
                    "book-win-ovr-auto-stitch-def",
                    "book-win-ovr-auto-stitch-on",
                    "book-win-ovr-auto-stitch-off",
                ],
                title: "Auto-stitch split spreads",
                description: Some(
                    "Join consecutive single pages into seamless spreads when seam continuity matches",
                ),
                global_val: snap.settings.auto_stitch_spreads,
                current: overrides.auto_stitch_spreads,
                last: false,
                setter: |o, v| o.auto_stitch_spreads = v,
            },
            BoolOverrideSpec {
                ids: [
                    "book-win-ovr-facing-def",
                    "book-win-ovr-facing-on",
                    "book-win-ovr-facing-off",
                ],
                title: "Facing spreads",
                description: None,
                global_val: snap.settings.facing_pages,
                current: overrides.facing_pages,
                last: false,
                setter: |o, v| o.facing_pages = v,
            },
            BoolOverrideSpec {
                ids: [
                    "book-win-ovr-scroll-def",
                    "book-win-ovr-scroll-on",
                    "book-win-ovr-scroll-off",
                ],
                title: "Webtoon scroll",
                description: None,
                global_val: snap.settings.webtoon_scroll,
                current: overrides.webtoon_scroll,
                last: false,
                setter: |o, v| o.webtoon_scroll = v,
            },
            BoolOverrideSpec {
                ids: [
                    "book-win-ovr-hdv-def",
                    "book-win-ovr-hdv-on",
                    "book-win-ovr-hdv-off",
                ],
                title: "HDV tiled images",
                description: None,
                global_val: snap.settings.hdv_tiles,
                current: overrides.hdv_tiles,
                last: false,
                setter: |o, v| o.hdv_tiles = v,
            },
            BoolOverrideSpec {
                ids: [
                    "book-win-ovr-thumbs-def",
                    "book-win-ovr-thumbs-on",
                    "book-win-ovr-thumbs-off",
                ],
                title: "Page thumbnails",
                description: None,
                global_val: snap.settings.thumbnails,
                current: overrides.thumbnails,
                last: false,
                setter: |o, v| o.thumbnails = v,
            },
            BoolOverrideSpec {
                ids: [
                    "book-win-ovr-contrast-def",
                    "book-win-ovr-contrast-on",
                    "book-win-ovr-contrast-off",
                ],
                title: "Auto-contrast",
                description: None,
                global_val: snap.settings.auto_contrast,
                current: overrides.auto_contrast,
                last: true,
                setter: |o, v| o.auto_contrast = v,
            },
        ];

        col.child(SettingRow::new(
            "Double-page spreads",
            format!(
                "Global default: {}",
                spread_mode_label(snap.settings.spread_mode)
            ),
            SegmentedGroup::new(spread_pills),
        ))
        .child(SettingRow::new(
            "Compression profile",
            format!(
                "Global default: {}",
                snap.settings.smart_compression_profile.label()
            ),
            SegmentedGroup::new(comp_pills),
        ))
        .child(SettingRow::new(
            "Kaleido 3 color profile",
            format!("Global default: {}", snap.settings.color_profile.label()),
            SegmentedGroup::new(color_pills),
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
                                .child("Sharpening"),
                        )
                        .child(MutedText::new(format!(
                            "Global default: {}",
                            snap.settings.comic_sharpen.label()
                        ))),
                )
                .child(SegmentedGroup::new(sharpen_pills).wrap()),
        )
        .child(SettingRow::new(
            "Gamma / black level",
            format!("Global default: {global_gamma}%"),
            gamma_control,
        ))
        .children(
            bool_specs
                .into_iter()
                .map(|spec| Self::render_bool_override_row(spec, editable, cx)),
        )
    }
}
