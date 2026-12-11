use super::super::components::{SectionCard, SegmentedGroup, SettingRow};
use super::super::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, switch::Switch, *},
};

impl KindleThing {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn setting_toggle_row(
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

    fn setting_seg_pill(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        active: bool,
        on_click: impl Fn(&mut KindleThing, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let colors = cx.theme().colors;
        let busy = self.active.is_some();
        div()
            .id(id.into())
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
                el.on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
            })
            .child(label.into())
    }

    pub(super) fn settings_comic_processing_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let busy = self.active.is_some();
        let spread_pills = [
            self.setting_seg_pill(
                "spread-keep",
                "Keep",
                self.settings.spread_mode == SpreadMode::Keep,
                |t, cx| t.set_spread_mode(SpreadMode::Keep, cx),
                cx,
            ),
            self.setting_seg_pill(
                "spread-split",
                "Split",
                self.settings.spread_mode == SpreadMode::Split,
                |t, cx| t.set_spread_mode(SpreadMode::Split, cx),
                cx,
            ),
            self.setting_seg_pill(
                "spread-rotate",
                "Rotate",
                self.settings.spread_mode == SpreadMode::Rotate,
                |t, cx| t.set_spread_mode(SpreadMode::Rotate, cx),
                cx,
            ),
            self.setting_seg_pill(
                "spread-both",
                "Split + Full",
                self.settings.spread_mode == SpreadMode::Both,
                |t, cx| t.set_spread_mode(SpreadMode::Both, cx),
                cx,
            ),
        ];
        let smart_comp_pills: Vec<_> = SmartCompressionProfile::all()
            .iter()
            .copied()
            .map(|profile| {
                self.setting_seg_pill(
                    SharedString::from(format!("setting-smart-comp-{}", profile.as_str())),
                    profile.label(),
                    self.settings.smart_compression_profile == profile,
                    move |t, cx| t.set_smart_compression_profile(profile, cx),
                    cx,
                )
            })
            .collect();
        let ink_weight_pills: Vec<_> = InkWeight::all()
            .iter()
            .copied()
            .map(|weight| {
                self.setting_seg_pill(
                    SharedString::from(format!("setting-ink-weight-{}", weight.as_str())),
                    weight.label(),
                    self.settings.ink_weight == weight,
                    move |t, cx| t.set_ink_weight(weight, cx),
                    cx,
                )
            })
            .collect();
        let upscale_pills: Vec<_> = ComicUpscale::all()
            .iter()
            .copied()
            .map(|mode| {
                self.setting_seg_pill(
                    SharedString::from(format!("setting-upscale-{}", mode.as_str())),
                    mode.label(),
                    self.settings.comic_upscale == mode,
                    move |t, cx| t.set_comic_upscale(mode, cx),
                    cx,
                )
            })
            .collect();
        let ai_model_pills: Vec<_> = ComicAiModel::all()
            .iter()
            .copied()
            .map(|model| {
                self.setting_seg_pill(
                    SharedString::from(format!("setting-ai-model-{}", model.as_str())),
                    model.label(),
                    self.settings.comic_ai_model == model,
                    move |t, cx| t.set_comic_ai_model(model, cx),
                    cx,
                )
            })
            .collect();
        let color_profile_pills: Vec<_> = ColorProfile::all()
            .iter()
            .copied()
            .map(|profile| {
                self.setting_seg_pill(
                    SharedString::from(format!("setting-color-profile-{}", profile.as_str())),
                    profile.label(),
                    self.settings.color_profile == profile,
                    move |t, cx| t.set_color_profile(profile, cx),
                    cx,
                )
            })
            .collect();
        let sharpen_pills: Vec<_> = ComicSharpen::all()
            .iter()
            .copied()
            .map(|sharpen| {
                self.setting_seg_pill(
                    SharedString::from(format!("setting-sharpen-{}", sharpen.as_str())),
                    sharpen.label(),
                    self.settings.comic_sharpen == sharpen,
                    move |t, cx| t.set_comic_sharpen(sharpen, cx),
                    cx,
                )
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
                    SegmentedGroup::new(spread_pills),
                ))
                .child(SettingRow::new(
                    "Kaleido 3 color profile",
                    "Oklab perceptual vibrance & chromatic shadow lift for Colorsoft covers and color pages (Auto = Vivid on Colorsoft)",
                    SegmentedGroup::new(color_profile_pills),
                ))
                .child(self.setting_toggle_row(
                    "setting-local-contrast",
                    "Mid-radius Clarity",
                    "Add subtle local contrast to painted covers, color comics, and shaded art without haloing line art",
                    self.settings.local_contrast,
                    false,
                    KindleThing::toggle_local_contrast,
                    cx,
                ))
                .child(self.setting_toggle_row(
                    "setting-auto-deskew",
                    "Auto-deskew scans",
                    "Straighten crooked physical comic & manga scans (±0.35°–3°) before cropping and panel detection",
                    self.settings.auto_deskew,
                    false,
                    KindleThing::toggle_auto_deskew,
                    cx,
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
                    "setting-smart-bw",
                    "Smart compression",
                    "Pick crisp 1/2/4-bit custom-palette PNG, cel-shaded color PLTE PNG, or spatially-adaptive Trellis JPEG per page (Kaleido 3 aware)",
                    self.settings.smart_bw_compression,
                    false,
                    KindleThing::toggle_smart_bw_compression,
                    cx,
                ))
                .child(SettingRow::new(
                    "Compression profile",
                    "Default = tuned crisp + compact · Crisp = archival 4-bit PNG & higher edge PSNR · Compact = maximum storage savings",
                    SegmentedGroup::new(smart_comp_pills),
                ))
                .child(self.setting_toggle_row(
                    "setting-one-bit-bw",
                    "Force 1-bit B&W PNG",
                    "Smart compression already uses 1-bit on pure B&W pages; turn on to force Atkinson-dithered 1-bit PNG across all B&W manga (~60–70% smaller, keeps covers & color)",
                    self.settings.one_bit_bw,
                    false,
                    KindleThing::toggle_one_bit_bw,
                    cx,
                ))
                .child(self.setting_toggle_row(
                    "setting-four-bit-png",
                    "Force 4-bit E-Ink PNG",
                    "Smart compression already chooses 4-bit PNG when it beats JPEG; turn on to force 16-level E-Ink PNG on all B&W manga to eliminate speech-bubble ringing",
                    self.settings.four_bit_png,
                    false,
                    KindleThing::toggle_four_bit_png,
                    cx,
                ))
                .child(SettingRow::new(
                    "Ink & text weight",
                    "Reinforce thin ink strokes & small Latin/CJK lettering on B&W pages while protecting periodic halftone screentones",
                    SegmentedGroup::new(ink_weight_pills),
                ))
                .child(SettingRow::new(
                    "Low-res upscaling",
                    "Enhance low-res scans (< 85% screen size). Auto uses ONNX AI 2× when hardware GPU/ANE acceleration is available, else GPU Fast",
                    SegmentedGroup::new(upscale_pills),
                ))
                .child(SettingRow::new(
                    "AI upscale model",
                    "Hybrid = fast ArtCNN on B&W manga + Waifu2x on color · ArtCNN = fastest (~138 p/s) · Waifu2x = maximum quality & JPEG denoising",
                    SegmentedGroup::new(ai_model_pills),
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
}
