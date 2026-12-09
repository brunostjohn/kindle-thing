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

pub(super) fn device_entry_key(entry: &crate::engine::device::RemoteBookEntry) -> &str {
    if !entry.documents_path.is_empty() {
        entry.documents_path.as_str()
    } else if !entry.relative_path.is_empty() {
        entry.relative_path.as_str()
    } else {
        entry.filename.as_str()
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
    let series_index = if book.series_index.is_empty() {
        String::new()
    } else {
        crate::engine::metadata::normalize_series_index(&book.series_index)
    };
    let status = book.status.label();
    let kind_label = if book.kind == "comic" {
        if book.direction == "rtl" {
            "manga comic"
        } else {
            "comic"
        }
    } else {
        "book"
    };
    let preset = preset_name.unwrap_or("");
    let source_name = book
        .source
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");

    tokens.iter().all(|tok| {
        let t = tok.as_str();
        kt_core::text::contains_ci(&book.title, t)
            || kt_core::text::contains_ci(&book.author, t)
            || kt_core::text::contains_ci(&book.series, t)
            || (!series_index.is_empty() && {
                let idx_tok = t.trim_start_matches('#');
                !idx_tok.is_empty() && kt_core::text::contains_ci(&series_index, idx_tok)
            })
            || kt_core::text::contains_ci(&book.isbn, t)
            || kt_core::text::contains_ci(&book.asin, t)
            || kt_core::text::contains_ci(&book.publisher, t)
            || kt_core::text::contains_ci(&book.language, t)
            || book
                .tags
                .iter()
                .any(|tag| kt_core::text::contains_ci(tag, t))
            || kt_core::text::contains_ci(kind_label, t)
            || kt_core::text::contains_ci(status, t)
            || kt_core::text::contains_ci(&book.message, t)
            || kt_core::text::contains_ci(preset, t)
            || kt_core::text::contains_ci(source_name, t)
    })
}

pub(super) fn preset_matches_tokens(preset: &SavedTypographyPreset, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let summary = preset.summary();
    let base = preset.typography.preset.label();
    tokens.iter().all(|tok| {
        let t = tok.as_str();
        kt_core::text::contains_ci(&preset.name, t)
            || kt_core::text::contains_ci(&summary, t)
            || kt_core::text::contains_ci(base, t)
    })
}
