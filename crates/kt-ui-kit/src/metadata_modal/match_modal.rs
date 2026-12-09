use super::{
    MetadataMatchModalState, MetadataModalCallbacks, MetadataModalTab, ModalTabCallback,
    match_covers::render_covers_tab, match_diff::render_metadata_tab,
};
use crate::components::SegmentedGroup;
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        input::Input,
    },
    prelude::FluentBuilder,
    *,
};

pub fn render_metadata_match_modal(
    state: &MetadataMatchModalState,
    callbacks: MetadataModalCallbacks,
    cx: &mut App,
) -> AnyElement {
    let colors = cx.theme().colors;
    let display_title = if state.book_title.trim().is_empty() {
        "Untitled book"
    } else {
        state.book_title.trim()
    };
    let searching = match state.active_tab {
        MetadataModalTab::Metadata => state.loading_meta,
        MetadataModalTab::Covers => state.loading_covers,
    };

    let on_close_backdrop = callbacks.on_close.clone();
    let on_close_btn = callbacks.on_close;
    let on_tab_meta = callbacks.on_switch_tab.clone();
    let on_tab_covers = callbacks.on_switch_tab;
    let on_search_bar = callbacks.on_search.clone();
    let on_search_covers = callbacks.on_search;

    let tab_pill = |id: &'static str,
                    label: &'static str,
                    active: bool,
                    target: MetadataModalTab,
                    cb: ModalTabCallback| {
        div()
            .id(id)
            .h(px(26.))
            .px_3()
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
            .on_click(move |_, window, cx| cb(target, window, cx))
            .child(label)
    };

    let tab_body: AnyElement = match state.active_tab {
        MetadataModalTab::Metadata => render_metadata_tab(
            state,
            callbacks.on_select_candidate,
            callbacks.on_toggle_field,
            callbacks.on_toggle_crop,
            callbacks.on_apply_metadata,
            colors,
        ),
        MetadataModalTab::Covers => render_covers_tab(
            state,
            callbacks.on_toggle_crop,
            on_search_covers,
            callbacks.on_apply_cover_url,
            colors,
        ),
    };

    div()
        .id("metadata-modal-backdrop")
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
                .id("metadata-modal-card")
                .key_context("MetadataModal")
                .w(px(760.))
                .max_w_full()
                .h(px(620.))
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
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(I::Sparkles)
                                        .size_4()
                                        .text_color(colors.muted_foreground),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(colors.foreground)
                                        .truncate()
                                        .child(format!("Match Metadata · {display_title}")),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .flex_shrink_0()
                                .child(SegmentedGroup::new([
                                    tab_pill(
                                        "meta-tab-metadata",
                                        "Metadata",
                                        state.active_tab == MetadataModalTab::Metadata,
                                        MetadataModalTab::Metadata,
                                        on_tab_meta,
                                    ),
                                    tab_pill(
                                        "meta-tab-covers",
                                        "Cover Gallery",
                                        state.active_tab == MetadataModalTab::Covers,
                                        MetadataModalTab::Covers,
                                        on_tab_covers,
                                    ),
                                ]))
                                .child(
                                    Button::new("meta-modal-close")
                                        .ghost()
                                        .small()
                                        .icon(I::X)
                                        .tooltip("Close")
                                        .on_click(move |_, window, cx| on_close_btn(window, cx)),
                                ),
                        ),
                )
                .child(
                    div()
                        .px_5()
                        .py_3()
                        .flex_shrink_0()
                        .border_b_1()
                        .border_color(colors.border)
                        .bg(colors.secondary)
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&state.title_input)),
                        )
                        .child(
                            div()
                                .w(px(176.))
                                .flex_shrink_0()
                                .child(Input::new(&state.author_input)),
                        )
                        .child(
                            div()
                                .w(px(136.))
                                .flex_shrink_0()
                                .child(Input::new(&state.isbn_input)),
                        )
                        .child(
                            Button::new("meta-modal-search-btn")
                                .primary()
                                .icon(I::Search)
                                .label(if searching { "Searching…" } else { "Search" })
                                .disabled(searching)
                                .on_click(move |_, window, cx| on_search_bar(window, cx)),
                        ),
                )
                .child(tab_body),
        )
        .into_any_element()
}
