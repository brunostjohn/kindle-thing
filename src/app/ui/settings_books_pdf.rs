use super::super::components::{SectionCard, SegmentedGroup, SettingRow};
use super::super::*;
use gpui_kit::{component::ActiveTheme as _, prelude::FluentBuilder};

impl KindleThing {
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
