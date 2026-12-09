use super::{BookRowSource, OnlineDetailView, SEARCH_ROW_H, mini_badge, truncate_chars};
use crate::{
    app::{KindleThing, components::BookCoverThumb},
    engine::{
        downloads::{DownloadTaskSnapshot, DownloadTaskStatus},
        zlibrary::{BookSeriesGroup, ZlibBook},
    },
};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    prelude::FluentBuilder,
    *,
};
use std::{collections::HashMap, sync::Arc};

impl KindleThing {
    pub(super) fn render_book_series_row(
        &self,
        group: &BookSeriesGroup,
        idx: usize,
        is_first: bool,
        is_last: bool,
        cover_img: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;

        let book_word = if group.books.len() == 1 {
            "book"
        } else {
            "books"
        };
        let subtitle =
            if group.author.is_empty() || group.author.eq_ignore_ascii_case(&group.series_name) {
                format!("{}+ {book_word}", group.books.len())
            } else {
                format!("{} · {}+ {book_word}", group.author, group.books.len())
            };

        div()
            .id(SharedString::from(format!("book-series-card-{idx}")))
            .w_full()
            .h(px(SEARCH_ROW_H))
            .overflow_hidden()
            .px_4()
            .border_x_1()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.secondary)
            .when(is_first, |el| el.border_t_1().rounded_t_lg())
            .when(is_last, |el| el.rounded_b_lg())
            .cursor_pointer()
            .hover(move |s| s.bg(colors.accent.opacity(0.45)))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(g) = this
                    .online_search
                    .results
                    .as_ref()
                    .and_then(|r| r.book_series.get(idx))
                    .cloned()
                {
                    this.open_online_book_series(g.series_name, g.author, g.language, g.books, cx);
                }
            }))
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
                    .child(BookCoverThumb::new(cover_img, px(44.), px(64.)))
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
                                    .gap_1p5()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .truncate()
                                            .child(group.series_name.clone()),
                                    )
                                    .child(mini_badge("Book Series", colors)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .truncate()
                                    .child(subtitle),
                            ),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("book-series-actions-{idx}")))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .flex_shrink_0()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new(SharedString::from(format!("book-series-dl-{idx}")))
                            .primary()
                            .small()
                            .icon(I::Download)
                            .label("Download series")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(g) = this
                                    .online_search
                                    .results
                                    .as_ref()
                                    .and_then(|r| r.book_series.get(idx))
                                    .cloned()
                                {
                                    this.enqueue_online_book_series(
                                        g.series_name,
                                        g.author,
                                        g.language,
                                        g.books,
                                        cx,
                                    );
                                }
                            })),
                    ),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_book_result_row(
        &self,
        book: &ZlibBook,
        row_source: BookRowSource,
        is_first: bool,
        is_last: bool,
        dl_map: &HashMap<String, DownloadTaskSnapshot>,
        cover_img: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let idx = match row_source {
            BookRowSource::SearchResult(i) | BookRowSource::SeriesDetail(i) => i,
        };
        let dl_key = format!("book:{}", book.dedupe_key());
        let dl_state = dl_map.get(&dl_key);
        let kindle_match = self.match_online_book_on_kindle(book).cloned();
        let in_queue = self.is_online_book_in_queue(book);

        let mut meta_parts: Vec<&str> = Vec::with_capacity(5);
        if !book.author.is_empty() && !book.author.trim().eq_ignore_ascii_case(book.title.trim()) {
            meta_parts.push(book.author.as_str());
        }
        if !book.year.is_empty() {
            meta_parts.push(book.year.as_str());
        }
        if !book.filesize_label.is_empty() {
            meta_parts.push(book.filesize_label.as_str());
        }
        if !book.language.is_empty() {
            meta_parts.push(book.language.as_str());
        }
        if !book.publisher.is_empty() {
            meta_parts.push(book.publisher.as_str());
        }

        let series_pill_label = if !book.series.is_empty() {
            if !book.volume.is_empty() {
                Some(format!("{} #{}", book.series, book.volume))
            } else {
                Some(book.series.clone())
            }
        } else {
            None
        };

        let (btn_label, btn_disabled) = match dl_state.map(|t| t.status) {
            Some(DownloadTaskStatus::Queued) => ("Queued".to_owned(), true),
            Some(DownloadTaskStatus::Downloading) => {
                let pct = (dl_state.unwrap().progress * 100.0).round() as u32;
                (
                    if pct > 0 {
                        format!("{pct}%")
                    } else {
                        "Downloading…".to_owned()
                    },
                    true,
                )
            }
            Some(DownloadTaskStatus::Completed) => ("Added".to_owned(), true),
            _ => ("Download".to_owned(), false),
        };

        let lookup_book = |this: &KindleThing, src: BookRowSource| -> Option<ZlibBook> {
            match src {
                BookRowSource::SearchResult(i) => this
                    .online_search
                    .results
                    .as_ref()
                    .and_then(|r| r.books.get(i))
                    .cloned(),
                BookRowSource::SeriesDetail(i) => {
                    this.online_search.detail.as_ref().and_then(|d| {
                        if let OnlineDetailView::BookSeries { group: Some(g), .. } = d {
                            g.books.get(i).cloned()
                        } else {
                            None
                        }
                    })
                }
            }
        };

        div()
            .id(SharedString::from(format!("online-book-row-{idx}")))
            .w_full()
            .h(px(SEARCH_ROW_H))
            .overflow_hidden()
            .px_4()
            .border_x_1()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.background)
            .when(is_first, |el| el.border_t_1().rounded_t_lg())
            .when(is_last, |el| el.rounded_b_lg())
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
                    .child(BookCoverThumb::new(cover_img, px(44.), px(64.)))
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
                                    .gap_1p5()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .truncate()
                                            .child(book.title.clone()),
                                    )
                                    .child(mini_badge(&book.display_extension(), colors))
                                    .when_some(kindle_match, |row, km| {
                                        let (label, fg, bg) = if km.is_upgradeable_to_kfx() {
                                            (
                                                format!("Upgrade {} → KFX", km.format),
                                                colors.primary,
                                                colors.primary.opacity(0.14),
                                            )
                                        } else if km.is_drm_protected {
                                            (
                                                "On Kindle (DRM)".to_owned(),
                                                colors.warning,
                                                colors.warning.opacity(0.14),
                                            )
                                        } else {
                                            (
                                                "On Kindle".to_owned(),
                                                colors.success,
                                                colors.success.opacity(0.14),
                                            )
                                        };
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .h(px(18.))
                                                .px_1p5()
                                                .rounded_sm()
                                                .bg(bg)
                                                .flex()
                                                .items_center()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(fg)
                                                .child(label),
                                        )
                                    })
                                    .when(in_queue, |row| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .h(px(18.))
                                                .px_1p5()
                                                .rounded_sm()
                                                .bg(colors.secondary)
                                                .border_1()
                                                .border_color(colors.border)
                                                .flex()
                                                .items_center()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(colors.muted_foreground)
                                                .child("In Queue"),
                                        )
                                    })
                                    .when_some(series_pill_label, |row, label| {
                                        row.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "book-series-pill-{idx}"
                                                )))
                                                .flex_shrink_0()
                                                .h(px(18.))
                                                .px_1p5()
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(colors.ring.opacity(0.45))
                                                .bg(colors.secondary)
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(colors.secondary_hover))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Some(b) = lookup_book(this, row_source) {
                                                        this.open_online_book_series(
                                                            b.series.clone(),
                                                            b.author.clone(),
                                                            b.language.clone(),
                                                            vec![b],
                                                            cx,
                                                        );
                                                    }
                                                }))
                                                .flex()
                                                .items_center()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(colors.foreground)
                                                .child(truncate_chars(&label, 28)),
                                        )
                                    }),
                            )
                            .when(!meta_parts.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .truncate()
                                        .child(meta_parts.join(" · ")),
                                )
                            })
                            .when(!book.description.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground.opacity(0.85))
                                        .truncate()
                                        .child(truncate_chars(&book.description, 120)),
                                )
                            }),
                    ),
            )
            .child(
                div().flex().items_center().gap_1p5().flex_shrink_0().child(
                    Button::new(SharedString::from(format!("book-dl-btn-{idx}")))
                        .outline()
                        .small()
                        .icon(
                            if dl_state.is_some_and(|t| t.status == DownloadTaskStatus::Completed) {
                                I::Check
                            } else {
                                I::Download
                            },
                        )
                        .label(btn_label)
                        .disabled(btn_disabled)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(b) = lookup_book(this, row_source) {
                                this.enqueue_online_book(b, cx);
                            }
                        })),
                ),
            )
            .into_any_element()
    }
}
