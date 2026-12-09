use super::{BookRowSource, IMAGE_OVERSCAN_ROWS, OnlineDetailView};
use crate::app::{KindleThing, components::MutedText, window_vlist::sticky_virtual_page};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    *,
};
use std::hash::{Hash as _, Hasher as _};

impl KindleThing {
    fn book_series_before_block(&self, block_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        match block_ix {
            0 => div()
                .flex()
                .items_center()
                .child(
                    Button::new("book-series-back")
                        .ghost()
                        .small()
                        .icon(I::ChevronLeft)
                        .label("Back to search")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.online_search.detail = None;
                            this.online_search.results_scroll.scroll_to_top();
                            cx.notify();
                        })),
                )
                .into_any_element(),
            1 => {
                let Some(OnlineDetailView::BookSeries {
                    series_name,
                    author,
                    loading,
                    group,
                    ..
                }) = self.online_search.detail.as_ref()
                else {
                    return div().into_any_element();
                };
                let books_count = group.as_ref().map_or(0, |g| g.books.len());
                let book_word = if books_count == 1 { "book" } else { "books" };
                let subtitle = if author.is_empty() {
                    format!("{books_count} {book_word}")
                } else {
                    format!("{author} · {books_count} {book_word}")
                };

                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_4()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(series_name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        Button::new("book-series-detail-dl-all")
                            .primary()
                            .small()
                            .icon(I::Download)
                            .label(if books_count == 0 {
                                "Download series".to_owned()
                            } else {
                                format!("Download all {books_count} {book_word}")
                            })
                            .disabled(*loading || books_count == 0)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(OnlineDetailView::BookSeries {
                                    series_name,
                                    author,
                                    language,
                                    group,
                                    ..
                                }) = this.online_search.detail.as_ref()
                                {
                                    let s_name = series_name.clone();
                                    let s_author = author.clone();
                                    let s_lang = language.clone();
                                    let seed =
                                        group.as_ref().map(|g| g.books.clone()).unwrap_or_default();
                                    this.enqueue_online_book_series(
                                        s_name, s_author, s_lang, seed, cx,
                                    );
                                }
                            })),
                    )
                    .into_any_element()
            }
            _ => div().into_any_element(),
        }
    }

    pub(super) fn render_book_series_detail_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let (loading, books_count, error, before_layout_key) =
            match self.online_search.detail.as_ref() {
                Some(OnlineDetailView::BookSeries {
                    series_name,
                    author,
                    loading,
                    group,
                    error,
                    ..
                }) => {
                    let count = group.as_ref().map_or(0, |g| g.books.len());
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    series_name.hash(&mut hasher);
                    author.hash(&mut hasher);
                    (*loading).hash(&mut hasher);
                    count.hash(&mut hasher);
                    (*loading, count, error.clone(), hasher.finish())
                }
                _ => return div().into_any_element(),
            };

        let dl_map = self.online_search.downloads_by_key.clone();
        let item_kinds = self.online_search.book_series_kinds.clone();

        let mut page = sticky_virtual_page(
            cx.entity().clone(),
            "online-book-series-vlist",
            &self.online_search.detail_scroll,
            item_kinds,
            move |this, range, _window, cx| {
                let mut rendered = Vec::with_capacity(range.len());
                for idx in range.clone() {
                    let (cover_url, fallback_isbn, total) = this
                        .online_search
                        .detail
                        .as_ref()
                        .and_then(|d| {
                            if let OnlineDetailView::BookSeries { group: Some(g), .. } = d {
                                g.books.get(idx).map(|b| {
                                    let isbn = (!b.isbn.trim().is_empty())
                                        .then(|| b.isbn.trim().to_owned());
                                    (b.cover_url.clone(), isbn, g.books.len())
                                })
                            } else {
                                None
                            }
                        })
                        .unwrap_or((None, None, 0));
                    if total == 0 {
                        continue;
                    }
                    let cover_img = this.online_search.cover_cache.get_or_request(
                        cover_url.as_deref(),
                        fallback_isbn.as_deref(),
                        cx,
                    );
                    let Some(book) = this.online_search.detail.as_ref().and_then(|d| {
                        if let OnlineDetailView::BookSeries { group: Some(g), .. } = d {
                            g.books.get(idx)
                        } else {
                            None
                        }
                    }) else {
                        continue;
                    };
                    rendered.push(this.render_book_result_row(
                        book,
                        BookRowSource::SeriesDetail(idx),
                        idx == 0,
                        idx + 1 == total,
                        &dl_map,
                        cover_img,
                        cx,
                    ));
                }
                let total_books = this
                    .online_search
                    .detail
                    .as_ref()
                    .and_then(|d| match d {
                        OnlineDetailView::BookSeries { group: Some(g), .. } => Some(g.books.len()),
                        _ => None,
                    })
                    .unwrap_or(0);
                let below = range.end
                    ..range
                        .end
                        .saturating_add(IMAGE_OVERSCAN_ROWS)
                        .min(total_books);
                let above = range.start.saturating_sub(IMAGE_OVERSCAN_ROWS)..range.start;
                for idx in below.chain(above.rev()) {
                    let (url, isbn) = this
                        .online_search
                        .detail
                        .as_ref()
                        .and_then(|d| match d {
                            OnlineDetailView::BookSeries { group: Some(g), .. } => {
                                g.books.get(idx).map(|b| {
                                    let isbn = (!b.isbn.trim().is_empty())
                                        .then(|| b.isbn.trim().to_owned());
                                    (b.cover_url.clone(), isbn)
                                })
                            }
                            _ => None,
                        })
                        .unwrap_or((None, None));
                    this.online_search.cover_cache.prefetch(
                        url.as_deref(),
                        None,
                        isbn.as_deref(),
                        cx,
                    );
                }
                rendered
            },
        )
        .max_width(px(860.))
        .pad_x(px(24.))
        .pad_top(px(16.))
        .pad_bottom(px(32.))
        .before_blocks(
            cx.entity().clone(),
            before_layout_key,
            2,
            px(14.),
            px(12.),
            |this, block_ix, _window, cx| this.book_series_before_block(block_ix, cx),
        );

        if loading {
            page = page.after(
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_5()
                    .child(MutedText::new("Finding all books in this series…")),
            );
        } else if let Some(err) = error {
            page = page.after(
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.secondary)
                    .p_4()
                    .child(div().text_sm().text_color(colors.warning).child(err)),
            );
        } else if books_count == 0 {
            page = page.after(
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_4()
                    .child(MutedText::new("No individual books found for this series.")),
            );
        }

        page.into_any_element()
    }
}
