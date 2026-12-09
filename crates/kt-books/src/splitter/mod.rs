//! Comic volume splitter (by target size, page count, or equal parts).

mod comic_info;
mod pdf;
mod source;

#[cfg(test)]
mod tests;

use crate::common::COPY_BUF_BYTES;
use anyhow::{Context, Result, bail};
use comic_info::update_comic_info_xml;
use kt_media::images::{check_cancelled, is_comic_source, is_pdf_path};
use kt_online::calibre::{is_calibre_book_folder, parse_calibre_book_folder};
use pdf::write_pdf_range_into_zip;
use source::{SplitSource, open_split_source};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{BufWriter, Write as _},
    ops::Range,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};
use uuid::Uuid;

const ZIP_ENTRY_OVERHEAD: u64 = 128;
const ZIP_ARCHIVE_OVERHEAD: u64 = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SplitMode {
    MaxSizeMb(u64),
    MaxPages(usize),
    Parts(usize),
}

#[derive(Clone, Debug)]
pub struct SplitResult {
    pub output_paths: Vec<PathBuf>,
    pub part_page_counts: Vec<usize>,
}

/// Tracks created `.cbz` files and deletes them automatically if splitting errors or is cancelled.
struct SplitOutputGuard {
    paths: Vec<PathBuf>,
    armed: bool,
}

impl SplitOutputGuard {
    fn new() -> Self {
        Self {
            paths: Vec::new(),
            armed: true,
        }
    }

    fn track(&mut self, path: PathBuf) {
        self.paths.push(path);
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SplitOutputGuard {
    fn drop(&mut self) {
        if self.armed {
            for p in &self.paths {
                let _ = fs::remove_file(p);
            }
        }
    }
}

/// Split a comic folder or archive (`.cbz`, `.cbt`, `.cbr`, `.cb7`) into multiple contiguous
/// `.cbz` volumes using single-page streaming (flat RAM), optional leading/trailing page trimming,
/// updated `ComicInfo.xml` numbering, and cancellation with automatic partial-output cleanup.
#[allow(clippy::too_many_arguments)]
pub fn split_comic_into_cbz_volumes<F>(
    source: &Path,
    dest_dir: &Path,
    base_name: &str,
    mode: SplitMode,
    trim_leading: usize,
    trim_trailing: usize,
    cancel: Option<&AtomicBool>,
    mut progress: F,
) -> Result<SplitResult>
where
    F: FnMut(usize, usize),
{
    check_cancelled(cancel)?;
    match mode {
        SplitMode::MaxSizeMb(0) => bail!("Target split size must be at least 1 MB."),
        SplitMode::MaxPages(0) => bail!("Pages per part must be at least 1."),
        SplitMode::Parts(0) => bail!("Number of parts must be at least 1."),
        _ => {}
    }
    let effective_source_buf: PathBuf;
    let effective_source = if source.is_dir() && is_calibre_book_folder(source) {
        if let Ok(cal) = parse_calibre_book_folder(source) {
            effective_source_buf = cal.primary_file;
            effective_source_buf.as_path()
        } else {
            source
        }
    } else {
        source
    };

    if !is_comic_source(effective_source) && !is_pdf_path(effective_source) {
        bail!(
            "'{}' is not a comic folder, archive, or PDF.",
            source.display()
        );
    }

    let need_sizes = matches!(mode, SplitMode::MaxSizeMb(_));
    let (mut split_source, comic_info_xml) = open_split_source(effective_source, cancel)?;

    let raw_total = split_source.len();
    if raw_total == 0 {
        bail!("No comic pages were found to split.");
    }
    if trim_leading.saturating_add(trim_trailing) >= raw_total {
        bail!("Trim settings exclude all pages in this comic.");
    }
    let trim_start = trim_leading;
    let trim_end = raw_total - trim_trailing;
    let kept_total = trim_end - trim_start;
    let kept_sizes = split_source.collect_kept_sizes(trim_start..trim_end, need_sizes, cancel)?;

    if let SplitSource::Pdf { doc, .. } = &split_source {
        check_cancelled(cancel)?;
        doc.prewarm_all_pages();
    }

    let ranges = compute_split_ranges(kept_total, &kept_sizes, mode);
    let total_parts = ranges.len();
    let sanitized_base = sanitize_base_name(base_name);

    check_cancelled(cancel)?;
    fs::create_dir_all(dest_dir).with_context(|| {
        format!(
            "Couldn't create destination directory {}",
            dest_dir.display()
        )
    })?;

    let canonical_source = effective_source.canonicalize().ok();
    let canonical_dest_dir = dest_dir
        .canonicalize()
        .unwrap_or_else(|_| dest_dir.to_path_buf());
    let mut reserved_targets: HashSet<PathBuf> = HashSet::with_capacity(total_parts);

    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    let mut copy_buf = if matches!(split_source, SplitSource::Pdf { .. }) {
        Vec::new()
    } else {
        vec![0u8; COPY_BUF_BYTES]
    };

    let mut guard = SplitOutputGuard::new();
    let mut staged_parts: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(total_parts);
    let mut output_paths = Vec::with_capacity(total_parts);
    let mut part_page_counts = Vec::with_capacity(total_parts);
    let mut written_pages = 0usize;

    for (part_zero_idx, range) in ranges.into_iter().enumerate() {
        check_cancelled(cancel)?;
        let part_num = part_zero_idx + 1;
        let part_path = pick_unique_part_path(
            dest_dir,
            &canonical_dest_dir,
            canonical_source.as_deref(),
            &sanitized_base,
            part_num,
            &mut reserved_targets,
        );
        let temp_name = format!(
            ".{sanitized_base}.part-{part_num:02}-{}.pending.cbz",
            &Uuid::new_v4().simple().to_string()[..8]
        );
        let temp_path = dest_dir.join(temp_name);
        guard.track(temp_path.clone());

        let range_start = range.start;
        let page_count = range.len();
        {
            let file = File::create(&temp_path)
                .with_context(|| format!("Couldn't create {}", temp_path.display()))?;
            let mut zip = zip::ZipWriter::new(BufWriter::with_capacity(2 * 1024 * 1024, file))
                .set_auto_large_file();

            if let Some(ref raw_xml) = comic_info_xml {
                let updated_xml = update_comic_info_xml(
                    raw_xml,
                    part_num,
                    total_parts,
                    trim_start + range_start,
                    page_count,
                );
                zip.start_file("ComicInfo.xml", deflated)?;
                zip.write_all(updated_xml.as_bytes())?;
            }

            let mut used_names = HashSet::with_capacity(page_count);
            if let SplitSource::Pdf { doc, cached_pages } = &mut split_source {
                write_pdf_range_into_zip(
                    doc,
                    cached_pages,
                    (trim_start + range.start)..(trim_start + range.end),
                    &mut used_names,
                    &mut zip,
                    stored,
                    cancel,
                    &mut written_pages,
                    kept_total,
                    &mut progress,
                )?;
            } else {
                for (local_idx, rel_idx) in range.enumerate() {
                    check_cancelled(cancel)?;
                    let src_idx = trim_start + rel_idx;
                    split_source.write_non_pdf_page_into_zip(
                        src_idx,
                        local_idx,
                        &mut used_names,
                        &mut zip,
                        stored,
                        &mut copy_buf,
                    )?;
                    written_pages += 1;
                    progress(written_pages, kept_total);
                }
            }

            check_cancelled(cancel)?;
            zip.finish()?;
        }

        staged_parts.push((temp_path, part_path));
        part_page_counts.push(page_count);
    }

    // Release any open handles on `source` before moving staged parts into place.
    drop(split_source);
    check_cancelled(cancel)?;

    for (temp_path, part_path) in staged_parts {
        fs::rename(&temp_path, &part_path)
            .with_context(|| format!("Couldn't finalize split volume {}", part_path.display()))?;
        guard.track(part_path.clone());
        output_paths.push(part_path);
    }

    guard.disarm();
    Ok(SplitResult {
        output_paths,
        part_page_counts,
    })
}

fn pick_unique_part_path(
    dest_dir: &Path,
    canonical_dest_dir: &Path,
    canonical_source: Option<&Path>,
    sanitized_base: &str,
    part_num: usize,
    reserved: &mut HashSet<PathBuf>,
) -> PathBuf {
    let mut suffix = 0usize;
    loop {
        let name = if suffix == 0 {
            format!("{sanitized_base} - Part {part_num:02}.cbz")
        } else {
            format!("{sanitized_base} - Part {part_num:02} ({}).cbz", suffix + 1)
        };
        let candidate = dest_dir.join(&name);
        let canonical_candidate = canonical_dest_dir.join(&name);
        let hits_source = canonical_source.is_some_and(|s| s == canonical_candidate);
        let already_exists = candidate.exists() || reserved.contains(&canonical_candidate);
        if !hits_source && !already_exists {
            reserved.insert(canonical_candidate);
            return candidate;
        }
        suffix += 1;
    }
}

fn compute_split_ranges(
    kept_total: usize,
    kept_sizes: &[u64],
    mode: SplitMode,
) -> Vec<Range<usize>> {
    match mode {
        SplitMode::MaxPages(max_pages) => {
            let step = max_pages.max(1);
            let mut ranges = Vec::with_capacity(kept_total.div_ceil(step));
            let mut start = 0usize;
            while start < kept_total {
                let end = (start + step).min(kept_total);
                ranges.push(start..end);
                start = end;
            }
            ranges
        }
        SplitMode::Parts(parts) => {
            let n = parts.clamp(1, kept_total);
            let base = kept_total / n;
            let rem = kept_total % n;
            let mut ranges = Vec::with_capacity(n);
            let mut start = 0usize;
            for i in 0..n {
                let len = base + usize::from(i < rem);
                let end = start + len;
                ranges.push(start..end);
                start = end;
            }
            ranges
        }
        SplitMode::MaxSizeMb(max_mb) => {
            let max_bytes = max_mb.max(1).saturating_mul(1024 * 1024);
            let mut ranges = Vec::new();
            let mut start = 0usize;
            while start < kept_total {
                let mut acc = ZIP_ARCHIVE_OVERHEAD;
                let mut end = start;
                while end < kept_total {
                    let entry_cost = kept_sizes[end].saturating_add(ZIP_ENTRY_OVERHEAD);
                    if end > start && acc.saturating_add(entry_cost) > max_bytes {
                        break;
                    }
                    acc = acc.saturating_add(entry_cost);
                    end += 1;
                }
                ranges.push(start..end);
                start = end;
            }
            ranges
        }
    }
}

fn sanitize_base_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(|c| c == ' ' || c == '.');
    let limited: String = trimmed.chars().take(120).collect();
    let final_name = limited.trim_matches(|c| c == ' ' || c == '.');
    if final_name.is_empty() {
        "Comic".into()
    } else {
        final_name.to_owned()
    }
}
