use super::{
    helpers::{
        apply_chapter_lead_drop_cap, build_processing_badges, compute_effective_css,
        detect_css_sans_serif, process_raster_bytes, resolve_cover_raster, resolve_display_title,
    },
    html_blocks::extract_blocks_from_dom,
    types::{
        BookPreviewContent, BookPreviewOutput, BookPreviewRequest, BookPreviewSectionSummary,
        INLINE_IMAGE_MAX_EDGE, MAX_INLINE_IMAGES_PER_SECTION,
    },
};
use anyhow::{Result, bail};
use kt_core::{doc_format::NormalizedBook, dom_util::parse_html_dom};
use kt_doc_formats::mobi_kfx::ExtractedMobi;
use kt_epub::typography::{CustomCssOverrides, TypographyConfig, parse_custom_css_overrides};
use std::path::Path;

pub(super) fn render_normalized_section(
    book: &NormalizedBook,
    book_title: &str,
    custom_cover: Option<&Path>,
    req: &BookPreviewRequest,
    effective_typography: &TypographyConfig,
    monochrome: bool,
    is_pdf_reflow: bool,
) -> Result<BookPreviewOutput> {
    let embedded_cover_bytes = book.cover_href.as_deref().and_then(|href| {
        book.images
            .iter()
            .find(|img| img.href == href)
            .map(|img| img.bytes.as_slice())
    });

    let has_cover_section =
        custom_cover.is_some() || embedded_cover_bytes.is_some() || req.auto_generate_covers;
    let cover_offset = usize::from(has_cover_section);

    let chapter_count = book.chapters.len();
    if chapter_count == 0 && !has_cover_section {
        bail!("No readable content found in that document.");
    }
    let total_sections = chapter_count + cover_offset;

    let mut sections = Vec::with_capacity(total_sections);
    if has_cover_section {
        sections.push(BookPreviewSectionSummary {
            index: 0,
            title: "Cover".to_owned(),
            is_cover: true,
        });
    }
    for (idx, ch) in book.chapters.iter().enumerate() {
        let title = if ch.title.trim().is_empty() {
            format!("Section {}", idx + 1)
        } else {
            ch.title.trim().to_owned()
        };
        sections.push(BookPreviewSectionSummary {
            index: idx + cover_offset,
            title,
            is_cover: false,
        });
    }

    let default_index = if chapter_count > 0 { cover_offset } else { 0 };
    let section_index = req
        .section_index
        .unwrap_or(default_index)
        .min(total_sections - 1);

    let effective_title = resolve_display_title(&req.title, book_title);

    if has_cover_section && section_index == 0 {
        let (jpeg_bytes, _, _, caption, is_generated) = resolve_cover_raster(
            if req.apply_processing {
                custom_cover
            } else {
                None
            },
            || embedded_cover_bytes.map(|b| b.to_vec()),
            req,
            &effective_title,
            monochrome,
        )?;
        let badges = build_processing_badges(
            req,
            false,
            is_pdf_reflow,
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

    let ch_idx = section_index - cover_offset;
    let ch = &book.chapters[ch_idx];
    let chapter_title = sections[section_index].title.clone();
    let wrapped = format!("<html><body>{}</body></html>", ch.body_xhtml);
    let dom = parse_html_dom(&wrapped);

    let mut loaded_images = 0usize;
    let mut image_loader = |raw_src: &str| -> Option<(Vec<u8>, u32, u32)> {
        if loaded_images >= MAX_INLINE_IMAGES_PER_SECTION {
            return None;
        }
        let target = raw_src.trim().trim_start_matches("./");
        let found = book.images.iter().find(|img| {
            img.href == target || img.href.ends_with(target) || target.ends_with(img.href.as_str())
        })?;
        let processed =
            process_raster_bytes(&found.bytes, INLINE_IMAGE_MAX_EDGE, monochrome).ok()?;
        loaded_images += 1;
        Some(processed)
    };

    let mut blocks = extract_blocks_from_dom(&dom.document, &mut image_loader);
    let applied_drop_caps = apply_chapter_lead_drop_cap(
        &mut blocks,
        req.apply_processing && effective_typography.drop_caps,
    );

    let publisher_css = parse_custom_css_overrides(&book.extra_css);
    let effective_css =
        compute_effective_css(&publisher_css, effective_typography, req.apply_processing);
    let publisher_sans = detect_css_sans_serif(&book.extra_css);
    let badges = build_processing_badges(
        req,
        false,
        is_pdf_reflow,
        false,
        custom_cover.is_some(),
        false,
    );

    Ok(BookPreviewOutput {
        section_index,
        total_sections,
        sections,
        book_title: effective_title,
        is_pdf_print_replica: false,
        is_fixed_layout: false,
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

pub(super) fn render_mobi_section(
    mobi: &ExtractedMobi,
    book_title: &str,
    custom_cover: Option<&Path>,
    req: &BookPreviewRequest,
    effective_typography: &TypographyConfig,
    monochrome: bool,
) -> Result<BookPreviewOutput> {
    let embedded_cover_bytes = mobi.cover_image_name.as_deref().and_then(|name| {
        mobi.images
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, bytes)| bytes.as_slice())
    });

    let has_cover_section =
        custom_cover.is_some() || embedded_cover_bytes.is_some() || req.auto_generate_covers;
    let cover_offset = usize::from(has_cover_section);
    let chapter_count = mobi.chapters.len();
    if chapter_count == 0 && !has_cover_section {
        bail!("No readable chapters found in that MOBI/AZW3 file.");
    }
    let total_sections = chapter_count + cover_offset;

    let mut sections = Vec::with_capacity(total_sections);
    if has_cover_section {
        sections.push(BookPreviewSectionSummary {
            index: 0,
            title: "Cover".to_owned(),
            is_cover: true,
        });
    }
    for (idx, (title, _)) in mobi.chapters.iter().enumerate() {
        let label = if title.trim().is_empty() {
            format!("Chapter {}", idx + 1)
        } else {
            title.trim().to_owned()
        };
        sections.push(BookPreviewSectionSummary {
            index: idx + cover_offset,
            title: label,
            is_cover: false,
        });
    }

    let default_index = if chapter_count > 0 { cover_offset } else { 0 };
    let section_index = req
        .section_index
        .unwrap_or(default_index)
        .min(total_sections - 1);

    let effective_title = resolve_display_title(&req.title, book_title);

    if has_cover_section && section_index == 0 {
        let (jpeg_bytes, _, _, caption, is_generated) = resolve_cover_raster(
            if req.apply_processing {
                custom_cover
            } else {
                None
            },
            || embedded_cover_bytes.map(|b| b.to_vec()),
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

    let ch_idx = section_index - cover_offset;
    let (_, raw_html) = &mobi.chapters[ch_idx];
    let chapter_title = sections[section_index].title.clone();
    let dom = parse_html_dom(raw_html);

    let mut loaded_images = 0usize;
    let mut image_loader = |raw_src: &str| -> Option<(Vec<u8>, u32, u32)> {
        if loaded_images >= MAX_INLINE_IMAGES_PER_SECTION {
            return None;
        }
        let fname = raw_src.rsplit('/').next().unwrap_or(raw_src);
        let (_, bytes) = mobi
            .images
            .iter()
            .find(|(name, _)| name == raw_src || name == fname || name.ends_with(fname))?;
        let processed = process_raster_bytes(bytes, INLINE_IMAGE_MAX_EDGE, monochrome).ok()?;
        loaded_images += 1;
        Some(processed)
    };

    let mut blocks = extract_blocks_from_dom(&dom.document, &mut image_loader);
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
            chapter_title,
            blocks,
            effective_css,
            publisher_sans: false,
            applied_drop_caps,
        },
    })
}
