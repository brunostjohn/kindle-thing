use super::ion_lists_events::{build_style_events, serialize_list_item};
use super::ion_tables::{advance_locations, serialize_table_nodes, splice_conditional_templates};
use super::style_key::StyleKey;
use super::types::StoryItem;
use kt_ion::{IonValue, SymbolTable};
use kt_kvg::{kvg_drawing_to_ion, mathml_to_ion};
use kt_sidecars::PidTextRun;
use rustc_hash::FxHashMap;

#[allow(clippy::too_many_arguments)]
pub(super) fn serialize_story_items<FS, FA, FC, FE>(
    items: Vec<StoryItem>,
    res_sid_map: &FxHashMap<String, u32>,
    path_bundle_sid: Option<u32>,
    symtab: &mut SymbolTable,
    intern_style: &mut FS,
    intern_anchor: &mut FA,
    intern_content: &mut FC,
    ruby_frag_sid: Option<u32>,
    ruby_text_style_sid: Option<u32>,
    ruby_entries: &mut Vec<IonValue>,
    alloc_extra_eid: &mut FE,
    has_tables: &mut bool,
    cond_tpl_map: &mut FxHashMap<i64, Vec<i64>>,
    sec_eids: &mut Vec<i64>,
    pid_offsets: &mut Vec<IonValue>,
    location_entries: &mut Vec<IonValue>,
    next_loc_pid: &mut i64,
    cur_pid: &mut i64,
    mut pid_runs: Option<&mut Vec<PidTextRun>>,
    mut semantic_groups: Option<&mut Vec<IonValue>>,
    out_nodes: &mut Vec<IonValue>,
) where
    FS: FnMut(&mut SymbolTable, &StyleKey) -> u32,
    FA: FnMut(&mut SymbolTable, &str) -> Option<u32>,
    FC: FnMut(&mut SymbolTable, String) -> IonValue,
    FE: FnMut() -> i64,
{
    for item in items {
        match item {
            StoryItem::Text(tb) => {
                let style_sid = intern_style(symtab, &tb.style);
                let char_count = tb.text.chars().count().max(1) as i64;
                let sidecar_text = pid_runs.is_some().then(|| tb.text.clone());
                let content_ref = intern_content(symtab, tb.text);
                let events = build_style_events(
                    &tb.spans,
                    symtab,
                    intern_style,
                    intern_anchor,
                    ruby_frag_sid,
                    ruby_text_style_sid,
                    ruby_entries,
                    alloc_extra_eid,
                );
                let mut fields = vec![
                    (155, IonValue::Int(tb.eid as i128)),
                    (157, IonValue::Symbol(style_sid)),
                ];
                if let Some(lvl) = tb.heading_level {
                    fields.push((790, IonValue::Int(lvl as i128)));
                }
                if let Some(fn_role) = tb.footnote_role {
                    fields.push((615, IonValue::Symbol(fn_role.classification_sid())));
                    fields.push((183, IonValue::Symbol(455))); // footer
                } else if tb.is_sidebar {
                    fields.push((615, IonValue::Symbol(280))); // sidebar
                } else if tb.is_caption {
                    fields.push((615, IonValue::Symbol(453))); // caption
                }
                fields.push((159, IonValue::Symbol(269)));
                if !events.is_empty() {
                    fields.push((142, IonValue::List(events)));
                }
                fields.push((145, content_ref));
                out_nodes.push(IonValue::Struct(fields));

                // Accessibility semantic group ($855/$856/$857/$858/$859)
                if let Some(sg) = semantic_groups.as_deref_mut() {
                    let sem_gid = sg.len() as i128 + 1;
                    let sem_type = if tb.heading_level.is_some() { 859 } else { 858 };
                    sg.push(IonValue::Struct(vec![
                        (857, IonValue::Int(sem_gid)),
                        (159, IonValue::Symbol(sem_type)),
                        (155, IonValue::Int(tb.eid as i128)),
                    ]));
                }

                splice_conditional_templates(
                    tb.eid,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                );
                if let (Some(runs), Some(text)) = (pid_runs.as_deref_mut(), sidecar_text) {
                    runs.push(PidTextRun {
                        start_pid: *cur_pid,
                        text,
                    });
                }
                sec_eids.push(tb.eid);
                pid_offsets.push(IonValue::Struct(vec![
                    (184, IonValue::Int(*cur_pid as i128)),
                    (185, IonValue::Int(tb.eid as i128)),
                ]));
                advance_locations(location_entries, next_loc_pid, *cur_pid, tb.eid, char_count);
                *cur_pid += char_count;
            }
            StoryItem::Image {
                eid,
                res_name,
                alt,
                style,
                pan_zoom,
            } => {
                let Some(&res_sid) = res_sid_map.get(&res_name) else {
                    continue;
                };
                let style_sid = intern_style(symtab, &style);
                let mut fields = vec![(155, IonValue::Int(eid as i128))];
                if !alt.is_empty() {
                    fields.push((584, IonValue::String(alt)));
                }
                if pan_zoom {
                    fields.push((684, IonValue::Symbol(441))); // pan_zoom_viewer: enabled
                }
                fields.push((157, IonValue::Symbol(style_sid)));
                fields.push((159, IonValue::Symbol(271)));
                fields.push((175, IonValue::Symbol(res_sid)));
                out_nodes.push(IonValue::Struct(fields));

                splice_conditional_templates(
                    eid,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                );
                sec_eids.push(eid);
                pid_offsets.push(IonValue::Struct(vec![
                    (184, IonValue::Int(*cur_pid as i128)),
                    (185, IonValue::Int(eid as i128)),
                ]));
                advance_locations(location_entries, next_loc_pid, *cur_pid, eid, 1);
                *cur_pid += 1;
            }
            StoryItem::Kvg {
                eid,
                drawing,
                style,
            } => {
                let Some(pb_sid) = path_bundle_sid else {
                    continue;
                };
                let style_sid = intern_style(symtab, &style);
                out_nodes.push(kvg_drawing_to_ion(eid, &drawing, pb_sid, Some(style_sid)));
                splice_conditional_templates(
                    eid,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                );
                sec_eids.push(eid);
                pid_offsets.push(IonValue::Struct(vec![
                    (184, IonValue::Int(*cur_pid as i128)),
                    (185, IonValue::Int(eid as i128)),
                ]));
                advance_locations(location_entries, next_loc_pid, *cur_pid, eid, 1);
                *cur_pid += 1;
            }
            StoryItem::Math {
                eid,
                seg_eid,
                kvg_eid,
                mut block,
                style,
            } => {
                let Some(pb_sid) = path_bundle_sid else {
                    continue;
                };
                let outer_style_sid = intern_style(symtab, &style);
                let kvg_style_sid = intern_style(
                    symtab,
                    &StyleKey {
                        font_size_milli: 1000,
                        line_height_milli: 1000,
                        ..Default::default()
                    },
                );
                let alt_ref = intern_content(symtab, std::mem::take(&mut block.readable_alt));
                let mathml_ref = intern_content(symtab, std::mem::take(&mut block.raw_mathml));
                out_nodes.push(mathml_to_ion(
                    eid,
                    seg_eid,
                    kvg_eid,
                    &block,
                    pb_sid,
                    alt_ref,
                    mathml_ref,
                    outer_style_sid,
                    kvg_style_sid,
                ));
                splice_conditional_templates(
                    eid,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                );
                for meid in [eid, seg_eid, kvg_eid] {
                    sec_eids.push(meid);
                    pid_offsets.push(IonValue::Struct(vec![
                        (184, IonValue::Int(*cur_pid as i128)),
                        (185, IonValue::Int(meid as i128)),
                    ]));
                    advance_locations(location_entries, next_loc_pid, *cur_pid, meid, 1);
                    *cur_pid += 1;
                }
            }
            StoryItem::Hr { eid, style } => {
                let style_sid = intern_style(symtab, &style);
                out_nodes.push(IonValue::Struct(vec![
                    (155, IonValue::Int(eid as i128)),
                    (157, IonValue::Symbol(style_sid)),
                    (159, IonValue::Symbol(596)),
                ]));
                splice_conditional_templates(
                    eid,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                );
                sec_eids.push(eid);
                pid_offsets.push(IonValue::Struct(vec![
                    (184, IonValue::Int(*cur_pid as i128)),
                    (185, IonValue::Int(eid as i128)),
                ]));
                advance_locations(location_entries, next_loc_pid, *cur_pid, eid, 1);
                *cur_pid += 1;
            }
            StoryItem::List {
                eid,
                ordered,
                depth,
                list_style_kind,
                style,
                items,
            } => {
                let list_node = serialize_list_item(
                    eid,
                    ordered,
                    depth,
                    list_style_kind,
                    &style,
                    items,
                    res_sid_map,
                    path_bundle_sid,
                    symtab,
                    intern_style,
                    intern_anchor,
                    intern_content,
                    ruby_frag_sid,
                    ruby_text_style_sid,
                    ruby_entries,
                    alloc_extra_eid,
                    has_tables,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                    pid_runs.as_deref_mut(),
                );
                out_nodes.push(list_node);
            }
            StoryItem::Table {
                eid,
                caption,
                border_collapse,
                metrics,
                header_eid,
                header_rows,
                body_eid,
                body_rows,
                style,
            } => {
                serialize_table_nodes(
                    eid,
                    caption,
                    border_collapse,
                    metrics,
                    header_eid,
                    header_rows,
                    body_eid,
                    body_rows,
                    &style,
                    symtab,
                    intern_style,
                    intern_anchor,
                    intern_content,
                    ruby_frag_sid,
                    ruby_text_style_sid,
                    ruby_entries,
                    alloc_extra_eid,
                    has_tables,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                    pid_runs.as_deref_mut(),
                    out_nodes,
                );
            }
            StoryItem::Container {
                eid,
                style,
                is_sidebar,
                footnote_role,
                items,
            } => {
                let style_sid = intern_style(symtab, &style);
                splice_conditional_templates(
                    eid,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                );
                sec_eids.push(eid);
                pid_offsets.push(IonValue::Struct(vec![
                    (184, IonValue::Int(*cur_pid as i128)),
                    (185, IonValue::Int(eid as i128)),
                ]));
                advance_locations(location_entries, next_loc_pid, *cur_pid, eid, 1);
                *cur_pid += 1;

                let mut child_nodes = Vec::with_capacity(items.len());
                serialize_story_items(
                    items,
                    res_sid_map,
                    path_bundle_sid,
                    symtab,
                    intern_style,
                    intern_anchor,
                    intern_content,
                    ruby_frag_sid,
                    ruby_text_style_sid,
                    ruby_entries,
                    alloc_extra_eid,
                    has_tables,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                    pid_runs.as_deref_mut(),
                    semantic_groups.as_deref_mut(),
                    &mut child_nodes,
                );

                let mut fields = vec![
                    (155, IonValue::Int(eid as i128)),
                    (156, IonValue::Symbol(323)), // vertical layout
                    (157, IonValue::Symbol(style_sid)),
                ];
                if style.rich.as_deref().is_some_and(|r| {
                    r.bg_cover == Some(true) && r.bg_image_res.is_some() && r.bg_gradient.is_none()
                }) {
                    let pct = |v: i128| {
                        IonValue::Struct(vec![
                            (307, IonValue::dec_int(v)),
                            (306, IonValue::Symbol(314)),
                        ])
                    };
                    // Official Amazon KP3 3.107.0 `$645 yj.max_crop` for `background-size: cover`
                    fields.push((
                        645,
                        IonValue::Struct(vec![
                            (58, pct(0)),
                            (59, pct(0)),
                            (60, pct(100)),
                            (61, pct(100)),
                        ]),
                    ));
                }
                if let Some(fn_role) = footnote_role {
                    fields.push((615, IonValue::Symbol(fn_role.classification_sid())));
                    fields.push((183, IonValue::Symbol(455))); // footer
                } else if is_sidebar {
                    fields.push((615, IonValue::Symbol(280))); // sidebar
                }
                fields.push((159, IonValue::Symbol(270))); // container
                fields.push((146, IonValue::List(child_nodes)));
                out_nodes.push(IonValue::Struct(fields));
            }
        }
    }
}
