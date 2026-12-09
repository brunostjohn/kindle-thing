use super::types::OriginalRecord;
use crate::archives::{is_supported_comic_archive, natural_cmp_path, safe_relative_archive_path};
use anyhow::{Context, Result, bail};
use kt_core::fs_util::normalize_rel_path;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Read,
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};

const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif"];

pub fn is_cbz(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cbz"))
}

pub fn is_pdf_path(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

pub fn is_comic_source(path: &Path) -> bool {
    path.is_dir() || is_cbz(path) || is_supported_comic_archive(path)
}

fn has_image_ext_str(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Zero-seek in-memory central directory scan returning `(sorted_image_entries, comic_info_entry)`.
pub fn cbz_scan_central_dir(
    archive: &zip::ZipArchive<File>,
) -> Result<(Vec<String>, Option<String>)> {
    let mut entries = Vec::new();
    let mut comic_info_name: Option<String> = None;
    for i in 0..archive.len() {
        let Some(Ok(raw_name)) = archive.name_for_index(i) else {
            continue;
        };
        if safe_relative_archive_path(&raw_name).is_none() {
            continue;
        }
        let name = raw_name.replace('\\', "/");
        if comic_info_name.is_none()
            && name
                .rsplit('/')
                .next()
                .is_some_and(|f| f.eq_ignore_ascii_case("ComicInfo.xml"))
        {
            comic_info_name = Some(raw_name.into_owned());
            continue;
        }
        if has_image_ext_str(&name) {
            entries.push(raw_name.into_owned());
        }
    }
    if entries.is_empty() {
        bail!("This CBZ archive has no JPG, PNG, or WebP pages.");
    }
    entries.sort_by(|a, b| natural_cmp_path(a, b));
    Ok((entries, comic_info_name))
}

pub fn cbz_image_entries(path: &Path) -> Result<Vec<String>> {
    let file = File::open(path)
        .with_context(|| format!("Couldn't open CBZ archive {}", path.display()))?;
    let archive = zip::ZipArchive::new(file)
        .with_context(|| format!("Couldn't read CBZ archive {}", path.display()))?;
    Ok(cbz_scan_central_dir(&archive)?.0)
}

pub fn read_cbz_entry(path: &Path, entry_name: &str) -> Result<Vec<u8>> {
    let file = File::open(path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    let mut entry = archive.by_name(entry_name)?;
    let mut buf = Vec::with_capacity(entry.size().min(64 * 1024 * 1024) as usize);
    entry.read_to_end(&mut buf)?;
    Ok(buf)
}

/// Extract automatic chapter TOC markers from nested subfolder paths (e.g. `Chapter 01/001.jpg`,
/// `Chapter 02/001.jpg`). Strips a single common wrapper directory if present and emits a chapter
/// label on the first page of each chapter folder when at least 2 chapters (or 1 named chapter
/// following a root-level cover) exist.
pub fn extract_chapter_markers(rel_paths: &[String]) -> Vec<Option<String>> {
    let n = rel_paths.len();
    if n == 0 {
        return Vec::new();
    }
    let mut parts: Vec<Vec<&str>> = rel_paths
        .iter()
        .map(|p| p.split('/').filter(|s| !s.is_empty()).collect())
        .collect();

    // Strip a single shared top-level wrapper folder (common in downloaded CBZs)
    while parts.iter().all(|segs| segs.len() >= 2) {
        let first = parts[0][0];
        if parts.iter().all(|segs| segs[0] == first) {
            for segs in &mut parts {
                segs.remove(0);
            }
        } else {
            break;
        }
    }

    let folder_of: Vec<Option<String>> = parts
        .iter()
        .map(|segs| {
            if segs.len() >= 2 {
                Some(segs[..segs.len() - 1].join(" / "))
            } else {
                None
            }
        })
        .collect();

    let mut distinct_folders = Vec::new();
    for f in folder_of.iter().flatten() {
        if distinct_folders.last() != Some(f) {
            distinct_folders.push(f.clone());
        }
    }
    let has_root_cover = folder_of.first().is_some_and(Option::is_none);
    let meaningful =
        distinct_folders.len() >= 2 || (has_root_cover && !distinct_folders.is_empty());
    if !meaningful {
        return vec![None; n];
    }

    let mut markers = vec![None; n];
    let mut prev: Option<&str> = None;
    for (i, folder) in folder_of.iter().enumerate() {
        if let Some(name) = folder.as_deref()
            && prev != Some(name)
        {
            markers[i] = Some(name.to_owned());
            prev = Some(name);
        }
    }
    markers
}

fn is_hidden_relative(rel: &Path) -> bool {
    rel.components().any(|comp| match comp {
        Component::Normal(name) => name.to_string_lossy().starts_with('.'),
        _ => false,
    })
}

fn has_image_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

fn collect_recursive(dir: &Path, root: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let rel = path.strip_prefix(root).unwrap_or(&path);
        if is_hidden_relative(rel) {
            continue;
        }
        let ftype = entry.file_type()?;
        if ftype.is_symlink() {
            let meta = fs::metadata(&path);
            match meta {
                Ok(m) if m.is_dir() => {
                    let canon = path.canonicalize()?;
                    if !canon.starts_with(root) {
                        bail!("An image links outside the selected folder.");
                    }
                    collect_recursive(&path, root, out)?;
                }
                Ok(m) if m.is_file() => {
                    if has_image_ext(&path) {
                        let resolved = path
                            .canonicalize()
                            .with_context(|| format!("Couldn't read {}", path.display()))?;
                        if !resolved.starts_with(root) {
                            bail!("An image links outside the selected folder.");
                        }
                        let norm = normalize_rel_path(rel);
                        out.push((norm, path));
                    }
                }
                Err(_) if has_image_ext(&path) => {
                    // Broken symlink: trigger the exact same canonicalize error as before.
                    let resolved = path
                        .canonicalize()
                        .with_context(|| format!("Couldn't read {}", path.display()))?;
                    if !resolved.starts_with(root) {
                        bail!("An image links outside the selected folder.");
                    }
                }
                _ => {}
            }
        } else if ftype.is_dir() {
            collect_recursive(&path, root, out)?;
        } else if ftype.is_file() && has_image_ext(&path) {
            let norm = normalize_rel_path(rel);
            out.push((norm, path));
        }
    }
    Ok(())
}

pub fn image_paths(folder: &Path) -> Result<Vec<PathBuf>> {
    let root = folder
        .canonicalize()
        .with_context(|| format!("Couldn't open folder {}", folder.display()))?;
    if !root.is_dir() {
        bail!("Selected source is not a folder.");
    }
    let mut keyed = Vec::new();
    collect_recursive(&root, &root, &mut keyed)?;
    if keyed.is_empty() {
        bail!("This folder has no JPG, PNG, or WebP pages.");
    }
    keyed.sort_by(|(ra, _), (rb, _)| natural_cmp_path(ra, rb));
    Ok(keyed.into_iter().map(|(_, p)| p).collect())
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

/// Fast metadata-only source fingerprint using `(relative_path, size, mtime)`.
/// Avoids reading entire comic folders off disk just to check cache validity.
pub fn source_fingerprint(
    paths: &[PathBuf],
    root: &Path,
    settings_json: &str,
) -> Result<(String, Vec<OriginalRecord>)> {
    let mut hasher = Sha256::new();
    hasher.update(settings_json.as_bytes());
    let mut entries = Vec::with_capacity(paths.len());
    let mut scratch = Vec::with_capacity(128);

    for path in paths {
        let meta = fs::metadata(path)
            .with_context(|| format!("Couldn't stat source file {}", path.display()))?;
        let rel = normalize_rel_path(path.strip_prefix(root).unwrap_or(path));
        let mtime_nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let record = OriginalRecord {
            path: rel,
            bytes: meta.len(),
            mtime_nanos,
        };
        scratch.clear();
        serde_json::to_writer(&mut scratch, &record)?;
        hasher.update(&scratch);
        entries.push(record);
    }
    Ok((hex::encode(hasher.finalize()), entries))
}
