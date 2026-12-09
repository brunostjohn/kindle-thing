use super::super::*;
use super::{CONTENT_MAX_W, icon, muted};
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, input::Input, *},
};

impl KindleThing {
    fn calibre_header_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let query = self.calibre_search_input.read(cx).value();
        let match_count = self.calibre_cache.indices.len();
        let total_count = self.calibre_books.len();
        let lib_label = self
            .calibre_root
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("Calibre Library")
            .to_owned();
        let lib_path_text = self
            .calibre_root
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();

        let count_label = if self.calibre_loading {
            if self.calibre_total_candidates > 0 && total_count > 0 {
                format!("Loading {total_count} / {}…", self.calibre_total_candidates)
            } else if total_count > 0 {
                format!("Loading {total_count}…")
            } else {
                "Scanning…".to_owned()
            }
        } else if query.trim().is_empty() {
            if total_count == 1 {
                "1 book".to_owned()
            } else {
                format!("{total_count} books")
            }
        } else {
            format!("{match_count} of {total_count} books")
        };

        div()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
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
                    .min_w_0()
                    .child(icon(I::BookOpen).text_color(colors.muted_foreground))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .child(lib_label),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .flex_shrink_0()
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .mr_1()
                            .child(count_label),
                    )
                    .child(
                        Button::new("calibre-change-folder")
                            .ghost()
                            .small()
                            .icon(I::FolderOpen)
                            .tooltip(if lib_path_text.is_empty() {
                                "Choose Calibre library folder".to_owned()
                            } else {
                                format!("Change library ({lib_path_text})")
                            })
                            .disabled(self.calibre_loading)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pick_calibre_library(window, cx)
                            })),
                    )
                    .child(
                        Button::new("calibre-close")
                            .ghost()
                            .small()
                            .icon(I::X)
                            .tooltip("Back to queue")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.calibre_view = false;
                                this.selection_anchor = None;
                                this.focused_row_index = None;
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn calibre_browser_view(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let indices = self.calibre_cache.indices.clone();
        let item_kinds = self.calibre_cache.item_kinds.clone();
        let match_count = indices.len();
        let total_count = self.calibre_books.len();
        let unqueued_count = self.calibre_unqueued_count;
        let selected_count = self.selected_calibre_dirs.len();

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
                    Input::new(&self.calibre_search_input)
                        .prefix(icon(I::Search).text_color(colors.muted_foreground))
                        .cleanable(true),
                ),
            )
            .child(
                Button::new("calibre-import-all")
                    .primary()
                    .label(if unqueued_count > 0 {
                        format!("Import {unqueued_count}")
                    } else {
                        "All queued".into()
                    })
                    .disabled(self.calibre_loading || unqueued_count == 0)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.import_filtered_calibre_entries(window, cx);
                    })),
            );

        let selection_snapshot = (selected_count > 0).then_some(SelectionBarSnapshot::Calibre {
            count: selected_count,
        });

        let page = sticky_virtual_page(
            cx.entity().clone(),
            "calibre-scroll",
            &self.calibre_scroll,
            item_kinds,
            move |this, range, _window, cx| {
                const IMAGE_OVERSCAN_ROWS: usize = 6;
                let total_matched = indices.len();
                let rendered: Vec<_> = range
                    .clone()
                    .filter_map(|row_ix| {
                        let entry_ix = *indices.get(row_ix)?;
                        let cover_img = {
                            let cover_path =
                                this.calibre_books.get(entry_ix)?.cover_path.as_deref();
                            cover_path.and_then(|p| this.cover_cache.get_or_request(p, cx))
                        };
                        let entry = this.calibre_books.get(entry_ix)?;
                        Some(this.calibre_book_row(
                            entry,
                            entry_ix,
                            row_ix,
                            total_matched,
                            cover_img,
                            cx,
                        ))
                    })
                    .collect();
                let below = range.end
                    ..range
                        .end
                        .saturating_add(IMAGE_OVERSCAN_ROWS)
                        .min(total_matched);
                let above = range.start.saturating_sub(IMAGE_OVERSCAN_ROWS)..range.start;
                for row_ix in below.chain(above.rev()) {
                    if let Some(&entry_ix) = indices.get(row_ix)
                        && let Some(cover_path) = this
                            .calibre_books
                            .get(entry_ix)
                            .and_then(|b| b.cover_path.as_deref())
                    {
                        this.cover_cache.prefetch(cover_path, cx);
                    }
                }
                rendered
            },
        )
        .max_width(px(CONTENT_MAX_W))
        .pad_x(px(24.))
        .pad_top(px(24.))
        .pad_bottom(px(84.))
        .before_blocks(
            cx.entity().clone(),
            0,
            1,
            px(0.),
            px(4.),
            |this, _, _window, cx| this.calibre_header_bar(cx),
        )
        .sticky(sticky_search)
        .sticky_fade(colors.background, px(24.), px(-1.));

        let page = if self.calibre_loading && total_count == 0 {
            page.after(
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_4()
                    .child(muted(
                        "Scanning folders for metadata.opf and cover.jpg…",
                        cx,
                    )),
            )
        } else if !self.calibre_loading && match_count == 0 {
            page.after(
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_4()
                    .child(muted(
                        if total_count == 0 {
                            "No convertible books found in this Calibre library."
                        } else {
                            "No books match your search."
                        },
                        cx,
                    )),
            )
        } else {
            page
        };

        self.wrap_page_with_bottom_selection_bar(
            page,
            selection_snapshot,
            "calibre-selection-bar",
            cx,
        )
    }
}
