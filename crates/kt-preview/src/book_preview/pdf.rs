use super::{
    helpers::{
        build_processing_badges, decode_rgb_from_bytes, process_raster_bytes, process_rgb_image,
        resolve_display_title,
    },
    types::{
        BookPreviewContent, BookPreviewOutput, BookPreviewRequest, BookPreviewSectionSummary,
        COVER_PREVIEW_MAX_EDGE, RASTER_PAGE_MAX_EDGE,
    },
};
use anyhow::{Context, Result};
use kt_media::covers::load_custom_cover_jpeg;
use kt_pdf::pdf_comic::{PdfComicDocument, PdfPageOutput};
use std::path::Path;

pub(super) fn render_pdf_print_replica_section(
    doc: &PdfComicDocument,
    page_count: usize,
    book_title: &str,
    custom_cover: Option<&Path>,
    req: &BookPreviewRequest,
    monochrome: bool,
) -> Result<BookPreviewOutput> {
    let has_custom_cover = custom_cover.is_some();
    let cover_offset = usize::from(has_custom_cover);
    let total_sections = page_count + cover_offset;

    let mut sections = Vec::with_capacity(total_sections);
    if has_custom_cover {
        sections.push(BookPreviewSectionSummary {
            index: 0,
            title: "Cover".to_owned(),
            is_cover: true,
        });
    }
    for i in 0..page_count {
        sections.push(BookPreviewSectionSummary {
            index: i + cover_offset,
            title: format!("Page {}", i + 1),
            is_cover: false,
        });
    }

    let section_index = req
        .section_index
        .unwrap_or(cover_offset.min(total_sections - 1))
        .min(total_sections - 1);

    let effective_title = resolve_display_title(&req.title, book_title);
    let badges = build_processing_badges(req, true, false, false, has_custom_cover, false);

    if has_custom_cover && section_index == 0 {
        if req.apply_processing {
            let cover_path = custom_cover.context("Missing custom cover path.")?;
            let raw = load_custom_cover_jpeg(cover_path)?;
            let (jpeg_bytes, _, _) =
                process_raster_bytes(&raw, COVER_PREVIEW_MAX_EDGE, monochrome)?;
            return Ok(BookPreviewOutput {
                section_index,
                total_sections,
                sections,
                book_title: effective_title,
                is_pdf_print_replica: true,
                is_fixed_layout: true,
                processing_badges: badges,
                content: BookPreviewContent::RasterPage {
                    jpeg_bytes,
                    caption: "Custom Cover".to_owned(),
                    is_cover: true,
                    is_generated_cover: false,
                },
            });
        }
        let mut session = doc.new_worker_session()?;
        let rgb = match doc.extract_page_output(0, RASTER_PAGE_MAX_EDGE, &mut session)? {
            PdfPageOutput::RawJpeg(bytes) => decode_rgb_from_bytes(&bytes)?,
            PdfPageOutput::Rgb(rgb) => rgb,
        };
        let (jpeg_bytes, _, _) = process_rgb_image(rgb, RASTER_PAGE_MAX_EDGE, false)?;
        return Ok(BookPreviewOutput {
            section_index,
            total_sections,
            sections,
            book_title: effective_title,
            is_pdf_print_replica: true,
            is_fixed_layout: true,
            processing_badges: badges,
            content: BookPreviewContent::RasterPage {
                jpeg_bytes,
                caption: "Original PDF Cover (Page 1)".to_owned(),
                is_cover: true,
                is_generated_cover: false,
            },
        });
    }

    let pdf_page_idx = section_index - cover_offset;
    let mut session = doc.new_worker_session()?;
    let rgb = match doc.extract_page_output(pdf_page_idx, RASTER_PAGE_MAX_EDGE, &mut session)? {
        PdfPageOutput::RawJpeg(bytes) => decode_rgb_from_bytes(&bytes)?,
        PdfPageOutput::Rgb(rgb) => rgb,
    };
    let (jpeg_bytes, _, _) = process_rgb_image(rgb, RASTER_PAGE_MAX_EDGE, monochrome)?;

    Ok(BookPreviewOutput {
        section_index,
        total_sections,
        sections,
        book_title: effective_title,
        is_pdf_print_replica: true,
        is_fixed_layout: true,
        processing_badges: badges,
        content: BookPreviewContent::RasterPage {
            jpeg_bytes,
            caption: format!("Page {} of {page_count}", pdf_page_idx + 1),
            is_cover: false,
            is_generated_cover: false,
        },
    })
}
