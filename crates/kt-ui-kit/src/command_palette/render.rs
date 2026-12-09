use super::state::{
    CommandPaletteState, PALETTE_ENTER_DURATION_MS, PALETTE_EXIT_DURATION_MS, PaletteCloseCallback,
    PaletteExecuteCallback, ease_out_cubic,
};
use crate::components::MutedText;
use gpui_kit::{
    assets::IconName as I,
    component::{ActiveTheme as _, Icon, input::Input, scroll::Scrollbar},
    prelude::FluentBuilder,
    *,
};
use std::time::Duration;

/// Render the centered `Cmd+K` command palette overlay using its cached & virtualized items.
pub fn render_command_palette(
    state: &CommandPaletteState,
    on_close: PaletteCloseCallback,
    on_execute: PaletteExecuteCallback,
    cx: &mut App,
) -> AnyElement {
    let colors = cx.theme().colors;
    let query = state.search_input.read(cx).value();
    let item_count = state.filtered_indices.len();
    let selected = state.clamped_selection(item_count);
    let on_close_backdrop = on_close.clone();
    let on_close_esc = on_close;
    let anim_gen = state.anim_generation;
    let closing = state.closing;

    let list_scroll: AnyElement = if item_count == 0 {
        div()
            .id("command-palette-list")
            .w_full()
            .py_8()
            .px_4()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                Icon::new(I::Search)
                    .size_5()
                    .text_color(colors.muted_foreground),
            )
            .child(MutedText::new(if query.trim().is_empty() {
                "No commands available."
            } else {
                "No matching commands or books."
            }))
            .into_any_element()
    } else {
        let all_items = state.all_items.clone();
        let filtered_indices = state.filtered_indices.clone();
        div()
            .relative()
            .w_full()
            .max_h(px(360.))
            .overflow_hidden()
            .child(
                uniform_list("command-palette-list", item_count, move |range, _, _| {
                    range
                        .filter_map(|idx| {
                            let item_idx = *filtered_indices.get(idx)?;
                            let item = all_items.get(item_idx)?;
                            let is_selected = idx == selected;
                            let action = item.action.clone();
                            let on_exec = on_execute.clone();
                            Some(
                                div()
                                    .id(("palette-item", idx))
                                    .w_full()
                                    .h(px(52.))
                                    .pb(px(2.))
                                    .when(!closing, |el| {
                                        el.on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_click(
                                            move |_, window, cx| {
                                                on_exec(action.clone(), window, cx)
                                            },
                                        )
                                    })
                                    .child(
                                        div()
                                            .size_full()
                                            .px_3()
                                            .rounded_md()
                                            .cursor_pointer()
                                            .when(is_selected, |el| el.bg(colors.accent))
                                            .when(!is_selected, |el| {
                                                el.hover(move |style| style.bg(colors.secondary))
                                            })
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_3()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap_2p5()
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .px_2()
                                                            .py(px(2.))
                                                            .rounded_sm()
                                                            .border_1()
                                                            .border_color(colors.border)
                                                            .bg(if is_selected {
                                                                colors.background
                                                            } else {
                                                                colors.secondary
                                                            })
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(colors.muted_foreground)
                                                            .child(item.category),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .flex()
                                                            .flex_col()
                                                            .gap_0p5()
                                                            .child(
                                                                div()
                                                                    .text_sm()
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(colors.foreground)
                                                                    .truncate()
                                                                    .child(item.title.clone()),
                                                            )
                                                            .when(
                                                                !item.subtitle.is_empty(),
                                                                |col| {
                                                                    col.child(
                                                                    div()
                                                                        .text_xs()
                                                                        .text_color(
                                                                            colors.muted_foreground,
                                                                        )
                                                                        .truncate()
                                                                        .child(
                                                                            item.subtitle.clone(),
                                                                        ),
                                                                )
                                                                },
                                                            ),
                                                    ),
                                            )
                                            .when_some(item.shortcut, |row, shortcut| {
                                                row.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .px_2()
                                                        .py(px(2.))
                                                        .rounded_sm()
                                                        .border_1()
                                                        .border_color(colors.border)
                                                        .bg(if is_selected {
                                                            colors.background
                                                        } else {
                                                            colors.secondary
                                                        })
                                                        .text_xs()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(colors.muted_foreground)
                                                        .child(shortcut),
                                                )
                                            }),
                                    ),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .with_sizing_behavior(ListSizingBehavior::Infer)
                .w_full()
                .max_h(px(360.))
                .p_2()
                .pr_4()
                .track_scroll(&state.scroll_handle),
            )
            .child(
                div().absolute().inset_0().child(
                    Scrollbar::vertical(&state.scroll_handle)
                        .id("command-palette-scrollbar")
                        .viewport_from_layout(),
                ),
            )
            .into_any_element()
    };

    let card = div()
        .id("command-palette-card")
        .key_context("CommandPalette")
        .w(px(560.))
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
        .when(!closing, |el| {
            el.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        })
        .child(
            div()
                .p_3()
                .flex_shrink_0()
                .border_b_1()
                .border_color(colors.border)
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&state.search_input)
                            .prefix(
                                Icon::new(I::Command)
                                    .size_4()
                                    .text_color(colors.muted_foreground),
                            )
                            .cleanable(true),
                    ),
                )
                .child(
                    div()
                        .id("command-palette-esc-badge")
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.secondary)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.muted_foreground)
                        .cursor_pointer()
                        .hover(move |style| {
                            style
                                .bg(colors.secondary_hover)
                                .text_color(colors.foreground)
                        })
                        .when(!closing, |el| {
                            el.on_click(move |_, window, cx| on_close_esc(window, cx))
                        })
                        .child("Esc"),
                ),
        )
        .child(list_scroll)
        .with_animation(
            ("command-palette-card-anim", anim_gen),
            Animation::new(Duration::from_millis(if closing {
                PALETTE_EXIT_DURATION_MS
            } else {
                PALETTE_ENTER_DURATION_MS
            }))
            .with_easing(ease_out_cubic),
            move |el, delta| {
                let t = delta.clamp(0.0, 1.0);
                if closing {
                    el.mt(px(-20.0 * t)).opacity(1.0 - t)
                } else {
                    el.mt(px(-28.0 * (1.0 - t))).opacity(t)
                }
            },
        );

    let backdrop_dim = div()
        .id("command-palette-backdrop-dim")
        .absolute()
        .inset_0()
        .with_animation(
            ("command-palette-backdrop-anim", anim_gen),
            Animation::new(Duration::from_millis(if closing {
                PALETTE_EXIT_DURATION_MS
            } else {
                PALETTE_ENTER_DURATION_MS.saturating_sub(20)
            }))
            .with_easing(ease_out_cubic),
            move |el, delta| {
                let t = delta.clamp(0.0, 1.0);
                let alpha = if closing { 0.45 * (1.0 - t) } else { 0.45 * t };
                el.bg(hsla(0., 0., 0., alpha))
            },
        );

    div()
        .id("command-palette-backdrop")
        .absolute()
        .inset_0()
        .when(!closing, |el| {
            el.occlude()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    on_close_backdrop(window, cx);
                })
        })
        .child(backdrop_dim)
        .child(
            div()
                .absolute()
                .inset_0()
                .px_4()
                .pt(px(56.))
                .pb_6()
                .flex()
                .flex_col()
                .items_center()
                .child(card),
        )
        .into_any_element()
}
