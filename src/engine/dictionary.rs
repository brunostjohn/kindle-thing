use crate::engine::{
    books::{percent_decode, resolve_zip_relative},
    ion::{IonValue, SID_NAME, SID_VERSION, SymbolTable},
    kfx::{
        EntityPayload, KfxContainer, KfxEntity, ValidationSummary, fragment_order,
        make_container_id,
    },
};
use anyhow::{Result, bail};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    io::{Cursor, Read},
    path::Path,
};
use uuid::Uuid;

const SID_ENTITY_MAP: u32 = 419;
const MAX_CONTENT_FRAGMENT_BYTES: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DictionaryEntry {
    pub headword: String,
    pub sort_key: String,
    pub inflections: Vec<String>,
    pub part_of_speech: Option<String>,
    pub definition: String,
    pub examples: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct DictionaryData {
    pub source_language: String,
    pub target_language: String,
    pub entries: Vec<DictionaryEntry>,
}

/// Detect whether an EPUB OPF declares a dictionary or tap-to-define glossary.
pub fn is_dictionary_epub_opf(opf_doc: &roxmltree::Document<'_>) -> bool {
    for node in opf_doc.descendants().filter(|n| n.is_element()) {
        let name = node.tag_name().name();
        if name.eq_ignore_ascii_case("DictionaryInLanguage")
            || name.eq_ignore_ascii_case("DictionaryOutLanguage")
        {
            return true;
        }
        if name == "type"
            && node
                .text()
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("dictionary"))
        {
            return true;
        }
        if name == "meta" {
            let prop = node.attribute("property").unwrap_or("");
            let mname = node.attribute("name").unwrap_or("");
            let val = node
                .attribute("content")
                .or_else(|| node.text())
                .unwrap_or("")
                .trim();
            if (prop.eq_ignore_ascii_case("dc:type") || mname.eq_ignore_ascii_case("book-type"))
                && val.eq_ignore_ascii_case("dictionary")
            {
                return true;
            }
            if mname.eq_ignore_ascii_case("is_dictionary") && val.eq_ignore_ascii_case("true") {
                return true;
            }
        }
    }
    false
}

fn dom_tag(node: &Handle) -> Option<String> {
    if let NodeData::Element { name, .. } = &node.data {
        Some(name.local.as_ref().to_ascii_lowercase())
    } else {
        None
    }
}

fn dom_attr(node: &Handle, attr_name: &str) -> Option<String> {
    if let NodeData::Element { attrs, .. } = &node.data {
        for a in attrs.borrow().iter() {
            if a.name.local.as_ref().eq_ignore_ascii_case(attr_name) {
                return Some(a.value.to_string());
            }
        }
    }
    None
}

fn dom_text(node: &Handle, out: &mut String) {
    match &node.data {
        NodeData::Text { contents } => out.push_str(&contents.borrow()),
        NodeData::Element { .. } | NodeData::Document => {
            for ch in node.children.borrow().iter() {
                dom_text(ch, out);
            }
        }
        _ => {}
    }
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Extract dictionary entries from Kindle `<idx:entry>` / `<idx:orth>` / `<idx:iform>` markup
/// OR EPUB 3 `<dl><dt>...</dt><dd>...</dd></dl>` glossaries.
pub fn extract_dictionary_entries_from_html(html: &str) -> Vec<DictionaryEntry> {
    let mut entries = Vec::new();
    let Ok(dom) = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(html.as_bytes()))
    else {
        return entries;
    };

    fn walk_idx(node: &Handle, out: &mut Vec<DictionaryEntry>) {
        if let Some(tag) = dom_tag(node)
            && (tag == "idx:entry" || tag == "entry")
        {
            let mut headword = String::new();
            let mut inflections = Vec::new();
            let mut def_parts = Vec::new();
            fn scan_entry(
                n: &Handle,
                headword: &mut String,
                inflections: &mut Vec<String>,
                def_parts: &mut Vec<String>,
            ) {
                match &n.data {
                    NodeData::Text { contents } => {
                        let t = collapse_ws(&contents.borrow());
                        if !t.is_empty() {
                            def_parts.push(t);
                        }
                    }
                    NodeData::Element { name, .. } => {
                        let t = name.local.as_ref().to_ascii_lowercase();
                        if t == "idx:orth" || t == "orth" {
                            if let Some(v) = dom_attr(n, "value").map(|s| collapse_ws(&s))
                                && !v.is_empty()
                            {
                                *headword = v;
                            } else {
                                let mut buf = String::new();
                                for ch in n.children.borrow().iter() {
                                    if matches!(
                                        dom_tag(ch).as_deref(),
                                        Some("idx:infl" | "infl" | "idx:iform" | "iform")
                                    ) {
                                        scan_entry(ch, headword, inflections, def_parts);
                                    } else {
                                        dom_text(ch, &mut buf);
                                    }
                                }
                                let clean = collapse_ws(&buf);
                                if !clean.is_empty() && headword.is_empty() {
                                    *headword = clean;
                                }
                                return;
                            }
                            for ch in n.children.borrow().iter() {
                                scan_entry(ch, headword, inflections, def_parts);
                            }
                        } else if t == "idx:iform" || t == "iform" {
                            if let Some(v) = dom_attr(n, "value").map(|s| collapse_ws(&s))
                                && !v.is_empty()
                            {
                                inflections.push(v);
                            }
                            for ch in n.children.borrow().iter() {
                                scan_entry(ch, headword, inflections, def_parts);
                            }
                        } else {
                            for ch in n.children.borrow().iter() {
                                scan_entry(ch, headword, inflections, def_parts);
                            }
                        }
                    }
                    _ => {}
                }
            }
            scan_entry(node, &mut headword, &mut inflections, &mut def_parts);
            let def = collapse_ws(&def_parts.join(" "));
            let def = def
                .strip_prefix(&headword)
                .map(str::trim)
                .unwrap_or(&def)
                .to_owned();
            if !headword.is_empty() && !def.is_empty() {
                let sort_key = headword.to_ascii_lowercase();
                out.push(DictionaryEntry {
                    headword,
                    sort_key,
                    inflections,
                    part_of_speech: None,
                    definition: def,
                    examples: Vec::new(),
                });
            }
            return;
        }
        for ch in node.children.borrow().iter() {
            walk_idx(ch, out);
        }
    }
    walk_idx(&dom.document, &mut entries);

    // Fallback: parse <dl><dt>term</dt><dd>definition</dd></dl> glossaries
    if entries.is_empty() {
        fn walk_dl(node: &Handle, out: &mut Vec<DictionaryEntry>) {
            if dom_tag(node).as_deref() == Some("dl") {
                let mut current_term = String::new();
                for ch in node.children.borrow().iter() {
                    match dom_tag(ch).as_deref() {
                        Some("dt") => {
                            let mut buf = String::new();
                            dom_text(ch, &mut buf);
                            current_term = collapse_ws(&buf);
                        }
                        Some("dd") if !current_term.is_empty() => {
                            let mut buf = String::new();
                            dom_text(ch, &mut buf);
                            let def = collapse_ws(&buf);
                            if !def.is_empty() {
                                out.push(DictionaryEntry {
                                    sort_key: current_term.to_ascii_lowercase(),
                                    headword: current_term.clone(),
                                    inflections: Vec::new(),
                                    part_of_speech: None,
                                    definition: def,
                                    examples: Vec::new(),
                                });
                            }
                        }
                        _ => {}
                    }
                }
                return;
            }
            for ch in node.children.borrow().iter() {
                walk_dl(ch, out);
            }
        }
        walk_dl(&dom.document, &mut entries);
    }

    entries
}

/// Build a deterministic inflection map JSON blob (retained for compatibility/diagnostics;
/// KFX dictionaries emit standard `yj.dictionary.term` properties instead of stuffing raw JSON
/// into `$597`'s `yj.dictionary.inflection_rules`).
#[cfg_attr(not(test), allow(dead_code))]
pub fn build_inflection_rules_blob(entries: &[DictionaryEntry]) -> Vec<u8> {
    let mut rules: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for entry in entries {
        let mut forms = entry.inflections.clone();
        forms.sort();
        forms.dedup();
        if !forms.is_empty() {
            rules.insert(entry.headword.clone(), forms);
        }
    }
    serde_json::to_vec(&rules).unwrap_or_default()
}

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
    let real_asin = asin.and_then(crate::engine::metadata::normalize_asin);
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
    let mut group_throttler = crate::engine::progress::ProgressThrottler::default_cadence();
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

    let reading_order = IonValue::List(vec![IonValue::Struct(vec![
        (178, IonValue::Symbol(351)),
        (
            170,
            IonValue::List(section_sids.into_iter().map(IonValue::Symbol).collect()),
        ),
    ])]);

    let is_arabic = dict.source_language.to_ascii_lowercase().starts_with("ar");
    let feat = |ns: &str, name: &str, maj: i128| {
        IonValue::Struct(vec![
            (586, IonValue::String(ns.into())),
            (492, IonValue::String(name.into())),
            (
                589,
                IonValue::Struct(vec![(
                    SID_VERSION,
                    IonValue::Struct(vec![(587, IonValue::Int(maj)), (588, IonValue::Int(0))]),
                )]),
            ),
        ])
    };
    let mut features = vec![
        feat("com.amazon.yjconversion", "reflow-style", 10),
        feat(
            "com.amazon.yjconversion",
            "yj_dictionary",
            if is_arabic { 2 } else { 1 },
        ),
    ];
    if max_section_pid_count > 65_536 {
        let reflow_section_size = (((max_section_pid_count - 65_536) / (16 * 1024)) + 2).min(256);
        features.push(feat(
            "com.amazon.yjconversion",
            "reflow-section-size",
            reflow_section_size as i128,
        ));
    }
    features.push(feat("SDK.Marker", "CanonicalFormat", 1));
    entities.push(KfxEntity {
        ftype: 585,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(590, IonValue::List(features))])),
    });

    let kv =
        |k: &str, v: IonValue| IonValue::Struct(vec![(492, IonValue::String(k.into())), (307, v)]);
    let mut title_entries = vec![
        kv("ASIN", IonValue::String(effective_id.clone())),
        kv("asset_id", IonValue::String(container_id.clone())),
        kv("book_id", IonValue::String(identity.into())),
        kv(
            "cde_content_type",
            IonValue::String(cde_content_type.into()),
        ),
        kv("content_id", IonValue::String(effective_id)),
        kv("is_dictionary", IonValue::Bool(true)),
        kv(
            "dictionary_lookup",
            IonValue::Struct(vec![
                (474, IonValue::String(dict.source_language.clone())),
                (163, IonValue::String(dict.target_language.clone())),
            ]),
        ),
        kv("is_sample", IonValue::Bool(false)),
        kv("language", IonValue::String(dict.source_language.clone())),
        kv("override_kindle_font", IonValue::Bool(false)),
        kv("title", IonValue::String(title.into())),
    ];
    for name in author.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        title_entries.push(kv("author", IonValue::String(name.into())));
    }
    entities.push(KfxEntity {
        ftype: 490,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(
            491,
            IonValue::List(vec![
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_title_metadata".into())),
                    (258, IonValue::List(title_entries)),
                ]),
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_ebook_metadata".into())),
                    (
                        258,
                        IonValue::List(vec![kv("selection", IonValue::String("enabled".into()))]),
                    ),
                ]),
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_capability_metadata".into())),
                    (258, IonValue::List(Vec::new())),
                ]),
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_audit_metadata".into())),
                    (
                        258,
                        IonValue::List(vec![
                            kv("file_creator", IonValue::String("Kindle Thing".into())),
                            kv(
                                "creator_version",
                                IonValue::String(env!("CARGO_PKG_VERSION").into()),
                            ),
                        ]),
                    ),
                ]),
            ]),
        )])),
    });

    entities.push(KfxEntity {
        ftype: 258,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(169, reading_order.clone())])),
    });
    entities.push(KfxEntity {
        ftype: 538,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (560, IonValue::Symbol(557)),
            (192, IonValue::Symbol(if is_arabic { 375 } else { 376 })),
            (8, IonValue::Int(next_eid as i128)),
            (
                597,
                IonValue::Struct(vec![(697, IonValue::Symbol(dict_rules_sid))]),
            ),
            (169, reading_order),
        ])),
    });

    entities.push(KfxEntity {
        ftype: 389,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(vec![IonValue::Struct(vec![
            (178, IonValue::Symbol(351)),
            (
                392,
                IonValue::List(vec![
                    IonValue::Annotated(
                        vec![391],
                        Box::new(IonValue::Struct(vec![
                            (235, IonValue::Symbol(212)),
                            (239, IonValue::Symbol(nav_toc_sid)),
                            (247, IonValue::List(toc_units)),
                        ])),
                    ),
                    IonValue::Annotated(
                        vec![391],
                        Box::new(IonValue::Struct(vec![
                            (235, IonValue::Symbol(236)),
                            (239, IonValue::Symbol(nav_lm_sid)),
                            (
                                247,
                                IonValue::List(vec![IonValue::Annotated(
                                    vec![393],
                                    Box::new(IonValue::Struct(vec![
                                        (238, IonValue::Symbol(396)), // srl
                                        (
                                            241,
                                            IonValue::Struct(vec![(
                                                244,
                                                IonValue::String("Start of Content".into()),
                                            )]),
                                        ),
                                        (
                                            246,
                                            IonValue::Struct(vec![
                                                (155, IonValue::Int(first_section_eid as i128)),
                                                (143, IonValue::Int(0)),
                                            ]),
                                        ),
                                    ])),
                                )]),
                            ),
                        ])),
                    ),
                ]),
            ),
        ])])),
    });

    // Standard CONT .kfx position maps ($264/$265/$550) — required by both Kindle's CONT reader
    // and kfxlib for binary CONT .kfx containers ($611/$609 are SQLite KDF-only!).
    entities.push(KfxEntity {
        ftype: 264,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(pos_map)),
    });
    let mut pid_map: Vec<IonValue> = pid_offsets
        .into_iter()
        .map(|(pid, eid)| {
            IonValue::Struct(vec![
                (184, IonValue::Int(pid as i128)),
                (185, IonValue::Int(eid as i128)),
            ])
        })
        .collect();
    pid_map.push(IonValue::Struct(vec![
        (184, IonValue::Int(cur_pid as i128)),
        (185, IonValue::Int(0)),
    ]));
    entities.push(KfxEntity {
        ftype: 265,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(pid_map)),
    });
    entities.push(KfxEntity {
        ftype: 550,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(vec![IonValue::Struct(vec![(
            182,
            IonValue::List(locations),
        )])])),
    });
    entities.push(KfxEntity {
        ftype: 395,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(247, IonValue::List(Vec::new()))])),
    });

    entities.sort_by_key(|e| (fragment_order(e.ftype), e.fid.unwrap_or(0)));
    let contains: Vec<IonValue> = entities
        .iter()
        .filter_map(|e| e.fid.map(IonValue::Symbol))
        .collect();
    entities.push(KfxEntity {
        ftype: SID_ENTITY_MAP,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(
            252,
            IonValue::List(vec![IonValue::Struct(vec![
                (155, IonValue::String(container_id.clone())),
                (181, IonValue::List(contains)),
            ])]),
        )])),
    });
    entities.sort_by_key(|e| (fragment_order(e.ftype), e.fid.unwrap_or(0)));
    progress("Streaming Kindle Dictionary KFX to disk", 0.85);
    let mut container = KfxContainer {
        container_id,
        creator_app: "Kindle Thing".into(),
        creator_version: env!("CARGO_PKG_VERSION").into(),
        symtab,
        format_capabilities: IonValue::List(vec![IonValue::Struct(vec![
            (492, IonValue::String("kfxgen.textBlock".into())),
            (SID_VERSION, IonValue::Int(1)),
        ])]),
        entities,
    };
    let (bytes, content_hash) =
        container.write_to_file_with_progress(output, |written, total| {
            let frac = if total > 0 {
                (written as f32 / total as f32).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let label = crate::engine::progress::format_bytes_progress(
                "Streaming Kindle Dictionary KFX to disk",
                written,
                total,
            );
            progress(&label, 0.85 + 0.14 * frac);
        })?;
    progress("Kindle Dictionary ready", 1.0);
    Ok(ValidationSummary {
        content_hash,
        bytes,
        pages: 0,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn compile_dictionary_epub_to_kfx<F>(
    epub_path: &Path,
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
    progress("Opening dictionary EPUB archive…", 0.02);
    let file = File::open(epub_path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    let mut container_xml = String::new();
    archive
        .by_name("META-INF/container.xml")?
        .read_to_string(&mut container_xml)?;
    let cdoc = roxmltree::Document::parse(&container_xml)?;
    let opf_path = cdoc
        .descendants()
        .find(|n| n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))
        .ok_or_else(|| anyhow::anyhow!("Missing OPF path"))?
        .to_owned();
    let mut opf_xml = String::new();
    archive.by_name(&opf_path)?.read_to_string(&mut opf_xml)?;
    let opf_doc = roxmltree::Document::parse(&opf_xml)?;

    let src_lang = opf_doc
        .descendants()
        .find(|n| {
            n.tag_name()
                .name()
                .eq_ignore_ascii_case("DictionaryInLanguage")
        })
        .or_else(|| {
            opf_doc
                .descendants()
                .find(|n| n.tag_name().name() == "language")
        })
        .and_then(|n| n.text())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("en")
        .to_owned();
    let dst_lang = opf_doc
        .descendants()
        .find(|n| {
            n.tag_name()
                .name()
                .eq_ignore_ascii_case("DictionaryOutLanguage")
        })
        .and_then(|n| n.text())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&src_lang)
        .to_owned();

    let mut manifest = HashMap::new();
    if let Some(m) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "manifest")
    {
        for item in m
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "item")
        {
            if let (Some(id), Some(href)) = (item.attribute("id"), item.attribute("href")) {
                manifest.insert(id.to_owned(), resolve_zip_relative(&opf_path, href));
            }
        }
    }
    let mut spine_paths = Vec::new();
    if let Some(spine) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "spine")
    {
        for ir in spine
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "itemref")
        {
            if let Some(idref) = ir.attribute("idref")
                && let Some(path) = manifest.get(idref)
            {
                spine_paths.push(path.as_str());
            }
        }
    }
    let total_files = spine_paths.len().max(1);
    let mut file_throttler = crate::engine::progress::ProgressThrottler::default_cadence();
    let mut entries = Vec::new();
    for (idx, path) in spine_paths.iter().enumerate() {
        let decoded = percent_decode(path);
        let mut html = String::new();
        let ok = if let Ok(mut f) = archive.by_name(path) {
            f.read_to_string(&mut html).is_ok()
        } else if let Ok(mut f) = archive.by_name(&decoded) {
            f.read_to_string(&mut html).is_ok()
        } else {
            false
        };
        if ok {
            entries.extend(extract_dictionary_entries_from_html(&html));
        }
        let done = idx + 1;
        if file_throttler.should_emit(done, total_files) {
            let count = entries.len();
            progress(
                &format!("Reading dictionary file {done} of {total_files} ({count} entries)"),
                0.04 + 0.16 * (done as f32 / total_files as f32),
            );
        }
    }

    let dict = DictionaryData {
        source_language: src_lang,
        target_language: dst_lang,
        entries,
    };
    compile_dictionary_to_kfx(&dict, output, title, author, identity, asin, |m, f| {
        progress(m, 0.20 + 0.80 * f.clamp(0.0, 1.0))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_idx_and_dl_and_compiles_native_kfx_dictionary() {
        let html = r#"
            <html><body>
                <idx:entry>
                    <idx:orth value="ephemeral">ephemeral
                        <idx:infl><idx:iform value="ephemerally"/><idx:iform value="ephemera"/></idx:infl>
                    </idx:orth>
                    <p>Lasting for a very short time.</p>
                </idx:entry>
                <idx:entry>
                    <idx:orth value="arcane">arcane</idx:orth>
                    <p>Understood by few; mysterious.</p>
                </idx:entry>
            </body></html>
        "#;
        let entries = extract_dictionary_entries_from_html(html);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].inflections, vec!["ephemerally", "ephemera"]);

        let dl_entries = extract_dictionary_entries_from_html(
            "<dl><dt>Cosmere</dt><dd>A fictional dwarf galaxy.</dd></dl>",
        );
        assert_eq!(dl_entries.len(), 1);
        assert_eq!(dl_entries[0].headword, "Cosmere");

        let dir = std::env::temp_dir().join(format!("kindle-dict-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("dict.kfx");
        let id = Uuid::new_v4().to_string();
        compile_dictionary_to_kfx(
            &DictionaryData {
                source_language: "en".into(),
                target_language: "en".into(),
                entries,
            },
            &out,
            "Sample Dictionary",
            "Lexicographer",
            &id,
            None,
            |_, _| {},
        )
        .unwrap();

        let c = KfxContainer::deserialize(&std::fs::read(&out).unwrap()).unwrap();

        // 1. CONT .kfx dictionary emits standard $264/$265/$550 (omits KDF-only $609/$611 and non-standard $266)
        assert!(c.root_ion(264).is_some(), "$264 required for CONT .kfx");
        assert!(c.root_ion(265).is_some(), "$265 required for CONT .kfx");
        assert!(c.root_ion(550).is_some(), "$550 required for CONT .kfx");
        assert!(c.root_ion(611).is_none(), "$611 is KDF SQLite-only");
        assert!(!c.entities.iter().any(|e| e.ftype == 609));
        assert!(
            !c.entities.iter().any(|e| e.ftype == 266),
            "non-standard dict:* $266 anchors must be omitted"
        );
        assert!(c.symtab.lookup("dict:ephemerally").is_none());
        assert!(c.symtab.lookup("dict_rules").is_none());

        // 2. $597 auxiliary_data uses standard `dictionary_rules` fid and clean metadata only
        let doc = c.root_ion(538).unwrap();
        let rules_sid = doc
            .field(597)
            .and_then(|s| s.field(697))
            .and_then(IonValue::as_symbol)
            .unwrap();
        assert_eq!(c.symtab.lookup("dictionary_rules"), Some(rules_sid));
        let aux = c.entity_ion(597, rules_sid).unwrap();
        assert_eq!(
            aux.field(598).and_then(IonValue::as_symbol),
            Some(rules_sid)
        );
        let aux_entries = aux.field(258).and_then(IonValue::as_list).unwrap();
        assert_eq!(aux_entries.len(), 1);
        assert_eq!(
            aux_entries[0].field(492).and_then(IonValue::as_str),
            Some("yj.dictionary.first_head_word")
        );
        assert_eq!(
            aux_entries[0].field(307).and_then(IonValue::as_str),
            Some("arcane")
        );

        // 3. $264 position_map, $265 position_id_map (0-based + eid=0 sentinel), $550, and $419
        let pos_map = c.root_ion(264).unwrap().as_list().unwrap();
        assert_eq!(pos_map.len(), 2);
        let pid_map = c.root_ion(265).unwrap().as_list().unwrap();
        assert!(pid_map.len() >= 3);
        assert_eq!(pid_map[0].field(184).and_then(IonValue::as_i64), Some(0));
        assert_eq!(
            pid_map
                .last()
                .unwrap()
                .field(185)
                .and_then(IonValue::as_i64),
            Some(0)
        );
        let cem = c.root_ion(419).expect("missing root $419");
        let cem_contains: Vec<u32> = cem.field(252).and_then(IonValue::as_list).unwrap()[0]
            .field(181)
            .and_then(IonValue::as_list)
            .unwrap()
            .iter()
            .filter_map(IonValue::as_symbol)
            .collect();
        assert!(cem_contains.contains(&rules_sid));

        // 4. Storylines carry `yj.dictionary.term` and ZERO self-referencing $179 links
        let term_sid = c
            .symtab
            .lookup("yj.dictionary.term")
            .expect("missing yj.dictionary.term symbol");
        let mut all_terms = Vec::new();
        for ent in c.entities.iter().filter(|e| e.ftype == 259) {
            let EntityPayload::Ion(story) = &ent.payload else {
                panic!("$259 must be Ion");
            };
            for node in story.field(146).and_then(IonValue::as_list).unwrap() {
                assert!(
                    node.field(142).is_none(),
                    "dictionary storyline nodes must not emit self-referencing $142/$179 links"
                );
                if let Some(terms) = node.field(term_sid).and_then(IonValue::as_list) {
                    for t in terms {
                        if let Some(s) = t.as_str() {
                            all_terms.push(s.to_owned());
                        }
                    }
                }
            }
        }
        assert!(all_terms.contains(&"arcane".to_owned()));
        assert!(all_terms.contains(&"ephemeral".to_owned()));
        assert!(all_terms.contains(&"ephemerally".to_owned()));
        assert!(all_terms.contains(&"ephemera".to_owned()));

        // 5. $490 uses ONLY standard KNOWN_METADATA categories and keys
        let meta = c.root_ion(490).unwrap();
        let cats = meta.field(491).and_then(IonValue::as_list).unwrap();
        let forbidden_keys = [
            "title_sort",
            "author_sort",
            "series_name",
            "series_position",
            "subject",
        ];
        for cat in cats {
            let cat_name = cat.field(495).and_then(IonValue::as_str).unwrap();
            assert_ne!(cat_name, "book_navigation");
            for kv in cat.field(258).and_then(IonValue::as_list).unwrap() {
                let k = kv.field(492).and_then(IonValue::as_str).unwrap();
                assert!(
                    !forbidden_keys.contains(&k),
                    "non-standard metadata key {k} in {cat_name}"
                );
            }
        }

        // 6. $389 landmarks must not emit unexpected symbol $404
        let nav = c.root_ion(389).unwrap().as_list().unwrap();
        let containers = nav[0].field(392).and_then(IonValue::as_list).unwrap();
        for nc in containers {
            let inner = match nc {
                IonValue::Annotated(_, b) => b.as_ref(),
                other => other,
            };
            if inner.field(235).and_then(IonValue::as_symbol) == Some(236) {
                for unit in inner.field(247).and_then(IonValue::as_list).unwrap() {
                    let u = match unit {
                        IonValue::Annotated(_, b) => b.as_ref(),
                        other => other,
                    };
                    assert_ne!(u.field(238).and_then(IonValue::as_symbol), Some(404));
                }
            }
        }

        // 7. Public helper build_inflection_rules_blob still produces deterministic JSON
        let blob = build_inflection_rules_blob(&extract_dictionary_entries_from_html(html));
        let parsed: serde_json::Value = serde_json::from_slice(&blob).unwrap();
        assert_eq!(
            parsed["ephemeral"],
            serde_json::json!(["ephemera", "ephemerally"])
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn large_dictionary_chunks_content_fragments_under_8192_bytes() {
        let entries: Vec<DictionaryEntry> = (0..120)
            .map(|i| DictionaryEntry {
                headword: format!("word{i:03}"),
                sort_key: format!("word{i:03}"),
                inflections: vec![format!("words{i:03}")],
                part_of_speech: Some("n.".into()),
                definition: "A sufficiently long lexical definition string to force multiple 8 KiB content chunks cleanly.".into(),
                examples: Vec::new(),
            })
            .collect();

        let dir = std::env::temp_dir().join(format!("kindle-dict-big-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("big-dict.kfx");
        let id = Uuid::new_v4().to_string();
        compile_dictionary_to_kfx(
            &DictionaryData {
                source_language: "en".into(),
                target_language: "en".into(),
                entries,
            },
            &out,
            "Large Dictionary",
            "Lexicon",
            &id,
            None,
            |_, _| {},
        )
        .unwrap();

        let c = KfxContainer::deserialize(&std::fs::read(&out).unwrap()).unwrap();
        let content_entities: Vec<_> = c.entities.iter().filter(|e| e.ftype == 145).collect();
        assert!(
            content_entities.len() >= 2,
            "expected chunked $145 content fragments"
        );
        for ent in content_entities {
            let EntityPayload::Ion(val) = &ent.payload else {
                panic!("$145 must be Ion");
            };
            let list = val.field(146).and_then(IonValue::as_list).unwrap();
            let prefix_bytes: usize = list[..list.len().saturating_sub(1)]
                .iter()
                .filter_map(IonValue::as_str)
                .map(str::len)
                .sum();
            assert!(
                prefix_bytes < MAX_CONTENT_FRAGMENT_BYTES,
                "$145 prefix bytes {prefix_bytes} exceeded {MAX_CONTENT_FRAGMENT_BYTES}"
            );
        }

        let _ = std::fs::remove_dir_all(dir);
    }
}
