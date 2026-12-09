use super::builder::EpubBuilder;
use super::packager_meta::{
    ContentFeatureFlags, build_book_metadata_entity, build_content_features_entity,
    build_document_data_entity,
};
use super::packager_nav::{build_book_navigation_containers, resolve_target_eid};
use super::packager_sections::{SectionEmitState, emit_sections};
use super::style_key::StyleKey;
use super::types::{StoryItem, TocEntry};
use super::{MAX_CONTENT_FRAGMENT_SIZE, SID_ENTITY_MAP, SID_RAW_FONT, SID_RAW_MEDIA};
use crate::epub_rich::{EmbeddedFont, LandmarkEntry, NavLinkEntry, RichEpubMetadata};
use crate::kfx_extras::native_gradient_to_ion;
use kt_ion::{IonValue, SID_NAME, SID_VERSION, SymbolTable};
use kt_kfx::kfx::{
    EntityPayload, KfxContainer, KfxEntity, fragment_order, make_container_id, resolve_asin_and_cde,
};
use kt_sidecars::PidTextRun;
use rustc_hash::FxHashMap;
use uuid::Uuid;

fn items_use_path_bundle(items: &[StoryItem]) -> bool {
    items.iter().any(|item| match item {
        StoryItem::Kvg { drawing, .. } => !drawing.shapes.is_empty(),
        StoryItem::Math { block, .. } => !block.kvg_preview.shapes.is_empty(),
        StoryItem::List { items, .. } => items.iter().any(|li| items_use_path_bundle(&li.children)),
        StoryItem::Container { items, .. } => items_use_path_bundle(items),
        _ => false,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_reflowable_container(
    builder: EpubBuilder<'_>,
    toc_entries: &[TocEntry],
    page_list: &[NavLinkEntry],
    landmarks: &[LandmarkEntry],
    nav_loi: &[NavLinkEntry],
    nav_lot: &[NavLinkEntry],
    embedded_fonts: Vec<EmbeddedFont>,
    spine_files: &[String],
    rich_meta: &RichEpubMetadata,
    title_sort: Option<&str>,
    author_sort: Option<&str>,
    cover_res_name: Option<&str>,
    cover_template_eid: Option<i64>,
    title: &str,
    author: &str,
    language: &str,
    rtl: bool,
    identity: &str,
    asin: Option<&str>,
    collect_pid_runs: bool,
) -> (KfxContainer, i64, Vec<PidTextRun>) {
    let id_uuid = Uuid::parse_str(identity).unwrap_or_else(|_| Uuid::new_v4());
    let synthetic_id = id_uuid.simple().to_string().to_uppercase();
    let (effective_id, cde_content_type) = resolve_asin_and_cde(asin, synthetic_id, "EBOK", "PDOC");
    let container_id = make_container_id(&format!("epub:{identity}"));

    let mut symtab = SymbolTable::new();
    let mut entities: Vec<KfxEntity> = Vec::new();
    let mut next_eid = builder.next_eid;
    let mut alloc_extra_eid = || -> i64 {
        let e = next_eid;
        next_eid += 1;
        e
    };

    let mut dependencies: Vec<IonValue> = Vec::new();

    // Intern image resources & raw blobs first so `$157` styles can resolve `$479 background_image` SIDs.
    let mut res_sid_map: FxHashMap<String, u32> = FxHashMap::default();
    let mut has_hdv_image = false;
    let mut has_jpeg_rst_marker = false;
    for asset in builder.images {
        if asset.width.max(asset.height) > 1920 {
            has_hdv_image = true;
        }
        if asset.format_sid == 285 && asset.has_rst_marker {
            has_jpeg_rst_marker = true;
        }
        let res_sid = symtab.intern(&asset.res_name);
        let raw_sid = symtab.intern(&asset.raw_name);
        res_sid_map.insert(asset.res_name, res_sid);

        entities.push(KfxEntity {
            ftype: 164,
            fid: Some(res_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (161, IonValue::Symbol(asset.format_sid)),
                (165, IonValue::String(asset.raw_name)),
                (422, IonValue::Int(asset.width as i128)),
                (423, IonValue::Int(asset.height as i128)),
                (175, IonValue::Symbol(res_sid)),
            ])),
        });
        entities.push(KfxEntity {
            ftype: SID_RAW_MEDIA,
            fid: Some(raw_sid),
            payload: EntityPayload::RawBlob(asset.blob),
        });
        dependencies.push(IonValue::Struct(vec![
            (155, IonValue::Symbol(res_sid)),
            (254, IonValue::List(vec![IonValue::Symbol(raw_sid)])),
        ]));
    }

    // Intern native KFX `$263 gradient` entities so `$157` styles can resolve `$71 fill_gradient` SIDs.
    let mut grad_sid_map: FxHashMap<String, u32> = FxHashMap::default();
    for (grad_name, grad) in builder.native_gradients {
        let grad_sid = symtab.intern(&grad_name);
        if let Some(payload) = native_gradient_to_ion(&grad, grad_sid) {
            grad_sid_map.insert(grad_name, grad_sid);
            entities.push(KfxEntity {
                ftype: 263,
                fid: Some(grad_sid),
                payload: EntityPayload::Ion(payload),
            });
        }
    }

    // Style table deduplication
    let mut style_sids: FxHashMap<StyleKey, u32> = FxHashMap::default();
    let mut style_defs: Vec<(u32, IonValue)> = Vec::new();
    let mut has_advanced_style = false;
    let mut intern_style = |symtab: &mut SymbolTable, key: &StyleKey| -> u32 {
        if let Some(&sid) = style_sids.get(key) {
            return sid;
        }
        if key.has_advanced_box_style() {
            has_advanced_style = true;
        }
        let name = format!("s{}", style_defs.len());
        let sid = symtab.intern(&name);
        let ion = key.to_ion(sid, &res_sid_map, &grad_sid_map);
        style_sids.insert(key.clone(), sid);
        style_defs.push((sid, ion));
        sid
    };

    // Anchor table deduplication
    let mut anchor_sids: FxHashMap<String, u32> = FxHashMap::default();
    let mut anchor_defs: Vec<(u32, IonValue)> = Vec::new();
    let targets_ref = &builder.targets;
    let mut intern_anchor = |symtab: &mut SymbolTable, href: &str| -> Option<u32> {
        if let Some(&sid) = anchor_sids.get(href) {
            return Some(sid);
        }
        let (sid, val) = if href.starts_with("http://")
            || href.starts_with("https://")
            || href.starts_with("mailto:")
        {
            let name = format!("a{}", anchor_defs.len());
            let sid = symtab.intern(&name);
            let val = IonValue::Struct(vec![
                (180, IonValue::Symbol(sid)),
                (186, IonValue::String(href.to_owned())),
            ]);
            (sid, val)
        } else {
            let target_eid = resolve_target_eid(targets_ref, href)?;
            let name = format!("a{}", anchor_defs.len());
            let sid = symtab.intern(&name);
            let val = IonValue::Struct(vec![
                (180, IonValue::Symbol(sid)),
                (
                    183,
                    IonValue::Struct(vec![(155, IonValue::Int(target_eid as i128))]),
                ),
            ]);
            (sid, val)
        };
        anchor_sids.insert(href.to_owned(), sid);
        anchor_defs.push((sid, val));
        Some(sid)
    };

    // Content string chunking ($145)
    let mut content_frags: Vec<(u32, Vec<String>)> = Vec::new();
    let mut current_chunk_bytes = 0usize;
    let mut intern_content = |symtab: &mut SymbolTable, text: String| -> IonValue {
        let len = text.len();
        if content_frags.is_empty() || current_chunk_bytes >= MAX_CONTENT_FRAGMENT_SIZE {
            let name = format!("content_{}", content_frags.len() + 1);
            let sid = symtab.intern(&name);
            content_frags.push((sid, Vec::new()));
            current_chunk_bytes = 0;
        }
        let (frag_sid, strings) = content_frags.last_mut().unwrap();
        let idx = strings.len() as i128;
        strings.push(text);
        current_chunk_bytes += len;
        IonValue::Struct(vec![
            (SID_NAME, IonValue::Symbol(*frag_sid)),
            (403, IonValue::Int(idx)),
        ])
    };

    // Ruby ($756 ruby_content) accumulator
    let ruby_frag_sid = builder.has_ruby.then(|| symtab.intern("ruby_content_0"));
    let ruby_text_style_sid = builder.has_ruby.then(|| {
        intern_style(
            &mut symtab,
            &StyleKey {
                font_size_milli: 500,
                line_height_milli: 1000,
                ..Default::default()
            },
        )
    });
    let mut ruby_entries: Vec<IonValue> = Vec::new();

    // Shared KVG path bundle ($692) — emit only when at least one section actually emits KVG/Math shapes.
    let needs_path_bundle = !builder.path_bundle.is_empty()
        && builder
            .sections
            .iter()
            .any(|sec| items_use_path_bundle(&sec.items));
    let path_bundle_sid = if needs_path_bundle {
        let sid = symtab.intern("path_bundle_0");
        entities.push(KfxEntity {
            ftype: 692,
            fid: Some(sid),
            payload: EntityPayload::Ion(builder.path_bundle.to_ion(sid)),
        });
        Some(sid)
    } else {
        None
    };

    // Embedded Publisher Fonts ($262 root fragment + $418 bcRawFont)
    let has_embedded_fonts = !embedded_fonts.is_empty();
    for font in embedded_fonts {
        let font_raw_sid = symtab.intern(&font.kfx_location);
        entities.push(KfxEntity {
            ftype: 262,
            fid: None,
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (11, IonValue::String(font.family)),
                (12, IonValue::Symbol(if font.italic { 382 } else { 350 })),
                (13, IonValue::Symbol(if font.bold { 362 } else { 350 })),
                (165, IonValue::String(font.kfx_location)),
            ])),
        });
        entities.push(KfxEntity {
            ftype: SID_RAW_FONT,
            fid: Some(font_raw_sid),
            payload: EntityPayload::Raw(font.bytes),
        });
    }

    let doc_is_jp_vertical =
        (rtl && language.to_ascii_lowercase().starts_with("ja")) || builder.has_vertical_writing;
    let doc_writing_mode_sid: u32 = if doc_is_jp_vertical { 559 } else { 557 };
    let first_section_template_eid = builder.sections.first().map(|s| s.template_eid);

    let mut sec_state = SectionEmitState::new(builder.sections.len());
    emit_sections(
        builder.sections,
        doc_writing_mode_sid,
        &res_sid_map,
        path_bundle_sid,
        ruby_frag_sid,
        ruby_text_style_sid,
        collect_pid_runs,
        &mut symtab,
        &mut entities,
        &mut dependencies,
        &mut ruby_entries,
        &mut intern_style,
        &mut intern_anchor,
        &mut intern_content,
        &mut alloc_extra_eid,
        &mut sec_state,
    );

    // Trailing sentinel for $265
    sec_state.pid_offsets.push(IonValue::Struct(vec![
        (184, IonValue::Int(sec_state.cur_pid as i128)),
        (185, IonValue::Int(0)),
    ]));

    if sec_state.location_entries.is_empty()
        && let Some(first_tpl_eid) = first_section_template_eid
    {
        sec_state.location_entries.push(IonValue::Struct(vec![
            (155, IonValue::Int(first_tpl_eid as i128)),
            (143, IonValue::Int(0)),
        ]));
    }

    // Emit $756 ruby_content fragment if any ruby annotations were collected
    let emitted_ruby = !ruby_entries.is_empty();
    if let Some(rsid) = ruby_frag_sid
        && emitted_ruby
    {
        entities.push(KfxEntity {
            ftype: 756,
            fid: Some(rsid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (757, IonValue::Symbol(rsid)),
                (146, IonValue::List(ruby_entries)),
            ])),
        });
    }

    // Add $145 content fragments, $157 styles, $266 anchors
    for (sid, strings) in content_frags {
        entities.push(KfxEntity {
            ftype: 145,
            fid: Some(sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (SID_NAME, IonValue::Symbol(sid)),
                (
                    146,
                    IonValue::List(strings.into_iter().map(IonValue::String).collect()),
                ),
            ])),
        });
    }
    for (sid, ion) in style_defs
        .into_iter()
        .chain(sec_state.illustrated_style_defs)
    {
        entities.push(KfxEntity {
            ftype: 157,
            fid: Some(sid),
            payload: EntityPayload::Ion(ion),
        });
    }
    for (sid, ion) in anchor_defs
        .into_iter()
        .chain(sec_state.illustrated_anchor_defs)
    {
        entities.push(KfxEntity {
            ftype: 266,
            fid: Some(sid),
            payload: EntityPayload::Ion(ion),
        });
    }

    let nav_containers = build_book_navigation_containers(
        &mut symtab,
        &builder.headings,
        &builder.targets,
        &builder.figure_entries,
        &builder.table_entries,
        toc_entries,
        page_list,
        landmarks,
        nav_loi,
        nav_lot,
        spine_files,
        cover_template_eid,
    );

    let reading_order = IonValue::List(vec![IonValue::Struct(vec![
        (178, IonValue::Symbol(351)),
        (
            170,
            IonValue::List(
                sec_state
                    .section_sids
                    .into_iter()
                    .map(IonValue::Symbol)
                    .collect(),
            ),
        ),
    ])]);

    let is_jp_vertical =
        (rtl && language.to_ascii_lowercase().starts_with("ja")) || builder.has_vertical_writing;
    let has_mixed_writing = builder.has_vertical_writing && builder.has_horizontal_writing;

    // $585 content_features
    entities.push(build_content_features_entity(ContentFeatureFlags {
        language,
        is_jp_vertical,
        has_mixed_writing,
        has_advanced_style,
        has_tables: sec_state.has_tables,
        emitted_ruby,
        has_mathml: builder.has_mathml,
        has_hdv_image,
        has_jpeg_rst_marker,
        max_section_pid_count: sec_state.max_section_pid_count,
        has_illustrated_layout: builder.has_illustrated_layout,
        has_conditional_illustrated: sec_state.has_conditional_illustrated,
    }));

    // $490 book_metadata
    entities.push(build_book_metadata_entity(
        &effective_id,
        &container_id,
        identity,
        cde_content_type,
        language,
        has_embedded_fonts,
        title,
        author,
        cover_res_name,
        rich_meta,
        title_sort,
        author_sort,
        builder.has_illustrated_layout,
    ));

    // $258 metadata
    entities.push(KfxEntity {
        ftype: 258,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(169, reading_order.clone())])),
    });

    // $538 document_data
    entities.push(build_document_data_entity(
        is_jp_vertical,
        rtl,
        next_eid,
        reading_order,
        sec_state.semantic_groups,
    ));

    // $389 book_navigation
    entities.push(KfxEntity {
        ftype: 389,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(vec![IonValue::Struct(vec![
            (178, IonValue::Symbol(351)),
            (392, IonValue::List(nav_containers)),
        ])])),
    });

    // $264, $265, $550, $395
    entities.push(KfxEntity {
        ftype: 264,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(sec_state.pos_map_entries)),
    });
    entities.push(KfxEntity {
        ftype: 265,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(sec_state.pid_offsets)),
    });
    entities.push(KfxEntity {
        ftype: 550,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(vec![IonValue::Struct(vec![(
            182,
            IonValue::List(sec_state.location_entries),
        )])])),
    });
    entities.push(KfxEntity {
        ftype: 395,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(247, IonValue::List(Vec::new()))])),
    });

    // $419 container_entity_map
    let contains: Vec<IonValue> = entities
        .iter()
        .filter_map(|e| e.fid.map(IonValue::Symbol))
        .collect();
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

    entities.sort_by_key(|e| (fragment_order(e.ftype), e.fid.unwrap_or(0)));

    let container = KfxContainer {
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
    (container, sec_state.cur_pid, sec_state.pid_runs)
}
