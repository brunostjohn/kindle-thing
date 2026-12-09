use super::{
    AutoGroupToggleCallback, DeviceSeriesFormatCallback, ModalActionCallback, series_format_pills,
};
use crate::components::{MutedText, SegmentedGroup};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        scroll::Scrollbar,
    },
    prelude::FluentBuilder,
    *,
};
use kt_core::settings::SeriesTitleFormat;
use kt_device::auto_group::AutoGroupPlan;

pub struct AutoGroupModalState {
    pub plan: AutoGroupPlan,
    pub format: SeriesTitleFormat,
    pub scroll_handle: ScrollHandle,
}

pub struct AutoGroupModalCallbacks {
    pub on_close: ModalActionCallback,
    pub on_toggle_group: AutoGroupToggleCallback,
    pub on_set_format: DeviceSeriesFormatCallback,
    pub on_apply: ModalActionCallback,
}

pub fn render_auto_group_modal(
    state: &AutoGroupModalState,
    callbacks: AutoGroupModalCallbacks,
    cx: &mut App,
) -> AnyElement {
    let colors = cx.theme().colors;
    let selected_groups = state.plan.proposals.iter().filter(|p| p.enabled).count();
    let selected_books: usize = state
        .plan
        .proposals
        .iter()
        .filter(|p| p.enabled)
        .map(|p| p.members.len())
        .sum();
    let can_apply = selected_books > 0;

    let on_close_backdrop = callbacks.on_close.clone();
    let on_close_header = callbacks.on_close.clone();
    let on_close_cancel = callbacks.on_close;
    let on_apply = callbacks.on_apply;

    let format_pills = series_format_pills(
        "auto-group-sfmt",
        state.format,
        colors,
        callbacks.on_set_format,
    );

    let mut skipped_parts: Vec<String> = Vec::new();
    if state.plan.already_grouped > 0 {
        skipped_parts.push(format!("{} already grouped", state.plan.already_grouped));
    }
    if state.plan.skipped_non_kfx > 0 {
        skipped_parts.push(format!("{} non-KFX", state.plan.skipped_non_kfx));
    }
    if state.plan.skipped_drm > 0 {
        skipped_parts.push(format!("{} DRM", state.plan.skipped_drm));
    }
    let skipped_summary = if skipped_parts.is_empty() {
        String::new()
    } else {
        format!("Untouched: {}", skipped_parts.join(" · "))
    };

    let body: AnyElement = if state.plan.proposals.is_empty() {
        div()
            .p_5()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.foreground)
                    .child("No ungrouped multi-volume KFX series detected."),
            )
            .child(MutedText::new(if skipped_summary.is_empty() {
                "Connect your Kindle with 2 or more DRM-free KFX books from the same series."
                    .to_owned()
            } else {
                skipped_summary.clone()
            }))
            .into_any_element()
    } else {
        div()
            .flex_1()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .child(
                div()
                    .id("auto-group-modal-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&state.scroll_handle)
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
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
                                    .child("Kindle library grouping format"),
                            )
                            .child(SegmentedGroup::new(format_pills).wrap())
                            .child(MutedText::new(state.format.description())),
                    )
                    .children(state.plan.proposals.iter().enumerate().map(|(ix, prop)| {
                        let cb = callbacks.on_toggle_group.clone();
                        let preview_items: String = prop
                            .members
                            .iter()
                            .take(6)
                            .map(|m| {
                                if m.proposed_index.is_empty() {
                                    m.current_title.clone()
                                } else {
                                    format!("#{} {}", m.proposed_index, m.proposed_display_title)
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(" · ");
                        let more_suffix = if prop.members.len() > 6 {
                            format!(" (+{} more)", prop.members.len() - 6)
                        } else {
                            String::new()
                        };
                        div()
                            .id(SharedString::from(format!("auto-group-prop-{ix}")))
                            .w_full()
                            .rounded_lg()
                            .border_1()
                            .border_color(if prop.enabled {
                                colors.ring.opacity(0.45)
                            } else {
                                colors.border
                            })
                            .bg(if prop.enabled {
                                colors.secondary.opacity(0.6)
                            } else {
                                colors.background
                            })
                            .p_3()
                            .cursor_pointer()
                            .hover(move |s| s.bg(colors.secondary))
                            .on_click(move |_, window, cx| cb(ix, window, cx))
                            .flex()
                            .items_start()
                            .gap_2p5()
                            .child(
                                Icon::new(if prop.enabled {
                                    I::SquareCheck
                                } else {
                                    I::Square
                                })
                                .size_4()
                                .mt(px(2.))
                                .text_color(if prop.enabled {
                                    colors.foreground
                                } else {
                                    colors.muted_foreground
                                }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(colors.foreground)
                                                    .truncate()
                                                    .child(prop.series_name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px_2()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(colors.background)
                                                    .border_1()
                                                    .border_color(colors.border)
                                                    .text_xs()
                                                    .text_color(colors.muted_foreground)
                                                    .child(format!("{} books", prop.members.len())),
                                            ),
                                    )
                                    .when(!prop.author.is_empty(), |col| {
                                        col.child(
                                            div()
                                                .text_xs()
                                                .text_color(colors.muted_foreground)
                                                .truncate()
                                                .child(prop.author.clone()),
                                        )
                                    })
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .child(format!("{preview_items}{more_suffix}")),
                                    ),
                            )
                    }))
                    .when(!skipped_summary.is_empty(), |col| {
                        col.child(
                            div()
                                .pt_1()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .child(skipped_summary),
                        )
                    }),
            )
            .child(Scrollbar::vertical(&state.scroll_handle))
            .into_any_element()
    };

    div()
        .id("auto-group-modal-backdrop")
        .absolute()
        .inset_0()
        .bg(colors.background.opacity(0.68))
        .flex()
        .items_center()
        .justify_center()
        .p_6()
        .on_click(move |_, window, cx| on_close_backdrop(window, cx))
        .child(
            div()
                .id("auto-group-modal-card")
                .w(px(620.))
                .max_h(px(620.))
                .rounded_xl()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .shadow_xl()
                .overflow_hidden()
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .px_4()
                        .py_3p5()
                        .border_b_1()
                        .border_color(colors.border)
                        .flex()
                        .items_start()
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
                                        .text_base()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(colors.foreground)
                                        .child("Auto-Group Series on Kindle"),
                                )
                                .child(MutedText::new(
                                    "Detects ungrouped series across DRM-free KFX books and patches series metadata in-place without losing reading progress.",
                                )),
                        )
                        .child(
                            Button::new("auto-group-modal-close")
                                .ghost()
                                .small()
                                .icon(I::X)
                                .tooltip("Close")
                                .on_click(move |_, window, cx| on_close_header(window, cx)),
                        ),
                )
                .child(body)
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .border_t_1()
                        .border_color(colors.border)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .truncate()
                                .child(if selected_books > 0 {
                                    format!(
                                        "{selected_groups} series · {selected_books} KFX {} will be patched in-place.",
                                        if selected_books == 1 { "book" } else { "books" },
                                    )
                                } else {
                                    "Select one or more series to group on your Kindle.".to_owned()
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Button::new("auto-group-modal-cancel")
                                        .outline()
                                        .small()
                                        .label("Cancel")
                                        .on_click(move |_, window, cx| on_close_cancel(window, cx)),
                                )
                                .child(
                                    Button::new("auto-group-modal-apply")
                                        .primary()
                                        .small()
                                        .icon(I::Check)
                                        .label(if selected_books > 0 {
                                            format!("Apply ({selected_books})")
                                        } else {
                                            "Apply".to_owned()
                                        })
                                        .disabled(!can_apply)
                                        .on_click(move |_, window, cx| on_apply(window, cx)),
                                ),
                        ),
                ),
        )
        .into_any_element()
}
