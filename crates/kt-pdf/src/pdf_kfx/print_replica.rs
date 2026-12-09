use super::{
    SID_ENTITY_MAP, SID_RAW_MEDIA,
    inspect::inspect_pdf_and_nodes_from_source,
    print_replica_nav::{
        build_print_replica_features_entity, build_print_replica_metadata_entity,
        build_print_replica_navigation_entity,
    },
    print_replica_pages::{build_print_replica_page_entities, resolve_print_replica_cover},
    print_replica_thumbs::{jpeg_has_rst_marker, render_print_replica_thumbnails_and_cover},
};
use crate::{pdf_comic::PdfComicDocument, pdf_lowlevel::PdfFileIndex};
use anyhow::{Context, Result, bail};
use kt_core::progress::format_bytes_progress;
use kt_epub::epub_kfx::EpubCompileOverrides;
use kt_ion::{IonValue, SymbolTable};
use kt_kfx::kfx::{
    EntityPayload, KINDLE_KFX_HARD_MAX_BYTES, KfxContainer, KfxEntity, ValidationSummary,
    fragment_order, make_container_id, resolve_asin_and_cde,
};
use kt_media::{covers::generate_typographic_cover_jpeg, images::MediaBlob};
use std::{collections::HashMap, fs, path::Path};
use uuid::Uuid;

/// Compile a DRM-free PDF directly into a native Kindle **Print Replica KFX**
/// (`$565 pdf`, `$564 page_index`, `yj_fixed_layout: 2`, `yj_pdf_support: 1`, `yj_textbook: 1`).
#[allow(clippy::too_many_arguments)]
pub fn compile_pdf_to_kfx<F>(
    pdf_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    compile_pdf_to_kfx_with_overrides(
        pdf_path,
        output,
        title,
        author,
        identity,
        asin,
        &EpubCompileOverrides::default(),
        progress,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compile_pdf_to_kfx_with_overrides<F>(
    pdf_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    overrides: &EpubCompileOverrides<'_>,
    progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    Ok(compile_pdf_to_kfx_with_overrides_and_cover(
        pdf_path, output, title, author, identity, asin, overrides, false, progress,
    )?
    .0)
}

/// Single-open Print Replica KFX compiler: parses `PdfFileIndex` and `/Pages` once, then renders
/// all page thumbnails AND optionally extracts the embedded/raster PDF cover concurrently using the
/// same [`PdfComicDocument`] (eliminating 2 redundant PDF opens and 1 redundant `hayro::Pdf` parse).
/// Returns `(summary, extracted_cover_jpeg)`.
#[allow(clippy::too_many_arguments)]
pub fn compile_pdf_to_kfx_with_overrides_and_cover<F>(
    pdf_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    overrides: &EpubCompileOverrides<'_>,
    extract_cover_when_missing: bool,
    mut progress: F,
) -> Result<(ValidationSummary, Option<Vec<u8>>)>
where
    F: FnMut(&str, f32),
{
    progress("Opening PDF index & page tree…", 0.02);
    let pdf_len = fs::metadata(pdf_path)
        .with_context(|| format!("Couldn't stat PDF {}", pdf_path.display()))?
        .len();
    if pdf_len >= KINDLE_KFX_HARD_MAX_BYTES {
        bail!(
            "This PDF is {:.2} GiB, which exceeds Kindle's 2 GiB Print Replica KFX limit. \
             Use Comic / Image mode (which auto-splits large files into multi-part volumes) or split the PDF first.",
            pdf_len as f64 / (1024.0 * 1024.0 * 1024.0)
        );
    }
    let index = PdfFileIndex::open(pdf_path)?;
    if index.is_encrypted() {
        bail!("Encrypted or DRM-protected PDFs are not supported.");
    }
    let (meta, page_nodes) = {
        let mut file_opt = index.open_file_if_seeking()?;
        let mut reader = index.reader(file_opt.as_mut());
        inspect_pdf_and_nodes_from_source(&mut reader, title)?
    };
    let total_pages = meta.page_count;
    progress(
        &format!(
            "Inspecting PDF structure & page boxes ({total_pages} {})",
            if total_pages == 1 { "page" } else { "pages" }
        ),
        0.06,
    );
    let need_extract_cover = extract_cover_when_missing && overrides.custom_cover_jpeg.is_none();

    // Render crisp per-page JPEG thumbnails (160x240 max) and optional cover concurrently on ONE doc.
    let (mut page_thumbs, mut extracted_pdf_cov) = if let Ok(doc) =
        PdfComicDocument::from_indexed(pdf_path, index, &page_nodes, HashMap::new(), None)
    {
        render_print_replica_thumbnails_and_cover(
            pdf_path,
            &doc,
            total_pages,
            need_extract_cover,
            &mut progress,
        )
    } else {
        (vec![None; total_pages], None)
    };
    if need_extract_cover
        && extracted_pdf_cov.is_none()
        && overrides.auto_generate_cover
        && let Ok(generated) = generate_typographic_cover_jpeg(title, author, overrides.series)
    {
        extracted_pdf_cov = Some(generated);
    }
    let has_thumbnails = page_thumbs.iter().any(Option::is_some);

    let id_uuid = Uuid::parse_str(identity).context("Invalid PDF book identity")?;
    let synthetic_id = id_uuid.simple().to_string().to_uppercase();
    let (effective_id, cde_content_type) = resolve_asin_and_cde(asin, synthetic_id, "EBOK", "PDOC");
    let container_id = make_container_id(&format!("pdf:{identity}"));

    let mut symtab = SymbolTable::new();
    let pdf_raw_sid = symtab.intern("resource/book.pdf");
    let cover_res_sid = symtab.intern("e_cover");
    let cover_raw_sid = symtab.intern("resource/cover.jpg");
    let nav_landmarks_sid = symtab.intern("nav_landmarks");
    let nav_pagelist_sid = symtab.intern("nav_page_list");
    let nav_toc_sid = (!meta.outlines.is_empty()).then(|| symtab.intern("nav_toc"));
    let nav_thumbs_sid = has_thumbnails.then(|| symtab.intern("nav_thumbnails"));
    let nav_scrubbers_sid = has_thumbnails.then(|| symtab.intern("nav_scrubbers"));

    let mut entities: Vec<KfxEntity> = Vec::new();
    let mut contains: Vec<IonValue> = Vec::with_capacity(total_pages * 5 + 4);
    let mut dependencies: Vec<IonValue> = Vec::with_capacity(total_pages * 3 + 2);

    // Stream single shared PDF raw payload directly from disk + library cover JPEG
    entities.push(KfxEntity {
        ftype: SID_RAW_MEDIA,
        fid: Some(pdf_raw_sid),
        payload: EntityPayload::RawBlob(MediaBlob::Spool {
            path: pdf_path.to_path_buf(),
            offset: 0,
            len: pdf_len,
        }),
    });
    contains.push(IonValue::Symbol(pdf_raw_sid));

    let (cover_jpg, cover_w, cover_h) = resolve_print_replica_cover(
        &meta,
        title,
        author,
        overrides,
        extracted_pdf_cov.as_deref(),
    )?;
    let cover_has_rst = jpeg_has_rst_marker(&cover_jpg);
    entities.push(KfxEntity {
        ftype: 164,
        fid: Some(cover_res_sid),
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (161, IonValue::Symbol(285)),
            (162, IonValue::String("image/jpg".into())),
            (165, IonValue::String("resource/cover.jpg".into())),
            (422, IonValue::dec_int(cover_w)),
            (423, IonValue::dec_int(cover_h)),
            (175, IonValue::Symbol(cover_res_sid)),
        ])),
    });
    entities.push(KfxEntity {
        ftype: SID_RAW_MEDIA,
        fid: Some(cover_raw_sid),
        payload: EntityPayload::Raw(cover_jpg),
    });
    contains.push(IonValue::Symbol(cover_res_sid));
    contains.push(IonValue::Symbol(cover_raw_sid));
    dependencies.push(IonValue::Struct(vec![
        (155, IonValue::Symbol(cover_res_sid)),
        (254, IonValue::List(vec![IonValue::Symbol(cover_raw_sid)])),
    ]));

    let page_out = build_print_replica_page_entities(
        &meta,
        &mut page_thumbs,
        pdf_raw_sid,
        cover_has_rst,
        &mut symtab,
        &mut entities,
        &mut contains,
        &mut dependencies,
        &mut progress,
    );

    let reading_order = IonValue::List(vec![IonValue::Struct(vec![
        (178, IonValue::Symbol(351)),
        (
            170,
            IonValue::List(
                page_out
                    .section_sids
                    .into_iter()
                    .map(IonValue::Symbol)
                    .collect(),
            ),
        ),
    ])]);

    entities.push(build_print_replica_features_entity(
        has_thumbnails,
        page_out.has_jpg_rst_marker,
    ));
    entities.push(build_print_replica_metadata_entity(
        &meta,
        title,
        author,
        identity,
        &effective_id,
        cde_content_type,
        &container_id,
        overrides,
    ));
    entities.push(KfxEntity {
        ftype: 258,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(169, reading_order.clone())])),
    });
    entities.push(KfxEntity {
        ftype: 538,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (16, IonValue::dec_int(16)),
            (560, IonValue::Symbol(557)),
            (8, IonValue::Int(1000 + (total_pages as i128) * 3)),
            (192, IonValue::Symbol(376)),
            (581, IonValue::Symbol(441)),
            (169, reading_order),
        ])),
    });
    entities.push(build_print_replica_navigation_entity(
        &meta,
        &page_out.page_eids,
        &page_out.thumb_res_sids,
        nav_toc_sid,
        nav_pagelist_sid,
        nav_thumbs_sid,
        nav_scrubbers_sid,
        nav_landmarks_sid,
    ));
    entities.push(KfxEntity {
        ftype: 264,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(page_out.positions)),
    });
    entities.push(KfxEntity {
        ftype: 265,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(page_out.offsets)),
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

    entities.sort_by_key(|e| (fragment_order(e.ftype), e.fid.unwrap_or(0)));
    progress("Streaming Print Replica KFX to disk", 0.80);
    let mut container = KfxContainer {
        container_id,
        creator_app: "Kindle Thing".into(),
        creator_version: env!("CARGO_PKG_VERSION").into(),
        symtab,
        format_capabilities: IonValue::List(Vec::new()),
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
                format_bytes_progress("Streaming Print Replica KFX to disk", written, total);
            progress(&label, 0.80 + 0.19 * frac);
        })?;
    progress("Print Replica PDF ready", 1.0);
    Ok((
        ValidationSummary {
            content_hash,
            bytes,
            pages: total_pages,
        },
        extracted_pdf_cov,
    ))
}
