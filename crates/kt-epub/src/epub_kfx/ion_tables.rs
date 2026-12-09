use super::ion_lists_events::build_style_events;
use super::style_key::StyleKey;
use super::types::{TableRowData, TextBlock};
use crate::kfx_extras::TableMetrics;
use kt_ion::{IonValue, SymbolTable};
use kt_sidecars::PidTextRun;
use rustc_hash::FxHashMap;

pub(super) fn advance_locations(
    location_entries: &mut Vec<IonValue>,
    next_loc_pid: &mut i64,
    cur_pid: i64,
    eid: i64,
    span_len: i64,
) {
    let end_pid = cur_pid + span_len.max(1);
    while *next_loc_pid < end_pid {
        let off = (*next_loc_pid - cur_pid).max(0);
        location_entries.push(IonValue::Struct(vec![
            (155, IonValue::Int(eid as i128)),
            (143, IonValue::Int(off as i128)),
        ]));
        *next_loc_pid += 128;
    }
}

pub(super) fn splice_conditional_templates(
    anchor_eid: i64,
    cond_tpl_map: &mut FxHashMap<i64, Vec<i64>>,
    sec_eids: &mut Vec<i64>,
    pid_offsets: &mut Vec<IonValue>,
    location_entries: &mut Vec<IonValue>,
    next_loc_pid: &mut i64,
    cur_pid: &mut i64,
) {
    if let Some(tpl_eids) = cond_tpl_map.remove(&anchor_eid) {
        for tpl_eid in tpl_eids {
            sec_eids.push(tpl_eid);
            pid_offsets.push(IonValue::Struct(vec![
                (184, IonValue::Int(*cur_pid as i128)),
                (185, IonValue::Int(tpl_eid as i128)),
            ]));
            advance_locations(location_entries, next_loc_pid, *cur_pid, tpl_eid, 1);
            *cur_pid += 1;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn serialize_table_nodes<FS, FA, FC, FE>(
    eid: i64,
    caption: Option<Box<TextBlock>>,
    border_collapse: bool,
    metrics: TableMetrics,
    header_eid: Option<i64>,
    header_rows: Vec<TableRowData>,
    body_eid: Option<i64>,
    body_rows: Vec<TableRowData>,
    style: &StyleKey,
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
    out_nodes: &mut Vec<IonValue>,
) where
    FS: FnMut(&mut SymbolTable, &StyleKey) -> u32,
    FA: FnMut(&mut SymbolTable, &str) -> Option<u32>,
    FC: FnMut(&mut SymbolTable, String) -> IonValue,
    FE: FnMut() -> i64,
{
    *has_tables = true;
    // Emit table caption ($615: $453 caption) immediately above table if present
    if let Some(cap) = caption {
        let cap_style_sid = intern_style(symtab, &cap.style);
        let char_count = cap.text.chars().count().max(1) as i64;
        let sidecar_text = pid_runs.is_some().then(|| cap.text.clone());
        let cap_ref = intern_content(symtab, cap.text);
        let cap_events = build_style_events(
            &cap.spans,
            symtab,
            intern_style,
            intern_anchor,
            ruby_frag_sid,
            ruby_text_style_sid,
            ruby_entries,
            alloc_extra_eid,
        );
        let mut cfields = vec![
            (155, IonValue::Int(cap.eid as i128)),
            (157, IonValue::Symbol(cap_style_sid)),
            (615, IonValue::Symbol(453)),
            (159, IonValue::Symbol(269)),
        ];
        if !cap_events.is_empty() {
            cfields.push((142, IonValue::List(cap_events)));
        }
        cfields.push((145, cap_ref));
        out_nodes.push(IonValue::Struct(cfields));

        splice_conditional_templates(
            cap.eid,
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
        sec_eids.push(cap.eid);
        pid_offsets.push(IonValue::Struct(vec![
            (184, IonValue::Int(*cur_pid as i128)),
            (185, IonValue::Int(cap.eid as i128)),
        ]));
        advance_locations(
            location_entries,
            next_loc_pid,
            *cur_pid,
            cap.eid,
            char_count,
        );
        *cur_pid += char_count;
    }

    let table_style_sid = intern_style(symtab, style);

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

    let mut table_parts = Vec::new();
    let groups: [(Option<i64>, u32, Vec<TableRowData>); 2] =
        [(header_eid, 151, header_rows), (body_eid, 454, body_rows)];
    for (group_eid_opt, group_type, rows) in groups {
        let Some(group_eid) = group_eid_opt else {
            continue;
        };
        splice_conditional_templates(
            group_eid,
            cond_tpl_map,
            sec_eids,
            pid_offsets,
            location_entries,
            next_loc_pid,
            cur_pid,
        );
        sec_eids.push(group_eid);
        pid_offsets.push(IonValue::Struct(vec![
            (184, IonValue::Int(*cur_pid as i128)),
            (185, IonValue::Int(group_eid as i128)),
        ]));
        *cur_pid += 1;

        let mut row_nodes = Vec::with_capacity(rows.len());
        for row in rows {
            splice_conditional_templates(
                row.row_eid,
                cond_tpl_map,
                sec_eids,
                pid_offsets,
                location_entries,
                next_loc_pid,
                cur_pid,
            );
            sec_eids.push(row.row_eid);
            pid_offsets.push(IonValue::Struct(vec![
                (184, IonValue::Int(*cur_pid as i128)),
                (185, IonValue::Int(row.row_eid as i128)),
            ]));
            *cur_pid += 1;

            let mut cell_nodes = Vec::with_capacity(row.cells.len());
            for cell in row.cells {
                let cell_box_sid = intern_style(symtab, &cell.cell_style);
                splice_conditional_templates(
                    cell.cell_eid,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                );
                sec_eids.push(cell.cell_eid);
                pid_offsets.push(IonValue::Struct(vec![
                    (184, IonValue::Int(*cur_pid as i128)),
                    (185, IonValue::Int(cell.cell_eid as i128)),
                ]));
                advance_locations(location_entries, next_loc_pid, *cur_pid, cell.cell_eid, 1);
                *cur_pid += 1;

                let mut inner_nodes = Vec::new();
                if !cell.block.text.is_empty() {
                    let txt_style_sid = intern_style(symtab, &cell.block.style);
                    let char_count = cell.block.text.chars().count().max(1) as i64;
                    let sidecar_text = pid_runs.is_some().then(|| cell.block.text.clone());
                    let content_ref = intern_content(symtab, cell.block.text);
                    let events = build_style_events(
                        &cell.block.spans,
                        symtab,
                        intern_style,
                        intern_anchor,
                        ruby_frag_sid,
                        ruby_text_style_sid,
                        ruby_entries,
                        alloc_extra_eid,
                    );
                    let mut tfields = vec![
                        (155, IonValue::Int(cell.block.eid as i128)),
                        (157, IonValue::Symbol(txt_style_sid)),
                        (159, IonValue::Symbol(269)),
                    ];
                    if !events.is_empty() {
                        tfields.push((142, IonValue::List(events)));
                    }
                    tfields.push((145, content_ref));
                    inner_nodes.push(IonValue::Struct(tfields));

                    splice_conditional_templates(
                        cell.block.eid,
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
                    sec_eids.push(cell.block.eid);
                    pid_offsets.push(IonValue::Struct(vec![
                        (184, IonValue::Int(*cur_pid as i128)),
                        (185, IonValue::Int(cell.block.eid as i128)),
                    ]));
                    advance_locations(
                        location_entries,
                        next_loc_pid,
                        *cur_pid,
                        cell.block.eid,
                        char_count,
                    );
                    *cur_pid += char_count;
                }
                let _ = (cell.is_header, cell.colspan, cell.rowspan);
                let mut cfields = vec![
                    (155, IonValue::Int(cell.cell_eid as i128)),
                    (157, IonValue::Symbol(cell_box_sid)),
                    (159, IonValue::Symbol(269)),
                ];
                if !inner_nodes.is_empty() {
                    cfields.push((146, IonValue::List(inner_nodes)));
                }
                cell_nodes.push(IonValue::Struct(cfields));
            }
            row_nodes.push(IonValue::Struct(vec![
                (155, IonValue::Int(row.row_eid as i128)),
                (159, IonValue::Symbol(279)),
                (146, IonValue::List(cell_nodes)),
            ]));
        }
        table_parts.push(IonValue::Struct(vec![
            (155, IonValue::Int(group_eid as i128)),
            (159, IonValue::Symbol(group_type)),
            (146, IonValue::List(row_nodes)),
        ]));
    }

    let mut tbl_fields = vec![
        (155, IonValue::Int(eid as i128)),
        (
            629,
            IonValue::List(vec![IonValue::Symbol(581), IonValue::Symbol(326)]),
        ),
        (630, IonValue::Symbol(632)),
        (150, IonValue::Bool(border_collapse)),
        (
            456,
            IonValue::Struct(vec![
                (307, IonValue::dec_from_f64(0.9)),
                (306, IonValue::Symbol(318)),
            ]),
        ),
        (
            457,
            IonValue::Struct(vec![
                (307, IonValue::dec_from_f64(0.9)),
                (306, IonValue::Symbol(318)),
            ]),
        ),
        (821, metrics.to_ion()),
        (157, IonValue::Symbol(table_style_sid)),
        (159, IonValue::Symbol(278)),
        (146, IonValue::List(table_parts)),
    ];
    if metrics.is_large_table() {
        tbl_fields.push((684, IonValue::Symbol(441)));
    }
    out_nodes.push(IonValue::Struct(tbl_fields));
}
