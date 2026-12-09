//! Shared ZIP archive path resolution and bounded entry readers.

use crate::text::percent_decode;
use std::io::{Read, Seek};

/// Resolve a relative ZIP/EPUB `href` against a `base_file` path inside the archive.
pub fn resolve_zip_relative(base_file: &str, href: &str) -> String {
    let clean_href = href.split('#').next().unwrap_or(href);
    let mut parts: Vec<&str> = base_file
        .rsplit_once('/')
        .map(|(dir, _)| dir.split('/').filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    for seg in clean_href.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

/// Read an entire ZIP entry by exact name, falling back to percent-decoded path lookup.
pub fn read_zip_entry<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    path: &str,
) -> Option<Vec<u8>> {
    read_zip_entry_bounded(archive, path, 512 * 1024 * 1024)
}

/// Read a ZIP entry up to `max_bytes` (returning `None` if missing or exceeding `max_bytes`),
/// falling back to percent-decoded lookup when `%` is present.
pub fn read_zip_entry_bounded<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    path: &str,
    max_bytes: u64,
) -> Option<Vec<u8>> {
    if let Some(bytes) = read_exact_entry_bounded(archive, path, max_bytes) {
        return Some(bytes);
    }
    if path.contains('%') {
        let decoded = percent_decode(path);
        if decoded != path {
            return read_exact_entry_bounded(archive, &decoded, max_bytes);
        }
    }
    None
}

fn read_exact_entry_bounded<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
    max_bytes: u64,
) -> Option<Vec<u8>> {
    let f = archive.by_name(name).ok()?;
    if f.size() > max_bytes {
        return None;
    }
    let cap = f.size().min(max_bytes) as usize;
    let mut buf = Vec::with_capacity(cap);
    let mut limited = f.take(max_bytes.saturating_add(1));
    limited.read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > max_bytes {
        return None;
    }
    Some(buf)
}

#[cfg(test)]
mod tests {
    use super::resolve_zip_relative;

    #[test]
    fn resolves_relative_and_parent_segments() {
        assert_eq!(
            resolve_zip_relative("OEBPS/text/ch1.xhtml", "../images/pic.jpg#frag"),
            "OEBPS/images/pic.jpg"
        );
        assert_eq!(
            resolve_zip_relative("content.opf", "./chapters/c1.xhtml"),
            "chapters/c1.xhtml"
        );
    }
}
