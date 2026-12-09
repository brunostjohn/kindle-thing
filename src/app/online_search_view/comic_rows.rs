use super::{COMIC_VOL_ROW_H, OnlineDetailView, SEARCH_ROW_H, mini_badge, truncate_chars};
use crate::{
    app::{KindleThing, components::BookCoverThumb},
    engine::{
        comics_online::ComicSeriesResult,
        downloads::{DownloadTaskSnapshot, DownloadTaskStatus},
    },
};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    prelude::FluentBuilder,
    *,
};
use std::{collections::HashMap, sync::Arc};

impl KindleThing {
    pub(super) fn render_comic_result_row(
        &self,
        comic: &ComicSeriesResult,
        idx: usize,
        is_first: bool,
        is_last: bool,
        cover_img: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;

        let mut meta_parts: Vec<&str> = Vec::with_capacity(4);
        if !comic.author.is_empty() && !comic.author.eq_ignore_ascii_case(&comic.title) {
            meta_parts.push(comic.author.as_str());
        }
        if !comic.year.is_empty() {
            meta_parts.push(comic.year.as_str());
        }
        if !comic.status.is_empty() {
            meta_parts.push(comic.status.as_str());
        }
        let tags_joined = if !comic.tags.is_empty() {
            Some(
                comic
                    .tags
                    .iter()
                    .take(3)
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
            )
        } else {
            None
        };
        if let Some(ref tags) = tags_joined {
            meta_parts.push(tags.as_str());
        }

        let type_label = if comic.media_type.is_empty() {
            "Comic"
        } else {
            comic.media_type.as_str()
        };

        div()
            .id(SharedString::from(format!("online-comic-row-{idx}")))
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
            .cursor_pointer()
            .hover(move |s| s.bg(colors.secondary))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(series) = this
                    .online_search
                    .results
                    .as_ref()
                    .and_then(|r| r.comics.get(idx))
                    .cloned()
                {
                    this.open_online_comic_series(series, cx);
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
                                            .font_weight(FontWeight::MEDIUM)
                                            .truncate()
                                            .child(comic.title.clone()),
                                    )
                                    .child(mini_badge(type_label, colors)),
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
                            .when(!comic.description.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_xs()
                                        .text_color(colors.muted_foreground.opacity(0.85))
                                        .truncate()
                                        .child(truncate_chars(&comic.description, 120)),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("comic-card-actions-{idx}")))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .flex_shrink_0()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new(SharedString::from(format!("comic-volumes-btn-{idx}")))
                            .outline()
                            .small()
                            .label("Volumes")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(series) = this
                                    .online_search
                                    .results
                                    .as_ref()
                                    .and_then(|r| r.comics.get(idx))
                                    .cloned()
                                {
                                    this.open_online_comic_series(series, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("comic-dl-all-btn-{idx}")))
                            .primary()
                            .small()
                            .icon(I::Download)
                            .label("Series")
                            .tooltip("Download all volumes of this series")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(series) = this
                                    .online_search
                                    .results
                                    .as_ref()
                                    .and_then(|r| r.comics.get(idx))
                                    .cloned()
                                {
                                    this.enqueue_online_comic_series(series, None, cx);
                                }
                            })),
                    ),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_comic_volume_row(
        &self,
        vol_idx: usize,
        is_first: bool,
        is_last_card: bool,
        expanded: bool,
        vol_cov: Option<Arc<RenderImage>>,
        dl_map: &HashMap<String, DownloadTaskSnapshot>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let colors = cx.theme().colors;
        let (series_id, series_title, vol_title, vol_num, vol_estimated, vol_ch_label) =
            self.online_search.detail.as_ref().and_then(|d| {
                if let OnlineDetailView::ComicSeries {
                    details: Some(det), ..
                } = d
                {
                    det.volumes.get(vol_idx).map(|v| {
                        (
                            det.series.id.as_str(),
                            det.series.title.clone(),
                            v.title.clone(),
                            v.volume_number.clone(),
                            v.is_estimated,
                            v.chapter_range_label.clone(),
                        )
                    })
                } else {
                    None
                }
            })?;

        let vol_on_kindle = self
            .match_comic_volume_on_kindle(&series_title, &vol_title, &vol_num)
            .is_some();
        let vol_in_queue = self.is_comic_volume_in_queue(&series_title, &vol_title, &vol_num);

        let dl_key = format!("comic:{series_id}:vol:{vol_num}");
        let dl_state = dl_map.get(&dl_key);
        let (btn_label, btn_disabled) = match dl_state.map(|t| t.status) {
            Some(DownloadTaskStatus::Queued) => ("Queued".to_owned(), true),
            Some(DownloadTaskStatus::Downloading) => {
                let pct = (dl_state.unwrap().progress * 100.0).round() as u32;
                (format!("{pct}%"), true)
            }
            Some(DownloadTaskStatus::Completed) => ("Added".to_owned(), true),
            _ => ("Download".to_owned(), false),
        };

        Some(
            div()
                .id(SharedString::from(format!("comic-vol-row-{vol_idx}")))
                .w_full()
                .h(px(COMIC_VOL_ROW_H))
                .overflow_hidden()
                .px_4()
                .border_x_1()
                .when(!expanded, |el| el.border_b_1())
                .border_color(colors.border)
                .bg(colors.background)
                .when(is_first, |el| el.border_t_1().rounded_t_lg())
                .when(is_last_card, |el| el.rounded_b_lg())
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .id(SharedString::from(format!("comic-vol-toggle-{vol_idx}")))
                        .flex()
                        .items_center()
                        .gap_3()
                        .flex_1()
                        .min_w_0()
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(OnlineDetailView::ComicSeries {
                                expanded_volume, ..
                            }) = this.online_search.detail.as_mut()
                            {
                                if expanded_volume.as_deref() == Some(vol_num.as_str()) {
                                    *expanded_volume = None;
                                } else {
                                    *expanded_volume = Some(vol_num.clone());
                                }
                                this.online_search.rebuild_detail_rows();
                                cx.notify();
                            }
                        }))
                        .child(BookCoverThumb::new(vol_cov, px(36.), px(52.)))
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
                                        .gap_1p5()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::MEDIUM)
                                                .truncate()
                                                .child(vol_title),
                                        )
                                        .when(vol_estimated, |row| {
                                            row.child(mini_badge("Auto-grouped", colors))
                                        })
                                        .when(vol_on_kindle, |row| {
                                            row.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .h(px(18.))
                                                    .px_1p5()
                                                    .rounded_sm()
                                                    .bg(colors.success.opacity(0.14))
                                                    .flex()
                                                    .items_center()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(colors.success)
                                                    .child("On Kindle"),
                                            )
                                        })
                                        .when(vol_in_queue && !vol_on_kindle, |row| {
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
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(
                                            Icon::new(if expanded {
                                                I::ChevronDown
                                            } else {
                                                I::ChevronRight
                                            })
                                            .size_3(),
                                        )
                                        .child(vol_ch_label),
                                ),
                        ),
                )
                .child(
                    Button::new(SharedString::from(format!("comic-vol-dl-{vol_idx}")))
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
                            if let Some(OnlineDetailView::ComicSeries {
                                details: Some(det), ..
                            }) = this.online_search.detail.as_ref()
                                && let Some(vol) = det.volumes.get(vol_idx).cloned()
                            {
                                let series = det.series.clone();
                                this.enqueue_online_comic_volume(series, vol, cx);
                            }
                        })),
                )
                .into_any_element(),
        )
    }
}
