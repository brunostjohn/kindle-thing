//! Sibling `metadata.opf` and `{stem}.opf` sidecar discovery for dropped book files.

use super::{
    CalibreBookEntry, MAX_OPF_BYTES,
    folder::{parse_calibre_book_folder, resolve_safe_guide_cover},
    library::{classify_book_file, has_bounded_metadata_opf},
    opf::parse_opf_document,
};
use std::{
    fs::{self, File},
    io::Read,
    path::Path,
};

/// If `book_file` is a convertible file whose parent folder contains a Calibre `metadata.opf`
/// sidecar, parse and return the Calibre book metadata for auto-filling fields during inspection.
pub fn find_sibling_calibre_sidecar(book_file: &Path) -> Option<CalibreBookEntry> {
    if !book_file.is_file() || classify_book_file(book_file).is_none() {
        return None;
    }
    let parent = match book_file.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        Some(_) => Path::new("."),
        None => return None,
    };
    if !has_bounded_metadata_opf(parent, None) {
        return None;
    }
    parse_calibre_book_folder(parent).ok()
}

/// If `book_file` has a sibling `{stem}.opf` sidecar (such as one written by Kindle Thing's
/// Save Sidecar action), parse and return its metadata for this book.
pub fn find_sibling_stem_opf_sidecar(book_file: &Path) -> Option<CalibreBookEntry> {
    let (_, primary_format) = classify_book_file(book_file)?;
    if !book_file.is_file() {
        return None;
    }
    let parent = match book_file.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        Some(_) => Path::new("."),
        None => return None,
    };
    let stem = book_file
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())?;
    let exact = parent.join(format!("{stem}.opf"));
    let opf_path = if exact.is_file() {
        exact
    } else {
        let target = format!("{stem}.opf");
        let entries = fs::read_dir(parent).ok()?;
        let mut found = None;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(&target))
            {
                found = Some(p);
                break;
            }
        }
        found?
    };
    let meta = fs::metadata(&opf_path).ok()?;
    if !meta.is_file() || meta.len() > MAX_OPF_BYTES {
        return None;
    }
    let file = File::open(&opf_path).ok()?;
    let mut xml_bytes = Vec::with_capacity((meta.len() as usize).min(64 * 1024));
    file.take(MAX_OPF_BYTES + 1)
        .read_to_end(&mut xml_bytes)
        .ok()?;
    if xml_bytes.len() as u64 > MAX_OPF_BYTES {
        return None;
    }
    let xml = String::from_utf8_lossy(&xml_bytes);
    let doc = roxmltree::Document::parse(&xml).ok()?;
    let parsed = parse_opf_document(&doc);
    let title = parsed
        .title
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| stem.trim_end_matches(".fb2").trim().to_owned());
    let cover_path = parsed
        .guide_cover_href
        .as_deref()
        .and_then(|href| resolve_safe_guide_cover(parent, href, None));
    Some(CalibreBookEntry {
        book_dir: parent.to_path_buf(),
        primary_file: book_file.to_path_buf(),
        primary_format: primary_format.to_owned(),
        available_formats: vec![(primary_format.to_owned(), book_file.to_path_buf())],
        title,
        authors: parsed.authors,
        series: parsed.series,
        series_index: parsed.series_index,
        isbn: parsed.isbn,
        asin: parsed.asin,
        tags: parsed.tags,
        rating: parsed.rating,
        publisher: parsed.publisher,
        description: parsed.description,
        language: parsed.language,
        sort_title: parsed.sort_title,
        cover_path,
    })
}
