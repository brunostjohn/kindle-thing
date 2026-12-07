use crate::engine::{
    archives::{ComicArchiveKind, detect_comic_archive_kind},
    doc_formats::{DocFormat, detect_doc_format},
    metadata::{normalize_asin, normalize_isbn},
};
use anyhow::{Context, Result, bail};
use std::{
    borrow::Cow,
    cmp::Ordering,
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering as AtomicOrdering},
};

const MAX_OPF_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CALIBRE_BOOKS: usize = 25_000;
const MAX_LIBRARY_SCAN_DEPTH: usize = 3;
const MAX_ROOT_PROBE_DEPTH: usize = 2;
const MAX_ROOT_PROBE_DIRS: usize = 32;
const MAX_VISITED_DIRS: usize = 100_000;

const COVER_FILENAMES: &[&str] = &["cover.jpg", "cover.jpeg", "cover.png", "cover.webp"];
const COVER_IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalibreBookEntry {
    pub book_dir: PathBuf,
    pub primary_file: PathBuf,
    pub primary_format: String,
    pub available_formats: Vec<(String, PathBuf)>,
    pub title: String,
    pub authors: Vec<String>,
    pub series: Option<String>,
    pub series_index: Option<String>,
    pub isbn: Option<String>,
    pub asin: Option<String>,
    pub tags: Vec<String>,
    pub rating: Option<u8>,
    pub publisher: Option<String>,
    pub description: Option<String>,
    pub language: Option<String>,
    pub sort_title: Option<String>,
    pub cover_path: Option<PathBuf>,
}

impl CalibreBookEntry {
    pub fn author_display(&self) -> String {
        self.authors.join("; ")
    }
}

/// Returns `true` iff `dir` is a directory containing a bounded `metadata.opf` (<= 4 MB)
/// and at least one convertible ebook or comic archive file.
///
/// Plain folders of comic page images (e.g. `001.jpg`, `002.jpg`, `ComicInfo.xml`) never match.
pub fn is_calibre_book_folder(dir: &Path) -> bool {
    is_calibre_book_folder_within(dir, None)
}

/// Parse a Calibre book folder containing `metadata.opf` and one or more convertible files.
pub fn parse_calibre_book_folder(dir: &Path) -> Result<CalibreBookEntry> {
    parse_calibre_book_folder_within(dir, None)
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
#[cfg_attr(not(test), allow(dead_code))]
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

/// Sort Calibre book entries naturally by author → series → numeric `series_index` → title.
pub fn sort_calibre_books(books: &mut [CalibreBookEntry]) {
    books.sort_by(compare_calibre_books);
}

/// Case-insensitive multi-word AND search returning matching indices into `books`.
pub fn search_calibre_book_indices(books: &[CalibreBookEntry], query: &str) -> Vec<usize> {
    let tokens: Vec<(String, Option<String>)> = query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|t| !t.is_empty())
        .map(|tok| {
            let compact = if tok.contains('-') {
                let stripped: String = tok.chars().filter(|&c| c != '-').collect();
                (!stripped.is_empty()).then_some(stripped)
            } else {
                None
            };
            (tok, compact)
        })
        .collect();
    if tokens.is_empty() {
        return (0..books.len()).collect();
    }

    books
        .iter()
        .enumerate()
        .filter(|(_, book)| book_matches_tokens(book, &tokens))
        .map(|(ix, _)| ix)
        .collect()
}

/// Case-insensitive multi-word AND search across title, authors, series, tags,
/// publisher, ISBN, ASIN, and primary format.
#[cfg_attr(not(test), allow(dead_code))]
pub fn search_calibre_books<'a>(
    books: &'a [CalibreBookEntry],
    query: &str,
) -> Vec<&'a CalibreBookEntry> {
    search_calibre_book_indices(books, query)
        .into_iter()
        .map(|ix| &books[ix])
        .collect()
}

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

// ============================================================================
// Internal helpers: discovery, format classification, and confinement
// ============================================================================

fn path_within_root(path: &Path, allowed_root: Option<&Path>) -> bool {
    let Some(root) = allowed_root else {
        return true;
    };
    path.canonicalize()
        .is_ok_and(|canon| canon.starts_with(root))
}

fn is_hidden_name(name: &str) -> bool {
    name.starts_with('.')
}

fn has_bounded_metadata_opf(dir: &Path, allowed_root: Option<&Path>) -> bool {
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
fn classify_book_file(path: &Path) -> Option<(u8, &'static str)> {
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

fn cover_filename_priority(fname_lower: &str) -> Option<usize> {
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

// ============================================================================
// OPF Parsing
// ============================================================================

fn parse_calibre_book_folder_within(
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

#[derive(Default)]
struct ParsedOpfFields {
    title: Option<String>,
    authors: Vec<String>,
    series: Option<String>,
    series_index: Option<String>,
    isbn: Option<String>,
    asin: Option<String>,
    tags: Vec<String>,
    rating: Option<u8>,
    publisher: Option<String>,
    description: Option<String>,
    language: Option<String>,
    sort_title: Option<String>,
    guide_cover_href: Option<String>,
}

fn parse_opf_document(doc: &roxmltree::Document<'_>) -> ParsedOpfFields {
    let mut out = ParsedOpfFields::default();

    let Some(meta_node) = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "metadata")
    else {
        return out;
    };

    // First pass over <meta> elements: collect Calibre tags and EPUB 3 refines/collections.
    let mut calibre_series: Option<String> = None;
    let mut calibre_series_index: Option<String> = None;
    let mut refined_roles: HashMap<String, String> = HashMap::new();
    let mut collections: Vec<(Option<String>, String)> = Vec::new();
    let mut collection_types: HashMap<String, String> = HashMap::new();
    let mut group_positions: HashMap<String, String> = HashMap::new();
    let mut unrefined_group_position: Option<String> = None;

    for child in meta_node.children().filter(|n| n.is_element()) {
        if child.tag_name().name() != "meta" {
            continue;
        }

        // OPF 2 / Calibre `<meta name="..." content="..."/>`
        let name_attr = child.attribute("name").unwrap_or("").trim();
        let content_attr = child.attribute("content").unwrap_or("").trim();
        if !name_attr.is_empty() && !content_attr.is_empty() {
            if name_attr.eq_ignore_ascii_case("calibre:series") && calibre_series.is_none() {
                calibre_series = Some(content_attr.to_owned());
            } else if name_attr.eq_ignore_ascii_case("calibre:series_index")
                && calibre_series_index.is_none()
            {
                calibre_series_index = normalize_series_index(content_attr);
            } else if name_attr.eq_ignore_ascii_case("calibre:rating") && out.rating.is_none() {
                out.rating = parse_calibre_rating(content_attr);
            } else if name_attr.eq_ignore_ascii_case("calibre:title_sort")
                && out.sort_title.is_none()
            {
                out.sort_title = Some(content_attr.to_owned());
            }
        }

        // EPUB 3 `<meta property="..." [refines="#id"]>value</meta>`
        let prop = child.attribute("property").unwrap_or("").trim();
        let refines = child
            .attribute("refines")
            .map(|r| r.trim().trim_start_matches('#').to_owned())
            .filter(|r| !r.is_empty());
        let text_val = collect_element_text(child);
        let val = text_val.trim();
        if prop.is_empty() || val.is_empty() {
            continue;
        }

        match prop {
            "role" => {
                if let Some(id) = refines {
                    refined_roles.insert(id, val.to_ascii_lowercase());
                }
            }
            "belongs-to-collection" => {
                let id = child
                    .attribute("id")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                collections.push((id, val.to_owned()));
            }
            "collection-type" => {
                if let Some(id) = refines {
                    collection_types.insert(id, val.to_ascii_lowercase());
                }
            }
            "group-position" => {
                if let Some(norm) = normalize_series_index(val) {
                    if let Some(id) = refines {
                        group_positions.entry(id).or_insert(norm);
                    } else if unrefined_group_position.is_none() {
                        unrefined_group_position = Some(norm);
                    }
                }
            }
            _ => {}
        }
    }

    // Resolve series & series_index: Calibre tags first, EPUB 3 fallback second.
    if let Some(ref c_series) = calibre_series {
        out.series = Some(c_series.clone());
        out.series_index = calibre_series_index.or_else(|| {
            collections
                .iter()
                .find(|(_, name)| name.eq_ignore_ascii_case(c_series))
                .and_then(|(id, _)| id.as_deref().and_then(|k| group_positions.get(k)).cloned())
                .or(unrefined_group_position)
                .or_else(|| {
                    collections.iter().find_map(|(id, _)| {
                        id.as_deref().and_then(|k| group_positions.get(k)).cloned()
                    })
                })
        });
    } else if !collections.is_empty() {
        let chosen = collections
            .iter()
            .find(|(id, _)| {
                id.as_deref()
                    .and_then(|k| collection_types.get(k))
                    .is_some_and(|t| t == "series")
            })
            .or_else(|| {
                collections.iter().find(|(id, _)| {
                    id.as_deref()
                        .and_then(|k| collection_types.get(k))
                        .is_none_or(|t| t != "set")
                })
            })
            .or_else(|| collections.first());
        if let Some((chosen_id, name)) = chosen {
            out.series = Some(name.clone());
            out.series_index = chosen_id
                .as_deref()
                .and_then(|k| group_positions.get(k))
                .cloned()
                .or(calibre_series_index)
                .or(unrefined_group_position)
                .or_else(|| {
                    (collections.len() == 1)
                        .then(|| {
                            collections
                                .first()
                                .and_then(|(id, _)| id.as_deref())
                                .and_then(|k| group_positions.get(k))
                                .cloned()
                        })
                        .flatten()
                });
        }
    } else {
        out.series_index = calibre_series_index.or(unrefined_group_position);
    }

    // Second pass over Dublin Core metadata elements.
    let mut all_creators: Vec<(String, Option<String>)> = Vec::new();
    let mut seen_tags: HashSet<String> = HashSet::new();
    let mut asin_rank = 0u8;
    let mut isbn_explicit = false;

    for child in meta_node.children().filter(|n| n.is_element()) {
        let raw_text = collect_element_text(child);
        let text = raw_text.trim();
        if text.is_empty() {
            continue;
        }
        match child.tag_name().name() {
            "title" if out.title.is_none() => {
                let clean = collapse_whitespace(text);
                if !clean.is_empty() {
                    out.title = Some(clean);
                }
            }
            "creator" => {
                let clean = collapse_whitespace(text);
                if !clean.is_empty() {
                    let attr_role = child
                        .attributes()
                        .find(|a| a.name() == "role")
                        .map(|a| a.value().trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty());
                    let role = attr_role.or_else(|| {
                        child
                            .attribute("id")
                            .map(str::trim)
                            .and_then(|id| refined_roles.get(id))
                            .cloned()
                    });
                    all_creators.push((clean, role));
                }
            }
            "publisher" if out.publisher.is_none() => {
                let clean = collapse_whitespace(text);
                if !clean.is_empty() {
                    out.publisher = Some(clean);
                }
            }
            "description" if out.description.is_none() => {
                let clean = strip_html_to_plain_text(text);
                if !clean.is_empty() {
                    out.description = Some(clean);
                }
            }
            "language" if out.language.is_none() => {
                let clean = text.to_ascii_lowercase();
                if !clean.is_empty() {
                    out.language = Some(clean);
                }
            }
            "subject" => {
                let clean = collapse_whitespace(text);
                if !clean.is_empty() && seen_tags.insert(clean.to_lowercase()) {
                    out.tags.push(clean);
                }
            }
            "identifier" => {
                extract_identifier(
                    child,
                    text,
                    &mut out.isbn,
                    &mut isbn_explicit,
                    &mut out.asin,
                    &mut asin_rank,
                );
            }
            _ => {}
        }
    }

    // Prefer creators with role `aut` or unspecified role; fall back to all creators if none match.
    let mut seen_authors: HashSet<String> = HashSet::new();
    let has_primary_author = all_creators
        .iter()
        .any(|(_, role)| role.as_deref().is_none_or(|r| r == "aut"));
    for (name, role) in all_creators {
        if has_primary_author && role.as_deref().is_some_and(|r| r != "aut") {
            continue;
        }
        if seen_authors.insert(name.to_lowercase()) {
            out.authors.push(name);
        }
    }

    // Optional `<guide><reference type="cover" href="..."/></guide>` fallback.
    if let Some(guide) = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "guide")
    {
        for child in guide.children().filter(|n| n.is_element()) {
            if child.tag_name().name() == "reference"
                && child
                    .attribute("type")
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case("cover"))
                && let Some(href) = child
                    .attribute("href")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                out.guide_cover_href = Some(href.to_owned());
                break;
            }
        }
    }

    out
}

fn extract_identifier(
    node: roxmltree::Node<'_, '_>,
    raw_id: &str,
    isbn: &mut Option<String>,
    isbn_explicit: &mut bool,
    asin: &mut Option<String>,
    asin_rank: &mut u8,
) {
    let scheme = node
        .attributes()
        .find(|a| a.name() == "scheme")
        .map(|a| a.value().trim().to_ascii_lowercase())
        .unwrap_or_default();
    let id_attr = node
        .attribute("id")
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let raw_lower = raw_id.to_ascii_lowercase();

    // ASIN classification
    let candidate_asin_rank = if scheme == "mobi-asin" || raw_lower.starts_with("mobi-asin:") {
        3
    } else if scheme.contains("asin")
        || scheme.contains("amazon")
        || id_attr.contains("asin")
        || id_attr.contains("amazon")
        || raw_lower.starts_with("amazon:")
        || raw_lower.starts_with("asin:")
        || raw_lower.starts_with("urn:asin:")
        || raw_lower.starts_with("kindle:")
    {
        2
    } else if scheme.is_empty() || scheme == "uri" || scheme == "url" {
        1
    } else {
        0
    };

    if candidate_asin_rank > 0
        && let Some(found_asin) = normalize_asin(raw_id)
        && (asin.is_none() || candidate_asin_rank > *asin_rank)
    {
        *asin = Some(found_asin);
        *asin_rank = candidate_asin_rank;
    }

    // ISBN classification (avoid mistaking numeric Goodreads/Calibre/Google IDs for ISBN-10)
    let explicit_isbn = scheme.contains("isbn")
        || id_attr.contains("isbn")
        || raw_lower.starts_with("urn:isbn:")
        || raw_lower.starts_with("isbn");
    let allow_isbn = explicit_isbn || scheme.is_empty();

    if allow_isbn && let Some(found_isbn) = normalize_isbn(raw_id) {
        let should_replace = match isbn.as_deref() {
            None => true,
            Some(existing) => {
                (existing.len() == 10 && found_isbn.len() == 13)
                    || (existing.len() == found_isbn.len() && explicit_isbn && !*isbn_explicit)
            }
        };
        if should_replace {
            *isbn = Some(found_isbn);
            *isbn_explicit = explicit_isbn;
        }
    }
}

fn collect_element_text(node: roxmltree::Node<'_, '_>) -> String {
    let mut out = String::new();
    for desc in node.descendants() {
        if desc.is_text()
            && let Some(t) = desc.text()
        {
            out.push_str(t);
        } else if desc.is_element()
            && desc != node
            && is_block_html_tag(&desc.tag_name().name().to_ascii_lowercase())
            && !out.is_empty()
            && !out.ends_with(' ')
        {
            out.push(' ');
        }
    }
    out
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_calibre_rating(raw: &str) -> Option<u8> {
    let value = raw.trim().parse::<f64>().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let clamped = value.clamp(0.0, 10.0);
    Some(((clamped / 2.0).round() as u8).min(5))
}

fn normalize_series_index(raw: &str) -> Option<String> {
    let norm = crate::engine::metadata::normalize_series_index(raw);
    (!norm.is_empty()).then_some(norm)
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

fn resolve_safe_guide_cover(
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

// ============================================================================
// HTML stripping & entity decoding
// ============================================================================

fn is_block_html_tag(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "br"
            | "li"
            | "tr"
            | "td"
            | "th"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "blockquote"
            | "hr"
            | "section"
            | "article"
            | "dt"
            | "dd"
    )
}

fn strip_html_to_plain_text(raw: &str) -> String {
    let mut text = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut skip_end_tag: Option<&'static str> = None;

    while i < len {
        if let Some(end_tag) = skip_end_tag {
            if bytes[i] == b'<'
                && let Some(close_rel) = raw[i..].find('>')
            {
                let inner = raw[i + 1..i + close_rel].trim();
                if let Some(after_slash) = inner.strip_prefix('/') {
                    let name = after_slash.split_whitespace().next().unwrap_or("");
                    if name.eq_ignore_ascii_case(end_tag) {
                        skip_end_tag = None;
                        i += close_rel + 1;
                        continue;
                    }
                }
            }
            if let Some(ch) = raw[i..].chars().next() {
                i += ch.len_utf8();
            } else {
                break;
            }
            continue;
        }

        if bytes[i] == b'<' {
            if raw[i..].starts_with("<!--") {
                if let Some(end_rel) = raw[i + 4..].find("-->") {
                    i += 4 + end_rel + 3;
                } else {
                    break;
                }
                continue;
            }
            let next_b = bytes.get(i + 1).copied();
            if next_b.is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'/' | b'!' | b'?'))
                && let Some(close_rel) = raw[i..].find('>')
            {
                let inner = raw[i + 1..i + close_rel].trim();
                let is_closing = inner.starts_with('/');
                let is_self_closing = inner.ends_with('/');
                let tag_name = inner
                    .trim_start_matches('/')
                    .split(|c: char| c.is_ascii_whitespace() || c == '/')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();

                if !is_closing && !is_self_closing {
                    if tag_name == "script" {
                        skip_end_tag = Some("script");
                    } else if tag_name == "style" {
                        skip_end_tag = Some("style");
                    }
                }
                if is_block_html_tag(&tag_name) && !text.is_empty() && !text.ends_with(' ') {
                    text.push(' ');
                }
                i += close_rel + 1;
                continue;
            }
        }

        if let Some(ch) = raw[i..].chars().next() {
            text.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    let decoded = decode_html_entities(&text);
    collapse_whitespace(&decoded)
}

fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after_amp = &rest[amp_idx + 1..];
        if let Some(semi_idx) = after_amp.find(';')
            && semi_idx > 0
            && semi_idx <= 16
        {
            let entity = &after_amp[..semi_idx];
            if let Some(ch) = decode_single_entity(entity) {
                out.push(ch);
                rest = &after_amp[semi_idx + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

fn decode_single_entity(entity: &str) -> Option<char> {
    if let Some(hex) = entity
        .strip_prefix("#x")
        .or_else(|| entity.strip_prefix("#X"))
    {
        return u32::from_str_radix(hex, 16)
            .ok()
            .filter(|&cp| cp != 0)
            .and_then(char::from_u32);
    }
    if let Some(dec) = entity.strip_prefix('#') {
        return dec
            .parse::<u32>()
            .ok()
            .filter(|&cp| cp != 0)
            .and_then(char::from_u32);
    }
    match entity {
        "amp" | "AMP" => Some('&'),
        "lt" | "LT" => Some('<'),
        "gt" | "GT" => Some('>'),
        "quot" | "QUOT" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        "mdash" => Some('\u{2014}'),
        "ndash" => Some('\u{2013}'),
        "hellip" => Some('\u{2026}'),
        "lsquo" => Some('\u{2018}'),
        "rsquo" => Some('\u{2019}'),
        "ldquo" => Some('\u{201C}'),
        "rdquo" => Some('\u{201D}'),
        "copy" => Some('\u{00A9}'),
        "reg" => Some('\u{00AE}'),
        "trade" => Some('\u{2122}'),
        "bull" => Some('\u{2022}'),
        "middot" => Some('\u{00B7}'),
        "laquo" => Some('\u{00AB}'),
        "raquo" => Some('\u{00BB}'),
        _ => None,
    }
}

// ============================================================================
// Natural sorting & multi-token search
// ============================================================================

fn author_display_cow(authors: &[String]) -> Cow<'_, str> {
    match authors {
        [] => Cow::Borrowed(""),
        [single] => Cow::Borrowed(single.as_str()),
        many => Cow::Owned(many.join("; ")),
    }
}

fn compare_calibre_books(a: &CalibreBookEntry, b: &CalibreBookEntry) -> Ordering {
    let a_author = author_display_cow(&a.authors);
    let b_author = author_display_cow(&b.authors);

    a_author
        .is_empty()
        .cmp(&b_author.is_empty())
        .then_with(|| natural_cmp_ci(&a_author, &b_author))
        .then_with(|| a.series.is_none().cmp(&b.series.is_none()))
        .then_with(|| match (&a.series, &b.series) {
            (Some(sa), Some(sb)) => natural_cmp_ci(sa, sb),
            _ => Ordering::Equal,
        })
        .then_with(|| compare_series_index(a.series_index.as_deref(), b.series_index.as_deref()))
        .then_with(|| natural_cmp_ci(&a.title, &b.title))
        .then_with(|| a.primary_file.cmp(&b.primary_file))
}

fn parse_finite_series_index(raw: Option<&str>) -> Option<f64> {
    let v = raw?
        .trim()
        .trim_start_matches('#')
        .trim()
        .parse::<f64>()
        .ok()?;
    v.is_finite().then_some(v)
}

fn compare_series_index(a: Option<&str>, b: Option<&str>) -> Ordering {
    match (parse_finite_series_index(a), parse_finite_series_index(b)) {
        (Some(na), Some(nb)) => {
            let na = if na == 0.0 { 0.0 } else { na };
            let nb = if nb == 0.0 { 0.0 } else { nb };
            na.total_cmp(&nb).then_with(|| match (a, b) {
                (Some(sa), Some(sb)) => natural_cmp_ci(sa, sb),
                _ => Ordering::Equal,
            })
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => a.is_none().cmp(&b.is_none()).then_with(|| match (a, b) {
            (Some(sa), Some(sb)) => natural_cmp_ci(sa, sb),
            _ => Ordering::Equal,
        }),
    }
}

/// Zero-allocation case-insensitive natural string comparator.
fn natural_cmp_ci(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut ai = 0usize;
    let mut bi = 0usize;

    loop {
        match (ai < ab.len(), bi < bb.len()) {
            (false, false) => return a.cmp(b),
            (false, true) => return Ordering::Less,
            (true, false) => return Ordering::Greater,
            (true, true) => {}
        }

        if ab[ai].is_ascii_digit() && bb[bi].is_ascii_digit() {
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
            let a_num = a_digits
                .iter()
                .position(|&c| c != b'0')
                .map_or(&[][..], |p| &a_digits[p..]);
            let b_num = b_digits
                .iter()
                .position(|&c| c != b'0')
                .map_or(&[][..], |p| &b_digits[p..]);
            let ord = a_num.len().cmp(&b_num.len()).then_with(|| a_num.cmp(b_num));
            if ord != Ordering::Equal {
                return ord;
            }
        } else if ab[ai] < 0x80 && bb[bi] < 0x80 {
            let ord = ab[ai]
                .to_ascii_lowercase()
                .cmp(&bb[bi].to_ascii_lowercase());
            ai += 1;
            bi += 1;
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let ac = a[ai..].chars().next().unwrap();
            let bc = b[bi..].chars().next().unwrap();
            ai += ac.len_utf8();
            bi += bc.len_utf8();
            let ord = ac.to_lowercase().cmp(bc.to_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
        }
    }
}

/// Zero-allocation case-insensitive substring check for ASCII text (with full Unicode fallback).
#[inline]
fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle_lower.is_ascii() {
        let hb = haystack.as_bytes();
        let nb = needle_lower.as_bytes();
        if nb.len() > hb.len() {
            return false;
        }
        let first = nb[0];
        let last = hb.len() - nb.len();
        for i in 0..=last {
            if hb[i].to_ascii_lowercase() == first
                && hb[i + 1..i + nb.len()]
                    .iter()
                    .zip(&nb[1..])
                    .all(|(&h, &n)| h.to_ascii_lowercase() == n)
            {
                return true;
            }
        }
        return false;
    }
    haystack.to_lowercase().contains(needle_lower)
}

fn book_matches_tokens(book: &CalibreBookEntry, tokens: &[(String, Option<String>)]) -> bool {
    tokens.iter().all(|(tok, compact_isbn)| {
        if contains_ci(&book.title, tok) || contains_ci(&book.primary_format, tok) {
            return true;
        }
        if book.authors.iter().any(|a| contains_ci(a, tok)) {
            return true;
        }
        if book.series.as_deref().is_some_and(|s| contains_ci(s, tok)) {
            return true;
        }
        if book.series_index.as_deref().is_some_and(|si| {
            let needle = tok.trim_start_matches('#');
            !needle.is_empty() && contains_ci(si, needle)
        }) {
            return true;
        }
        if book.tags.iter().any(|t| contains_ci(t, tok)) {
            return true;
        }
        if book
            .publisher
            .as_deref()
            .is_some_and(|p| contains_ci(p, tok))
        {
            return true;
        }
        if book.asin.as_deref().is_some_and(|a| contains_ci(a, tok)) {
            return true;
        }
        if let Some(isbn_val) = book.isbn.as_deref() {
            if contains_ci(isbn_val, tok) {
                return true;
            }
            if let Some(compact) = compact_isbn.as_deref()
                && contains_ci(isbn_val, compact)
            {
                return true;
            }
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

    static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(1);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            let id = NEXT_TMP_ID.fetch_add(1, AtomicOrdering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "kindle-thing-calibre-test-{}-{}-{id}",
                label,
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_file(path: &Path, content: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(path, content).expect("write test file");
    }

    #[test]
    fn parses_full_calibre_metadata_opf_and_prioritizes_formats() {
        let tmp = TestDir::new("full-opf");
        let book_dir = tmp.path().join("Frank Herbert").join("Dune (42)");
        let opf = r#"<?xml version='1.0' encoding='utf-8'?>
<package xmlns="http://www.idpf.org/2007/opf" unique-identifier="uuid_id" version="2.0">
    <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
        <dc:identifier opf:scheme="calibre" id="calibre_id">42</dc:identifier>
        <dc:identifier opf:scheme="uuid" id="uuid_id">550e8400-e29b-41d4-a716-446655440000</dc:identifier>
        <dc:title>Dune</dc:title>
        <dc:creator opf:file-as="Herbert, Frank" opf:role="aut">Frank Herbert</dc:creator>
        <dc:creator opf:file-as="Anderson, Brian" opf:role="aut">Brian Herbert</dc:creator>
        <dc:contributor opf:file-as="calibre" opf:role="bkp">calibre (7.10.0)</dc:contributor>
        <dc:description>&lt;div&gt;&lt;p&gt;Set on the desert planet &lt;b&gt;Arrakis&lt;/b&gt;&amp;mdash;also called &lt;em&gt;Dune&lt;/em&gt;.&lt;/p&gt;&lt;p&gt;Spice &amp;amp; prophecy.&lt;/p&gt;&lt;/div&gt;</dc:description>
        <dc:publisher>Ace Books</dc:publisher>
        <dc:identifier opf:scheme="ISBN">978-0-441-17271-9</dc:identifier>
        <dc:identifier opf:scheme="MOBI-ASIN">b00b7npry8</dc:identifier>
        <dc:language>eng</dc:language>
        <dc:subject>Science Fiction</dc:subject>
        <dc:subject>Classic</dc:subject>
        <dc:subject>science fiction</dc:subject>
        <meta name="calibre:series" content="Dune Chronicles"/>
        <meta name="calibre:series_index" content="1.0"/>
        <meta name="calibre:rating" content="10"/>
    </metadata>
    <guide>
        <reference type="cover" title="Cover" href="cover.jpg"/>
    </guide>
</package>"#;

        write_file(&book_dir.join("metadata.opf"), opf.as_bytes());
        write_file(&book_dir.join("cover.jpg"), b"fake-jpeg-bytes");
        write_file(&book_dir.join("Dune - Frank Herbert.pdf"), b"%PDF-1.4");
        write_file(&book_dir.join("Dune - Frank Herbert.mobi"), b"BOOKMOBI");
        write_file(&book_dir.join("Dune - Frank Herbert.epub"), b"PK\x03\x04");
        // macOS AppleDouble file must be ignored
        write_file(
            &book_dir.join("._Dune - Frank Herbert.epub"),
            b"appledouble",
        );

        assert!(is_calibre_book_folder(&book_dir));

        let entry = parse_calibre_book_folder(&book_dir).expect("parse Dune");
        assert_eq!(entry.book_dir, book_dir);
        assert_eq!(entry.title, "Dune");
        assert_eq!(entry.authors, vec!["Frank Herbert", "Brian Herbert"]);
        assert_eq!(entry.author_display(), "Frank Herbert; Brian Herbert");
        assert_eq!(entry.series.as_deref(), Some("Dune Chronicles"));
        assert_eq!(entry.series_index.as_deref(), Some("1"));
        assert_eq!(entry.isbn.as_deref(), Some("9780441172719"));
        assert_eq!(entry.asin.as_deref(), Some("B00B7NPRY8"));
        assert_eq!(entry.tags, vec!["Science Fiction", "Classic"]);
        assert_eq!(entry.rating, Some(5));
        assert_eq!(entry.publisher.as_deref(), Some("Ace Books"));
        assert_eq!(
            entry.description.as_deref(),
            Some("Set on the desert planet Arrakis\u{2014}also called Dune. Spice & prophecy.")
        );
        assert_eq!(entry.language.as_deref(), Some("eng"));
        assert_eq!(
            entry.cover_path.as_deref(),
            Some(book_dir.join("cover.jpg").as_path())
        );

        // EPUB must be selected over MOBI and PDF, and available_formats ordered by priority.
        assert_eq!(entry.primary_format, "EPUB");
        assert_eq!(
            entry.primary_file,
            book_dir.join("Dune - Frank Herbert.epub")
        );
        let labels: Vec<&str> = entry
            .available_formats
            .iter()
            .map(|(fmt, _)| fmt.as_str())
            .collect();
        assert_eq!(labels, vec!["EPUB", "MOBI", "PDF"]);
    }

    #[test]
    fn rounds_calibre_rating_and_supports_epub3_collection_fallback() {
        let tmp = TestDir::new("rating-epub3");
        let book_dir = tmp.path().join("Ursula K. Le Guin").join("Left Hand (7)");
        let opf = r##"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
    <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
        <dc:title>The Left Hand of Darkness</dc:title>
        <dc:creator>Ursula K. Le Guin</dc:creator>
        <dc:identifier>AMAZON:B00YBA7PGW</dc:identifier>
        <meta name="calibre:rating" content="7"/>
        <meta property="belongs-to-collection" id="c01">Hainish Cycle</meta>
        <meta refines="#c01" property="collection-type">series</meta>
        <meta refines="#c01" property="group-position">4</meta>
    </metadata>
</package>"##;

        write_file(&book_dir.join("metadata.opf"), opf.as_bytes());
        write_file(&book_dir.join("Left Hand.azw3"), b"azw3-data");
        write_file(&book_dir.join("Left Hand.fb2.zip"), b"fb2zip-data");
        write_file(&book_dir.join("cover.webp"), b"webp");

        let entry = parse_calibre_book_folder(&book_dir).expect("parse EPUB 3 OPF");
        assert_eq!(entry.rating, Some(4)); // 7 / 2 = 3.5 -> rounds to 4 stars
        assert_eq!(entry.series.as_deref(), Some("Hainish Cycle"));
        assert_eq!(entry.series_index.as_deref(), Some("4"));
        assert_eq!(entry.asin.as_deref(), Some("B00YBA7PGW"));
        assert_eq!(entry.primary_format, "AZW3");
        assert_eq!(
            entry.cover_path.as_deref(),
            Some(book_dir.join("cover.webp").as_path())
        );
    }

    #[test]
    fn scans_multi_author_library_ignores_caltrash_blocks_escaping_symlink_and_sorts_naturally() {
        let tmp = TestDir::new("scan-lib");
        let lib = tmp.path().join("Calibre Library");
        let outside = tmp.path().join("Outside Secret Book");

        // Standard library marker
        write_file(&lib.join("metadata.db"), b"SQLite format 3\0");

        let make_book = |dir: &Path,
                         title: &str,
                         author: &str,
                         series: Option<(&str, &str)>,
                         ext: &str| {
            let series_xml = match series {
                Some((s, idx)) => format!(
                    r#"<meta name="calibre:series" content="{s}"/><meta name="calibre:series_index" content="{idx}"/>"#
                ),
                None => String::new(),
            };
            let opf = format!(
                r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
    <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
        <dc:title>{title}</dc:title>
        <dc:creator>{author}</dc:creator>
        {series_xml}
    </metadata>
</package>"#
            );
            write_file(&dir.join("metadata.opf"), opf.as_bytes());
            write_file(&dir.join(format!("book.{ext}")), b"dummy-book");
        };

        // Out-of-order multi-author books with numeric volumes 1, 2, 10 and standalone
        make_book(
            &lib.join("Isaac Asimov").join("Foundation 10 (3)"),
            "Foundation and Earth",
            "Isaac Asimov",
            Some(("Foundation", "10")),
            "epub",
        );
        make_book(
            &lib.join("Isaac Asimov").join("Foundation 2 (2)"),
            "Foundation and Empire",
            "Isaac Asimov",
            Some(("Foundation", "2")),
            "epub",
        );
        make_book(
            &lib.join("Isaac Asimov").join("Foundation 1 (1)"),
            "Foundation",
            "Isaac Asimov",
            Some(("Foundation", "1")),
            "epub",
        );
        make_book(
            &lib.join("Frank Herbert").join("Dune (10)"),
            "Dune",
            "Frank Herbert",
            Some(("Dune", "1")),
            "epub",
        );
        make_book(
            &lib.join("Frank Herbert").join("White Plague (11)"),
            "The White Plague",
            "Frank Herbert",
            None,
            "fb2",
        );

        // Hidden .caltrash directory must be ignored
        make_book(
            &lib.join(".caltrash").join("b").join("Deleted Book (99)"),
            "Deleted Book",
            "Frank Herbert",
            None,
            "epub",
        );

        // Outside book targeted by an escaping symlink inside the library
        make_book(&outside, "Escaped Secret", "Aardvark Author", None, "epub");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, lib.join("EscapeLink"))
                .expect("create escaping symlink");
        }

        assert!(is_calibre_library_root(&lib));

        let mut progress_log: Vec<(usize, usize)> = Vec::new();
        let books = scan_calibre_library(&lib, |scanned, total| {
            progress_log.push((scanned, total));
        })
        .expect("scan Calibre library");

        // Verify progress callback is non-empty, monotonic, and ends at (5, 5)
        assert!(!progress_log.is_empty());
        assert_eq!(progress_log.first(), Some(&(0, 5)));
        assert_eq!(progress_log.last(), Some(&(5, 5)));
        for pair in progress_log.windows(2) {
            assert!(pair[0].0 <= pair[1].0);
            assert_eq!(pair[0].1, pair[1].1);
            assert!(pair[1].0 <= pair[1].1);
        }

        // Verify .caltrash and escaping symlink were excluded, and natural sort order holds:
        // Frank Herbert (Dune #1, then standalone The White Plague) -> Isaac Asimov (Foundation #1, #2, #10)
        let titles: Vec<&str> = books.iter().map(|b| b.title.as_str()).collect();
        assert_eq!(
            titles,
            vec![
                "Dune",
                "The White Plague",
                "Foundation",
                "Foundation and Empire",
                "Foundation and Earth",
            ]
        );
    }

    #[test]
    fn detects_library_root_without_metadata_db_via_shallow_probe() {
        let tmp = TestDir::new("shallow-root");
        let lib = tmp.path().join("Partial Library");
        let book_dir = lib.join("Author").join("Book (1)");
        let opf = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
    <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
        <dc:title>Book</dc:title>
    </metadata>
</package>"#;
        write_file(&book_dir.join("metadata.opf"), opf.as_bytes());
        write_file(&book_dir.join("Book.epub"), b"PK\x03\x04");

        assert!(is_calibre_library_root(&lib));
        assert!(!is_calibre_library_root(&tmp.path().join("nonexistent")));
    }

    #[test]
    fn multi_token_search_filters_across_all_fields() {
        let books = vec![
            CalibreBookEntry {
                book_dir: PathBuf::from("/lib/Herbert/Dune (1)"),
                primary_file: PathBuf::from("/lib/Herbert/Dune (1)/Dune.epub"),
                primary_format: "EPUB".into(),
                available_formats: vec![(
                    "EPUB".into(),
                    PathBuf::from("/lib/Herbert/Dune (1)/Dune.epub"),
                )],
                title: "Dune".into(),
                authors: vec!["Frank Herbert".into()],
                series: Some("Dune Chronicles".into()),
                series_index: Some("1".into()),
                isbn: Some("9780441172719".into()),
                asin: Some("B00B7NPRY8".into()),
                tags: vec!["Science Fiction".into(), "Desert".into()],
                rating: Some(5),
                publisher: Some("Ace Books".into()),
                description: None,
                language: Some("eng".into()),
                sort_title: None,
                cover_path: None,
            },
            CalibreBookEntry {
                book_dir: PathBuf::from("/lib/Asimov/Foundation (2)"),
                primary_file: PathBuf::from("/lib/Asimov/Foundation (2)/Foundation.pdf"),
                primary_format: "PDF".into(),
                available_formats: vec![(
                    "PDF".into(),
                    PathBuf::from("/lib/Asimov/Foundation (2)/Foundation.pdf"),
                )],
                title: "Foundation".into(),
                authors: vec!["Isaac Asimov".into()],
                series: Some("Foundation Series".into()),
                series_index: Some("1".into()),
                isbn: Some("9780553293357".into()),
                asin: Some("B000FC1PWA".into()),
                tags: vec!["Science Fiction".into(), "Empire".into()],
                rating: Some(5),
                publisher: Some("Bantam Spectra".into()),
                description: None,
                language: Some("eng".into()),
                sort_title: None,
                cover_path: None,
            },
        ];

        // Empty query returns all books
        assert_eq!(search_calibre_books(&books, "   ").len(), 2);

        // Cross-field AND: author + series + tag
        let res = search_calibre_books(&books, "herbert chronicles desert");
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].title, "Dune");

        // ASIN + format
        let res_asin = search_calibre_books(&books, "b000fc1pwa pdf");
        assert_eq!(res_asin.len(), 1);
        assert_eq!(res_asin[0].title, "Foundation");

        // Hyphenated ISBN + publisher
        let res_isbn = search_calibre_books(&books, "978-0-441-17271-9 ace");
        assert_eq!(res_isbn.len(), 1);
        assert_eq!(res_isbn[0].title, "Dune");

        // Tag shared by both narrowed by title
        let res_tag = search_calibre_books(&books, "science fiction");
        assert_eq!(res_tag.len(), 2);

        // Non-matching AND token rejects all
        assert!(search_calibre_books(&books, "herbert empire").is_empty());
    }

    #[test]
    fn sibling_sidecar_enriches_dropped_file_and_ignores_comic_image_folders() {
        let tmp = TestDir::new("sidecar-and-comic");

        // 1. Plain folder of comic page images must NOT be mistaken for a Calibre book folder
        let comic_dir = tmp.path().join("Akira Vol 1");
        write_file(&comic_dir.join("001.jpg"), b"\xFF\xD8\xFF\xE0");
        write_file(&comic_dir.join("002.jpg"), b"\xFF\xD8\xFF\xE0");
        write_file(&comic_dir.join("ComicInfo.xml"), b"<ComicInfo/>");
        assert!(!is_calibre_book_folder(&comic_dir));
        assert!(find_sibling_calibre_sidecar(&comic_dir.join("001.jpg")).is_none());

        // Even a comic folder with a stray metadata.opf but ONLY image pages is NOT a Calibre book folder
        write_file(
            &comic_dir.join("metadata.opf"),
            br#"<package><metadata/></package>"#,
        );
        assert!(!is_calibre_book_folder(&comic_dir));
        assert!(find_sibling_calibre_sidecar(&comic_dir.join("001.jpg")).is_none());

        // 2. Single book dropped from a Calibre folder gets enriched via sibling metadata.opf
        let book_dir = tmp.path().join("Calibre").join("Neuromancer (5)");
        let opf = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
    <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
        <dc:title>Neuromancer</dc:title>
        <dc:creator>William Gibson</dc:creator>
        <dc:identifier opf:scheme="ISBN">9780441569595</dc:identifier>
        <dc:identifier opf:scheme="ASIN">B000O76ON6</dc:identifier>
        <meta name="calibre:series" content="Sprawl"/>
        <meta name="calibre:series_index" content="1"/>
    </metadata>
</package>"#;
        let epub = book_dir.join("Neuromancer.epub");
        let cover = book_dir.join("cover.png");
        write_file(&book_dir.join("metadata.opf"), opf.as_bytes());
        write_file(&epub, b"PK\x03\x04");
        write_file(&cover, b"\x89PNG\r\n\x1a\n");

        let sidecar =
            find_sibling_calibre_sidecar(&epub).expect("should find sibling Calibre sidecar");
        assert_eq!(sidecar.title, "Neuromancer");
        assert_eq!(sidecar.author_display(), "William Gibson");
        assert_eq!(sidecar.series.as_deref(), Some("Sprawl"));
        assert_eq!(sidecar.series_index.as_deref(), Some("1"));
        assert_eq!(sidecar.isbn.as_deref(), Some("9780441569595"));
        assert_eq!(sidecar.asin.as_deref(), Some("B000O76ON6"));
        assert_eq!(sidecar.cover_path.as_deref(), Some(cover.as_path()));

        // Standalone EPUB outside any Calibre folder returns None
        let standalone = tmp.path().join("Standalone.epub");
        write_file(&standalone, b"PK\x03\x04");
        assert!(find_sibling_calibre_sidecar(&standalone).is_none());
    }

    #[test]
    fn format_priority_order_matches_full_specification() {
        let tmp = TestDir::new("format-prio");
        let dir = tmp.path().join("Priority Book (1)");
        let ordered_exts = [
            "epub", "azw3", "fb2", "fb2.zip", "mobi", "azw", "prc", "docx", "odt", "md",
            "markdown", "html", "htm", "xhtml", "rtf", "txt", "tex", "org", "adoc", "asciidoc",
            "pdf", "cbz", "cbr", "cb7", "cbt", "kfx",
        ];
        write_file(
            &dir.join("metadata.opf"),
            br#"<package xmlns="http://www.idpf.org/2007/opf"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Formats</dc:title></metadata></package>"#,
        );
        for ext in ordered_exts {
            write_file(&dir.join(format!("book.{ext}")), b"placeholder");
        }

        let entry = parse_calibre_book_folder(&dir).expect("parse format ladder");
        let actual_names: Vec<String> = entry
            .available_formats
            .iter()
            .map(|(_, p)| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        let expected_names: Vec<String> =
            ordered_exts.iter().map(|e| format!("book.{e}")).collect();
        assert_eq!(actual_names, expected_names);
        assert_eq!(entry.primary_format, "EPUB");
    }

    #[test]
    fn enforces_opf_size_limit_depth_cap_and_html_sanitization() {
        let tmp = TestDir::new("limits-and-html");

        // 1. Oversized metadata.opf (> 4 MB) must be rejected
        let big_dir = tmp.path().join("Oversized (1)");
        write_file(
            &big_dir.join("metadata.opf"),
            &vec![b' '; (MAX_OPF_BYTES as usize) + 1],
        );
        write_file(&big_dir.join("book.epub"), b"PK\x03\x04");
        assert!(!is_calibre_book_folder(&big_dir));
        assert!(parse_calibre_book_folder(&big_dir).is_err());

        // 2. Depth 1, 2, 3 are scanned; depth 4 is skipped; broken OPF does not abort scan
        let lib = tmp.path().join("DeepLib");
        let valid_opf = |title: &str| {
            format!(
                r#"<package xmlns="http://www.idpf.org/2007/opf"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>{title}</dc:title><dc:creator>Author</dc:creator></metadata></package>"#
            )
        };
        write_file(
            &lib.join("Flat (1)").join("metadata.opf"),
            valid_opf("Flat").as_bytes(),
        );
        write_file(&lib.join("Flat (1)").join("a.epub"), b"data");

        write_file(
            &lib.join("Shelf")
                .join("Author")
                .join("Level3 (3)")
                .join("metadata.opf"),
            valid_opf("Level3").as_bytes(),
        );
        write_file(
            &lib.join("Shelf")
                .join("Author")
                .join("Level3 (3)")
                .join("a.epub"),
            b"data",
        );

        write_file(
            &lib.join("A")
                .join("B")
                .join("C")
                .join("TooDeep (4)")
                .join("metadata.opf"),
            valid_opf("TooDeep").as_bytes(),
        );
        write_file(
            &lib.join("A")
                .join("B")
                .join("C")
                .join("TooDeep (4)")
                .join("a.epub"),
            b"data",
        );

        // Malformed OPF at depth 1
        write_file(
            &lib.join("Broken (2)").join("metadata.opf"),
            b"<package><unclosed",
        );
        write_file(&lib.join("Broken (2)").join("a.epub"), b"data");

        let mut log = Vec::new();
        let scanned = scan_calibre_library(&lib, |s, t| log.push((s, t))).expect("scan DeepLib");
        let titles: Vec<&str> = scanned.iter().map(|b| b.title.as_str()).collect();
        assert_eq!(titles, vec!["Flat", "Level3"]);
        assert_eq!(log.first(), Some(&(0, 3)));
        assert_eq!(log.last(), Some(&(3, 3)));

        // 3. HTML stripping edge cases & rating conversions
        assert_eq!(
            strip_html_to_plain_text(
                "<style>p{color:red}</style><!-- hidden --><p>2 &lt; 3 &amp; 5 &gt; 4</p><script>bad()</script><p>Don&#39;t panic&#x2026;</p>"
            ),
            "2 < 3 & 5 > 4 Don't panic\u{2026}"
        );
        assert_eq!(parse_calibre_rating("0"), Some(0));
        assert_eq!(parse_calibre_rating("7"), Some(4));
        assert_eq!(parse_calibre_rating("10.0"), Some(5));
        assert_eq!(parse_calibre_rating("-2"), None);
        assert_eq!(parse_calibre_rating("nope"), None);
    }

    #[test]
    fn incremental_batched_scan_streams_in_chunks_and_matches_full_scan() {
        let tmp = TestDir::new("batched-scan");
        let lib = tmp.path().join("BatchLib");
        for i in 1..=5 {
            let dir = lib
                .join(format!("Author {i}"))
                .join(format!("Book {i} ({i})"));
            let opf = format!(
                r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Book {i}</dc:title>
    <dc:creator>Author {i}</dc:creator>
  </metadata>
</package>"#
            );
            write_file(&dir.join("metadata.opf"), opf.as_bytes());
            write_file(&dir.join(format!("book-{i}.epub")), b"epub");
        }

        let mut batches = Vec::new();
        let mut collected = Vec::new();
        let total = scan_calibre_library_batched(&lib, 2, |batch, candidates, done| {
            batches.push((batch.len(), candidates, done));
            collected.extend(batch);
        })
        .expect("batched scan");

        assert_eq!(total, 5);
        assert_eq!(batches, vec![(2, 5, false), (2, 5, false), (1, 5, true)]);
        sort_calibre_books(&mut collected);
        assert_eq!(search_calibre_book_indices(&collected, "author 3"), vec![2]);
        assert_eq!(search_calibre_book_indices(&collected, "").len(), 5);
    }

    #[test]
    fn parallel_scan_ordering_and_zero_alloc_search_parity() {
        let tmp = TestDir::new("parallel-calibre");
        let lib = tmp.path().join("ParallelLib");
        for i in 1..=16 {
            let author = if i == 16 {
                "René Descartes"
            } else {
                "Ursula K. Le Guin"
            };
            let title = if i == 16 {
                "Méditations 16"
            } else {
                &format!("Earthsea {i}")
            };
            let dir = lib
                .join(format!("Author {i}"))
                .join(format!("Book {i} ({i})"));
            let opf = format!(
                r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>{title}</dc:title>
    <dc:creator>{author}</dc:creator>
    <dc:identifier opf:scheme="ISBN" xmlns:opf="http://www.idpf.org/2007/opf">978-0-547-72202-3</dc:identifier>
  </metadata>
</package>"#
            );
            write_file(&dir.join("metadata.opf"), opf.as_bytes());
            write_file(&dir.join(format!("book-{i}.epub")), b"epub");
        }

        let full = scan_calibre_library(&lib, |_, _| {}).expect("parallel full scan");
        let mut batched = Vec::new();
        scan_calibre_library_batched(&lib, 5, |batch, _, _| batched.extend(batch))
            .expect("parallel batched scan");
        sort_calibre_books(&mut batched);

        assert_eq!(full.len(), 16);
        let full_titles: Vec<&str> = full.iter().map(|b| b.title.as_str()).collect();
        let batched_titles: Vec<&str> = batched.iter().map(|b| b.title.as_str()).collect();
        assert_eq!(full_titles, batched_titles);
        // Natural numeric order: Earthsea 2 comes before Earthsea 10
        let pos2 = full_titles.iter().position(|&t| t == "Earthsea 2").unwrap();
        let pos10 = full_titles
            .iter()
            .position(|&t| t == "Earthsea 10")
            .unwrap();
        assert!(pos2 < pos10);

        // Unicode case-insensitive search + hyphenated ISBN search
        let rene = search_calibre_book_indices(&full, "rené MÉDITATIONS");
        assert_eq!(rene.len(), 1);
        assert_eq!(full[rene[0]].title, "Méditations 16");
        assert_eq!(
            search_calibre_book_indices(&full, "978-0-547-72202-3").len(),
            16
        );
    }

    #[test]
    fn reads_sibling_stem_opf_sidecar_and_matches_series_index_search() {
        let tmp = TestDir::new("stem-opf-sidecar");
        let epub = tmp.path().join("Words of Radiance.epub");
        let sidecar = tmp.path().join("Words of Radiance.opf");
        write_file(&epub, b"epub");
        let opf = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Words of Radiance</dc:title>
    <dc:creator>Brandon Sanderson</dc:creator>
    <meta name="calibre:series" content="The Stormlight Archive"/>
    <meta name="calibre:series_index" content="02.0"/>
    <meta name="calibre:title_sort" content="Words of Radiance"/>
  </metadata>
</package>"#;
        write_file(&sidecar, opf.as_bytes());

        let parsed = find_sibling_stem_opf_sidecar(&epub).expect("sibling {stem}.opf must load");
        assert_eq!(parsed.title, "Words of Radiance");
        assert_eq!(parsed.series.as_deref(), Some("The Stormlight Archive"));
        assert_eq!(parsed.series_index.as_deref(), Some("2"));
        assert_eq!(parsed.sort_title.as_deref(), Some("Words of Radiance"));

        // Search must also match series index tokens (both `2` and `#2`)
        let books = [parsed];
        assert_eq!(search_calibre_books(&books, "stormlight #2").len(), 1);
        assert_eq!(search_calibre_books(&books, "stormlight 2").len(), 1);
        assert_eq!(search_calibre_books(&books, "stormlight 9").len(), 0);
    }
}
