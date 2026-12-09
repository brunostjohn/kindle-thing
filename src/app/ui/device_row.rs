use super::super::actions::*;
use super::super::components::BookCoverThumb;
use super::super::*;
use crate::model::human_bytes;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, native_menu::NativeMenu, *},
};

impl KindleThing {
    pub(super) fn device_book_row(
        &self,
        entry: &crate::engine::device::RemoteBookEntry,
        entry_ix: usize,
        row_ix: usize,
        total_matched: usize,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let is_first = row_ix == 0;
        let is_last = row_ix + 1 == total_matched;
        let key = device_entry_key(entry);
        let is_selected = self.selected_device_paths.contains(key);
        let is_focused = self.focused_row_index == Some(row_ix);

        let is_kfx = entry.format.eq_ignore_ascii_case("KFX");
        let can_edit_in_place = is_kfx && !entry.is_drm_protected;
        let is_pdoc_kfx = crate::engine::pdoc_upgrade::is_pdoc_kfx_entry(entry);
        let scanning_pdoc = self.pdoc_upgrade_scanning;
        let can_reprocess = is_device_book_reprocessable(entry);
        let progress_badge: Option<(String, bool)> = if entry.is_finished {
            Some(("Finished".to_owned(), true))
        } else {
            entry
                .reading_progress_pct
                .filter(|&p| p > 0)
                .map(|pct| (format!("{pct}%"), false))
        };

        let cover_img = self.remote_cover_images.get(&entry.handle).cloned();
        let display_title = if !entry.title.trim().is_empty() {
            entry.title.trim().to_owned()
        } else {
            entry.filename.clone()
        };
        let format_badge =
            (!entry.format.trim().is_empty()).then(|| entry.format.trim().to_ascii_uppercase());
        let series_badge = (!entry.series.trim().is_empty()).then(|| {
            if entry.series_index.trim().is_empty() {
                entry.series.trim().to_owned()
            } else {
                format!("{} #{}", entry.series.trim(), entry.series_index.trim())
            }
        });
        let tag_badges: Vec<String> = entry.tags.iter().take(2).cloned().collect();
        let folder_label: Option<String> = {
            let source_path = if !entry.documents_path.is_empty() {
                entry.documents_path.as_str()
            } else {
                entry.relative_path.as_str()
            };
            source_path
                .rsplit_once(['/', '\\'])
                .map(|(dir, _)| dir.trim_matches(['/', '\\']).to_owned())
                .filter(|dir| !dir.is_empty())
                .or_else(|| (!entry.in_kindle_thing).then(|| "documents/".to_owned()))
        };
        let mut sub_parts: Vec<String> = Vec::with_capacity(4);
        if !entry.author.trim().is_empty() {
            sub_parts.push(entry.author.trim().to_owned());
        }
        if let Some(dir) = folder_label {
            sub_parts.push(dir);
        }
        sub_parts.push(human_bytes(entry.size));
        let subtitle = sub_parts.join(" · ");

        div()
            .id(("dev-book-row", entry_ix))
            .relative()
            .overflow_hidden()
            .w_full()
            .px_4()
            .pb(px(12.))
            .border_x_1()
            .border_b_1()
            .border_color(colors.border)
            .bg(if is_selected {
                colors.accent.opacity(0.6)
            } else if is_focused {
                colors.secondary
            } else {
                colors.background
            })
            .when(is_first, |r| r.pt(px(11.)).border_t_1().rounded_t_lg())
            .when(!is_first, |r| r.pt(px(12.)))
            .when(is_last, |r| r.rounded_b_lg())
            .cursor_pointer()
            .hover(move |s| {
                s.bg(if is_selected {
                    colors.accent.opacity(0.75)
                } else {
                    colors.secondary
                })
            })
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                let Some(key) = this
                    .device_books
                    .get(entry_ix)
                    .map(|e| device_entry_key(e).to_owned())
                else {
                    return;
                };
                this.toggle_device_selection(row_ix, key, ev.modifiers(), cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    let Some(key) = this
                        .device_books
                        .get(entry_ix)
                        .map(|e| device_entry_key(e).to_owned())
                    else {
                        return;
                    };
                    this.focus.focus(window, cx);
                    NativeMenu::new()
                        .menu_with_icon_disabled(
                            "Edit metadata on Kindle…",
                            Icon::new(I::Pencil),
                            busy || !can_edit_in_place,
                            Box::new(EditDeviceBookMetadataAction {
                                target: key.clone(),
                            }),
                        )
                        .menu_with_icon_disabled(
                            "Swap cover on Kindle…",
                            Icon::new(I::Image),
                            busy || !can_edit_in_place,
                            Box::new(SwapDeviceBookCoverAction {
                                target: key.clone(),
                            }),
                        )
                        .menu_with_icon_disabled(
                            "Upgrade PDOC → EBOK…",
                            Icon::new(I::Sparkles),
                            busy || scanning_pdoc || !is_pdoc_kfx,
                            Box::new(UpgradePdocToEbokAction {
                                target: key.clone(),
                            }),
                        )
                        .menu_with_icon_disabled(
                            "Reprocess in Kindle Thing",
                            Icon::new(I::RotateCw),
                            busy || !can_reprocess,
                            Box::new(ReprocessDeviceBookAction {
                                target: key.clone(),
                            }),
                        )
                        .separator()
                        .menu_with_icon_disabled(
                            "Delete from Kindle",
                            Icon::new(I::Trash),
                            busy,
                            Box::new(DeleteDeviceBookAction { filename: key }),
                        )
                        .show(ev.position, window, cx);
                }),
            )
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
                    .child(
                        div()
                            .id(("dev-book-check", entry_ix))
                            .size_6()
                            .flex_shrink_0()
                            .rounded_sm()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .text_color(if is_selected {
                                colors.foreground
                            } else {
                                colors.muted_foreground
                            })
                            .hover(move |s| s.text_color(colors.foreground))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    let Some(key) = this
                                        .device_books
                                        .get(entry_ix)
                                        .map(|e| device_entry_key(e).to_owned())
                                    else {
                                        return;
                                    };
                                    this.toggle_device_selection(row_ix, key, ev.modifiers, cx);
                                }),
                            )
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(
                                Icon::new(if is_selected {
                                    I::SquareCheck
                                } else {
                                    I::Square
                                })
                                .size_4(),
                            ),
                    )
                    .child(BookCoverThumb::new(cover_img, px(34.), px(46.)).contain())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .h(px(20.))
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .truncate()
                                            .child(display_title),
                                    )
                                    .when_some(format_badge, |row, fmt| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .h(px(18.))
                                                .px_1p5()
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(colors.border)
                                                .bg(colors.secondary)
                                                .flex()
                                                .items_center()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(colors.muted_foreground)
                                                .child(fmt),
                                        )
                                    })
                                    .when(is_pdoc_kfx, |row| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .h(px(18.))
                                                .px_1p5()
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(colors.border)
                                                .bg(colors.secondary)
                                                .flex()
                                                .items_center()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(colors.muted_foreground)
                                                .child("PDOC"),
                                        )
                                    })
                                    .when(entry.is_drm_protected, |row| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .h(px(18.))
                                                .px_1p5()
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(colors.warning)
                                                .bg(colors.secondary)
                                                .flex()
                                                .items_center()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(colors.warning)
                                                .child("DRM"),
                                        )
                                    })
                                    .when_some(progress_badge, |row, (label, is_done)| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .h(px(18.))
                                                .px_1p5()
                                                .rounded_sm()
                                                .bg(if is_done {
                                                    colors.success.opacity(0.14)
                                                } else {
                                                    colors.primary.opacity(0.14)
                                                })
                                                .flex()
                                                .items_center()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(if is_done {
                                                    colors.success
                                                } else {
                                                    colors.primary
                                                })
                                                .child(label),
                                        )
                                    })
                                    .when_some(series_badge, |row, s| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .max_w(px(160.))
                                                .h(px(18.))
                                                .px_1p5()
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(colors.border)
                                                .bg(colors.secondary)
                                                .flex()
                                                .items_center()
                                                .text_xs()
                                                .text_color(colors.foreground)
                                                .truncate()
                                                .child(s),
                                        )
                                    })
                                    .children(tag_badges.into_iter().map(|tag| {
                                        div()
                                            .flex_shrink_0()
                                            .max_w(px(100.))
                                            .h(px(18.))
                                            .px_1p5()
                                            .rounded_sm()
                                            .bg(colors.secondary)
                                            .flex()
                                            .items_center()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .truncate()
                                            .child(tag)
                                    })),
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
                    .id(("del-dev-book-wrap", entry_ix))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .when(can_edit_in_place, |bar| {
                        bar.child(
                            Button::new(("edit-dev-book", entry_ix))
                                .outline()
                                .small()
                                .icon(I::Pencil)
                                .tooltip("Edit metadata, series & tags directly on Kindle")
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    if let Some(key) = this
                                        .device_books
                                        .get(entry_ix)
                                        .map(|e| device_entry_key(e).to_owned())
                                    {
                                        this.open_device_metadata_modal_for(vec![key], window, cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new(("cover-dev-book", entry_ix))
                                .outline()
                                .small()
                                .icon(I::Image)
                                .tooltip("Swap cover & lockscreen thumbnail directly on Kindle")
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    if let Some(key) = this
                                        .device_books
                                        .get(entry_ix)
                                        .map(|e| device_entry_key(e).to_owned())
                                    {
                                        this.pick_swap_device_cover(key, window, cx);
                                    }
                                })),
                        )
                    })
                    .when(is_pdoc_kfx, |bar| {
                        bar.child(
                            Button::new(("pdoc-dev-book", entry_ix))
                                .outline()
                                .small()
                                .icon(I::Sparkles)
                                .tooltip(
                                    "Upgrade PDOC → EBOK (match Kindle ASIN & cover thumbnail)",
                                )
                                .disabled(busy || scanning_pdoc)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(key) = this
                                        .device_books
                                        .get(entry_ix)
                                        .map(|e| device_entry_key(e).to_owned())
                                    {
                                        this.start_pdoc_to_ebok_upgrade(Some(vec![key]), cx);
                                    }
                                })),
                        )
                    })
                    .when(can_reprocess, |bar| {
                        bar.child(
                            Button::new(("reproc-dev-book", entry_ix))
                                .outline()
                                .small()
                                .icon(I::RotateCw)
                                .tooltip("Pull into Kindle Thing queue to reprocess & enhance")
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(key) = this
                                        .device_books
                                        .get(entry_ix)
                                        .map(|e| device_entry_key(e).to_owned())
                                    {
                                        this.reprocess_device_books(vec![key], cx);
                                    }
                                })),
                        )
                    })
                    .child(
                        Button::new(("del-dev-book", entry_ix))
                            .outline()
                            .small()
                            .icon(I::Trash)
                            .tooltip("Delete from Kindle")
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(key) = this
                                    .device_books
                                    .get(entry_ix)
                                    .map(|e| device_entry_key(e).to_owned())
                                {
                                    this.delete_device_book(key, cx);
                                }
                            })),
                    ),
            )
            .into_any_element()
    }
}
