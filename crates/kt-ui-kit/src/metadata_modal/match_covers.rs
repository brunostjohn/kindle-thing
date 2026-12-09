use super::{
    MetadataMatchModalState, ModalActionCallback, ModalCoverApplyCallback,
    match_apply::preview_text,
};
use crate::components::{EmptyState, MutedText};
use gpui_kit::{
    assets::IconName as I,
    component::{
        Disableable as _, Icon, Sizable as _, ThemeColor,
        button::{Button, ButtonVariants as _},
        scroll::Scrollbar,
        switch::Switch,
    },
    *,
};

pub(super) fn cover_url_caption(raw_url: &str) -> String {
    if let Ok(parsed) = url::Url::parse(raw_url.trim())
        && let Some(host) = parsed.host_str()
    {
        let path = parsed.path();
        let mut chars = path.chars();
        let head: String = chars.by_ref().take(42).collect();
        return if chars.next().is_some() {
            format!("{host}{head}…")
        } else {
            format!("{host}{head}")
        };
    }
    preview_text(raw_url, 64)
}

pub(super) fn render_covers_tab(
    state: &MetadataMatchModalState,
    on_toggle_crop: ModalActionCallback,
    on_search_covers: ModalActionCallback,
    on_apply_cover_url: ModalCoverApplyCallback,
    colors: ThemeColor,
) -> AnyElement {
    let crop_enabled = state.crop_cover_to_kindle;
    let covers_body: AnyElement = if state.loading_covers {
        div()
            .flex_1()
            .min_h_0()
            .p_4()
            .flex()
            .items_center()
            .justify_center()
            .child(MutedText::new(
                "Searching Apple Books, Open Library, Google Books, AniList, and MangaDex for covers…",
            ))
            .into_any_element()
    } else if state.cover_candidates.is_empty() {
        div()
            .flex_1()
            .min_h_0()
            .p_4()
            .flex()
            .items_center()
            .justify_center()
            .child(EmptyState::new(I::Image, "No cover candidates found"))
            .into_any_element()
    } else {
        let covers_rc = state.cover_candidates.clone();
        let captions_rc = state.cover_captions.clone();
        let count = covers_rc.len();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(
                uniform_list("cover-gallery-list", count, move |range, _, _| {
                    range
                        .filter_map(|idx| {
                            let cov = covers_rc.get(idx)?;
                            let url = cov.url.clone();
                            let on_apply = on_apply_cover_url.clone();
                            let caption = captions_rc
                                .get(idx)
                                .cloned()
                                .unwrap_or_else(|| cover_url_caption(&cov.url));
                            Some(
                                div()
                                    .id(("cover-cand", idx))
                                    .w_full()
                                    .h(px(90.))
                                    .pb_2()
                                    .child(
                                    div()
                                        .size_full()
                                        .p_3()
                                        .rounded_lg()
                                        .border_1()
                                        .border_color(colors.border)
                                        .bg(colors.background)
                                        .hover(move |s| s.bg(colors.secondary))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_3()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_3()
                                                .flex_1()
                                                .min_w_0()
                                                .child(
                                                    div()
                                                        .w(px(40.))
                                                        .h(px(56.))
                                                        .flex_shrink_0()
                                                        .rounded_sm()
                                                        .border_1()
                                                        .border_color(colors.border)
                                                        .bg(colors.secondary)
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .child(
                                                            Icon::new(I::Image)
                                                                .size_5()
                                                                .text_color(
                                                                    colors.muted_foreground,
                                                                ),
                                                        ),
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
                                                                .gap_2()
                                                                .min_w_0()
                                                                .child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .px(px(6.))
                                                                        .py(px(1.))
                                                                        .rounded_sm()
                                                                        .border_1()
                                                                        .border_color(colors.border)
                                                                        .bg(colors.secondary)
                                                                        .text_xs()
                                                                        .font_weight(
                                                                            FontWeight::MEDIUM,
                                                                        )
                                                                        .text_color(
                                                                            colors.muted_foreground,
                                                                        )
                                                                        .child(cov.source.clone()),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_sm()
                                                                        .font_weight(
                                                                            FontWeight::MEDIUM,
                                                                        )
                                                                        .text_color(
                                                                            colors.foreground,
                                                                        )
                                                                        .truncate()
                                                                        .child(cov.label.clone()),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(colors.muted_foreground)
                                                                .truncate()
                                                                .child(caption),
                                                        ),
                                                ),
                                        )
                                        .child(
                                            Button::new(("apply-cover-btn", idx))
                                                .primary()
                                                .small()
                                                .icon(I::Download)
                                                .label("Apply Cover")
                                                .on_click(move |_, window, cx| {
                                                    on_apply(url.clone(), crop_enabled, window, cx)
                                                }),
                                        ),
                                ),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .size_full()
                .p_4()
                .pr_5()
                .track_scroll(&state.covers_scroll),
            )
            .child(
                div().absolute().inset_0().child(
                    Scrollbar::vertical(&state.covers_scroll)
                        .id("cover-gallery-scrollbar")
                        .viewport_from_layout(),
                ),
            )
            .into_any_element()
    };

    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .child(
            div()
                .px_5()
                .py_2()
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
                            Switch::new("cover-gallery-crop-switch")
                                .small()
                                .checked(crop_enabled)
                                .color(colors.primary)
                                .accessibility_label("Crop to Kindle 2:3 ratio")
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
                                .child("Crop to Kindle 2:3 ratio"),
                        ),
                )
                .child(
                    Button::new("cover-gallery-refresh")
                        .outline()
                        .small()
                        .icon(I::RotateCw)
                        .label(if state.loading_covers {
                            "Refreshing…"
                        } else {
                            "Refresh covers"
                        })
                        .disabled(state.loading_covers)
                        .on_click(move |_, window, cx| on_search_covers(window, cx)),
                ),
        )
        .child(covers_body)
        .into_any_element()
}
