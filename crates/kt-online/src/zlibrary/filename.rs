//! Content-Disposition filename parsing, Z-Library suffix stripping, filename sanitization,
//! and atomic collision-free file reservation.

use super::types::ZlibBook;
use kt_core::text::percent_decode;
use reqwest::header::{CONTENT_DISPOSITION, HeaderMap};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(super) fn derive_download_filename(headers: &HeaderMap, book: &ZlibBook) -> String {
    if let Some(cd) = headers
        .get(CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        && let Some(name) = parse_content_disposition_filename(cd)
    {
        let cleaned = clean_zlib_filename(&name);
        if !cleaned.is_empty() {
            return sanitize_filename(&cleaned);
        }
    }
    let ext = if book.extension.trim().is_empty() {
        "epub"
    } else {
        book.extension.trim()
    };
    let stem = if !book.author.trim().is_empty() {
        format!("{} - {}", book.title.trim(), book.author.trim())
    } else {
        book.title.trim().to_owned()
    };
    sanitize_filename(&format!("{stem}.{ext}"))
}

pub(super) fn parse_content_disposition_filename(cd: &str) -> Option<String> {
    // Prefer RFC 5987 `filename*=UTF-8''...` if present.
    for part in cd.split(';') {
        let p = part.trim();
        if let Some(rest) = p
            .strip_prefix("filename*=")
            .or_else(|| p.strip_prefix("FILENAME*="))
        {
            let val = rest.trim().trim_matches('"');
            let encoded = val.split_once("''").map(|(_, e)| e).unwrap_or(val);
            let decoded = percent_decode(encoded);
            if !decoded.trim().is_empty() {
                return Some(decoded);
            }
        }
    }
    for part in cd.split(';') {
        let p = part.trim();
        if let Some(rest) = p
            .strip_prefix("filename=")
            .or_else(|| p.strip_prefix("FILENAME="))
        {
            let val = rest.trim().trim_matches(['"', '\'']);
            if !val.is_empty() {
                return Some(val.to_owned());
            }
        }
    }
    None
}

pub(super) fn clean_zlib_filename(name: &str) -> String {
    let p = Path::new(name);
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let mut base = stem.to_owned();
    if let Some(idx) = base.rfind(" (") {
        let tail = &base[idx + 2..];
        if tail.ends_with(')') && (tail.contains("z-lib") || tail.contains("Z-Library")) {
            base.truncate(idx);
        }
    }
    let base = base.trim();
    if base.is_empty() {
        return name.to_owned();
    }
    if ext.is_empty() {
        base.to_owned()
    } else {
        format!("{base}.{ext}")
    }
}

pub fn sanitize_filename(raw: &str) -> String {
    let base = raw
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or("book")
        .to_owned();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "book.epub".to_owned()
    } else {
        trimmed.chars().take(160).collect()
    }
}

/// Atomically reserve a unique filename in `dest_dir` using `OpenOptions::create_new(true)` so
/// two concurrent downloads can never race and overwrite each other's output file.
pub(super) fn reserve_unique_dest_path(
    dest_dir: &Path,
    filename: &str,
) -> std::io::Result<PathBuf> {
    let try_create = |p: &Path| -> std::io::Result<bool> {
        match fs::OpenOptions::new().write(true).create_new(true).open(p) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(e),
        }
    };

    let candidate = dest_dir.join(filename);
    if try_create(&candidate)? {
        return Ok(candidate);
    }
    let path = Path::new(filename);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("book");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    for n in 2..1000 {
        let name = if ext.is_empty() {
            format!("{stem} ({n})")
        } else {
            format!("{stem} ({n}).{ext}")
        };
        let next = dest_dir.join(name);
        if try_create(&next)? {
            return Ok(next);
        }
    }
    let fallback = dest_dir.join(format!(
        "{}-{filename}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    let _ = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&fallback)?;
    Ok(fallback)
}
