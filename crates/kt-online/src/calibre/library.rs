//! Calibre library root probing, symlink-confined directory traversal, format classification,
//! and bounded parallel scanning.

use super::{
    COVER_FILENAMES, CalibreBookEntry, MAX_CALIBRE_BOOKS, MAX_LIBRARY_SCAN_DEPTH, MAX_OPF_BYTES,
    MAX_ROOT_PROBE_DEPTH, MAX_ROOT_PROBE_DIRS, MAX_VISITED_DIRS,
    folder::parse_calibre_book_folder_within, search::compare_calibre_books,
};
use anyhow::{Context, Result, bail};
use kt_core::doc_format::{DocFormat, detect_doc_format};
use kt_media::archives::{ComicArchiveKind, detect_comic_archive_kind};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering as AtomicOrdering},
};

/// Returns `true` iff `dir` is a directory containing a bounded `metadata.opf` (<= 4 MB)
/// and at least one convertible ebook or comic archive file.
///
/// Plain folders of comic page images (e.g. `001.jpg`, `002.jpg`, `ComicInfo.xml`) never match.
pub fn is_calibre_book_folder(dir: &Path) -> bool {
    is_calibre_book_folder_within(dir, None)
}

/// Returns `true` iff `dir` is a directory that looks like a Calibre library root:
/// either `metadata.db` exists directly inside `dir`, or a shallow bounded scan
/// (depth <= 2, checking at most 32 non-hidden subdirectories) discovers a Calibre book folder.
pub fn is_calibre_library_root(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    if dir.join("metadata.db").is_file() {
        return true;
    }
    let Ok(canonical_root) = dir.canonicalize() else {
        return false;
    };
    let mut visited = HashSet::new();
    visited.insert(canonical_root.clone());
    let mut checked_dirs = 0usize;
    probe_calibre_library_root(
        &canonical_root,
        &canonical_root,
        0,
        &mut checked_dirs,
        &mut visited,
    )
}

/// Scan a Calibre library root (depth <= 3) for book folders, skipping hidden directories
/// (such as `.caltrash` and `.calnotes`), refusing symlinks escaping `root`, capping at
/// 25,000 books, reporting monotonic progress via `on_progress(scanned, total_candidates)`,
/// and sorting naturally by author → series → numeric `series_index` → title.
pub fn scan_calibre_library<F>(root: &Path, mut on_progress: F) -> Result<Vec<CalibreBookEntry>>
where
    F: FnMut(usize, usize),
{
    let canonical_root = root
        .canonicalize()
        .with_context(|| format!("Couldn't open Calibre library at {}", root.display()))?;
    if !canonical_root.is_dir() {
        bail!(
            "Calibre library path is not a directory: {}",
            root.display()
        );
    }

    let mut visited_dirs = HashSet::new();
    visited_dirs.insert(canonical_root.clone());
    let mut candidate_dirs = Vec::new();
    collect_candidate_book_dirs(
        &canonical_root,
        &canonical_root,
        0,
        &mut visited_dirs,
        &mut candidate_dirs,
    );

    let total_candidates = candidate_dirs.len();
    on_progress(0, total_candidates);

    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .clamp(1, 6)
        .min(total_candidates.max(1));

    let mut books = Vec::with_capacity(total_candidates);
    if workers <= 1 || total_candidates < 8 {
        for (idx, book_dir) in candidate_dirs.into_iter().enumerate() {
            if let Ok(entry) = parse_calibre_book_folder_within(&book_dir, Some(&canonical_root)) {
                books.push(entry);
            }
            on_progress(idx + 1, total_candidates);
        }
    } else {
        // Parse in bounded parallel chunks so RAM stays small and progress remains monotonic.
        const CHUNK: usize = 64;
        let mut processed = 0usize;
        for chunk in candidate_dirs.chunks(CHUNK) {
            let chunk_entries = parse_calibre_chunk_parallel(chunk, &canonical_root, workers);
            books.extend(chunk_entries);
            processed += chunk.len();
            on_progress(processed, total_candidates);
        }
    }

    books.sort_by(compare_calibre_books);
    Ok(books)
}

/// Incrementally scan a Calibre library directory, emitting parsed books in batches of
/// `batch_size` via `on_batch(batch, total_candidates, done)` so large libraries stream into
/// the UI without blocking until every `metadata.opf` has been read.
pub fn scan_calibre_library_batched<F>(
    root: &Path,
    batch_size: usize,
    mut on_batch: F,
) -> Result<usize>
where
    F: FnMut(Vec<CalibreBookEntry>, usize, bool),
{
    let canonical_root = root
        .canonicalize()
        .with_context(|| format!("Couldn't open Calibre library at {}", root.display()))?;
    if !canonical_root.is_dir() {
        bail!(
            "Calibre library path is not a directory: {}",
            root.display()
        );
    }

    let mut visited_dirs = HashSet::new();
    visited_dirs.insert(canonical_root.clone());
    let mut candidate_dirs = Vec::new();
    collect_candidate_book_dirs(
        &canonical_root,
        &canonical_root,
        0,
        &mut visited_dirs,
        &mut candidate_dirs,
    );
    candidate_dirs.sort();

    let total_candidates = candidate_dirs.len();
    let chunk_cap = batch_size.max(1);
    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .clamp(1, 6)
        .min(chunk_cap);
    let mut batch = Vec::with_capacity(chunk_cap);
    let mut parsed_total = 0usize;

    if workers <= 1 || total_candidates < 8 {
        for book_dir in candidate_dirs {
            if let Ok(entry) = parse_calibre_book_folder_within(&book_dir, Some(&canonical_root)) {
                batch.push(entry);
                parsed_total += 1;
                if batch.len() >= chunk_cap {
                    let outgoing = std::mem::replace(&mut batch, Vec::with_capacity(chunk_cap));
                    on_batch(outgoing, total_candidates, false);
                }
            }
        }
    } else {
        for chunk in candidate_dirs.chunks(chunk_cap) {
            let parsed = parse_calibre_chunk_parallel(chunk, &canonical_root, workers);
            for entry in parsed {
                batch.push(entry);
                parsed_total += 1;
                if batch.len() >= chunk_cap {
                    let outgoing = std::mem::replace(&mut batch, Vec::with_capacity(chunk_cap));
                    on_batch(outgoing, total_candidates, false);
                }
            }
        }
    }

    on_batch(batch, total_candidates, true);
    Ok(parsed_total)
}

fn parse_calibre_chunk_parallel(
    chunk: &[PathBuf],
    canonical_root: &Path,
    max_workers: usize,
) -> Vec<CalibreBookEntry> {
    let n = chunk.len();
    let workers = max_workers.min(n).max(1);
    let next_idx = AtomicUsize::new(0);
    let slots: Vec<std::sync::Mutex<Option<CalibreBookEntry>>> =
        (0..n).map(|_| std::sync::Mutex::new(None)).collect();

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let next_ref = &next_idx;
            let slots_ref = &slots;
            scope.spawn(move || {
                loop {
                    let idx = next_ref.fetch_add(1, AtomicOrdering::Relaxed);
                    if idx >= n {
                        break;
                    }
                    if let Ok(entry) =
                        parse_calibre_book_folder_within(&chunk[idx], Some(canonical_root))
                    {
                        *slots_ref[idx].lock().unwrap() = Some(entry);
                    }
                }
            });
        }
    });

    slots
        .into_iter()
        .filter_map(|m| m.into_inner().ok().flatten())
        .collect()
}

pub(super) fn path_within_root(path: &Path, allowed_root: Option<&Path>) -> bool {
    let Some(root) = allowed_root else {
        return true;
    };
    path.canonicalize()
        .is_ok_and(|canon| canon.starts_with(root))
}

pub(super) fn is_hidden_name(name: &str) -> bool {
    name.starts_with('.')
}

pub(super) fn has_bounded_metadata_opf(dir: &Path, allowed_root: Option<&Path>) -> bool {
    let opf_path = dir.join("metadata.opf");
    if !path_within_root(&opf_path, allowed_root) {
        return false;
    }
    fs::metadata(&opf_path).is_ok_and(|m| m.is_file() && m.len() <= MAX_OPF_BYTES)
}

fn is_calibre_book_folder_within(dir: &Path, allowed_root: Option<&Path>) -> bool {
    if !dir.is_dir() || !has_bounded_metadata_opf(dir, allowed_root) {
        return false;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_hidden_name(fname) || fname.eq_ignore_ascii_case("metadata.opf") {
            continue;
        }
        if !path_within_root(&path, allowed_root) {
            continue;
        }
        if classify_book_file(&path).is_some() {
            return true;
        }
    }
    false
}

/// Classify a file as a convertible ebook/comic format and return `(priority, uppercase_label)`.
/// Lower priority values indicate higher fidelity.
pub(super) fn classify_book_file(path: &Path) -> Option<(u8, &'static str)> {
    let fname = path.file_name()?.to_str()?;
    if is_hidden_name(fname) || fname.eq_ignore_ascii_case("metadata.opf") || !path.is_file() {
        return None;
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "epub" => return Some((0, "EPUB")),
        "azw3" => return Some((1, "AZW3")),
        "mobi" => return Some((4, "MOBI")),
        "azw" => return Some((5, "AZW")),
        "prc" => return Some((6, "PRC")),
        "pdf" => return Some((20, "PDF")),
        "kfx" => return Some((25, "KFX")),
        _ => {}
    }

    if let Some(doc_fmt) = detect_doc_format(path) {
        return Some(match doc_fmt {
            DocFormat::Fb2 => (2, "FB2"),
            DocFormat::Fb2Zip => (3, "FB2"),
            DocFormat::Docx => (7, "DOCX"),
            DocFormat::Odt => (8, "ODT"),
            DocFormat::Markdown => {
                if ext == "md" {
                    (9, "MD")
                } else {
                    (10, "MD")
                }
            }
            DocFormat::Html => match ext.as_str() {
                "html" => (11, "HTML"),
                "htm" => (12, "HTML"),
                _ => (13, "XHTML"),
            },
            DocFormat::Rtf => (14, "RTF"),
            DocFormat::Txt => (15, "TXT"),
            DocFormat::Latex => (16, "TEX"),
            DocFormat::Org => (17, "ORG"),
            DocFormat::AsciiDoc => {
                if ext == "adoc" {
                    (18, "ADOC")
                } else {
                    (19, "ADOC")
                }
            }
        });
    }

    if let Some(comic_kind) = detect_comic_archive_kind(path) {
        return Some(match comic_kind {
            ComicArchiveKind::Cbz => (21, "CBZ"),
            ComicArchiveKind::Cbr => (22, "CBR"),
            ComicArchiveKind::Cb7 => (23, "CB7"),
            ComicArchiveKind::Cbt => (24, "CBT"),
        });
    }

    None
}

pub(super) fn cover_filename_priority(fname_lower: &str) -> Option<usize> {
    COVER_FILENAMES.iter().position(|&c| c == fname_lower)
}

fn probe_calibre_library_root(
    dir: &Path,
    canonical_root: &Path,
    depth: usize,
    checked_dirs: &mut usize,
    visited: &mut HashSet<PathBuf>,
) -> bool {
    if depth >= MAX_ROOT_PROBE_DEPTH || *checked_dirs >= MAX_ROOT_PROBE_DIRS {
        return false;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        if *checked_dirs >= MAX_ROOT_PROBE_DIRS {
            return false;
        }
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_hidden_name(fname) {
            continue;
        }
        let Ok(canon) = path.canonicalize() else {
            continue;
        };
        if !canon.is_dir() || !canon.starts_with(canonical_root) {
            continue;
        }
        if !visited.insert(canon.clone()) {
            continue;
        }
        *checked_dirs += 1;
        if is_calibre_book_folder_within(&canon, Some(canonical_root)) {
            return true;
        }
        if depth + 1 < MAX_ROOT_PROBE_DEPTH
            && probe_calibre_library_root(&canon, canonical_root, depth + 1, checked_dirs, visited)
        {
            return true;
        }
    }
    false
}

fn collect_candidate_book_dirs(
    dir: &Path,
    canonical_root: &Path,
    depth: usize,
    visited_dirs: &mut HashSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    if out.len() >= MAX_CALIBRE_BOOKS || visited_dirs.len() >= MAX_VISITED_DIRS {
        return;
    }

    // Single `read_dir` pass per directory: detect whether this directory is a Calibre book
    // folder (bounded `metadata.opf` + convertible book file) while simultaneously collecting
    // subdirectories, avoiding redundant `read_dir` + `canonicalize` syscalls on regular files.
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    let mut has_valid_opf = false;
    let mut has_book_file = false;
    let mut subdirs: Vec<PathBuf> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_hidden_name(fname) {
            continue;
        }
        let Ok(ftype) = entry.file_type() else {
            continue;
        };
        let is_symlink = ftype.is_symlink();

        if fname.eq_ignore_ascii_case("metadata.opf") {
            let confined = !is_symlink || path_within_root(&path, Some(canonical_root));
            if confined
                && fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= MAX_OPF_BYTES)
            {
                has_valid_opf = true;
            }
            continue;
        }

        if is_symlink {
            let Ok(canon) = path.canonicalize() else {
                continue;
            };
            if !canon.starts_with(canonical_root) {
                continue;
            }
            if canon.is_dir() {
                if depth < MAX_LIBRARY_SCAN_DEPTH {
                    subdirs.push(canon);
                }
            } else if !has_book_file && classify_book_file(&path).is_some() {
                has_book_file = true;
            }
        } else if ftype.is_dir() {
            if depth < MAX_LIBRARY_SCAN_DEPTH {
                subdirs.push(path);
            }
        } else if ftype.is_file() && !has_book_file && classify_book_file(&path).is_some() {
            has_book_file = true;
        }
    }

    if has_valid_opf && has_book_file {
        out.push(dir.to_path_buf());
        return;
    }
    if depth >= MAX_LIBRARY_SCAN_DEPTH {
        return;
    }

    for sub in subdirs {
        if out.len() >= MAX_CALIBRE_BOOKS || visited_dirs.len() >= MAX_VISITED_DIRS {
            break;
        }
        if !visited_dirs.insert(sub.clone()) {
            continue;
        }
        collect_candidate_book_dirs(&sub, canonical_root, depth + 1, visited_dirs, out);
    }
}
