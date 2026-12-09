use super::{DOWNLOAD_ACTIVE_ROW_H, DOWNLOAD_IDLE_ROW_H, mini_badge};
use crate::{
    app::{
        KindleThing,
        components::{BookCoverThumb, ProgressMeter},
    },
    engine::downloads::{
        DownloadItemKind, DownloadTaskSnapshot, DownloadTaskStatus, format_eta_secs,
        format_speed_bps,
    },
};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    prelude::FluentBuilder,
    *,
};
use std::sync::Arc;

impl KindleThing {
    pub(super) fn render_download_task_row(
        &self,
        task: &DownloadTaskSnapshot,
        idx: usize,
        is_first: bool,
        is_last: bool,
        cover_img: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let is_downloading = task.status == DownloadTaskStatus::Downloading;
        let kind_badge = match task.kind {
            DownloadItemKind::Book => "Book",
            DownloadItemKind::ComicVolume => "Comic Vol.",
        };
        let status_color = match task.status {
            DownloadTaskStatus::Completed => colors.success,
            DownloadTaskStatus::Failed => colors.warning,
            DownloadTaskStatus::Downloading => colors.foreground,
            _ => colors.muted_foreground,
        };

        let mut right_metrics = Vec::new();
        if is_downloading {
            if task.speed_bps > 0 {
                right_metrics.push(format_speed_bps(task.speed_bps));
            }
            if let Some(eta) = task.eta_secs {
                right_metrics.push(format!("~{} left", format_eta_secs(eta)));
            }
            let pct = (task.progress * 100.0).round() as u32;
            if pct > 0 {
                right_metrics.push(format!("{pct}%"));
            }
        }

        let id_cancel = task.id.clone();
        let id_retry = task.id.clone();

        div()
            .id(SharedString::from(format!("dl-task-row-{idx}")))
            .w_full()
            .h(px(if is_downloading {
                DOWNLOAD_ACTIVE_ROW_H
            } else {
                DOWNLOAD_IDLE_ROW_H
            }))
            .overflow_hidden()
            .px_4()
            .py_3()
            .border_x_1()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.background)
            .when(is_first, |el| el.border_t_1().rounded_t_lg())
            .when(is_last, |el| el.rounded_b_lg())
            .flex()
            .flex_col()
            .justify_center()
            .gap_2()
            .child(
                div()
                    .w_full()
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
                            .child(BookCoverThumb::new(cover_img, px(34.), px(48.)))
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
                                                    .child(task.title.clone()),
                                            )
                                            .child(mini_badge(kind_badge, colors)),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .truncate()
                                            .child(task.subtitle.clone()),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_xs()
                                                    .text_color(status_color)
                                                    .truncate()
                                                    .child(task.detail.clone()),
                                            )
                                            .when(!right_metrics.is_empty(), |row| {
                                                row.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_xs()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(colors.muted_foreground)
                                                        .child(right_metrics.join(" · ")),
                                                )
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .flex_shrink_0()
                            .when(task.auth_required || task.rate_limited, |row| {
                                row.child(
                                    Button::new(SharedString::from(format!("dl-settings-{idx}")))
                                        .outline()
                                        .small()
                                        .label("Z-Library Settings")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.open_settings(cx);
                                        })),
                                )
                            })
                            .when(task.status.is_active_or_queued(), |row| {
                                row.child(
                                    Button::new(SharedString::from(format!("dl-cancel-{idx}")))
                                        .ghost()
                                        .small()
                                        .icon(I::X)
                                        .tooltip("Cancel download")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.send(
                                                crate::engine::Request::CancelOnlineDownload {
                                                    task_id: id_cancel.clone(),
                                                },
                                            );
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(
                                matches!(
                                    task.status,
                                    DownloadTaskStatus::Failed | DownloadTaskStatus::Cancelled
                                ),
                                |row| {
                                    row.child(
                                        Button::new(SharedString::from(format!("dl-retry-{idx}")))
                                            .outline()
                                            .small()
                                            .icon(I::RotateCw)
                                            .label("Retry")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.send(
                                                    crate::engine::Request::RetryOnlineDownload {
                                                        task_id: id_retry.clone(),
                                                    },
                                                );
                                                cx.notify();
                                            })),
                                    )
                                },
                            ),
                    ),
            )
            .when(is_downloading, |card| {
                card.child(ProgressMeter::new(task.progress, px(4.)))
            })
            .into_any_element()
    }
}
