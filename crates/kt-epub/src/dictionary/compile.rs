use super::{
    DictionaryData, DictionaryEntry, MAX_CONTENT_FRAGMENT_BYTES,
    container::{DictionaryContainerArgs, finalize_dictionary_container},
};
use anyhow::{Result, bail};
use kt_core::progress::ProgressThrottler;
use kt_ion::{IonValue, SID_NAME, SymbolTable};
use kt_kfx::kfx::{EntityPayload, KfxEntity, ValidationSummary, make_container_id};
use std::{collections::BTreeMap, path::Path};
use uuid::Uuid;

/// Compile a `DictionaryData` model directly into a native Kindle KFX Dictionary (`$697 yj.dictionary`,
/// `is_dictionary: true`, `yj_dictionary` v1/v2, `$611` + per-section `$609` position maps,
/// `yj.dictionary.term` lookup entries, and `$597` `dictionary_rules`).
#[allow(clippy::too_many_arguments)]
pub fn compile_dictionary_to_kfx<F>(
    dict: &DictionaryData,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    mut progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    if dict.entries.is_empty() {
        bail!("Dictionary contains no headword entries.");
    }
    let entry_count = dict.entries.len();
    progress(
        &format!("Sorting {entry_count} dictionary headwords & inflection index"),
        0.10,
    );
    let mut sorted = dict.entries.clone();
    sorted.sort_by(|a, b| a.sort_key.cmp(&b.sort_key));

    let first_head_word = sorted[0].headword.clone();

    // Group alphabetically by leading uppercase letter for fast Kindle lookup sections
    let mut groups: BTreeMap<char, Vec<&DictionaryEntry>> = BTreeMap::new();
    for entry in &sorted {
        let key_ch = entry
            .headword
            .chars()
            .next()
            .map(|c| c.to_ascii_uppercase())
            .filter(|c| c.is_alphanumeric())
            .unwrap_or('#');
        groups.entry(key_ch).or_default().push(entry);
    }

    let id_uuid = Uuid::parse_str(identity).unwrap_or_else(|_| Uuid::new_v4());
    let synthetic_id = id_uuid.simple().to_string().to_uppercase();
    let real_asin = asin.and_then(kt_metadata::normalize_asin);
    let (effective_id, cde_content_type) = match real_asin {
        Some(real) => (real, "EBOK"),
        None => (synthetic_id, "PDOC"),
    };
    let container_id = make_container_id(&format!("dict:{identity}"));

    let mut symtab = SymbolTable::new();
    let mut entities: Vec<KfxEntity> = Vec::new();
    let dict_rules_sid = symtab.intern("dictionary_rules");
    let head_style_sid = symtab.intern("s_headword");
    let def_style_sid = symtab.intern("s_definition");
    let nav_toc_sid = symtab.intern("nav_toc");
    let nav_lm_sid = symtab.intern("nav_landmarks");

    // Styles
    entities.push(KfxEntity {
        ftype: 157,
        fid: Some(head_style_sid),
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (173, IonValue::Symbol(head_style_sid)),
            (13, IonValue::Symbol(361)), // bold
            (
                16,
                IonValue::Struct(vec![
                    (307, IonValue::dec_from_f64(1.15)),
                    (306, IonValue::Symbol(505)),
                ]),
            ),
            (761, IonValue::List(vec![IonValue::Symbol(760)])),
        ])),
    });
    entities.push(KfxEntity {
        ftype: 157,
        fid: Some(def_style_sid),
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (173, IonValue::Symbol(def_style_sid)),
            (
                49,
                IonValue::Struct(vec![
                    (307, IonValue::dec_from_f64(0.5)),
                    (306, IonValue::Symbol(310)),
                ]),
            ),
        ])),
    });

    // $597 auxiliary_data (`dictionary_rules`) carrying standard Amazon dictionary metadata
    entities.push(KfxEntity {
        ftype: 597,
        fid: Some(dict_rules_sid),
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (598, IonValue::Symbol(dict_rules_sid)),
            (
                258,
                IonValue::List(vec![IonValue::Struct(vec![
                    (
                        492,
                        IonValue::String("yj.dictionary.first_head_word".into()),
                    ),
                    (307, IonValue::String(first_head_word)),
                ])]),
            ),
        ])),
    });

    let mut content_frags: Vec<(u32, Vec<String>)> = Vec::new();
    let mut cur_content_bytes: usize = 0;
    let mut push_content = |symtab: &mut SymbolTable, text: String| -> (u32, i128) {
        if content_frags.is_empty() || cur_content_bytes >= MAX_CONTENT_FRAGMENT_BYTES {
            let sid = symtab.intern(&format!("content_{}", content_frags.len() + 1));
            content_frags.push((sid, Vec::new()));
            cur_content_bytes = 0;
        }
        cur_content_bytes += text.len();
        let (sid, list) = content_frags.last_mut().expect("content_frags non-empty");
        let idx = list.len() as i128;
        list.push(text);
        (*sid, idx)
    };

    let mut section_sids: Vec<u32> = Vec::with_capacity(groups.len());
    let mut toc_units: Vec<IonValue> = Vec::with_capacity(groups.len());
    let mut pos_map: Vec<IonValue> = Vec::with_capacity(groups.len());
    let mut pid_offsets: Vec<(i64, i64)> = Vec::new();
    let mut locations: Vec<IonValue> = Vec::new();
    let mut next_loc_pid = 0i64;
    let mut cur_pid = 0i64;
    let mut next_eid = 1000i64;
    let mut first_section_eid = 1000i64;
    let mut max_section_pid_count = 0i64;

    let advance_locations = |locations: &mut Vec<IonValue>,
                             next_loc_pid: &mut i64,
                             start_pid: i64,
                             eid: i64,
                             span: i64| {
        let end_pid = start_pid + span;
        while *next_loc_pid < end_pid {
            let off = (*next_loc_pid - start_pid).max(0);
            locations.push(IonValue::Struct(vec![
                (155, IonValue::Int(eid as i128)),
                (143, IonValue::Int(off as i128)),
            ]));
            *next_loc_pid += 128;
        }
    };

    let total_groups = groups.len().max(1);
    let mut group_throttler = ProgressThrottler::default_cadence();
    for (g_idx, (letter, group_entries)) in groups.into_iter().enumerate() {
        let sec_name = format!("c{g_idx}");
        let sec_sid = symtab.intern(&sec_name);
        let story_sid = symtab.intern(&format!("l{g_idx}"));
        section_sids.push(sec_sid);

        let tpl_eid = next_eid;
        next_eid += 1;
        if g_idx == 0 {
            first_section_eid = tpl_eid;
        }

        let sec_start_pid = cur_pid;
        let mut sec_eids: Vec<IonValue> = Vec::with_capacity(group_entries.len() * 3 + 1);
        sec_eids.push(IonValue::Int(tpl_eid as i128));
        pid_offsets.push((cur_pid, tpl_eid));
        advance_locations(&mut locations, &mut next_loc_pid, cur_pid, tpl_eid, 1);
        cur_pid += 1;

        toc_units.push(IonValue::Annotated(
            vec![393],
            Box::new(IonValue::Struct(vec![
                (
                    241,
                    IonValue::Struct(vec![(244, IonValue::String(letter.to_string()))]),
                ),
                (
                    246,
                    IonValue::Struct(vec![
                        (155, IonValue::Int(tpl_eid as i128)),
                        (143, IonValue::Int(0)),
                    ]),
                ),
            ])),
        ));

        let mut story_nodes = Vec::with_capacity(group_entries.len() * 2);
        for entry in group_entries {
            let head_eid = next_eid;
            next_eid += 1;
            let def_eid = next_eid;
            next_eid += 1;

            let head_len = entry.headword.chars().count().max(1) as i64;
            let (head_content_sid, head_idx) = push_content(&mut symtab, entry.headword.clone());
            let def_text = if let Some(ref pos) = entry.part_of_speech {
                format!("({pos}) {}", entry.definition)
            } else {
                entry.definition.clone()
            };
            let def_len = def_text.chars().count().max(1) as i64;
            let (def_content_sid, def_idx) = push_content(&mut symtab, def_text);

            // Standard Amazon dictionary lookup terms (`yj.dictionary.term`) on the headword node
            let mut lookup_terms: Vec<String> = Vec::with_capacity(1 + entry.inflections.len());
            if !entry.headword.is_empty() {
                lookup_terms.push(entry.headword.clone());
            }
            for inf in &entry.inflections {
                let trimmed = inf.trim();
                if !trimmed.is_empty() && !lookup_terms.iter().any(|t| t == trimmed) {
                    lookup_terms.push(trimmed.to_owned());
                }
            }

            let mut head_fields = vec![
                (155, IonValue::Int(head_eid as i128)),
                (157, IonValue::Symbol(head_style_sid)),
                (159, IonValue::Symbol(269)),
                (
                    145,
                    IonValue::Struct(vec![
                        (SID_NAME, IonValue::Symbol(head_content_sid)),
                        (403, IonValue::Int(head_idx)),
                    ]),
                ),
            ];
            if !lookup_terms.is_empty() {
                let dict_term_sid = symtab.intern("yj.dictionary.term");
                head_fields.push((
                    dict_term_sid,
                    IonValue::List(lookup_terms.into_iter().map(IonValue::String).collect()),
                ));
            }
            story_nodes.push(IonValue::Struct(head_fields));
            story_nodes.push(IonValue::Struct(vec![
                (155, IonValue::Int(def_eid as i128)),
                (157, IonValue::Symbol(def_style_sid)),
                (159, IonValue::Symbol(269)),
                (
                    145,
                    IonValue::Struct(vec![
                        (SID_NAME, IonValue::Symbol(def_content_sid)),
                        (403, IonValue::Int(def_idx)),
                    ]),
                ),
            ]));

            sec_eids.push(IonValue::Int(head_eid as i128));
            pid_offsets.push((cur_pid, head_eid));
            advance_locations(
                &mut locations,
                &mut next_loc_pid,
                cur_pid,
                head_eid,
                head_len,
            );
            cur_pid += head_len;

            sec_eids.push(IonValue::Int(def_eid as i128));
            pid_offsets.push((cur_pid, def_eid));
            advance_locations(&mut locations, &mut next_loc_pid, cur_pid, def_eid, def_len);
            cur_pid += def_len;

            // Emit visible inflected forms line as plain styled text (no self-referencing $179 links)
            if !entry.inflections.is_empty() {
                let forms_text = entry
                    .inflections
                    .iter()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(", ");
                if !forms_text.is_empty() {
                    let form_eid = next_eid;
                    next_eid += 1;
                    let form_chars = forms_text.chars().count().max(1) as i64;
                    let (form_content_sid, form_idx) = push_content(&mut symtab, forms_text);
                    story_nodes.push(IonValue::Struct(vec![
                        (155, IonValue::Int(form_eid as i128)),
                        (157, IonValue::Symbol(def_style_sid)),
                        (159, IonValue::Symbol(269)),
                        (
                            145,
                            IonValue::Struct(vec![
                                (SID_NAME, IonValue::Symbol(form_content_sid)),
                                (403, IonValue::Int(form_idx)),
                            ]),
                        ),
                    ]));
                    sec_eids.push(IonValue::Int(form_eid as i128));
                    pid_offsets.push((cur_pid, form_eid));
                    advance_locations(
                        &mut locations,
                        &mut next_loc_pid,
                        cur_pid,
                        form_eid,
                        form_chars,
                    );
                    cur_pid += form_chars;
                }
            }
        }

        entities.push(KfxEntity {
            ftype: 260,
            fid: Some(sec_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (174, IonValue::Symbol(sec_sid)),
                (
                    141,
                    IonValue::List(vec![IonValue::Struct(vec![
                        (155, IonValue::Int(tpl_eid as i128)),
                        (176, IonValue::Symbol(story_sid)),
                        (159, IonValue::Symbol(269)),
                    ])]),
                ),
            ])),
        });
        entities.push(KfxEntity {
            ftype: 259,
            fid: Some(story_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (176, IonValue::Symbol(story_sid)),
                (146, IonValue::List(story_nodes)),
            ])),
        });
        pos_map.push(IonValue::Struct(vec![
            (174, IonValue::Symbol(sec_sid)),
            (181, IonValue::List(sec_eids)),
        ]));
        max_section_pid_count = max_section_pid_count.max(cur_pid - sec_start_pid);
        let done_groups = g_idx + 1;
        if group_throttler.should_emit(done_groups, total_groups) {
            progress(
                &format!(
                    "Compiling dictionary section '{letter}' ({done_groups} of {total_groups})"
                ),
                0.20 + 0.64 * (done_groups as f32 / total_groups as f32),
            );
        }
    }

    for (content_sid, content_strings) in content_frags {
        entities.push(KfxEntity {
            ftype: 145,
            fid: Some(content_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (SID_NAME, IonValue::Symbol(content_sid)),
                (
                    146,
                    IonValue::List(content_strings.into_iter().map(IonValue::String).collect()),
                ),
            ])),
        });
    }

    finalize_dictionary_container(
        DictionaryContainerArgs {
            dict,
            output,
            title,
            author,
            identity,
            effective_id,
            cde_content_type,
            container_id,
            symtab,
            entities,
            dict_rules_sid,
            nav_toc_sid,
            nav_lm_sid,
            section_sids,
            toc_units,
            pos_map,
            pid_offsets,
            locations,
            cur_pid,
            next_eid,
            first_section_eid,
            max_section_pid_count,
        },
        progress,
    )
}
