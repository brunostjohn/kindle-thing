use super::super::components::EmptyState;
use super::super::*;
use super::{CONTENT_MAX_W, icon, muted};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{input::Input, *},
};

impl KindleThing {
    pub(super) fn queue(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let bar_id = if self.completed_view {
            "completed-selection-bar"
        } else {
            "queue-selection-bar"
        };
        let total = if self.completed_view {
            self.completed_count
        } else {
            self.queued_count
        };

        if !self.completed_view && total == 0 {
            let empty = div()
                .flex_1()
                .min_w_0()
                .h_full()
                .px_6()
                .py_6()
                .flex()
                .items_center()
                .justify_center()
                .child(self.drop_zone(true, cx));
            return self.wrap_page_with_bottom_selection_bar(empty, None, bar_id, cx);
        }

        if self.completed_view && total == 0 {
            let empty = EmptyState::new(I::BookCheck, "No completed books yet");
            return self.wrap_page_with_bottom_selection_bar(empty, None, bar_id, cx);
        }

        let (cache, scroll_handle, search_input, list_id) = if self.completed_view {
            (
                &self.completed_cache,
                self.completed_scroll.clone(),
                &self.completed_search_input,
                "completed-scroll",
            )
        } else {
            (
                &self.queue_cache,
                self.queue_scroll.clone(),
                &self.queue_search_input,
                "queue-scroll",
            )
        };
        let indices = cache.indices.clone();
        let item_kinds = cache.item_kinds.clone();
        let matched = indices.len();
        let query = search_input.read(cx).value();
        let filtering = !query.trim().is_empty();

        let bulk_snapshot = if !self.completed_view {
            if self.selected_queue_ids.is_empty() {
                None
            } else {
                let mut selected_count = 0usize;
                let mut eligible_copy = false;
                let mut needs_convert = false;
                let mut editable_count = 0usize;
                let mut editable_books = 0usize;
                let mut selected_comics = 0usize;
                let mut selected_docs = 0usize;
                let mut failed_count = 0usize;
                let mut removable_count = 0usize;
                for book in &self.books {
                    if book.status == Status::Complete
                        || !self.selected_queue_ids.contains(&book.id)
                    {
                        continue;
                    }
                    selected_count += 1;
                    let is_active = self.active.as_deref() == Some(book.id.as_str())
                        || self.splitting_id.as_deref() == Some(book.id.as_str());
                    if !is_active && !book.status.active() {
                        removable_count += 1;
                    }
                    if !book.kind.is_empty() {
                        if matches!(book.status, Status::Queued | Status::Ready | Status::Failed) {
                            eligible_copy = true;
                        }
                        if matches!(book.status, Status::Queued | Status::Failed) {
                            needs_convert = true;
                        }
                        if book.editable() && !is_active {
                            editable_count += 1;
                            if book.kind != "comic" {
                                editable_books += 1;
                            }
                        }
                        if book.kind == "comic" {
                            selected_comics += 1;
                        } else if book.kind == "book"
                            && crate::engine::doc_formats::detect_doc_format(&book.source).is_some()
                        {
                            selected_docs += 1;
                        }
                    }
                    if book.status == Status::Failed {
                        failed_count += 1;
                    }
                }
                let can_merge = selected_comics >= 2 || selected_docs >= 2;
                (selected_count > 0).then_some(SelectionBarSnapshot::Queue {
                    count: selected_count,
                    eligible_copy,
                    needs_convert,
                    editable_count,
                    editable_books,
                    can_merge,
                    failed_count,
                    removable_count,
                })
            }
        } else if self.selected_completed_ids.is_empty() {
            None
        } else {
            let selected_count = self
                .books
                .iter()
                .filter(|b| {
                    b.status == Status::Complete && self.selected_completed_ids.contains(&b.id)
                })
                .count();
            (selected_count > 0).then_some(SelectionBarSnapshot::Completed {
                count: selected_count,
            })
        };

        let sticky_search = div()
            .w_full()
            .bg(colors.background)
            .pt_2()
            .pb_2p5()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(search_input)
                        .prefix(icon(I::Search).text_color(colors.muted_foreground))
                        .cleanable(true),
                ),
            )
            .when(filtering, |bar| {
                bar.child(
                    div()
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .flex_shrink_0()
                        .child(format!("{matched} of {total}")),
                )
            });

        let mut page = sticky_virtual_page(
            cx.entity().clone(),
            list_id,
            &scroll_handle,
            item_kinds,
            move |this, range, _window, cx| {
                const IMAGE_OVERSCAN_ROWS: usize = 6;
                let total_matched = indices.len();
                let rendered: Vec<_> = range
                    .clone()
                    .filter_map(|row_ix| {
                        let book_ix = *indices.get(row_ix)?;
                        let cover_img = {
                            let cover_path = this.books.get(book_ix)?.cover.as_deref();
                            cover_path.and_then(|p| this.cover_cache.get_or_request(p, cx))
                        };
                        let book = this.books.get(book_ix)?;
                        Some(this.book_row(book, book_ix, row_ix, total_matched, cover_img, cx))
                    })
                    .collect();
                let below = range.end
                    ..range
                        .end
                        .saturating_add(IMAGE_OVERSCAN_ROWS)
                        .min(total_matched);
                let above = range.start.saturating_sub(IMAGE_OVERSCAN_ROWS)..range.start;
                for row_ix in below.chain(above.rev()) {
                    if let Some(&book_ix) = indices.get(row_ix)
                        && let Some(cover_path) =
                            this.books.get(book_ix).and_then(|b| b.cover.as_deref())
                    {
                        this.cover_cache.prefetch(cover_path, cx);
                    }
                }
                rendered
            },
        )
        .max_width(px(CONTENT_MAX_W))
        .pad_x(px(24.))
        .pad_top(if self.completed_view {
            px(12.)
        } else {
            px(20.)
        })
        .pad_bottom(px(84.))
        .sticky(sticky_search)
        .sticky_fade(colors.background, px(24.), px(-1.));

        if !self.completed_view {
            let drop_layout_key = (self.url_bar_open as u64)
                | (((self.mergeable_comics >= 2) as u64) << 1)
                | (((self.mergeable_comics < 2 && self.mergeable_docs >= 2) as u64) << 2);
            page = page.before_blocks(
                cx.entity().clone(),
                drop_layout_key,
                1,
                px(0.),
                px(0.),
                |this, _, _window, cx| this.drop_zone(false, cx),
            );
        }

        if matched == 0 {
            page = page.after(div().py_8().flex().justify_center().child(muted(
                if self.completed_view {
                    "No completed books match your search."
                } else {
                    "No books in the queue match your search."
                },
                cx,
            )));
        }

        self.wrap_page_with_bottom_selection_bar(page, bulk_snapshot, bar_id, cx)
    }
}
