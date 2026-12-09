use super::{
    BookRowSource, IMAGE_OVERSCAN_ROWS, OnlineSearchRow, OnlineSearchTab, SECTION_HEADER_H,
};
use crate::app::{
    KindleThing,
    components::{EmptyState, ProgressMeter},
    window_vlist::sticky_virtual_page,
};
use gpui_kit::{
    assets::IconName as I,
    component::{ActiveTheme as _, Icon, Sizable as _, button::Button},
    prelude::FluentBuilder,
    *,
};
use std::hash::{Hash as _, Hasher as _};

impl KindleThing {
    fn search_results_before_block(&self, block_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let loading = self.online_search.loading;
        let active_tab = self.online_search.active_tab;
        let row_count = self.online_search.search_rows.len();

        let (progress_frac, status_text, zlib_notice) =
            if let Some(ref res) = self.online_search.results {
                let frac = if res.total_sources > 0 {
                    (res.completed_sources as f32 / res.total_sources as f32).clamp(0.06, 1.0)
                } else {
                    0.15
                };
                let status = if !res.status_text.is_empty() {
                    res.status_text.clone()
                } else {
                    "Searching books & comics…".to_owned()
                };
                (frac, status, res.zlib_notice.as_deref())
            } else {
                (0.1, "Searching books & comics…".to_owned(), None)
            };

        let show_zlib_notice = matches!(active_tab, OnlineSearchTab::All | OnlineSearchTab::Books)
            && zlib_notice.is_some();

        let is_progress_block = loading && block_ix == 0;
        if is_progress_block {
            return div()
                .w_full()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.secondary)
                .px_4()
                .py_3()
                .flex()
                .flex_col()
                .gap_2()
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
                                .child(status_text),
                        )
                        .when(row_count > 0, |row| {
                            row.child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child("Updating live as more results arrive"),
                            )
                        }),
                )
                .child(ProgressMeter::new(progress_frac, px(4.)))
                .into_any_element();
        }

        if show_zlib_notice && let Some(notice) = zlib_notice {
            return div()
                .w_full()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.secondary)
                .px_4()
                .py_3()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .child(Icon::new(I::Info).size_4().text_color(colors.warning))
                        .child(
                            div()
                                .text_xs()
                                .text_color(colors.foreground)
                                .child(notice.to_owned()),
                        ),
                )
                .child(
                    Button::new("online-zlib-notice-settings")
                        .outline()
                        .small()
                        .label("Settings")
                        .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx))),
                )
                .into_any_element();
        }

        div().into_any_element()
    }

    pub(super) fn render_search_results_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let loading = self.online_search.loading;
        let active_tab = self.online_search.active_tab;
        let has_results_obj = self.online_search.results.is_some();
        let row_count = self.online_search.search_rows.len();
        let query_str = self
            .online_search
            .results
            .as_ref()
            .map(|r| r.query.as_str())
            .unwrap_or("")
            .to_owned();
        let show_zlib_notice = matches!(active_tab, OnlineSearchTab::All | OnlineSearchTab::Books)
            && self
                .online_search
                .results
                .as_ref()
                .and_then(|r| r.zlib_notice.as_deref())
                .is_some();

        let before_count = usize::from(loading) + usize::from(show_zlib_notice);
        let before_layout_key = {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            loading.hash(&mut hasher);
            show_zlib_notice.hash(&mut hasher);
            if show_zlib_notice
                && let Some(notice) = self
                    .online_search
                    .results
                    .as_ref()
                    .and_then(|r| r.zlib_notice.as_deref())
            {
                notice.hash(&mut hasher);
            }
            hasher.finish()
        };

        let item_kinds = self.online_search.search_row_kinds.clone();
        let dl_map = self.online_search.downloads_by_key.clone();

        let mut page = sticky_virtual_page(
            cx.entity().clone(),
            "online-search-results-vlist",
            &self.online_search.results_scroll,
            item_kinds,
            move |this, range, _window, cx| {
                let colors = cx.theme().colors;
                let mut rendered = Vec::with_capacity(range.len());
                for row_ix in range.clone() {
                    let Some(row) = this.online_search.search_rows.get(row_ix).cloned() else {
                        continue;
                    };
                    match row {
                        OnlineSearchRow::SectionHeader { title, top_pad } => {
                            rendered.push(
                                div()
                                    .w_full()
                                    .h(px(SECTION_HEADER_H))
                                    .px_1()
                                    .when(top_pad, |el| el.pt_3())
                                    .pb_1()
                                    .flex()
                                    .items_end()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(colors.muted_foreground)
                                            .child(title),
                                    )
                                    .into_any_element(),
                            );
                        }
                        OnlineSearchRow::Comic {
                            index,
                            is_first,
                            is_last,
                        } => {
                            let cover_url = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.comics.get(index))
                                .and_then(|c| c.cover_url.clone());
                            let cover_img = this.online_search.cover_cache.get_or_request(
                                cover_url.as_deref(),
                                None,
                                cx,
                            );
                            let Some(comic) = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.comics.get(index))
                            else {
                                continue;
                            };
                            rendered.push(this.render_comic_result_row(
                                comic, index, is_first, is_last, cover_img, cx,
                            ));
                        }
                        OnlineSearchRow::BookSeries {
                            index,
                            is_first,
                            is_last,
                        } => {
                            let (cover_url, fallback_isbn) = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.book_series.get(index))
                                .map(|g| {
                                    let isbn = g
                                        .books
                                        .iter()
                                        .find(|b| !b.isbn.trim().is_empty())
                                        .map(|b| b.isbn.clone());
                                    (g.cover_url.clone(), isbn)
                                })
                                .unwrap_or((None, None));
                            let cover_img = this.online_search.cover_cache.get_or_request(
                                cover_url.as_deref(),
                                fallback_isbn.as_deref(),
                                cx,
                            );
                            let Some(group) = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.book_series.get(index))
                            else {
                                continue;
                            };
                            rendered.push(this.render_book_series_row(
                                group, index, is_first, is_last, cover_img, cx,
                            ));
                        }
                        OnlineSearchRow::Book {
                            index,
                            is_first,
                            is_last,
                        } => {
                            let (cover_url, fallback_isbn) = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.books.get(index))
                                .map(|b| {
                                    let isbn = (!b.isbn.trim().is_empty())
                                        .then(|| b.isbn.trim().to_owned());
                                    (b.cover_url.clone(), isbn)
                                })
                                .unwrap_or((None, None));
                            let cover_img = this.online_search.cover_cache.get_or_request(
                                cover_url.as_deref(),
                                fallback_isbn.as_deref(),
                                cx,
                            );
                            let Some(book) = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.books.get(index))
                            else {
                                continue;
                            };
                            rendered.push(this.render_book_result_row(
                                book,
                                BookRowSource::SearchResult(index),
                                is_first,
                                is_last,
                                &dl_map,
                                cover_img,
                                cx,
                            ));
                        }
                    }
                }
                let total_rows = this.online_search.search_rows.len();
                let below = range.end
                    ..range
                        .end
                        .saturating_add(IMAGE_OVERSCAN_ROWS)
                        .min(total_rows);
                let above = range.start.saturating_sub(IMAGE_OVERSCAN_ROWS)..range.start;
                for row_ix in below.chain(above.rev()) {
                    let Some(row) = this.online_search.search_rows.get(row_ix).cloned() else {
                        continue;
                    };
                    match row {
                        OnlineSearchRow::SectionHeader { .. } => {}
                        OnlineSearchRow::Comic { index, .. } => {
                            let url = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.comics.get(index))
                                .and_then(|c| c.cover_url.clone());
                            this.online_search
                                .cover_cache
                                .prefetch(url.as_deref(), None, None, cx);
                        }
                        OnlineSearchRow::BookSeries { index, .. } => {
                            let (url, isbn) = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.book_series.get(index))
                                .map(|g| {
                                    let isbn = g
                                        .books
                                        .iter()
                                        .find(|b| !b.isbn.trim().is_empty())
                                        .map(|b| b.isbn.clone());
                                    (g.cover_url.clone(), isbn)
                                })
                                .unwrap_or((None, None));
                            this.online_search.cover_cache.prefetch(
                                url.as_deref(),
                                None,
                                isbn.as_deref(),
                                cx,
                            );
                        }
                        OnlineSearchRow::Book { index, .. } => {
                            let (url, isbn) = this
                                .online_search
                                .results
                                .as_ref()
                                .and_then(|r| r.books.get(index))
                                .map(|b| {
                                    let isbn = (!b.isbn.trim().is_empty())
                                        .then(|| b.isbn.trim().to_owned());
                                    (b.cover_url.clone(), isbn)
                                })
                                .unwrap_or((None, None));
                            this.online_search.cover_cache.prefetch(
                                url.as_deref(),
                                None,
                                isbn.as_deref(),
                                cx,
                            );
                        }
                    }
                }
                rendered
            },
        )
        .max_width(px(860.))
        .pad_x(px(24.))
        .pad_top(px(16.))
        .pad_bottom(px(32.));

        if before_count > 0 {
            page = page.before_blocks(
                cx.entity().clone(),
                before_layout_key,
                before_count,
                px(10.),
                px(12.),
                |this, block_ix, _window, cx| this.search_results_before_block(block_ix, cx),
            );
        }

        if row_count == 0 && !loading {
            let empty_msg = if has_results_obj && !query_str.is_empty() {
                format!("No matches found for \"{query_str}\"")
            } else {
                "Search for any book, novel series, manga, or comic above".to_owned()
            };
            page = page.after(
                div()
                    .w_full()
                    .py_12()
                    .child(EmptyState::new(I::Search, empty_msg)),
            );
        }

        page.into_any_element()
    }
}
