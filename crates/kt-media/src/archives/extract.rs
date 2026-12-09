//! Safe directory extraction for `.cbr` and `.cb7` archives with progress and cancellation.

use super::{
    ARCHIVE_IO_BUF_BYTES, ComicArchiveKind, MAX_7Z_MEM_LIMIT_KB, MAX_ARCHIVE_ENTRIES,
    MAX_ARCHIVE_ENTRY_BYTES, MAX_ARCHIVE_TOTAL_BYTES, MAX_COMIC_INFO_BYTES, canonical_archive_key,
    common::{
        copy_bounded_with_buf, decode_rar_member_name, is_rar_non_regular_member,
        is_sevenz_non_regular_entry, map_rar_error, map_sevenz_error, rar_base_options,
        rar_skip_decision,
    },
    detect_comic_archive_kind, is_wanted_comic_entry,
};
use crate::images::{check_cancelled, is_cancelled};
use anyhow::{Context, Result, bail};
use rars::{ArchiveReader as RarArchiveReader, ExtractionDecision};
use sevenz_rust2::{
    ArchiveReader as SevenZArchiveReader, EntryDecision, Error as SevenZError, Password,
};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{BufReader, BufWriter, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

/// Streaming pure-Rust extractor for `.cbr` (RAR 1.3–5) and `.cb7` (7-Zip) archives with
/// granular per-file progress reporting, strict path-traversal protection, symlink
/// blocking, and decompression-bomb limits.
pub fn extract_cbr_or_cb7_to_dir_with_progress<F>(
    archive_path: &Path,
    dest_dir: &Path,
    on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(usize, usize),
{
    extract_cbr_or_cb7_to_dir_with_progress_cancellable(archive_path, dest_dir, None, on_progress)
}

/// Cancellable variant of [`extract_cbr_or_cb7_to_dir_with_progress`].
pub fn extract_cbr_or_cb7_to_dir_with_progress_cancellable<F>(
    archive_path: &Path,
    dest_dir: &Path,
    cancel: Option<&AtomicBool>,
    on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(usize, usize),
{
    check_cancelled(cancel)?;
    let kind = detect_comic_archive_kind(archive_path)
        .filter(|k| matches!(k, ComicArchiveKind::Cbr | ComicArchiveKind::Cb7))
        .ok_or_else(|| anyhow::anyhow!("Expected a .cbr or .cb7 comic archive."))?;
    fs::create_dir_all(dest_dir)?;

    match kind {
        ComicArchiveKind::Cbr => extract_cbr_to_dir(archive_path, dest_dir, cancel, on_progress)?,
        ComicArchiveKind::Cb7 => extract_cb7_to_dir(archive_path, dest_dir, cancel, on_progress)?,
        _ => bail!("Expected a .cbr or .cb7 comic archive."),
    }

    check_cancelled(cancel)?;
    verify_extracted_tree_safe(dest_dir)?;
    Ok(dest_dir.to_path_buf())
}

fn extract_cbr_to_dir<F>(
    archive_path: &Path,
    dest_dir: &Path,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<()>
where
    F: FnMut(usize, usize),
{
    check_cancelled(cancel)?;
    let opts = rar_base_options();
    let archive = RarArchiveReader::read_path_with_options(archive_path, opts)
        .map_err(|e| map_rar_error(e, "open"))?;
    let legacy_enc = archive.detect_legacy_name_encoding();

    // Header-only pre-scan to validate archive safety & count extractable files for progress
    let mut expected_keys = HashSet::new();
    let mut image_count = 0usize;
    let mut is_solid = archive.is_solid();
    for member in archive.members() {
        if member.is_solid() {
            is_solid = true;
        }
        if is_rar_non_regular_member(&member) {
            continue;
        }
        let decoded = decode_rar_member_name(&member, legacy_enc);
        let Some((rel, is_img)) = is_wanted_comic_entry(&decoded) else {
            continue;
        };
        if member.meta.is_split_before || member.meta.is_split_after {
            bail!(
                "Multi-volume split .cbr archives are not supported. Combine or repack it as a single archive."
            );
        }
        if member.meta.is_encrypted {
            bail!("Password-protected .cbr archives are not supported.");
        }
        let key = canonical_archive_key(&rel);
        if expected_keys.insert(key) && is_img {
            image_count += 1;
        }
    }

    if image_count == 0 {
        bail!("No supported images found in that CBR comic archive.");
    }
    if image_count > MAX_ARCHIVE_ENTRIES {
        bail!("That CBR comic archive has more than {MAX_ARCHIVE_ENTRIES} pages.");
    }

    let total_wanted = expected_keys.len();
    let mut remaining_wanted = total_wanted;
    let mut extracted_count = 0usize;
    let mut written_keys = HashSet::with_capacity(total_wanted);
    let mut created_dirs: HashSet<PathBuf> = HashSet::new();

    let extract_res = archive.extract_with_control(opts, |member| {
        if is_cancelled(cancel) || remaining_wanted == 0 {
            return Ok(ExtractionDecision::Stop);
        }
        if is_rar_non_regular_member(member) {
            return Ok(rar_skip_decision(is_solid, member));
        }
        let decoded = decode_rar_member_name(member, legacy_enc);
        let Some((rel, is_img)) = is_wanted_comic_entry(&decoded) else {
            return Ok(rar_skip_decision(is_solid, member));
        };
        if !is_img && member.meta.unpacked_size > MAX_COMIC_INFO_BYTES {
            return Ok(rar_skip_decision(is_solid, member));
        }
        let key = canonical_archive_key(&rel);
        if !written_keys.insert(key) {
            return Ok(rar_skip_decision(is_solid, member));
        }
        let target = dest_dir.join(&rel);
        if let Some(parent) = target.parent()
            && created_dirs.insert(parent.to_path_buf())
        {
            fs::create_dir_all(parent)?;
        }
        let file = File::create(&target)?;
        extracted_count += 1;
        remaining_wanted = remaining_wanted.saturating_sub(1);
        on_progress(extracted_count, total_wanted);
        Ok(ExtractionDecision::Extract(Box::new(
            BufWriter::with_capacity(ARCHIVE_IO_BUF_BYTES, file),
        )))
    });

    check_cancelled(cancel)?;
    extract_res.map_err(|e| map_rar_error(e, "unpack"))?;
    Ok(())
}

fn extract_cb7_to_dir<F>(
    archive_path: &Path,
    dest_dir: &Path,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<()>
where
    F: FnMut(usize, usize),
{
    check_cancelled(cancel)?;
    let file = File::open(archive_path)
        .with_context(|| format!("Couldn't open CB7 archive {}", archive_path.display()))?;
    let buffered = BufReader::with_capacity(ARCHIVE_IO_BUF_BYTES, file);
    let mut reader = SevenZArchiveReader::new_with_memory_limit(
        buffered,
        Password::empty(),
        MAX_7Z_MEM_LIMIT_KB,
    )
    .map_err(|e| map_sevenz_error(e, "open"))?;

    let mut expected_keys = HashSet::new();
    let mut image_count = 0usize;
    for (idx, entry) in reader.archive().files.iter().enumerate() {
        if is_sevenz_non_regular_entry(entry) {
            continue;
        }
        let Some((rel, is_img)) = is_wanted_comic_entry(&entry.name) else {
            continue;
        };
        if reader.archive().is_file_encrypted(idx) {
            bail!("Password-protected .cb7 archives are not supported.");
        }
        let key = canonical_archive_key(&rel);
        if expected_keys.insert(key) && is_img {
            image_count += 1;
        }
    }

    if image_count == 0 {
        bail!("No supported images found in that CB7 comic archive.");
    }
    if image_count > MAX_ARCHIVE_ENTRIES {
        bail!("That CB7 comic archive has more than {MAX_ARCHIVE_ENTRIES} pages.");
    }

    let total_wanted = expected_keys.len();
    let mut remaining_wanted = total_wanted;
    let mut extracted_count = 0usize;
    let mut total_written = 0u64;
    let mut written_keys = HashSet::with_capacity(total_wanted);
    let mut created_dirs: HashSet<PathBuf> = HashSet::new();
    let mut copy_buf = vec![0u8; ARCHIVE_IO_BUF_BYTES];

    let extract_res = reader.for_each_entries_with_decision(|entry, data_reader| {
        if is_cancelled(cancel) || remaining_wanted == 0 {
            return Ok(EntryDecision::Stop);
        }
        if is_sevenz_non_regular_entry(entry) {
            return Ok(EntryDecision::Continue);
        }
        let Some((rel, is_img)) = is_wanted_comic_entry(&entry.name) else {
            return Ok(EntryDecision::Continue);
        };
        let max_bytes = if is_img {
            MAX_ARCHIVE_ENTRY_BYTES
        } else {
            MAX_COMIC_INFO_BYTES
        };
        if entry.size > max_bytes {
            return Err(SevenZError::Other(
                format!("CB7 entry '{}' exceeds safe size limit", entry.name).into(),
            ));
        }
        let key = canonical_archive_key(&rel);
        if !written_keys.insert(key) {
            return Ok(EntryDecision::Continue);
        }
        let target = dest_dir.join(&rel);
        if let Some(parent) = target.parent()
            && created_dirs.insert(parent.to_path_buf())
        {
            fs::create_dir_all(parent)?;
        }
        let mut out = BufWriter::with_capacity(ARCHIVE_IO_BUF_BYTES, File::create(&target)?);
        let copied =
            match copy_bounded_with_buf(data_reader, &mut out, max_bytes, &mut copy_buf, cancel) {
                Ok(n) => n,
                Err(err) => {
                    drop(out);
                    let _ = fs::remove_file(&target);
                    return Err(err.into());
                }
            };
        out.flush()?;
        if copied > max_bytes {
            drop(out);
            let _ = fs::remove_file(&target);
            return Err(SevenZError::Other(
                format!("CB7 entry '{}' exceeded declared size limit", entry.name).into(),
            ));
        }
        total_written = total_written.saturating_add(copied);
        if total_written > MAX_ARCHIVE_TOTAL_BYTES {
            return Err(SevenZError::TotalSizeLimitExceeded {
                max: MAX_ARCHIVE_TOTAL_BYTES,
                actual: total_written,
            });
        }
        extracted_count += 1;
        remaining_wanted = remaining_wanted.saturating_sub(1);
        on_progress(extracted_count, total_wanted);
        if remaining_wanted == 0 || is_cancelled(cancel) {
            Ok(EntryDecision::Stop)
        } else {
            Ok(EntryDecision::Continue)
        }
    });

    check_cancelled(cancel)?;
    extract_res.map_err(|e| map_sevenz_error(e, "unpack"))?;
    Ok(())
}

fn verify_extracted_tree_safe(root: &Path) -> Result<()> {
    let canonical_root = root.canonicalize()?;
    let mut stack = vec![canonical_root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                let _ = fs::remove_file(&path);
                continue;
            }
            let canon = path.canonicalize()?;
            if !canon.starts_with(&canonical_root) {
                bail!("Comic archive attempted path traversal outside extraction directory.");
            }
            if meta.is_dir() {
                stack.push(canon);
            }
        }
    }
    Ok(())
}
