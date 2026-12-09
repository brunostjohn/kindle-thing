use super::super::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{button::*, *},
};

impl KindleThing {
    pub(super) fn render_selection_bar_content(
        &self,
        snapshot: &SelectionBarSnapshot,
        closing: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        match snapshot {
            SelectionBarSnapshot::Device {
                count,
                reprocessable_count,
                pdoc_count,
            } => {
                let busy = self.active.is_some() || self.device_loading || !self.engine_ready();
                let scanning_pdoc = self.pdoc_upgrade_scanning;
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(colors.foreground)
                                    .child(format!("{count} selected")),
                            )
                            .child(
                                Button::new("device-bulk-clear")
                                    .ghost()
                                    .small()
                                    .label("Clear")
                                    .when(!closing, |b| {
                                        b.on_click(cx.listener(|this, _, _, cx| {
                                            this.clear_current_selection(cx);
                                        }))
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("device-bulk-edit")
                                    .outline()
                                    .small()
                                    .icon(I::Pencil)
                                    .label("Edit metadata…")
                                    .disabled(busy)
                                    .when(!closing, |b| {
                                        b.on_click(cx.listener(|this, _, window, cx| {
                                            this.open_device_metadata_modal_for_selected(
                                                window, cx,
                                            );
                                        }))
                                    }),
                            )
                            .when(*pdoc_count > 0, |bar| {
                                bar.child(
                                    Button::new("device-bulk-upgrade-pdoc")
                                        .outline()
                                        .small()
                                        .icon(I::Sparkles)
                                        .label(if scanning_pdoc {
                                            "Matching…".to_owned()
                                        } else {
                                            format!("Upgrade to EBOK ({pdoc_count})")
                                        })
                                        .disabled(busy || scanning_pdoc)
                                        .when(!closing, |b| {
                                            b.on_click(cx.listener(|this, _, _, cx| {
                                                this.start_pdoc_to_ebok_upgrade_selected(cx);
                                            }))
                                        }),
                                )
                            })
                            .child(
                                Button::new("device-bulk-reprocess")
                                    .outline()
                                    .small()
                                    .icon(I::RotateCw)
                                    .label("Reprocess")
                                    .disabled(busy || *reprocessable_count == 0)
                                    .when(!closing, |b| {
                                        b.on_click(cx.listener(|this, _, _, cx| {
                                            this.bulk_reprocess_selected_device_books(cx);
                                        }))
                                    }),
                            )
                            .child(
                                Button::new("device-bulk-delete")
                                    .outline()
                                    .small()
                                    .icon(I::Trash)
                                    .label("Delete selected")
                                    .disabled(busy)
                                    .when(!closing, |b| {
                                        b.on_click(cx.listener(|this, _, _, cx| {
                                            this.bulk_delete_selected_device_books(cx);
                                        }))
                                    }),
                            ),
                    )
                    .into_any_element()
            }
            SelectionBarSnapshot::Calibre { count } => div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(colors.foreground)
                                .child(format!("{count} selected")),
                        )
                        .child(
                            Button::new("calibre-bulk-clear")
                                .ghost()
                                .small()
                                .label("Clear")
                                .when(!closing, |b| {
                                    b.on_click(cx.listener(|this, _, _, cx| {
                                        this.clear_current_selection(cx);
                                    }))
                                }),
                        ),
                )
                .child(
                    Button::new("calibre-import-selected")
                        .primary()
                        .small()
                        .icon(I::Plus)
                        .label("Import selected")
                        .disabled(self.calibre_loading)
                        .when(!closing, |b| {
                            b.on_click(cx.listener(|this, _, window, cx| {
                                this.import_selected_calibre_entries(window, cx);
                            }))
                        }),
                )
                .into_any_element(),
            SelectionBarSnapshot::Queue {
                count,
                eligible_copy,
                needs_convert,
                editable_count,
                editable_books,
                can_merge,
                failed_count,
                removable_count,
            } => {
                let busy = self.active.is_some() || !self.engine_ready();
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(colors.foreground)
                                    .child(format!("{count} selected")),
                            )
                            .child(
                                Button::new("bulk-clear-selection")
                                    .ghost()
                                    .small()
                                    .label("Clear")
                                    .when(!closing, |b| {
                                        b.on_click(cx.listener(|this, _, _, cx| {
                                            this.clear_current_selection(cx);
                                        }))
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Button::new("bulk-convert-copy")
                                    .primary()
                                    .small()
                                    .label("Convert & copy")
                                    .disabled(busy || !*eligible_copy)
                                    .when(!closing, |b| {
                                        b.on_click(cx.listener(|this, _, _, cx| {
                                            let ids = this.selected_active_book_ids();
                                            this.start_batch_for_ids(ids, true, cx);
                                        }))
                                    }),
                            )
                            .child(
                                Button::new("bulk-convert-only")
                                    .outline()
                                    .small()
                                    .label("Convert")
                                    .disabled(busy || !*needs_convert)
                                    .when(!closing, |b| {
                                        b.on_click(cx.listener(|this, _, _, cx| {
                                            let ids = this.selected_active_book_ids();
                                            this.start_batch_for_ids(ids, false, cx);
                                        }))
                                    }),
                            )
                            .child(
                                Button::new("bulk-edit-metadata")
                                    .outline()
                                    .small()
                                    .icon(I::Pencil)
                                    .label("Edit metadata…")
                                    .disabled(*editable_count == 0)
                                    .when(!closing, |b| {
                                        b.on_click(cx.listener(|this, _, window, cx| {
                                            this.open_bulk_metadata_modal(window, cx);
                                        }))
                                    }),
                            )
                            .child(
                                Button::new("bulk-assign-preset")
                                    .outline()
                                    .small()
                                    .icon(I::Type)
                                    .label("Preset")
                                    .disabled(*editable_books == 0)
                                    .when(!closing, |b| {
                                        b.on_click(cx.listener(
                                            |this, ev: &ClickEvent, window, cx| {
                                                this.show_bulk_preset_menu(
                                                    ev.position(),
                                                    window,
                                                    cx,
                                                );
                                            },
                                        ))
                                    }),
                            )
                            .when(*can_merge, |bar| {
                                bar.child(
                                    Button::new("bulk-merge-selected")
                                        .outline()
                                        .small()
                                        .icon(I::Layers)
                                        .label("Merge")
                                        .disabled(busy)
                                        .when(!closing, |b| {
                                            b.on_click(cx.listener(|this, _, _, cx| {
                                                this.bulk_merge_selected(cx);
                                            }))
                                        }),
                                )
                            })
                            .when(*failed_count > 0, |bar| {
                                bar.child(
                                    Button::new("bulk-retry-selected")
                                        .outline()
                                        .small()
                                        .icon(I::RotateCw)
                                        .label("Retry")
                                        .disabled(busy)
                                        .when(!closing, |b| {
                                            b.on_click(cx.listener(|this, _, _, cx| {
                                                this.bulk_retry_selected(cx);
                                            }))
                                        }),
                                )
                            })
                            .child(
                                Button::new("bulk-remove-selected")
                                    .outline()
                                    .small()
                                    .icon(I::Trash)
                                    .label("Remove")
                                    .disabled(*removable_count == 0)
                                    .when(!closing, |b| {
                                        b.on_click(cx.listener(|this, _, _, cx| {
                                            this.bulk_remove_selected(cx);
                                        }))
                                    }),
                            ),
                    )
                    .into_any_element()
            }
            SelectionBarSnapshot::Completed { count } => div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(colors.foreground)
                                .child(format!("{count} selected")),
                        )
                        .child(
                            Button::new("bulk-clear-selection")
                                .ghost()
                                .small()
                                .label("Clear")
                                .when(!closing, |b| {
                                    b.on_click(cx.listener(|this, _, _, cx| {
                                        this.clear_current_selection(cx);
                                    }))
                                }),
                        ),
                )
                .child(
                    Button::new("bulk-remove-completed")
                        .outline()
                        .small()
                        .icon(I::Trash)
                        .label("Remove")
                        .when(!closing, |b| {
                            b.on_click(cx.listener(|this, _, _, cx| {
                                this.bulk_remove_selected(cx);
                            }))
                        }),
                )
                .into_any_element(),
        }
    }
}
