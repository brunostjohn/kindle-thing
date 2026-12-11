//! Book and sidecar transfer (`copy`, `copy_with_options`) onto a connected Kindle.

use super::{
    CopyOptions, DeviceSession, KindleDevice, REMOTE_SUBFOLDER, TransferReceipt,
    session::{format_transfer_progress, is_cancelled, sanitize_slug},
};
use anyhow::{Context, Result, bail};
use kt_kfx::kfx::{KfxContainer, KfxPositionMap, remap_yjf_bytes};
use kt_sidecars::build_wordwise_dictionary_klld;
use std::{fs, path::Path, time::Instant};

/// Snapshot of an existing on-device KFX's `$265`/`$550` position map and `.sdr/*.yjf` progress
/// files taken *before* `replace_in_place` overwrites the `.kfx`, so reading progress can be
/// remapped cleanly onto the new KFX's EIDs/PIDs after upload.
struct PendingYjfRemap {
    old_map: KfxPositionMap,
    sdr_folder: u64,
    yjf_files: Vec<(String, Vec<u8>)>,
}

fn snapshot_kfx_progress_for_remap(
    session: &mut dyn DeviceSession,
    parent_folder: u64,
    old_kfx_handle: u64,
    old_kfx_size: u64,
    target_filename: &str,
) -> Option<PendingYjfRemap> {
    let target_stem = Path::new(target_filename)
        .file_stem()
        .and_then(|s| s.to_str())?;
    let sdr_name = format!("{target_stem}.sdr");
    let siblings = session.list_folder_entries(parent_folder).ok()?;
    let (sdr_folder, _, _, _) = siblings
        .into_iter()
        .find(|(_, name, _, is_dir)| *is_dir && name.eq_ignore_ascii_case(&sdr_name))?;
    let sdr_entries = session.list_folder_entries(sdr_folder).ok()?;
    let mut yjf_files = Vec::new();
    for (h, name, size, is_dir) in sdr_entries {
        if !is_dir
            && size > 0
            && size <= 512 * 1024
            && name.to_ascii_lowercase().ends_with(".yjf")
            && let Ok(bytes) = session.download_object(h)
        {
            yjf_files.push((name, bytes));
        }
    }
    if yjf_files.is_empty() {
        return None;
    }
    let old_map = KfxPositionMap::from_range(old_kfx_size, &mut |offset, len| {
        session.read_object_range(old_kfx_handle, offset, len)
    })
    .ok()?;
    Some(PendingYjfRemap {
        old_map,
        sdr_folder,
        yjf_files,
    })
}

fn apply_yjf_remap_after_replace(
    session: &mut dyn DeviceSession,
    pending: PendingYjfRemap,
    new_kfx_path: &Path,
) {
    let Ok(new_map) = KfxPositionMap::from_file(new_kfx_path) else {
        return;
    };
    let is_comic = KfxContainer::inspect_file(new_kfx_path)
        .map(|(meta, _)| meta.is_comic)
        .unwrap_or(false);
    for (name, old_bytes) in pending.yjf_files {
        if let Ok(remapped) = remap_yjf_bytes(&old_bytes, &pending.old_map, &new_map, is_comic) {
            let _ = session.replace_bytes(pending.sdr_folder, &name, &remapped.bytes);
        }
    }
}

impl KindleDevice {
    pub fn copy<F>(
        &mut self,
        output: &Path,
        expected_hash: &str,
        expected_size: u64,
        title: &str,
        progress: F,
    ) -> Result<TransferReceipt>
    where
        F: FnMut(&str, &str, f32) + Send,
    {
        self.copy_with_options(
            output,
            expected_hash,
            expected_size,
            title,
            CopyOptions::default(),
            progress,
        )
    }

    pub fn copy_with_options<F>(
        &mut self,
        output: &Path,
        expected_hash: &str,
        expected_size: u64,
        title: &str,
        options: CopyOptions<'_>,
        progress: F,
    ) -> Result<TransferReceipt>
    where
        F: FnMut(&str, &str, f32) + Send,
    {
        match self.copy_inner(
            output,
            expected_hash,
            expected_size,
            title,
            options,
            progress,
        ) {
            Ok(receipt) => Ok(receipt),
            Err(error) => {
                let _ = self.disconnect();
                Err(error)
            }
        }
    }

    fn copy_inner<F>(
        &mut self,
        output: &Path,
        content_hash: &str,
        expected_size: u64,
        title: &str,
        options: CopyOptions<'_>,
        mut progress: F,
    ) -> Result<TransferReceipt>
    where
        F: FnMut(&str, &str, f32) + Send,
    {
        if is_cancelled(options.cancel) {
            bail!("Transfer cancelled.");
        }
        let is_kfx = output
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("kfx"));
        if is_kfx && expected_size >= kt_kfx::kfx::KINDLE_KFX_HARD_MAX_BYTES {
            bail!(
                "This KFX file is {:.2} GB, which exceeds Kindle's 2 GB 32-bit KFX limit (Kindle cannot index or open single KFX files over 2 GB). Reconvert to automatically split it into Kindle-safe volumes.",
                expected_size as f64 / 1_073_741_824.0
            );
        }
        if expected_size >= u32::MAX as u64 {
            bail!(
                "This file is {:.2} GB, which exceeds the 4 GB single-file limit for USB MTP Kindle transfers. Split it into smaller volumes before copying.",
                expected_size as f64 / 1_073_741_824.0
            );
        }
        if self.session.is_none() {
            progress("copying", "Connecting to Kindle over USB…", 0.02);
        }
        self.connect()?;
        if is_cancelled(options.cancel) {
            bail!("Transfer cancelled.");
        }
        let local_size = fs::metadata(output)
            .with_context(|| format!("Couldn't find converted file {}", output.display()))?
            .len();
        if local_size != expected_size {
            bail!("The converted file changed. Convert it again before copying.");
        }

        let session = self
            .session
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
        progress("copying", "Checking Kindle Documents folder…", 0.05);

        let ext = output
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty())
            .unwrap_or("kfx");

        let mut replace_old_handle: Option<u64> = None;
        let mut replace_in_place = false;
        let (folder, filename, mut path_segments) = if let Some(orig_docs_path) = options
            .replace_documents_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Some(docs_root) = session.documents_folder()?
        {
            let norm = orig_docs_path.replace('\\', "/");
            let parts: Vec<&str> = norm
                .split('/')
                .filter(|s| !s.is_empty() && *s != "." && *s != "..")
                .collect();
            if let Some((&orig_fname, dir_parts)) = parts.split_last() {
                let mut cur = docs_root;
                let mut resolved_dirs = Vec::with_capacity(dir_parts.len());
                let mut ok = true;
                for &seg in dir_parts {
                    if let Ok(Some(sub)) = session.ensure_subfolder(cur, seg) {
                        cur = sub;
                        resolved_dirs.push(seg.to_owned());
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    let orig_stem = Path::new(orig_fname)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(orig_fname);
                    let target_fname = format!("{orig_stem}.{ext}");
                    replace_old_handle = session.find_file(cur, orig_fname).ok().flatten();
                    replace_in_place = true;
                    let mut segs = Vec::with_capacity(2 + resolved_dirs.len());
                    segs.push("documents".into());
                    segs.extend(resolved_dirs);
                    segs.push(target_fname.clone());
                    (cur, target_fname, segs)
                } else {
                    let f = session.ensure_kindle_thing_folder()?;
                    let slug = sanitize_slug(title);
                    let short_hash = &content_hash[..content_hash.len().min(16)];
                    let fname = format!("{slug}-{short_hash}.{ext}");
                    (
                        f,
                        fname.clone(),
                        vec!["documents".into(), REMOTE_SUBFOLDER.into(), fname],
                    )
                }
            } else {
                let f = session.ensure_kindle_thing_folder()?;
                let slug = sanitize_slug(title);
                let short_hash = &content_hash[..content_hash.len().min(16)];
                let fname = format!("{slug}-{short_hash}.{ext}");
                (
                    f,
                    fname.clone(),
                    vec!["documents".into(), REMOTE_SUBFOLDER.into(), fname],
                )
            }
        } else {
            let mut folder = session.ensure_kindle_thing_folder()?;
            let subfolders = options
                .folder_layout
                .subfolders(options.author, options.series);
            let mut created_subfolders = Vec::with_capacity(subfolders.len());
            for seg in subfolders {
                if is_cancelled(options.cancel) {
                    bail!("Transfer cancelled.");
                }
                if let Some(sub_handle) = session.ensure_subfolder(folder, &seg)? {
                    folder = sub_handle;
                    created_subfolders.push(seg);
                } else {
                    break;
                }
            }
            let slug = sanitize_slug(title);
            let short_hash = &content_hash[..content_hash.len().min(16)];
            let filename = format!("{slug}-{short_hash}.{ext}");
            let mut segs = Vec::with_capacity(3 + created_subfolders.len());
            segs.push("documents".into());
            segs.push(REMOTE_SUBFOLDER.into());
            segs.extend(created_subfolders);
            segs.push(filename.clone());
            (folder, filename, segs)
        };

        let existing_handle = session.find_file(folder, &filename)?;
        let mut pending_yjf_remap: Option<PendingYjfRemap> = None;
        let need_upload = if replace_in_place {
            if let Some(old_same) = existing_handle {
                let reclaimed = session.get_file_size(old_same).unwrap_or(0);
                if let Ok(Some(st)) = session.storage_info()
                    && st.free_bytes.saturating_add(reclaimed)
                        < expected_size.saturating_add(64 * 1024)
                {
                    bail!("Not enough free space on your Kindle to replace '{filename}'.");
                }
                if is_kfx && reclaimed > 0 {
                    pending_yjf_remap = snapshot_kfx_progress_for_remap(
                        session.as_mut(),
                        folder,
                        old_same,
                        reclaimed,
                        &filename,
                    );
                }
                session.delete_object(old_same)?;
                if replace_old_handle == Some(old_same) {
                    replace_old_handle = None;
                }
            }
            true
        } else if let Some(remote_handle) = existing_handle {
            progress("copying", "Already on Kindle", 0.90);
            let remote_size = session.get_file_size(remote_handle)?;
            if remote_size != expected_size {
                bail!(
                    "A different file already uses this name on the Kindle. Nothing was overwritten."
                );
            }
            false
        } else {
            true
        };

        if need_upload {
            if is_cancelled(options.cancel) {
                bail!("Transfer cancelled.");
            }
            progress("copying", "Copying to Kindle…", 0.08);
            let upload_started = Instant::now();
            let mut upload_cb = |done: u64, total: u64| {
                let frac = (done as f32 / total.max(1) as f32).clamp(0.0, 1.0);
                let msg =
                    format_transfer_progress("Copying to Kindle", done, total, upload_started);
                progress("copying", &msg, 0.08 + 0.84 * frac);
            };
            let remote_handle = session.put_file_cancellable(
                folder,
                &filename,
                output,
                expected_size,
                options.cancel,
                &mut upload_cb,
            )?;

            let remote_size = session.get_file_size(remote_handle)?;
            if remote_size != expected_size {
                bail!(
                    "The Kindle file size did not match ({remote_size} vs {expected_size} bytes). The book has not been marked complete."
                );
            }
            // Remap existing `.sdr/*.yjf` KRDS reading progress tokens onto the newly uploaded
            // KFX's `$265`/`$550` EIDs/PIDs so reading progress survives comic/EPUB reprocessing!
            if let Some(pending) = pending_yjf_remap.take() {
                progress("copying", "Preserving Kindle reading progress…", 0.93);
                apply_yjf_remap_after_replace(session.as_mut(), pending, output);
            }
            // If we reprocessed e.g. `.azw3` / `.epub` -> `.kfx`, remove the old source file now
            // that the new `.kfx` is verified on the Kindle (leaving its `.sdr` intact!).
            if let Some(old_diff_handle) = replace_old_handle {
                let _ = session.delete_object(old_diff_handle);
            }
        }

        // Best-effort upload of generated Kindle sidecars (lockscreen cover thumbnail + .sdr X-Ray / Word Wise)
        let resolved_sidecars = options
            .sidecars_dir
            .map(Path::to_path_buf)
            .or_else(|| output.parent().map(|p| p.join("sidecars")));
        if !is_cancelled(options.cancel)
            && let Some(sidecars_dir) = resolved_sidecars
            && sidecars_dir.is_dir()
            && let Ok(entries) = fs::read_dir(&sidecars_dir)
        {
            let mut thumb_files = Vec::new();
            let mut sdr_files = Vec::new();
            for entry in entries.flatten() {
                let p = entry.path();
                if !p.is_file() {
                    continue;
                }
                let fname = entry.file_name().to_string_lossy().into_owned();
                if fname.starts_with("thumbnail_") && fname.ends_with(".jpg") {
                    thumb_files.push((fname, p));
                } else if fname.starts_with("XRAY.") || fname.starts_with("LanguageLayer.") {
                    sdr_files.push((fname, p));
                }
            }

            if !thumb_files.is_empty()
                && let Ok(Some(thumbs_folder)) = session.ensure_system_thumbnails_folder()
            {
                progress("copying", "Copying Kindle cover thumbnail…", 0.94);
                for (fname, path) in thumb_files {
                    if is_cancelled(options.cancel) {
                        break;
                    }
                    if replace_in_place {
                        if let Ok(bytes) = fs::read(&path) {
                            let _ = session.replace_bytes(thumbs_folder, &fname, &bytes);
                        }
                    } else if !session
                        .has_thumbnail(thumbs_folder, &fname)
                        .unwrap_or(false)
                        && let Ok(meta) = fs::metadata(&path)
                    {
                        let mut noop = |_, _| {};
                        let _ = session.put_file_cancellable(
                            thumbs_folder,
                            &fname,
                            &path,
                            meta.len(),
                            options.cancel,
                            &mut noop,
                        );
                    }
                }
            }

            if !sdr_files.is_empty() && !is_cancelled(options.cancel) {
                let has_wordwise = sdr_files
                    .iter()
                    .any(|(fname, _)| fname.starts_with("LanguageLayer."));
                let target_stem = Path::new(&filename)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&filename);
                let sdr_name = format!("{target_stem}.sdr");
                if let Ok(Some(sdr_folder)) = session.ensure_subfolder(folder, &sdr_name) {
                    progress("copying", "Copying X-Ray & Word Wise sidecars…", 0.97);
                    // Clean up stale old-ASIN `XRAY.*` / `LanguageLayer.*` sidecars inside `.sdr/`
                    // (e.g. after updating a book's ASIN) while never touching `.yjf`/`.yjr`/`.mbp*`/bookmarks.
                    let has_new_xray = sdr_files.iter().any(|(f, _)| f.starts_with("XRAY."));
                    let has_new_ww = sdr_files
                        .iter()
                        .any(|(f, _)| f.starts_with("LanguageLayer."));
                    if (has_new_xray || has_new_ww)
                        && let Ok(existing_sdr) = session.list_folder_entries(sdr_folder)
                    {
                        for (old_h, old_name, _, is_dir) in existing_sdr {
                            if is_dir {
                                continue;
                            }
                            let is_stale_xray = has_new_xray && old_name.starts_with("XRAY.");
                            let is_stale_ww = has_new_ww && old_name.starts_with("LanguageLayer.");
                            if (is_stale_xray || is_stale_ww)
                                && !sdr_files
                                    .iter()
                                    .any(|(f, _)| f.eq_ignore_ascii_case(&old_name))
                            {
                                let _ = session.delete_object(old_h);
                            }
                        }
                    }
                    for (fname, path) in sdr_files {
                        if is_cancelled(options.cancel) {
                            break;
                        }
                        if let Ok(meta) = fs::metadata(&path) {
                            let existing = session.find_file(sdr_folder, &fname).ok().flatten();
                            let unchanged = !replace_in_place
                                && existing.is_some_and(|h| {
                                    session.get_file_size(h).ok() == Some(meta.len())
                                });
                            if unchanged {
                                continue;
                            }
                            if existing.is_some() {
                                if let Ok(bytes) = fs::read(&path) {
                                    let _ = session.replace_bytes(sdr_folder, &fname, &bytes);
                                }
                            } else {
                                let mut noop = |_, _| {};
                                let _ = session.put_file_cancellable(
                                    sdr_folder,
                                    &fname,
                                    &path,
                                    meta.len(),
                                    options.cancel,
                                    &mut noop,
                                );
                            }
                        }
                    }
                }
                // Ensure offline Word Wise companion dictionaries exist in `system/kll/`
                // (`kll.en.en.klld` for registered Kindles and `cn-kll.en.en.klld` for
                // unregistered Kindles). Never overwrites existing Amazon-installed files.
                if has_wordwise
                    && !is_cancelled(options.cancel)
                    && let Ok(Some(kll_folder)) = session.ensure_system_kll_folder()
                {
                    for (dict_id, fname) in [
                        ("kll.en.en", "kll.en.en.klld"),
                        ("cn-kll.en.en", "cn-kll.en.en.klld"),
                    ] {
                        if is_cancelled(options.cancel) {
                            break;
                        }
                        if session
                            .find_file(kll_folder, fname)
                            .ok()
                            .flatten()
                            .is_none()
                            && let Ok(klld_bytes) = build_wordwise_dictionary_klld(dict_id)
                        {
                            let _ = session.put_bytes(kll_folder, fname, &klld_bytes);
                        }
                    }
                }
            }
        }

        progress("copying", "Copied to Kindle", 1.0);
        let _ = &mut path_segments;
        Ok(TransferReceipt {
            path: path_segments,
            sha256: content_hash.to_owned(),
            bytes: expected_size,
        })
    }
}
