use super::{
    COMIC_CH_ROW_H, ComicDetailRow, IMAGE_OVERSCAN_ROWS, OnlineDetailView, mini_badge,
    truncate_chars,
};
use crate::app::{
    KindleThing,
    components::{BookCoverThumb, MutedText},
    window_vlist::sticky_virtual_page,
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
use std::hash::{Hash as _, Hasher as _};

impl KindleThing {
    fn comic_detail_before_block(&mut self, block_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        match block_ix {
            0 => div()
                .flex()
                .items_center()
                .child(
                    Button::new("comic-detail-back")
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
                let cover_url = match self.online_search.detail.as_ref() {
                    Some(OnlineDetailView::ComicSeries {
                        series, details, ..
                    }) => details
                        .as_ref()
                        .map(|d| &d.series)
                        .unwrap_or(series)
                        .cover_url
                        .clone(),
                    _ => return div().into_any_element(),
                };
                let hero_cover =
                    self.online_search
                        .cover_cache
                        .get_or_request(cover_url.as_deref(), None, cx);

                let Some(OnlineDetailView::ComicSeries {
                    series,
                    loading,
                    details,
                    ..
                }) = self.online_search.detail.as_ref()
                else {
                    return div().into_any_element();
                };
                let active_series = details.as_ref().map(|d| &d.series).unwrap_or(series);
                let vol_count = details.as_ref().map_or(0, |d| d.volumes.len());
                let loading = *loading;

                let mut sub_parts: Vec<&str> = Vec::with_capacity(5);
                if !active_series.author.is_empty() {
                    sub_parts.push(active_series.author.as_str());
                }
                if !active_series.media_type.is_empty() {
                    sub_parts.push(active_series.media_type.as_str());
                }
                sub_parts.push(if active_series.direction == "rtl" {
                    "Right-to-left"
                } else {
                    "Left-to-right"
                });
                if !active_series.year.is_empty() {
                    sub_parts.push(active_series.year.as_str());
                }
                if !active_series.status.is_empty() {
                    sub_parts.push(active_series.status.as_str());
                }

                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_4()
                    .flex()
                    .gap_4()
                    .child(BookCoverThumb::new(hero_cover, px(92.), px(134.)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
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
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_base()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(active_series.title.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(colors.muted_foreground)
                                                    .child(sub_parts.join(" · ")),
                                            ),
                                    )
                                    .child(
                                        Button::new("comic-detail-dl-all")
                                            .primary()
                                            .small()
                                            .icon(I::Download)
                                            .label(if vol_count == 0 {
                                                "Download series".to_owned()
                                            } else {
                                                format!(
                                                    "Download all {vol_count} {}",
                                                    if vol_count == 1 {
                                                        "volume"
                                                    } else {
                                                        "volumes"
                                                    }
                                                )
                                            })
                                            .disabled(loading || vol_count == 0)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(OnlineDetailView::ComicSeries {
                                                    series,
                                                    details,
                                                    ..
                                                }) = this.online_search.detail.as_ref()
                                                {
                                                    let s = details
                                                        .as_ref()
                                                        .map(|d| d.series.clone())
                                                        .unwrap_or_else(|| series.clone());
                                                    let vols =
                                                        details.as_ref().map(|d| d.volumes.clone());
                                                    this.enqueue_online_comic_series(s, vols, cx);
                                                }
                                            })),
                                    ),
                            )
                            .when(!active_series.tags.is_empty(), |col| {
                                col.child(
                                    div().flex().flex_wrap().gap_1().children(
                                        active_series
                                            .tags
                                            .iter()
                                            .take(6)
                                            .map(|t| mini_badge(t, colors)),
                                    ),
                                )
                            })
                            .when(!active_series.description.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(truncate_chars(&active_series.description, 320)),
                                )
                            }),
                    )
                    .into_any_element()
            }
            2 => div()
                .px_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.muted_foreground)
                .child("Volumes")
                .into_any_element(),
            _ => div().into_any_element(),
        }
    }

    pub(super) fn render_comic_detail_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let (loading, vol_count, error, before_layout_key) =
            match self.online_search.detail.as_ref() {
                Some(OnlineDetailView::ComicSeries {
                    series,
                    loading,
                    details,
                    error,
                    ..
                }) => {
                    let active = details.as_ref().map(|d| &d.series).unwrap_or(series);
                    let vc = details.as_ref().map_or(0, |d| d.volumes.len());
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    active.id.hash(&mut hasher);
                    active.title.hash(&mut hasher);
                    active.description.len().hash(&mut hasher);
                    active.tags.len().hash(&mut hasher);
                    (*loading).hash(&mut hasher);
                    vc.hash(&mut hasher);
                    error.is_some().hash(&mut hasher);
                    (*loading, vc, error.clone(), hasher.finish())
                }
                _ => return div().into_any_element(),
            };

        let before_count = if !loading && error.is_none() && vol_count > 0 {
            3
        } else {
            2
        };

        let dl_map = self.online_search.downloads_by_key.clone();
        let item_kinds = self.online_search.comic_detail_kinds.clone();

        let mut page = sticky_virtual_page(
            cx.entity().clone(),
            "online-comic-detail-vlist",
            &self.online_search.detail_scroll,
            item_kinds,
            move |this, range, _window, cx| {
                let colors = cx.theme().colors;
                let mut rendered = Vec::with_capacity(range.len());
                for row_ix in range.clone() {
                    let Some(row) = this.online_search.comic_detail_rows.get(row_ix).cloned()
                    else {
                        continue;
                    };
                    match row {
                        ComicDetailRow::Volume {
                            vol_idx,
                            is_first,
                            is_last_card,
                            expanded,
                        } => {
                            let (vol_cover_url, series_cover_url) =
                                this.comic_volume_cover_urls(vol_idx);
                            let vol_cov =
                                this.online_search.cover_cache.get_or_request_with_fallback(
                                    vol_cover_url.as_deref(),
                                    series_cover_url.as_deref(),
                                    None,
                                    cx,
                                );
                            if let Some(el) = this.render_comic_volume_row(
                                vol_idx,
                                is_first,
                                is_last_card,
                                expanded,
                                vol_cov,
                                &dl_map,
                                cx,
                            ) {
                                rendered.push(el);
                            }
                        }
                        ComicDetailRow::Chapter {
                            vol_idx,
                            ch_idx,
                            is_last_in_vol,
                            is_last_card,
                        } => {
                            let Some(ch_title) = this.online_search.detail.as_ref().and_then(|d| {
                                if let OnlineDetailView::ComicSeries {
                                    details: Some(det), ..
                                } = d
                                {
                                    det.volumes
                                        .get(vol_idx)
                                        .and_then(|v| v.chapters.get(ch_idx))
                                        .map(|c| c.display_title.clone())
                                } else {
                                    None
                                }
                            }) else {
                                continue;
                            };
                            rendered.push(
                                div()
                                    .w_full()
                                    .h(px(COMIC_CH_ROW_H))
                                    .overflow_hidden()
                                    .pl(px(64.))
                                    .pr_4()
                                    .border_x_1()
                                    .when(is_last_in_vol, |el| el.border_b_1())
                                    .when(is_last_card, |el| el.rounded_b_lg())
                                    .border_color(colors.border)
                                    .bg(colors.secondary.opacity(0.45))
                                    .flex()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .truncate()
                                            .child(ch_title),
                                    )
                                    .into_any_element(),
                            );
                        }
                    }
                }
                let total_rows = this.online_search.comic_detail_rows.len();
                let below = range.end
                    ..range
                        .end
                        .saturating_add(IMAGE_OVERSCAN_ROWS)
                        .min(total_rows);
                let above = range.start.saturating_sub(IMAGE_OVERSCAN_ROWS)..range.start;
                for row_ix in below.chain(above.rev()) {
                    let Some(ComicDetailRow::Volume { vol_idx, .. }) =
                        this.online_search.comic_detail_rows.get(row_ix).cloned()
                    else {
                        continue;
                    };
                    let (vol_cover_url, series_cover_url) = this.comic_volume_cover_urls(vol_idx);
                    this.online_search.cover_cache.prefetch(
                        vol_cover_url.as_deref(),
                        series_cover_url.as_deref(),
                        None,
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
            before_count,
            px(14.),
            px(8.),
            |this, block_ix, _window, cx| this.comic_detail_before_block(block_ix, cx),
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
                    .child(MutedText::new(
                        "Loading chapters, volume boundaries, and volume covers…",
                    )),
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
        } else if vol_count == 0 {
            page = page.after(
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_4()
                    .child(MutedText::new("No downloadable volumes found.")),
            );
        }

        page.into_any_element()
    }

    fn comic_volume_cover_urls(&self, vol_idx: usize) -> (Option<String>, Option<String>) {
        self.online_search
            .detail
            .as_ref()
            .and_then(|d| {
                if let OnlineDetailView::ComicSeries {
                    details: Some(det), ..
                } = d
                {
                    Some((
                        det.volumes.get(vol_idx).and_then(|v| v.cover_url.clone()),
                        det.series.cover_url.clone(),
                    ))
                } else {
                    None
                }
            })
            .unwrap_or((None, None))
    }
}
