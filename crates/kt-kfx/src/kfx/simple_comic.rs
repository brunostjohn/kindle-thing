use super::{
    EntityPayload, KfxContainer, KfxEntity, SID_ENTITY_MAP, SID_RAW_MEDIA, ValidationSummary,
    make_container_id,
};
use anyhow::{Context, Result, bail};
use kt_ion::{IonValue, SID_VERSION, SymbolTable};
use kt_media::images::PreparedPage;
use std::{
    path::Path,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[allow(clippy::too_many_arguments)]
pub fn write_comic_with_progress<F>(
    pages: &mut [PreparedPage],
    output: &Path,
    title: &str,
    author: &str,
    direction: &str,
    identity: &str,
    asin: Option<&str>,
    mut progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    if pages.is_empty() {
        bail!("A comic needs at least one image.");
    }
    if direction != "rtl" && direction != "ltr" {
        bail!("Unknown reading direction.");
    }
    let total_pages = pages.len();
    progress(
        &format!("Building the comic · packing page 1 of {total_pages}"),
        0.02,
    );

    let id_uuid = Uuid::parse_str(identity).context("Invalid comic book identity")?;
    let synthetic_id = id_uuid.simple().to_string().to_uppercase();
    let real_asin = asin.and_then(kt_metadata::normalize_asin);
    let (effective_id, cde_content_type) = match real_asin {
        Some(real) => (real, "EBOK"),
        None => (synthetic_id, "PDOC"),
    };
    let container_id = make_container_id(&format!("comic:{identity}"));

    let mut symtab = SymbolTable::new();
    let nav_id = symtab.intern(&Uuid::new_v5(&id_uuid, b"nav").to_string());
    let has_chapters = pages.iter().any(|p| p.chapter.is_some());
    let toc_nav_id = has_chapters.then(|| symtab.intern("nav_toc"));
    let section_ids: Vec<u32> = (0..pages.len())
        .map(|i| symtab.intern(&format!("c{i}")))
        .collect();
    let resource_ids: Vec<u32> = (0..pages.len())
        .map(|i| symtab.intern(&format!("e{i}")))
        .collect();
    let story_ids: Vec<u32> = (0..pages.len())
        .map(|i| symtab.intern(&format!("l{i}")))
        .collect();
    let raw_ids: Vec<u32> = (0..pages.len())
        .map(|i| symtab.intern(&format!("resource/rsrc{i}")))
        .collect();

    let reading_order = IonValue::List(vec![IonValue::Struct(vec![
        (178, IonValue::Symbol(351)),
        (
            170,
            IonValue::List(section_ids.iter().copied().map(IonValue::Symbol).collect()),
        ),
    ])]);

    let mut entities: Vec<KfxEntity> = Vec::new();

    // $585 content_features
    let feature_entry = |ns: &str, name: &str| {
        IonValue::Struct(vec![
            (586, IonValue::String(ns.into())),
            (492, IonValue::String(name.into())),
            (
                589,
                IonValue::Struct(vec![(
                    SID_VERSION,
                    IonValue::Struct(vec![(587, IonValue::Int(2)), (588, IonValue::Int(0))]),
                )]),
            ),
        ])
    };
    entities.push(KfxEntity {
        ftype: 585,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(
            590,
            IonValue::List(vec![
                feature_entry("com.amazon.yjconversion", "yj_non_pdf_fixed_layout"),
                feature_entry("com.amazon.yjconversion", "yj_publisher_panels"),
                feature_entry("SDK.Marker", "CanonicalFormat"),
            ]),
        )])),
    });

    // $490 book_metadata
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
        kv("cover_image", IonValue::String("e0".into())),
        kv("is_sample", IonValue::Bool(false)),
        kv("language", IonValue::String("en-US".into())),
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
                    (495, IonValue::String("kindle_capability_metadata".into())),
                    (
                        258,
                        IonValue::List(vec![
                            kv("yj_publisher_panels", IonValue::Int(1)),
                            kv("yj_fixed_layout", IonValue::Int(1)),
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
                        IonValue::List(vec![kv("selection", IonValue::String("enabled".into()))]),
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
            ]),
        )])),
    });

    // $258 metadata
    entities.push(KfxEntity {
        ftype: 258,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(169, reading_order.clone())])),
    });

    // $538 document_data
    let dir_sid = if direction == "rtl" { 375 } else { 376 };
    entities.push(KfxEntity {
        ftype: 538,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (16, IonValue::dec_int(16)),
            (560, IonValue::Symbol(557)),
            (8, IonValue::Int(1000 + pages.len() as i128 * 3)), // max_id
            (192, IonValue::Symbol(dir_sid)),
            (581, IonValue::Symbol(441)),
            (169, reading_order),
        ])),
    });

    // $389 book_navigation (landmarks + automatic chapter TOC when subfolders exist)
    let mut nav_containers = Vec::new();
    if let Some(toc_sid) = toc_nav_id {
        let toc_units: Vec<IonValue> = pages
            .iter()
            .enumerate()
            .filter_map(|(index, page)| {
                let label = page.chapter.as_ref()?;
                let eid = 1000 + index as i128 * 3;
                Some(IonValue::Annotated(
                    vec![393],
                    Box::new(IonValue::Struct(vec![
                        (
                            241,
                            IonValue::Struct(vec![(244, IonValue::String(label.clone()))]),
                        ),
                        (
                            246,
                            IonValue::Struct(vec![
                                (155, IonValue::Int(eid)),
                                (143, IonValue::Int(0)),
                            ]),
                        ),
                    ])),
                ))
            })
            .collect();
        if !toc_units.is_empty() {
            nav_containers.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(212)),
                    (239, IonValue::Symbol(toc_sid)),
                    (247, IonValue::List(toc_units)),
                ])),
            ));
        }
    }
    let nav_unit = IonValue::Annotated(
        vec![393],
        Box::new(IonValue::Struct(vec![
            (238, IonValue::Symbol(233)),
            (
                241,
                IonValue::Struct(vec![(244, IonValue::String("cover-nav-unit".into()))]),
            ),
            (
                246,
                IonValue::Struct(vec![(155, IonValue::Int(1000)), (143, IonValue::Int(0))]),
            ),
        ])),
    );
    nav_containers.push(IonValue::Annotated(
        vec![391],
        Box::new(IonValue::Struct(vec![
            (235, IonValue::Symbol(236)),
            (239, IonValue::Symbol(nav_id)),
            (247, IonValue::List(vec![nav_unit])),
        ])),
    ));
    entities.push(KfxEntity {
        ftype: 389,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(vec![IonValue::Struct(vec![
            (178, IonValue::Symbol(351)),
            (392, IonValue::List(nav_containers)),
        ])])),
    });

    let mut positions = Vec::with_capacity(pages.len());
    let mut offsets = Vec::with_capacity(pages.len() * 3 + 1);
    let mut locations = Vec::with_capacity(pages.len());
    let mut contains = Vec::with_capacity(pages.len() * 4);
    let mut dependencies = Vec::with_capacity(pages.len() * 2);

    let mut last_pack_report = Instant::now() - Duration::from_secs(1);
    for (index, page) in pages.iter_mut().enumerate() {
        let w = page.width as i128;
        let h = page.height as i128;
        let section = section_ids[index];
        let story = story_ids[index];
        let resource = resource_ids[index];
        let raw_id = raw_ids[index];
        let eid = 1000 + index as i128 * 3;

        // $260 section
        entities.push(KfxEntity {
            ftype: 260,
            fid: Some(section),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (174, IonValue::Symbol(section)),
                (
                    141,
                    IonValue::List(vec![IonValue::Struct(vec![
                        (155, IonValue::Int(eid)),
                        (176, IonValue::Symbol(story)),
                        (66, IonValue::Int(w)),
                        (67, IonValue::Int(h)),
                        (156, IonValue::Symbol(326)),
                        (140, IonValue::Symbol(320)),
                        (159, IonValue::Symbol(270)),
                    ])]),
                ),
            ])),
        });

        // $259 storyline
        entities.push(KfxEntity {
            ftype: 259,
            fid: Some(story),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (176, IonValue::Symbol(story)),
                (
                    146,
                    IonValue::List(vec![IonValue::Struct(vec![
                        (155, IonValue::Int(eid + 1)),
                        (56, IonValue::Int(w)),
                        (57, IonValue::Int(h)),
                        (546, IonValue::Symbol(377)),
                        (156, IonValue::Symbol(323)),
                        (159, IonValue::Symbol(270)),
                        (
                            146,
                            IonValue::List(vec![IonValue::Struct(vec![
                                (155, IonValue::Int(eid + 2)),
                                (56, IonValue::Int(w)),
                                (57, IonValue::Int(h)),
                                (175, IonValue::Symbol(resource)),
                                (546, IonValue::Symbol(377)),
                                (159, IonValue::Symbol(271)),
                                (183, IonValue::Symbol(324)),
                            ])]),
                        ),
                    ])]),
                ),
            ])),
        });

        // $164 external_resource ($284 = PNG, $285 = JPEG)
        let format_sid = if page.format == "png" { 284 } else { 285 };
        entities.push(KfxEntity {
            ftype: 164,
            fid: Some(resource),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (161, IonValue::Symbol(format_sid)),
                (165, IonValue::String(format!("resource/rsrc{index}"))),
                (422, IonValue::dec_int(w)),
                (423, IonValue::dec_int(h)),
                (175, IonValue::Symbol(resource)),
            ])),
        });

        // $417 bcRawMedia (moved directly from RAM or spooled file with zero copies)
        let image_blob = std::mem::take(&mut page.blob);
        if image_blob.is_empty() {
            bail!("A prepared page had no image data.");
        }
        entities.push(KfxEntity {
            ftype: SID_RAW_MEDIA,
            fid: Some(raw_id),
            payload: EntityPayload::RawBlob(image_blob),
        });

        positions.push(IonValue::Struct(vec![
            (
                181,
                IonValue::List(vec![
                    IonValue::Int(eid),
                    IonValue::Int(eid + 1),
                    IonValue::Int(eid + 2),
                ]),
            ),
            (174, IonValue::Symbol(section)),
        ]));
        for off in 0..3i128 {
            offsets.push(IonValue::Struct(vec![
                (184, IonValue::Int(index as i128 * 3 + off)),
                (185, IonValue::Int(eid + off)),
            ]));
        }
        locations.push(IonValue::Struct(vec![
            (155, IonValue::Int(eid)),
            (143, IonValue::Int(0)),
        ]));
        contains.extend([
            IonValue::Symbol(section),
            IonValue::Symbol(story),
            IonValue::Symbol(resource),
            IonValue::Symbol(raw_id),
        ]);
        dependencies.push(IonValue::Struct(vec![
            (155, IonValue::Symbol(section)),
            (254, IonValue::List(vec![IonValue::Symbol(resource)])),
        ]));
        dependencies.push(IonValue::Struct(vec![
            (155, IonValue::Symbol(resource)),
            (254, IonValue::List(vec![IonValue::Symbol(raw_id)])),
        ]));

        let done = index + 1;
        if done == total_pages || last_pack_report.elapsed() >= Duration::from_millis(60) {
            progress(
                &format!("Building the comic · packing page {done} of {total_pages}"),
                0.05 + 0.55 * (done as f32 / total_pages as f32),
            );
            last_pack_report = Instant::now();
        }
    }
    offsets.push(IonValue::Struct(vec![
        (184, IonValue::Int(total_pages as i128 * 3)),
        (185, IonValue::Int(0)),
    ]));

    // $264, $265, $550, $395, $419
    entities.push(KfxEntity {
        ftype: 264,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(positions)),
    });
    entities.push(KfxEntity {
        ftype: 265,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(offsets)),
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
    entities.push(KfxEntity {
        ftype: SID_ENTITY_MAP,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (
                252,
                IonValue::List(vec![IonValue::Struct(vec![
                    (155, IonValue::String(container_id.clone())),
                    (181, IonValue::List(contains)),
                ])]),
            ),
            (253, IonValue::List(dependencies)),
        ])),
    });

    progress("Building the comic · streaming KFX to disk", 0.65);
    let mut container = KfxContainer {
        container_id,
        creator_app: "Kindle Thing".into(),
        creator_version: env!("CARGO_PKG_VERSION").into(),
        symtab,
        format_capabilities: IonValue::List(Vec::new()),
        entities,
    };
    let (expected_len, payload_sha1) = container.write_to_file(output)?;
    if expected_len == 0 {
        bail!("The KFX encoder produced no output.");
    }
    progress("Building the comic · complete", 1.0);
    Ok(ValidationSummary {
        content_hash: payload_sha1,
        bytes: expected_len,
        pages: total_pages,
    })
}
