mod book_row;
mod book_series_detail;
mod comic_detail;
mod comic_rows;
mod cover_cache;
mod download_row;
mod downloads;
mod search_results;
mod state;

pub use cover_cache::RemoteUrlThumbCache;
pub use state::{
    ComicDetailRow, OnlineDetailView, OnlineSearchRow, OnlineSearchState, OnlineSearchTab,
};

use super::{KindleThing, components::SegmentedGroup};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, ThemeColor,
        button::{Button, ButtonVariants as _},
        input::Input,
    },
    prelude::FluentBuilder,
    *,
};

const IMAGE_OVERSCAN_ROWS: usize = 6;

const SEARCH_ROW_H: f32 = 88.0;
const SECTION_HEADER_H: f32 = 34.0;
const COMIC_VOL_ROW_H: f32 = 72.0;
const COMIC_CH_ROW_H: f32 = 26.0;
const DOWNLOAD_IDLE_ROW_H: f32 = 84.0;
const DOWNLOAD_ACTIVE_ROW_H: f32 = 108.0;

#[derive(Clone, Copy)]
enum BookRowSource {
    SearchResult(usize),
    SeriesDetail(usize),
}

impl KindleThing {
    pub(super) fn online_search_screen(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.online_search.show_downloads {
            return self.render_downloads_screen(cx);
        }

        let colors = cx.theme().colors;
        let books_count = self
            .online_search
            .results
            .as_ref()
            .map_or(0, |r| r.books.len());
        let comics_count = self
            .online_search
            .results
            .as_ref()
            .map_or(0, |r| r.comics.len());
        let all_count = books_count + comics_count;
        let engine_ready = self.engine_ready();
        let active_tab = self.online_search.active_tab;
        let in_detail = self.online_search.detail.is_some();

        let auth_pill = self.render_online_auth_pill(cx);

        let tab_btn = |id: &'static str, label: String, tab: OnlineSearchTab, active: bool| {
            div()
                .id(id)
                .h(px(26.))
                .px_3()
                .rounded(px(5.))
                .flex()
                .items_center()
                .gap_1p5()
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
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.online_search.active_tab = tab;
                    this.online_search.detail = None;
                    this.online_search.rebuild_search_rows();
                    this.online_search.results_scroll.scroll_to_top();
                    cx.notify();
                }))
                .child(label)
        };

        let header = div()
            .w_full()
            .flex_shrink_0()
            .px_6()
            .pt_5()
            .pb_3()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.background)
            .child(
                div()
                    .w_full()
                    .max_w(px(860.))
                    .mx_auto()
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
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Search Books & Comics"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .flex_shrink_0()
                                    .child(auth_pill)
                                    .child(
                                        Button::new("online-close")
                                            .ghost()
                                            .small()
                                            .icon(I::X)
                                            .tooltip("Back to queue")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.leave_online_search(cx);
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.online_search.search_input)
                                        .prefix(
                                            Icon::new(I::Search)
                                                .size_4()
                                                .text_color(colors.muted_foreground),
                                        )
                                        .cleanable(true),
                                ),
                            )
                            .child(
                                Button::new("online-search-submit")
                                    .primary()
                                    .label(if self.online_search.loading {
                                        "Searching…"
                                    } else {
                                        "Search"
                                    })
                                    .disabled(!engine_ready)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.submit_online_search(cx);
                                    })),
                            ),
                    )
                    .child(div().flex().items_center().child(SegmentedGroup::new([
                        tab_btn(
                            "online-tab-all",
                            if all_count > 0 {
                                format!("All ({all_count})")
                            } else {
                                "All".to_owned()
                            },
                            OnlineSearchTab::All,
                            active_tab == OnlineSearchTab::All && !in_detail,
                        ),
                        tab_btn(
                            "online-tab-books",
                            if books_count > 0 {
                                format!("Books ({books_count})")
                            } else {
                                "Books".to_owned()
                            },
                            OnlineSearchTab::Books,
                            active_tab == OnlineSearchTab::Books && !in_detail,
                        ),
                        tab_btn(
                            "online-tab-comics",
                            if comics_count > 0 {
                                format!("Comics ({comics_count})")
                            } else {
                                "Comics".to_owned()
                            },
                            OnlineSearchTab::Comics,
                            active_tab == OnlineSearchTab::Comics && !in_detail,
                        ),
                    ]))),
            );

        let body: AnyElement = match self.online_search.detail.as_ref() {
            Some(OnlineDetailView::ComicSeries { .. }) => self.render_comic_detail_page(cx),
            Some(OnlineDetailView::BookSeries { .. }) => self.render_book_series_detail_page(cx),
            None => self.render_search_results_page(cx),
        };

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(header)
            .child(div().flex_1().min_h_0().overflow_hidden().child(body))
            .into_any_element()
    }

    fn render_online_auth_pill(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        if self.zlib_session.is_authenticated() {
            let label = self
                .zlib_session
                .quota_summary()
                .unwrap_or_else(|| format!("Signed in ({})", self.zlib_session.email));
            div()
                .id("online-zlib-status")
                .h(px(28.))
                .px_2p5()
                .rounded_md()
                .border_1()
                .border_color(colors.border)
                .bg(colors.secondary)
                .cursor_pointer()
                .hover(move |s| s.bg(colors.secondary_hover))
                .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx)))
                .flex()
                .items_center()
                .gap_1p5()
                .child(div().size_2().rounded_full().bg(colors.success))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.foreground)
                        .truncate()
                        .child(label),
                )
                .into_any_element()
        } else {
            Button::new("online-zlib-signin")
                .outline()
                .small()
                .icon(I::User)
                .label("Sign in to Z-Library")
                .tooltip(
                    "Sign in under Settings for Z-Library downloads (search works unauthenticated)",
                )
                .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx)))
                .into_any_element()
        }
    }
}

fn mini_badge(label: &str, colors: ThemeColor) -> Div {
    div()
        .flex_shrink_0()
        .h(px(18.))
        .px_1p5()
        .rounded_sm()
        .border_1()
        .border_color(colors.border)
        .bg(colors.secondary)
        .flex()
        .items_center()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.muted_foreground)
        .child(label.to_owned())
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut iter = s.chars();
    let prefix: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}
