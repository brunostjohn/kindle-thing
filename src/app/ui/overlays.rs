use super::super::*;

impl KindleThing {
    pub(super) fn command_palette_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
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

    pub(super) fn metadata_modal_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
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

    pub(super) fn bulk_modal_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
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

    pub(super) fn device_meta_modal_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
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

    pub(super) fn auto_group_modal_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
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

    pub(super) fn pdoc_upgrade_modal_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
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
