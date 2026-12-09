//! Calibre book folder inspection, format discovery, fallback title derivation, and safe guide cover resolution.

use super::{
    COVER_IMAGE_EXTENSIONS, CalibreBookEntry, MAX_OPF_BYTES,
    library::{classify_book_file, cover_filename_priority, is_hidden_name, path_within_root},
    opf::parse_opf_document,
};
use anyhow::{Context, Result, bail};
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

/// Parse a Calibre book folder containing `metadata.opf` and one or more convertible files.
pub fn parse_calibre_book_folder(dir: &Path) -> Result<CalibreBookEntry> {
    parse_calibre_book_folder_within(dir, None)
}

pub(super) fn parse_calibre_book_folder_within(
    dir: &Path,
    allowed_root: Option<&Path>,
) -> Result<CalibreBookEntry> {
    if !dir.is_dir() {
        bail!("Calibre book path is not a directory: {}", dir.display());
    }
    if !path_within_root(dir, allowed_root) {
        bail!("Refusing symlink escaping library root: {}", dir.display());
    }

    let opf_path = dir.join("metadata.opf");
    let opf_is_symlink = fs::symlink_metadata(&opf_path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    if opf_is_symlink && !path_within_root(&opf_path, allowed_root) {
        bail!(
            "Refusing metadata.opf escaping library root: {}",
            opf_path.display()
        );
    }
    let opf_meta = fs::metadata(&opf_path)
        .with_context(|| format!("Missing metadata.opf in {}", dir.display()))?;
    if !opf_meta.is_file() {
        bail!("metadata.opf is not a regular file in {}", dir.display());
    }
    if opf_meta.len() > MAX_OPF_BYTES {
        bail!(
            "metadata.opf exceeds the 4 MB safety limit ({} bytes)",
            opf_meta.len()
        );
    }

    let mut raw_bytes = Vec::with_capacity((opf_meta.len() as usize).min(64 * 1024));
    File::open(&opf_path)
        .with_context(|| format!("Couldn't open {}", opf_path.display()))?
        .take(MAX_OPF_BYTES + 1)
        .read_to_end(&mut raw_bytes)
        .with_context(|| format!("Couldn't read {}", opf_path.display()))?;
    if raw_bytes.len() as u64 > MAX_OPF_BYTES {
        bail!("metadata.opf exceeds the 4 MB safety limit");
    }

    let mut formats: Vec<(u8, String, String, PathBuf)> = Vec::new();
    let mut best_cover: Option<(usize, PathBuf)> = None;

    let read_dir = fs::read_dir(dir)
        .with_context(|| format!("Couldn't read Calibre folder {}", dir.display()))?;
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_hidden_name(fname) || fname.eq_ignore_ascii_case("metadata.opf") {
            continue;
        }
        let is_symlink = entry.file_type().map(|ft| ft.is_symlink()).unwrap_or(true);
        if is_symlink && !path_within_root(&path, allowed_root) {
            continue;
        }

        let fname_lower = fname.to_ascii_lowercase();
        if let Some(cov_prio) = cover_filename_priority(&fname_lower)
            && path.is_file()
            && best_cover.as_ref().is_none_or(|(p, _)| cov_prio < *p)
        {
            best_cover = Some((cov_prio, path.clone()));
            continue;
        }

        if let Some((prio, label)) = classify_book_file(&path) {
            formats.push((prio, fname_lower, label.to_owned(), path));
        }
    }

    if formats.is_empty() {
        bail!(
            "No convertible ebook or comic files found in {}",
            dir.display()
        );
    }

    formats.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.3.cmp(&b.3))
    });

    let primary_format = formats[0].2.clone();
    let primary_file = formats[0].3.clone();
    let available_formats: Vec<(String, PathBuf)> = formats
        .into_iter()
        .map(|(_, _, label, path)| (label, path))
        .collect();

    let xml_owned = String::from_utf8_lossy(&raw_bytes);
    let xml = xml_owned.trim_start_matches('\u{FEFF}');
    let doc = roxmltree::Document::parse(xml)
        .with_context(|| format!("Invalid OPF XML in {}", opf_path.display()))?;

    let mut parsed = parse_opf_document(&doc);

    let title = parsed
        .title
        .take()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| fallback_title_for_folder(dir, &primary_file));

    let cover_path = best_cover.map(|(_, p)| p).or_else(|| {
        parsed
            .guide_cover_href
            .as_deref()
            .and_then(|href| resolve_safe_guide_cover(dir, href, allowed_root))
    });

    Ok(CalibreBookEntry {
        book_dir: dir.to_path_buf(),
        primary_file,
        primary_format,
        available_formats,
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

fn fallback_title_for_folder(dir: &Path, primary_file: &Path) -> String {
    if let Some(folder_name) = dir.file_name().and_then(|n| n.to_str()) {
        let stripped = strip_calibre_id_suffix(folder_name).trim();
        if !stripped.is_empty() {
            return stripped.to_owned();
        }
    }
    if let Some(stem) = primary_file.file_stem().and_then(|s| s.to_str()) {
        let cleaned = stem.trim_end_matches(".fb2").trim();
        if !cleaned.is_empty() {
            return cleaned.to_owned();
        }
    }
    "Untitled".to_owned()
}

fn strip_calibre_id_suffix(folder_name: &str) -> &str {
    let trimmed = folder_name.trim();
    if let Some(without_paren) = trimmed.strip_suffix(')')
        && let Some((prefix, digits)) = without_paren.rsplit_once(" (")
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && !prefix.trim().is_empty()
    {
        return prefix.trim();
    }
    trimmed
}

pub(super) fn resolve_safe_guide_cover(
    dir: &Path,
    href: &str,
    allowed_root: Option<&Path>,
) -> Option<PathBuf> {
    let clean = href.trim();
    if clean.is_empty()
        || clean.contains('/')
        || clean.contains('\\')
        || clean.contains("..")
        || clean.starts_with('.')
    {
        return None;
    }
    let ext = Path::new(clean)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)?;
    if !COVER_IMAGE_EXTENSIONS.contains(&ext.as_str()) {
        return None;
    }
    let candidate = dir.join(clean);
    if !candidate.is_file() || !path_within_root(&candidate, allowed_root) {
        return None;
    }
    Some(candidate)
}
