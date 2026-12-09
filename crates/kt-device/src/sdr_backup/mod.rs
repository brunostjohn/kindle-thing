//! Kindle `.sdr` reading-state backup and restore.

#[cfg(test)]
mod tests;

use crate::device::{DeviceSession, KindleDevice, is_safe_single_component};
use anyhow::{Context, Result, bail};
use kt_core::fs_util::replace_file;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

pub(super) const MAX_SDR_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_OUTER_DEPTH: usize = 4;
const MAX_INNER_DEPTH: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdrBackupSummary {
    pub id: String,
    pub created_at: String,
    pub device_name: String,
    pub book_count: usize,
    pub file_count: usize,
    pub total_bytes: u64,
    pub path: PathBuf,
}

struct RemoteSdrFile {
    rel_segments: Vec<String>,
    handle: u64,
}

#[derive(Default)]
struct SdrScanState {
    sdr_dirs: Vec<Vec<String>>,
    files: Vec<RemoteSdrFile>,
}

struct LocalSdrFile {
    dir_segments: Vec<String>,
    sdr_key: String,
    filename: String,
    local_path: PathBuf,
}

fn is_safe_segment(name: &str) -> bool {
    !name.starts_with('.') && is_safe_single_component(name)
}

fn is_sdr_dir_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() > 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".sdr")
}

fn collect_sdr_contents_recursive(
    session: &mut dyn DeviceSession,
    folder: u64,
    cur_segments: &[String],
    depth: usize,
    out_files: &mut Vec<RemoteSdrFile>,
) -> Result<()> {
    let entries = session.list_folder_entries(folder)?;
    for (handle, name, size, is_dir) in entries {
        if !is_safe_segment(&name) {
            continue;
        }
        if is_dir {
            if depth < MAX_INNER_DEPTH {
                let mut next = cur_segments.to_vec();
                next.push(name);
                collect_sdr_contents_recursive(session, handle, &next, depth + 1, out_files)?;
            }
        } else {
            if size > MAX_SDR_FILE_BYTES {
                continue;
            }
            let mut file_segments = cur_segments.to_vec();
            file_segments.push(name);
            out_files.push(RemoteSdrFile {
                rel_segments: file_segments,
                handle,
            });
        }
    }
    Ok(())
}

fn discover_sdr_folders_recursive(
    session: &mut dyn DeviceSession,
    folder: u64,
    prefix: &[String],
    depth: usize,
    state: &mut SdrScanState,
) -> Result<()> {
    let entries = session.list_folder_entries(folder)?;
    for (handle, name, _, is_dir) in entries {
        if !is_dir || !is_safe_segment(&name) {
            continue;
        }
        let mut next = prefix.to_vec();
        next.push(name.clone());
        if is_sdr_dir_name(&name) {
            state.sdr_dirs.push(next.clone());
            collect_sdr_contents_recursive(session, handle, &next, 0, &mut state.files)?;
        } else if depth < MAX_OUTER_DEPTH {
            discover_sdr_folders_recursive(session, handle, &next, depth + 1, state)?;
        }
    }
    Ok(())
}

fn collect_local_sdr_files_recursive(
    dir: &Path,
    rel_segments: &[String],
    active_sdr_key: Option<&str>,
    depth: usize,
    out: &mut Vec<LocalSdrFile>,
) -> Result<()> {
    if depth > MAX_OUTER_DEPTH + MAX_INNER_DEPTH + 1 {
        return Ok(());
    }
    for entry in fs::read_dir(dir)
        .with_context(|| format!("Couldn't read backup folder {}", dir.display()))?
    {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !is_safe_segment(&name) {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            let mut next_segments = rel_segments.to_vec();
            next_segments.push(name.clone());
            let next_key_owned;
            let next_key = if let Some(existing) = active_sdr_key {
                Some(existing)
            } else if is_sdr_dir_name(&name) {
                next_key_owned = next_segments.join("/");
                Some(next_key_owned.as_str())
            } else {
                None
            };
            collect_local_sdr_files_recursive(&path, &next_segments, next_key, depth + 1, out)?;
        } else if file_type.is_file()
            && let Some(sdr_key) = active_sdr_key
        {
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if size > MAX_SDR_FILE_BYTES {
                continue;
            }
            out.push(LocalSdrFile {
                dir_segments: rel_segments.to_vec(),
                sdr_key: sdr_key.to_owned(),
                filename: name,
                local_path: path,
            });
        }
    }
    Ok(())
}

/// Back up every `*.sdr` reading-state folder inside `documents/Kindle Thing/` on the connected
/// Kindle into `{backups_root}/{backup_id}/files/...` alongside a `manifest.json`.
pub fn backup_device_sdrs<F>(
    device: &mut KindleDevice,
    backups_root: &Path,
    mut progress: F,
) -> Result<SdrBackupSummary>
where
    F: FnMut(&str, f32),
{
    progress("Connecting to Kindle…", 0.02);
    device.connect()?;
    let device_name = device.device_name().to_owned();
    let res = (|| -> Result<SdrBackupSummary> {
        let session = device.session_mut()?;

        progress("Scanning Kindle reading state (.sdr)…", 0.06);
        let root_folder = session.ensure_kindle_thing_folder()?;
        let mut scan = SdrScanState::default();
        discover_sdr_folders_recursive(session, root_folder, &[], 0, &mut scan)?;
        scan.files
            .sort_by(|a, b| a.rel_segments.cmp(&b.rel_segments));

        let now = chrono::Utc::now();
        let created_at = now.to_rfc3339();
        let suffix = &uuid::Uuid::new_v4().simple().to_string()[..6];
        let id = format!("sdr-{}-{suffix}", now.format("%Y%m%d-%H%M%S"));
        let backup_dir = backups_root.join(&id);
        let files_dir = backup_dir.join("files");
        fs::create_dir_all(&files_dir)
            .with_context(|| format!("Couldn't create backup folder {}", files_dir.display()))?;

        for sdr_segments in &scan.sdr_dirs {
            let mut dir_path = files_dir.clone();
            for seg in sdr_segments {
                dir_path.push(seg);
            }
            fs::create_dir_all(&dir_path)
                .with_context(|| format!("Couldn't create {}", dir_path.display()))?;
        }

        let total_files = scan.files.len();
        let mut file_count = 0usize;
        let mut total_bytes = 0u64;

        for (idx, task) in scan.files.iter().enumerate() {
            let frac = 0.10 + 0.85 * ((idx as f32) / (total_files.max(1) as f32));
            let label = format!("Backing up reading state ({} of {})…", idx + 1, total_files);
            progress(&label, frac);

            let bytes = session.download_object(task.handle)?;
            if bytes.len() as u64 > MAX_SDR_FILE_BYTES {
                continue;
            }
            let mut dest = files_dir.clone();
            for seg in &task.rel_segments {
                dest.push(seg);
            }
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&dest, &bytes)
                .with_context(|| format!("Couldn't write backup file {}", dest.display()))?;
            file_count += 1;
            total_bytes = total_bytes.saturating_add(bytes.len() as u64);
        }

        let summary = SdrBackupSummary {
            id,
            created_at,
            device_name,
            book_count: scan.sdr_dirs.len(),
            file_count,
            total_bytes,
            path: backup_dir.clone(),
        };

        let tmp_manifest = backup_dir.join("manifest.tmp");
        let manifest_path = backup_dir.join("manifest.json");
        fs::write(&tmp_manifest, serde_json::to_vec_pretty(&summary)?)
            .with_context(|| format!("Couldn't write {}", tmp_manifest.display()))?;
        replace_file(&tmp_manifest, &manifest_path)
            .with_context(|| format!("Couldn't save {}", manifest_path.display()))?;

        progress("Reading state backup saved", 1.0);
        Ok(summary)
    })();
    if res.is_err() {
        let _ = device.disconnect();
    }
    res
}

/// Restore backed-up `*.sdr` reading-state files from `{backup_dir}/files/` onto the connected
/// Kindle beneath `documents/Kindle Thing/`.
///
/// Returns `(restored_sdr_folders, restored_files)`.
pub fn restore_device_sdrs<F>(
    device: &mut KindleDevice,
    backup_dir: &Path,
    mut progress: F,
) -> Result<(usize, usize)>
where
    F: FnMut(&str, f32),
{
    let files_dir = backup_dir.join("files");
    if !files_dir.is_dir() {
        bail!(
            "Backup folder {} does not contain a files/ directory.",
            backup_dir.display()
        );
    }

    progress("Reading backup files…", 0.02);
    let mut local_files = Vec::new();
    collect_local_sdr_files_recursive(&files_dir, &[], None, 0, &mut local_files)?;
    local_files.sort_by(|a, b| {
        a.dir_segments
            .cmp(&b.dir_segments)
            .then_with(|| a.filename.cmp(&b.filename))
    });

    progress("Connecting to Kindle…", 0.05);
    device.connect()?;
    let res = (|| -> Result<(usize, usize)> {
        let session = device.session_mut()?;
        let root_folder = session.ensure_kindle_thing_folder()?;

        let mut folder_cache: HashMap<Vec<String>, u64> = HashMap::new();
        folder_cache.insert(Vec::new(), root_folder);

        let total = local_files.len();
        let mut restored_sdrs: HashSet<String> = HashSet::new();
        let mut restored_files = 0usize;

        for (idx, item) in local_files.iter().enumerate() {
            let mut cur_handle = root_folder;
            let mut prefix = Vec::with_capacity(item.dir_segments.len());
            for seg in &item.dir_segments {
                prefix.push(seg.clone());
                if let Some(&cached) = folder_cache.get(&prefix) {
                    cur_handle = cached;
                } else {
                    let next = session.ensure_subfolder(cur_handle, seg)?.ok_or_else(|| {
                        anyhow::anyhow!(
                            "This Kindle session does not support creating .sdr folders."
                        )
                    })?;
                    folder_cache.insert(prefix.clone(), next);
                    cur_handle = next;
                }
            }

            let bytes = fs::read(&item.local_path).with_context(|| {
                format!("Couldn't read backed-up file {}", item.local_path.display())
            })?;
            session.replace_bytes(cur_handle, &item.filename, &bytes)?;

            restored_sdrs.insert(item.sdr_key.clone());
            restored_files += 1;

            let frac = 0.08 + 0.90 * ((idx + 1) as f32 / total.max(1) as f32);
            let label = format!("Restoring reading state ({} of {})…", idx + 1, total);
            progress(&label, frac);
        }

        progress("Reading state restored", 1.0);
        Ok((restored_sdrs.len(), restored_files))
    })();
    if res.is_err() {
        let _ = device.disconnect();
    }
    res
}

/// List saved `.sdr` reading-state backups under `backups_root`, sorted newest-first.
pub fn list_sdr_backups(backups_root: &Path) -> Vec<SdrBackupSummary> {
    let Ok(entries) = fs::read_dir(backups_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let manifest_path = dir.join("manifest.json");
        let Ok(raw) = fs::read(&manifest_path) else {
            continue;
        };
        let Ok(mut summary) = serde_json::from_slice::<SdrBackupSummary>(&raw) else {
            continue;
        };
        summary.path = dir;
        out.push(summary);
    }
    out.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    out
}
