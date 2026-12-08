use super::actions::*;
use super::components::{
    BookCoverThumb, CachedSettingsHeaderView, CachedTitleBarView, EmptyState, MutedText,
    ProgressMeter, SectionCard, SegmentedGroup, SettingRow,
};
use super::*;
use crate::model::human_bytes;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    assets::IconName as I,
    component::{
        button::*, input::Input, native_menu::NativeMenu, select::Select, switch::Switch, *,
    },
};
use std::hash::{Hash, Hasher};
use std::time::Duration;

const CONTENT_MAX_W: f32 = 860.0;

pub(super) fn muted(text: impl Into<SharedString>, _cx: &App) -> MutedText {
    MutedText::new(text)
}

pub(super) fn icon(name: I) -> Icon {
    Icon::new(name).size_4()
}

impl Render for KindleThing {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(not(feature = "fake-ui"))]
        let _ = window;
        let colors = cx.theme().colors;
        if self.settings_view {
            self.ensure_presets_cache(cx);
        } else if self.online_search_view || self.reader_notes_view {
            // Online search and reader notes render directly without a virtual list cache.
        } else if self.device_view {
            self.ensure_device_cache(cx);
        } else if self.calibre_view {
            self.ensure_calibre_cache(cx);
        } else if self.completed_view {
            self.ensure_completed_cache(cx);
        } else {
            self.ensure_queue_cache(cx);
        }
        let body = if self.settings_view {
            self.settings_screen(cx)
        } else {
            let main = div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(self.top_bar(cx));

            #[cfg(feature = "fake-ui")]
            let main = main.child(self.fake_bar(cx));

            let main = main
                .when_some(self.notice_banner(cx), |view, banner| view.child(banner))
                .child(div().flex_1().min_h_0().overflow_hidden().flex().child(
                    if self.online_search_view {
                        self.online_search_screen(cx)
                    } else if self.reader_notes_view {
                        self.reader_notes_screen(cx)
                    } else if self.device_view {
                        self.device_manager_view(cx)
                    } else if self.calibre_view {
                        self.calibre_browser_view(cx)
                    } else {
                        self.queue(cx)
                    },
                ))
                .when(
                    !self.device_view
                        && !self.calibre_view
                        && !self.reader_notes_view
                        && !self.online_search_view,
                    |view| view.child(self.footer(cx)),
                );

            main.into_any_element()
        };

        div()
            .id("kindle-thing")
            .key_context("KindleThing")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.background)
            .text_color(colors.foreground)
            .text_base()
            .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.import_paths(paths.0.to_vec(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &crate::OpenBooks, window, cx| {
                if !this.has_open_modal() {
                    this.pick_files_or_folders(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &crate::OpenSettings, _, cx| {
                if !this.has_open_modal() {
                    this.toggle_settings(cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &crate::OpenCommandPalette, window, cx| {
                    this.open_command_palette(window, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &crate::FocusSearch, window, cx| {
                this.focus_active_search(window, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::PasteFiles, window, cx| {
                if !this.has_open_modal() {
                    this.paste_from_clipboard(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &crate::ConvertAll, _, cx| {
                this.handle_convert_all_shortcut(cx);
            }))
            .on_action(cx.listener(|this, _: &crate::SelectAll, _, cx| {
                this.handle_select_all(cx);
            }))
            .on_action(cx.listener(|this, _: &crate::PreviewSelected, _, cx| {
                this.handle_preview_selected(cx);
            }))
            .on_action(cx.listener(|this, _: &crate::DeleteSelected, _, cx| {
                this.handle_delete_selected(cx);
            }))
            .on_action(cx.listener(|this, _: &crate::MoveSelectionUp, _, cx| {
                this.handle_move_selection(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::MoveSelectionDown, _, cx| {
                this.handle_move_selection(1, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::ScrollPageUp, _, cx| {
                this.handle_scroll_page(false, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::ScrollPageDown, _, cx| {
                this.handle_scroll_page(true, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::ScrollHome, _, cx| {
                this.handle_scroll_edge(false, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::ScrollEnd, _, cx| {
                this.handle_scroll_edge(true, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::EscapeAction, window, cx| {
                this.handle_escape(window, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::Quit, _, cx| {
                if this.can_close(cx) {
                    cx.quit();
                }
            }))
            .on_action(cx.listener(|this, action: &OpenBookDetailsAction, _, cx| {
                this.open_book_details_window(action.id.clone(), cx);
            }))
            .on_action(cx.listener(|this, action: &PreviewBookAction, _, cx| {
                this.open_preview_window_for(&action.id, cx);
            }))
            .on_action(cx.listener(|this, action: &AssignBookPresetAction, _, cx| {
                this.assign_book_typography_preset(&action.book_id, action.preset_id.clone(), cx);
            }))
            .on_action(cx.listener(|this, action: &SetBookPdfModeAction, _, cx| {
                this.set_book_pdf_mode(&action.book_id, action.mode, cx);
            }))
            .on_action(cx.listener(|this, action: &OpenNewPresetAction, _, cx| {
                this.open_preset_editor_window(None, action.assign_to_book_id.clone(), cx);
            }))
            .on_action(cx.listener(|this, action: &EditPresetAction, _, cx| {
                this.open_preset_editor_window(Some(action.id.clone()), None, cx);
            }))
            .on_action(cx.listener(|this, action: &DuplicatePresetAction, _, cx| {
                this.duplicate_typography_preset(&action.id, cx);
            }))
            .on_action(cx.listener(|this, action: &DeletePresetAction, _, cx| {
                this.delete_typography_preset(&action.id, cx);
            }))
            .on_action(cx.listener(|this, action: &ExportBookAction, window, cx| {
                this.export_book_by_id(&action.id, window, cx);
            }))
            .on_action(cx.listener(|this, action: &RevealBookOutputAction, _, _| {
                this.reveal_book_output(&action.id);
            }))
            .on_action(cx.listener(|this, action: &RevealBookSourceAction, _, _| {
                this.reveal_book_source(&action.id);
            }))
            .on_action(cx.listener(|this, action: &RetryBookAction, _, cx| {
                this.retry_book(&action.id, cx);
            }))
            .on_action(cx.listener(|this, action: &RequeueBookAction, window, cx| {
                this.requeue_book(&action.id, window, cx);
            }))
            .on_action(cx.listener(|this, action: &RemoveBookAction, _, cx| {
                this.remove_book(&action.id, cx);
            }))
            .on_action(
                cx.listener(|this, action: &MatchMetadataAction, window, cx| {
                    this.open_metadata_match_modal_in(
                        &action.id,
                        action.start_on_covers,
                        window,
                        cx,
                    );
                }),
            )
            .on_action(cx.listener(|this, action: &WriteSidecarAction, _, cx| {
                this.write_metadata_sidecar(&action.id, cx);
            }))
            .on_action(cx.listener(|this, action: &CancelBookAction, _, cx| {
                if this.active.as_deref() == Some(action.id.as_str()) {
                    this.cancel_active_job(cx);
                }
            }))
            .on_action(cx.listener(|this, action: &BulkAssignPresetAction, _, cx| {
                this.bulk_assign_preset_to_selected(action.preset_id.clone(), cx);
            }))
            .on_action(cx.listener(|this, _: &RevealLogsAction, _, _| {
                this.reveal_logs();
            }))
            .on_action(cx.listener(|this, action: &DeleteDeviceBookAction, _, cx| {
                this.delete_device_book(action.filename.clone(), cx);
            }))
            .on_action(
                cx.listener(|this, action: &EditDeviceBookMetadataAction, window, cx| {
                    this.open_device_metadata_modal_for(vec![action.target.clone()], window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, action: &ReprocessDeviceBookAction, _, cx| {
                    this.reprocess_device_books(vec![action.target.clone()], cx);
                }),
            )
            .on_action(
                cx.listener(|this, action: &SwapDeviceBookCoverAction, window, cx| {
                    this.pick_swap_device_cover(action.target.clone(), window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, action: &UpgradePdocToEbokAction, _, cx| {
                    this.start_pdoc_to_ebok_upgrade(Some(vec![action.target.clone()]), cx);
                }),
            )
            .on_action(
                cx.listener(|this, action: &AddCalibreBookAction, window, cx| {
                    this.add_calibre_book_by_dir(&action.book_dir, window, cx);
                }),
            )
            .on_action(cx.listener(|this, action: &RevealCalibreBookAction, _, _| {
                this.reveal_calibre_book_by_dir(&action.book_dir);
            }))
            .on_action(
                cx.listener(|this, action: &OpenOnlineSearchAction, window, cx| {
                    if action.tab == 3 {
                        this.open_online_downloads(cx);
                    } else {
                        let tab = match action.tab {
                            1 => OnlineSearchTab::Books,
                            2 => OnlineSearchTab::Comics,
                            _ => OnlineSearchTab::All,
                        };
                        this.open_online_search(Some(tab), window, cx);
                    }
                }),
            )
            .on_action(
                cx.listener(|this, _: &OpenCalibreSourceAction, window, cx| {
                    this.open_or_pick_calibre(window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &ToggleWebUrlSourceAction, window, cx| {
                    this.settings_view = false;
                    this.device_view = false;
                    this.calibre_view = false;
                    this.reader_notes_view = false;
                    this.online_search_view = false;
                    this.completed_view = false;
                    this.toggle_url_bar(window, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &PasteClipboardSourceAction, window, cx| {
                    this.paste_from_clipboard(window, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &OpenZlibSettingsAction, _, cx| {
                this.open_settings(cx);
            }))
            .child(
                self.title_bar_view
                    .clone()
                    .cached(CachedTitleBarView::cache_style()),
            )
            .child(body)
            .when(self.command_palette.is_visible(), |root| {
                root.child(self.command_palette_overlay(cx))
            })
            .when(self.metadata_modal.is_some(), |root| {
                root.child(self.metadata_modal_overlay(cx))
            })
            .when(self.bulk_modal.is_some(), |root| {
                root.child(self.bulk_modal_overlay(cx))
            })
            .when(self.device_meta_modal.is_some(), |root| {
                root.child(self.device_meta_modal_overlay(cx))
            })
            .when(self.auto_group_modal.is_some(), |root| {
                root.child(self.auto_group_modal_overlay(cx))
            })
            .when(self.pdoc_upgrade_modal.is_some(), |root| {
                root.child(self.pdoc_upgrade_modal_overlay(cx))
            })
            .when_some(
                {
                    #[cfg(feature = "fake-ui")]
                    {
                        self.show_fps
                            .then(|| gpui_fps::fps_monitor(window, cx).anchor(Anchor::BottomLeft))
                    }
                    #[cfg(not(feature = "fake-ui"))]
                    {
                        None::<AnyElement>
                    }
                },
                |root, hud| root.child(hud),
            )
    }
}

impl KindleThing {
    fn render_selection_bar_content(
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
                ids,
                eligible_copy,
                needs_convert,
                editable_count,
                editable_books,
                can_merge,
                failed_count,
                removable_count,
            } => {
                let busy = self.active.is_some() || !self.engine_ready();
                let ids_copy = ids.clone();
                let ids_conv = ids.clone();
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
                                        b.on_click(cx.listener(move |this, _, _, cx| {
                                            this.start_batch_for_ids(ids_copy.clone(), true, cx);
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
                                        b.on_click(cx.listener(move |this, _, _, cx| {
                                            this.start_batch_for_ids(ids_conv.clone(), false, cx);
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

    fn wrap_page_with_bottom_selection_bar(
        &mut self,
        page: impl IntoElement,
        live_snapshot: Option<SelectionBarSnapshot>,
        bar_id: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let reduce_motion = cx.reduce_motion();

        // Sync animation state machine per `bar_id` (resets immediately on view change so a
        // previous screen's exiting bar never ghosts onto a newly navigated screen).
        if self.selection_bar_anim.bar_id != Some(bar_id) {
            self.selection_bar_anim.bar_id = Some(bar_id);
            self.selection_bar_anim.closing = false;
            if let Some(snap) = live_snapshot {
                self.selection_bar_anim.open = true;
                self.selection_bar_anim.anim_gen = self.selection_bar_anim.anim_gen.wrapping_add(1);
                self.selection_bar_anim.snapshot = Some(snap);
            } else {
                self.selection_bar_anim.open = false;
                self.selection_bar_anim.snapshot = None;
            }
        } else if let Some(snap) = live_snapshot {
            if !self.selection_bar_anim.open || self.selection_bar_anim.closing {
                self.selection_bar_anim.open = true;
                self.selection_bar_anim.closing = false;
                self.selection_bar_anim.anim_gen = self.selection_bar_anim.anim_gen.wrapping_add(1);
            }
            self.selection_bar_anim.snapshot = Some(snap);
        } else if self.selection_bar_anim.open && !self.selection_bar_anim.closing {
            if reduce_motion {
                self.selection_bar_anim.open = false;
                self.selection_bar_anim.closing = false;
                self.selection_bar_anim.snapshot = None;
            } else {
                self.selection_bar_anim.open = false;
                self.selection_bar_anim.closing = true;
                self.selection_bar_anim.anim_gen = self.selection_bar_anim.anim_gen.wrapping_add(1);
                let exit_gen = self.selection_bar_anim.anim_gen;
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(SELECTION_BAR_EXIT_UNMOUNT_MS))
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if this.selection_bar_anim.closing
                            && this.selection_bar_anim.anim_gen == exit_gen
                        {
                            this.selection_bar_anim.closing = false;
                            this.selection_bar_anim.snapshot = None;
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }

        let closing = self.selection_bar_anim.closing;
        let anim_gen = self.selection_bar_anim.anim_gen;
        let bar_content = if self.selection_bar_anim.open || closing {
            self.selection_bar_anim
                .snapshot
                .clone()
                .map(|snap| self.render_selection_bar_content(&snap, closing, cx))
        } else {
            None
        };

        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(page)
            .when_some(bar_content, |root, bar_el| {
                let dur_ms = if reduce_motion {
                    1
                } else if closing {
                    SELECTION_BAR_EXIT_MS
                } else {
                    SELECTION_BAR_ENTER_MS
                };
                root.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_4()
                        .px_6()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .id(bar_id)
                                .w_full()
                                .max_w(px(CONTENT_MAX_W))
                                .rounded_xl()
                                .border_1()
                                .border_color(colors.ring)
                                .bg(colors.secondary)
                                .shadow_lg()
                                .px_3()
                                .py_2()
                                .when(!closing, |el| {
                                    el.occlude().on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                })
                                .child(bar_el)
                                .with_animation(
                                    (bar_id, anim_gen),
                                    Animation::new(Duration::from_millis(dur_ms)).with_easing(
                                        |t| {
                                            let inv = 1.0 - t.clamp(0.0, 1.0);
                                            1.0 - inv * inv * inv
                                        },
                                    ),
                                    move |el, delta| {
                                        let t = delta.clamp(0.0, 1.0);
                                        if closing {
                                            el.mb(px(-14.0 * t)).opacity(1.0 - t)
                                        } else {
                                            el.mb(px(-14.0 * (1.0 - t))).opacity(t)
                                        }
                                    },
                                ),
                        ),
                )
            })
            .into_any_element()
    }

    fn top_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let queued = self.queued_count;
        let complete = self.completed_count;
        let device_online = self.is_device_online();

        let device_label: SharedString = match self.device_action {
            Some(DeviceAction::Connecting) => "Connecting…".into(),
            Some(DeviceAction::Ejecting) => "Ejecting…".into(),
            None if self.connected => self.device_name.clone().into(),
            None if self.device_detected && self.device_ejected => "Safe to unplug".into(),
            None if self.device_detected => self.device_name.clone().into(),
            None => "No Kindle".into(),
        };
        let device_sub: Option<String> = match self.device_action {
            None if self.connected => Some(if let Some(free) = self.device_free_bytes {
                format!("{} free", human_bytes(free))
            } else {
                "Connected".into()
            }),
            None if self.device_detected && !self.device_ejected => {
                Some(if let Some(free) = self.device_free_bytes {
                    format!("{} free", human_bytes(free))
                } else {
                    "Ready".into()
                })
            }
            _ => None,
        };

        div()
            .h(px(56.))
            .flex_shrink_0()
            .px_6()
            .border_b_1()
            .border_color(colors.border)
            .flex()
            .items_center()
            .child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_W))
                    .mx_auto()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .h_8()
                            .p(px(3.))
                            .rounded(cx.theme().radius)
                            .bg(colors.muted)
                            .flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .child(self.view_tab(
                                "tab-queue",
                                "Queue",
                                queued,
                                !self.completed_view
                                    && !self.device_view
                                    && !self.calibre_view
                                    && !self.reader_notes_view
                                    && !self.online_search_view,
                                false,
                                cx,
                            ))
                            .child(self.view_tab(
                                "tab-complete",
                                "Completed",
                                complete,
                                self.completed_view
                                    && !self.device_view
                                    && !self.calibre_view
                                    && !self.reader_notes_view
                                    && !self.online_search_view,
                                true,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .when_some(self.top_bar_downloads_pill(cx), |view, pill| {
                                view.child(pill)
                            })
                            .when_some(self.top_bar_update_button(cx), |view, button| {
                                view.child(button)
                            })
                            .child(
                                div()
                                    .id("device-status-pill")
                                    .h_8()
                                    .px_3()
                                    .rounded(cx.theme().radius)
                                    .border_1()
                                    .border_color(if self.device_view {
                                        colors.ring
                                    } else {
                                        colors.border
                                    })
                                    .bg(if self.device_view {
                                        colors.accent
                                    } else {
                                        colors.secondary
                                    })
                                    .cursor_pointer()
                                    .hover(move |style| style.bg(colors.secondary_hover))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.device_view {
                                            this.device_view = false;
                                            this.selection_anchor = None;
                                            this.focused_row_index = None;
                                            cx.notify();
                                        } else {
                                            this.open_device_view(cx);
                                        }
                                    }))
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .child(div().size_2().rounded_full().flex_shrink_0().bg(
                                        if device_online {
                                            colors.success
                                        } else {
                                            colors.muted_foreground.opacity(0.65)
                                        },
                                    ))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if self.connected || self.device_detected {
                                                colors.foreground
                                            } else {
                                                colors.muted_foreground
                                            })
                                            .truncate()
                                            .child(device_label),
                                    )
                                    .when_some(device_sub, |view, status| {
                                        view.child(
                                            div()
                                                .text_xs()
                                                .text_color(colors.muted_foreground)
                                                .flex_shrink_0()
                                                .child(format!("· {status}")),
                                        )
                                    }),
                            )
                            .when(
                                self.connected || (self.device_detected && self.device_ejected),
                                |view| {
                                    view.child(
                                        Button::new("device-action")
                                            .outline()
                                            .label(if self.connected {
                                                "Eject"
                                            } else {
                                                "Reconnect"
                                            })
                                            .disabled(
                                                self.device_busy()
                                                    || self.active.is_some()
                                                    || !self.engine_ready(),
                                            )
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.device_action(this.connected, cx)
                                            })),
                                    )
                                },
                            )
                            .child(
                                Button::new("open-command-palette")
                                    .ghost()
                                    .icon(I::Command)
                                    .tooltip(if cfg!(target_os = "macos") {
                                        "Command Palette (⌘K)"
                                    } else {
                                        "Command Palette (Ctrl+K)"
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_command_palette(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("output-folder")
                                    .ghost()
                                    .icon(I::FolderOpen)
                                    .tooltip("Output folder")
                                    .on_click(
                                        cx.listener(|this, _, _, _| this.open_output_folder()),
                                    ),
                            )
                            .child(
                                Button::new("open-settings")
                                    .ghost()
                                    .icon(I::Settings)
                                    .tooltip(if cfg!(target_os = "macos") {
                                        "Settings (⌘,)"
                                    } else {
                                        "Settings (Ctrl+,)"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx))),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn notice_banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        let notice = self.notice.clone()?;
        let colors = cx.theme().colors;
        Some(
            div().px_6().pt_4().flex_shrink_0().child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_W))
                    .mx_auto()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.secondary)
                    .flex()
                    .gap_3()
                    .items_start()
                    .child(icon(I::Info).mt_0p5())
                    .child(div().flex_1().text_sm().child(notice))
                    .child(
                        Button::new("dismiss-notice")
                            .ghost()
                            .small()
                            .icon(I::X)
                            .tooltip("Dismiss")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.notice = None;
                                cx.notify();
                            })),
                    ),
            ),
        )
    }

    fn settings_screen(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let total_presets = self.settings.typography_presets.len();
        let indices = self.presets_cache.indices.clone();
        let item_kinds = self.presets_cache.item_kinds.clone();
        let matched_presets = indices.len();
        let preset_query = self.preset_search_input.read(cx).value();
        let filtering_presets = !preset_query.trim().is_empty();

        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::mem::discriminant(&self.update_state).hash(&mut hasher);
        match &self.update_state {
            UpdateState::Downloading { total, .. } => {
                matches!(total, Some(t) if *t > 0).hash(&mut hasher);
            }
            UpdateState::ManagedExternally { label, command } => {
                label.hash(&mut hasher);
                command.hash(&mut hasher);
            }
            UpdateState::Error(msg) => msg.hash(&mut hasher),
            _ => {}
        }
        (total_presets == 0).hash(&mut hasher);
        self.detected_kindle_model
            .map(KindleModel::as_str)
            .hash(&mut hasher);
        self.settings.kindle_model.as_str().hash(&mut hasher);
        self.settings.series_title_format.as_str().hash(&mut hasher);
        self.settings.device_folder_layout.label().hash(&mut hasher);
        self.settings.auto_stitch_spreads.hash(&mut hasher);
        self.settings.generate_xray.hash(&mut hasher);
        self.settings.generate_wordwise.hash(&mut hasher);
        self.settings.wordwise_difficulty.hash(&mut hasher);
        self.device_serial.hash(&mut hasher);
        self.active_profile_name.hash(&mut hasher);
        self.settings.device_profiles.len().hash(&mut hasher);
        for p in &self.settings.device_profiles {
            p.id.hash(&mut hasher);
            p.display_name.hash(&mut hasher);
            p.kindle_model.as_str().hash(&mut hasher);
        }
        self.zlib_session.is_authenticated().hash(&mut hasher);
        self.zlib_session.domain.hash(&mut hasher);
        self.zlib_session.email.hash(&mut hasher);
        self.zlib_session.daily_used.hash(&mut hasher);
        self.zlib_session.daily_limit.hash(&mut hasher);
        self.zlib_auth_busy.hash(&mut hasher);
        self.zlib_auth_error.hash(&mut hasher);
        self.zlib_show_cookie_login.hash(&mut hasher);
        self.zlib_probing_domains.hash(&mut hasher);
        self.zlib_domain_probes.len().hash(&mut hasher);
        for probe in &self.zlib_domain_probes {
            probe.domain.hash(&mut hasher);
            probe.healthy.hash(&mut hasher);
            probe.detail.hash(&mut hasher);
        }
        self.settings.zlib_domain.hash(&mut hasher);
        self.settings.max_parallel_downloads.hash(&mut hasher);
        let before_layout_key = hasher.finish();

        let page = sticky_virtual_page(
            cx.entity().clone(),
            "settings-scroll",
            &self.presets_scroll,
            item_kinds,
            move |this, range, _window, cx| {
                let total_matched = indices.len();
                range
                    .filter_map(|row_ix| {
                        let preset_ix = *indices.get(row_ix)?;
                        let preset = this.settings.typography_presets.get(preset_ix)?;
                        Some(this.preset_row(preset, row_ix == 0, row_ix + 1 == total_matched, cx))
                    })
                    .collect()
            },
        )
        .max_width(px(CONTENT_MAX_W))
        .pad_x(px(24.))
        .pad_top(px(24.))
        .pad_bottom(px(24.))
        .before_blocks(
            cx.entity().clone(),
            before_layout_key,
            7,
            px(20.),
            if total_presets > 0 { px(4.) } else { px(0.) },
            |this, block_ix, _window, cx| this.settings_before_block(block_ix, cx),
        );

        let page = if total_presets > 0 {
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
                            Input::new(&self.preset_search_input)
                                .prefix(icon(I::Search).text_color(colors.muted_foreground))
                                .cleanable(true),
                        ),
                    )
                    .when(filtering_presets, |bar| {
                        bar.child(
                            div()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .flex_shrink_0()
                                .child(format!("{matched_presets} of {total_presets}")),
                        )
                    }),
            )
            .sticky_fade(colors.background, px(24.), px(-1.))
        } else {
            page
        };

        let page = if total_presets > 0 && matched_presets == 0 {
            page.after(
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .px_4()
                    .py_5()
                    .child(MutedText::new("No presets match your search.")),
            )
        } else {
            page
        };

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                self.settings_header_view
                    .clone()
                    .cached(CachedSettingsHeaderView::cache_style()),
            )
            .when_some(self.notice_banner(cx), |view, banner| view.child(banner))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(page),
            )
            .into_any_element()
    }

    fn settings_before_block(&self, block_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let busy = self.active.is_some();

        let toggle_row =
            |id: &'static str,
             title: &'static str,
             description: &'static str,
             enabled: bool,
             last: bool,
             on_toggle: fn(&mut KindleThing, &mut Context<Self>)| {
                let row = SettingRow::new(
                    title,
                    description,
                    Switch::new(id)
                        .checked(enabled)
                        .disabled(busy)
                        .color(colors.primary)
                        .accessibility_label(title)
                        .on_change(cx.listener(move |this, _, _, cx| on_toggle(this, cx))),
                );
                if last { row.last() } else { row }
            };

        match block_ix {
            0 => self.updates_card(cx),
            1 => {
                let model_subtitle = if self.settings.kindle_model == KindleModel::Auto {
                    if let Some(m) = self
                        .detected_kindle_model
                        .filter(|m| *m != KindleModel::Auto)
                    {
                        let (w, h) = m.dimensions();
                        format!("Auto-detected: {} ({w}×{h})", m.label())
                    } else {
                        "Connect Kindle to auto-detect, or defaults to Paperwhite 12th Gen (1264×1680)"
                            .to_owned()
                    }
                } else {
                    let (w, h) = self.settings.kindle_model.dimensions();
                    format!("{} ({w}×{h})", self.settings.kindle_model.label())
                };
                let series_format_pills: Vec<_> = SeriesTitleFormat::all()
                    .iter()
                    .copied()
                    .enumerate()
                    .map(|(idx, fmt)| {
                        let active = self.settings.series_title_format == fmt;
                        div()
                            .id(SharedString::from(format!("setting-series-format-{idx}")))
                            .h(px(26.))
                            .px_2p5()
                            .rounded(px(5.))
                            .flex()
                            .items_center()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .when(!busy, |el| el.cursor_pointer())
                            .when(active, |el| {
                                el.bg(colors.background).text_color(colors.foreground)
                            })
                            .when(!active, |el| {
                                el.text_color(colors.muted_foreground).when(!busy, |el| {
                                    el.hover(move |s| s.text_color(colors.foreground))
                                })
                            })
                            .when(!busy, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_series_title_format(fmt, cx);
                                }))
                            })
                            .child(fmt.label())
                    })
                    .collect();
                let layout_pills: Vec<_> = DeviceFolderLayout::all()
                    .iter()
                    .copied()
                    .enumerate()
                    .map(|(idx, layout)| {
                        let active = self.settings.device_folder_layout == layout;
                        div()
                            .id(SharedString::from(format!("setting-folder-layout-{idx}")))
                            .h(px(26.))
                            .px_2p5()
                            .rounded(px(5.))
                            .flex()
                            .items_center()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .when(!busy, |el| el.cursor_pointer())
                            .when(active, |el| {
                                el.bg(colors.background).text_color(colors.foreground)
                            })
                            .when(!active, |el| {
                                el.text_color(colors.muted_foreground).when(!busy, |el| {
                                    el.hover(move |s| s.text_color(colors.foreground))
                                })
                            })
                            .when(!busy, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_device_folder_layout(layout, cx);
                                }))
                            })
                            .child(layout.label())
                    })
                    .collect();

                SectionCard::new(
                    "Kindle & device storage",
                    div()
                        .rounded_lg()
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.background)
                        .flex()
                        .flex_col()
                        .child(SettingRow::new(
                            "Target Kindle model",
                            model_subtitle,
                            div().w(px(230.)).child(
                                Select::new(&self.kindle_model_select)
                                    .menu_width(px(300.))
                                    .disabled(busy)
                                    .accessibility_label("Target Kindle model"),
                            ),
                        ))
                        .child(SettingRow::new(
                            "Series library grouping",
                            self.settings.series_title_format.description(),
                            SegmentedGroup::new(series_format_pills).wrap(),
                        ))
                        .child(SettingRow::new(
                            "On-device folder organization",
                            self.settings.device_folder_layout.description(),
                            SegmentedGroup::new(layout_pills).wrap(),
                        ))
                        .child(
                            SettingRow::new(
                                "Per-Kindle auto-profiles",
                                if let Some(ref prof_name) = self.active_profile_name {
                                    format!("Active profile: {prof_name} (switches automatically on USB connect)")
                                } else if self.device_serial.is_some() {
                                    "Save your current model, layout, and comic settings for this Kindle's USB serial".to_owned()
                                } else {
                                    "Connect a Kindle over USB to save a profile that auto-switches whenever that device plugs in".to_owned()
                                },
                                Button::new("settings-save-kindle-profile")
                                    .outline()
                                    .small()
                                    .icon(I::Tablet)
                                    .label(if self.active_profile_name.is_some() {
                                        "Update profile"
                                    } else {
                                        "Save profile"
                                    })
                                    .disabled(busy || self.device_serial.is_none())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.save_current_kindle_profile(cx);
                                    })),
                            )
                            .when(self.settings.device_profiles.is_empty(), SettingRow::last),
                        )
                        .when(!self.settings.device_profiles.is_empty(), |card| {
                            card.children(self.settings.device_profiles.iter().enumerate().map(
                                |(idx, profile)| {
                                    let is_active_serial = self
                                        .device_serial
                                        .as_deref()
                                        .is_some_and(|s| s.eq_ignore_ascii_case(&profile.serial));
                                    let serial_apply = profile.serial.clone();
                                    let id_del = profile.id.clone();
                                    let summary = format!(
                                        "{} · {} · {}",
                                        profile.kindle_model.label(),
                                        profile.folder_layout.label(),
                                        if profile.auto_stitch_spreads {
                                            "Auto-stitch on"
                                        } else {
                                            "Auto-stitch off"
                                        }
                                    );
                                    div()
                                        .id(SharedString::from(format!("settings-profile-{idx}")))
                                        .px_4()
                                        .py_2p5()
                                        .border_t_1()
                                        .border_color(colors.border)
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_3()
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
                                                        .child(
                                                            div()
                                                                .text_sm()
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .truncate()
                                                                .child(profile.display_name.clone()),
                                                        )
                                                        .when(is_active_serial, |row| {
                                                            row.child(
                                                                div()
                                                                    .px_1p5()
                                                                    .py_0p5()
                                                                    .rounded_sm()
                                                                    .bg(colors.success.opacity(0.14))
                                                                    .text_xs()
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(colors.success)
                                                                    .child("Connected"),
                                                            )
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(colors.muted_foreground)
                                                        .truncate()
                                                        .child(summary),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .flex()
                                                .items_center()
                                                .gap_1p5()
                                                .child(
                                                    Button::new(SharedString::from(format!(
                                                        "apply-profile-{idx}"
                                                    )))
                                                    .outline()
                                                    .small()
                                                    .label("Apply")
                                                    .disabled(busy)
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.apply_saved_kindle_profile(
                                                                &serial_apply,
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                                )
                                                .child(
                                                    Button::new(SharedString::from(format!(
                                                        "delete-profile-{idx}"
                                                    )))
                                                    .ghost()
                                                    .small()
                                                    .icon(I::Trash)
                                                    .tooltip("Delete profile")
                                                    .disabled(busy)
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.delete_saved_kindle_profile(
                                                                &id_del, cx,
                                                            );
                                                        },
                                                    )),
                                                ),
                                        )
                                },
                            ))
                        }),
                )
                .into_any_element()
            }
            2 => self.zlib_settings_card(cx),
            3 => {
                let spread_option = |id: &'static str, label: &'static str, mode: SpreadMode| {
                    let active = self.settings.spread_mode == mode;
                    div()
                        .id(id)
                        .h(px(26.))
                        .px_3()
                        .rounded(px(5.))
                        .flex()
                        .items_center()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .when(!busy, |el| el.cursor_pointer())
                        .when(active, |el| {
                            el.bg(colors.background).text_color(colors.foreground)
                        })
                        .when(!active, |el| {
                            el.text_color(colors.muted_foreground).when(!busy, |el| {
                                el.hover(move |s| s.text_color(colors.foreground))
                            })
                        })
                        .when(!busy, |el| {
                            el.on_click(
                                cx.listener(move |this, _, _, cx| this.set_spread_mode(mode, cx)),
                            )
                        })
                        .child(label)
                };
                let sharpen_pills: Vec<_> = ComicSharpen::all()
                    .iter()
                    .copied()
                    .map(|sharpen| {
                        let active = self.settings.comic_sharpen == sharpen;
                        div()
                            .id(SharedString::from(format!(
                                "setting-sharpen-{}",
                                sharpen.as_str()
                            )))
                            .h(px(26.))
                            .px_3()
                            .rounded(px(5.))
                            .flex()
                            .items_center()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .when(!busy, |el| el.cursor_pointer())
                            .when(active, |el| {
                                el.bg(colors.background).text_color(colors.foreground)
                            })
                            .when(!active, |el| {
                                el.text_color(colors.muted_foreground).when(!busy, |el| {
                                    el.hover(move |s| s.text_color(colors.foreground))
                                })
                            })
                            .when(!busy, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_comic_sharpen(sharpen, cx);
                                }))
                            })
                            .child(sharpen.label())
                    })
                    .collect();
                let gamma_pct = self.settings.comic_gamma_pct;
                let gamma_stepper = div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new("setting-gamma-dec")
                            .outline()
                            .small()
                            .icon(I::Minus)
                            .tooltip("Darker blacks & midtones (-10%)")
                            .disabled(busy || gamma_pct <= MIN_COMIC_GAMMA_PCT)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let next = this
                                    .settings
                                    .comic_gamma_pct
                                    .saturating_sub(10)
                                    .max(MIN_COMIC_GAMMA_PCT);
                                this.set_comic_gamma_pct(next, cx);
                            })),
                    )
                    .child(
                        Button::new("setting-gamma-reset")
                            .ghost()
                            .small()
                            .compact()
                            .min_w(px(48.))
                            .label(format!("{gamma_pct}%"))
                            .tooltip("Reset gamma to 100%")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_comic_gamma_pct(100, cx);
                            })),
                    )
                    .child(
                        Button::new("setting-gamma-inc")
                            .outline()
                            .small()
                            .icon(I::Plus)
                            .tooltip("Brighter midtones (+10%)")
                            .disabled(busy || gamma_pct >= MAX_COMIC_GAMMA_PCT)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let next = this
                                    .settings
                                    .comic_gamma_pct
                                    .saturating_add(10)
                                    .min(MAX_COMIC_GAMMA_PCT);
                                this.set_comic_gamma_pct(next, cx);
                            })),
                    );
                SectionCard::new(
                    "Comic & manga image processing",
                    div()
                        .rounded_lg()
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.background)
                        .flex()
                        .flex_col()
                        .child(SettingRow::new(
                            "Double-page spreads",
                            "How wide two-page spreads are handled",
                            SegmentedGroup::new([
                                spread_option("spread-keep", "Keep", SpreadMode::Keep),
                                spread_option("spread-split", "Split", SpreadMode::Split),
                                spread_option("spread-rotate", "Rotate", SpreadMode::Rotate),
                            ]),
                        ))
                        .child(toggle_row(
                            "setting-auto-stitch-spreads",
                            "Auto-stitch split spreads",
                            "Detect consecutive manga/comic pages that form one double-page spread and stitch them seamlessly (respects covers & chapter boundaries)",
                            self.settings.auto_stitch_spreads,
                            false,
                            KindleThing::toggle_auto_stitch_spreads,
                        ))
                        .child(toggle_row(
                            "setting-crop-margins",
                            "Margin cropping",
                            "Trim empty outer borders on comic and manga pages",
                            self.settings.crop_margins,
                            false,
                            KindleThing::toggle_crop_margins,
                        ))
                        .child(toggle_row(
                            "setting-slice-webtoons",
                            "Webtoon strip slicing",
                            "Slice tall vertical strips at horizontal panel gutters",
                            self.settings.slice_webtoons,
                            false,
                            KindleThing::toggle_slice_webtoons,
                        ))
                        .child(toggle_row(
                            "setting-rainbow-eraser",
                            "Colorsoft rainbow eraser",
                            "Reduce diagonal halftone moiré on color e-ink screens",
                            self.settings.rainbow_eraser,
                            false,
                            KindleThing::toggle_rainbow_eraser,
                        ))
                        .child(toggle_row(
                            "setting-clean-scans",
                            "Clean scans",
                            "Turn off-white or yellowed paper pure white and washed-out blacks true black",
                            self.settings.clean_scans,
                            false,
                            KindleThing::toggle_clean_scans,
                        ))
                        .child(toggle_row(
                            "setting-one-bit-bw",
                            "1-bit B&W manga compression",
                            "Encode B&W and grayscale manga pages as Atkinson-dithered 1-bit PNG (~60–70% smaller); preserves covers, color pages, and continuous-tone shading",
                            self.settings.one_bit_bw,
                            false,
                            KindleThing::toggle_one_bit_bw,
                        ))
                        .child(SettingRow::new(
                            "Page sharpening",
                            "Unsharp mask after resizing for crisp E-Ink line art",
                            SegmentedGroup::new(sharpen_pills),
                        ))
                        .child(
                            SettingRow::new(
                                "Gamma & black level",
                                "Darken or lighten midtones and line art (100% = neutral)",
                                gamma_stepper,
                            )
                            .last(),
                        ),
                )
                .into_any_element()
            }
            4 => {
                let panel_option = |id: &'static str, mode: ComicPanelMode| {
                    let active = self.settings.panel_mode == mode;
                    div()
                        .id(id)
                        .h(px(26.))
                        .px_3()
                        .rounded(px(5.))
                        .flex()
                        .items_center()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .when(!busy, |el| el.cursor_pointer())
                        .when(active, |el| {
                            el.bg(colors.background).text_color(colors.foreground)
                        })
                        .when(!active, |el| {
                            el.text_color(colors.muted_foreground).when(!busy, |el| {
                                el.hover(move |s| s.text_color(colors.foreground))
                            })
                        })
                        .when(!busy, |el| {
                            el.on_click(
                                cx.listener(move |this, _, _, cx| this.set_panel_mode(mode, cx)),
                            )
                        })
                        .child(mode.label())
                };
                SectionCard::new(
                    "Comic & manga KFX layout",
                    div()
                        .rounded_lg()
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.background)
                        .flex()
                        .flex_col()
                        .child(SettingRow::new(
                            "Panel navigation",
                            "Virtual Panels (Kindle Manga) or auto-detected Guided View",
                            SegmentedGroup::new([
                                panel_option("panel-virtual", ComicPanelMode::VirtualPanels),
                                panel_option("panel-guided", ComicPanelMode::GuidedView),
                                panel_option("panel-off", ComicPanelMode::Off),
                            ]),
                        ))
                        .child(toggle_row(
                            "setting-facing-pages",
                            "Dynamic landscape facing spreads",
                            "Show 1 page in portrait and 2-page spreads in landscape on Kindle",
                            self.settings.facing_pages,
                            false,
                            KindleThing::toggle_facing_pages,
                        ))
                        .child(toggle_row(
                            "setting-webtoon-scroll",
                            "Native webtoon continuous scroll",
                            "Use Kindle vertical scroll mode instead of slicing tall strips",
                            self.settings.webtoon_scroll,
                            false,
                            KindleThing::toggle_webtoon_scroll,
                        ))
                        .child(toggle_row(
                            "setting-hdv-tiles",
                            "HDV tiled high-res images",
                            "Split >1920px comic pages into high-resolution 512px HDV tiles for sharper zoom",
                            self.settings.hdv_tiles,
                            false,
                            KindleThing::toggle_hdv_tiles,
                        ))
                        .child(toggle_row(
                            "setting-thumbnails",
                            "Page thumbnail scrubber",
                            "Embed page thumbnails for Kindle's quick scrubber bar",
                            self.settings.thumbnails,
                            false,
                            KindleThing::toggle_thumbnails,
                        ))
                        .child(toggle_row(
                            "setting-auto-contrast",
                            "Auto-contrast hint",
                            "Ask Kindle to automatically boost comic page contrast",
                            self.settings.auto_contrast,
                            true,
                            KindleThing::toggle_auto_contrast,
                        )),
                )
                .into_any_element()
            }
            5 => {
                let ww_diff_pills: Vec<_> = (MIN_WORDWISE_DIFFICULTY..=MAX_WORDWISE_DIFFICULTY)
                    .map(|level| {
                        let active = self.settings.wordwise_difficulty == level;
                        div()
                            .id(SharedString::from(format!("setting-ww-diff-{level}")))
                            .h(px(26.))
                            .px_2p5()
                            .rounded(px(5.))
                            .flex()
                            .items_center()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .when(!busy, |el| el.cursor_pointer())
                            .when(active, |el| {
                                el.bg(colors.background).text_color(colors.foreground)
                            })
                            .when(!active, |el| {
                                el.text_color(colors.muted_foreground).when(!busy, |el| {
                                    el.hover(move |s| s.text_color(colors.foreground))
                                })
                            })
                            .when(!busy, |el| {
                                el.on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_wordwise_difficulty(level, cx);
                                }))
                            })
                            .child(level.to_string())
                    })
                    .collect();
                SectionCard::new(
                    "Books, sidecars & PDF",
                    div()
                        .rounded_lg()
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.background)
                        .flex()
                        .flex_col()
                        .child(toggle_row(
                            "setting-generate-xray",
                            "Offline X-Ray (.asc)",
                            "Generate local character & term index sidecars for reflowable books with an ASIN (works fully offline on Kindle)",
                            self.settings.generate_xray,
                            false,
                            KindleThing::toggle_generate_xray,
                        ))
                        .child(toggle_row(
                            "setting-generate-wordwise",
                            "Offline Word Wise (.kll)",
                            "Generate inline vocabulary glosses & auto-install offline English companion dictionaries to Kindle /system/kll/",
                            self.settings.generate_wordwise,
                            false,
                            KindleThing::toggle_generate_wordwise,
                        ))
                        .child(SettingRow::new(
                            "Word Wise hint density",
                            "1 = fewest hints (hardest words only) · 5 = most hints",
                            SegmentedGroup::new(ww_diff_pills),
                        ))
                        .child(toggle_row(
                            "setting-pdf-reflow",
                            "Reflowable PDF mode",
                            "Default for PDFs: extract text & chapters into reflowable KFX instead of Print Replica (can also be toggled per PDF)",
                            self.settings.pdf_reflow,
                            false,
                            KindleThing::toggle_pdf_reflow,
                        ))
                        .child(toggle_row(
                            "setting-auto-detect-pdf-comics",
                            "Auto-detect comic PDFs",
                            "Treat image-based PDF comics (such as Humble Bundle) as comics automatically",
                            self.settings.auto_detect_pdf_comics,
                            false,
                            KindleThing::toggle_auto_detect_pdf_comics,
                        ))
                        .child(toggle_row(
                            "setting-auto-covers",
                            "Auto-generate covers",
                            "Create clean typographic covers for coverless Markdown, TXT, LaTeX, Org, AsciiDoc, and PDF files",
                            self.settings.auto_generate_covers,
                            true,
                            KindleThing::toggle_auto_generate_covers,
                        )),
                )
                .into_any_element()
            }
            _ => {
                let total_presets = self.settings.typography_presets.len();
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .px_1()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .child("Reading typography & CSS"),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .when(total_presets == 0, |el| {
                                        el.rounded_t_lg().border_t_1().border_x_1()
                                    })
                                    .when(total_presets > 0, |el| el.rounded_lg().border_1())
                                    .border_color(colors.border)
                                    .bg(colors.background)
                                    .p_4()
                                    .flex()
                                    .items_center()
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
                                                    .text_sm()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child("Reading presets"),
                                            )
                                            .child(MutedText::new(
                                                "Create named typography and CSS presets, then assign them to books.",
                                            )),
                                    )
                                    .child(
                                        Button::new("new-typography-preset")
                                            .outline()
                                            .small()
                                            .icon(I::Plus)
                                            .label("New preset")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.open_preset_editor_window(None, None, cx);
                                            })),
                                    ),
                            )
                            .when(total_presets == 0, |col| {
                                col.child(
                                    div()
                                        .rounded_b_lg()
                                        .border_1()
                                        .border_color(colors.border)
                                        .bg(colors.background)
                                        .px_4()
                                        .py_5()
                                        .child(MutedText::new(
                                            "No presets yet. Click \"New preset\" to create one.",
                                        )),
                                )
                            }),
                    )
                    .into_any_element()
            }
        }
    }

    fn zlib_settings_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let engine_ready = self.engine_ready();
        let auth_busy = self.zlib_auth_busy;
        let signed_in = self.zlib_session.is_authenticated();
        let max_parallel = self.settings.max_parallel_downloads;

        let account_section: AnyElement = if signed_in {
            let identity_label = if !self.zlib_session.name.trim().is_empty()
                && !self.zlib_session.email.trim().is_empty()
            {
                format!("{} ({})", self.zlib_session.name, self.zlib_session.email)
            } else if !self.zlib_session.email.trim().is_empty() {
                self.zlib_session.email.clone()
            } else {
                format!("User #{}", self.zlib_session.user_id)
            };
            let mut detail_parts = Vec::new();
            if let Some(quota) = self.zlib_session.quota_summary() {
                detail_parts.push(quota);
            }
            if !self.zlib_session.domain.trim().is_empty() {
                detail_parts.push(format!(
                    "Mirror: {}",
                    self.zlib_session.domain.trim_start_matches("https://")
                ));
            }
            let detail_line = if detail_parts.is_empty() {
                "Signed in and ready for Z-Library downloads.".to_owned()
            } else {
                detail_parts.join(" · ")
            };

            div()
                .w_full()
                .px_4()
                .py_3p5()
                .border_b_1()
                .border_color(colors.border)
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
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
                                        .gap_2()
                                        .child(
                                            div()
                                                .size_2()
                                                .rounded_full()
                                                .bg(colors.success)
                                                .flex_shrink_0(),
                                        )
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::MEDIUM)
                                                .truncate()
                                                .child(format!("Z-Library · {identity_label}")),
                                        ),
                                )
                                .child(muted(detail_line, cx)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .flex_shrink_0()
                                .child(
                                    Button::new("zlib-refresh-profile")
                                        .outline()
                                        .small()
                                        .icon(I::RotateCw)
                                        .label(if auth_busy { "Checking…" } else { "Refresh" })
                                        .disabled(auth_busy || !engine_ready)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.refresh_zlib_profile(cx);
                                        })),
                                )
                                .child(
                                    Button::new("zlib-sign-out")
                                        .outline()
                                        .small()
                                        .label("Sign out")
                                        .disabled(auth_busy || !engine_ready)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.logout_zlib(cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element()
        } else {
            div()
                .w_full()
                .px_4()
                .py_3p5()
                .border_b_1()
                .border_color(colors.border)
                .flex()
                .flex_col()
                .gap_2p5()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child("Z-Library account"),
                        )
                        .child(muted(
                            "Search works without signing in. Sign in with your Z-Library account to download books and unlock higher daily limits.",
                            cx,
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(Input::new(&self.zlib_email_input)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.zlib_password_input).mask_toggle()),
                        )
                        .child(
                            Button::new("zlib-sign-in")
                                .primary()
                                .label(if auth_busy { "Signing in…" } else { "Sign in" })
                                .disabled(auth_busy || !engine_ready)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_zlib_login(window, cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            Button::new("zlib-toggle-cookie-login")
                                .outline()
                                .small()
                                .label(if self.zlib_show_cookie_login {
                                    "Hide browser cookie login"
                                } else {
                                    "Sign in with browser cookies"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.zlib_show_cookie_login = !this.zlib_show_cookie_login;
                                    cx.notify();
                                })),
                        ),
                )
                .when(self.zlib_show_cookie_login, |col| {
                    col.child(
                        div()
                            .w_full()
                            .p_3()
                            .rounded_md()
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.secondary)
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(muted(
                                "If email/password login is rejected by Z-Library, sign in via your browser and paste the remix_userid and remix_userkey cookie values below.",
                                cx,
                            ))
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .w(px(170.))
                                            .flex_shrink_0()
                                            .child(Input::new(&self.zlib_userid_input)),
                                    )
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(&self.zlib_userkey_input).mask_toggle(),
                                        ),
                                    )
                                    .child(
                                        Button::new("zlib-save-cookies")
                                            .outline()
                                            .label(if auth_busy {
                                                "Verifying…"
                                            } else {
                                                "Use cookies"
                                            })
                                            .disabled(auth_busy || !engine_ready)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.submit_zlib_session_keys(window, cx);
                                            })),
                                    ),
                            ),
                    )
                })
                .into_any_element()
        };

        let parallel_stepper = div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                Button::new("setting-parallel-dec")
                    .outline()
                    .small()
                    .icon(I::Minus)
                    .tooltip("Fewer simultaneous downloads")
                    .disabled(max_parallel <= MIN_PARALLEL_DOWNLOADS)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let next = this
                            .settings
                            .max_parallel_downloads
                            .saturating_sub(1)
                            .max(MIN_PARALLEL_DOWNLOADS);
                        this.set_max_parallel_downloads(next, cx);
                    })),
            )
            .child(
                div()
                    .min_w(px(36.))
                    .text_center()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(max_parallel.to_string()),
            )
            .child(
                Button::new("setting-parallel-inc")
                    .outline()
                    .small()
                    .icon(I::Plus)
                    .tooltip("More simultaneous downloads")
                    .disabled(max_parallel >= MAX_PARALLEL_DOWNLOADS)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let next = this
                            .settings
                            .max_parallel_downloads
                            .saturating_add(1)
                            .min(MAX_PARALLEL_DOWNLOADS);
                        this.set_max_parallel_downloads(next, cx);
                    })),
            );

        SectionCard::new(
            "Z-Library & online downloads",
            div()
                .rounded_lg()
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .flex()
                .flex_col()
                .child(account_section)
                .when_some(self.zlib_auth_error.clone(), |col, err| {
                    col.child(
                        div()
                            .w_full()
                            .px_4()
                            .py_2p5()
                            .border_b_1()
                            .border_color(colors.border)
                            .bg(colors.warning.opacity(0.08))
                            .flex()
                            .items_start()
                            .gap_2()
                            .child(Icon::new(I::Info).size_4().text_color(colors.warning).mt_0p5())
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(colors.foreground)
                                    .child(err),
                            ),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .px_4()
                        .py_3p5()
                        .border_b_1()
                        .border_color(colors.border)
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child("Z-Library mirror URL"),
                                )
                                .child(muted(
                                    "Leave blank to auto-select the fastest reachable official mirror, or specify a mirror such as https://z-lib.sk.",
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(&self.zlib_domain_input).cleanable(true)),
                                )
                                .child(
                                    Button::new("zlib-save-domain")
                                        .outline()
                                        .label("Save")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.save_zlib_domain(cx);
                                        })),
                                )
                                .child(
                                    Button::new("zlib-probe-domains")
                                        .outline()
                                        .icon(I::RotateCw)
                                        .label(if self.zlib_probing_domains {
                                            "Testing…"
                                        } else {
                                            "Test mirrors"
                                        })
                                        .disabled(self.zlib_probing_domains || !engine_ready)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.probe_zlib_domains(cx);
                                        })),
                                ),
                        )
                        .when(!self.zlib_domain_probes.is_empty(), |col| {
                            col.child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_wrap()
                                    .gap_1p5()
                                    .children(self.zlib_domain_probes.iter().enumerate().map(
                                        |(ix, probe)| {
                                            let dom = probe.domain.clone();
                                            let short = probe
                                                .domain
                                                .trim_start_matches("https://")
                                                .to_owned();
                                            let label = format!("{short} · {}", probe.detail);
                                            let dot_color = if probe.healthy {
                                                colors.success
                                            } else {
                                                colors.muted_foreground
                                            };
                                            div()
                                                .id(SharedString::from(format!(
                                                    "zlib-probe-pill-{ix}"
                                                )))
                                                .px_2()
                                                .py_1()
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(colors.border)
                                                .bg(colors.secondary)
                                                .flex()
                                                .items_center()
                                                .gap_1p5()
                                                .text_xs()
                                                .text_color(if probe.healthy {
                                                    colors.foreground
                                                } else {
                                                    colors.muted_foreground
                                                })
                                                .when(probe.healthy, |el| {
                                                    el.cursor_pointer()
                                                        .hover(move |s| s.bg(colors.accent))
                                                        .on_click(cx.listener(
                                                            move |this, _, window, cx| {
                                                                this.select_zlib_domain(
                                                                    dom.clone(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                })
                                                .child(
                                                    div()
                                                        .size_1p5()
                                                        .rounded_full()
                                                        .bg(dot_color),
                                                )
                                                .child(label)
                                        },
                                    )),
                            )
                        }),
                )
                .child(
                    SettingRow::new(
                        "Max parallel downloads",
                        "Maximum number of simultaneous online book or comic volume downloads",
                        parallel_stepper,
                    )
                    .last(),
                ),
        )
        .into_any_element()
    }

    fn show_preset_context_menu(
        &self,
        preset_id: String,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        NativeMenu::new()
            .menu_with_icon(
                "Edit…",
                Icon::new(I::Pencil),
                Box::new(EditPresetAction {
                    id: preset_id.clone(),
                }),
            )
            .menu_with_icon(
                "Duplicate",
                Icon::new(I::Copy),
                Box::new(DuplicatePresetAction {
                    id: preset_id.clone(),
                }),
            )
            .separator()
            .menu_with_icon(
                "Delete",
                Icon::new(I::Trash),
                Box::new(DeletePresetAction { id: preset_id }),
            )
            .show(position, window, cx);
    }

    fn show_book_context_menu(
        &self,
        book_id: &str,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(book) = self.books.iter().find(|b| b.id == book_id) else {
            return;
        };
        self.focus.focus(window, cx);
        let id = book.id.clone();
        let is_active = self.active.as_deref() == Some(book.id.as_str());
        let editable = book.editable() && !is_active;
        let comic = book.kind == "comic";

        let mut menu = NativeMenu::new().menu_with_icon(
            if editable {
                "Edit details…"
            } else {
                "View details…"
            },
            Icon::new(if editable { I::Pencil } else { I::Info }),
            Box::new(OpenBookDetailsAction { id: id.clone() }),
        );

        menu = menu.menu_with_icon_disabled(
            "Preview pages…",
            Icon::new(I::Eye),
            !self.engine_ready(),
            Box::new(PreviewBookAction { id: id.clone() }),
        );

        if !comic && editable {
            let mut preset_menu = NativeMenu::new().menu_with_check(
                "None (Publisher defaults)",
                book.typography_preset_id.is_none(),
                Box::new(AssignBookPresetAction {
                    book_id: id.clone(),
                    preset_id: None,
                }),
            );
            if !self.settings.typography_presets.is_empty() {
                preset_menu = preset_menu.separator();
                for preset in &self.settings.typography_presets {
                    let checked = book.typography_preset_id.as_deref() == Some(preset.id.as_str());
                    preset_menu = preset_menu.menu_with_check(
                        preset.name.clone(),
                        checked,
                        Box::new(AssignBookPresetAction {
                            book_id: id.clone(),
                            preset_id: Some(preset.id.clone()),
                        }),
                    );
                }
            }
            preset_menu = preset_menu.separator().menu_with_icon(
                "New preset…",
                Icon::new(I::Plus),
                Box::new(OpenNewPresetAction {
                    assign_to_book_id: Some(id.clone()),
                }),
            );
            menu = menu.submenu("Reading preset", preset_menu);
        }

        if editable && book_is_pdf(book) {
            let is_auto = book.overrides.pdf_mode.is_none() && book.overrides.pdf_reflow.is_none();
            let is_replica = book.overrides.pdf_mode == Some(PdfMode::PrintReplica)
                || (book.overrides.pdf_mode.is_none() && book.overrides.pdf_reflow == Some(false));
            let is_reflow = book.overrides.pdf_mode == Some(PdfMode::Reflow)
                || (book.overrides.pdf_mode.is_none() && book.overrides.pdf_reflow == Some(true));
            let is_comic_pdf = book.overrides.pdf_mode == Some(PdfMode::Comic);
            let pdf_menu = NativeMenu::new()
                .menu_with_check(
                    "Auto (Global default)",
                    is_auto,
                    Box::new(SetBookPdfModeAction {
                        book_id: id.clone(),
                        mode: None,
                    }),
                )
                .separator()
                .menu_with_check(
                    "Print Replica (fixed pages)",
                    is_replica,
                    Box::new(SetBookPdfModeAction {
                        book_id: id.clone(),
                        mode: Some(PdfMode::PrintReplica),
                    }),
                )
                .menu_with_check(
                    "Reflowable (extract text)",
                    is_reflow,
                    Box::new(SetBookPdfModeAction {
                        book_id: id.clone(),
                        mode: Some(PdfMode::Reflow),
                    }),
                )
                .menu_with_check(
                    "Comic (image panels)",
                    is_comic_pdf,
                    Box::new(SetBookPdfModeAction {
                        book_id: id.clone(),
                        mode: Some(PdfMode::Comic),
                    }),
                );
            menu = menu.submenu("PDF mode", pdf_menu);
        }

        if editable {
            let engine_disabled = !self.engine_ready();
            menu = menu
                .separator()
                .menu_with_icon_disabled(
                    "Match metadata…",
                    Icon::new(I::Sparkles),
                    engine_disabled,
                    Box::new(MatchMetadataAction {
                        id: id.clone(),
                        start_on_covers: false,
                    }),
                )
                .menu_with_icon_disabled(
                    "Cover gallery…",
                    Icon::new(I::Image),
                    engine_disabled,
                    Box::new(MatchMetadataAction {
                        id: id.clone(),
                        start_on_covers: true,
                    }),
                )
                .menu_with_icon_disabled(
                    "Save metadata sidecar",
                    Icon::new(I::Save),
                    engine_disabled,
                    Box::new(WriteSidecarAction { id: id.clone() }),
                );
        }

        if is_active {
            menu = menu.separator().menu_with_icon_disabled(
                "Cancel conversion",
                Icon::new(I::X),
                self.cancelling_id.as_deref() == Some(book.id.as_str()),
                Box::new(CancelBookAction { id: id.clone() }),
            );
        }

        menu = menu.separator();

        if book.status == Status::Failed {
            menu = menu.menu_with_icon_disabled(
                "Retry",
                Icon::new(I::RotateCw),
                self.active.is_some() || !self.engine_ready(),
                Box::new(RetryBookAction { id: id.clone() }),
            );
        }
        if book.status == Status::Complete {
            menu = menu.menu_with_icon_disabled(
                "Queue again",
                Icon::new(I::RotateCcw),
                is_active,
                Box::new(RequeueBookAction { id: id.clone() }),
            );
        }
        if book.output.is_some() {
            menu = menu
                .menu_with_icon(
                    "Export KFX…",
                    Icon::new(I::Download),
                    Box::new(ExportBookAction { id: id.clone() }),
                )
                .menu_with_icon(
                    "Show converted book",
                    Icon::new(I::FolderOpen),
                    Box::new(RevealBookOutputAction { id: id.clone() }),
                );
        }
        menu = menu.menu_with_icon(
            "Show source",
            Icon::new(I::Folder),
            Box::new(RevealBookSourceAction { id: id.clone() }),
        );
        if book.status == Status::Failed {
            menu = menu.menu_with_icon(
                "View conversion logs",
                Icon::new(I::FileText),
                Box::new(RevealLogsAction),
            );
        }

        if !book.status.active() && !is_active {
            menu = menu.separator().menu_with_icon(
                if book.status == Status::Complete {
                    "Remove from list"
                } else {
                    "Remove from queue"
                },
                Icon::new(I::Trash),
                Box::new(RemoveBookAction { id }),
            );
        }

        menu.show(position, window, cx);
    }

    fn show_bulk_preset_menu(
        &self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        let selected_ids = self.selected_active_book_ids();
        let selected_set: HashSet<&str> = selected_ids.iter().map(String::as_str).collect();
        let editable_book_presets: Vec<Option<&str>> = self
            .books
            .iter()
            .filter(|b| {
                selected_set.contains(b.id.as_str())
                    && self.active.as_deref() != Some(b.id.as_str())
                    && b.editable()
                    && b.kind != "comic"
            })
            .map(|b| b.typography_preset_id.as_deref())
            .collect();
        let shared_preset: Option<Option<&str>> = if let Some(&first) =
            editable_book_presets.first()
            && editable_book_presets.iter().all(|&p| p == first)
        {
            Some(first)
        } else {
            None
        };

        let mut menu = NativeMenu::new().menu_with_check(
            "None (Publisher defaults)",
            shared_preset == Some(None),
            Box::new(BulkAssignPresetAction { preset_id: None }),
        );
        if !self.settings.typography_presets.is_empty() {
            menu = menu.separator();
            for preset in &self.settings.typography_presets {
                let checked = shared_preset == Some(Some(preset.id.as_str()));
                menu = menu.menu_with_check(
                    preset.name.clone(),
                    checked,
                    Box::new(BulkAssignPresetAction {
                        preset_id: Some(preset.id.clone()),
                    }),
                );
            }
        }
        menu.show(position, window, cx);
    }

    fn preset_row(
        &self,
        preset: &SavedTypographyPreset,
        is_first: bool,
        is_last: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let id_open = preset.id.clone();
        let id_ctx = preset.id.clone();
        let id_dots = preset.id.clone();
        let summary = preset.summary();
        div()
            .id(SharedString::from(format!("preset-row-{}", preset.id)))
            .w_full()
            .px_4()
            .pb(px(12.))
            .border_x_1()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.background)
            .when(is_first, |row| row.pt(px(11.)).border_t_1().rounded_t_lg())
            .when(!is_first, |row| row.pt(px(12.)))
            .when(is_last, |row| row.rounded_b_lg())
            .cursor_pointer()
            .hover(move |s| s.bg(colors.secondary))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_preset_editor_window(Some(id_open.clone()), None, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.show_preset_context_menu(id_ctx.clone(), event.position, window, cx);
                }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(preset.name.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .truncate()
                            .child(summary),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("preset-menu-btn-{}", preset.id)))
                    .size_7()
                    .rounded(cx.theme().radius)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(colors.muted_foreground)
                    .hover(move |s| s.bg(colors.accent).text_color(colors.foreground))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.show_preset_context_menu(
                                id_dots.clone(),
                                event.position,
                                window,
                                cx,
                            );
                        }),
                    )
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(Icon::new(I::Ellipsis).size_4()),
            )
            .into_any_element()
    }

    fn top_bar_downloads_pill(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dl = &self.online_search.downloads;
        let active = self.online_search.active_download_count();
        let failed = dl.failed_count;
        if dl.tasks.is_empty() {
            return None;
        }
        let colors = cx.theme().colors;
        let on_downloads = self.online_search_view && self.online_search.show_downloads;
        let pct = (dl.aggregate_progress.clamp(0.0, 1.0) * 100.0).round() as u32;
        let label = if active > 0 {
            if pct > 0 {
                format!("Downloading ({active}) · {pct}%")
            } else {
                format!("Downloading ({active})")
            }
        } else if failed > 0 {
            format!("{failed} download failed")
        } else {
            format!("Downloads ({})", dl.completed_count)
        };
        let dot_color = if active > 0 {
            colors.primary
        } else if failed > 0 {
            colors.warning
        } else {
            colors.success
        };
        let fill_frac = dl.aggregate_progress.clamp(0.0, 1.0);
        Some(
            div()
                .id("top-bar-downloads-pill")
                .relative()
                .overflow_hidden()
                .h_8()
                .px_2p5()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(if on_downloads {
                    colors.ring
                } else {
                    colors.border
                })
                .bg(if on_downloads {
                    colors.accent
                } else {
                    colors.secondary
                })
                .cursor_pointer()
                .hover(move |s| s.bg(colors.secondary_hover))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open_online_downloads(cx);
                }))
                .flex()
                .items_center()
                .gap_1p5()
                .flex_shrink_0()
                .child(div().size_2().rounded_full().bg(dot_color))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.foreground)
                        .child(label),
                )
                .when(active > 0, |pill| {
                    pill.child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .h(px(2.5))
                            .bg(colors.border.opacity(0.6))
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(fill_frac.max(0.04)))
                                    .bg(colors.primary),
                            ),
                    )
                })
                .into_any_element(),
        )
    }

    fn top_bar_update_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let UpdateState::ReadyToRestart { version } = &self.update_state else {
            return None;
        };
        Some(
            Button::new("top-bar-update-restart")
                .primary()
                .icon(I::RotateCw)
                .label("Restart to update")
                .tooltip(format!("Restart into Kindle Thing v{version}"))
                .on_click(cx.listener(|this, _, _, cx| this.restart_to_update(cx)))
                .into_any_element(),
        )
    }

    fn updates_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let status_text: String = match &self.update_state {
            UpdateState::Idle => "Downloads updates automatically in the background".into(),
            UpdateState::Checking => "Checking GitHub Releases…".into(),
            UpdateState::UpToDate => "You're on the latest version".into(),
            UpdateState::Downloading {
                version,
                done,
                total,
            } => match total {
                Some(total) if *total > 0 => format!(
                    "Downloading v{version} · {} of {}",
                    human_bytes(*done),
                    human_bytes(*total)
                ),
                _ => format!("Downloading v{version} · {}", human_bytes(*done)),
            },
            UpdateState::Installing { version } => format!("Installing Kindle Thing v{version}…"),
            UpdateState::ReadyToRestart { version } => {
                format!("Kindle Thing v{version} is ready. Restart to update.")
            }
            UpdateState::ManagedExternally { label, command } => match command {
                Some(cmd) => format!("Updates are managed externally ({label}) — run `{cmd}`"),
                None => format!("Updates are managed externally ({label})"),
            },
            UpdateState::Error(message) => message.clone(),
        };

        let progress_frac = match &self.update_state {
            UpdateState::Downloading {
                done,
                total: Some(total),
                ..
            } if *total > 0 => Some((*done as f32 / *total as f32).clamp(0.0, 1.0)),
            _ => None,
        };

        let action: Option<AnyElement> = match &self.update_state {
            UpdateState::Idle | UpdateState::UpToDate | UpdateState::Error(_) => Some(
                Button::new("settings-check-updates")
                    .outline()
                    .label("Check for updates")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.start_update(false, window, cx)),
                    )
                    .into_any_element(),
            ),
            UpdateState::Checking => Some(
                Button::new("settings-check-updates")
                    .outline()
                    .label("Checking…")
                    .disabled(true)
                    .into_any_element(),
            ),
            UpdateState::Downloading { .. } => Some(
                Button::new("settings-downloading-update")
                    .outline()
                    .label("Downloading…")
                    .disabled(true)
                    .into_any_element(),
            ),
            UpdateState::Installing { .. } => Some(
                Button::new("settings-installing-update")
                    .outline()
                    .label("Installing…")
                    .disabled(true)
                    .into_any_element(),
            ),
            UpdateState::ReadyToRestart { .. } => Some(
                Button::new("settings-restart-update")
                    .primary()
                    .icon(I::RotateCw)
                    .label("Restart")
                    .on_click(cx.listener(|this, _, _, cx| this.restart_to_update(cx)))
                    .into_any_element(),
            ),
            UpdateState::ManagedExternally { .. } => None,
        };

        div()
            .w_full()
            .rounded_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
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
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("Updates"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(colors.muted_foreground)
                                            .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
                                    ),
                            )
                            .child(muted(status_text, cx)),
                    )
                    .when_some(action, |view, button| view.child(button)),
            )
            .when_some(progress_frac, |view, frac| {
                view.child(ProgressMeter::new(frac, px(4.)))
            })
            .into_any_element()
    }

    fn view_tab(
        &self,
        id: &'static str,
        label: &'static str,
        count: usize,
        active: bool,
        target_completed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        div()
            .id(id)
            .h(px(26.))
            .px_3()
            .rounded(px(5.))
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .when(active, |el| {
                el.bg(colors.background).text_color(colors.foreground)
            })
            .when(!active, |el| {
                el.text_color(colors.muted_foreground)
                    .hover(move |style| style.text_color(colors.foreground))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.completed_view != target_completed
                    || this.device_view
                    || this.calibre_view
                    || this.reader_notes_view
                    || this.online_search_view
                {
                    this.completed_view = target_completed;
                    this.device_view = false;
                    this.calibre_view = false;
                    this.reader_notes_view = false;
                    this.online_search_view = false;
                    this.selection_anchor = None;
                    this.focused_row_index = None;
                    cx.notify();
                }
            }))
            .child(label)
            .child(
                div()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child(count.to_string()),
            )
            .into_any_element()
    }

    fn device_manager_view(&mut self, cx: &mut Context<Self>) -> AnyElement {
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

    fn device_before_block(&self, block_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let busy = self.active.is_some() || self.device_loading || !self.engine_ready();
        let can_talk = self.is_device_online();

        match block_ix {
            0 => {
                let used_frac = match (self.device_free_bytes, self.device_total_bytes) {
                    (Some(free), Some(total)) if total > 0 => {
                        Some(((total.saturating_sub(free)) as f32 / total as f32).clamp(0.0, 1.0))
                    }
                    _ => None,
                };
                let storage_sub = match (self.device_free_bytes, self.device_total_bytes) {
                    (Some(free), Some(total)) if total > 0 => format!(
                        "{} free of {} ({} used)",
                        human_bytes(free),
                        human_bytes(total),
                        human_bytes(total.saturating_sub(free))
                    ),
                    _ if can_talk && self.device_loading => {
                        "Reading storage and books from your Kindle…".into()
                    }
                    _ if can_talk => "Connected to Kindle.".into(),
                    _ => "Plug in your Kindle with a USB data cable to manage books, fonts, and highlights."
                        .into(),
                };
                div()
                    .w_full()
                    .rounded_lg()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.background)
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2p5()
                            .child(icon(I::Tablet))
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
                                            .flex_wrap()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(self.device_name.clone()),
                                            )
                                            .when_some(
                                                self.detected_kindle_model
                                                    .filter(|m| *m != KindleModel::Auto),
                                                |row, model| {
                                                    row.child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .px_2()
                                                            .py_0p5()
                                                            .rounded_sm()
                                                            .border_1()
                                                            .border_color(colors.border)
                                                            .bg(colors.secondary)
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(colors.muted_foreground)
                                                            .child(model.label()),
                                                    )
                                                },
                                            )
                                            .when_some(
                                                self.active_profile_name.clone(),
                                                |row, prof| {
                                                    row.child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .px_2()
                                                            .py_0p5()
                                                            .rounded_sm()
                                                            .bg(colors.success.opacity(0.14))
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(colors.success)
                                                            .child(format!("Profile: {prof}")),
                                                    )
                                                },
                                            ),
                                    )
                                    .child(muted(storage_sub, cx)),
                            )
                            .when(can_talk && self.device_serial.is_some(), |row| {
                                row.child(
                                    Button::new("device-save-profile")
                                        .outline()
                                        .small()
                                        .label(if self.active_profile_name.is_some() {
                                            "Update profile"
                                        } else {
                                            "Save profile"
                                        })
                                        .disabled(busy)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.save_current_kindle_profile(cx);
                                        })),
                                )
                            }),
                    )
                    .when_some(used_frac, |card, frac| {
                        card.child(ProgressMeter::new(frac, px(6.)))
                    })
                    .into_any_element()
            }
            1 => {
                let reprocessable_count = self
                    .device_books
                    .iter()
                    .filter(|e| is_device_book_reprocessable(e))
                    .count();
                let finished_count = self.device_books.iter().filter(|e| e.is_finished).count();
                let kfx_editable_count = self
                    .device_books
                    .iter()
                    .filter(|e| e.format.eq_ignore_ascii_case("KFX") && !e.is_drm_protected)
                    .count();
                let pdoc_count = self
                    .device_books
                    .iter()
                    .filter(|e| crate::engine::pdoc_upgrade::is_pdoc_kfx_entry(e))
                    .count();
                let scanning_pdoc = self.pdoc_upgrade_scanning;
                let pdoc_desc = if pdoc_count > 0 {
                    format!(
                        "Match {pdoc_count} DRM-free PDOC KFX {} to verified Kindle B… ASINs, flip to EBOK in-place, and refresh lockscreen covers",
                        if pdoc_count == 1 { "book" } else { "books" }
                    )
                } else {
                    "Match DRM-free PDOC KFX books on your Kindle to verified Kindle B… ASINs and flip them to EBOK in-place"
                        .to_owned()
                };
                let reprocess_desc = if reprocessable_count > 0 {
                    format!(
                        "Pull all {reprocessable_count} DRM-free {} into Kindle Thing to reconvert with your current settings",
                        if reprocessable_count == 1 {
                            "book or comic"
                        } else {
                            "books & comics"
                        }
                    )
                } else {
                    "Pull DRM-free books & comics from your Kindle into Kindle Thing to reconvert with your current settings"
                        .to_owned()
                };
                let finished_bytes: u64 = self
                    .device_books
                    .iter()
                    .filter(|e| e.is_finished)
                    .map(|e| e.size)
                    .sum();
                let cleanup_desc = if finished_count > 0 {
                    format!(
                        "Back up .sdr reading progress & highlights first, then remove {finished_count} finished {} (frees {})",
                        if finished_count == 1 { "book" } else { "books" },
                        human_bytes(finished_bytes)
                    )
                } else {
                    "Back up .sdr notes & remove books marked finished on your Kindle to free up storage"
                        .to_owned()
                };
                SectionCard::new(
                    "Tools",
                    div()
                        .rounded_lg()
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.background)
                        .flex()
                        .flex_col()
                        .child(SettingRow::new(
                            "Auto-group series",
                            "Scan DRM-free KFX books on your Kindle, detect ungrouped series, and patch series metadata in-place",
                            Button::new("auto-group-kindle-series")
                                .outline()
                                .small()
                                .icon(I::Layers)
                                .label("Auto-group…")
                                .disabled(busy || !can_talk || kfx_editable_count < 2)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_auto_group_modal(cx);
                                })),
                        ))
                        .child(SettingRow::new(
                            "Upgrade PDOC → EBOK",
                            pdoc_desc,
                            Button::new("upgrade-pdoc-to-ebok")
                                .outline()
                                .small()
                                .icon(I::Sparkles)
                                .label(if scanning_pdoc {
                                    "Matching…".to_owned()
                                } else if pdoc_count > 0 {
                                    format!("Upgrade ({pdoc_count})…")
                                } else {
                                    "Upgrade…".to_owned()
                                })
                                .disabled(busy || scanning_pdoc || !can_talk || pdoc_count == 0)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.start_pdoc_to_ebok_upgrade(None, cx);
                                })),
                        ))
                        .child(SettingRow::new(
                            "Clean up finished books",
                            cleanup_desc,
                            Button::new("cleanup-finished-kindle-books")
                                .outline()
                                .small()
                                .icon(I::Trash)
                                .label(if finished_count > 0 {
                                    format!("Clean up finished ({finished_count})")
                                } else {
                                    "Clean up finished".to_owned()
                                })
                                .disabled(busy || !can_talk || finished_count == 0)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.clean_up_finished_device_books(cx);
                                })),
                        ))
                        .child(SettingRow::new(
                            "Reprocess books",
                            reprocess_desc,
                            Button::new("reprocess-all-kindle-books")
                                .outline()
                                .small()
                                .icon(I::RotateCw)
                                .label(if reprocessable_count > 0 {
                                    format!("Reprocess all ({reprocessable_count})")
                                } else {
                                    "Reprocess all".to_owned()
                                })
                                .disabled(busy || !can_talk || reprocessable_count == 0)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.reprocess_all_device_books(cx);
                                })),
                        ))
                        .child(SettingRow::new(
                            "Custom reading fonts",
                            "Install .ttf or .otf fonts into your Kindle's fonts/ folder",
                            Button::new("install-kindle-fonts")
                                .outline()
                                .small()
                                .icon(I::Type)
                                .label("Install fonts")
                                .disabled(busy || !can_talk)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.pick_install_fonts(window, cx)
                                })),
                        ))
                        .child(SettingRow::new(
                            "Highlights & Vocabulary Viewer",
                            "Browse, search, and export My Clippings.txt highlights & Kindle Vocabulary Builder words (Anki, Readwise, Obsidian)",
                            Button::new("open-reader-notes-viewer")
                                .outline()
                                .small()
                                .icon(I::BookMarked)
                                .label("Open viewer")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_reader_notes_view(cx);
                                })),
                        ))
                        .child(
                            SettingRow::new(
                                "Quick export highlights",
                                "Extract and deduplicate your Kindle highlights into Markdown and JSON",
                                Button::new("extract-kindle-clippings")
                                    .outline()
                                    .small()
                                    .icon(I::Highlighter)
                                    .label("Export highlights")
                                    .disabled(busy || !can_talk)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_extract_clippings(window, cx)
                                    })),
                            )
                            .last(),
                        ),
                )
                .into_any_element()
            }
            2 => {
                let backups_section: AnyElement = if self.sdr_backups.is_empty() {
                    div()
                        .px_4()
                        .py_3()
                        .child(MutedText::new("No backups saved yet."))
                        .into_any_element()
                } else {
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .children(self.sdr_backups.iter().take(6).enumerate().map(
                            |(idx, backup)| {
                                let backup_path = backup.path.clone();
                                let stats = format!(
                                    "{} {} · {} {} · {}",
                                    backup.book_count,
                                    if backup.book_count == 1 {
                                        "book"
                                    } else {
                                        "books"
                                    },
                                    backup.file_count,
                                    if backup.file_count == 1 {
                                        "file"
                                    } else {
                                        "files"
                                    },
                                    human_bytes(backup.total_bytes),
                                );
                                div()
                                    .id(SharedString::from(format!("sdr-backup-row-{idx}")))
                                    .px_4()
                                    .py_3()
                                    .when(idx > 0, |row| {
                                        row.border_t_1().border_color(colors.border)
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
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
                                                    .gap_2()
                                                    .min_w_0()
                                                    .child(
                                                        div()
                                                            .text_sm()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .truncate()
                                                            .child(backup.created_at.clone()),
                                                    )
                                                    .when(
                                                        !backup.device_name.trim().is_empty(),
                                                        |row| {
                                                            row.child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(
                                                                        colors.muted_foreground,
                                                                    )
                                                                    .truncate()
                                                                    .child(
                                                                        backup.device_name.clone(),
                                                                    ),
                                                            )
                                                        },
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(colors.muted_foreground)
                                                    .truncate()
                                                    .child(stats),
                                            ),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "restore-sdr-{idx}"
                                        )))
                                        .outline()
                                        .small()
                                        .icon(I::RotateCcw)
                                        .label("Restore")
                                        .disabled(busy || !can_talk || self.sdr_busy)
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.restore_device_sdrs(backup_path.clone(), cx);
                                            }),
                                        ),
                                    )
                            },
                        ))
                        .into_any_element()
                };

                SectionCard::new(
                    ".sdr Reading-state backups",
                    div()
                        .rounded_lg()
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.background)
                        .flex()
                        .flex_col()
                        .child(SettingRow::new(
                            "Reading progress & bookmarks (.sdr)",
                            "Back up and restore reading positions, notes, and page turns across devices",
                            Button::new("backup-device-sdrs")
                                .outline()
                                .small()
                                .icon(I::HardDrive)
                                .label(if self.sdr_busy {
                                    "Working…"
                                } else {
                                    "Back up now"
                                })
                                .disabled(busy || !can_talk || self.sdr_busy)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.backup_device_sdrs(cx);
                                })),
                        ))
                        .child(backups_section),
                )
                .into_any_element()
            }
            _ => {
                let total_books = self.device_books.len();
                let matched_count = self.device_cache.indices.len();
                let query = self.device_search_input.read(cx).value();
                let filtering = !query.trim().is_empty();
                let section_title = if filtering {
                    format!("Books on Kindle ({matched_count} of {total_books})")
                } else if self.device_loading && total_books > 0 {
                    format!("Books on Kindle ({total_books}…)")
                } else {
                    format!("Books on Kindle ({total_books})")
                };
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .px_1()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .child(section_title),
                    )
                    .when(total_books == 0, |col| {
                        col.child(
                            div()
                                .w_full()
                                .rounded_lg()
                                .border_1()
                                .border_color(colors.border)
                                .bg(colors.background)
                                .p_4()
                                .child(muted(
                                    if self.device_loading {
                                        "Reading books from Kindle…"
                                    } else if can_talk {
                                        "No books found on your Kindle yet."
                                    } else {
                                        "Connect your Kindle to browse, edit metadata, reprocess, or remove books."
                                    },
                                    cx,
                                )),
                        )
                    })
                    .into_any_element()
            }
        }
    }

    fn device_book_row(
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
        let is_selected = self.selected_device_paths.contains(&key);
        let is_focused = self.focused_row_index == Some(row_ix);
        let key_check = key.clone();
        let key_click = key.clone();
        let key_ctx_edit = key.clone();
        let key_ctx_cover = key.clone();
        let key_ctx_pdoc = key.clone();
        let key_ctx_reproc = key.clone();
        let key_ctx_del = key.clone();
        let key_edit = key.clone();
        let key_cover = key.clone();
        let key_pdoc = key.clone();
        let key_reproc = key.clone();
        let key_del = key;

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
            .id(SharedString::from(format!("dev-book-row-{entry_ix}")))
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
                this.toggle_device_selection(row_ix, key_click.clone(), ev.modifiers(), cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    NativeMenu::new()
                        .menu_with_icon_disabled(
                            "Edit metadata on Kindle…",
                            Icon::new(I::Pencil),
                            busy || !can_edit_in_place,
                            Box::new(EditDeviceBookMetadataAction {
                                target: key_ctx_edit.clone(),
                            }),
                        )
                        .menu_with_icon_disabled(
                            "Swap cover on Kindle…",
                            Icon::new(I::Image),
                            busy || !can_edit_in_place,
                            Box::new(SwapDeviceBookCoverAction {
                                target: key_ctx_cover.clone(),
                            }),
                        )
                        .menu_with_icon_disabled(
                            "Upgrade PDOC → EBOK…",
                            Icon::new(I::Sparkles),
                            busy || scanning_pdoc || !is_pdoc_kfx,
                            Box::new(UpgradePdocToEbokAction {
                                target: key_ctx_pdoc.clone(),
                            }),
                        )
                        .menu_with_icon_disabled(
                            "Reprocess in Kindle Thing",
                            Icon::new(I::RotateCw),
                            busy || !can_reprocess,
                            Box::new(ReprocessDeviceBookAction {
                                target: key_ctx_reproc.clone(),
                            }),
                        )
                        .separator()
                        .menu_with_icon_disabled(
                            "Delete from Kindle",
                            Icon::new(I::Trash),
                            busy,
                            Box::new(DeleteDeviceBookAction {
                                filename: key_ctx_del.clone(),
                            }),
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
                            .id(SharedString::from(format!("dev-book-check-{entry_ix}")))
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
                                    this.toggle_device_selection(
                                        row_ix,
                                        key_check.clone(),
                                        ev.modifiers,
                                        cx,
                                    );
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
                    .id(SharedString::from(format!("del-dev-book-wrap-{entry_ix}")))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .when(can_edit_in_place, |bar| {
                        bar.child(
                            Button::new(SharedString::from(format!("edit-dev-book-{entry_ix}")))
                                .outline()
                                .small()
                                .icon(I::Pencil)
                                .tooltip("Edit metadata, series & tags directly on Kindle")
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.open_device_metadata_modal_for(
                                        vec![key_edit.clone()],
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("cover-dev-book-{entry_ix}")))
                                .outline()
                                .small()
                                .icon(I::Image)
                                .tooltip("Swap cover & lockscreen thumbnail directly on Kindle")
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.pick_swap_device_cover(key_cover.clone(), window, cx);
                                })),
                        )
                    })
                    .when(is_pdoc_kfx, |bar| {
                        bar.child(
                            Button::new(SharedString::from(format!("pdoc-dev-book-{entry_ix}")))
                                .outline()
                                .small()
                                .icon(I::Sparkles)
                                .tooltip(
                                    "Upgrade PDOC → EBOK (match Kindle ASIN & cover thumbnail)",
                                )
                                .disabled(busy || scanning_pdoc)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.start_pdoc_to_ebok_upgrade(
                                        Some(vec![key_pdoc.clone()]),
                                        cx,
                                    );
                                })),
                        )
                    })
                    .when(can_reprocess, |bar| {
                        bar.child(
                            Button::new(SharedString::from(format!("reproc-dev-book-{entry_ix}")))
                                .outline()
                                .small()
                                .icon(I::RotateCw)
                                .tooltip("Pull into Kindle Thing queue to reprocess & enhance")
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.reprocess_device_books(vec![key_reproc.clone()], cx);
                                })),
                        )
                    })
                    .child(
                        Button::new(SharedString::from(format!("del-dev-book-{entry_ix}")))
                            .outline()
                            .small()
                            .icon(I::Trash)
                            .tooltip("Delete from Kindle")
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.delete_device_book(key_del.clone(), cx);
                            })),
                    ),
            )
            .into_any_element()
    }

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

    fn calibre_browser_view(&mut self, cx: &mut Context<Self>) -> AnyElement {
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
                        let cover_path = this.calibre_books.get(entry_ix)?.cover_path.clone();
                        let cover_img = this.cover_thumb_for(cover_path.as_deref(), cx);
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
                            .and_then(|b| b.cover_path.clone())
                    {
                        this.prefetch_cover_thumb(Some(cover_path.as_path()), cx);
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

    fn calibre_book_row(
        &self,
        entry: &CalibreBookEntry,
        entry_ix: usize,
        row_ix: usize,
        total_matched: usize,
        cover_img: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let is_first = row_ix == 0;
        let is_last = row_ix + 1 == total_matched;
        let already = self.is_calibre_entry_in_queue(entry);
        let kindle_match = self.match_calibre_entry_on_kindle(entry).cloned();
        let is_selected = self.selected_calibre_dirs.contains(&entry.book_dir);
        let is_focused = self.focused_row_index == Some(row_ix);
        let book_dir_check = entry.book_dir.clone();
        let book_dir_click = entry.book_dir.clone();
        let series_badge = entry.series.as_deref().and_then(|series| {
            crate::engine::metadata::format_series_badge(
                series,
                entry.series_index.as_deref().unwrap_or(""),
            )
        });
        let author_text = entry.author_display();
        let mut sub_parts: Vec<String> = Vec::new();
        if !author_text.is_empty() {
            sub_parts.push(author_text);
        }
        sub_parts.push(entry.primary_format.to_ascii_uppercase());
        if let Some(stars) = entry.rating
            && stars > 0
        {
            sub_parts.push("★".repeat(stars.min(5) as usize));
        }
        let book_dir_ctx = entry.book_dir.to_string_lossy().into_owned();
        div()
            .id(SharedString::from(format!("calibre-row-{entry_ix}")))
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
            .when(is_first, |row| row.pt(px(11.)).border_t_1().rounded_t_lg())
            .when(!is_first, |row| row.pt(px(12.)))
            .when(is_last, |row| row.rounded_b_lg())
            .cursor_pointer()
            .hover(move |s| {
                s.bg(if is_selected {
                    colors.accent.opacity(0.75)
                } else {
                    colors.secondary
                })
            })
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                this.toggle_calibre_selection(row_ix, book_dir_click.clone(), ev.modifiers(), cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    NativeMenu::new()
                        .menu_with_icon_disabled(
                            if already {
                                "Already in queue"
                            } else {
                                "Add to queue"
                            },
                            Icon::new(I::Plus),
                            already,
                            Box::new(AddCalibreBookAction {
                                book_dir: book_dir_ctx.clone(),
                            }),
                        )
                        .menu_with_icon(
                            "Show folder",
                            Icon::new(I::FolderOpen),
                            Box::new(RevealCalibreBookAction {
                                book_dir: book_dir_ctx.clone(),
                            }),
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
                            .id(SharedString::from(format!("calibre-check-{entry_ix}")))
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
                                    this.toggle_calibre_selection(
                                        row_ix,
                                        book_dir_check.clone(),
                                        ev.modifiers,
                                        cx,
                                    );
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
                    .child(BookCoverThumb::new(cover_img, px(36.), px(48.)))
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
                                            .child(entry.title.clone()),
                                    )
                                    .when_some(series_badge, |row, badge| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .max_w(px(220.))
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
                                                .child(div().min_w_0().truncate().child(badge)),
                                        )
                                    })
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
                                        } else if km.is_kfx {
                                            (
                                                "On Kindle (KFX)".to_owned(),
                                                colors.success,
                                                colors.success.opacity(0.14),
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
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(colors.muted_foreground)
                                    .truncate()
                                    .child(sub_parts.join(" · ")),
                            ),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("calibre-add-wrap-{entry_ix}")))
                    .flex_shrink_0()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new(SharedString::from(format!("calibre-add-{entry_ix}")))
                            .outline()
                            .small()
                            .label(if already { "In queue" } else { "Add" })
                            .disabled(already)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                if let Some(entry) = this.calibre_books.get(entry_ix).cloned() {
                                    this.import_calibre_entries(vec![entry], true, window, cx);
                                }
                            })),
                    ),
            )
            .into_any_element()
    }

    #[cfg(feature = "fake-ui")]
    fn fake_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        div()
            .px_6()
            .py_2()
            .flex_shrink_0()
            .border_b_1()
            .border_color(colors.border)
            .bg(colors.secondary)
            .child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_W))
                    .mx_auto()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .child("Fake UI mode"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("fake-toggle-usb")
                                    .outline()
                                    .small()
                                    .label(if self.device_detected {
                                        "Unplug Kindle"
                                    } else {
                                        "Plug in Kindle"
                                    })
                                    .disabled(!self.engine_ready())
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.fake_toggle_usb(cx)),
                                    ),
                            )
                            .child(
                                Button::new("fake-add-sample")
                                    .outline()
                                    .small()
                                    .label("+ Sample")
                                    .disabled(!self.engine_ready())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.fake_add_sample(window, cx)
                                    })),
                            )
                            .child(
                                Button::new("fake-update")
                                    .outline()
                                    .small()
                                    .label("Simulate update")
                                    .disabled(
                                        self.update_state.is_busy()
                                            || matches!(
                                                self.update_state,
                                                UpdateState::ReadyToRestart { .. }
                                            ),
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.start_update(false, window, cx)
                                    })),
                            )
                            .child({
                                let btn = Button::new("fake-toggle-fps")
                                    .small()
                                    .label(if self.show_fps { "FPS · on" } else { "FPS" })
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_fps(cx)));
                                if self.show_fps {
                                    btn.primary()
                                } else {
                                    btn.outline()
                                }
                            })
                            .child(
                                Button::new("fake-reset")
                                    .outline()
                                    .small()
                                    .label("Reset")
                                    .disabled(self.active.is_some())
                                    .on_click(cx.listener(|this, _, _, cx| this.fake_reset(cx))),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let eligible = self.eligible_for_batch;
        let active = self.active.is_some();
        let needs_conversion = self.needs_conversion;

        div()
            .h(px(60.))
            .flex_shrink_0()
            .px_6()
            .border_t_1()
            .border_color(colors.border)
            .flex()
            .items_center()
            .child(
                div()
                    .w_full()
                    .max_w(px(CONTENT_MAX_W))
                    .mx_auto()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(div().flex_1().min_w_0().when_some(
                        self.batch_progress(),
                        |view, (done, total, overall)| {
                            let pct = (overall * 100.0).round() as u32;
                            view.child(
                                div()
                                    .w_full()
                                    .max_w(px(360.))
                                    .flex()
                                    .flex_col()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(colors.muted_foreground)
                                                    .child(format!("{done} of {total} completed")),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(colors.foreground)
                                                    .child(format!("{pct}%")),
                                            ),
                                    )
                                    .child(ProgressMeter::new(overall, px(5.))),
                            )
                        },
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_shrink_0()
                            .when(!active, |view| {
                                view.child(
                                    Button::new("convert-only")
                                        .outline()
                                        .label("Convert only")
                                        .disabled(!needs_conversion || !self.engine_ready())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.start_batch(false, cx)
                                        })),
                                )
                                .child(
                                    Button::new("convert-copy")
                                        .primary()
                                        .icon(I::ArrowRight)
                                        .label("Convert & copy")
                                        .disabled(!eligible || !self.engine_ready())
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.start_batch(true, cx)
                                            }),
                                        ),
                                )
                            })
                            .when(active, |view| {
                                let cancelling = self.cancelling_id.is_some();
                                view.child(
                                    Button::new("stop-batch")
                                        .outline()
                                        .label(if self.running {
                                            "Stop after this book"
                                        } else {
                                            "Finishing this book…"
                                        })
                                        .disabled(!self.running || cancelling)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.running = false;
                                            this.pending.clear();
                                            this.batch_total = this.batch_completed + 1;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("cancel-now")
                                        .outline()
                                        .icon(I::X)
                                        .label(if cancelling {
                                            "Cancelling…"
                                        } else {
                                            "Cancel now"
                                        })
                                        .disabled(cancelling)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.cancel_active_job(cx);
                                        })),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    fn batch_progress(&self) -> Option<(usize, usize, f32)> {
        let active_id = self.active.as_ref()?;
        let total = self
            .batch_total
            .max(self.batch_completed + self.pending.len() + 1);
        if total <= 1 {
            return None;
        }
        let active_frac = self
            .books
            .iter()
            .find(|b| &b.id == active_id)
            .map(|b| b.progress.clamp(0.0, 1.0))
            .unwrap_or(0.0);
        let overall =
            ((self.batch_completed as f32 + active_frac) / (total as f32)).clamp(0.0, 1.0);
        Some((self.batch_completed, total, overall))
    }

    fn queue(&mut self, cx: &mut Context<Self>) -> AnyElement {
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
        let selected_ids = self.selected_active_book_ids();
        let selected_count = selected_ids.len();

        let bulk_snapshot = if selected_count > 0 {
            if !self.completed_view {
                let selected_set: HashSet<&str> = selected_ids.iter().map(String::as_str).collect();
                let mut eligible_copy = false;
                let mut needs_convert = false;
                let mut editable_count = 0usize;
                let mut editable_books = 0usize;
                let mut selected_comics = 0usize;
                let mut selected_docs = 0usize;
                let mut failed_count = 0usize;
                let mut removable_count = 0usize;
                for book in &self.books {
                    if book.status == Status::Complete || !selected_set.contains(book.id.as_str()) {
                        continue;
                    }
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
                Some(SelectionBarSnapshot::Queue {
                    count: selected_count,
                    ids: selected_ids,
                    eligible_copy,
                    needs_convert,
                    editable_count,
                    editable_books,
                    can_merge,
                    failed_count,
                    removable_count,
                })
            } else {
                Some(SelectionBarSnapshot::Completed {
                    count: selected_count,
                })
            }
        } else {
            None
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
                        let cover_path = this.books.get(book_ix)?.cover.clone();
                        let cover_img = this.cover_thumb_for(cover_path.as_deref(), cx);
                        let book = this.books.get(book_ix)?;
                        Some(this.book_row(book, row_ix, total_matched, cover_img, cx))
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
                            this.books.get(book_ix).and_then(|b| b.cover.clone())
                    {
                        this.prefetch_cover_thumb(Some(cover_path.as_path()), cx);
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

    fn show_sources_menu(
        &self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        let active_dl = self.online_search.active_download_count();
        let dl_label = if active_dl > 0 {
            format!("Online download queue ({active_dl} active)")
        } else {
            "Online download queue".to_owned()
        };
        NativeMenu::new()
            .menu_with_icon(
                "Search books & comics…",
                Icon::new(I::Search),
                Box::new(OpenOnlineSearchAction { tab: 0 }),
            )
            .menu_with_icon(
                "Z-Library books…",
                Icon::new(I::BookOpen),
                Box::new(OpenOnlineSearchAction { tab: 1 }),
            )
            .menu_with_icon(
                dl_label,
                Icon::new(I::Download),
                Box::new(OpenOnlineSearchAction { tab: 3 }),
            )
            .separator()
            .menu_with_icon(
                "Calibre library…",
                Icon::new(I::FolderOpen),
                Box::new(OpenCalibreSourceAction),
            )
            .menu_with_icon(
                if self.url_bar_open {
                    "Hide web article URL bar"
                } else {
                    "Web article URL…"
                },
                Icon::new(I::Globe),
                Box::new(ToggleWebUrlSourceAction),
            )
            .menu_with_icon(
                "Paste from clipboard",
                Icon::new(I::Copy),
                Box::new(PasteClipboardSourceAction),
            )
            .separator()
            .menu_with_icon(
                "Z-Library settings…",
                Icon::new(I::Settings),
                Box::new(OpenZlibSettingsAction),
            )
            .show(position, window, cx);
    }

    fn drop_zone(&self, large: bool, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        if large {
            return div()
                .id("drop-zone")
                .w_full()
                .max_w(px(520.))
                .py(px(48.))
                .px_8()
                .rounded_xl()
                .border_1()
                .border_dashed()
                .border_color(colors.border)
                .bg(colors.secondary)
                .flex()
                .flex_col()
                .items_center()
                .gap_3()
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style.bg(colors.accent).border_color(colors.success)
                })
                .child(
                    div()
                        .size_11()
                        .rounded_lg()
                        .bg(colors.muted)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Icon::new(I::Upload).size_5()),
                )
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Drop books, comics, or folders"),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_center()
                        .gap_1p5()
                        .child(
                            div()
                                .text_sm()
                                .text_color(colors.muted_foreground)
                                .child("EPUB, PDF, CBZ/CBR, MOBI, DOCX"),
                        )
                        .child(
                            div()
                                .id("dropzone-more-formats")
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(colors.background)
                                .border_1()
                                .border_color(colors.border)
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .hover(move |s| s.text_color(colors.foreground))
                                .tooltip(|window, cx| {
                                    tooltip::Tooltip::element(|_, cx| {
                                        let colors = cx.theme().colors;
                                        let row = |label: &'static str, formats: &'static str| {
                                            div()
                                                .flex()
                                                .items_baseline()
                                                .gap_1p5()
                                                .text_xs()
                                                .child(
                                                    div()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(colors.foreground)
                                                        .child(label),
                                                )
                                                .child(
                                                    div()
                                                        .text_color(colors.muted_foreground)
                                                        .child(formats),
                                                )
                                        };
                                        div()
                                            .py_1()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(row("Books:", "EPUB, MOBI, AZW3, KFX, FB2"))
                                            .child(row(
                                                "Comics:",
                                                "CBZ, CBR, CB7, CBT, image folders",
                                            ))
                                            .child(row(
                                                "Docs:",
                                                "PDF, DOCX, ODT, MD, HTML, RTF, TXT, TEX, ORG, ADOC",
                                            ))
                                    })
                                    .build(window, cx)
                                })
                                .child("+13 more"),
                        ),
                )
                .child(
                    div()
                        .mt_2()
                        .flex()
                        .flex_wrap()
                        .justify_center()
                        .gap_2()
                        .child(
                            Button::new("add-files-or-folders-empty")
                                .outline()
                                .icon(I::FolderPlus)
                                .label("Add files or folders")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.pick_files_or_folders(window, cx)
                                })),
                        )
                        .child(
                            Button::new("open-online-search-empty")
                                .primary()
                                .icon(I::Search)
                                .label("Search")
                                .tooltip("Search Z-Library books & comics online")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_online_search(Some(OnlineSearchTab::All), window, cx)
                                })),
                        )
                        .child(
                            Button::new("sources-dropdown-empty")
                                .outline()
                                .icon(I::ChevronDown)
                                .label("Sources")
                                .tooltip("Z-Library, Calibre, Web URL, Clipboard…")
                                .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                                    this.show_sources_menu(ev.position(), window, cx)
                                })),
                        ),
                )
                .when(self.url_bar_open, |zone| {
                    zone.child(self.web_url_bar(cx))
                })
                .into_any_element();
        }

        let mergeable_comics = self.mergeable_comics;
        let mergeable_docs = self.mergeable_docs;

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .mb_1()
            .child(
                div()
                    .id("drop-zone")
                    .w_full()
                    .px_4()
                    .py_3()
                    .rounded_lg()
                    .border_1()
                    .border_dashed()
                    .border_color(colors.border)
                    .bg(colors.secondary)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .drag_over::<ExternalPaths>(move |style, _, _, _| {
                        style.bg(colors.accent).border_color(colors.success)
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2p5()
                            .min_w_0()
                            .child(icon(I::Upload).text_color(colors.muted_foreground))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(colors.muted_foreground)
                                    .truncate()
                                    .child("Drop books, comics, or folders"),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_shrink_0()
                            .gap_2()
                            .when(mergeable_comics >= 2, |bar| {
                                bar.child(
                                    Button::new("merge-comics")
                                        .outline()
                                        .small()
                                        .icon(I::Layers)
                                        .label(format!("Merge {mergeable_comics}"))
                                        .tooltip("Merge queued comic chapters into one multi-chapter CBZ volume")
                                        .disabled(self.active.is_some() || !self.engine_ready())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.merge_queued_books(true, cx)
                                        })),
                                )
                            })
                            .when(mergeable_comics < 2 && mergeable_docs >= 2, |bar| {
                                bar.child(
                                    Button::new("merge-docs")
                                        .outline()
                                        .small()
                                        .icon(I::Layers)
                                        .label(format!("Merge {mergeable_docs}"))
                                        .tooltip("Merge queued documents into one multi-chapter EPUB anthology")
                                        .disabled(self.active.is_some() || !self.engine_ready())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.merge_queued_books(false, cx)
                                        })),
                                )
                            })
                            .child(
                                Button::new("open-online-search")
                                    .primary()
                                    .small()
                                    .icon(I::Search)
                                    .label("Search")
                                    .tooltip("Search Z-Library books & comics online")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_online_search(
                                            Some(OnlineSearchTab::All),
                                            window,
                                            cx,
                                        )
                                    })),
                            )
                            .child(
                                Button::new("sources-dropdown")
                                    .outline()
                                    .small()
                                    .icon(I::ChevronDown)
                                    .label("Sources")
                                    .tooltip("Z-Library, Calibre, Web URL, Clipboard…")
                                    .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                                        this.show_sources_menu(ev.position(), window, cx)
                                    })),
                            )
                            .child(
                                Button::new("add-files-or-folders")
                                    .outline()
                                    .small()
                                    .icon(I::FolderPlus)
                                    .label("Add files or folders")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_files_or_folders(window, cx)
                                    })),
                            ),
                    ),
            )
            .when(self.url_bar_open, |wrap| wrap.child(self.web_url_bar(cx)))
            .into_any_element()
    }

    fn web_url_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors;
        div()
            .w_full()
            .p_2p5()
            .rounded_lg()
            .border_1()
            .border_color(colors.border)
            .bg(colors.background)
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().child(Input::new(&self.url_input)))
            .child(
                Button::new("import-url-go")
                    .primary()
                    .label(if self.url_importing {
                        "Fetching…"
                    } else {
                        "Import article"
                    })
                    .disabled(self.url_importing || !self.engine_ready())
                    .on_click(
                        cx.listener(|this, _, window, cx| this.submit_web_article_url(window, cx)),
                    ),
            )
            .into_any_element()
    }

    fn book_row(
        &self,
        book: &Book,
        row_ix: usize,
        total_matched: usize,
        cover_img: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors;
        let is_first = row_ix == 0;
        let is_last = row_ix + 1 == total_matched;
        let completed = self.completed_view;
        let is_selected = if completed {
            self.selected_completed_ids.contains(&book.id)
        } else {
            self.selected_queue_ids.contains(&book.id)
        };
        let is_focused = self.focused_row_index == Some(row_ix);
        let kindle_match = if completed {
            None
        } else {
            self.match_book_on_kindle(book).cloned()
        };
        let is_replaces_on_kindle = !completed && book.device_origin_path.is_some();
        let is_duplicate = !completed && self.is_book_duplicate_in_queue(book);
        let can_toggle_upgrade =
            book.editable() && self.active.as_deref() != Some(book.id.as_str());
        let series_badge =
            crate::engine::metadata::format_series_badge(&book.series, &book.series_index);
        let override_count = book.overrides.count();
        let is_trimmed =
            book.kind == "comic" && (book.trim_leading_pages > 0 || book.trim_trailing_pages > 0);
        let is_pdf = book_is_pdf(book);
        let pdf_editable =
            is_pdf && book.editable() && self.active.as_deref() != Some(book.id.as_str());
        let effective_pdf_mode = is_pdf.then(|| book.effective_pdf_mode(&self.settings));
        let pdf_is_auto = book.overrides.pdf_mode.is_none() && book.overrides.pdf_reflow.is_none();
        let pdf_is_replica = book.overrides.pdf_mode == Some(PdfMode::PrintReplica)
            || (book.overrides.pdf_mode.is_none() && book.overrides.pdf_reflow == Some(false));
        let pdf_is_reflow = book.overrides.pdf_mode == Some(PdfMode::Reflow)
            || (book.overrides.pdf_mode.is_none() && book.overrides.pdf_reflow == Some(true));
        let pdf_is_comic = book.overrides.pdf_mode == Some(PdfMode::Comic);
        let id = book.id.clone();
        let id_check = id.clone();
        let id_click = id.clone();
        let id_ctx = id.clone();
        let id_pdf = id.clone();
        let color = match book.status {
            Status::Complete => colors.success,
            Status::Failed => colors.warning,
            _ => colors.muted_foreground,
        };
        let preset_name = book
            .typography_preset_id
            .as_deref()
            .and_then(|pid| self.settings.preset_by_id(pid))
            .map(|p| p.name.as_str());
        let subtitle_text = if book.kind == "comic" {
            let label = if book.direction == "rtl" {
                "Manga"
            } else {
                "Comic"
            };
            format!(
                "{label} · {} pages · {}",
                book.pages,
                human_bytes(book.source_bytes)
            )
        } else if book.kind.is_empty() {
            if book.status == Status::Inspecting {
                "Reading files…".into()
            } else {
                "Unrecognized item".into()
            }
        } else if let Some(preset) = preset_name {
            format!("Book · {} · {preset}", human_bytes(book.source_bytes))
        } else {
            format!("Book · {}", human_bytes(book.source_bytes))
        };

        // Keep exact uniform vertical chrome across first/middle/last rows
        // (1px top border + 11px top padding == 12px top padding) so virtualized
        // row heights stay pixel-exact with zero hairline gaps or overlaps.
        div()
            .id(SharedString::from(id.clone()))
            .relative()
            .overflow_hidden()
            .w_full()
            .px_3()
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
            .when(is_first, |row| row.pt(px(11.)).border_t_1().rounded_t_lg())
            .when(!is_first, |row| row.pt(px(12.)))
            .when(is_last, |row| row.rounded_b_lg())
            .cursor_pointer()
            .hover(move |style| {
                style.bg(if is_selected {
                    colors.accent.opacity(0.75)
                } else {
                    colors.secondary
                })
            })
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                let mods = ev.modifiers();
                if mods.shift || mods.platform || mods.control {
                    this.toggle_queue_selection(row_ix, id_click.clone(), mods, completed, cx);
                } else {
                    this.focused_row_index = Some(row_ix);
                    this.open_book_details_window(id_click.clone(), cx);
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.show_book_context_menu(&id_ctx, event.position, window, cx);
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .id(SharedString::from(format!("book-check-{id}")))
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
                                    this.toggle_queue_selection(
                                        row_ix,
                                        id_check.clone(),
                                        ev.modifiers,
                                        completed,
                                        cx,
                                    );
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
                    .child(
                        BookCoverThumb::new(cover_img, px(42.), px(58.))
                            .contain()
                            .borderless(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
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
                                            .child(book.title.clone()),
                                    )
                                    .when_some(series_badge, |row, badge| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .max_w(px(220.))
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
                                                .child(div().min_w_0().truncate().child(badge)),
                                        )
                                    })
                                    .when(is_replaces_on_kindle, |row| {
                                        let id_rep = id.clone();
                                        let cur_path = book.device_origin_path.clone();
                                        row.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "replace-kindle-pill-{id}"
                                                )))
                                                .flex_shrink_0()
                                                .h(px(18.))
                                                .px_1p5()
                                                .rounded_sm()
                                                .bg(colors.primary.opacity(0.16))
                                                .border_1()
                                                .border_color(colors.primary.opacity(0.35))
                                                .flex()
                                                .items_center()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(colors.primary)
                                                .when(can_toggle_upgrade, |el| {
                                                    el.cursor_pointer()
                                                        .on_mouse_down(
                                                            MouseButton::Left,
                                                            cx.listener(move |this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                this.toggle_book_upgrade_replace(
                                                                    &id_rep,
                                                                    cur_path.clone(),
                                                                    cx,
                                                                );
                                                            }),
                                                        )
                                                        .on_click(|_, _, cx| cx.stop_propagation())
                                                })
                                                .child("Replaces on Kindle"),
                                        )
                                    })
                                    .when(!is_replaces_on_kindle, |row| {
                                        row.when_some(kindle_match, |row, km| {
                                            if km.is_upgradeable_to_kfx() {
                                                let id_upg = id.clone();
                                                let target_path = km.documents_path.clone();
                                                row.child(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "upgrade-kindle-pill-{id}"
                                                        )))
                                                        .flex_shrink_0()
                                                        .h(px(18.))
                                                        .px_1p5()
                                                        .rounded_sm()
                                                        .bg(colors.primary.opacity(0.14))
                                                        .border_1()
                                                        .border_color(colors.primary.opacity(0.3))
                                                        .flex()
                                                        .items_center()
                                                        .text_xs()
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(colors.primary)
                                                        .when(can_toggle_upgrade, |el| {
                                                            el.cursor_pointer()
                                                                .hover(move |s| {
                                                                    s.bg(colors.primary.opacity(0.24))
                                                                })
                                                                .on_mouse_down(
                                                                    MouseButton::Left,
                                                                    cx.listener(move |this, _, _, cx| {
                                                                        cx.stop_propagation();
                                                                        this.toggle_book_upgrade_replace(
                                                                            &id_upg,
                                                                            Some(target_path.clone()),
                                                                            cx,
                                                                        );
                                                                    }),
                                                                )
                                                                .on_click(|_, _, cx| {
                                                                    cx.stop_propagation()
                                                                })
                                                        })
                                                        .child(format!(
                                                            "Upgrade {} → KFX",
                                                            km.format
                                                        )),
                                                )
                                            } else {
                                                let (label, fg, bg) = if km.is_drm_protected {
                                                    (
                                                        "On Kindle (DRM)".to_owned(),
                                                        colors.warning,
                                                        colors.warning.opacity(0.14),
                                                    )
                                                } else if km.is_kfx {
                                                    (
                                                        "On Kindle (KFX)".to_owned(),
                                                        colors.success,
                                                        colors.success.opacity(0.14),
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
                                            }
                                        })
                                    })
                                    .when(is_duplicate, |row| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .h(px(18.))
                                                .px_1p5()
                                                .rounded_sm()
                                                .bg(colors.warning.opacity(0.14))
                                                .flex()
                                                .items_center()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(colors.warning)
                                                .child("Duplicate"),
                                        )
                                    })
                                    .when_some(effective_pdf_mode, |row, mode| {
                                        let badge_label = match mode {
                                            PdfMode::PrintReplica => "Print Replica",
                                            PdfMode::Reflow => "Reflowable",
                                            PdfMode::Comic => "Comic PDF",
                                        };
                                        let id_pdf_menu = id_pdf.clone();
                                        let pill = div()
                                            .id(SharedString::from(format!("pdf-mode-pill-{id}")))
                                            .flex_shrink_0()
                                            .h(px(18.))
                                            .px_1p5()
                                            .rounded_sm()
                                            .border_1()
                                            .border_color(if !pdf_is_auto {
                                                colors.ring.opacity(0.55)
                                            } else {
                                                colors.border
                                            })
                                            .bg(colors.secondary)
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if !pdf_is_auto {
                                                colors.foreground
                                            } else {
                                                colors.muted_foreground
                                            })
                                            .when(pdf_editable, |el| {
                                                el.cursor_pointer()
                                                    .hover(move |s| {
                                                        s.bg(colors.secondary_hover)
                                                            .text_color(colors.foreground)
                                                    })
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(
                                                            move |this,
                                                                  ev: &MouseDownEvent,
                                                                  window,
                                                                  cx| {
                                                                cx.stop_propagation();
                                                                this.focus.focus(window, cx);
                                                                NativeMenu::new()
                                                                    .menu_with_check(
                                                                        "Auto (Global default)",
                                                                        pdf_is_auto,
                                                                        Box::new(
                                                                            SetBookPdfModeAction {
                                                                                book_id: id_pdf_menu
                                                                                    .clone(),
                                                                                mode: None,
                                                                            },
                                                                        ),
                                                                    )
                                                                    .separator()
                                                                    .menu_with_check(
                                                                        "Print Replica (fixed pages)",
                                                                        pdf_is_replica,
                                                                        Box::new(
                                                                            SetBookPdfModeAction {
                                                                                book_id: id_pdf_menu
                                                                                    .clone(),
                                                                                mode: Some(
                                                                                    PdfMode::PrintReplica,
                                                                                ),
                                                                            },
                                                                        ),
                                                                    )
                                                                    .menu_with_check(
                                                                        "Reflowable (extract text)",
                                                                        pdf_is_reflow,
                                                                        Box::new(
                                                                            SetBookPdfModeAction {
                                                                                book_id: id_pdf_menu
                                                                                    .clone(),
                                                                                mode: Some(
                                                                                    PdfMode::Reflow,
                                                                                ),
                                                                            },
                                                                        ),
                                                                    )
                                                                    .menu_with_check(
                                                                        "Comic (image panels)",
                                                                        pdf_is_comic,
                                                                        Box::new(
                                                                            SetBookPdfModeAction {
                                                                                book_id: id_pdf_menu
                                                                                    .clone(),
                                                                                mode: Some(
                                                                                    PdfMode::Comic,
                                                                                ),
                                                                            },
                                                                        ),
                                                                    )
                                                                    .show(ev.position, window, cx);
                                                            },
                                                        ),
                                                    )
                                                    .on_click(|_, _, cx| cx.stop_propagation())
                                            })
                                            .child(badge_label)
                                            .when(pdf_editable, |el| {
                                                el.child(Icon::new(I::ChevronDown).size_3())
                                            });
                                        row.child(pill)
                                    })
                                    .when(override_count > 0, |row| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .h(px(18.))
                                                .px_1p5()
                                                .rounded_sm()
                                                .bg(colors.muted)
                                                .flex()
                                                .items_center()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(colors.muted_foreground)
                                                .child(format!(
                                                    "{override_count} override{}",
                                                    if override_count == 1 { "" } else { "s" }
                                                )),
                                        )
                                    })
                                    .when(is_trimmed, |row| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .h(px(18.))
                                                .px_1p5()
                                                .rounded_sm()
                                                .bg(colors.muted)
                                                .flex()
                                                .items_center()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(colors.muted_foreground)
                                                .child("Trimmed"),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(colors.muted_foreground)
                                    .truncate()
                                    .child(subtitle_text),
                            )
                            .child({
                                let status_line =
                                    if book.status == Status::Failed && !book.message.is_empty() {
                                        book.message.clone()
                                    } else if book.status.active() && !book.message.is_empty() {
                                        format!("{} · {}", book.status.label(), book.message)
                                    } else {
                                        book.status.label().to_owned()
                                    };
                                div()
                                    .text_xs()
                                    .text_color(color)
                                    .truncate()
                                    .child(status_line)
                            }),
                    )
                    .when(
                        book.status.active() && book.status != Status::Inspecting,
                        |view| {
                            let pct = (book.progress.clamp(0.0, 1.0) * 100.0).round() as u32;
                            let cancelling =
                                self.cancelling_id.as_deref() == Some(book.id.as_str());
                            view.child(
                                div()
                                    .id(SharedString::from(format!("cancel-book-wrap-{}", book.id)))
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .flex_shrink_0()
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(|_, _, cx| cx.stop_propagation())
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(colors.foreground)
                                            .child(format!("{pct}%")),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "cancel-book-{}",
                                            book.id
                                        )))
                                        .outline()
                                        .small()
                                        .icon(I::X)
                                        .label(if cancelling {
                                            "Cancelling…"
                                        } else {
                                            "Cancel"
                                        })
                                        .disabled(cancelling)
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.cancel_active_job(cx);
                                            }),
                                        ),
                                    ),
                            )
                        },
                    )
                    .when(book.status == Status::Complete, |view| {
                        view.child(icon(I::CircleCheck).text_color(colors.success))
                    })
                    .when(book.status == Status::Failed, |view| {
                        view.child(icon(I::CircleAlert).text_color(colors.warning))
                    }),
            )
            .when(
                book.status.active() && book.status != Status::Inspecting,
                |view| {
                    view.child(
                        div()
                            .mt_3()
                            .child(ProgressMeter::new(book.progress, px(6.))),
                    )
                },
            )
            .into_any_element()
    }

    fn reader_notes_screen(&self, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        let w_close = weak.clone();
        let w_refresh = weak.clone();
        let w_tab = weak.clone();
        let w_vocab_filter = weak.clone();
        let w_export_clippings = weak.clone();
        let w_export_vocab = weak;

        let callbacks = reader_notes_view::ReaderNotesCallbacks {
            on_close: Rc::new(move |window, cx| {
                let _ = w_close.update(cx, |this, cx| {
                    this.reader_notes_view = false;
                    this.selection_anchor = None;
                    this.focused_row_index = None;
                    this.focus.focus(window, cx);
                    cx.notify();
                });
            }),
            on_refresh: Rc::new(move |_window, cx| {
                let _ = w_refresh.update(cx, |this, cx| {
                    this.refresh_reader_notes(cx);
                });
            }),
            on_switch_tab: Rc::new(move |tab, _window, cx| {
                let _ = w_tab.update(cx, |this, cx| {
                    if this.reader_notes.active_tab != tab {
                        this.reader_notes.active_tab = tab;
                        window_vlist::scroll_handle_to_top(&this.reader_notes.scroll_handle);
                        cx.notify();
                    }
                });
            }),
            on_set_vocab_filter: Rc::new(move |filter, _window, cx| {
                let _ = w_vocab_filter.update(cx, |this, cx| {
                    if this.reader_notes.vocab_filter != filter {
                        this.reader_notes.vocab_filter = filter;
                        window_vlist::scroll_handle_to_top(&this.reader_notes.scroll_handle);
                        cx.notify();
                    }
                });
            }),
            on_export_clippings: Rc::new(move |window, cx| {
                let _ = w_export_clippings.update(cx, |this, cx| {
                    this.pick_export_reader_clippings(window, cx);
                });
            }),
            on_export_vocab: Rc::new(move |window, cx| {
                let _ = w_export_vocab.update(cx, |this, cx| {
                    this.pick_export_reader_vocab(window, cx);
                });
            }),
        };

        reader_notes_view::render_reader_notes_view(
            &self.reader_notes,
            self.is_device_online(),
            self.active.is_some() || !self.engine_ready(),
            callbacks,
            cx,
        )
    }

    fn command_palette_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let items = self.filtered_palette_items(cx);
        let weak_close = cx.entity().downgrade();
        let weak_exec = cx.entity().downgrade();
        let on_close: command_palette::PaletteCloseCallback = Rc::new(move |window, cx| {
            let _ = weak_close.update(cx, |this, cx| {
                this.close_command_palette(cx);
                this.focus.focus(window, cx);
                cx.notify();
            });
        });
        let on_execute: command_palette::PaletteExecuteCallback =
            Rc::new(move |action, window, cx| {
                let _ = weak_exec.update(cx, |this, cx| {
                    this.execute_palette_action(action, window, cx);
                });
            });
        command_palette::render_command_palette(
            &self.command_palette,
            &items,
            on_close,
            on_execute,
            cx,
        )
    }

    fn metadata_modal_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(modal) = self.metadata_modal.as_ref() else {
            return div().into_any_element();
        };
        let book_id = modal.book_id.clone();
        let weak = cx.entity().downgrade();
        let w_close = weak.clone();
        let w_tab = weak.clone();
        let w_search = weak.clone();
        let w_select = weak.clone();
        let w_field = weak.clone();
        let w_crop = weak.clone();
        let w_apply = weak.clone();
        let w_cover = weak;

        let callbacks = metadata_modal::MetadataModalCallbacks {
            on_close: Rc::new(move |window, cx| {
                let _ = w_close.update(cx, |this, cx| {
                    this.close_metadata_modal();
                    this.focus.focus(window, cx);
                    cx.notify();
                });
            }),
            on_switch_tab: Rc::new(move |tab, _window, cx| {
                let _ = w_tab.update(cx, |this, cx| {
                    this.switch_metadata_modal_tab(tab, cx);
                });
            }),
            on_search: Rc::new(move |_window, cx| {
                let _ = w_search.update(cx, |this, cx| {
                    this.trigger_metadata_modal_search(cx);
                });
            }),
            on_select_candidate: Rc::new(move |idx, _window, cx| {
                let _ = w_select.update(cx, |this, cx| {
                    if let Some(m) = this.metadata_modal.as_mut()
                        && m.selected_candidate != idx
                    {
                        m.selected_candidate = idx;
                        cx.notify();
                    }
                });
            }),
            on_toggle_field: Rc::new(move |field_key, _window, cx| {
                let _ = w_field.update(cx, |this, cx| {
                    if let Some(m) = this.metadata_modal.as_mut() {
                        m.fields.toggle(field_key);
                        cx.notify();
                    }
                });
            }),
            on_toggle_crop: Rc::new(move |_window, cx| {
                let _ = w_crop.update(cx, |this, cx| {
                    if let Some(m) = this.metadata_modal.as_mut() {
                        m.crop_cover_to_kindle = !m.crop_cover_to_kindle;
                        cx.notify();
                    }
                });
            }),
            on_apply_metadata: Rc::new(move |window, cx| {
                let _ = w_apply.update(cx, |this, cx| {
                    this.apply_metadata_modal_selection(cx);
                    this.focus.focus(window, cx);
                });
            }),
            on_apply_cover_url: Rc::new(move |url, crop_to_kindle, window, cx| {
                let target_id = book_id.clone();
                let _ = w_cover.update(cx, |this, cx| {
                    this.apply_cover_url_for_book(&target_id, url, crop_to_kindle, cx);
                    this.focus.focus(window, cx);
                });
            }),
        };

        metadata_modal::render_metadata_match_modal(modal, callbacks, cx)
    }

    fn bulk_modal_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(modal) = self.bulk_modal.as_ref() else {
            return div().into_any_element();
        };
        let weak = cx.entity().downgrade();
        let w_close = weak.clone();
        let w_author = weak.clone();
        let w_series = weak.clone();
        let w_auto = weak.clone();
        let w_vol = weak.clone();
        let w_dir = weak.clone();
        let w_panel = weak.clone();
        let w_preset = weak.clone();
        let w_apply = weak;

        let callbacks = metadata_modal::BulkModalCallbacks {
            on_close: Rc::new(move |window, cx| {
                let _ = w_close.update(cx, |this, cx| {
                    this.close_bulk_modal();
                    this.focus.focus(window, cx);
                    cx.notify();
                });
            }),
            on_toggle_author: Rc::new(move |window, cx| {
                let _ = w_author.update(cx, |this, cx| {
                    if let Some(m) = this.bulk_modal.as_mut() {
                        m.apply_author = !m.apply_author;
                        if m.apply_author {
                            m.author_input
                                .update(cx, |input, cx| input.focus(window, cx));
                        }
                        cx.notify();
                    }
                });
            }),
            on_toggle_series: Rc::new(move |window, cx| {
                let _ = w_series.update(cx, |this, cx| {
                    if let Some(m) = this.bulk_modal.as_mut() {
                        m.apply_series = !m.apply_series;
                        if m.apply_series {
                            m.series_input
                                .update(cx, |input, cx| input.focus(window, cx));
                        }
                        cx.notify();
                    }
                });
            }),
            on_toggle_auto_number: Rc::new(move |_window, cx| {
                let _ = w_auto.update(cx, |this, cx| {
                    if let Some(m) = this.bulk_modal.as_mut() {
                        m.auto_number_volumes = !m.auto_number_volumes;
                        cx.notify();
                    }
                });
            }),
            on_set_start_volume: Rc::new(move |vol, _window, cx| {
                let _ = w_vol.update(cx, |this, cx| {
                    if let Some(m) = this.bulk_modal.as_mut()
                        && m.start_volume != vol
                    {
                        m.start_volume = vol;
                        cx.notify();
                    }
                });
            }),
            on_set_direction: Rc::new(move |dir, _window, cx| {
                let _ = w_dir.update(cx, |this, cx| {
                    if let Some(m) = this.bulk_modal.as_mut()
                        && m.direction != dir
                    {
                        m.direction = dir;
                        cx.notify();
                    }
                });
            }),
            on_set_panel_mode: Rc::new(move |mode, _window, cx| {
                let _ = w_panel.update(cx, |this, cx| {
                    if let Some(m) = this.bulk_modal.as_mut()
                        && m.panel_mode != mode
                    {
                        m.panel_mode = mode;
                        cx.notify();
                    }
                });
            }),
            on_set_preset: Rc::new(move |apply_preset, preset_id, _window, cx| {
                let _ = w_preset.update(cx, |this, cx| {
                    if let Some(m) = this.bulk_modal.as_mut()
                        && (m.apply_preset != apply_preset || m.preset_id != preset_id)
                    {
                        m.apply_preset = apply_preset;
                        m.preset_id = preset_id;
                        cx.notify();
                    }
                });
            }),
            on_apply: Rc::new(move |window, cx| {
                let _ = w_apply.update(cx, |this, cx| {
                    this.apply_bulk_metadata_modal(cx);
                    this.focus.focus(window, cx);
                });
            }),
        };

        metadata_modal::render_bulk_metadata_modal(
            modal,
            &self.settings.typography_presets,
            callbacks,
            cx,
        )
    }

    fn device_meta_modal_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(modal) = self.device_meta_modal.as_ref() else {
            return div().into_any_element();
        };
        let weak = cx.entity().downgrade();
        let w_close = weak.clone();
        let w_toggle = weak.clone();
        let w_start = weak.clone();
        let w_sfmt = weak.clone();
        let w_apply = weak;

        let callbacks = metadata_modal::DeviceModalCallbacks {
            on_close: Rc::new(move |window, cx| {
                let _ = w_close.update(cx, |this, cx| {
                    this.close_device_metadata_modal();
                    this.focus.focus(window, cx);
                    cx.notify();
                });
            }),
            on_toggle_field: Rc::new(move |field, window, cx| {
                let _ = w_toggle.update(cx, |this, cx| {
                    if let Some(m) = this.device_meta_modal.as_mut() {
                        match field {
                            "title" => {
                                m.apply_title = !m.apply_title;
                                if m.apply_title {
                                    m.title_input.update(cx, |i, cx| i.focus(window, cx));
                                }
                            }
                            "author" => {
                                m.apply_author = !m.apply_author;
                                if m.apply_author {
                                    m.author_input.update(cx, |i, cx| i.focus(window, cx));
                                }
                            }
                            "series" => {
                                m.apply_series = !m.apply_series;
                                if m.apply_series {
                                    m.series_input.update(cx, |i, cx| i.focus(window, cx));
                                }
                            }
                            "auto_number" => {
                                m.auto_number_series = !m.auto_number_series;
                            }
                            "tags" => {
                                m.apply_tags = !m.apply_tags;
                                if m.apply_tags {
                                    m.tags_input.update(cx, |i, cx| i.focus(window, cx));
                                }
                            }
                            "publisher" => {
                                m.apply_publisher = !m.apply_publisher;
                                if m.apply_publisher {
                                    m.publisher_input.update(cx, |i, cx| i.focus(window, cx));
                                }
                            }
                            "language" => {
                                m.apply_language = !m.apply_language;
                                if m.apply_language {
                                    m.language_input.update(cx, |i, cx| i.focus(window, cx));
                                }
                            }
                            "asin" => {
                                m.apply_asin = !m.apply_asin;
                                if m.apply_asin {
                                    m.asin_input.update(cx, |i, cx| i.focus(window, cx));
                                }
                            }
                            "organize" => {
                                m.organize_folders = !m.organize_folders;
                            }
                            _ => {}
                        }
                        cx.notify();
                    }
                });
            }),
            on_set_start_index: Rc::new(move |idx, _window, cx| {
                let _ = w_start.update(cx, |this, cx| {
                    if let Some(m) = this.device_meta_modal.as_mut()
                        && m.start_index != idx
                    {
                        m.start_index = idx;
                        cx.notify();
                    }
                });
            }),
            on_set_series_format: Rc::new(move |fmt, _window, cx| {
                let _ = w_sfmt.update(cx, |this, cx| {
                    if let Some(m) = this.device_meta_modal.as_mut()
                        && m.series_title_format != fmt
                    {
                        m.series_title_format = fmt;
                        cx.notify();
                    }
                });
            }),
            on_apply: Rc::new(move |window, cx| {
                let _ = w_apply.update(cx, |this, cx| {
                    this.apply_device_metadata_modal(cx);
                    this.focus.focus(window, cx);
                });
            }),
        };

        metadata_modal::render_device_metadata_modal(modal, callbacks, cx)
    }

    fn auto_group_modal_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(modal) = self.auto_group_modal.as_ref() else {
            return div().into_any_element();
        };
        let weak = cx.entity().downgrade();
        let w_close = weak.clone();
        let w_toggle = weak.clone();
        let w_fmt = weak.clone();
        let w_apply = weak;

        let callbacks = metadata_modal::AutoGroupModalCallbacks {
            on_close: Rc::new(move |window, cx| {
                let _ = w_close.update(cx, |this, cx| {
                    this.close_auto_group_modal();
                    this.focus.focus(window, cx);
                    cx.notify();
                });
            }),
            on_toggle_group: Rc::new(move |group_ix, _window, cx| {
                let _ = w_toggle.update(cx, |this, cx| {
                    if let Some(m) = this.auto_group_modal.as_mut()
                        && let Some(prop) = m.plan.proposals.get_mut(group_ix)
                    {
                        prop.enabled = !prop.enabled;
                        cx.notify();
                    }
                });
            }),
            on_set_format: Rc::new(move |fmt, _window, cx| {
                let _ = w_fmt.update(cx, |this, cx| {
                    if let Some(m) = this.auto_group_modal.as_mut()
                        && m.format != fmt
                    {
                        let prev_selected: std::collections::HashSet<String> = m
                            .plan
                            .proposals
                            .iter()
                            .filter(|p| p.enabled)
                            .map(|p| p.series_name.to_ascii_lowercase())
                            .collect();
                        let mut next_plan = crate::engine::auto_group::build_auto_group_plan(
                            &this.device_books,
                            fmt,
                        );
                        for p in &mut next_plan.proposals {
                            p.enabled = prev_selected.contains(&p.series_name.to_ascii_lowercase());
                        }
                        m.format = fmt;
                        m.plan = next_plan;
                        cx.notify();
                    }
                });
            }),
            on_apply: Rc::new(move |window, cx| {
                let _ = w_apply.update(cx, |this, cx| {
                    this.apply_auto_group_modal(cx);
                    this.focus.focus(window, cx);
                });
            }),
        };

        metadata_modal::render_auto_group_modal(modal, callbacks, cx)
    }

    fn pdoc_upgrade_modal_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(modal) = self.pdoc_upgrade_modal.as_ref() else {
            return div().into_any_element();
        };
        let weak = cx.entity().downgrade();
        let w_close = weak.clone();
        let w_toggle = weak.clone();
        let w_fill = weak.clone();
        let w_apply = weak;

        let callbacks = metadata_modal::PdocUpgradeModalCallbacks {
            on_close: Rc::new(move |window, cx| {
                let _ = w_close.update(cx, |this, cx| {
                    this.close_pdoc_upgrade_modal();
                    this.focus.focus(window, cx);
                    cx.notify();
                });
            }),
            on_toggle_item: Rc::new(move |row_ix, _window, cx| {
                let _ = w_toggle.update(cx, |this, cx| {
                    if let Some(m) = this.pdoc_upgrade_modal.as_mut()
                        && let Some(item) = m.plan.items.get_mut(row_ix)
                        && item.proposed_asin.is_some()
                    {
                        item.enabled = !item.enabled;
                        cx.notify();
                    }
                });
            }),
            on_toggle_fill_metadata: Rc::new(move |_window, cx| {
                let _ = w_fill.update(cx, |this, cx| {
                    if let Some(m) = this.pdoc_upgrade_modal.as_mut() {
                        m.plan.fill_missing_metadata = !m.plan.fill_missing_metadata;
                        cx.notify();
                    }
                });
            }),
            on_apply: Rc::new(move |window, cx| {
                let _ = w_apply.update(cx, |this, cx| {
                    this.apply_pdoc_upgrade_modal(cx);
                    this.focus.focus(window, cx);
                });
            }),
        };

        metadata_modal::render_pdoc_upgrade_modal(modal, callbacks, cx)
    }
}
