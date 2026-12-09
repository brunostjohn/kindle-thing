mod cache;
mod doc_and_mobi;
mod epub;
mod epub_open;
mod helpers;
mod html_blocks;
mod html_inline;
mod kfx;
mod pdf;
#[cfg(test)]
mod tests;
mod types;

pub use types::{
    BookPreviewBlock, BookPreviewContent, BookPreviewOutput, BookPreviewRequest,
    BookPreviewSectionSummary, BookPreviewSpan,
};

use anyhow::{Context, Result};
use cache::{
    BookCacheKey, BookPreviewCache, CachedBookSource, book_preview_cache, open_cached_book_source,
};
use doc_and_mobi::{render_mobi_section, render_normalized_section};
use epub::render_epub_section;
use helpers::format_stem_title;
use kfx::render_kfx_section;
use kt_epub::typography::TypographyConfig;
use kt_media::images::is_pdf_path;
use kt_online::calibre::{is_calibre_book_folder, parse_calibre_book_folder};
use pdf::render_pdf_print_replica_section;
use std::{fs, path::Path, sync::PoisonError, time::UNIX_EPOCH};

/// Lazily load and process a single chapter/section (or single PDF page) of any
/// supported book format (`EPUB`, `DOCX`, `FB2`, `RTF`, `ODT`, `Markdown`, `TXT`,
/// `HTML`, `MOBI`, `AZW3`, `PDF` Reflow/Print Replica, `KFX`, or Calibre folder).
pub fn render_book_section_preview(
    source: &Path,
    req: &BookPreviewRequest,
) -> Result<BookPreviewOutput> {
    let raw_source = source
        .canonicalize()
        .with_context(|| format!("Couldn't open {}", source.display()))?;
    let (resolved_source, calibre_cover) =
        if raw_source.is_dir() && is_calibre_book_folder(&raw_source) {
            let entry = parse_calibre_book_folder(&raw_source)?;
            let primary = entry
                .primary_file
                .canonicalize()
                .with_context(|| format!("Couldn't open {}", entry.primary_file.display()))?;
            (primary, entry.cover_path)
        } else {
            (raw_source, None)
        };

    let meta = fs::metadata(&resolved_source)
        .with_context(|| format!("Couldn't inspect {}", resolved_source.display()))?;
    let file_len = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let cache_key: BookCacheKey = (resolved_source.clone(), file_len, mtime, req.pdf_mode);

    let mut guard = book_preview_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);

    let need_open = guard.as_ref().is_none_or(|entry| entry.key != cache_key);
    if need_open {
        let fallback_title = if req.title.trim().is_empty() {
            resolved_source
                .file_stem()
                .and_then(|s| s.to_str())
                .map(format_stem_title)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Untitled Book".to_owned())
        } else {
            req.title.trim().to_owned()
        };
        let opened = open_cached_book_source(&resolved_source, &fallback_title, req.pdf_mode)?;
        *guard = Some(BookPreviewCache {
            key: cache_key,
            calibre_fallback_cover: calibre_cover,
            source: opened,
        });
    }

    let cache = guard
        .as_mut()
        .context("Book preview cache failed to initialize.")?;

    let effective_custom_cover = req
        .custom_cover
        .as_deref()
        .or(cache.calibre_fallback_cover.as_deref());

    let monochrome = req.apply_processing && !req.kindle_model.is_color();
    let effective_typography = if req.apply_processing {
        req.typography.clone()
    } else {
        TypographyConfig::default()
    };

    match &mut cache.source {
        CachedBookSource::PdfPrintReplica {
            doc,
            page_count,
            book_title,
        } => render_pdf_print_replica_section(
            doc,
            *page_count,
            book_title,
            effective_custom_cover,
            req,
            monochrome,
        ),
        CachedBookSource::Epub(epub) => render_epub_section(
            epub,
            effective_custom_cover,
            req,
            &effective_typography,
            monochrome,
        ),
        CachedBookSource::Normalized { book, book_title } => render_normalized_section(
            book,
            book_title,
            effective_custom_cover,
            req,
            &effective_typography,
            monochrome,
            is_pdf_path(&resolved_source),
        ),
        CachedBookSource::Mobi { mobi, book_title } => render_mobi_section(
            mobi,
            book_title,
            effective_custom_cover,
            req,
            &effective_typography,
            monochrome,
        ),
        CachedBookSource::Kfx {
            sections,
            cover_bytes,
            book_title,
        } => render_kfx_section(
            sections,
            cover_bytes.as_deref(),
            book_title,
            effective_custom_cover,
            req,
            &effective_typography,
            monochrome,
        ),
    }
}
