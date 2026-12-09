use super::ion_story::serialize_story_items;
use super::style_key::StyleKey;
use super::types::{ChapterSection, StoryItem};
use crate::kfx_extras::{
    build_illustrated_body_style, build_illustrated_full_bleed_template,
    build_illustrated_range_condition, build_illustrated_template_style,
    build_plain_storyline_template,
};
use kt_ion::{IonValue, SymbolTable};
use kt_kfx::kfx::{EntityPayload, KfxEntity};
use kt_sidecars::PidTextRun;
use rustc_hash::FxHashMap;

pub(super) struct SectionEmitState {
    pub(super) has_tables: bool,
    pub(super) section_sids: Vec<u32>,
    pub(super) pos_map_entries: Vec<IonValue>,
    pub(super) pid_offsets: Vec<IonValue>,
    pub(super) location_entries: Vec<IonValue>,
    pub(super) semantic_groups: Vec<IonValue>,
    pub(super) illustrated_anchor_defs: Vec<(u32, IonValue)>,
    pub(super) illustrated_style_defs: Vec<(u32, IonValue)>,
    illustrated_style_by_res: FxHashMap<u32, u32>,
    illustrated_body_style_sid: Option<u32>,
    pub(super) has_conditional_illustrated: bool,
    pub(super) cur_pid: i64,
    pub(super) max_section_pid_count: i64,
    next_loc_pid: i64,
    pub(super) pid_runs: Vec<PidTextRun>,
}

impl SectionEmitState {
    pub(super) fn new(section_count: usize) -> Self {
        Self {
            has_tables: false,
            section_sids: Vec::with_capacity(section_count),
            pos_map_entries: Vec::with_capacity(section_count),
            pid_offsets: Vec::new(),
            location_entries: Vec::new(),
            semantic_groups: Vec::new(),
            illustrated_anchor_defs: Vec::new(),
            illustrated_style_defs: Vec::new(),
            illustrated_style_by_res: FxHashMap::default(),
            illustrated_body_style_sid: None,
            has_conditional_illustrated: false,
            cur_pid: 0,
            max_section_pid_count: 0,
            next_loc_pid: 0,
            pid_runs: Vec::new(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_sections<FS, FA, FC, FE>(
    sections: Vec<ChapterSection>,
    doc_writing_mode_sid: u32,
    res_sid_map: &FxHashMap<String, u32>,
    path_bundle_sid: Option<u32>,
    ruby_frag_sid: Option<u32>,
    ruby_text_style_sid: Option<u32>,
    collect_pid_runs: bool,
    symtab: &mut SymbolTable,
    entities: &mut Vec<KfxEntity>,
    dependencies: &mut Vec<IonValue>,
    ruby_entries: &mut Vec<IonValue>,
    intern_style: &mut FS,
    intern_anchor: &mut FA,
    intern_content: &mut FC,
    alloc_extra_eid: &mut FE,
    st: &mut SectionEmitState,
) where
    FS: FnMut(&mut SymbolTable, &StyleKey) -> u32,
    FA: FnMut(&mut SymbolTable, &str) -> Option<u32>,
    FC: FnMut(&mut SymbolTable, String) -> IonValue,
    FE: FnMut() -> i64,
{
    for mut section in sections {
        let sec_sid = symtab.intern(&section.sec_name);
        let story_sid = symtab.intern(&section.story_name);
        let ad_sid = symtab.intern(&format!("{}-ad", section.sec_name));
        st.section_sids.push(sec_sid);

        // When a chapter explicitly overrides `writing-mode` on `<body>` relative to the book's
        // document-level `$538` writing mode, attach `$560` on BOTH the section `$141` page template
        // and a top-level `$270` wrapper container.
        let sec_wm_override_sid = if section.cover_dims.is_none()
            && let Some(sec_wm) = section.body_writing_mode_sid
            && sec_wm != doc_writing_mode_sid
        {
            let mut wm_style = StyleKey {
                font_size_milli: 1000,
                line_height_milli: 1000,
                ..Default::default()
            };
            {
                let r = wm_style.rich_mut();
                r.writing_mode_sid = Some(sec_wm);
                if sec_wm == 557 {
                    r.direction_sid = Some(376);
                }
            }
            let wm_style_sid = intern_style(symtab, &wm_style);
            if !section.items.is_empty() {
                let inner_items = std::mem::take(&mut section.items);
                section.items = vec![StoryItem::Container {
                    eid: alloc_extra_eid(),
                    style: wm_style,
                    is_sidebar: false,
                    footnote_role: None,
                    items: inner_items,
                }];
            }
            Some(wm_style_sid)
        } else {
            None
        };

        let mut cond_tpl_map: FxHashMap<i64, Vec<i64>> = FxHashMap::default();
        let mut initial_tpl_eids: Vec<i64> = Vec::new();

        let page_templates = if let Some((w, h)) = section.cover_dims {
            initial_tpl_eids.push(section.template_eid);
            vec![IonValue::Struct(vec![
                (155, IonValue::Int(section.template_eid as i128)),
                (176, IonValue::Symbol(story_sid)),
                (66, IonValue::Int(w as i128)),
                (67, IonValue::Int(h as i128)),
                (156, IonValue::Symbol(326)),
                (140, IonValue::Symbol(320)),
                (159, IonValue::Symbol(270)),
            ])]
        } else {
            let mut valid_trigs: Vec<(i64, u32)> = Vec::new();
            for t in &section.illustrated_triggers {
                if let Some(&res_sid) = res_sid_map.get(&t.res_name) {
                    if let Some(last) = valid_trigs.last_mut()
                        && last.0 == t.anchor_eid
                    {
                        last.1 = res_sid;
                    } else {
                        valid_trigs.push((t.anchor_eid, res_sid));
                    }
                }
            }
            if valid_trigs.is_empty() {
                initial_tpl_eids.push(section.template_eid);
                let mut tpl = build_plain_storyline_template(section.template_eid, story_sid, None);
                if let Some(wm_sid) = sec_wm_override_sid
                    && let IonValue::Struct(ref mut fields) = tpl
                {
                    fields.push((157, IonValue::Symbol(wm_sid)));
                }
                vec![tpl]
            } else {
                let il_body_style_sid = *st.illustrated_body_style_sid.get_or_insert_with(|| {
                    let sid = symtab.intern("s_il_body");
                    st.illustrated_style_defs
                        .push((sid, build_illustrated_body_style(sid)));
                    sid
                });
                let mut intern_il_style = |res_sid: u32, symtab: &mut SymbolTable| -> u32 {
                    if let Some(&sid) = st.illustrated_style_by_res.get(&res_sid) {
                        return sid;
                    }
                    let idx = st.illustrated_style_by_res.len();
                    let sid = symtab.intern(&format!("s_il_{idx}"));
                    st.illustrated_style_defs
                        .push((sid, build_illustrated_template_style(sid, res_sid)));
                    st.illustrated_style_by_res.insert(res_sid, sid);
                    sid
                };
                let first_item_eid = section.items.first().map(StoryItem::eid);
                let starts_at_first = first_item_eid == Some(valid_trigs[0].0);

                if valid_trigs.len() == 1 && starts_at_first {
                    let il_style_sid = intern_il_style(valid_trigs[0].1, symtab);
                    let story_tpl_eid = alloc_extra_eid();
                    initial_tpl_eids.push(section.template_eid);
                    initial_tpl_eids.push(story_tpl_eid);
                    vec![build_illustrated_full_bleed_template(
                        section.template_eid,
                        story_tpl_eid,
                        il_style_sid,
                        il_body_style_sid,
                        story_sid,
                        None,
                    )]
                } else {
                    st.has_conditional_illustrated = true;
                    let mut anchor_sids: Vec<u32> = Vec::with_capacity(valid_trigs.len());
                    for &(anchor_eid, _) in &valid_trigs {
                        let anc_name = format!("a_il_{}", st.illustrated_anchor_defs.len());
                        let anc_sid = symtab.intern(&anc_name);
                        st.illustrated_anchor_defs.push((
                            anc_sid,
                            IonValue::Struct(vec![
                                (180, IonValue::Symbol(anc_sid)),
                                (
                                    183,
                                    IonValue::Struct(vec![(
                                        155,
                                        IonValue::Int(anchor_eid as i128),
                                    )]),
                                ),
                            ]),
                        ));
                        anchor_sids.push(anc_sid);
                    }
                    let mut tpls: Vec<IonValue> = Vec::with_capacity(valid_trigs.len() + 1);
                    if !starts_at_first {
                        let pre_eid = alloc_extra_eid();
                        initial_tpl_eids.push(pre_eid);
                        tpls.push(build_plain_storyline_template(
                            pre_eid,
                            story_sid,
                            Some(build_illustrated_range_condition(anchor_sids[0])),
                        ));
                    }
                    for (idx, &(anchor_eid, res_sid)) in valid_trigs.iter().enumerate() {
                        let is_last = idx + 1 == valid_trigs.len();
                        let il_style_sid = intern_il_style(res_sid, symtab);
                        let outer_eid = if is_last {
                            section.template_eid
                        } else {
                            alloc_extra_eid()
                        };
                        let inner_eid = alloc_extra_eid();
                        let cond = if is_last {
                            None
                        } else {
                            Some(build_illustrated_range_condition(anchor_sids[idx + 1]))
                        };
                        tpls.push(build_illustrated_full_bleed_template(
                            outer_eid,
                            inner_eid,
                            il_style_sid,
                            il_body_style_sid,
                            story_sid,
                            cond,
                        ));
                        if idx == 0 && starts_at_first {
                            initial_tpl_eids.push(outer_eid);
                            initial_tpl_eids.push(inner_eid);
                        } else {
                            let entry = cond_tpl_map.entry(anchor_eid).or_default();
                            entry.push(outer_eid);
                            entry.push(inner_eid);
                        }
                    }
                    tpls
                }
            }
        };

        entities.push(KfxEntity {
            ftype: 260,
            fid: Some(sec_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (174, IonValue::Symbol(sec_sid)),
                (141, IonValue::List(page_templates)),
            ])),
        });
        entities.push(KfxEntity {
            ftype: 597,
            fid: Some(ad_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (598, IonValue::Symbol(ad_sid)),
                (
                    258,
                    IonValue::List(vec![IonValue::Struct(vec![
                        (492, IonValue::String("IS_TARGET_SECTION".into())),
                        (307, IonValue::Bool(true)),
                    ])]),
                ),
            ])),
        });

        let sec_start_pid = st.cur_pid;
        let mut sec_eids: Vec<i64> = Vec::with_capacity(initial_tpl_eids.len() + 16);
        for &tpl_eid in &initial_tpl_eids {
            sec_eids.push(tpl_eid);
            st.pid_offsets.push(IonValue::Struct(vec![
                (184, IonValue::Int(st.cur_pid as i128)),
                (185, IonValue::Int(tpl_eid as i128)),
            ]));
            if section.cover_dims.is_none() && st.cur_pid >= st.next_loc_pid {
                st.location_entries.push(IonValue::Struct(vec![
                    (155, IonValue::Int(tpl_eid as i128)),
                    (143, IonValue::Int(0)),
                ]));
                st.next_loc_pid = st.cur_pid + 128;
            }
            st.cur_pid += 1;
        }

        let mut story_nodes = Vec::with_capacity(section.items.len());
        serialize_story_items(
            section.items,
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
            &mut st.has_tables,
            &mut cond_tpl_map,
            &mut sec_eids,
            &mut st.pid_offsets,
            &mut st.location_entries,
            &mut st.next_loc_pid,
            &mut st.cur_pid,
            collect_pid_runs.then_some(&mut st.pid_runs),
            Some(&mut st.semantic_groups),
            &mut story_nodes,
        );

        st.max_section_pid_count = st.max_section_pid_count.max(st.cur_pid - sec_start_pid);

        entities.push(KfxEntity {
            ftype: 259,
            fid: Some(story_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (176, IonValue::Symbol(story_sid)),
                (146, IonValue::List(story_nodes)),
            ])),
        });

        st.pos_map_entries.push(IonValue::Struct(vec![
            (
                181,
                IonValue::List(
                    sec_eids
                        .into_iter()
                        .map(|e| IonValue::Int(e as i128))
                        .collect(),
                ),
            ),
            (174, IonValue::Symbol(sec_sid)),
        ]));

        let sec_res_sids: Vec<IonValue> = section
            .used_resources
            .iter()
            .filter_map(|r| res_sid_map.get(r).copied().map(IonValue::Symbol))
            .collect();
        if !sec_res_sids.is_empty() {
            dependencies.push(IonValue::Struct(vec![
                (155, IonValue::Symbol(sec_sid)),
                (254, IonValue::List(sec_res_sids)),
            ]));
        }
    }
}
