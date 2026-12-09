use super::{
    ComicBuildCtx, SectionPlan,
    page_nodes::{PageNodeInputs, build_page_nodes},
};
use crate::{
    dual_reading::SwitchMapping,
    kfx::{EntityPayload, KfxEntity},
};
use kt_core::{progress::ProgressThrottler, settings::ComicPanelMode};
use kt_ion::{IonValue, SID_NAME};

pub(super) struct SectionBuildOutput {
    pub(super) fixed_section_sids: Vec<u32>,
    pub(super) reflow_section_sids: Vec<u32>,
    pub(super) switch_mappings: Vec<SwitchMapping>,
    pub(super) positions: Vec<IonValue>,
    pub(super) offsets: Vec<IonValue>,
    pub(super) locations: Vec<IonValue>,
    pub(super) page_list_targets: Vec<i64>,
    pub(super) page_first_eids: Vec<i64>,
    pub(super) section_first_eids: Vec<(usize, i64)>,
    pub(super) emitted_content_fragment: bool,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_all_sections<F>(
    ctx: &mut ComicBuildCtx,
    inputs: &PageNodeInputs<'_>,
    plans: &[SectionPlan],
    has_dual_reading_order: bool,
    popup_content_sid: Option<u32>,
    reflow_text_style_sid: Option<u32>,
    layout_start: f32,
    layout_span: f32,
    progress: &mut F,
) -> SectionBuildOutput
where
    F: FnMut(&str, f32),
{
    let total_pages = inputs.pages.len();
    let mut fixed_section_sids: Vec<u32> = Vec::with_capacity(plans.len());
    let mut reflow_section_sids: Vec<u32> = Vec::new();
    let mut switch_mappings: Vec<SwitchMapping> = Vec::new();
    let mut fixed_section_records: Vec<(u32, Vec<(i64, i64)>)> = Vec::with_capacity(plans.len());
    let mut reflow_section_records: Vec<(u32, Vec<(i64, i64)>)> = Vec::new();
    let mut reflow_locations: Vec<IonValue> = Vec::new();
    let mut fixed_locations: Vec<IonValue> = Vec::with_capacity(total_pages);
    let mut page_list_targets: Vec<i64> = Vec::with_capacity(total_pages);
    let mut reflow_first_eids: Vec<(usize, i64)> = Vec::new();
    let mut page_first_eids: Vec<i64> = vec![1000; total_pages];
    let mut section_first_eids: Vec<(usize, i64)> = Vec::with_capacity(plans.len());
    let mut popup_strings: Vec<String> = Vec::new();

    // Optional Switchable Dual Reading Order ($701/$702) reflowable text sections.
    // Emitted BEFORE fixed sections so EIDs and PIDs are strictly monotonically ascending across
    // `$169`, `$264`, `$265`, and `$550` (reflow `$351` comes first, fixed `$701` comes second).
    if has_dual_reading_order
        && let (Some(c_sid), Some(st_sid)) = (popup_content_sid, reflow_text_style_sid)
    {
        for (page_idx, ann) in inputs
            .options
            .page_annotations
            .iter()
            .take(total_pages)
            .enumerate()
        {
            let Some(ref text) = ann.reflow_text else {
                continue;
            };
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let r_sec_sid = ctx.symtab.intern(&format!("cr{page_idx}"));
            let r_story_sid = ctx.symtab.intern(&format!("lr{page_idx}"));
            let tpl_eid = ctx.alloc_eid();
            let txt_eid = ctx.alloc_eid();
            let str_idx = popup_strings.len() as i128;
            popup_strings.push(trimmed.to_owned());

            ctx.entities.push(KfxEntity {
                ftype: 260,
                fid: Some(r_sec_sid),
                payload: EntityPayload::Ion(IonValue::Struct(vec![
                    (174, IonValue::Symbol(r_sec_sid)),
                    (
                        141,
                        IonValue::List(vec![IonValue::Struct(vec![
                            (155, IonValue::Int(tpl_eid as i128)),
                            (176, IonValue::Symbol(r_story_sid)),
                            (159, IonValue::Symbol(269)),
                        ])]),
                    ),
                ])),
            });
            ctx.entities.push(KfxEntity {
                ftype: 259,
                fid: Some(r_story_sid),
                payload: EntityPayload::Ion(IonValue::Struct(vec![
                    (176, IonValue::Symbol(r_story_sid)),
                    (
                        146,
                        IonValue::List(vec![IonValue::Struct(vec![
                            (155, IonValue::Int(txt_eid as i128)),
                            (157, IonValue::Symbol(st_sid)),
                            (159, IonValue::Symbol(269)),
                            (
                                145,
                                IonValue::Struct(vec![
                                    (SID_NAME, IonValue::Symbol(c_sid)),
                                    (403, IonValue::Int(str_idx)),
                                ]),
                            ),
                        ])]),
                    ),
                ])),
            });
            reflow_section_sids.push(r_sec_sid);
            ctx.contains.push(IonValue::Symbol(r_sec_sid));
            ctx.contains.push(IonValue::Symbol(r_story_sid));

            let char_count = trimmed.chars().count().max(1) as i64;
            reflow_section_records.push((r_sec_sid, vec![(tpl_eid, 1), (txt_eid, char_count)]));
            reflow_locations.push(IonValue::Struct(vec![
                (155, IonValue::Int(tpl_eid as i128)),
                (143, IonValue::Int(0)),
            ]));
            reflow_first_eids.push((page_idx, tpl_eid));
        }
    }

    // Build $260 sections & $259 storylines according to SectionPlan:
    // - `Single { is_dps: false }`: exact Amazon/Death-Note single page (`$156: $326 scale_fit`, `$140: $320 center`).
    // - `Single { is_dps: true }`: Amazon Connected Page Spread (`$156: $323 vertical`, `$656: true`, `$655: 2`,
    //    no `$66`/`$67`/`$140` on PT, 1 `$156: $326 scale_fit` child in storyline).
    // - `FacingPair { first_idx, second_idx }`: Amazon Facing Page (`$156: $438 facing_page`, no `$66`/`$67`/`$140`
    //    on PT, EXACTLY TWO `$156: $326 scale_fit` children in storyline, both child EIDs in `$550` locations).
    let total_plans = plans.len().max(1);
    let mut layout_throttler = ProgressThrottler::default_cadence();
    let append_template_hints = |fields: &mut Vec<(u32, IonValue)>, use_virtual: bool| {
        if use_virtual {
            fields.push((434, IonValue::Symbol(441)));
        }
        if inputs.options.auto_contrast {
            fields.push((668, IonValue::Symbol(441)));
        }
    };
    let page_uses_virtual = |page_idx: usize| -> bool {
        let has_explicit_popups = inputs
            .options
            .page_annotations
            .get(page_idx)
            .is_some_and(|a| !a.popups.is_empty());
        if !inputs.derived[page_idx].panels.is_empty() || has_explicit_popups {
            return false;
        }
        inputs.options.panel_mode == ComicPanelMode::VirtualPanels
            || inputs.options.panel_mode == ComicPanelMode::GuidedView
    };

    for (sec_idx, plan) in plans.iter().enumerate() {
        let sec_sid = ctx.symtab.intern(&format!("c{sec_idx}"));
        let story_sid = ctx.symtab.intern(&format!("l{sec_idx}"));
        fixed_section_sids.push(sec_sid);

        let mut sec_eid_lens: Vec<(i64, i64)> = Vec::new();
        let mut sec_res_deps: Vec<IonValue> = Vec::new();
        let mut sec_opt_deps: Vec<IonValue> = Vec::new();
        let mut page_templates: Vec<IonValue> = Vec::new();
        let mut story_items: Vec<IonValue> = Vec::new();

        match *plan {
            SectionPlan::Single {
                page_idx,
                is_dps: false,
            } => {
                let tpl_eid = ctx.alloc_eid();
                section_first_eids.push((page_idx, tpl_eid));
                page_first_eids[page_idx] = tpl_eid;
                sec_eid_lens.push((tpl_eid, 1));
                let w = inputs.pages[page_idx].width as i128;
                let h = inputs.pages[page_idx].height as i128;

                let mut tpl = vec![
                    (155, IonValue::Int(tpl_eid as i128)),
                    (176, IonValue::Symbol(story_sid)),
                    (66, IonValue::Int(w)),
                    (67, IonValue::Int(h)),
                    (156, IonValue::Symbol(326)), // scale_fit
                    (140, IonValue::Symbol(320)), // center
                    (159, IonValue::Symbol(270)),
                ];
                append_template_hints(&mut tpl, page_uses_virtual(page_idx));
                page_templates.push(IonValue::Struct(tpl));

                let nodes = build_page_nodes(
                    ctx,
                    inputs,
                    page_idx,
                    &mut sec_eid_lens,
                    &mut sec_res_deps,
                    &mut sec_opt_deps,
                );
                story_items.extend(nodes);
                fixed_locations.push(IonValue::Struct(vec![
                    (155, IonValue::Int(tpl_eid as i128)),
                    (143, IonValue::Int(0)),
                ]));
                page_list_targets.push(tpl_eid);
            }
            SectionPlan::Single {
                page_idx,
                is_dps: true,
            } => {
                let tpl_eid = ctx.alloc_eid();
                let page_box_eid = ctx.alloc_eid();
                section_first_eids.push((page_idx, page_box_eid));
                page_first_eids[page_idx] = page_box_eid;
                sec_eid_lens.push((tpl_eid, 1));
                sec_eid_lens.push((page_box_eid, 1));
                let w = inputs.pages[page_idx].width as i128;
                let h = inputs.pages[page_idx].height as i128;

                let mut tpl = vec![
                    (155, IonValue::Int(tpl_eid as i128)),
                    (176, IonValue::Symbol(story_sid)),
                    (156, IonValue::Symbol(323)), // vertical (Amazon Connected Page Spread)
                    (159, IonValue::Symbol(270)),
                    (656, IonValue::Bool(true)), // yj.enable_connected_dps
                    (655, IonValue::Int(2)),     // yj.connected_pagination
                ];
                append_template_hints(&mut tpl, page_uses_virtual(page_idx));
                page_templates.push(IonValue::Struct(tpl));

                let nodes = build_page_nodes(
                    ctx,
                    inputs,
                    page_idx,
                    &mut sec_eid_lens,
                    &mut sec_res_deps,
                    &mut sec_opt_deps,
                );
                story_items.push(IonValue::Struct(vec![
                    (155, IonValue::Int(page_box_eid as i128)),
                    (66, IonValue::Int(w)),
                    (67, IonValue::Int(h)),
                    (156, IonValue::Symbol(326)), // scale_fit
                    (140, IonValue::Symbol(320)), // center
                    (159, IonValue::Symbol(270)),
                    (146, IonValue::List(nodes)),
                ]));
                fixed_locations.push(IonValue::Struct(vec![
                    (155, IonValue::Int(page_box_eid as i128)),
                    (143, IonValue::Int(0)),
                ]));
                page_list_targets.push(page_box_eid);
            }
            SectionPlan::FacingPair {
                first_idx,
                second_idx,
            } => {
                let tpl_eid = ctx.alloc_eid();
                sec_eid_lens.push((tpl_eid, 1));

                let mut tpl = vec![
                    (155, IonValue::Int(tpl_eid as i128)),
                    (176, IonValue::Symbol(story_sid)),
                    (156, IonValue::Symbol(438)), // facing_page
                    (159, IonValue::Symbol(270)),
                ];
                append_template_hints(
                    &mut tpl,
                    page_uses_virtual(first_idx) || page_uses_virtual(second_idx),
                );
                page_templates.push(IonValue::Struct(tpl));

                for &p_idx in &[first_idx, second_idx] {
                    let page_box_eid = ctx.alloc_eid();
                    if p_idx == first_idx {
                        section_first_eids.push((first_idx, page_box_eid));
                    }
                    page_first_eids[p_idx] = page_box_eid;
                    sec_eid_lens.push((page_box_eid, 1));
                    let w = inputs.pages[p_idx].width as i128;
                    let h = inputs.pages[p_idx].height as i128;

                    let nodes = build_page_nodes(
                        ctx,
                        inputs,
                        p_idx,
                        &mut sec_eid_lens,
                        &mut sec_res_deps,
                        &mut sec_opt_deps,
                    );
                    story_items.push(IonValue::Struct(vec![
                        (155, IonValue::Int(page_box_eid as i128)),
                        (66, IonValue::Int(w)),
                        (67, IonValue::Int(h)),
                        (156, IonValue::Symbol(326)), // scale_fit
                        (140, IonValue::Symbol(320)), // center
                        (159, IonValue::Symbol(270)),
                        (146, IonValue::List(nodes)),
                    ]));
                    fixed_locations.push(IonValue::Struct(vec![
                        (155, IonValue::Int(page_box_eid as i128)),
                        (143, IonValue::Int(0)),
                    ]));
                    page_list_targets.push(page_box_eid);
                }
            }
        }

        // Emit $260 section & $259 storyline
        ctx.entities.push(KfxEntity {
            ftype: 260,
            fid: Some(sec_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (174, IonValue::Symbol(sec_sid)),
                (141, IonValue::List(page_templates)),
            ])),
        });
        ctx.contains.push(IonValue::Symbol(sec_sid));
        if !story_items.is_empty() {
            ctx.entities.push(KfxEntity {
                ftype: 259,
                fid: Some(story_sid),
                payload: EntityPayload::Ion(IonValue::Struct(vec![
                    (176, IonValue::Symbol(story_sid)),
                    (146, IonValue::List(story_items)),
                ])),
            });
            ctx.contains.push(IonValue::Symbol(story_sid));
        }
        if !sec_res_deps.is_empty() {
            ctx.dependencies.push(IonValue::Struct(vec![
                (155, IonValue::Symbol(sec_sid)),
                (254, IonValue::List(sec_res_deps)),
            ]));
        }
        if !sec_opt_deps.is_empty() {
            ctx.dependencies.push(IonValue::Struct(vec![
                (155, IonValue::Symbol(sec_sid)),
                (255, IonValue::List(sec_opt_deps)),
            ]));
        }
        fixed_section_records.push((sec_sid, sec_eid_lens));
        let done_plans = sec_idx + 1;
        if layout_throttler.should_emit_strided(done_plans, total_plans, 8) {
            progress(
                &format!(
                    "Building the comic · building layouts & navigation ({done_plans} of {total_plans})"
                ),
                layout_start + layout_span * (done_plans as f32 / total_plans as f32),
            );
        }
    }

    for (page_idx, reflow_tpl_eid) in reflow_first_eids {
        if let Some(&fixed_eid) = page_first_eids.get(page_idx) {
            switch_mappings.push(SwitchMapping {
                fixed_section_eid: fixed_eid,
                reflow_section_eid: reflow_tpl_eid,
            });
        }
    }

    // Assemble `$550 location_map` in exact `$169` / `$264` / `$265` reading order
    let locations: Vec<IonValue> = reflow_locations
        .into_iter()
        .chain(fixed_locations)
        .collect();

    // Build $264 position_map & $265 position_id_map in exact $169 reading order
    let mut positions: Vec<IonValue> =
        Vec::with_capacity(reflow_section_records.len() + fixed_section_records.len());
    let mut offsets: Vec<IonValue> = Vec::with_capacity(total_pages * 6 + 1);
    let mut cur_pid: i64 = 0;
    for (sec_sid, eid_lens) in reflow_section_records
        .into_iter()
        .chain(fixed_section_records)
    {
        let mut eids = Vec::with_capacity(eid_lens.len());
        for (eid, pid_len) in eid_lens {
            eids.push(IonValue::Int(eid as i128));
            offsets.push(IonValue::Struct(vec![
                (184, IonValue::Int(cur_pid as i128)),
                (185, IonValue::Int(eid as i128)),
            ]));
            cur_pid += pid_len.max(1);
        }
        positions.push(IonValue::Struct(vec![
            (181, IonValue::List(eids)),
            (174, IonValue::Symbol(sec_sid)),
        ]));
    }
    offsets.push(IonValue::Struct(vec![
        (184, IonValue::Int(cur_pid as i128)),
        (185, IonValue::Int(0)),
    ]));

    // Emit $145 content fragment if any text popups or dual-reading text strings were collected
    let emitted_content_fragment = !popup_strings.is_empty();
    if let Some(c_sid) = popup_content_sid
        && emitted_content_fragment
    {
        ctx.entities.push(KfxEntity {
            ftype: 145,
            fid: Some(c_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (SID_NAME, IonValue::Symbol(c_sid)),
                (
                    146,
                    IonValue::List(popup_strings.into_iter().map(IonValue::String).collect()),
                ),
            ])),
        });
        ctx.contains.push(IonValue::Symbol(c_sid));
    }

    SectionBuildOutput {
        fixed_section_sids,
        reflow_section_sids,
        switch_mappings,
        positions,
        offsets,
        locations,
        page_list_targets,
        page_first_eids,
        section_first_eids,
        emitted_content_fragment,
    }
}
