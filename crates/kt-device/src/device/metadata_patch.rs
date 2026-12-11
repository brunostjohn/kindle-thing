//! In-place KFX metadata patching and batch series/PDOC-upgrade updates on a connected Kindle.

use super::{
    DeviceMetadataUpdateOptions, DeviceMetadataUpdateReport, KindleDevice,
    cover_extract::normalize_cover_jpeg,
    scanner::{
        collect_all_book_locations, copy_folder_recursive, delete_folder_recursive,
        find_matching_location,
    },
};
use anyhow::Result;
use kt_kfx::kfx::{KfxContainer, KfxMetadataPatch, patch_kfx_metadata};
use kt_sidecars::{generate_kindle_cover_thumbnail, kindle_thumbnail_filename};
use rustc_hash::FxHashSet;
use std::path::Path;

impl KindleDevice {
    /// Update metadata (title, author, series, series #, tags, publisher, language, ASIN)
    /// directly in-place inside DRM-free `.kfx` files on the connected Kindle, preserving `.sdr`
    /// reading progress and optionally organizing books into `DeviceFolderLayout` subfolders.
    pub fn update_books_metadata_in_place<F>(
        &mut self,
        opts: &DeviceMetadataUpdateOptions,
        mut on_progress: F,
    ) -> Result<DeviceMetadataUpdateReport>
    where
        F: FnMut(usize, usize, &str),
    {
        if opts.targets.is_empty() {
            return Ok(DeviceMetadataUpdateReport::default());
        }
        self.connect()?;
        let res = (|| -> Result<DeviceMetadataUpdateReport> {
            let session = self
                .session
                .as_deref_mut()
                .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
            let (locations, siblings_by_folder) = collect_all_book_locations(session)?;

            let mut report = DeviceMetadataUpdateReport::default();
            let total = opts.targets.len();
            let mut processed_handles: FxHashSet<u64> = FxHashSet::default();
            let mut seq_num: u32 = opts.start_index.max(1);

            for (idx, target) in opts.targets.iter().enumerate() {
                let Some(matched) = find_matching_location(&locations, &processed_handles, target)
                else {
                    report.skipped += 1;
                    report
                        .errors
                        .push(format!("Couldn't find '{target}' on Kindle."));
                    continue;
                };
                processed_handles.insert(matched.handle);
                on_progress(idx + 1, total, &matched.filename);

                let is_kfx = Path::new(&matched.filename)
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("kfx"));
                if !is_kfx {
                    report.skipped += 1;
                    report.errors.push(format!(
                        "{}: in-place editing supports KFX files (use Reprocess to convert to KFX first).",
                        matched.filename
                    ));
                    continue;
                }

                let raw_bytes = match session.download_object(matched.handle) {
                    Ok(b) => b,
                    Err(err) => {
                        report.skipped += 1;
                        report.errors.push(format!(
                            "{}: couldn't read from Kindle ({err}).",
                            matched.filename
                        ));
                        continue;
                    }
                };

                let mut per_patch = opts.patch.clone();
                if opts.auto_number_series {
                    per_patch.series_index = Some(seq_num.to_string());
                    seq_num = seq_num.saturating_add(1);
                }

                let patched = match patch_kfx_metadata(&raw_bytes, &per_patch) {
                    Ok(p) => p,
                    Err(err) => {
                        report.skipped += 1;
                        report.errors.push(format!("{}: {err}", matched.filename));
                        continue;
                    }
                };

                // Determine target destination folder (same parent folder unless organizing layout).
                let mut target_folder = matched.parent_folder;
                let mut moved_folder = false;
                if let Some(layout) = opts.organize_folder_layout
                    && let Ok(kt_root) = session.ensure_kindle_thing_folder()
                {
                    let author_joined = patched.meta.authors.join("; ");
                    let sub_segs = layout.subfolders(&author_joined, &patched.meta.series);
                    let mut dest = kt_root;
                    let mut ok = true;
                    for seg in sub_segs {
                        match session.ensure_subfolder(dest, &seg) {
                            Ok(Some(sub)) => dest = sub,
                            _ => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok && dest != matched.parent_folder {
                        target_folder = dest;
                        moved_folder = true;
                    }
                }

                // Skip redundant USB MTP rewrite when the patched KFX is byte-identical and
                // didn't move folders (saves 25-45s per unchanged 300 MB manga over USB 2.0!).
                if !moved_folder && patched.bytes == raw_bytes {
                    report.skipped += 1;
                    continue;
                }

                if moved_folder {
                    // Check free space before writing into the new folder, then remove old copy
                    // and safely copy+remove any unshared sibling `.sdr` folder!
                    if let Ok(Some(st)) = session.storage_info()
                        && st.free_bytes < (patched.bytes.len() as u64).saturating_add(64 * 1024)
                    {
                        report.skipped += 1;
                        report.errors.push(format!(
                            "{}: not enough free space on Kindle to reorganize folder.",
                            matched.filename
                        ));
                        continue;
                    }
                    if let Err(err) =
                        session.replace_bytes(target_folder, &matched.filename, &patched.bytes)
                    {
                        report.skipped += 1;
                        report.errors.push(format!(
                            "{}: couldn't write updated file ({err}).",
                            matched.filename
                        ));
                        continue;
                    }
                    let _ = session.delete_object(matched.handle);

                    // Move sibling `.sdr` folder alongside the book so reading progress follows it!
                    let stem = Path::new(&matched.filename)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or(&matched.filename);
                    let sdr_name = format!("{stem}.sdr");
                    if let Some(siblings) = siblings_by_folder.get(&matched.parent_folder)
                        && let Some((sdr_handle, _, _)) =
                            siblings.iter().find(|(_, name, is_dir)| {
                                *is_dir && name.eq_ignore_ascii_case(&sdr_name)
                            })
                        && let Ok(Some(dest_sdr)) =
                            session.ensure_subfolder(target_folder, &sdr_name)
                        && copy_folder_recursive(session, *sdr_handle, dest_sdr, 0).is_ok()
                    {
                        delete_folder_recursive(session, *sdr_handle, 0);
                    }

                    // Best-effort cleanup if the old parent subfolder is now completely empty
                    // (never touches `documents/`, `Kindle Thing/`, or `Downloads/`).
                    let docs_root = session.documents_folder().ok().flatten();
                    let kt_root = session.ensure_kindle_thing_folder().ok();
                    let is_protected = Some(matched.parent_folder) == docs_root
                        || Some(matched.parent_folder) == kt_root
                        || matched
                            .documents_path
                            .to_ascii_lowercase()
                            .starts_with("downloads/");
                    if !is_protected
                        && session
                            .list_folder_entries(matched.parent_folder)
                            .is_ok_and(|entries| entries.is_empty())
                    {
                        let _ = session.delete_object(matched.parent_folder);
                    }
                } else if let Err(err) =
                    session.replace_bytes(matched.parent_folder, &matched.filename, &patched.bytes)
                {
                    report.skipped += 1;
                    report.errors.push(format!(
                        "{}: couldn't save to Kindle ({err}).",
                        matched.filename
                    ));
                    continue;
                }

                // Best-effort refresh lockscreen thumbnail if ASIN changed and book has an embedded cover
                // (O(1)-RAM range inspect instead of `KfxContainer::deserialize` cloning every `$417`!).
                if per_patch.asin.is_some()
                    && !patched.meta.asin.trim().is_empty()
                    && let Ok(inspected) = KfxContainer::inspect_from_range(
                        patched.bytes.len() as u64,
                        &mut |off, len| {
                            let s = off as usize;
                            let e = s.saturating_add(len).min(patched.bytes.len());
                            Ok(patched.bytes[s..e].to_vec())
                        },
                    )
                    && let Some((_, cov_bytes)) = inspected.cover
                    && let Ok(Some(thumbs_folder)) = session.ensure_system_thumbnails_folder()
                {
                    let thumb_jpg = generate_kindle_cover_thumbnail(&cov_bytes)
                        .ok()
                        .or_else(|| normalize_cover_jpeg(cov_bytes));
                    if let Some(thumb_jpg) = thumb_jpg {
                        let cde = if patched.meta.cde_content_type.eq_ignore_ascii_case("EBOK") {
                            "EBOK"
                        } else {
                            "PDOC"
                        };
                        let thumb_name = kindle_thumbnail_filename(patched.meta.asin.trim(), cde);
                        let _ = session.replace_bytes(thumbs_folder, &thumb_name, &thumb_jpg);
                    }
                }

                report.updated += 1;
            }

            let _ = session.flush_writes();
            self.storage = session.storage_info().ok().flatten();
            Ok(report)
        })();
        if res.is_err() {
            let _ = self.disconnect();
        }
        res
    }

    /// Apply distinct per-book `KfxMetadataPatch` updates in-place across multiple DRM-free `.kfx`
    /// books in a single device scan (used by one-click "Auto-group series" and PDOC→EBOK upgrades).
    pub fn update_books_metadata_batch<F>(
        &mut self,
        patches: &[(String, KfxMetadataPatch)],
        mut on_progress: F,
    ) -> Result<DeviceMetadataUpdateReport>
    where
        F: FnMut(usize, usize, &str),
    {
        if patches.is_empty() {
            return Ok(DeviceMetadataUpdateReport::default());
        }
        self.connect()?;
        let res = (|| -> Result<DeviceMetadataUpdateReport> {
            let session = self
                .session
                .as_deref_mut()
                .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
            let (locations, _siblings_by_folder) = collect_all_book_locations(session)?;

            let mut report = DeviceMetadataUpdateReport::default();
            let total = patches.len();
            let mut processed_handles: FxHashSet<u64> = FxHashSet::default();

            for (idx, (target, patch)) in patches.iter().enumerate() {
                let Some(matched) = find_matching_location(&locations, &processed_handles, target)
                else {
                    report.skipped += 1;
                    report
                        .errors
                        .push(format!("Couldn't find '{target}' on Kindle."));
                    continue;
                };
                processed_handles.insert(matched.handle);
                on_progress(idx + 1, total, &matched.filename);

                let is_kfx = Path::new(&matched.filename)
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("kfx"));
                if !is_kfx {
                    report.skipped += 1;
                    continue;
                }

                let raw_bytes = match session.download_object(matched.handle) {
                    Ok(b) => b,
                    Err(err) => {
                        report.skipped += 1;
                        report.errors.push(format!(
                            "{}: couldn't read from Kindle ({err}).",
                            matched.filename
                        ));
                        continue;
                    }
                };
                let patched = match patch_kfx_metadata(&raw_bytes, patch) {
                    Ok(p) => p,
                    Err(err) => {
                        report.skipped += 1;
                        report.errors.push(format!("{}: {err}", matched.filename));
                        continue;
                    }
                };
                if patched.bytes == raw_bytes {
                    report.skipped += 1;
                    continue;
                }
                if let Err(err) =
                    session.replace_bytes(matched.parent_folder, &matched.filename, &patched.bytes)
                {
                    report.skipped += 1;
                    report.errors.push(format!(
                        "{}: couldn't save to Kindle ({err}).",
                        matched.filename
                    ));
                    continue;
                }
                // Refresh Kindle lockscreen cover thumbnail when ASIN / CDE type changed
                // (O(1)-RAM range inspect instead of `KfxContainer::deserialize` cloning every `$417`!).
                if patch.asin.is_some()
                    && !patched.meta.asin.trim().is_empty()
                    && let Ok(inspected) = KfxContainer::inspect_from_range(
                        patched.bytes.len() as u64,
                        &mut |off, len| {
                            let s = off as usize;
                            let e = s.saturating_add(len).min(patched.bytes.len());
                            Ok(patched.bytes[s..e].to_vec())
                        },
                    )
                    && let Some((_, cov_bytes)) = inspected.cover
                    && let Ok(Some(thumbs_folder)) = session.ensure_system_thumbnails_folder()
                {
                    let thumb_jpg = generate_kindle_cover_thumbnail(&cov_bytes)
                        .ok()
                        .or_else(|| normalize_cover_jpeg(cov_bytes));
                    if let Some(thumb_jpg) = thumb_jpg {
                        let cde = if patched.meta.cde_content_type.eq_ignore_ascii_case("EBOK") {
                            "EBOK"
                        } else {
                            "PDOC"
                        };
                        let thumb_name = kindle_thumbnail_filename(patched.meta.asin.trim(), cde);
                        let _ = session.replace_bytes(thumbs_folder, &thumb_name, &thumb_jpg);
                    }
                }
                report.updated += 1;
            }
            let _ = session.flush_writes();
            self.storage = session.storage_info().ok().flatten();
            Ok(report)
        })();
        if res.is_err() {
            let _ = self.disconnect();
        }
        res
    }

    /// Recursively remove empty non-system subfolders under `documents/` (never touching
    /// `documents/Downloads/`, `documents/Dictionaries/`, `documents/My Clippings/`,
    /// `documents/UserGuides/`, or `documents/Kindle Thing/` root).
    pub fn prune_empty_folders(&mut self) -> Result<Vec<String>> {
        self.connect()?;
        let res = (|| -> Result<Vec<String>> {
            let session = self
                .session
                .as_deref_mut()
                .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
            let Some(docs_root) = session.documents_folder()? else {
                return Ok(Vec::new());
            };
            let mut pruned = Vec::new();
            prune_empty_recursive(session, docs_root, "documents", 0, &mut pruned)?;
            Ok(pruned)
        })();
        if res.is_err() {
            let _ = self.disconnect();
        }
        res
    }
}

fn prune_empty_recursive(
    session: &mut dyn super::DeviceSession,
    folder: u64,
    rel: &str,
    depth: usize,
    pruned: &mut Vec<String>,
) -> Result<bool> {
    if depth > 6 {
        return Ok(false);
    }
    let lower = rel.to_ascii_lowercase();
    if lower == "documents/downloads"
        || lower.starts_with("documents/downloads/")
        || lower == "documents/dictionaries"
        || lower == "documents/my clippings"
        || lower == "documents/userguides"
    {
        return Ok(false);
    }
    let entries = session.list_folder_entries(folder)?;
    let mut non_empty = false;
    for (handle, name, _, is_dir) in entries {
        if name.is_empty() || name == "." || name == ".." || name.starts_with('.') {
            non_empty = true;
            continue;
        }
        if is_dir {
            let child_rel = format!("{rel}/{name}");
            let child_lower = child_rel.to_ascii_lowercase();
            let protected = child_lower == "documents/kindle thing"
                || child_lower == "documents/downloads"
                || child_lower == "documents/dictionaries"
                || child_lower == "documents/my clippings"
                || child_lower == "documents/userguides"
                || name.to_ascii_lowercase().ends_with(".sdr");
            let child_empty =
                prune_empty_recursive(session, handle, &child_rel, depth + 1, pruned)?;
            if child_empty && !protected {
                if session.delete_object(handle).is_ok() {
                    pruned.push(child_rel);
                } else {
                    non_empty = true;
                }
            } else {
                non_empty = true;
            }
        } else {
            non_empty = true;
        }
    }
    Ok(!non_empty)
}
