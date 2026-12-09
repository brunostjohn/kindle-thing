//! Synthetic comic and reflowable/Print-Replica book preview rendering for Fake UI mode.

use super::covers::{generate_fake_cover_jpeg, is_fake_source};
use crate::{
    book_preview::{
        BookPreviewBlock, BookPreviewContent, BookPreviewOutput, BookPreviewRequest,
        BookPreviewSectionSummary, BookPreviewSpan, render_book_section_preview,
    },
    covers::generate_typographic_cover_jpeg,
    event::{Event, emit},
    preview::{ComicPreviewRequest, render_comic_page_preview},
    typography::{CustomCssOverrides, ReadingPreset, parse_custom_css_overrides},
};
use async_channel::Sender;
use kt_core::settings::PdfMode;
use std::path::Path;

pub(super) fn handle_preview_comic_page(
    root: &Path,
    events: &Sender<Event>,
    book_id: String,
    request_id: u64,
    source: &Path,
    request: &ComicPreviewRequest,
) {
    if !is_fake_source(root, source) {
        match render_comic_page_preview(source, request) {
            Ok(out) => emit(
                events,
                Event::ComicPreviewReady {
                    book_id,
                    request_id,
                    page_index: out.page_index,
                    total_pages: out.total_pages,
                    preview_jpeg: out.preview_jpeg,
                    stitched_with_page: out.stitched_with_page,
                },
            ),
            Err(err) => emit(
                events,
                Event::ComicPreviewError {
                    book_id,
                    request_id,
                    message: err.to_string(),
                },
            ),
        }
    } else {
        let lower_name = source
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let total_pages = if lower_name.contains("akira") {
            364
        } else if lower_name.contains("chainsaw") {
            192
        } else if lower_name.contains("saga") {
            168
        } else if lower_name.contains("nausica") {
            136
        } else if lower_name.contains("batman") {
            104
        } else {
            24
        };
        let page_index = request.page_index.min(total_pages - 1);
        if let Some(preview_jpeg) = generate_fake_cover_jpeg(page_index) {
            emit(
                events,
                Event::ComicPreviewReady {
                    book_id,
                    request_id,
                    page_index,
                    total_pages,
                    preview_jpeg,
                    stitched_with_page: None,
                },
            );
        } else {
            emit(
                events,
                Event::ComicPreviewError {
                    book_id,
                    request_id,
                    message: "Couldn't generate fake preview page.".into(),
                },
            );
        }
    }
}

pub(super) fn handle_preview_book_page(
    root: &Path,
    events: &Sender<Event>,
    book_id: String,
    request_id: u64,
    source: &Path,
    request: &BookPreviewRequest,
) {
    if !is_fake_source(root, source) {
        match render_book_section_preview(source, request) {
            Ok(output) => emit(
                events,
                Event::BookPreviewReady {
                    book_id,
                    request_id,
                    output,
                },
            ),
            Err(err) => emit(
                events,
                Event::BookPreviewError {
                    book_id,
                    request_id,
                    message: err.to_string(),
                },
            ),
        }
    } else {
        let output = fake_book_section_preview(source, request);
        emit(
            events,
            Event::BookPreviewReady {
                book_id,
                request_id,
                output,
            },
        );
    }
}

pub(super) fn fake_book_section_preview(
    source: &Path,
    req: &BookPreviewRequest,
) -> BookPreviewOutput {
    let book_title = if req.title.trim().is_empty() {
        source
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Sample Book")
            .to_owned()
    } else {
        req.title.trim().to_owned()
    };

    let is_pdf = source
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));

    if is_pdf && req.pdf_mode == PdfMode::PrintReplica {
        let total_sections = 12usize;
        let section_index = req.section_index.unwrap_or(0).min(total_sections - 1);
        let sections: Vec<BookPreviewSectionSummary> = (0..total_sections)
            .map(|i| BookPreviewSectionSummary {
                index: i,
                title: format!("Page {}", i + 1),
                is_cover: false,
            })
            .collect();
        let jpeg_bytes = generate_fake_cover_jpeg(section_index).unwrap_or_default();
        let badges = if req.apply_processing {
            vec![
                "Print Replica PDF".to_owned(),
                if req.kindle_model.is_color() {
                    "Color E-Ink".to_owned()
                } else {
                    "Monochrome E-Ink".to_owned()
                },
            ]
        } else {
            vec!["Original (unprocessed)".to_owned()]
        };
        return BookPreviewOutput {
            section_index,
            total_sections,
            sections,
            book_title,
            is_pdf_print_replica: true,
            is_fixed_layout: true,
            processing_badges: badges,
            content: BookPreviewContent::RasterPage {
                jpeg_bytes,
                caption: format!("Page {} of {total_sections}", section_index + 1),
                is_cover: false,
                is_generated_cover: false,
            },
        };
    }

    let sections = vec![
        BookPreviewSectionSummary {
            index: 0,
            title: "Cover".to_owned(),
            is_cover: true,
        },
        BookPreviewSectionSummary {
            index: 1,
            title: "Chapter 1 · Quiet Arrival".to_owned(),
            is_cover: false,
        },
        BookPreviewSectionSummary {
            index: 2,
            title: "Chapter 2 · Notes & Passages".to_owned(),
            is_cover: false,
        },
        BookPreviewSectionSummary {
            index: 3,
            title: "Chapter 3 · Epilogue".to_owned(),
            is_cover: false,
        },
    ];
    let section_index = req.section_index.unwrap_or(1).min(sections.len() - 1);

    let mut badges = if !req.apply_processing {
        vec!["Original (unprocessed)".to_owned()]
    } else {
        let mut b = Vec::new();
        if is_pdf {
            b.push("PDF Reflow".to_owned());
        }
        if req.typography.preset != ReadingPreset::Publisher {
            b.push(format!("{} preset", req.typography.preset.label()));
        } else if req.typography.is_noop() {
            b.push("Publisher typography".to_owned());
        }
        if req.typography.drop_caps {
            b.push("Drop caps".to_owned());
        }
        if !req.typography.custom_css.trim().is_empty() {
            b.push("Custom CSS".to_owned());
        }
        b.push(if req.kindle_model.is_color() {
            "Color E-Ink".to_owned()
        } else {
            "Monochrome E-Ink".to_owned()
        });
        b
    };

    if section_index == 0 {
        let series_badge = {
            let s = req.series.trim();
            if s.is_empty() {
                None
            } else if req.series_index.trim().is_empty() {
                Some(s.to_owned())
            } else {
                Some(format!("{s} #{}", req.series_index.trim()))
            }
        };
        let (jpeg_bytes, is_generated_cover, caption) = if req.apply_processing
            && req.custom_cover.is_none()
            && req.auto_generate_covers
            && let Ok(generated) =
                generate_typographic_cover_jpeg(&book_title, &req.author, series_badge.as_deref())
        {
            badges.push("Auto-generated cover".to_owned());
            (generated, true, "Auto-Generated Cover".to_owned())
        } else {
            (
                generate_fake_cover_jpeg(1).unwrap_or_default(),
                false,
                "Book Cover".to_owned(),
            )
        };
        return BookPreviewOutput {
            section_index,
            total_sections: sections.len(),
            sections,
            book_title,
            is_pdf_print_replica: false,
            is_fixed_layout: false,
            processing_badges: badges,
            content: BookPreviewContent::RasterPage {
                jpeg_bytes,
                caption,
                is_cover: true,
                is_generated_cover,
            },
        };
    }

    let plain_span = |text: &str| BookPreviewSpan {
        text: text.to_owned(),
        bold: false,
        italic: false,
        code: false,
        strike: false,
        underline: false,
    };

    let drop_caps = req.apply_processing && req.typography.drop_caps;
    let chapter_title = sections[section_index].title.clone();
    let blocks = match section_index {
        1 => vec![
            BookPreviewBlock::Heading {
                level: 1,
                text: chapter_title.clone(),
                align: None,
            },
            BookPreviewBlock::Paragraph {
                spans: vec![
                    plain_span("Through the tall library windows the "),
                    BookPreviewSpan {
                        text: "late afternoon light".to_owned(),
                        bold: false,
                        italic: true,
                        code: false,
                        strike: false,
                        underline: false,
                    },
                    plain_span(" fell across open folios, revealing how measured leading, clean paragraph indentation, and balanced margins turn dense prose into calm, effortless reading on e-ink glass."),
                ],
                align: None,
                is_chapter_lead: drop_caps,
            },
            BookPreviewBlock::Paragraph {
                spans: vec![plain_span(
                    "Each chapter in the book preview is loaded lazily on demand and rendered with the exact reading preset, custom CSS overrides, drop caps, and device display profile that will be applied during conversion to KFX.",
                )],
                align: None,
                is_chapter_lead: false,
            },
            BookPreviewBlock::Blockquote {
                text: "Typography exists to honor content — never to compete with it across the quiet surface of a page.".to_owned(),
            },
            BookPreviewBlock::Paragraph {
                spans: vec![plain_span(
                    "Toggle the Processed switch in the top bar at any time to compare the original publisher styling against your configured reading preset on the exact same page.",
                )],
                align: None,
                is_chapter_lead: false,
            },
            BookPreviewBlock::Paragraph {
                spans: vec![plain_span(
                    "As evening settled over the stacks, the lamp beside the reading desk threw a soft amber arc across the margins. Page after page turned without flicker, every line sitting cleanly at the same steady baseline so the eye could move without fatigue from the top of the folio to the running footer below.",
                )],
                align: None,
                is_chapter_lead: false,
            },
        ],
        2 => vec![
            BookPreviewBlock::Heading {
                level: 1,
                text: chapter_title.clone(),
                align: None,
            },
            BookPreviewBlock::Paragraph {
                spans: vec![plain_span(
                    "Technical books and essays often interleave narrative prose with structured lists, inline identifiers, and monospace code blocks that must remain legible at compact Kindle viewport widths.",
                )],
                align: None,
                is_chapter_lead: drop_caps,
            },
            BookPreviewBlock::CodeBlock {
                lines: vec![
                    "fn paginate_chapter(blocks: &[Block]) -> Vec<Page> {".to_owned(),
                    "    blocks.iter().fold(Vec::new(), pack_into_viewport)".to_owned(),
                    "}".to_owned(),
                ],
            },
            BookPreviewBlock::ListItem {
                marker: "•".to_owned(),
                spans: vec![plain_span(
                    "Lazy per-section EPUB, DOCX, MOBI, and PDF extraction.",
                )],
            },
            BookPreviewBlock::ListItem {
                marker: "•".to_owned(),
                spans: vec![plain_span(
                    "Instant 0ms page turns within the loaded chapter.",
                )],
            },
            BookPreviewBlock::HorizontalRule,
            BookPreviewBlock::Paragraph {
                spans: vec![plain_span(
                    "Switching presets or adjusting font size immediately re-paginates only the active chapter right inside the Kindle frame.",
                )],
                align: None,
                is_chapter_lead: false,
            },
        ],
        _ => vec![
            BookPreviewBlock::Heading {
                level: 1,
                text: chapter_title.clone(),
                align: None,
            },
            BookPreviewBlock::Paragraph {
                spans: vec![plain_span(
                    "When everything looks right — cover, typography, line height, drop caps, and margins — close the preview and send the book straight to your Kindle.",
                )],
                align: None,
                is_chapter_lead: drop_caps,
            },
        ],
    };

    let effective_css = if req.apply_processing {
        parse_custom_css_overrides(&req.typography.custom_css)
    } else {
        CustomCssOverrides::default()
    };

    BookPreviewOutput {
        section_index,
        total_sections: sections.len(),
        sections,
        book_title,
        is_pdf_print_replica: false,
        is_fixed_layout: false,
        processing_badges: badges,
        content: BookPreviewContent::Reflow {
            chapter_title,
            blocks,
            effective_css,
            publisher_sans: false,
            applied_drop_caps: drop_caps,
        },
    }
}
