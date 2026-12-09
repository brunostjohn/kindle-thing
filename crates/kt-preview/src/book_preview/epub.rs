use super::{
    cache::CachedEpub,
    epub_open::{read_epub_entry_bounded, resolve_epub_path},
    helpers::{
        apply_chapter_lead_drop_cap, build_processing_badges, compute_effective_css,
        detect_css_sans_serif, pick_default_reading_section, process_raster_bytes,
        resolve_cover_raster, resolve_display_title,
    },
    html_blocks::{collect_stylesheets, extract_blocks_from_dom},
    types::{
        BookPreviewBlock, BookPreviewContent, BookPreviewOutput, BookPreviewRequest,
        BookPreviewSectionSummary, INLINE_IMAGE_MAX_EDGE, MAX_CHAPTER_BYTES, MAX_CSS_BYTES,
        MAX_IMAGE_ENTRY_BYTES, MAX_INLINE_IMAGES_PER_SECTION, RASTER_PAGE_MAX_EDGE,
    },
};
use anyhow::{Context, Result};
use kt_core::dom_util::parse_html_dom;
use kt_epub::typography::{TypographyConfig, parse_custom_css_overrides};
use std::path::Path;

pub(super) fn render_epub_section(
    epub: &mut CachedEpub,
    custom_cover: Option<&Path>,
    req: &BookPreviewRequest,
    effective_typography: &TypographyConfig,
    monochrome: bool,
) -> Result<BookPreviewOutput> {
    let is_fixed_layout = epub.is_fixed_layout;
    let has_cover_section =
        custom_cover.is_some() || epub.cover_zip_path.is_some() || req.auto_generate_covers;
    let cover_offset = usize::from(has_cover_section);
    let total_sections = epub.spine_paths.len() + cover_offset;

    let mut sections = Vec::with_capacity(total_sections);
    if has_cover_section {
        sections.push(BookPreviewSectionSummary {
            index: 0,
            title: "Cover".to_owned(),
            is_cover: true,
        });
    }
    for (idx, title) in epub.spine_titles.iter().enumerate() {
        sections.push(BookPreviewSectionSummary {
            index: idx + cover_offset,
            title: title.clone(),
            is_cover: false,
        });
    }

    let default_index =
        pick_default_reading_section(&epub.spine_titles, cover_offset, total_sections);
    let section_index = req
        .section_index
        .unwrap_or(default_index)
        .min(total_sections - 1);

    let effective_title = resolve_display_title(&req.title, &epub.book_title);

    if has_cover_section && section_index == 0 {
        let cover_zip_path = epub.cover_zip_path.as_deref();
        let (jpeg_bytes, _, _, caption, is_generated) = resolve_cover_raster(
            if req.apply_processing {
                custom_cover
            } else {
                None
            },
            || {
                cover_zip_path.and_then(|p| {
                    read_epub_entry_bounded(&mut epub.archive, p, MAX_IMAGE_ENTRY_BYTES).ok()
                })
            },
            req,
            &effective_title,
            monochrome,
        )?;
        let badges = build_processing_badges(
            req,
            false,
            false,
            is_fixed_layout,
            custom_cover.is_some(),
            is_generated,
        );
        return Ok(BookPreviewOutput {
            section_index,
            total_sections,
            sections,
            book_title: effective_title,
            is_pdf_print_replica: false,
            is_fixed_layout,
            processing_badges: badges,
            content: BookPreviewContent::RasterPage {
                jpeg_bytes,
                caption,
                is_cover: true,
                is_generated_cover: is_generated,
            },
        });
    }

    let spine_idx = section_index - cover_offset;
    let spine_path = epub.spine_paths[spine_idx].clone();
    let chapter_title = epub.spine_titles[spine_idx].clone();

    let html_bytes = read_epub_entry_bounded(&mut epub.archive, &spine_path, MAX_CHAPTER_BYTES)
        .with_context(|| format!("Couldn't read chapter {spine_path} from EPUB."))?;
    let html = String::from_utf8_lossy(&html_bytes);
    let dom = parse_html_dom(html.as_ref());

    // Collect linked stylesheet paths + inline <style> blocks from THIS chapter only
    let mut css_links = Vec::new();
    let mut inline_css = String::new();
    collect_stylesheets(&dom.document, &mut css_links, &mut inline_css);

    let mut combined_publisher_css = String::new();
    for href in css_links {
        let resolved = resolve_epub_path(&spine_path, &href);
        let text = if let Some(cached) = epub.css_cache.get(&resolved) {
            cached.clone()
        } else {
            let loaded = read_epub_entry_bounded(&mut epub.archive, &resolved, MAX_CSS_BYTES)
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            epub.css_cache.insert(resolved, loaded.clone());
            loaded
        };
        if !text.is_empty() {
            combined_publisher_css.push_str(&text);
            combined_publisher_css.push('\n');
        }
    }
    if !inline_css.is_empty() {
        combined_publisher_css.push_str(&inline_css);
    }

    let mut loaded_images = 0usize;
    let mut image_loader = |raw_src: &str| -> Option<(Vec<u8>, u32, u32)> {
        if loaded_images >= MAX_INLINE_IMAGES_PER_SECTION {
            return None;
        }
        let resolved = resolve_epub_path(&spine_path, raw_src);
        let raw_bytes =
            read_epub_entry_bounded(&mut epub.archive, &resolved, MAX_IMAGE_ENTRY_BYTES).ok()?;
        let max_edge = if is_fixed_layout {
            RASTER_PAGE_MAX_EDGE
        } else {
            INLINE_IMAGE_MAX_EDGE
        };
        let processed = process_raster_bytes(&raw_bytes, max_edge, monochrome).ok()?;
        loaded_images += 1;
        Some(processed)
    };

    let mut blocks = extract_blocks_from_dom(&dom.document, &mut image_loader);

    // Fixed-layout EPUB page that consists solely of an image -> render as full-bleed RasterPage
    if is_fixed_layout
        && let Some(BookPreviewBlock::Image { jpeg_bytes, .. }) = blocks.first()
        && blocks.len() <= 2
        && blocks
            .iter()
            .all(|b| matches!(b, BookPreviewBlock::Image { .. }))
    {
        let badges =
            build_processing_badges(req, false, false, true, custom_cover.is_some(), false);
        return Ok(BookPreviewOutput {
            section_index,
            total_sections,
            sections,
            book_title: effective_title,
            is_pdf_print_replica: false,
            is_fixed_layout: true,
            processing_badges: badges,
            content: BookPreviewContent::RasterPage {
                jpeg_bytes: jpeg_bytes.clone(),
                caption: chapter_title,
                is_cover: false,
                is_generated_cover: false,
            },
        });
    }

    let applied_drop_caps = apply_chapter_lead_drop_cap(
        &mut blocks,
        req.apply_processing && effective_typography.drop_caps,
    );

    let publisher_css = parse_custom_css_overrides(&combined_publisher_css);
    let effective_css =
        compute_effective_css(&publisher_css, effective_typography, req.apply_processing);
    let publisher_sans = detect_css_sans_serif(&combined_publisher_css);

    let badges = build_processing_badges(
        req,
        false,
        false,
        is_fixed_layout,
        custom_cover.is_some(),
        false,
    );

    Ok(BookPreviewOutput {
        section_index,
        total_sections,
        sections,
        book_title: effective_title,
        is_pdf_print_replica: false,
        is_fixed_layout,
        processing_badges: badges,
        content: BookPreviewContent::Reflow {
            chapter_title,
            blocks,
            effective_css,
            publisher_sans,
            applied_drop_caps,
        },
    })
}
