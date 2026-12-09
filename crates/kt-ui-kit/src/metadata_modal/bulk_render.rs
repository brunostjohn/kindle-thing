use super::{BulkMetadataModalState, BulkModalCallbacks, ModalActionCallback, checkbox_row};
use crate::components::{MutedText, SegmentedGroup};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::Input,
        scroll::ScrollableElement as _,
    },
    prelude::FluentBuilder,
    *,
};
use kt_core::settings::{ComicPanelMode, SavedTypographyPreset};
use std::rc::Rc;

pub fn render_bulk_metadata_modal(
    state: &BulkMetadataModalState,
    presets: &[SavedTypographyPreset],
    callbacks: BulkModalCallbacks,
    cx: &mut App,
) -> AnyElement {
    let colors = cx.theme().colors;
    let count = state.book_ids.len();
    let count_noun = if count == 1 { "book" } else { "books" };
    let can_apply = count > 0 && state.has_any_change();

    let on_close_backdrop = callbacks.on_close.clone();
    let on_close_header = callbacks.on_close.clone();
    let on_close_cancel = callbacks.on_close;
    let on_toggle_author = callbacks.on_toggle_author;
    let on_toggle_series = callbacks.on_toggle_series;
    let on_toggle_auto_num = callbacks.on_toggle_auto_number;
    let on_dec_vol = callbacks.on_set_start_volume.clone();
    let on_inc_vol = callbacks.on_set_start_volume;
    let on_apply = callbacks.on_apply;

    let start_vol = state.start_volume;
    let numbering_preview = if count >= 3 {
        format!(
            "Assigns #{start_vol}, #{}, #{}… in queue order",
            start_vol.saturating_add(1),
            start_vol.saturating_add(2),
        )
    } else if count == 2 {
        format!(
            "Assigns #{start_vol} and #{} in queue order",
            start_vol.saturating_add(1),
        )
    } else {
        format!("Assigns #{start_vol}")
    };

    let seg_pill =
        |id: SharedString, label: String, active: bool, on_click: ModalActionCallback| {
            div()
                .id(id)
                .h(px(26.))
                .px_2p5()
                .rounded(px(5.))
                .flex()
                .items_center()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(active, |el| {
                    el.bg(colors.background).text_color(colors.foreground)
                })
                .when(!active, |el| {
                    el.text_color(colors.muted_foreground)
                        .hover(move |s| s.text_color(colors.foreground))
                })
                .on_click(move |_, window, cx| on_click(window, cx))
                .child(label)
        };

    let dir_pills = {
        let cb_keep = callbacks.on_set_direction.clone();
        let cb_rtl = callbacks.on_set_direction.clone();
        let cb_ltr = callbacks.on_set_direction;
        [
            seg_pill(
                "bulk-dir-keep".into(),
                "Keep".to_owned(),
                state.direction.is_none(),
                Rc::new(move |window, cx| cb_keep(None, window, cx)),
            ),
            seg_pill(
                "bulk-dir-rtl".into(),
                "RTL".to_owned(),
                state.direction.as_deref() == Some("rtl"),
                Rc::new(move |window, cx| cb_rtl(Some("rtl".to_owned()), window, cx)),
            ),
            seg_pill(
                "bulk-dir-ltr".into(),
                "LTR".to_owned(),
                state.direction.as_deref() == Some("ltr"),
                Rc::new(move |window, cx| cb_ltr(Some("ltr".to_owned()), window, cx)),
            ),
        ]
    };

    let panel_pills = {
        let cb_keep = callbacks.on_set_panel_mode.clone();
        let cb_virt = callbacks.on_set_panel_mode.clone();
        let cb_guided = callbacks.on_set_panel_mode.clone();
        let cb_off = callbacks.on_set_panel_mode;
        [
            seg_pill(
                "bulk-panel-keep".into(),
                "Keep".to_owned(),
                state.panel_mode.is_none(),
                Rc::new(move |window, cx| cb_keep(None, window, cx)),
            ),
            seg_pill(
                "bulk-panel-virtual".into(),
                "Virtual".to_owned(),
                state.panel_mode == Some(ComicPanelMode::VirtualPanels),
                Rc::new(move |window, cx| cb_virt(Some(ComicPanelMode::VirtualPanels), window, cx)),
            ),
            seg_pill(
                "bulk-panel-guided".into(),
                "Guided".to_owned(),
                state.panel_mode == Some(ComicPanelMode::GuidedView),
                Rc::new(move |window, cx| cb_guided(Some(ComicPanelMode::GuidedView), window, cx)),
            ),
            seg_pill(
                "bulk-panel-off".into(),
                "Off".to_owned(),
                state.panel_mode == Some(ComicPanelMode::Off),
                Rc::new(move |window, cx| cb_off(Some(ComicPanelMode::Off), window, cx)),
            ),
        ]
    };

    let mut preset_pills = Vec::with_capacity(2 + presets.len());
    {
        let cb_keep = callbacks.on_set_preset.clone();
        preset_pills.push(seg_pill(
            "bulk-preset-keep".into(),
            "Keep".to_owned(),
            !state.apply_preset,
            Rc::new(move |window, cx| cb_keep(false, None, window, cx)),
        ));
        let cb_none = callbacks.on_set_preset.clone();
        preset_pills.push(seg_pill(
            "bulk-preset-none".into(),
            "None".to_owned(),
            state.apply_preset && state.preset_id.is_none(),
            Rc::new(move |window, cx| cb_none(true, None, window, cx)),
        ));
        for (idx, preset) in presets.iter().enumerate() {
            let cb_item = callbacks.on_set_preset.clone();
            let pid = preset.id.clone();
            let active =
                state.apply_preset && state.preset_id.as_deref() == Some(preset.id.as_str());
            preset_pills.push(seg_pill(
                SharedString::from(format!("bulk-preset-{idx}")),
                preset.name.clone(),
                active,
                Rc::new(move |window, cx| cb_item(true, Some(pid.clone()), window, cx)),
            ));
        }
    }

    div()
        .id("bulk-meta-backdrop")
        .absolute()
        .inset_0()
        .bg(hsla(0., 0., 0., 0.45))
        .occlude()
        .p_6()
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            on_close_backdrop(window, cx);
        })
        .child(
            div()
                .id("bulk-meta-card")
                .w(px(520.))
                .max_w_full()
                .max_h_full()
                .rounded_xl()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .shadow_lg()
                .overflow_hidden()
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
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
                                .child(
                                    Icon::new(I::SlidersHorizontal)
                                        .size_4()
                                        .text_color(colors.muted_foreground),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(colors.foreground)
                                        .child(format!("Bulk Edit · {count} {count_noun}")),
                                ),
                        )
                        .child(
                            Button::new("bulk-meta-close")
                                .ghost()
                                .small()
                                .icon(I::X)
                                .tooltip("Close")
                                .on_click(move |_, window, cx| on_close_header(window, cx)),
                        ),
                )
                .child(
                    div()
                        .id("bulk-meta-scroll")
                        .min_h_0()
                        .flex_shrink(1.0)
                        .overflow_y_scrollbar()
                        .child(
                            div()
                                .w_full()
                                .p_4()
                                .flex()
                                .flex_col()
                                .gap_4()
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1p5()
                                        .child(checkbox_row(
                                            "bulk-toggle-author",
                                            "Shared Author",
                                            state.apply_author,
                                            colors,
                                            on_toggle_author,
                                        ))
                                        .child(
                                            div()
                                                .when(!state.apply_author, |el| el.opacity(0.55))
                                                .child(Input::new(&state.author_input)),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1p5()
                                        .child(checkbox_row(
                                            "bulk-toggle-series",
                                            "Shared Series",
                                            state.apply_series,
                                            colors,
                                            on_toggle_series,
                                        ))
                                        .child(
                                            div()
                                                .when(!state.apply_series, |el| el.opacity(0.55))
                                                .child(Input::new(&state.series_input)),
                                        ),
                                )
                                .child(
                                    div()
                                        .p_3()
                                        .rounded_lg()
                                        .border_1()
                                        .border_color(colors.border)
                                        .bg(colors.secondary)
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_3()
                                                .child(checkbox_row(
                                                    "bulk-toggle-autonum",
                                                    "Auto-number volumes starting at",
                                                    state.auto_number_volumes,
                                                    colors,
                                                    on_toggle_auto_num,
                                                ))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_1p5()
                                                        .flex_shrink_0()
                                                        .child(
                                                            Button::new("bulk-vol-dec")
                                                                .outline()
                                                                .small()
                                                                .icon(I::Minus)
                                                                .tooltip("Decrease starting volume")
                                                                .disabled(
                                                                    !state.auto_number_volumes
                                                                        || start_vol == 0,
                                                                )
                                                                .on_click(move |_, window, cx| {
                                                                    on_dec_vol(
                                                                        start_vol.saturating_sub(1),
                                                                        window,
                                                                        cx,
                                                                    )
                                                                }),
                                                        )
                                                        .child(
                                                            div()
                                                                .min_w(px(32.))
                                                                .text_center()
                                                                .text_sm()
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(
                                                                    if state.auto_number_volumes {
                                                                        colors.foreground
                                                                    } else {
                                                                        colors.muted_foreground
                                                                    },
                                                                )
                                                                .child(start_vol.to_string()),
                                                        )
                                                        .child(
                                                            Button::new("bulk-vol-inc")
                                                                .outline()
                                                                .small()
                                                                .icon(I::Plus)
                                                                .tooltip("Increase starting volume")
                                                                .disabled(
                                                                    !state.auto_number_volumes,
                                                                )
                                                                .on_click(move |_, window, cx| {
                                                                    on_inc_vol(
                                                                        start_vol.saturating_add(1),
                                                                        window,
                                                                        cx,
                                                                    )
                                                                }),
                                                        ),
                                                ),
                                        )
                                        .when(state.auto_number_volumes, |box_el| {
                                            box_el.child(MutedText::new(numbering_preview))
                                        }),
                                )
                                .when(state.has_comics, |body| {
                                    body.child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_3()
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_3()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(colors.foreground)
                                                            .child("Comic Direction"),
                                                    )
                                                    .child(SegmentedGroup::new(dir_pills)),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_3()
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(colors.foreground)
                                                            .child("Panel Mode"),
                                                    )
                                                    .child(SegmentedGroup::new(panel_pills)),
                                            ),
                                    )
                                })
                                .when(state.has_books, |body| {
                                    body.child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(colors.foreground)
                                                    .child("Reading Preset"),
                                            )
                                            .child(SegmentedGroup::new(preset_pills).wrap()),
                                    )
                                }),
                        ),
                )
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .flex_shrink_0()
                        .border_t_1()
                        .border_color(colors.border)
                        .bg(colors.secondary)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(MutedText::new("Only checked fields will be updated."))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .flex_shrink_0()
                                .child(
                                    Button::new("bulk-meta-cancel")
                                        .outline()
                                        .small()
                                        .label("Cancel")
                                        .on_click(move |_, window, cx| on_close_cancel(window, cx)),
                                )
                                .child(
                                    Button::new("bulk-meta-apply")
                                        .primary()
                                        .small()
                                        .icon(I::Check)
                                        .label(format!("Apply to {count} {count_noun}"))
                                        .disabled(!can_apply)
                                        .on_click(move |_, window, cx| on_apply(window, cx)),
                                ),
                        ),
                ),
        )
        .into_any_element()
}
