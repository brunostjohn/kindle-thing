use super::super::components::{SectionCard, SegmentedGroup, SettingRow};
use super::super::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, switch::Switch, *},
};

impl KindleThing {
    #[allow(clippy::too_many_arguments)]
    fn setting_toggle_row(
        &self,
        id: &'static str,
        title: &'static str,
        description: &'static str,
        enabled: bool,
        last: bool,
        on_toggle: fn(&mut KindleThing, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> SettingRow {
        let colors = cx.theme().colors;
        let busy = self.active.is_some();
        let row = SettingRow::new(
            title,
            description,
            Switch::new(id)
                .checked(enabled)
                .disabled(busy)
                .color(colors.primary)
                .accessibility_label(title)
                .on_change(cx.listener(move |this, _, _, cx| on_toggle(this, cx))),
        );
        if last { row.last() } else { row }
    }

    pub(super) fn settings_comic_processing_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let busy = self.active.is_some();
        let spread_option = |id: &'static str, label: &'static str, mode: SpreadMode| {
            let active = self.settings.spread_mode == mode;
            div()
                .id(id)
                .h(px(26.))
                .px_3()
                .rounded(px(5.))
                .flex()
                .items_center()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .when(!busy, |el| el.cursor_pointer())
                .when(active, |el| {
                    el.bg(colors.background).text_color(colors.foreground)
                })
                .when(!active, |el| {
                    el.text_color(colors.muted_foreground).when(!busy, |el| {
                        el.hover(move |s| s.text_color(colors.foreground))
                    })
                })
                .when(!busy, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| this.set_spread_mode(mode, cx)))
                })
                .child(label)
        };
        let sharpen_pills: Vec<_> = ComicSharpen::all()
            .iter()
            .copied()
            .map(|sharpen| {
                let active = self.settings.comic_sharpen == sharpen;
                div()
                    .id(SharedString::from(format!(
                        "setting-sharpen-{}",
                        sharpen.as_str()
                    )))
                    .h(px(26.))
                    .px_3()
                    .rounded(px(5.))
                    .flex()
                    .items_center()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .when(!busy, |el| el.cursor_pointer())
                    .when(active, |el| {
                        el.bg(colors.background).text_color(colors.foreground)
                    })
                    .when(!active, |el| {
                        el.text_color(colors.muted_foreground).when(!busy, |el| {
                            el.hover(move |s| s.text_color(colors.foreground))
                        })
                    })
                    .when(!busy, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.set_comic_sharpen(sharpen, cx);
                        }))
                    })
                    .child(sharpen.label())
            })
            .collect();
        let gamma_pct = self.settings.comic_gamma_pct;
        let gamma_stepper = div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                Button::new("setting-gamma-dec")
                    .outline()
                    .small()
                    .icon(I::Minus)
                    .tooltip("Darker blacks & midtones (-10%)")
                    .disabled(busy || gamma_pct <= MIN_COMIC_GAMMA_PCT)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let next = this
                            .settings
                            .comic_gamma_pct
                            .saturating_sub(10)
                            .max(MIN_COMIC_GAMMA_PCT);
                        this.set_comic_gamma_pct(next, cx);
                    })),
            )
            .child(
                Button::new("setting-gamma-reset")
                    .ghost()
                    .small()
                    .compact()
                    .min_w(px(48.))
                    .label(format!("{gamma_pct}%"))
                    .tooltip("Reset gamma to 100%")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_comic_gamma_pct(100, cx);
                    })),
            )
            .child(
                Button::new("setting-gamma-inc")
                    .outline()
                    .small()
                    .icon(I::Plus)
                    .tooltip("Brighter midtones (+10%)")
                    .disabled(busy || gamma_pct >= MAX_COMIC_GAMMA_PCT)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let next = this
                            .settings
                            .comic_gamma_pct
                            .saturating_add(10)
                            .min(MAX_COMIC_GAMMA_PCT);
                        this.set_comic_gamma_pct(next, cx);
                    })),
            );
        SectionCard::new(
            "Comic & manga image processing",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .flex()
                .flex_col()
                .child(SettingRow::new(
                    "Double-page spreads",
                    "How wide two-page spreads are handled",
                    SegmentedGroup::new([
                        spread_option("spread-keep", "Keep", SpreadMode::Keep),
                        spread_option("spread-split", "Split", SpreadMode::Split),
                        spread_option("spread-rotate", "Rotate", SpreadMode::Rotate),
                    ]),
                ))
                .child(self.setting_toggle_row(
                    "setting-auto-stitch-spreads",
                    "Auto-stitch split spreads",
                    "Detect consecutive manga/comic pages that form one double-page spread and stitch them seamlessly (respects covers & chapter boundaries)",
                    self.settings.auto_stitch_spreads,
                    false,
                    KindleThing::toggle_auto_stitch_spreads,
                    cx,
                ))
                .child(self.setting_toggle_row(
                    "setting-crop-margins",
                    "Margin cropping",
                    "Trim empty outer borders on comic and manga pages",
                    self.settings.crop_margins,
                    false,
                    KindleThing::toggle_crop_margins,
                    cx,
                ))
                .child(self.setting_toggle_row(
                    "setting-slice-webtoons",
                    "Webtoon strip slicing",
                    "Slice tall vertical strips at horizontal panel gutters",
                    self.settings.slice_webtoons,
                    false,
                    KindleThing::toggle_slice_webtoons,
                    cx,
                ))
                .child(self.setting_toggle_row(
                    "setting-rainbow-eraser",
                    "Colorsoft rainbow eraser",
                    "Reduce diagonal halftone moiré on color e-ink screens",
                    self.settings.rainbow_eraser,
                    false,
                    KindleThing::toggle_rainbow_eraser,
                    cx,
                ))
                .child(self.setting_toggle_row(
                    "setting-clean-scans",
                    "Clean scans",
                    "Turn off-white or yellowed paper pure white and washed-out blacks true black",
                    self.settings.clean_scans,
                    false,
                    KindleThing::toggle_clean_scans,
                    cx,
                ))
                .child(self.setting_toggle_row(
                    "setting-one-bit-bw",
                    "1-bit B&W manga compression",
                    "Encode B&W and grayscale manga pages as Atkinson-dithered 1-bit PNG (~60–70% smaller); preserves covers, color pages, and continuous-tone shading",
                    self.settings.one_bit_bw,
                    false,
                    KindleThing::toggle_one_bit_bw,
                    cx,
                ))
                .child(SettingRow::new(
                    "Page sharpening",
                    "Unsharp mask after resizing for crisp E-Ink line art",
                    SegmentedGroup::new(sharpen_pills),
                ))
                .child(
                    SettingRow::new(
                        "Gamma & black level",
                        "Darken or lighten midtones and line art (100% = neutral)",
                        gamma_stepper,
                    )
                    .last(),
                ),
        )
        .into_any_element()
    }

    pub(super) fn settings_comic_layout_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let busy = self.active.is_some();
        let panel_option = |id: &'static str, mode: ComicPanelMode| {
            let active = self.settings.panel_mode == mode;
            div()
                .id(id)
                .h(px(26.))
                .px_3()
                .rounded(px(5.))
                .flex()
                .items_center()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .when(!busy, |el| el.cursor_pointer())
                .when(active, |el| {
                    el.bg(colors.background).text_color(colors.foreground)
                })
                .when(!active, |el| {
                    el.text_color(colors.muted_foreground).when(!busy, |el| {
                        el.hover(move |s| s.text_color(colors.foreground))
                    })
                })
                .when(!busy, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| this.set_panel_mode(mode, cx)))
                })
                .child(mode.label())
        };
        SectionCard::new(
            "Comic & manga KFX layout",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .flex()
                .flex_col()
                .child(SettingRow::new(
                    "Panel navigation",
                    "Virtual Panels (Kindle Manga) or auto-detected Guided View",
                    SegmentedGroup::new([
                        panel_option("panel-virtual", ComicPanelMode::VirtualPanels),
                        panel_option("panel-guided", ComicPanelMode::GuidedView),
                        panel_option("panel-off", ComicPanelMode::Off),
                    ]),
                ))
                .child(self.setting_toggle_row(
                    "setting-facing-pages",
                    "Dynamic landscape facing spreads",
                    "Show 1 page in portrait and 2-page spreads in landscape on Kindle",
                    self.settings.facing_pages,
                    false,
                    KindleThing::toggle_facing_pages,
                    cx,
                ))
                .child(self.setting_toggle_row(
                    "setting-webtoon-scroll",
                    "Native webtoon continuous scroll",
                    "Use Kindle vertical scroll mode instead of slicing tall strips",
                    self.settings.webtoon_scroll,
                    false,
                    KindleThing::toggle_webtoon_scroll,
                    cx,
                ))
                .child(self.setting_toggle_row(
                    "setting-hdv-tiles",
                    "HDV tiled high-res images",
                    "Split >1920px comic pages into high-resolution 512px HDV tiles for sharper zoom",
                    self.settings.hdv_tiles,
                    false,
                    KindleThing::toggle_hdv_tiles,
                    cx,
                ))
                .child(self.setting_toggle_row(
                    "setting-thumbnails",
                    "Page thumbnail scrubber",
                    "Embed page thumbnails for Kindle's quick scrubber bar",
                    self.settings.thumbnails,
                    false,
                    KindleThing::toggle_thumbnails,
                    cx,
                ))
                .child(self.setting_toggle_row(
                    "setting-auto-contrast",
                    "Auto-contrast hint",
                    "Ask Kindle to automatically boost comic page contrast",
                    self.settings.auto_contrast,
                    true,
                    KindleThing::toggle_auto_contrast,
                    cx,
                )),
        )
        .into_any_element()
    }

    pub(super) fn settings_books_pdf_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let busy = self.active.is_some();
        let ww_diff_pills: Vec<_> = (MIN_WORDWISE_DIFFICULTY..=MAX_WORDWISE_DIFFICULTY)
            .map(|level| {
                let active = self.settings.wordwise_difficulty == level;
                div()
                    .id(SharedString::from(format!("setting-ww-diff-{level}")))
                    .h(px(26.))
                    .px_2p5()
                    .rounded(px(5.))
                    .flex()
                    .items_center()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .when(!busy, |el| el.cursor_pointer())
                    .when(active, |el| {
                        el.bg(colors.background).text_color(colors.foreground)
                    })
                    .when(!active, |el| {
                        el.text_color(colors.muted_foreground).when(!busy, |el| {
                            el.hover(move |s| s.text_color(colors.foreground))
                        })
                    })
                    .when(!busy, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.set_wordwise_difficulty(level, cx);
                        }))
                    })
                    .child(level.to_string())
            })
            .collect();
        SectionCard::new(
            "Books, sidecars & PDF",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .flex()
                .flex_col()
                .child(self.setting_toggle_row(
                    "setting-generate-xray",
                    "Offline X-Ray (.asc)",
                    "Generate local character & term index sidecars for reflowable books with an ASIN (works fully offline on Kindle)",
                    self.settings.generate_xray,
                    false,
                    KindleThing::toggle_generate_xray,
                    cx,
                ))
                .child(self.setting_toggle_row(
                    "setting-generate-wordwise",
                    "Offline Word Wise (.kll)",
                    "Generate inline vocabulary glosses & auto-install offline English companion dictionaries to Kindle /system/kll/",
                    self.settings.generate_wordwise,
                    false,
                    KindleThing::toggle_generate_wordwise,
                    cx,
                ))
                .child(SettingRow::new(
                    "Word Wise hint density",
                    "1 = fewest hints (hardest words only) · 5 = most hints",
                    SegmentedGroup::new(ww_diff_pills),
                ))
                .child(self.setting_toggle_row(
                    "setting-pdf-reflow",
                    "Reflowable PDF mode",
                    "Default for PDFs: extract text & chapters into reflowable KFX instead of Print Replica (can also be toggled per PDF)",
                    self.settings.pdf_reflow,
                    false,
                    KindleThing::toggle_pdf_reflow,
                    cx,
                ))
                .child(self.setting_toggle_row(
                    "setting-auto-detect-pdf-comics",
                    "Auto-detect comic PDFs",
                    "Treat image-based PDF comics (such as Humble Bundle) as comics automatically",
                    self.settings.auto_detect_pdf_comics,
                    false,
                    KindleThing::toggle_auto_detect_pdf_comics,
                    cx,
                ))
                .child(self.setting_toggle_row(
                    "setting-auto-covers",
                    "Auto-generate covers",
                    "Create clean typographic covers for coverless Markdown, TXT, LaTeX, Org, AsciiDoc, and PDF files",
                    self.settings.auto_generate_covers,
                    true,
                    KindleThing::toggle_auto_generate_covers,
                    cx,
                )),
        )
        .into_any_element()
    }
}
