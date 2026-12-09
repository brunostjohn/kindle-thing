use crate::{model::Book, settings::SavedTypographyPreset};
use std::path::Path;

pub(super) fn book_source_ext(book: &Book) -> String {
    if let Some(ref ext) = book.cached_source_ext {
        return ext.clone();
    }
    resolved_source_extension(&book.source)
}

pub(super) fn book_is_pdf(book: &Book) -> bool {
    if let Some(ref ext) = book.cached_source_ext {
        return ext == "pdf";
    }
    resolved_source_extension(&book.source) == "pdf"
}

pub(super) fn resolved_source_extension(source: &Path) -> String {
    if source.is_dir()
        && crate::engine::calibre::is_calibre_book_folder(source)
        && let Ok(entry) = crate::engine::calibre::parse_calibre_book_folder(source)
    {
        return entry
            .primary_file
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
    }
    source
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

pub(super) fn device_entry_key(entry: &crate::engine::device::RemoteBookEntry) -> String {
    if !entry.documents_path.is_empty() {
        entry.documents_path.clone()
    } else if !entry.relative_path.is_empty() {
        entry.relative_path.clone()
    } else {
        entry.filename.clone()
    }
}

pub(super) fn is_cover_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "webp" | "gif"
            )
        })
}

pub(super) fn sanitize_file_base_name(raw: &str) -> String {
    let filtered: String = raw
        .chars()
        .map(|c| {
            if matches!(
                c,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0'
            ) || c.is_control()
            {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = filtered.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches([' ', '.']);
    let truncated: String = trimmed.chars().take(80).collect();
    let clean = truncated.trim_matches([' ', '.']);
    if clean.is_empty() {
        "Comic".to_owned()
    } else {
        clean.to_owned()
    }
}

pub(super) fn search_tokens(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|t| !t.is_empty())
        .collect()
}

pub(super) fn book_matches_tokens(
    book: &Book,
    preset_name: Option<&str>,
    tokens: &[String],
) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let title = book.title.to_lowercase();
    let author = book.author.to_lowercase();
    let series = book.series.to_lowercase();
    let series_index =
        crate::engine::metadata::normalize_series_index(&book.series_index).to_lowercase();
    let isbn = book.isbn.to_lowercase();
    let asin = book.asin.to_lowercase();
    let publisher = book.publisher.to_lowercase();
    let language = book.language.to_lowercase();
    let tags: Vec<String> = book.tags.iter().map(|tag| tag.to_lowercase()).collect();
    let status = book.status.label().to_lowercase();
    let message = book.message.to_lowercase();
    let kind_label = if book.kind == "comic" {
        if book.direction == "rtl" {
            "manga comic"
        } else {
            "comic"
        }
    } else {
        "book"
    };
    let preset = preset_name.map(str::to_lowercase).unwrap_or_default();
    let source_name = book
        .source
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_lowercase)
        .unwrap_or_default();

    tokens.iter().all(|tok| {
        let t = tok.as_str();
        title.contains(t)
            || author.contains(t)
            || series.contains(t)
            || (!series_index.is_empty() && {
                let idx_tok = t.trim_start_matches('#');
                !idx_tok.is_empty() && series_index.contains(idx_tok)
            })
            || isbn.contains(t)
            || asin.contains(t)
            || publisher.contains(t)
            || language.contains(t)
            || tags.iter().any(|tag| tag.contains(t))
            || kind_label.contains(t)
            || status.contains(t)
            || message.contains(t)
            || preset.contains(t)
            || source_name.contains(t)
    })
}

pub(super) fn preset_matches_tokens(preset: &SavedTypographyPreset, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let name = preset.name.to_lowercase();
    let summary = preset.summary().to_lowercase();
    let base = preset.typography.preset.label().to_lowercase();
    tokens.iter().all(|tok| {
        let t = tok.as_str();
        name.contains(t) || summary.contains(t) || base.contains(t)
    })
}
