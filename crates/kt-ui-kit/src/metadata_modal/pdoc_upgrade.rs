use super::{ModalActionCallback, ModalIndexCallback, pdoc_upgrade_row::render_pdoc_upgrade_row};
use crate::components::MutedText;
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::InputState,
        scroll::Scrollbar,
    },
    prelude::FluentBuilder,
    *,
};
use kt_device::pdoc_upgrade::PdocUpgradePlan;

pub struct PdocUpgradeModalState {
    pub plan: PdocUpgradePlan,
    pub asin_inputs: Vec<Entity<InputState>>,
    pub scroll_handle: ScrollHandle,
}

pub struct PdocUpgradeModalCallbacks {
    pub on_close: ModalActionCallback,
    pub on_toggle_item: ModalIndexCallback,
    pub on_toggle_fill_metadata: ModalActionCallback,
    pub on_apply: ModalActionCallback,
}

pub fn render_pdoc_upgrade_modal(
    state: &PdocUpgradeModalState,
    callbacks: PdocUpgradeModalCallbacks,
    cx: &mut App,
) -> AnyElement {
    let colors = cx.theme().colors;
    let selected_count = state.plan.selected_count();
    let ready_count = state.plan.ready_count();
    let review_count = state.plan.review_count();
    let no_match_count = state.plan.no_match_count();
    let can_apply = selected_count > 0;

    let on_close_backdrop = callbacks.on_close.clone();
    let on_close_header = callbacks.on_close.clone();
    let on_close_cancel = callbacks.on_close;
    let on_toggle_fill = callbacks.on_toggle_fill_metadata;
    let on_apply = callbacks.on_apply;

    let mut skipped_parts: Vec<String> = Vec::new();
    if state.plan.skipped_already_ebok > 0 {
        skipped_parts.push(format!("{} already EBOK", state.plan.skipped_already_ebok));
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

    let body: AnyElement = if state.plan.items.is_empty() {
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
                    .child("No DRM-free PDOC KFX books to upgrade."),
            )
            .child(MutedText::new(if skipped_summary.is_empty() {
                "Every DRM-free KFX book in this selection already has a valid Kindle EBOK ASIN."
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
                    .id("pdoc-upgrade-modal-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&state.scroll_handle)
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(colors.success.opacity(0.14))
                                    .border_1()
                                    .border_color(colors.success.opacity(0.35))
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.success)
                                    .child(format!("{ready_count} ready")),
                            )
                            .when(review_count > 0, |row| {
                                row.child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(colors.warning.opacity(0.14))
                                        .border_1()
                                        .border_color(colors.warning.opacity(0.4))
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.warning)
                                        .child(format!("{review_count} needs review")),
                                )
                            })
                            .when(no_match_count > 0, |row| {
                                row.child(
                                    div()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(colors.secondary)
                                        .border_1()
                                        .border_color(colors.border)
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(format!("{no_match_count} manual ASIN")),
                                )
                            })
                            .when(!skipped_summary.is_empty(), |row| {
                                row.child(
                                    div()
                                        .ml_auto()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(skipped_summary),
                                )
                            }),
                    )
                    .children(state.plan.items.iter().enumerate().map(|(ix, item)| {
                        render_pdoc_upgrade_row(
                            ix,
                            item,
                            state.asin_inputs.get(ix),
                            callbacks.on_toggle_item.clone(),
                            colors,
                        )
                    })),
            )
            .child(Scrollbar::vertical(&state.scroll_handle))
            .into_any_element()
    };

    div()
        .id("pdoc-upgrade-modal-backdrop")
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
                .id("pdoc-upgrade-modal-card")
                .w(px(700.))
                .max_h(px(660.))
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
                                        .child("Upgrade PDOC → EBOK"),
                                )
                                .child(MutedText::new(
                                    "Patches DRM-free KFX personal documents in-place with a verified Kindle B… ASIN and refreshes lockscreen cover thumbnails.",
                                )),
                        )
                        .child(
                            Button::new("pdoc-upgrade-modal-close")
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
                        .bg(colors.secondary)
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
                                .gap_1()
                                .child(
                                    div()
                                        .id("pdoc-upgrade-fill-meta-toggle")
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .cursor_pointer()
                                        .on_click(move |_, window, cx| on_toggle_fill(window, cx))
                                        .child(
                                            Icon::new(if state.plan.fill_missing_metadata {
                                                I::SquareCheck
                                            } else {
                                                I::Square
                                            })
                                            .size_3p5()
                                            .text_color(if state.plan.fill_missing_metadata {
                                                colors.foreground
                                            } else {
                                                colors.muted_foreground
                                            }),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(colors.foreground)
                                                .child("Also fill missing author / publisher"),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .truncate()
                                        .child(if selected_count > 0 {
                                            format!(
                                                "{selected_count} PDOC {} will be upgraded to EBOK in-place.",
                                                if selected_count == 1 { "book" } else { "books" },
                                            )
                                        } else {
                                            "Select a matched book or paste a valid Kindle B… ASIN."
                                                .to_owned()
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Button::new("pdoc-upgrade-modal-cancel")
                                        .outline()
                                        .small()
                                        .label("Cancel")
                                        .on_click(move |_, window, cx| on_close_cancel(window, cx)),
                                )
                                .child(
                                    Button::new("pdoc-upgrade-modal-apply")
                                        .primary()
                                        .small()
                                        .icon(I::Sparkles)
                                        .label(if selected_count > 0 {
                                            format!("Upgrade to EBOK ({selected_count})")
                                        } else {
                                            "Upgrade to EBOK".to_owned()
                                        })
                                        .disabled(!can_apply)
                                        .on_click(move |_, window, cx| on_apply(window, cx)),
                                ),
                        ),
                ),
        )
        .into_any_element()
}
