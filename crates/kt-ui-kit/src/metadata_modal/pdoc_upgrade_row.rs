use super::ModalIndexCallback;
use gpui_kit::{
    assets::IconName as I,
    component::{
        Icon, Sizable as _, ThemeColor,
        button::Button,
        input::{Input, InputState},
    },
    prelude::FluentBuilder,
    *,
};
use kt_device::pdoc_upgrade::{PdocMatchConfidence, PdocUpgradeCandidate};

pub(super) fn render_pdoc_upgrade_row(
    ix: usize,
    item: &PdocUpgradeCandidate,
    asin_input: Option<&Entity<InputState>>,
    on_toggle: ModalIndexCallback,
    colors: ThemeColor,
) -> Stateful<Div> {
    let can_toggle = item.proposed_asin.is_some();
    let search_title = item.title.clone();
    let search_author = item.author.clone();

    let (badge_bg, badge_border, badge_fg) = match item.confidence {
        PdocMatchConfidence::Exact | PdocMatchConfidence::High => (
            colors.success.opacity(0.14),
            colors.success.opacity(0.35),
            colors.success,
        ),
        PdocMatchConfidence::Manual => (
            colors.secondary,
            colors.ring.opacity(0.55),
            colors.foreground,
        ),
        PdocMatchConfidence::NeedsReview => (
            colors.warning.opacity(0.14),
            colors.warning.opacity(0.4),
            colors.warning,
        ),
        PdocMatchConfidence::NoMatch => (colors.secondary, colors.border, colors.muted_foreground),
    };

    let show_matched_line = !item.matched_title.trim().is_empty()
        && item.source != "Embedded in KFX"
        && item.source != "Manual";

    let matched_summary = if show_matched_line {
        let mut parts = vec![format!("Matched: {}", item.matched_title.trim())];
        if !item.matched_author.trim().is_empty() {
            parts.push(item.matched_author.trim().to_owned());
        }
        if !item.source.trim().is_empty() {
            parts.push(item.source.trim().to_owned());
        }
        parts.join(" · ")
    } else if !item.source.trim().is_empty()
        && item.source != "Manual"
        && item.proposed_asin.is_some()
    {
        format!("Source: {}", item.source.trim())
    } else {
        String::new()
    };

    div()
        .id(("pdoc-upgrade-row", ix))
        .w_full()
        .rounded_lg()
        .border_1()
        .border_color(if item.enabled && can_toggle {
            colors.ring.opacity(0.45)
        } else {
            colors.border
        })
        .bg(if item.enabled && can_toggle {
            colors.secondary.opacity(0.55)
        } else {
            colors.background
        })
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_start()
                .gap_2p5()
                .child(
                    div()
                        .id(("pdoc-upgrade-chk", ix))
                        .mt(px(1.))
                        .flex_shrink_0()
                        .when(can_toggle, |el| {
                            el.cursor_pointer()
                                .on_click(move |_, window, cx| on_toggle(ix, window, cx))
                        })
                        .child(
                            Icon::new(if item.enabled && can_toggle {
                                I::SquareCheck
                            } else {
                                I::Square
                            })
                            .size_4()
                            .text_color(
                                if item.enabled && can_toggle {
                                    colors.foreground
                                } else if can_toggle {
                                    colors.muted_foreground
                                } else {
                                    colors.muted_foreground.opacity(0.4)
                                },
                            ),
                        ),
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
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(colors.foreground)
                                                .truncate()
                                                .child(item.title.clone()),
                                        )
                                        .when(!item.author.is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(colors.muted_foreground)
                                                    .truncate()
                                                    .child(format!("· {}", item.author)),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .when_some(item.proposed_asin.clone(), |el, asin| {
                                            el.child(
                                                div()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(colors.background)
                                                    .border_1()
                                                    .border_color(colors.border)
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(colors.foreground)
                                                    .child(asin),
                                            )
                                        })
                                        .when(item.cover_verified == Some(true), |el| {
                                            el.child(
                                                div()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded_sm()
                                                    .bg(colors.success.opacity(0.12))
                                                    .border_1()
                                                    .border_color(colors.success.opacity(0.32))
                                                    .text_xs()
                                                    .text_color(colors.success)
                                                    .child("Cover verified"),
                                            )
                                        })
                                        .child(
                                            div()
                                                .px_2()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(badge_bg)
                                                .border_1()
                                                .border_color(badge_border)
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(badge_fg)
                                                .child(item.confidence.badge_label()),
                                        ),
                                ),
                        )
                        .when(!matched_summary.is_empty(), |col| {
                            col.child(
                                div()
                                    .text_xs()
                                    .text_color(colors.foreground.opacity(0.85))
                                    .truncate()
                                    .child(matched_summary),
                            )
                        })
                        .when(!item.reason.is_empty(), |col| {
                            col.child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child(item.reason.clone()),
                            )
                        }),
                ),
        )
        .when_some(item.warning.clone(), |card, warning| {
            card.child(
                div()
                    .ml_6()
                    .px_2p5()
                    .py_1p5()
                    .rounded_md()
                    .bg(colors.warning.opacity(0.1))
                    .border_1()
                    .border_color(colors.warning.opacity(0.4))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Icon::new(I::CircleAlert)
                            .size_3p5()
                            .flex_shrink_0()
                            .text_color(colors.warning),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(colors.warning)
                            .child(warning),
                    ),
            )
        })
        .child(
            div()
                .ml_6()
                .flex()
                .items_center()
                .gap_2()
                .when_some(asin_input, |row, input| {
                    row.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(input).small().cleanable(true)),
                    )
                })
                .child(
                    Button::new(("pdoc-find-amazon", ix))
                        .outline()
                        .small()
                        .icon(I::Search)
                        .label("Find on Amazon")
                        .tooltip("Search Kindle Store for this book's B… ASIN")
                        .on_click(move |_, _, _| {
                            let url =
                                kt_metadata::amazon_search_url(&search_title, &search_author, "");
                            kt_core::fs_util::open_url(&url);
                        }),
                ),
        )
}
