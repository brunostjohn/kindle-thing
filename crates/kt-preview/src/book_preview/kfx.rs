use super::{
    cache::CachedBookSource,
    helpers::{
        apply_chapter_lead_drop_cap, build_processing_badges, compute_effective_css,
        resolve_cover_raster, resolve_display_title,
    },
    types::{
        BookPreviewBlock, BookPreviewContent, BookPreviewOutput, BookPreviewRequest,
        BookPreviewSectionSummary, BookPreviewSpan,
    },
};
use anyhow::{Context, Result};
use kt_core::text::collapse_whitespace;
use kt_epub::typography::{CustomCssOverrides, TypographyConfig};
use kt_ion::IonValue;
use kt_kfx::kfx::KfxContainer;
use std::path::Path;

pub(super) fn open_kfx_preview(path: &Path, fallback_title: &str) -> Result<CachedBookSource> {
    // O(1)-RAM streaming KFX inspection: never reads multi-GB `$417` media payloads into RAM!
    let (meta, cover) = KfxContainer::inspect_file(path)
        .with_context(|| format!("Couldn't inspect KFX container {}", path.display()))?;
    let book_title = if meta.title.trim().is_empty() {
        fallback_title.to_owned()
    } else {
        meta.title.trim().to_owned()
    };
    let cover_bytes = cover.map(|(_, bytes)| bytes);

    // Extract readable paragraphs from KFX `$145` content entity directly from file (bounded 8 MiB).
    let mut paragraphs = Vec::new();
    if let Ok(Some(ion)) = KfxContainer::read_root_entity_ion_file(path, 145, 8 * 1024 * 1024) {
        collect_kfx_strings(&ion, &mut paragraphs);
    }
    let author_display = if meta.authors.is_empty() {
        "Unknown author".to_owned()
    } else {
        meta.authors.join(", ")
    };
    let sections = if paragraphs.is_empty() {
        vec![(
            "Book Info".to_owned(),
            vec![
                format!("Title: {book_title}"),
                format!("Author: {author_display}"),
                "This file is already compiled in Kindle KFX format.".to_owned(),
            ],
        )]
    } else {
        paragraphs
            .chunks(40)
            .enumerate()
            .map(|(i, chunk)| (format!("Section {}", i + 1), chunk.to_vec()))
            .collect()
    };

    Ok(CachedBookSource::Kfx {
        sections,
        cover_bytes,
        book_title,
    })
}

fn collect_kfx_strings(val: &IonValue, out: &mut Vec<String>) {
    if out.len() >= 400 {
        return;
    }
    match val {
        IonValue::String(s) => {
            let clean = collapse_whitespace(s);
            if clean.chars().count() >= 12 {
                out.push(clean);
            }
        }
        IonValue::List(items) | IonValue::SExp(items) => {
            for item in items {
                collect_kfx_strings(item, out);
            }
        }
        IonValue::Struct(fields) => {
            for (_, v) in fields {
                collect_kfx_strings(v, out);
            }
        }
        IonValue::Annotated(_, inner) => collect_kfx_strings(inner, out),
        _ => {}
    }
}

pub(super) fn render_kfx_section(
    kfx_sections: &[(String, Vec<String>)],
    embedded_cover: Option<&[u8]>,
    book_title: &str,
    custom_cover: Option<&Path>,
    req: &BookPreviewRequest,
    effective_typography: &TypographyConfig,
    monochrome: bool,
) -> Result<BookPreviewOutput> {
    let has_cover = custom_cover.is_some() || embedded_cover.is_some() || req.auto_generate_covers;
    let cover_offset = usize::from(has_cover);
    let total_sections = kfx_sections.len() + cover_offset;

    let mut sections = Vec::with_capacity(total_sections);
    if has_cover {
        sections.push(BookPreviewSectionSummary {
            index: 0,
            title: "Cover".to_owned(),
            is_cover: true,
        });
    }
    for (i, (title, _)) in kfx_sections.iter().enumerate() {
        sections.push(BookPreviewSectionSummary {
            index: i + cover_offset,
            title: title.clone(),
            is_cover: false,
        });
    }

    let default_index = if !kfx_sections.is_empty() {
        cover_offset
    } else {
        0
    };
    let section_index = req
        .section_index
        .unwrap_or(default_index)
        .min(total_sections - 1);
    let effective_title = resolve_display_title(&req.title, book_title);

    if has_cover && section_index == 0 {
        let (jpeg_bytes, _, _, caption, is_generated) = resolve_cover_raster(
            if req.apply_processing {
                custom_cover
            } else {
                None
            },
            || embedded_cover.map(|b| b.to_vec()),
            req,
            &effective_title,
            monochrome,
        )?;
        let badges = build_processing_badges(
            req,
            false,
            false,
            false,
            custom_cover.is_some(),
            is_generated,
        );
        return Ok(BookPreviewOutput {
            section_index,
            total_sections,
            sections,
            book_title: effective_title,
            is_pdf_print_replica: false,
            is_fixed_layout: false,
            processing_badges: badges,
            content: BookPreviewContent::RasterPage {
                jpeg_bytes,
                caption,
                is_cover: true,
                is_generated_cover: is_generated,
            },
        });
    }

    let (chapter_title, paras) = &kfx_sections[section_index - cover_offset];
    let mut blocks: Vec<BookPreviewBlock> = paras
        .iter()
        .map(|p| BookPreviewBlock::Paragraph {
            spans: vec![BookPreviewSpan {
                text: p.clone(),
                bold: false,
                italic: false,
                code: false,
                strike: false,
                underline: false,
            }],
            align: None,
            is_chapter_lead: false,
        })
        .collect();
    let applied_drop_caps = apply_chapter_lead_drop_cap(
        &mut blocks,
        req.apply_processing && effective_typography.drop_caps,
    );
    let effective_css = compute_effective_css(
        &CustomCssOverrides::default(),
        effective_typography,
        req.apply_processing,
    );
    let badges = build_processing_badges(req, false, false, false, custom_cover.is_some(), false);

    Ok(BookPreviewOutput {
        section_index,
        total_sections,
        sections,
        book_title: effective_title,
        is_pdf_print_replica: false,
        is_fixed_layout: false,
        processing_badges: badges,
        content: BookPreviewContent::Reflow {
            chapter_title: chapter_title.clone(),
            blocks,
            effective_css,
            publisher_sans: false,
            applied_drop_caps,
        },
    })
}
