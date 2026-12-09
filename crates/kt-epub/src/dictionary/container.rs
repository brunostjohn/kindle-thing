use super::{DictionaryData, SID_ENTITY_MAP};
use anyhow::Result;
use kt_core::progress::format_bytes_progress;
use kt_ion::{IonValue, SID_VERSION, SymbolTable};
use kt_kfx::kfx::{EntityPayload, KfxContainer, KfxEntity, ValidationSummary, fragment_order};
use std::path::Path;

pub(super) struct DictionaryContainerArgs<'a> {
    pub dict: &'a DictionaryData,
    pub output: &'a Path,
    pub title: &'a str,
    pub author: &'a str,
    pub identity: &'a str,
    pub effective_id: String,
    pub cde_content_type: &'a str,
    pub container_id: String,
    pub symtab: SymbolTable,
    pub entities: Vec<KfxEntity>,
    pub dict_rules_sid: u32,
    pub nav_toc_sid: u32,
    pub nav_lm_sid: u32,
    pub section_sids: Vec<u32>,
    pub toc_units: Vec<IonValue>,
    pub pos_map: Vec<IonValue>,
    pub pid_offsets: Vec<(i64, i64)>,
    pub locations: Vec<IonValue>,
    pub cur_pid: i64,
    pub next_eid: i64,
    pub first_section_eid: i64,
    pub max_section_pid_count: i64,
}

pub(super) fn finalize_dictionary_container<F>(
    args: DictionaryContainerArgs<'_>,
    mut progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    let DictionaryContainerArgs {
        dict,
        output,
        title,
        author,
        identity,
        effective_id,
        cde_content_type,
        container_id,
        symtab,
        mut entities,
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
    } = args;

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
            let label =
                format_bytes_progress("Streaming Kindle Dictionary KFX to disk", written, total);
            progress(&label, 0.85 + 0.14 * frac);
        })?;
    progress("Kindle Dictionary ready", 1.0);
    Ok(ValidationSummary {
        content_hash,
        bytes,
        pages: 0,
    })
}
