use super::ion_story::serialize_story_items;
use super::ion_tables::{advance_locations, splice_conditional_templates};
use super::style_key::StyleKey;
use super::types::{InlineSpan, ListItemData, StoryItem};
use crate::kfx_extras::{ListStyleKind, list_style_kfx_symbol};
use kt_ion::{IonValue, SymbolTable};
use kt_sidecars::PidTextRun;
use rustc_hash::FxHashMap;

#[allow(clippy::too_many_arguments)]
pub(super) fn serialize_list_item<FS, FA, FC, FE>(
    eid: i64,
    ordered: bool,
    depth: usize,
    list_style_kind: Option<ListStyleKind>,
    style: &StyleKey,
    items: Vec<ListItemData>,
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
) -> IonValue
where
    FS: FnMut(&mut SymbolTable, &StyleKey) -> u32,
    FA: FnMut(&mut SymbolTable, &str) -> Option<u32>,
    FC: FnMut(&mut SymbolTable, String) -> IonValue,
    FE: FnMut() -> i64,
{
    let list_style_sym = if let Some(kind) = list_style_kind {
        list_style_kfx_symbol(kind)
    } else if ordered {
        343
    } else {
        match depth {
            0 => 340, // disc
            1 => 342, // circle
            _ => 341, // square
        }
    };
    let style_sid = intern_style(symtab, style);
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

    let mut li_nodes = Vec::with_capacity(items.len());
    for mut li in items {
        if li.children.len() == 1 && matches!(li.children[0], StoryItem::Text(_)) {
            let StoryItem::Text(tb) = li.children.pop().unwrap() else {
                unreachable!()
            };
            let char_count = tb.text.chars().count().max(1) as i64;
            let tb_style_sid = intern_style(symtab, &tb.style);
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
            // Emit `tb.eid` directly so targets/headings/landmarks recorded on `tb.eid` stay valid.
            let mut fields = vec![
                (155, IonValue::Int(tb.eid as i128)),
                (157, IonValue::Symbol(tb_style_sid)),
                (159, IonValue::Symbol(277)),
            ];
            if !events.is_empty() {
                fields.push((142, IonValue::List(events)));
            }
            fields.push((145, content_ref));
            li_nodes.push(IonValue::Struct(fields));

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
            continue;
        }

        // Complex list item (e.g., text + nested list, styled containers, images, vectors, tables)
        splice_conditional_templates(
            li.eid,
            cond_tpl_map,
            sec_eids,
            pid_offsets,
            location_entries,
            next_loc_pid,
            cur_pid,
        );
        sec_eids.push(li.eid);
        pid_offsets.push(IonValue::Struct(vec![
            (184, IonValue::Int(*cur_pid as i128)),
            (185, IonValue::Int(li.eid as i128)),
        ]));
        advance_locations(location_entries, next_loc_pid, *cur_pid, li.eid, 1);
        *cur_pid += 1;

        let mut child_nodes = Vec::with_capacity(li.children.len());
        serialize_story_items(
            li.children,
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
            None,
            &mut child_nodes,
        );
        li_nodes.push(IonValue::Struct(vec![
            (155, IonValue::Int(li.eid as i128)),
            (159, IonValue::Symbol(277)),
            (146, IonValue::List(child_nodes)),
        ]));
    }

    let mut fields = vec![
        (155, IonValue::Int(eid as i128)),
        (100, IonValue::Symbol(list_style_sym)),
    ];
    if depth == 0 {
        fields.push((157, IonValue::Symbol(style_sid)));
    }
    fields.push((159, IonValue::Symbol(276)));
    fields.push((146, IonValue::List(li_nodes)));
    IonValue::Struct(fields)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_style_events<FS, FA, FE>(
    spans: &[InlineSpan],
    symtab: &mut SymbolTable,
    intern_style: &mut FS,
    intern_anchor: &mut FA,
    ruby_frag_sid: Option<u32>,
    ruby_text_style_sid: Option<u32>,
    ruby_entries: &mut Vec<IonValue>,
    alloc_extra_eid: &mut FE,
) -> Vec<IonValue>
where
    FS: FnMut(&mut SymbolTable, &StyleKey) -> u32,
    FA: FnMut(&mut SymbolTable, &str) -> Option<u32>,
    FE: FnMut() -> i64,
{
    let mut events = Vec::new();
    for sp in spans {
        let mut fields = vec![
            (143, IonValue::Int(sp.offset as i128)),
            (144, IonValue::Int(sp.len as i128)),
        ];
        if let Some(ref st) = sp.style {
            let sid = intern_style(symtab, st);
            fields.push((157, IonValue::Symbol(sid)));
        }
        if let Some(ref href) = sp.href
            && let Some(anchor_sid) = intern_anchor(symtab, href)
        {
            if sp.is_note_ref {
                fields.push((616, IonValue::Symbol(617))); // yj.display: yj.note
            }
            fields.push((179, IonValue::Symbol(anchor_sid)));
        }
        if let Some(ref ruby_txt) = sp.ruby_text
            && let (Some(rf_sid), Some(rt_style)) = (ruby_frag_sid, ruby_text_style_sid)
        {
            let ruby_id = ruby_entries.len() as i128 + 1;
            let ruby_eid = alloc_extra_eid();
            ruby_entries.push(IonValue::Struct(vec![
                (155, IonValue::Int(ruby_eid as i128)),
                (157, IonValue::Symbol(rt_style)),
                (159, IonValue::Symbol(269)),
                (758, IonValue::Int(ruby_id)),
                (145, IonValue::String(ruby_txt.clone())),
            ]));
            fields.push((757, IonValue::Symbol(rf_sid)));
            fields.push((758, IonValue::Int(ruby_id)));
        }
        if fields.len() > 2 {
            events.push(IonValue::Struct(fields));
        }
    }
    events
}
