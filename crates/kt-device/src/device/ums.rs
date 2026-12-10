//! Mounted USB Mass Storage Kindle session core struct, handle table, path sandbox,
//! thumbnail index, and atomic/deferred file write helpers.

use super::{
    MAX_REMOTE_COVER_BYTES, UMS_COPY_BUFFER_BYTES,
    cover_extract::normalize_cover_jpeg,
    session::{is_cancelled, is_safe_single_component},
    usb::{
        friendly_volume_name, invalidate_volume_storage_cache, is_kindle_mass_storage_device,
        is_kindle_volume_dir, kindle_device_name, kindle_device_serial,
        scan_mounted_kindle_volumes,
    },
};
use anyhow::{Context, Result, bail};
use kt_core::{fs_util::replace_file, settings::KindleModel};
use nusb::MaybeFuture as _;
use rustc_hash::{FxHashMap, FxHashSet};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

/// Mounted USB Mass Storage Kindle session (e.g. Paperwhite 10th/11th gen, Oasis, Basic).
pub struct UsbMassStorageSession {
    pub(super) root: PathBuf,
    canon_root: PathBuf,
    handles: Vec<PathBuf>,
    handle_index: HashMap<PathBuf, u64>,
    pub(super) serial: Option<String>,
    pub(super) detected_model: Option<KindleModel>,
    pub(super) thumbnail_index: Option<FxHashMap<String, PathBuf>>,
    pub(super) defer_sync: bool,
    pub(super) dirty_dirs: FxHashSet<PathBuf>,
    pub(super) last_unsynced_file: Option<PathBuf>,
}

impl UsbMassStorageSession {
    pub fn open(root: PathBuf) -> Result<Self> {
        Self::open_with_usb_hint(root, None)
    }

    fn open_with_usb_hint(
        root: PathBuf,
        usb_hint: Option<(String, u16, Option<String>)>,
    ) -> Result<Self> {
        if !is_kindle_volume_dir(&root) {
            bail!("This volume has no Kindle documents/system folder.");
        }
        let canon_root = root
            .canonicalize()
            .with_context(|| format!("Couldn't open Kindle volume {}", root.display()))?;
        let version_txt = Self::resolve_child_case_insensitive(&root, "system")
            .and_then(|sys| Self::resolve_child_case_insensitive(&sys, "version.txt"))
            .and_then(|vp| fs::read_to_string(vp).ok());
        let vol_name = friendly_volume_name(&root);
        let usb_info = usb_hint.or_else(|| {
            nusb::list_devices().wait().ok().and_then(|mut list| {
                list.find(is_kindle_mass_storage_device).map(|dev| {
                    (
                        kindle_device_name(&dev),
                        dev.product_id(),
                        kindle_device_serial(&dev),
                    )
                })
            })
        });
        let serial = usb_info.as_ref().and_then(|(_, _, s)| s.clone());
        let detected_model = KindleModel::detect_from_device_info(
            &vol_name,
            version_txt.as_deref(),
            None,
            serial.as_deref(),
        )
        .or_else(|| {
            let (usb_name, usb_pid) = match usb_info.as_ref() {
                Some((name, pid, _)) => (Some(name.as_str()), Some(*pid)),
                None => (None, None),
            };
            let product = usb_name.unwrap_or(&vol_name);
            KindleModel::detect_from_device_info(
                product,
                version_txt.as_deref(),
                usb_pid,
                serial.as_deref(),
            )
        });
        Ok(Self {
            root,
            canon_root,
            handles: Vec::new(),
            handle_index: HashMap::new(),
            serial,
            detected_model,
            thumbnail_index: None,
            defer_sync: false,
            dirty_dirs: FxHashSet::default(),
            last_unsynced_file: None,
        })
    }

    pub(super) fn connect_with_snapshot(
        mut volumes: Vec<(PathBuf, String)>,
        ums_usb_hint: Option<(String, u16, Option<String>)>,
    ) -> Result<(Self, String)> {
        if volumes.is_empty() && ums_usb_hint.is_some() {
            // Give the OS a brief window to finish mounting a newly plugged-in Kindle drive.
            for _ in 0..16 {
                std::thread::sleep(Duration::from_millis(250));
                volumes = scan_mounted_kindle_volumes();
                if !volumes.is_empty() {
                    break;
                }
            }
            if volumes.is_empty() {
                bail!(
                    "Your Kindle is connected over USB, waiting for the Kindle drive to mount. Try again in a moment."
                );
            }
        }
        if volumes.is_empty() {
            bail!("Connect your Kindle with a USB data cable, then try again.");
        }
        if volumes.len() > 1 {
            bail!("Connect only the Kindle you want to copy to.");
        }
        let (root, name) = volumes.into_iter().next().unwrap();
        let session = Self::open_with_usb_hint(root, ums_usb_hint)?;
        Ok((session, name))
    }

    pub(super) fn handle_for(&mut self, path: PathBuf) -> u64 {
        if let Some(&handle) = self.handle_index.get(&path) {
            return handle;
        }
        let handle = (self.handles.len() + 1) as u64;
        self.handle_index.insert(path.clone(), handle);
        self.handles.push(path);
        handle
    }

    pub(super) fn path_for(&self, handle: u64) -> Result<&PathBuf> {
        let idx = usize::try_from(handle.saturating_sub(1))
            .ok()
            .filter(|_| handle > 0)
            .ok_or_else(|| anyhow::anyhow!("Invalid Kindle file handle."))?;
        self.handles
            .get(idx)
            .ok_or_else(|| anyhow::anyhow!("Unknown Kindle file handle."))
    }

    pub(super) fn verify_inside_root(&self, path: &Path) -> Result<()> {
        let resolved = if let Ok(canon) = path.canonicalize() {
            canon
        } else {
            // Canonicalize the nearest existing ancestor and append the remaining normal segments.
            let mut cur = path;
            let mut tail = Vec::new();
            loop {
                if let Ok(canon) = cur.canonicalize() {
                    let mut out = canon;
                    for comp in tail.into_iter().rev() {
                        match comp {
                            std::path::Component::Normal(s) => out.push(s),
                            std::path::Component::CurDir => {}
                            _ => bail!("Refusing to modify path outside the Kindle volume."),
                        }
                    }
                    break out;
                }
                let Some(name) = cur.file_name() else {
                    bail!("Refusing to modify path outside the Kindle volume.");
                };
                tail.push(std::path::Component::Normal(name));
                cur = match cur.parent() {
                    Some(p) if !p.as_os_str().is_empty() => p,
                    _ => bail!("Refusing to modify path outside the Kindle volume."),
                };
            }
        };
        if !resolved.starts_with(&self.canon_root) || resolved == self.canon_root {
            bail!("Refusing to modify path outside the Kindle volume.");
        }
        Ok(())
    }

    pub(super) fn resolve_child_case_insensitive(dir: &Path, target: &str) -> Option<PathBuf> {
        let exact = dir.join(target);
        if exact.exists() {
            return Some(exact);
        }
        let entries = fs::read_dir(dir).ok()?;
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(target))
            {
                return Some(entry.path());
            }
        }
        None
    }

    pub(super) fn build_thumbnail_index(&self) -> FxHashMap<String, PathBuf> {
        let mut index: FxHashMap<String, PathBuf> = FxHashMap::default();
        let Some(sys) = Self::resolve_child_case_insensitive(&self.root, "system") else {
            return index;
        };
        let Some(thumbs) = Self::resolve_child_case_insensitive(&sys, "thumbnails") else {
            return index;
        };
        let Ok(entries) = fs::read_dir(&thumbs) else {
            return index;
        };
        for entry in entries.flatten() {
            let name_lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let Some(rest) = name_lower.strip_prefix("thumbnail_") else {
                continue;
            };
            if !(name_lower.ends_with(".jpg") || name_lower.ends_with(".jpeg")) {
                continue;
            }
            let Some((asin_lower, _)) = rest.split_once('_') else {
                continue;
            };
            if asin_lower.is_empty() || !asin_lower.bytes().all(|b| b.is_ascii_alphanumeric()) {
                continue;
            }
            let path = entry.path();
            let is_portrait = name_lower.contains("portrait");
            match index.entry(asin_lower.to_owned()) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(path);
                }
                std::collections::hash_map::Entry::Occupied(mut slot) => {
                    if is_portrait {
                        let prev_portrait = slot.get().file_name().is_some_and(|n| {
                            n.to_string_lossy()
                                .to_ascii_lowercase()
                                .contains("portrait")
                        });
                        if !prev_portrait {
                            slot.insert(path);
                        }
                    }
                }
            }
        }
        index
    }

    fn read_thumbnail_file(path: &Path) -> Option<Vec<u8>> {
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_REMOTE_COVER_BYTES as u64 {
            return None;
        }
        let bytes = fs::read(path).ok()?;
        normalize_cover_jpeg(bytes)
    }

    pub(super) fn find_thumbnail_for_asin(&self, asin: &str) -> Option<Vec<u8>> {
        let clean = asin.trim();
        if clean.is_empty() || !clean.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        let asin_lower = clean.to_ascii_lowercase();
        if let Some(index) = self.thumbnail_index.as_ref() {
            let path = index.get(&asin_lower)?;
            return Self::read_thumbnail_file(path);
        }
        let sys = Self::resolve_child_case_insensitive(&self.root, "system")?;
        let thumbs = Self::resolve_child_case_insensitive(&sys, "thumbnails")?;
        let prefix = format!("thumbnail_{asin_lower}_");
        for entry in fs::read_dir(thumbs).ok()?.flatten() {
            let name_lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name_lower.starts_with(&prefix)
                && (name_lower.ends_with(".jpg") || name_lower.ends_with(".jpeg"))
                && let Some(jpeg) = Self::read_thumbnail_file(&entry.path())
            {
                return Some(jpeg);
            }
        }
        None
    }

    pub(super) fn replace_bytes_inner(
        &mut self,
        folder: u64,
        filename: &str,
        bytes: &[u8],
        sync_now: bool,
    ) -> Result<u64> {
        if !is_safe_single_component(filename) {
            bail!("Invalid Kindle filename '{filename}'.");
        }
        let dir = self.path_for(folder)?.clone();
        self.verify_inside_root(&dir)?;
        let dest = dir.join(filename);
        let tmp = dir.join(format!(
            ".kt-restore-{}.tmp",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ));
        let mut writer = File::create(&tmp)
            .with_context(|| format!("Couldn't stage {} on Kindle.", tmp.display()))?;
        let write_res = writer
            .write_all(bytes)
            .context("Couldn't write staged file to Kindle.")
            .and_then(|()| {
                if sync_now {
                    writer
                        .sync_all()
                        .context("Couldn't flush staged file to Kindle volume.")
                } else {
                    Ok(())
                }
            });
        drop(writer);
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
        if let Err(err) = replace_file(&tmp, &dest) {
            let _ = fs::remove_file(&tmp);
            return Err(err)
                .with_context(|| format!("Couldn't replace {} on Kindle.", dest.display()));
        }
        invalidate_volume_storage_cache(&self.root);
        if !sync_now {
            self.dirty_dirs.insert(dir);
            self.last_unsynced_file = Some(dest.clone());
        }
        Ok(self.handle_for(dest))
    }

    pub(super) fn put_file_cancellable_impl(
        &mut self,
        folder: u64,
        filename: &str,
        source: &Path,
        size: u64,
        cancel: Option<&AtomicBool>,
        on_progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<u64> {
        if is_cancelled(cancel) {
            bail!("Transfer cancelled.");
        }
        if !is_safe_single_component(filename) {
            bail!("Invalid Kindle filename '{filename}'.");
        }
        let dir = self.path_for(folder)?.clone();
        self.verify_inside_root(&dir)?;
        let dest = dir.join(filename);
        let mut reader = File::open(source)
            .with_context(|| format!("Couldn't read {} for copy.", source.display()))?;

        struct PartialFileGuard {
            path: PathBuf,
            armed: bool,
        }
        impl Drop for PartialFileGuard {
            fn drop(&mut self) {
                if self.armed {
                    let _ = fs::remove_file(&self.path);
                }
            }
        }

        let mut writer = File::create(&dest)
            .with_context(|| format!("Couldn't create {} on Kindle.", dest.display()))?;
        let mut guard = PartialFileGuard {
            path: dest.clone(),
            armed: true,
        };
        let buf_len = usize::try_from(size)
            .unwrap_or(UMS_COPY_BUFFER_BYTES)
            .clamp(1, UMS_COPY_BUFFER_BYTES);
        let mut buf = vec![0u8; buf_len];
        let mut done = 0u64;
        let total = size.max(1);
        let mut last_report: Option<Instant> = None;
        loop {
            if is_cancelled(cancel) {
                drop(writer);
                bail!("Transfer cancelled.");
            }
            let n = match reader.read(&mut buf) {
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            if n == 0 {
                break;
            }
            writer
                .write_all(&buf[..n])
                .context("Couldn't finish writing book to Kindle.")?;
            done = done.saturating_add(n as u64);
            if done >= total || last_report.is_none_or(|t| t.elapsed() >= Duration::from_millis(80))
            {
                on_progress(done.min(total), total);
                last_report = Some(Instant::now());
            }
        }
        if is_cancelled(cancel) {
            drop(writer);
            bail!("Transfer cancelled.");
        }
        writer
            .sync_all()
            .context("Couldn't flush book to Kindle volume.")?;
        drop(writer);
        guard.armed = false;
        invalidate_volume_storage_cache(&self.root);
        on_progress(size, size);
        Ok(self.handle_for(dest))
    }
}
