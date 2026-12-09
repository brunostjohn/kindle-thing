use super::{
    ComicBuildCtx, ComicFlags, ComicKfxOptions, ResourceIds, SID_ENTITY_MAP, SectionPlan,
    media_pack::{
        pack_custom_cover_resource, pack_page_resources, pack_panel_crop_cards,
        render_and_pack_text_popups,
    },
    metadata::{MetadataInputs, emit_metadata_and_document_data},
    navigation::{NavInputs, emit_book_navigation},
    page_nodes::PageNodeInputs,
    plan_and_derive::{build_section_plans, derive_page_assets_parallel},
    sections::emit_all_sections,
};
use crate::kfx::{
    EntityPayload, KfxContainer, KfxEntity, ValidationSummary, fragment_order, make_container_id,
    resolve_asin_and_cde,
};
use anyhow::{Context, Result, bail};
use kt_core::progress::format_bytes_progress;
use kt_ion::{IonValue, SID_VERSION, SymbolTable};
use kt_media::{
    images::{MediaSpool, PreparedPage, check_cancelled},
    tiles::PrecomputedPageAssets,
};
use rustc_hash::FxHashMap;
use std::{
    path::Path,
    sync::{Mutex, atomic::AtomicBool},
};
use uuid::Uuid;

/// Complete next-generation fixed-layout KFX writer supporting ALL 9 comic/manga/webtoon
/// features plus Switchable Dual Reading Orders (`$701`/`$702`) for fixed-layout EPUBs.
#[allow(clippy::too_many_arguments)]
pub fn write_comic_kfx_with_options<F>(
    pages: &mut [PreparedPage],
    output: &Path,
    title: &str,
    author: &str,
    direction: &str,
    identity: &str,
    asin: Option<&str>,
    options: &ComicKfxOptions,
    progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    write_comic_kfx_with_options_cancellable(
        pages, output, title, author, direction, identity, asin, options, None, None, None,
        progress,
    )
}

/// Cancellable comic KFX writer that reuses Stage 1 precomputed thumbnails / Guided View panels /
/// HDV tiles and shares a single `MediaSpool` across Stage 1 and Stage 2.
#[allow(clippy::too_many_arguments)]
pub fn write_comic_kfx_with_options_cancellable<F>(
    pages: &mut [PreparedPage],
    output: &Path,
    title: &str,
    author: &str,
    direction: &str,
    identity: &str,
    asin: Option<&str>,
    options: &ComicKfxOptions,
    precomputed: Option<&mut [PrecomputedPageAssets]>,
    shared_spool: Option<&Mutex<MediaSpool>>,
    cancel: Option<&AtomicBool>,
    mut progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    check_cancelled(cancel)?;
    if pages.is_empty() {
        bail!("A comic needs at least one image.");
    }
    if direction != "rtl" && direction != "ltr" {
        bail!("Unknown reading direction.");
    }
    let rtl = direction == "rtl";
    let total_pages = pages.len();

    // Multi-core bounded-RAM preprocessing pass: Guided View panels, spooled HDV tiles, and thumbnails.
    let local_spool: Option<Mutex<MediaSpool>> = shared_spool
        .is_none()
        .then(|| Mutex::new(MediaSpool::new(output.with_extension("derived.spool"))));
    let active_spool = shared_spool.or(local_spool.as_ref()).unwrap();
    let (mut derived, ran_stage2) = derive_page_assets_parallel(
        pages,
        options,
        rtl,
        precomputed,
        active_spool,
        cancel,
        &mut progress,
    )?;
    if (ran_stage2 || shared_spool.is_some())
        && let Ok(mut guard) = active_spool.lock()
    {
        guard.flush()?;
    }
    check_cancelled(cancel)?;

    let id_uuid = Uuid::parse_str(identity).context("Invalid comic book identity")?;
    let synthetic_id = id_uuid.simple().to_string().to_uppercase();
    let (effective_id, cde_content_type) = resolve_asin_and_cde(
        asin,
        synthetic_id,
        if options.is_magazine { "MAGZ" } else { "EBOK" },
        if options.is_magazine { "MAGZ" } else { "PDOC" },
    );
    let container_id = make_container_id(&format!("comic:{identity}"));

    let plans = build_section_plans(pages, &options.page_annotations, options.facing_pages, rtl);
    let has_facing_spread = plans
        .iter()
        .any(|p| matches!(p, SectionPlan::FacingPair { .. }));
    let has_dps = plans
        .iter()
        .any(|p| matches!(p, SectionPlan::Single { is_dps: true, .. }));
    let has_text_popups = options
        .page_annotations
        .iter()
        .take(total_pages)
        .any(|a| a.popups.iter().any(|p| !p.text.trim().is_empty()));
    let has_guided_view_panels = !has_text_popups && derived.iter().any(|d| !d.panels.is_empty());
    let has_hdv_tiles = derived.iter().any(|d| d.hdv_tiles.is_some());
    let has_hdv_overlapped_tiles = derived
        .iter()
        .any(|d| d.hdv_tiles.as_ref().is_some_and(|t| t.padding > 0));
    let has_thumbnails = derived.iter().any(|d| d.thumbnail_jpeg.is_some());
    let has_dual_reading_order = options.is_magazine
        && cde_content_type == "MAGZ"
        && options.page_annotations.iter().take(total_pages).any(|a| {
            a.reflow_text
                .as_deref()
                .is_some_and(|t| !t.trim().is_empty())
        });

    let flags = ComicFlags {
        rtl,
        has_facing_spread,
        has_dps,
        has_text_popups,
        has_guided_view_panels,
        has_hdv_tiles,
        has_hdv_overlapped_tiles,
        has_thumbnails,
        has_dual_reading_order,
    };

    let mut symtab = SymbolTable::new();
    let nav_id = symtab.intern(&Uuid::new_v5(&id_uuid, b"nav").to_string());
    let has_chapters = pages.iter().any(|p| p.chapter.is_some());
    let toc_nav_id = has_chapters.then(|| symtab.intern("nav_toc"));
    let thumbs_nav_id = has_thumbnails.then(|| symtab.intern("nav_thumbnails"));
    let scrubbers_nav_id = has_thumbnails.then(|| symtab.intern("nav_scrubbers"));

    let res_ids = ResourceIds {
        resource_ids: (0..total_pages)
            .map(|i| symtab.intern(&format!("e{i}")))
            .collect(),
        raw_ids: (0..total_pages)
            .map(|i| symtab.intern(&format!("resource/rsrc{i}")))
            .collect(),
        hdv_res_ids: (0..total_pages)
            .map(|i| {
                derived[i]
                    .hdv_tiles
                    .as_ref()
                    .map(|_| symtab.intern(&format!("e{i}-hd")))
            })
            .collect(),
        thumb_res_ids: (0..total_pages)
            .map(|i| {
                derived[i]
                    .thumbnail_jpeg
                    .as_ref()
                    .map(|_| symtab.intern(&format!("e{i}_thumb")))
            })
            .collect(),
        thumb_raw_ids: (0..total_pages)
            .map(|i| {
                derived[i]
                    .thumbnail_jpeg
                    .as_ref()
                    .map(|_| symtab.intern(&format!("resource/rsrc{i}_thumb.jpg")))
            })
            .collect(),
    };

    let mut ctx = ComicBuildCtx {
        symtab,
        entities: Vec::new(),
        contains: Vec::with_capacity(total_pages * 6),
        dependencies: Vec::with_capacity(total_pages * 4),
        gv_style_map: FxHashMap::default(),
        backdrop_style_map: FxHashMap::default(),
        next_eid: 1000,
        has_jpeg_rst_marker: false,
        ion_enc: kt_ion::IonEncoder::with_capacity(4096),
    };

    let popup_content_sid = has_dual_reading_order.then(|| ctx.symtab.intern("content_1"));
    let reflow_text_style_sid = if has_dual_reading_order {
        let sid = ctx.symtab.intern("s_reflow_text");
        ctx.entities.push(KfxEntity {
            ftype: 157,
            fid: Some(sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (173, IonValue::Symbol(sid)),
                (
                    16,
                    IonValue::Struct(vec![
                        (307, IonValue::dec_int(1)),
                        (306, IonValue::Symbol(505)),
                    ]),
                ),
                (
                    42,
                    IonValue::Struct(vec![
                        (307, IonValue::dec_from_f64(1.2)),
                        (306, IonValue::Symbol(310)),
                    ]),
                ),
            ])),
        });
        ctx.contains.push(IonValue::Symbol(sid));
        Some(sid)
    } else {
        None
    };

    let (pack_start, pack_span, popup_start, popup_span, layout_start, layout_span, stream_start) =
        if ran_stage2 {
            (
                0.38f32, 0.24f32, 0.62f32, 0.06f32, 0.68f32, 0.10f32, 0.78f32,
            )
        } else {
            (
                0.02f32, 0.48f32, 0.50f32, 0.08f32, 0.58f32, 0.18f32, 0.76f32,
            )
        };

    let panel_card_resources = if has_text_popups {
        pack_panel_crop_cards(&mut ctx, pages, &derived)
    } else {
        FxHashMap::default()
    };

    pack_page_resources(
        &mut ctx,
        pages,
        &mut derived,
        &res_ids,
        cancel,
        pack_start,
        pack_span,
        &mut progress,
    )?;

    let cover_image_name = pack_custom_cover_resource(&mut ctx, options);
    let popup_card_resources = render_and_pack_text_popups(
        &mut ctx,
        options,
        total_pages,
        cancel,
        popup_start,
        popup_span,
        &mut progress,
    );

    let node_inputs = PageNodeInputs {
        pages,
        derived: &derived,
        options,
        res_ids: &res_ids,
        panel_card_resources: &panel_card_resources,
        popup_card_resources: &popup_card_resources,
        has_text_popups,
    };
    let sec_out = emit_all_sections(
        &mut ctx,
        &node_inputs,
        &plans,
        has_dual_reading_order,
        popup_content_sid,
        reflow_text_style_sid,
        layout_start,
        layout_span,
        &mut progress,
    );

    emit_metadata_and_document_data(
        &mut ctx,
        &MetadataInputs {
            title,
            author,
            identity,
            effective_id: &effective_id,
            cde_content_type,
            container_id: &container_id,
            cover_image_name,
            options,
            flags: &flags,
            page_list_targets: &sec_out.page_list_targets,
            reflow_section_sids: &sec_out.reflow_section_sids,
            fixed_section_sids: &sec_out.fixed_section_sids,
            switch_mappings: &sec_out.switch_mappings,
        },
    );

    emit_book_navigation(
        &mut ctx,
        &NavInputs {
            pages,
            nav_id,
            toc_nav_id,
            thumbs_nav_id,
            scrubbers_nav_id,
            thumb_res_ids: &res_ids.thumb_res_ids,
            page_first_eids: &sec_out.page_first_eids,
            section_first_eids: &sec_out.section_first_eids,
            page_list_targets: &sec_out.page_list_targets,
            reflow_section_sids: &sec_out.reflow_section_sids,
            switch_mappings: &sec_out.switch_mappings,
        },
    );

    // $264, $265, $550, $395, $419
    ctx.entities.push(KfxEntity {
        ftype: 264,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(sec_out.positions)),
    });
    ctx.entities.push(KfxEntity {
        ftype: 265,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(sec_out.offsets)),
    });
    if !options.is_magazine {
        ctx.entities.push(KfxEntity {
            ftype: 550,
            fid: None,
            payload: EntityPayload::Ion(IonValue::List(vec![IonValue::Struct(vec![(
                182,
                IonValue::List(sec_out.locations),
            )])])),
        });
    }
    ctx.entities.push(KfxEntity {
        ftype: 395,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(247, IonValue::List(Vec::new()))])),
    });
    ctx.entities.push(KfxEntity {
        ftype: SID_ENTITY_MAP,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (
                252,
                IonValue::List(vec![IonValue::Struct(vec![
                    (155, IonValue::String(container_id.clone())),
                    (181, IonValue::List(ctx.contains)),
                ])]),
            ),
            (253, IonValue::List(ctx.dependencies)),
        ])),
    });

    ctx.entities
        .sort_by_key(|e| (fragment_order(e.ftype), e.fid.unwrap_or(0)));

    check_cancelled(cancel)?;
    progress("Building the comic · streaming KFX to disk", stream_start);
    let format_capabilities = if sec_out.emitted_content_fragment {
        IonValue::List(vec![IonValue::Struct(vec![
            (492, IonValue::String("kfxgen.textBlock".into())),
            (SID_VERSION, IonValue::Int(1)),
        ])])
    } else {
        IonValue::List(Vec::new())
    };
    let mut container = KfxContainer {
        container_id,
        creator_app: "Kindle Thing".into(),
        creator_version: env!("CARGO_PKG_VERSION").into(),
        symtab: ctx.symtab,
        format_capabilities,
        entities: ctx.entities,
    };
    let stream_span = 0.99 - stream_start;
    let (expected_len, payload_sha1) =
        container.write_to_file_with_progress(output, |written, total| {
            let frac = if total > 0 {
                (written as f32 / total as f32).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let label =
                format_bytes_progress("Building the comic · streaming KFX to disk", written, total);
            progress(&label, stream_start + stream_span * frac);
        })?;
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
