use super::inspect::PdfMetadata;
use kt_epub::epub_kfx::EpubCompileOverrides;
use kt_ion::{IonValue, SID_VERSION};
use kt_kfx::kfx::{EntityPayload, KfxEntity, build_kindle_thing_metadata_category};

pub(super) fn build_print_replica_features_entity(
    has_thumbnails: bool,
    has_jpg_rst_marker: bool,
) -> KfxEntity {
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
        feat("com.amazon.yjconversion", "yj_fixed_layout", 1),
        feat("com.amazon.yjconversion", "yj_pdf_support", 1),
        feat("com.amazon.yjconversion", "yj_textbook", 1),
        feat("com.amazon.yjconversion", "yj_graphical_highlights", 1),
    ];
    if has_thumbnails {
        features.push(feat("com.amazon.yjconversion", "yj_thumbnails_present", 1));
    }
    if has_jpg_rst_marker {
        features.push(feat(
            "com.amazon.yjconversion",
            "yj_jpg_rst_marker_present",
            1,
        ));
    }
    features.push(feat("SDK.Marker", "CanonicalFormat", 1));
    KfxEntity {
        ftype: 585,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(590, IonValue::List(features))])),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_print_replica_metadata_entity(
    meta: &PdfMetadata,
    title: &str,
    author: &str,
    identity: &str,
    effective_id: &str,
    cde_content_type: &str,
    container_id: &str,
    overrides: &EpubCompileOverrides<'_>,
) -> KfxEntity {
    let kv =
        |k: &str, v: IonValue| IonValue::Struct(vec![(492, IonValue::String(k.into())), (307, v)]);
    let effective_title = if title.trim().is_empty() {
        &meta.title
    } else {
        title
    };
    let effective_author = if author.trim().is_empty() {
        &meta.author
    } else {
        author
    };
    let effective_lang = overrides
        .language
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("en");
    let mut title_entries = vec![
        kv("ASIN", IonValue::String(effective_id.to_owned())),
        kv("asset_id", IonValue::String(container_id.to_owned())),
        kv("book_id", IonValue::String(identity.into())),
        kv(
            "cde_content_type",
            IonValue::String(cde_content_type.into()),
        ),
        kv("content_id", IonValue::String(effective_id.to_owned())),
        kv("cover_image", IonValue::String("e_cover".into())),
        kv("is_sample", IonValue::Bool(false)),
        kv("language", IonValue::String(effective_lang.into())),
        kv("override_kindle_font", IonValue::Bool(false)),
        kv("title", IonValue::String(effective_title.into())),
    ];
    for name in effective_author
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        title_entries.push(kv("author", IonValue::String(name.into())));
    }
    let effective_desc = overrides
        .description
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| (!meta.subject.trim().is_empty()).then_some(meta.subject.trim()));
    if let Some(desc) = effective_desc {
        title_entries.push(kv("description", IonValue::String(desc.into())));
    }
    if let Some(pub_name) = overrides.publisher.map(str::trim).filter(|s| !s.is_empty()) {
        title_entries.push(kv("publisher", IonValue::String(pub_name.into())));
    }
    if let Some(pub_date) = overrides.pub_date.map(str::trim).filter(|s| !s.is_empty()) {
        title_entries.push(kv("issue_date", IonValue::String(pub_date.into())));
    }
    if let Some(ts) = overrides
        .sort_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        title_entries.push(kv("title_pronunciation", IonValue::String(ts.into())));
    }
    if let Some(asort) = overrides
        .author_sort
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        title_entries.push(kv("author_pronunciation", IonValue::String(asort.into())));
    }

    let mut meta_cats = vec![
        IonValue::Struct(vec![
            (495, IonValue::String("kindle_capability_metadata".into())),
            (
                258,
                IonValue::List(vec![
                    kv("yj_fixed_layout", IonValue::Int(2)),
                    kv("yj_textbook", IonValue::Int(1)),
                    kv("graphical_highlights", IonValue::Int(1)),
                ]),
            ),
        ]),
        IonValue::Struct(vec![
            (495, IonValue::String("kindle_title_metadata".into())),
            (258, IonValue::List(title_entries)),
        ]),
        IonValue::Struct(vec![
            (495, IonValue::String("kindle_ebook_metadata".into())),
            (
                258,
                IonValue::List(vec![
                    kv("selection", IonValue::String("enabled".into())),
                    kv(
                        "user_visible_labeling",
                        IonValue::String("page_exclusive".into()),
                    ),
                    kv("book_orientation_lock", IonValue::String("none".into())),
                ]),
            ),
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
    ];
    if let Some(kt_cat) = build_kindle_thing_metadata_category(
        overrides.series.unwrap_or(""),
        overrides.series_index.unwrap_or(""),
        overrides.tags,
    ) {
        meta_cats.push(kt_cat);
    }

    KfxEntity {
        ftype: 490,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(491, IonValue::List(meta_cats))])),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_print_replica_navigation_entity(
    meta: &PdfMetadata,
    page_eids: &[i64],
    thumb_res_sids: &[Option<u32>],
    nav_toc_sid: Option<u32>,
    nav_pagelist_sid: u32,
    nav_thumbs_sid: Option<u32>,
    nav_scrubbers_sid: Option<u32>,
    nav_landmarks_sid: u32,
) -> KfxEntity {
    let mut nav_containers = Vec::new();
    if let Some(toc_sid) = nav_toc_sid {
        let units: Vec<IonValue> = meta
            .outlines
            .iter()
            .filter_map(|item| {
                let &eid = page_eids.get(item.page_index)?;
                Some(IonValue::Annotated(
                    vec![393],
                    Box::new(IonValue::Struct(vec![
                        (
                            241,
                            IonValue::Struct(vec![(244, IonValue::String(item.title.clone()))]),
                        ),
                        (
                            246,
                            IonValue::Struct(vec![
                                (155, IonValue::Int(eid as i128)),
                                (143, IonValue::Int(0)),
                            ]),
                        ),
                    ])),
                ))
            })
            .collect();
        if !units.is_empty() {
            nav_containers.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(212)),
                    (239, IonValue::Symbol(toc_sid)),
                    (247, IonValue::List(units)),
                ])),
            ));
        }
    }
    let page_units: Vec<IonValue> = page_eids
        .iter()
        .enumerate()
        .map(|(i, &eid)| {
            IonValue::Annotated(
                vec![393],
                Box::new(IonValue::Struct(vec![
                    (
                        241,
                        IonValue::Struct(vec![(244, IonValue::String(format!("{}", i + 1)))]),
                    ),
                    (
                        246,
                        IonValue::Struct(vec![
                            (155, IonValue::Int(eid as i128)),
                            (143, IonValue::Int(0)),
                        ]),
                    ),
                ])),
            )
        })
        .collect();
    nav_containers.push(IonValue::Annotated(
        vec![391],
        Box::new(IonValue::Struct(vec![
            (235, IonValue::Symbol(237)), // page_list
            (239, IonValue::Symbol(nav_pagelist_sid)),
            (247, IonValue::List(page_units)),
        ])),
    ));
    if let Some(th_nav_sid) = nav_thumbs_sid {
        let thumb_units: Vec<IonValue> = page_eids
            .iter()
            .enumerate()
            .filter_map(|(i, &eid)| {
                let t_res = thumb_res_sids.get(i).copied().flatten()?;
                Some(IonValue::Annotated(
                    vec![393],
                    Box::new(IonValue::Struct(vec![
                        (
                            241,
                            IonValue::Struct(vec![
                                (244, IonValue::String(format!("Page {}", i + 1))),
                                (245, IonValue::Symbol(t_res)),
                            ]),
                        ),
                        (
                            246,
                            IonValue::Struct(vec![
                                (155, IonValue::Int(eid as i128)),
                                (143, IonValue::Int(0)),
                            ]),
                        ),
                    ])),
                ))
            })
            .collect();
        if !thumb_units.is_empty() {
            nav_containers.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(214)), // thumbnails
                    (239, IonValue::Symbol(th_nav_sid)),
                    (247, IonValue::List(thumb_units)),
                ])),
            ));
        }
    }
    if let Some(sc_nav_sid) = nav_scrubbers_sid {
        let scrubber_units: Vec<IonValue> = page_eids
            .iter()
            .enumerate()
            .map(|(i, &eid)| {
                let mut rep_fields = vec![(244, IonValue::String(format!("{}", i + 1)))];
                if let Some(t_res) = thumb_res_sids.get(i).copied().flatten() {
                    rep_fields.push((245, IonValue::Symbol(t_res)));
                }
                IonValue::Annotated(
                    vec![393],
                    Box::new(IonValue::Struct(vec![
                        (241, IonValue::Struct(rep_fields)),
                        (
                            246,
                            IonValue::Struct(vec![
                                (155, IonValue::Int(eid as i128)),
                                (143, IonValue::Int(0)),
                            ]),
                        ),
                    ])),
                )
            })
            .collect();
        if !scrubber_units.is_empty() {
            nav_containers.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(213)), // scrubbers
                    (239, IonValue::Symbol(sc_nav_sid)),
                    (247, IonValue::List(scrubber_units)),
                ])),
            ));
        }
    }
    nav_containers.push(IonValue::Annotated(
        vec![391],
        Box::new(IonValue::Struct(vec![
            (235, IonValue::Symbol(236)),
            (239, IonValue::Symbol(nav_landmarks_sid)),
            (
                247,
                IonValue::List(vec![
                    IonValue::Annotated(
                        vec![393],
                        Box::new(IonValue::Struct(vec![
                            (238, IonValue::Symbol(233)),
                            (
                                241,
                                IonValue::Struct(vec![(
                                    244,
                                    IonValue::String("cover-nav-unit".into()),
                                )]),
                            ),
                            (
                                246,
                                IonValue::Struct(vec![
                                    (155, IonValue::Int(page_eids[0] as i128)),
                                    (143, IonValue::Int(0)),
                                ]),
                            ),
                        ])),
                    ),
                    IonValue::Annotated(
                        vec![393],
                        Box::new(IonValue::Struct(vec![
                            (238, IonValue::Symbol(396)),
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
                                    (155, IonValue::Int(page_eids[0] as i128)),
                                    (143, IonValue::Int(0)),
                                ]),
                            ),
                        ])),
                    ),
                ]),
            ),
        ])),
    ));

    KfxEntity {
        ftype: 389,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(vec![IonValue::Struct(vec![
            (178, IonValue::Symbol(351)),
            (392, IonValue::List(nav_containers)),
        ])])),
    }
}
