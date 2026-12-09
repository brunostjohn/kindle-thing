use super::finalize::{FinalizeState, needs_bg_image_frame_split, split_bg_frame_style};
use super::style_key::StyleKey;
use super::types::{
    DraftItem, HeadingEntry, ListItemData, StoryItem, TableCellData, TableRowData, TextBlock,
};
use crate::kfx_extras::IllustratedTrigger;

impl<'a, 'b> FinalizeState<'a, 'b> {
    pub(super) fn finalize_items(&mut self, draft_items: Vec<DraftItem>, out: &mut Vec<StoryItem>) {
        for item in draft_items {
            match item {
                DraftItem::PendingId(id) => {
                    self.pending_ids.push(id);
                }
                DraftItem::PendingBg(zip_path) => {
                    if let Some((res_name, w, h)) = self.builder.image_by_path.get(&zip_path) {
                        let (res_name, w, h) = (res_name.clone(), *w, *h);
                        self.pending_illustrated_bg = Some((res_name, w, h));
                    }
                }
                DraftItem::Text {
                    id,
                    text,
                    mut style,
                    heading_level,
                    spans,
                    footnote_role,
                    is_sidebar,
                    is_caption,
                } => {
                    self.resolve_style_backgrounds(&mut style);
                    if needs_bg_image_frame_split(&style) {
                        let (outer_style, inner_style) = split_bg_frame_style(style);
                        let outer_eid = self.builder.alloc_eid();
                        let text_eid = self.builder.alloc_eid();
                        self.record_eid(outer_eid, id.as_deref());
                        if let Some(lvl) = heading_level {
                            self.builder.headings.push(HeadingEntry {
                                level: lvl,
                                eid: text_eid,
                            });
                        }
                        out.push(StoryItem::Container {
                            eid: outer_eid,
                            style: outer_style,
                            is_sidebar,
                            footnote_role,
                            items: vec![StoryItem::Text(TextBlock {
                                eid: text_eid,
                                text,
                                style: inner_style,
                                heading_level,
                                spans,
                                footnote_role: None,
                                is_sidebar: false,
                                is_caption,
                            })],
                        });
                    } else {
                        let eid = self.builder.alloc_eid();
                        self.record_eid(eid, id.as_deref());
                        if let Some(lvl) = heading_level {
                            self.builder.headings.push(HeadingEntry { level: lvl, eid });
                        }
                        out.push(StoryItem::Text(TextBlock {
                            eid,
                            text,
                            style,
                            heading_level,
                            spans,
                            footnote_role,
                            is_sidebar,
                            is_caption,
                        }));
                    }
                }
                DraftItem::Image {
                    id,
                    zip_path,
                    alt,
                    mut style,
                } => {
                    let Some((res_name, w, h)) = self.builder.image_by_path.get(&zip_path).cloned()
                    else {
                        continue;
                    };
                    self.resolve_style_backgrounds(&mut style);
                    self.used_resources.insert(res_name.clone());
                    let eid = self.builder.alloc_eid();
                    self.record_eid(eid, id.as_deref());
                    out.push(StoryItem::Image {
                        eid,
                        res_name,
                        alt,
                        style,
                        pan_zoom: w >= 400 || h >= 400,
                    });
                }
                DraftItem::Kvg {
                    id,
                    mut drawing,
                    mut style,
                } => {
                    self.resolve_style_backgrounds(&mut style);
                    self.remap_drawing(&mut drawing);
                    let eid = self.builder.alloc_eid();
                    self.record_eid(eid, id.as_deref());
                    out.push(StoryItem::Kvg {
                        eid,
                        drawing,
                        style,
                    });
                }
                DraftItem::Math {
                    id,
                    mut block,
                    mut style,
                } => {
                    self.resolve_style_backgrounds(&mut style);
                    self.builder.has_mathml = true;
                    self.remap_drawing(&mut block.kvg_preview);
                    let eid = self.builder.alloc_eid();
                    let seg_eid = self.builder.alloc_eid();
                    let kvg_eid = self.builder.alloc_eid();
                    self.record_eid(eid, id.as_deref());
                    out.push(StoryItem::Math {
                        eid,
                        seg_eid,
                        kvg_eid,
                        block,
                        style,
                    });
                }
                DraftItem::Hr { id, mut style } => {
                    self.resolve_style_backgrounds(&mut style);
                    let eid = self.builder.alloc_eid();
                    self.record_eid(eid, id.as_deref());
                    out.push(StoryItem::Hr { eid, style });
                }
                DraftItem::List {
                    id,
                    ordered,
                    depth,
                    list_style_kind,
                    rich,
                    items: draft_lis,
                } => {
                    let list_eid = self.builder.alloc_eid();
                    let li_eids: Vec<i64> = (0..draft_lis.len())
                        .map(|_| self.builder.alloc_eid())
                        .collect();
                    let mut list_items = Vec::with_capacity(draft_lis.len());
                    for (draft_li, li_eid) in draft_lis.into_iter().zip(li_eids) {
                        if let Some(ref lid) = draft_li.id {
                            self.pending_ids.push(lid.clone());
                        }
                        let mut children = Vec::new();
                        self.finalize_items(draft_li.children, &mut children);
                        if !children.is_empty() {
                            let is_single_text =
                                children.len() == 1 && matches!(children[0], StoryItem::Text(_));
                            if !is_single_text {
                                self.record_eid(li_eid, draft_li.id.as_deref());
                            }
                            list_items.push(ListItemData {
                                eid: li_eid,
                                children,
                            });
                        }
                    }
                    if !list_items.is_empty() {
                        let mut list_style = StyleKey {
                            font_size_milli: 1000,
                            line_height_milli: 1000,
                            margin_top_milli: if depth == 0 { 320 } else { 0 },
                            margin_bottom_milli: if depth == 0 { 320 } else { 0 },
                            rich,
                            ..Default::default()
                        };
                        self.resolve_style_backgrounds(&mut list_style);
                        self.record_eid(list_eid, id.as_deref());
                        out.push(StoryItem::List {
                            eid: list_eid,
                            ordered,
                            depth,
                            list_style_kind,
                            style: list_style,
                            items: list_items,
                        });
                    }
                }
                DraftItem::Table {
                    id,
                    caption,
                    border_collapse,
                    metrics,
                    rows: draft_rows,
                    mut style,
                } => {
                    let mut caption_block = caption.map(|cap| {
                        let cap_eid = self.builder.alloc_eid();
                        self.record_eid(cap_eid, cap.id.as_deref());
                        TextBlock {
                            eid: cap_eid,
                            text: cap.text,
                            style: cap.style,
                            heading_level: None,
                            spans: cap.spans,
                            footnote_role: None,
                            is_sidebar: false,
                            is_caption: true,
                        }
                    });
                    let mut header_rows = Vec::new();
                    let mut body_rows = Vec::new();
                    for (is_header_row, draft_row) in draft_rows {
                        let mut cells = Vec::with_capacity(draft_row.cells.len());
                        for mut dc in draft_row.cells {
                            self.resolve_style_backgrounds(&mut dc.cell_style);
                            self.resolve_style_backgrounds(&mut dc.text_style);
                            let cell_eid = self.builder.alloc_eid();
                            let text_eid = self.builder.alloc_eid();
                            let target_cell_eid = if dc.text.is_empty() {
                                cell_eid
                            } else {
                                text_eid
                            };
                            self.record_eid(target_cell_eid, dc.id.as_deref());
                            cells.push(TableCellData {
                                cell_eid,
                                is_header: dc.is_header,
                                colspan: dc.colspan,
                                rowspan: dc.rowspan,
                                cell_style: dc.cell_style,
                                block: TextBlock {
                                    eid: text_eid,
                                    text: dc.text,
                                    style: dc.text_style,
                                    heading_level: None,
                                    spans: dc.spans,
                                    footnote_role: None,
                                    is_sidebar: false,
                                    is_caption: false,
                                },
                            });
                        }
                        if !cells.is_empty() {
                            let row_eid = self.builder.alloc_eid();
                            let row = TableRowData { row_eid, cells };
                            if is_header_row {
                                header_rows.push(row);
                            } else {
                                body_rows.push(row);
                            }
                        }
                    }
                    if header_rows.is_empty() && body_rows.is_empty() {
                        continue;
                    }
                    if let Some(ref mut cap) = caption_block {
                        self.resolve_style_backgrounds(&mut cap.style);
                    }
                    self.resolve_style_backgrounds(&mut style);
                    let table_eid = self.builder.alloc_eid();
                    self.record_eid(table_eid, id.as_deref());
                    if let Some(ref cap) = caption_block {
                        self.builder
                            .table_entries
                            .push((cap.text.clone(), table_eid));
                    }
                    let header_eid = (!header_rows.is_empty()).then(|| self.builder.alloc_eid());
                    let body_eid = (!body_rows.is_empty()).then(|| self.builder.alloc_eid());
                    out.push(StoryItem::Table {
                        eid: table_eid,
                        caption: caption_block.map(Box::new),
                        border_collapse,
                        metrics,
                        header_eid,
                        header_rows,
                        body_eid,
                        body_rows,
                        style,
                    });
                }
                DraftItem::Figcaption { clean_cap, items } => {
                    let prev_img_eid = out.last().and_then(|item| match item {
                        StoryItem::Image { eid, .. } | StoryItem::Kvg { eid, .. } => Some(*eid),
                        _ => None,
                    });
                    self.finalize_items(items, out);
                    if !clean_cap.is_empty() {
                        let target = prev_img_eid.or_else(|| {
                            out.last().and_then(|i| match i {
                                StoryItem::Text(tb) => Some(tb.eid),
                                _ => None,
                            })
                        });
                        if let Some(target_eid) = target {
                            self.builder.figure_entries.push((clean_cap, target_eid));
                        }
                    }
                }
                DraftItem::Container {
                    id,
                    mut style,
                    is_sidebar,
                    footnote_role,
                    items: draft_children,
                } => {
                    let saved_pending_ids = std::mem::take(&mut self.pending_ids);
                    let saved_pending_bg = self.pending_illustrated_bg.take();
                    let had_first_eid = self.first_eid.is_some();
                    let triggers_insert_pos = self.illustrated_triggers.len();

                    let mut children = Vec::with_capacity(draft_children.len());
                    self.finalize_items(draft_children, &mut children);

                    if children.is_empty() {
                        // Restore pending IDs and background trigger so nothing is dropped
                        // when a container has no renderable children.
                        let mut merged_ids = saved_pending_ids;
                        if let Some(cid) = id.filter(|s| !s.is_empty()) {
                            merged_ids.push(cid);
                        }
                        merged_ids.append(&mut self.pending_ids);
                        self.pending_ids = merged_ids;
                        if self.pending_illustrated_bg.is_none() {
                            self.pending_illustrated_bg = saved_pending_bg;
                        }
                        continue;
                    }

                    self.resolve_style_backgrounds(&mut style);
                    let container_eid = self.builder.alloc_eid();
                    if !had_first_eid {
                        self.first_eid = Some(container_eid);
                    }
                    if let Some((res_name, width, height)) = saved_pending_bg {
                        self.used_resources.insert(res_name.clone());
                        self.illustrated_triggers.insert(
                            triggers_insert_pos,
                            IllustratedTrigger {
                                anchor_eid: container_eid,
                                res_name,
                                width,
                                height,
                            },
                        );
                    }
                    for pid in saved_pending_ids {
                        self.builder
                            .insert_frag_target(self.doc_path, pid, container_eid);
                    }
                    if let Some(cid) = id.as_deref().filter(|s| !s.is_empty()) {
                        self.builder.insert_frag_target(
                            self.doc_path,
                            cid.to_owned(),
                            container_eid,
                        );
                    }
                    if needs_bg_image_frame_split(&style) {
                        let (outer_style, inner_style) = split_bg_frame_style(style);
                        let inner_eid = self.builder.alloc_eid();
                        out.push(StoryItem::Container {
                            eid: container_eid,
                            style: outer_style,
                            is_sidebar,
                            footnote_role,
                            items: vec![StoryItem::Container {
                                eid: inner_eid,
                                style: inner_style,
                                is_sidebar: false,
                                footnote_role: None,
                                items: children,
                            }],
                        });
                    } else {
                        out.push(StoryItem::Container {
                            eid: container_eid,
                            style,
                            is_sidebar,
                            footnote_role,
                            items: children,
                        });
                    }
                }
            }
        }
    }
}
