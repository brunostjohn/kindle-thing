use super::{BookDetailsWindow, BoolOverrideSpec};
use crate::{
    app::components::{SectionCard, SegmentedGroup, SettingRow},
    model::BookOverrides,
    settings::{KindleModel, MAX_WORDWISE_DIFFICULTY, MIN_WORDWISE_DIFFICULTY},
};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        select::Select,
    },
    prelude::FluentBuilder,
    *,
};

impl BookDetailsWindow {
    pub(super) fn render_bool_override_row(
        spec: BoolOverrideSpec,
        editable: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let setter = spec.setter;
        let global_text = if spec.global_val {
            "Default: On"
        } else {
            "Default: Off"
        };
        let pills = [
            Self::render_pill(
                spec.ids[0],
                "Default",
                spec.current.is_none(),
                editable,
                Box::new(move |this, cx| this.update_overrides(cx, |o| setter(o, None))),
                cx,
            ),
            Self::render_pill(
                spec.ids[1],
                "On",
                spec.current == Some(true),
                editable,
                Box::new(move |this, cx| this.update_overrides(cx, |o| setter(o, Some(true)))),
                cx,
            ),
            Self::render_pill(
                spec.ids[2],
                "Off",
                spec.current == Some(false),
                editable,
                Box::new(move |this, cx| this.update_overrides(cx, |o| setter(o, Some(false)))),
                cx,
            ),
        ];

        div()
            .px_4()
            .py_2p5()
            .when(!spec.last, |el| el.border_b_1().border_color(colors.border))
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
                    .gap_0p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(spec.title),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .flex_shrink_0()
                                    .child(global_text),
                            ),
                    )
                    .when_some(spec.description, |col, desc| {
                        col.child(
                            div()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .truncate()
                                .child(desc),
                        )
                    }),
            )
            .child(SegmentedGroup::new(pills))
            .into_any_element()
    }

    pub(super) fn render_overrides_section(
        &self,
        editable: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let snap = &self.snapshot;
        let book = &snap.book;
        let overrides = &book.overrides;
        let comic = book.kind == "comic";
        let override_count = overrides.count();
        let has_more_override_rows = true;

        let badge_text = if override_count == 0 {
            "Using global defaults".to_owned()
        } else {
            format!("{override_count} active")
        };

        let effective_model = overrides
            .kindle_model
            .unwrap_or(snap.settings.kindle_model)
            .resolve(snap.detected_model);
        let (model_w, model_h) = effective_model.dimensions();
        let model_subtitle = if overrides.kindle_model.is_some() {
            format!(
                "Overridden to {} ({model_w}×{model_h})",
                effective_model.label()
            )
        } else if snap.settings.kindle_model == KindleModel::Auto
            && snap.detected_model.is_some_and(|m| m != KindleModel::Auto)
        {
            format!(
                "Global Auto → {} ({model_w}×{model_h}, detected)",
                effective_model.label()
            )
        } else {
            format!(
                "Inherits global: {} ({model_w}×{model_h})",
                effective_model.label()
            )
        };

        SectionCard::new(
            "Per-book overrides",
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
                        .gap_2()
                        .child(
                            div()
                                .id("book-win-overrides-header")
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.overrides_open = !this.overrides_open;
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child("Conversion overrides"),
                                )
                                .child(if override_count > 0 {
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_full()
                                        .bg(colors.secondary)
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.foreground)
                                        .child(badge_text)
                                } else {
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(badge_text)
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .flex_shrink_0()
                                .gap_1()
                                .when(!overrides.is_empty() && editable, |row| {
                                    row.child(
                                        Button::new("book-win-overrides-reset")
                                            .ghost()
                                            .small()
                                            .compact()
                                            .icon(I::RotateCcw)
                                            .label("Reset")
                                            .tooltip(
                                                "Reset all per-book overrides to global defaults",
                                            )
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.sync_override_model_select(None, window, cx);
                                                this.update_overrides(cx, BookOverrides::clear);
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("book-win-overrides-toggle")
                                        .ghost()
                                        .small()
                                        .compact()
                                        .icon(if self.overrides_open {
                                            I::ChevronDown
                                        } else {
                                            I::ChevronRight
                                        })
                                        .tooltip(if self.overrides_open {
                                            "Collapse conversion overrides"
                                        } else {
                                            "Expand conversion overrides"
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.overrides_open = !this.overrides_open;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
                .when(self.overrides_open, |card| {
                    let model_row = SettingRow::new(
                        "Target Kindle model",
                        model_subtitle,
                        div().w(px(220.)).child(
                            Select::new(&self.override_model_select)
                                .menu_width(px(290.))
                                .disabled(!editable)
                                .accessibility_label("Target Kindle model"),
                        ),
                    );
                    let model_row = if has_more_override_rows {
                        model_row
                    } else {
                        model_row.last()
                    };
                    card.child(
                        div()
                            .border_t_1()
                            .border_color(colors.border)
                            .flex()
                            .flex_col()
                            .child(model_row)
                            .when(comic, |col| self.append_comic_overrides(col, editable, cx))
                            .when(!comic, |col| self.append_book_overrides(col, editable, cx)),
                    )
                }),
        )
        .into_any_element()
    }

    fn append_book_overrides(&self, col: Div, editable: bool, cx: &Context<Self>) -> Div {
        let snap = &self.snapshot;
        let overrides = &snap.book.overrides;
        let sidecar_specs = [
            BoolOverrideSpec {
                ids: [
                    "book-win-ovr-xray-def",
                    "book-win-ovr-xray-on",
                    "book-win-ovr-xray-off",
                ],
                title: "Offline X-Ray (.asc)",
                description: Some("Generate local character & term index sidecar for Kindle X-Ray"),
                global_val: snap.settings.generate_xray,
                current: overrides.generate_xray,
                last: false,
                setter: |o, v| o.generate_xray = v,
            },
            BoolOverrideSpec {
                ids: [
                    "book-win-ovr-wordwise-def",
                    "book-win-ovr-wordwise-on",
                    "book-win-ovr-wordwise-off",
                ],
                title: "Offline Word Wise (.kll)",
                description: Some(
                    "Generate inline vocabulary definitions for difficult English words",
                ),
                global_val: snap.settings.generate_wordwise,
                current: overrides.generate_wordwise,
                last: false,
                setter: |o, v| o.generate_wordwise = v,
            },
        ];
        let global_ww_diff = snap
            .settings
            .wordwise_difficulty
            .clamp(MIN_WORDWISE_DIFFICULTY, MAX_WORDWISE_DIFFICULTY);
        let mut ww_pills = Vec::with_capacity(6);
        ww_pills.push(Self::render_pill(
            "book-win-ovr-ww-diff-global",
            "Global",
            overrides.wordwise_difficulty.is_none(),
            editable,
            Box::new(|this, cx| this.update_overrides(cx, |o| o.wordwise_difficulty = None)),
            cx,
        ));
        for level in MIN_WORDWISE_DIFFICULTY..=MAX_WORDWISE_DIFFICULTY {
            let pid = match level {
                1 => "book-win-ovr-ww-diff-1",
                2 => "book-win-ovr-ww-diff-2",
                3 => "book-win-ovr-ww-diff-3",
                4 => "book-win-ovr-ww-diff-4",
                _ => "book-win-ovr-ww-diff-5",
            };
            let lbl = match level {
                1 => "1",
                2 => "2",
                3 => "3",
                4 => "4",
                _ => "5",
            };
            ww_pills.push(Self::render_pill(
                pid,
                lbl,
                overrides.wordwise_difficulty == Some(level),
                editable,
                Box::new(move |this, cx| {
                    this.update_overrides(cx, |o| o.wordwise_difficulty = Some(level))
                }),
                cx,
            ));
        }
        col.children(
            sidecar_specs
                .into_iter()
                .map(|spec| Self::render_bool_override_row(spec, editable, cx)),
        )
        .child(
            SettingRow::new(
                "Word Wise hint density",
                format!("1 = fewest hints, 5 = most hints (Global: {global_ww_diff})"),
                SegmentedGroup::new(ww_pills),
            )
            .last(),
        )
    }
}
