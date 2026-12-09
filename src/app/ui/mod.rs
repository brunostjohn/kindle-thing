mod book_row;
mod book_row_badges;
mod calibre_row;
mod calibre_view;
mod context_menus;
mod device_blocks;
mod device_row;
mod device_tools_card;
mod device_view;
mod drop_zone;
mod footer;
mod overlays;
mod queue_view;
mod selection_bar;
mod selection_bar_wrap;
mod settings_agent_cli;
mod settings_books_pdf;
mod settings_comic_pdf;
mod settings_kindle;
mod settings_view;
mod settings_zlib;
mod top_bar;

use super::actions::*;
use super::components::{CachedTitleBarView, MutedText};
use super::*;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{assets::IconName as I, component::*};

pub(super) const CONTENT_MAX_W: f32 = 860.0;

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
