use super::super::components::SegmentedGroup;
use super::super::*;
use super::{CONTENT_MAX_W, icon, muted};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{input::Input, *},
};
use std::hash::{Hash, Hasher};

impl KindleThing {
    pub(super) fn device_manager_view(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let can_talk = self.is_device_online();
        let has_storage_bar = matches!(
            (self.device_free_bytes, self.device_total_bytes),
            (Some(_), Some(total)) if total > 0
        );
        let total_books = self.device_books.len();
        let reprocessable_total = self
            .device_books
            .iter()
            .filter(|e| is_device_book_reprocessable(e))
            .count();
        let indices = self.device_cache.indices.clone();
        let item_kinds = self.device_cache.item_kinds.clone();
        let matched_count = indices.len();
        let selected_count = self.selected_device_paths.len();
        let selected_reprocessable = if selected_count > 0 {
            self.device_books
                .iter()
                .filter(|e| {
                    is_device_book_reprocessable(e)
                        && self.selected_device_paths.contains(&device_entry_key(e))
                })
                .count()
        } else {
            0
        };
        let selected_pdoc = if selected_count > 0 {
            self.device_books
                .iter()
                .filter(|e| {
                    crate::engine::pdoc_upgrade::is_pdoc_kfx_entry(e)
                        && self.selected_device_paths.contains(&device_entry_key(e))
                })
                .count()
        } else {
            0
        };
        let query = self.device_search_input.read(cx).value();
        let filtering = !query.trim().is_empty();

        let finished_total = self.device_books.iter().filter(|e| e.is_finished).count();
        let kfx_editable_total = self
            .device_books
            .iter()
            .filter(|e| e.format.eq_ignore_ascii_case("KFX") && !e.is_drm_protected)
            .count();
        let pdoc_total = self
            .device_books
            .iter()
            .filter(|e| crate::engine::pdoc_upgrade::is_pdoc_kfx_entry(e))
            .count();

        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        has_storage_bar.hash(&mut hasher);
        can_talk.hash(&mut hasher);
        self.device_name.hash(&mut hasher);
        self.device_serial.hash(&mut hasher);
        self.active_profile_name.hash(&mut hasher);
        self.device_loading.hash(&mut hasher);
        self.pdoc_upgrade_scanning.hash(&mut hasher);
        (total_books == 0).hash(&mut hasher);
        (reprocessable_total > 0).hash(&mut hasher);
        (finished_total > 0).hash(&mut hasher);
        (kfx_editable_total >= 2).hash(&mut hasher);
        (pdoc_total > 0).hash(&mut hasher);
        self.device_progress_filter.hash(&mut hasher);
        self.sdr_backups.len().min(6).hash(&mut hasher);
        self.sdr_busy.hash(&mut hasher);
        self.detected_kindle_model
            .map(KindleModel::as_str)
            .hash(&mut hasher);
        let before_layout_key = hasher.finish();

        let page = sticky_virtual_page(
            cx.entity().clone(),
            "device-scroll",
            &self.device_scroll,
            item_kinds,
            move |this, range, _window, cx| {
                let row_busy = this.active.is_some() || this.device_loading || !this.engine_ready();
                let total_matched = indices.len();
                range
                    .filter_map(|row_ix| {
                        let entry_ix = *indices.get(row_ix)?;
                        let entry = this.device_books.get(entry_ix)?;
                        Some(this.device_book_row(
                            entry,
                            entry_ix,
                            row_ix,
                            total_matched,
                            row_busy,
                            cx,
                        ))
                    })
                    .collect()
            },
        )
        .max_width(px(CONTENT_MAX_W))
        .pad_x(px(24.))
        .pad_top(px(24.))
        .pad_bottom(px(84.))
        .before_blocks(
            cx.entity().clone(),
            before_layout_key,
            4,
            px(20.),
            px(0.),
            |this, block_ix, _window, cx| this.device_before_block(block_ix, cx),
        );

        let page = if total_books > 0 {
            let filter_pills: Vec<_> = [
                DeviceProgressFilter::All,
                DeviceProgressFilter::Reading,
                DeviceProgressFilter::Finished,
            ]
            .into_iter()
            .enumerate()
            .map(|(ix, flt)| {
                let active = self.device_progress_filter == flt;
                let lbl = if flt == DeviceProgressFilter::Finished && finished_total > 0 {
                    format!("Finished ({finished_total})")
                } else {
                    flt.label().to_owned()
                };
                div()
                    .id(SharedString::from(format!("device-prog-filter-{ix}")))
                    .h(px(24.))
                    .px_2p5()
                    .rounded(px(5.))
                    .flex()
                    .items_center()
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
                        this.set_device_progress_filter(flt, cx);
                    }))
                    .child(lbl)
            })
            .collect();
            let show_count = filtering || self.device_progress_filter != DeviceProgressFilter::All;
            page.sticky(
                div()
                    .w_full()
                    .bg(colors.background)
                    .pt_2()
                    .pb_2p5()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.device_search_input)
                                .prefix(icon(I::Search).text_color(colors.muted_foreground))
                                .cleanable(true),
                        ),
                    )
                    .child(SegmentedGroup::new(filter_pills))
                    .when(show_count, |bar| {
                        bar.child(
                            div()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .flex_shrink_0()
                                .child(format!("{matched_count} of {total_books}")),
                        )
                    }),
            )
            .sticky_fade(colors.background, px(24.), px(-1.))
        } else {
            page
        };

        let page = if total_books > 0 && matched_count == 0 {
            page.after(
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_4()
                    .child(muted("No books on Kindle match your search.", cx)),
            )
        } else {
            page
        };

        let selection_snapshot = (selected_count > 0).then_some(SelectionBarSnapshot::Device {
            count: selected_count,
            reprocessable_count: selected_reprocessable,
            pdoc_count: selected_pdoc,
        });

        self.wrap_page_with_bottom_selection_bar(
            page,
            selection_snapshot,
            "device-selection-bar",
            cx,
        )
    }
}
