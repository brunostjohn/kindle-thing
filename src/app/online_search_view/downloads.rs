use super::IMAGE_OVERSCAN_ROWS;
use crate::{
    app::{
        KindleThing,
        components::{EmptyState, ProgressMeter},
        window_vlist::sticky_virtual_page,
    },
    engine::downloads::{format_eta_secs, format_speed_bps},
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

impl KindleThing {
    fn downloads_summary_before_block(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let queue = &self.online_search.downloads;
        let active_total = queue.active_count + queue.queued_count;
        let finished_total = queue
            .tasks
            .iter()
            .filter(|t| t.status.is_finished())
            .count();

        let mut agg_right_parts = Vec::new();
        if queue.aggregate_speed_bps > 0 {
            agg_right_parts.push(format_speed_bps(queue.aggregate_speed_bps));
        }
        if let Some(eta) = queue.aggregate_eta_secs {
            agg_right_parts.push(format!("ETA {}", format_eta_secs(eta)));
        }
        if queue.batch_total > 0 {
            let pct = (queue.aggregate_progress * 100.0).round() as u32;
            agg_right_parts.push(format!("{pct}%"));
        }

        div()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .px_4()
            .py_3()
            .flex()
            .flex_col()
            .gap_2p5()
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
                            .gap_2p5()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(format!(
                                        "{} active · {} queued · {} completed",
                                        queue.active_count,
                                        queue.queued_count,
                                        queue.completed_count
                                    )),
                            )
                            .when(!agg_right_parts.is_empty(), |row| {
                                row.child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.muted_foreground)
                                        .child(agg_right_parts.join(" · ")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .flex_shrink_0()
                            .when(active_total > 0, |row| {
                                row.child(
                                    Button::new("dl-cancel-all")
                                        .outline()
                                        .small()
                                        .icon(I::X)
                                        .label("Cancel all")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.send(
                                                crate::engine::Request::CancelAllOnlineDownloads,
                                            );
                                            cx.notify();
                                        })),
                                )
                            })
                            .when(finished_total > 0, |row| {
                                row.child(
                                    Button::new("dl-clear-finished")
                                        .outline()
                                        .small()
                                        .label("Clear finished")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.send(
                                                crate::engine::Request::ClearFinishedOnlineDownloads,
                                            );
                                            cx.notify();
                                        })),
                                )
                            }),
                    ),
            )
            .when(queue.batch_total > 0, |card| {
                card.child(ProgressMeter::new(queue.aggregate_progress, px(6.)))
            })
            .into_any_element()
    }

    pub(super) fn render_downloads_screen(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let total_tasks = self.online_search.downloads.tasks.len();
        let has_batch_bar = self.online_search.downloads.batch_total > 0;
        let before_layout_key = u64::from(has_batch_bar);

        let header = div()
            .w_full()
            .flex_shrink_0()
            .px_6()
            .pt_5()
            .pb_3p5()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.background)
            .child(
                div()
                    .w_full()
                    .max_w(px(860.))
                    .mx_auto()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div().flex().items_center().gap_2().child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Downloads"),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_shrink_0()
                            .child(
                                Button::new("downloads-open-search")
                                    .outline()
                                    .small()
                                    .icon(I::Search)
                                    .label("Search Books & Comics")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_online_search(None, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("downloads-close")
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
            );

        let item_kinds = self.online_search.downloads_kinds.clone();

        let mut page = sticky_virtual_page(
            cx.entity().clone(),
            "online-downloads-vlist",
            &self.online_search.downloads_scroll,
            item_kinds,
            move |this, range, _window, cx| {
                let total = this.online_search.downloads.tasks.len();
                let mut rendered = Vec::with_capacity(range.len());
                for idx in range.clone() {
                    let (cover_url, fallback_isbn) = this
                        .online_search
                        .downloads
                        .tasks
                        .get(idx)
                        .map(|t| (t.cover_url.clone(), t.fallback_isbn.clone()))
                        .unwrap_or((None, None));
                    let cover_img = this.online_search.cover_cache.get_or_request(
                        cover_url.as_deref(),
                        fallback_isbn.as_deref(),
                        cx,
                    );
                    let Some(task) = this.online_search.downloads.tasks.get(idx) else {
                        continue;
                    };
                    rendered.push(this.render_download_task_row(
                        task,
                        idx,
                        idx == 0,
                        idx + 1 == total,
                        cover_img,
                        cx,
                    ));
                }
                let below = range.end..range.end.saturating_add(IMAGE_OVERSCAN_ROWS).min(total);
                let above = range.start.saturating_sub(IMAGE_OVERSCAN_ROWS)..range.start;
                for idx in below.chain(above.rev()) {
                    let (url, isbn) = this
                        .online_search
                        .downloads
                        .tasks
                        .get(idx)
                        .map(|t| (t.cover_url.clone(), t.fallback_isbn.clone()))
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
            1,
            px(0.),
            px(12.),
            |this, _, _window, cx| this.downloads_summary_before_block(cx),
        );

        if total_tasks == 0 {
            page = page.after(
                div()
                    .py_12()
                    .child(EmptyState::new(I::Download, "Your download queue is empty")),
            );
        }

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(header)
            .child(div().flex_1().min_h_0().overflow_hidden().child(page))
            .into_any_element()
    }
}
