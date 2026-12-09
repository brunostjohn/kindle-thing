use super::{
    MetadataMatchModalState, ModalActionCallback, ModalFieldToggleCallback, ModalIndexCallback,
};
use crate::components::{EmptyState, MutedText};
use gpui_kit::{
    assets::IconName as I,
    component::{
        Disableable as _, Icon, Sizable as _, ThemeColor,
        button::{Button, ButtonVariants as _},
        scroll::{ScrollableElement as _, Scrollbar},
        switch::Switch,
    },
    prelude::FluentBuilder,
    *,
};

pub(super) fn render_metadata_tab(
    state: &MetadataMatchModalState,
    on_select_candidate: ModalIndexCallback,
    on_toggle_field: ModalFieldToggleCallback,
    on_toggle_crop: ModalActionCallback,
    on_apply_metadata: ModalActionCallback,
    colors: ThemeColor,
) -> AnyElement {
    let selected_idx = if state.candidates.is_empty() {
        0
    } else {
        state.selected_candidate.min(state.candidates.len() - 1)
    };
    let selected_cand = state.candidates.get(selected_idx);

    let left_pane: AnyElement = if state.loading_meta {
        div()
            .p_4()
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .child(MutedText::new("Searching metadata providers…"))
            .into_any_element()
    } else if state.candidates.is_empty() {
        div()
            .p_4()
            .child(MutedText::new(
                "No matches found. Edit the search fields above and try again.",
            ))
            .into_any_element()
    } else {
        let candidates_rc = state.candidates.clone();
        let total_cands = candidates_rc.len();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(
                list(state.candidates_list.clone(), move |idx, _, _| {
                    let Some(cand) = candidates_rc.get(idx) else {
                        return div().into_any_element();
                    };
                    let is_selected = idx == selected_idx;
                    let on_select = on_select_candidate.clone();
                    let score_pct = cand.score.min(100);
                    let meta_line = match (
                        cand.pub_date.trim().is_empty(),
                        cand.edition_note.trim().is_empty(),
                    ) {
                        (false, false) => {
                            format!("{} · {}", cand.pub_date.trim(), cand.edition_note.trim())
                        }
                        (false, true) => cand.pub_date.trim().to_owned(),
                        (true, false) => cand.edition_note.trim().to_owned(),
                        (true, true) => String::new(),
                    };

                    div()
                        .w_full()
                        .pl_2()
                        .pr_4()
                        .when(idx == 0, |el| el.pt_2())
                        .pb(if idx + 1 == total_cands {
                            px(8.)
                        } else {
                            px(6.)
                        })
                        .child(
                            div()
                                .id(("meta-cand", idx))
                                .w_full()
                                .p_2p5()
                                .rounded_md()
                                .border_1()
                                .border_color(if is_selected {
                                    colors.ring
                                } else {
                                    colors.border
                                })
                                .bg(if is_selected {
                                    colors.accent
                                } else {
                                    colors.background
                                })
                                .cursor_pointer()
                                .when(!is_selected, |el| el.hover(move |s| s.bg(colors.secondary)))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .on_click(move |_, window, cx| on_select(idx, window, cx))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            div()
                                                .px(px(6.))
                                                .py(px(1.))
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
                                                .child(cand.source.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(if score_pct >= 80 {
                                                    colors.success
                                                } else {
                                                    colors.muted_foreground
                                                })
                                                .child(format!("{score_pct}%")),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.foreground)
                                        .truncate()
                                        .child(cand.title.clone()),
                                )
                                .when(!cand.author.trim().is_empty(), |card| {
                                    card.child(
                                        div()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .truncate()
                                            .child(cand.author.clone()),
                                    )
                                })
                                .when(!meta_line.is_empty(), |card| {
                                    card.child(
                                        div()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .truncate()
                                            .child(meta_line),
                                    )
                                }),
                        )
                        .into_any_element()
                })
                .size_full(),
            )
            .child(
                div().absolute().inset_0().child(
                    Scrollbar::vertical(&state.candidates_list)
                        .id("meta-candidates-scrollbar")
                        .viewport_from_layout(),
                ),
            )
            .into_any_element()
    };

    let right_pane: AnyElement = if let Some(cand) = selected_cand {
        let visible_rows = &state.cached_diff_rows;
        let can_apply = visible_rows
            .iter()
            .any(|row| row.changed && state.fields.is_selected(row.field_key));

        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("meta-diff-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(
                        div()
                            .w_full()
                            .p_4()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .pb_1()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(colors.foreground)
                                            .truncate()
                                            .child(format!("{} · {}", cand.title, cand.source)),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .flex_shrink_0()
                                            .child("Click fields to toggle"),
                                    ),
                            )
                            .children(visible_rows.iter().enumerate().map(|(row_ix, row)| {
                                let checked = state.fields.is_selected(row.field_key);
                                let key = row.field_key;
                                let on_toggle = on_toggle_field.clone();
                                let highlight = row.changed && checked;
                                div()
                                    .id(("meta-diff-row", row_ix))
                                    .w_full()
                                    .overflow_hidden()
                                    .p_2p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(if highlight {
                                        colors.ring
                                    } else {
                                        colors.border
                                    })
                                    .bg(if highlight {
                                        colors.secondary
                                    } else {
                                        colors.background
                                    })
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(colors.secondary_hover))
                                    .flex()
                                    .items_start()
                                    .gap_2p5()
                                    .on_click(move |_, window, cx| on_toggle(key, window, cx))
                                    .child(
                                        Icon::new(if checked { I::SquareCheck } else { I::Square })
                                            .size_4()
                                            .mt_0p5()
                                            .text_color(if checked {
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
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(colors.foreground)
                                                            .child(row.label),
                                                    )
                                                    .when(row.changed, |hdr| {
                                                        hdr.child(
                                                            div()
                                                                .text_xs()
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(colors.success)
                                                                .child("Changed"),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .w_full()
                                                    .min_w_0()
                                                    .flex()
                                                    .flex_wrap()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .text_xs()
                                                    .child(
                                                        div()
                                                            .max_w_full()
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_color(colors.muted_foreground)
                                                            .child(row.before.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .text_color(colors.muted_foreground)
                                                            .child("→"),
                                                    )
                                                    .child(
                                                        div()
                                                            .max_w_full()
                                                            .min_w_0()
                                                            .truncate()
                                                            .when(row.changed, |el| {
                                                                el.font_weight(FontWeight::MEDIUM)
                                                            })
                                                            .text_color(if row.changed {
                                                                colors.foreground
                                                            } else {
                                                                colors.muted_foreground
                                                            })
                                                            .child(row.after.clone()),
                                                    ),
                                            ),
                                    )
                            })),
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
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Switch::new("meta-modal-crop-cover")
                                    .small()
                                    .checked(state.crop_cover_to_kindle)
                                    .color(colors.primary)
                                    .accessibility_label("Crop cover to 2:3")
                                    .on_change(move |_, window, cx| on_toggle_crop(window, cx)),
                            )
                            .child(
                                Icon::new(I::Crop)
                                    .size_4()
                                    .text_color(colors.muted_foreground),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.foreground)
                                    .child("Crop cover to 2:3"),
                            ),
                    )
                    .child(
                        Button::new("meta-modal-apply")
                            .primary()
                            .small()
                            .icon(I::Check)
                            .label("Apply Selected Fields")
                            .disabled(!can_apply)
                            .on_click(move |_, window, cx| on_apply_metadata(window, cx)),
                    ),
            )
            .into_any_element()
    } else {
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .child(EmptyState::new(
                I::BookMarked,
                if state.loading_meta {
                    "Searching metadata sources…"
                } else {
                    "Select a match to review field changes"
                },
            ))
            .into_any_element()
    };

    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .child(
            div()
                .w(px(260.))
                .flex_shrink_0()
                .h_full()
                .border_r_1()
                .border_color(colors.border)
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(left_pane),
        )
        .child(right_pane)
        .into_any_element()
}
