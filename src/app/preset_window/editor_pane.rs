use super::{PresetEditorWindow, render_pill};
use crate::app::components::{MutedText, SegmentedGroup, SettingRow};
use gpui_kit::{
    component::{
        ThemeColor,
        input::{Editor, Input},
        scroll::Scrollbar,
        select::Select,
        switch::Switch,
    },
    *,
};

const LH_OPTIONS: [(&str, &str, u16); 6] = [
    ("pe-lh-auto", "Auto", 0),
    ("pe-lh-132", "1.32×", 132),
    ("pe-lh-150", "1.5×", 150),
    ("pe-lh-165", "1.65×", 165),
    ("pe-lh-175", "1.75×", 175),
    ("pe-lh-200", "2.0×", 200),
];

const INDENT_OPTIONS: [(&str, &str, u16); 4] = [
    ("pe-ind-0", "0", 0),
    ("pe-ind-100", "1.0em", 100),
    ("pe-ind-120", "1.2em", 120),
    ("pe-ind-150", "1.5em", 150),
];

const SPACING_OPTIONS: [(&str, &str, u16); 4] = [
    ("pe-sp-0", "0", 0),
    ("pe-sp-20", "0.2em", 20),
    ("pe-sp-60", "0.6em", 60),
    ("pe-sp-85", "0.85em", 85),
];

const TRACKING_OPTIONS: [(&str, &str, u16); 4] = [
    ("pe-ls-0", "0", 0),
    ("pe-ls-20", "+0.02em", 20),
    ("pe-ls-30", "+0.03em", 30),
    ("pe-ls-50", "+0.05em", 50),
];

const CODE_OPTIONS: [(&str, &str, u16); 3] = [
    ("pe-code-85", "85%", 85),
    ("pe-code-92", "92%", 92),
    ("pe-code-100", "100%", 100),
];

impl PresetEditorWindow {
    pub(super) fn render_editor_pane(&self, colors: ThemeColor, cx: &mut Context<Self>) -> Div {
        let cfg = &self.config;
        let active_preset = cfg.preset;

        let align_pills = [
            render_pill(
                "pe-align-auto",
                "Auto".into(),
                cfg.justify_text.is_none(),
                colors,
                Box::new(|this, cx| this.set_justify(None, cx)),
                cx,
            ),
            render_pill(
                "pe-align-justify",
                "Justify".into(),
                cfg.justify_text == Some(true),
                colors,
                Box::new(|this, cx| this.set_justify(Some(true), cx)),
                cx,
            ),
            render_pill(
                "pe-align-left",
                "Left".into(),
                cfg.justify_text == Some(false),
                colors,
                Box::new(|this, cx| this.set_justify(Some(false), cx)),
                cx,
            ),
        ];

        let lh_pills = build_u16_pills(
            &LH_OPTIONS,
            cfg.line_height_pct,
            "pe-lh-custom",
            |pct| format!("{:.2}×", pct as f32 / 100.0),
            |this, pct, cx| this.set_line_height(pct, cx),
            colors,
            cx,
        );
        let indent_pills = build_u16_pills(
            &INDENT_OPTIONS,
            cfg.paragraph_indent_pct,
            "pe-ind-custom",
            |pct| format!("{:.2}em", pct as f32 / 100.0),
            |this, pct, cx| this.set_para_indent(pct, cx),
            colors,
            cx,
        );
        let spacing_pills = build_u16_pills(
            &SPACING_OPTIONS,
            cfg.paragraph_spacing_pct,
            "pe-sp-custom",
            |pct| format!("{:.2}em", pct as f32 / 100.0),
            |this, pct, cx| this.set_para_spacing(pct, cx),
            colors,
            cx,
        );
        let tracking_pills = build_u16_pills(
            &TRACKING_OPTIONS,
            cfg.letter_spacing_milli_em,
            "pe-ls-custom",
            |ms| format!("+{:.3}em", ms as f32 / 1000.0),
            |this, ms, cx| this.set_letter_spacing(ms, cx),
            colors,
            cx,
        );
        let code_pills = build_u16_pills(
            &CODE_OPTIONS,
            cfg.code_font_scale_pct,
            "pe-code-custom",
            |pct| format!("{pct}%"),
            |this, pct, cx| this.set_code_scale(pct, cx),
            colors,
            cx,
        );

        let stacked_row = |title: &'static str, subtitle: &'static str, control: SegmentedGroup| {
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
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
                        .child(MutedText::new(subtitle)),
                )
                .child(control)
        };

        let header_fields = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3p5()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .child("Preset name"),
                    )
                    .child(Input::new(&self.name_input)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .child("Starting template"),
                    )
                    .child(
                        div().w(px(240.)).max_w_full().child(
                            Select::new(&self.template_select)
                                .menu_width(px(300.))
                                .accessibility_label("Starting template"),
                        ),
                    )
                    .child(MutedText::new(active_preset.description())),
            );

        let settings_card = div()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .flex()
            .flex_col()
            .child(stacked_row(
                "Line height",
                "Vertical spacing between lines of body text",
                SegmentedGroup::new(lh_pills).wrap(),
            ))
            .child(stacked_row(
                "Paragraph alignment",
                "Override book justification or keep publisher style",
                SegmentedGroup::new(align_pills).wrap(),
            ))
            .child(stacked_row(
                "Paragraph indent",
                "First-line indentation at the start of each paragraph",
                SegmentedGroup::new(indent_pills).wrap(),
            ))
            .child(stacked_row(
                "Paragraph spacing",
                "Vertical gap added below each paragraph",
                SegmentedGroup::new(spacing_pills).wrap(),
            ))
            .child(SettingRow::new(
                "Chapter drop caps",
                "Style the first letter of each chapter's opening paragraph as a 3-line drop cap",
                Switch::new("pe-drop-caps")
                    .checked(cfg.drop_caps)
                    .color(colors.primary)
                    .accessibility_label("Chapter drop caps")
                    .on_change(cx.listener(|this, _, _, cx| this.toggle_drop_caps(cx))),
            ))
            .child(stacked_row(
                "Letter spacing",
                "Extra horizontal tracking between characters to improve readability",
                SegmentedGroup::new(tracking_pills).wrap(),
            ))
            .child(stacked_row(
                "Code font size",
                "Scale of monospace code blocks and inline code relative to body text",
                SegmentedGroup::new(code_pills).wrap(),
            ))
            .child(
                div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child("Custom CSS"),
                    )
                    .child(
                        Editor::new(&self.css_editor)
                            .h(px(160.))
                            .w_full()
                            .overflow_hidden()
                            .bordered(true)
                            .aria_label("Custom CSS"),
                    )
                    .child(MutedText::new(
                        "Applied on top of the book's styles and the overrides above (e.g. p { hyphens: auto; }).",
                    )),
            );

        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .overflow_hidden()
            .child(
                div()
                    .id("preset-editor-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.editor_scroll)
                    .px_6()
                    .py_5()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap_5()
                            .child(header_fields)
                            .child(settings_card),
                    ),
            )
            .child(
                div().absolute().inset_0().child(
                    Scrollbar::vertical(&self.editor_scroll)
                        .id("preset-editor-scrollbar")
                        .viewport_from_layout(),
                ),
            )
    }
}

fn build_u16_pills(
    options: &[(&'static str, &'static str, u16)],
    current: u16,
    custom_id: &'static str,
    format_custom: impl FnOnce(u16) -> String,
    setter: fn(&mut PresetEditorWindow, u16, &mut Context<PresetEditorWindow>),
    colors: ThemeColor,
    cx: &mut Context<PresetEditorWindow>,
) -> Vec<Stateful<Div>> {
    let mut pills: Vec<_> = options
        .iter()
        .map(|&(id, label, value)| {
            render_pill(
                id,
                label.into(),
                current == value,
                colors,
                Box::new(move |this, cx| setter(this, value, cx)),
                cx,
            )
        })
        .collect();
    if !options.iter().any(|(_, _, v)| *v == current) {
        pills.push(render_pill(
            custom_id,
            format_custom(current).into(),
            true,
            colors,
            Box::new(move |this, cx| setter(this, current, cx)),
            cx,
        ));
    }
    pills
}
