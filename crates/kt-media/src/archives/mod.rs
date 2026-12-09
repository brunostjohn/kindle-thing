//! Comic archive detection (`.cbz`, `.cbt`, `.cbr`, `.cb7`), path sanitization,
//! natural sorting, pure-Rust TAR/RAR/7z inspection, streaming, and extraction.

mod common;
mod extract;
mod inspect;
mod stream;
mod tar;
#[cfg(test)]
mod tests;

pub use extract::{
    extract_cbr_or_cb7_to_dir_with_progress, extract_cbr_or_cb7_to_dir_with_progress_cancellable,
};
pub use inspect::{inspect_cbr_or_cb7, read_cbr_or_cb7_sample_page, read_cbr_or_cb7_sample_pages};
pub use stream::{PreparedArchiveStream, stream_cbr_or_cb7_pages_cancellable};
pub use tar::{CbtArchiveIndex, list_cbt_image_entries, read_cbt_comic_info, read_cbt_entry};

use std::{
    cmp::Ordering,
    fs::File,
    io::Read,
    path::{Component, Path, PathBuf},
};

pub(super) const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif"];
pub(super) const MAX_ARCHIVE_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
pub(super) const MAX_ARCHIVE_TOTAL_BYTES: u64 = 64 * 1024 * 1024 * 1024;
pub(super) const MAX_ARCHIVE_ENTRIES: usize = 200_000;
pub(super) const MAX_COMIC_INFO_BYTES: u64 = 1024 * 1024;
pub(super) const MAX_7Z_MEM_LIMIT_KB: usize = 512 * 1024; // 512 MiB dictionary cap
pub(super) const ARCHIVE_IO_BUF_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComicArchiveKind {
    Cbz,
    Cbt,
    Cbr,
    Cb7,
}

/// Fast header-only + page-1 inspection result for `.cbr` and `.cb7` archives,
/// avoiding full disk extraction when adding books to the library.
pub struct InspectedComicArchive {
    pub entries: Vec<String>,
    pub comic_info_xml: Option<String>,
    pub first_image_bytes: Option<Vec<u8>>,
    pub is_solid: bool,
}

/// Detect comic archive format for `.cbz`, `.cbt`, `.cbr`, and `.cb7` files.
/// Sniffs archive magic bytes first so misnamed archives (e.g. a ZIP saved as `.cbr`
/// or a RAR saved as `.cbz`) still open seamlessly with the right pure-Rust decoder.
pub fn detect_comic_archive_kind(path: &Path) -> Option<ComicArchiveKind> {
    if !path.is_file() {
        return None;
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let by_ext = match ext.as_str() {
        "cbz" => ComicArchiveKind::Cbz,
        "cbt" => ComicArchiveKind::Cbt,
        "cbr" => ComicArchiveKind::Cbr,
        "cb7" => ComicArchiveKind::Cb7,
        _ => return None,
    };

    if let Some(by_magic) = sniff_archive_magic(path) {
        return Some(by_magic);
    }
    Some(by_ext)
}

fn sniff_archive_magic(path: &Path) -> Option<ComicArchiveKind> {
    let mut file = File::open(path).ok()?;
    let mut head = [0u8; 512];
    let n = file.read(&mut head).ok()?;
    let slice = &head[..n];

    // 7-Zip signature: 37 7A BC AF 27 1C
    if slice.len() >= 6 && slice[..6] == [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C] {
        return Some(ComicArchiveKind::Cb7);
    }
    // RAR 1.5–4.x ("Rar!\x1A\x07\x00"), RAR 5+ ("Rar!\x1A\x07\x01\x00"), or legacy RAR 1.3 ("RE~^")
    if (slice.len() >= 7 && slice[..6] == [b'R', b'a', b'r', b'!', 0x1A, 0x07])
        || (slice.len() >= 4 && slice[..4] == [0x52, 0x45, 0x7E, 0x5E])
    {
        return Some(ComicArchiveKind::Cbr);
    }
    // ZIP signature: PK\x03\x04 (local header), PK\x05\x06 (empty EOCD), PK\x07\x08 (spanned)
    if slice.len() >= 4
        && slice[0] == b'P'
        && slice[1] == b'K'
        && matches!(
            (slice[2], slice[3]),
            (0x03, 0x04) | (0x05, 0x06) | (0x07, 0x08)
        )
    {
        return Some(ComicArchiveKind::Cbz);
    }
    // POSIX USTAR TAR magic at byte offset 257
    if slice.len() >= 263 && &slice[257..262] == b"ustar" {
        return Some(ComicArchiveKind::Cbt);
    }
    None
}

pub fn is_supported_comic_archive(path: &Path) -> bool {
    detect_comic_archive_kind(path).is_some()
}

pub(super) fn is_comic_info_name(name: &str) -> bool {
    name.rsplit(['/', '\\'])
        .next()
        .is_some_and(|base| base.eq_ignore_ascii_case("ComicInfo.xml"))
}

pub(super) fn is_supported_image_name(name: &str) -> bool {
    if name.ends_with('/') || name.ends_with('\\') {
        return false;
    }
    if safe_relative_archive_path(name).is_none() {
        return false;
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    ext.as_deref()
        .is_some_and(|e| IMAGE_EXTENSIONS.contains(&e))
}

/// Sanitize an untrusted archive member name into a safe relative `PathBuf`.
/// Rejects absolute paths, Windows drive prefixes, `..` traversal, NUL bytes,
/// hidden dotfiles, and macOS `__MACOSX` resource forks.
pub fn safe_relative_archive_path(raw_name: &str) -> Option<PathBuf> {
    if raw_name.is_empty() || raw_name.contains('\0') {
        return None;
    }
    let normalized = raw_name.replace('\\', "/");
    if normalized.starts_with('/') || normalized.ends_with('/') {
        return None;
    }
    let mut clean = PathBuf::new();
    for segment in normalized.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".."
            || segment.starts_with('.')
            || segment == "__MACOSX"
            || segment.contains(':')
        {
            return None;
        }
        clean.push(segment);
    }
    if clean.as_os_str().is_empty() {
        return None;
    }
    if clean
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return None;
    }
    Some(clean)
}

pub(super) fn canonical_archive_key(rel: &Path) -> String {
    rel.to_string_lossy().replace('\\', "/")
}

pub(super) fn is_wanted_comic_entry(raw_name: &str) -> Option<(PathBuf, bool)> {
    let rel = safe_relative_archive_path(raw_name)?;
    let key = canonical_archive_key(&rel);
    if is_comic_info_name(&key) {
        return Some((rel, false));
    }
    let ext = rel
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if ext
        .as_deref()
        .is_some_and(|e| IMAGE_EXTENSIONS.contains(&e))
    {
        return Some((rel, true));
    }
    None
}

/// Zero-allocation natural comparator for archive paths and filenames.
/// Normalizes `\` to `/` inline, compares runs of ASCII digits numerically, and
/// orders digit runs before non-digit text (matching `NatPart::Num < NatPart::Text`).
pub fn natural_cmp_path(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut ai = 0usize;
    let mut bi = 0usize;

    loop {
        match (ai < ab.len(), bi < bb.len()) {
            (false, false) => return Ordering::Equal,
            (false, true) => return Ordering::Less,
            (true, false) => return Ordering::Greater,
            (true, true) => {}
        }

        let a_is_digit = ab[ai].is_ascii_digit();
        let b_is_digit = bb[bi].is_ascii_digit();
        match (a_is_digit, b_is_digit) {
            (true, true) => {
                let a_start = ai;
                while ai < ab.len() && ab[ai].is_ascii_digit() {
                    ai += 1;
                }
                let b_start = bi;
                while bi < bb.len() && bb[bi].is_ascii_digit() {
                    bi += 1;
                }
                let a_digits = &ab[a_start..ai];
                let b_digits = &bb[b_start..bi];
                let a_nz = a_digits
                    .iter()
                    .position(|&c| c != b'0')
                    .map_or(&[][..], |p| &a_digits[p..]);
                let b_nz = b_digits
                    .iter()
                    .position(|&c| c != b'0')
                    .map_or(&[][..], |p| &b_digits[p..]);
                let ord = a_nz.len().cmp(&b_nz.len()).then_with(|| a_nz.cmp(b_nz));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            (false, false) => {
                // Fast ASCII path (almost all comic filenames); Unicode fallback for non-ASCII.
                if ab[ai] < 0x80 && bb[bi] < 0x80 {
                    let ac = if ab[ai] == b'\\' {
                        b'/'
                    } else {
                        ab[ai].to_ascii_lowercase()
                    };
                    let bc = if bb[bi] == b'\\' {
                        b'/'
                    } else {
                        bb[bi].to_ascii_lowercase()
                    };
                    ai += 1;
                    bi += 1;
                    let ord = ac.cmp(&bc);
                    if ord != Ordering::Equal {
                        return ord;
                    }
                } else {
                    let ac = a[ai..].chars().next().unwrap();
                    let bc = b[bi..].chars().next().unwrap();
                    ai += ac.len_utf8();
                    bi += bc.len_utf8();
                    let ac = if ac == '\\' { '/' } else { ac };
                    let bc = if bc == '\\' { '/' } else { bc };
                    let ord = ac.to_lowercase().cmp(bc.to_lowercase());
                    if ord != Ordering::Equal {
                        return ord;
                    }
                }
            }
        }
    }
}

pub(super) fn natural_cmp(a: &str, b: &str) -> Ordering {
    natural_cmp_path(a, b)
}
