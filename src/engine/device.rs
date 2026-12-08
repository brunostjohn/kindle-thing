use crate::settings::{DeviceFolderLayout, KindleModel};
use anyhow::{Context, Result, bail};
use bytes::Bytes;
use futures::stream;
use mtp_rs::mtp::{MtpDevice, NewObjectInfo, ObjectHandle, Storage};
use nusb::MaybeFuture as _;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    ops::ControlFlow,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const AMAZON_VENDOR_ID: u16 = 0x1949;
const USB_CLASS_MASS_STORAGE: u8 = 0x08;
const REMOTE_SUBFOLDER: &str = "Kindle Thing";
const MAX_BOOK_TRAVERSAL_DEPTH: usize = 4;
const MAX_REMOTE_COVER_BYTES: usize = 4 * 1024 * 1024;
const MAX_REMOTE_COVER_WIDTH: u32 = 280;
const MAX_REMOTE_COVER_HEIGHT: u32 = 400;
const MAX_REMOTE_COVER_PIXELS: u64 = 64_000_000;
const MTP_UPLOAD_CHUNK_BYTES: usize = 512 * 1024;
const MTP_UPLOAD_POOL_BUFFERS: usize = 3;
const UMS_COPY_BUFFER_BYTES: usize = 1024 * 1024;
#[cfg(unix)]
const VOLUME_STORAGE_CACHE_TTL: Duration = Duration::from_secs(2);

/// Returns `true` if `dev` is any Amazon Kindle attached over USB (MTP or USB Mass Storage).
pub fn is_kindle_usb_device(dev: &nusb::DeviceInfo) -> bool {
    dev.vendor_id() == AMAZON_VENDOR_ID
}

/// Returns `true` if `dev` is an Amazon MTP Kindle (vendor `0x1949`, non-mass-storage).
pub fn is_kindle_mtp_device(dev: &nusb::DeviceInfo) -> bool {
    if dev.vendor_id() != AMAZON_VENDOR_ID {
        return false;
    }
    if dev.class() == USB_CLASS_MASS_STORAGE {
        return false;
    }
    let mut has_intf = false;
    let mut all_mass_storage = true;
    for intf in dev.interfaces() {
        has_intf = true;
        if intf.class() != USB_CLASS_MASS_STORAGE {
            all_mass_storage = false;
            break;
        }
    }
    !(has_intf && all_mass_storage)
}

/// Returns `true` if `dev` is an Amazon USB Mass Storage Kindle (e.g. older Paperwhite / Oasis / Basic).
pub fn is_kindle_mass_storage_device(dev: &nusb::DeviceInfo) -> bool {
    is_kindle_usb_device(dev) && !is_kindle_mtp_device(dev)
}

pub fn kindle_device_name(dev: &nusb::DeviceInfo) -> String {
    dev.product_string()
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && !s.eq_ignore_ascii_case("internal storage")
                && !s.eq_ignore_ascii_case("usb mass storage")
                && !s.eq_ignore_ascii_case("mass storage")
        })
        .map(str::to_owned)
        .unwrap_or_else(|| "Kindle".into())
}

pub fn kindle_device_serial(dev: &nusb::DeviceInfo) -> Option<String> {
    dev.serial_number()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Passive, read-only USB scan of currently attached Kindles (both MTP and USB Mass Storage).
pub fn scan_connected_kindles() -> Vec<(nusb::DeviceId, String, Option<String>)> {
    let Ok(list) = nusb::list_devices().wait() else {
        return Vec::new();
    };
    list.filter(is_kindle_usb_device)
        .map(|dev| {
            (
                dev.id(),
                kindle_device_name(&dev),
                kindle_device_serial(&dev),
            )
        })
        .collect()
}

/// Returns `true` if `dir` looks like the root of a mounted USB Mass Storage Kindle volume.
pub fn is_kindle_volume_dir(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let docs = dir.join("documents");
    let sys = dir.join("system");
    if !docs.is_dir() || !sys.is_dir() {
        return false;
    }
    let version_path = sys.join("version.txt");
    if let Ok(raw) = fs::read_to_string(&version_path)
        && raw.to_ascii_lowercase().contains("kindle")
    {
        return true;
    }
    sys.join("thumbnails").is_dir()
        || sys.join("Search Indexes").is_dir()
        || sys.join("vocabulary").is_dir()
        || dir.join(".active_content_sandbox").is_dir()
}

fn friendly_volume_name(root: &Path) -> String {
    root.file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "Kindle".into())
}

/// Scan mounted OS volumes for USB Mass Storage Kindles (e.g. `/Volumes/Kindle` on macOS).
pub fn scan_mounted_kindle_volumes() -> Vec<(PathBuf, String)> {
    let mut found: Vec<(PathBuf, String)> = Vec::new();
    let mut seen_canon: Vec<PathBuf> = Vec::new();
    let mut check_candidate = |path: PathBuf| {
        // Never traverse symlinks like `/Volumes/Macintosh HD -> /`.
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return;
        };
        if !meta.file_type().is_dir() {
            return;
        }
        if !is_kindle_volume_dir(&path) {
            return;
        }
        let canon = path.canonicalize().unwrap_or_else(|_| path.clone());
        if seen_canon.contains(&canon) {
            return;
        }
        seen_canon.push(canon);
        let name = friendly_volume_name(&path);
        found.push((path, name));
    };

    #[cfg(target_os = "macos")]
    {
        if let Ok(entries) = fs::read_dir("/Volumes") {
            for entry in entries.flatten() {
                check_candidate(entry.path());
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        let mut search_roots = vec![PathBuf::from("/media"), PathBuf::from("/mnt")];
        if let Ok(user) = std::env::var("USER") {
            search_roots.push(PathBuf::from("/media").join(&user));
            search_roots.push(PathBuf::from("/run/media").join(&user));
        }
        for root in search_roots {
            if let Ok(entries) = fs::read_dir(&root) {
                for entry in entries.flatten() {
                    check_candidate(entry.path());
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        for letter in b'D'..=b'Z' {
            let root = PathBuf::from(format!("{}:\\", letter as char));
            if is_kindle_volume_dir(&root) {
                let canon = root.canonicalize().unwrap_or_else(|_| root.clone());
                if !seen_canon.contains(&canon) {
                    seen_canon.push(canon);
                    found.push((root, "Kindle".into()));
                }
            }
        }
    }

    found
}

#[cfg(unix)]
struct CachedVolumeStorage {
    fetched_at: Instant,
    value: Option<KindleStorageSummary>,
}

#[cfg(unix)]
static VOLUME_STORAGE_CACHE: std::sync::OnceLock<
    std::sync::Mutex<FxHashMap<PathBuf, CachedVolumeStorage>>,
> = std::sync::OnceLock::new();

fn invalidate_volume_storage_cache(root: &Path) {
    #[cfg(unix)]
    {
        if let Some(cache) = VOLUME_STORAGE_CACHE.get() {
            let mut guard = cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.remove(root);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = root;
    }
}

pub fn volume_storage_info(root: &Path) -> Option<KindleStorageSummary> {
    #[cfg(unix)]
    {
        let cache =
            VOLUME_STORAGE_CACHE.get_or_init(|| std::sync::Mutex::new(FxHashMap::default()));
        let now = Instant::now();
        {
            let guard = cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = guard.get(root)
                && now.saturating_duration_since(entry.fetched_at) < VOLUME_STORAGE_CACHE_TTL
            {
                return entry.value;
            }
        }

        let value = (|| {
            let output = std::process::Command::new("df")
                .arg("-Pk")
                .arg(root)
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let text = String::from_utf8_lossy(&output.stdout);
            let line = text.lines().nth(1)?;
            let tokens: Vec<&str> = line.split_whitespace().collect();
            let pct_idx = tokens.iter().position(|t| t.ends_with('%'))?;
            if pct_idx < 3 {
                return None;
            }
            let total_kb: u64 = tokens[pct_idx - 3].parse().ok()?;
            let avail_kb: u64 = tokens[pct_idx - 1].parse().ok()?;
            if total_kb == 0 {
                return None;
            }
            Some(KindleStorageSummary {
                free_bytes: avail_kb.saturating_mul(1024),
                total_bytes: total_kb.saturating_mul(1024),
            })
        })();

        let fetched_at = Instant::now();
        let mut guard = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= 32 {
            guard.retain(|_, entry| {
                fetched_at.saturating_duration_since(entry.fetched_at) < VOLUME_STORAGE_CACHE_TTL
            });
            if guard.len() >= 32 {
                guard.clear();
            }
        }
        guard.insert(
            root.to_path_buf(),
            CachedVolumeStorage { fetched_at, value },
        );
        value
    }
    #[cfg(not(unix))]
    {
        let _ = root;
        None
    }
}

/// Single-enumeration USB snapshot of attached Amazon Kindles so `KindleDevice::connect`
/// avoids calling `nusb::list_devices()` 2–4 times back-to-back.
struct UsbKindleSnapshot {
    /// Non-mass-storage Amazon USB VID/PID pairs so `mtp-rs` matches vendor-class (0xFF)
    /// MTP Kindles on Windows WPD without needing raw WinUSB access.
    mtp_vid_pids: Vec<(u16, u16)>,
    /// USB serial of the first attached MTP Kindle, if exposed by USB descriptors.
    mtp_serial: Option<String>,
    /// First attached USB Mass Storage Kindle `(product_name, product_id, serial)` if any.
    ums_device: Option<(String, u16, Option<String>)>,
}

impl UsbKindleSnapshot {
    fn capture() -> Self {
        let mut mtp_vid_pids = Vec::new();
        let mut mtp_serial = None;
        let mut ums_device = None;
        if let Ok(list) = nusb::list_devices().wait() {
            for dev in list {
                if !is_kindle_usb_device(&dev) {
                    continue;
                }
                if is_kindle_mtp_device(&dev) {
                    let pair = (dev.vendor_id(), dev.product_id());
                    if !mtp_vid_pids.contains(&pair) {
                        mtp_vid_pids.push(pair);
                    }
                    if mtp_serial.is_none() {
                        mtp_serial = kindle_device_serial(&dev);
                    }
                } else if ums_device.is_none() {
                    ums_device = Some((
                        kindle_device_name(&dev),
                        dev.product_id(),
                        kindle_device_serial(&dev),
                    ));
                }
            }
        }
        Self {
            mtp_vid_pids,
            mtp_serial,
            ums_device,
        }
    }

    fn has_mtp(&self) -> bool {
        !self.mtp_vid_pids.is_empty()
    }

    fn has_ums(&self) -> bool {
        self.ums_device.is_some()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeviceInfoState {
    pub connected: bool,
    pub name: String,
    #[serde(default)]
    pub serial: Option<String>,
    #[serde(default)]
    pub free_bytes: Option<u64>,
    #[serde(default)]
    pub total_bytes: Option<u64>,
    #[serde(default)]
    pub detected_model: Option<KindleModel>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindleStorageSummary {
    pub free_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteBookEntry {
    pub handle: u64,
    pub filename: String,
    pub size: u64,
    #[serde(default)]
    pub relative_path: String,
    /// Full path relative to the Kindle `documents/` folder (e.g. `"Kindle Thing/Dune.kfx"` or `"Downloads/Manga.kfx"`).
    #[serde(default)]
    pub documents_path: String,
    /// True when stored under `documents/Kindle Thing/`; false for books elsewhere in `documents/`.
    #[serde(default)]
    pub in_kindle_thing: bool,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub series: String,
    #[serde(default)]
    pub series_index: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub publisher: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub pub_date: String,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub asin: Option<String>,
    #[serde(default)]
    pub cde_content_type: String,
    #[serde(default)]
    pub hash_prefix: Option<String>,
    #[serde(default)]
    pub is_comic: bool,
    #[serde(default)]
    pub direction: String,
    #[serde(default)]
    pub is_drm_protected: bool,
    #[serde(default)]
    pub reading_progress_pct: Option<u8>,
    #[serde(default)]
    pub is_finished: bool,
    #[serde(default)]
    pub has_opened: bool,
    #[serde(default)]
    pub last_read_epoch_ms: Option<u64>,
    #[serde(default)]
    pub has_sdr: bool,
    #[serde(skip)]
    #[allow(dead_code)]
    pub cover_jpeg: Option<Vec<u8>>,
}

#[derive(Clone, Debug, Default)]
pub struct RemoteBookMeta {
    pub title: Option<String>,
    pub author: Option<String>,
    pub series: Option<String>,
    pub series_index: Option<String>,
    pub tags: Vec<String>,
    pub publisher: Option<String>,
    pub description: Option<String>,
    pub pub_date: Option<String>,
    pub language: Option<String>,
    pub asin: Option<String>,
    pub cde_content_type: String,
    pub is_comic: bool,
    pub direction: String,
    pub is_drm_protected: bool,
    pub max_pid: Option<i64>,
    pub cover_jpeg: Option<Vec<u8>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DeviceMetadataUpdateOptions {
    pub targets: Vec<String>,
    pub patch: crate::engine::kfx::KfxMetadataPatch,
    pub auto_number_series: bool,
    pub start_index: u32,
    pub organize_folder_layout: Option<DeviceFolderLayout>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DeviceMetadataUpdateReport {
    pub updated: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PulledDeviceBook {
    pub local_path: PathBuf,
    pub origin_documents_path: String,
    pub meta: RemoteBookEntry,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CopyOptions<'a> {
    pub folder_layout: DeviceFolderLayout,
    pub author: &'a str,
    pub series: &'a str,
    pub cancel: Option<&'a AtomicBool>,
    /// When set (e.g. after reprocessing an on-device book), replace the original file at this
    /// `documents/`-relative path in-place so its sibling `.sdr` reading progress is preserved.
    pub replace_documents_path: Option<&'a str>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransferReceipt {
    pub path: Vec<String>,
    pub sha256: String,
    pub bytes: u64,
}

/// Parse the 16-hex SHA-256 prefix from a Kindle Thing filename like
/// `Dune-abcdef1234567890.kfx` (or a nested relative path).
pub fn parse_hash_prefix_from_filename(filename: &str) -> Option<String> {
    let leaf = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    let stem = match leaf.rsplit_once('.') {
        Some((s, ext)) if !s.is_empty() && !ext.is_empty() => s,
        _ => leaf,
    };
    let (prefix, suffix) = stem.rsplit_once('-')?;
    if !prefix.is_empty() && suffix.len() == 16 && suffix.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(suffix.to_ascii_lowercase())
    } else {
        None
    }
}

fn clean_title_from_filename(filename: &str) -> String {
    let leaf = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    let stem = match leaf.rsplit_once('.') {
        Some((s, ext)) if !s.is_empty() && !ext.is_empty() => s,
        _ => leaf,
    };
    let without_hash = if let Some((prefix, suffix)) = stem.rsplit_once('-')
        && !prefix.is_empty()
        && suffix.len() == 16
        && suffix.bytes().all(|b| b.is_ascii_hexdigit())
    {
        prefix
    } else {
        stem
    };
    let trimmed = without_hash.trim();
    if trimmed.is_empty() {
        stem.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn format_from_filename(filename: &str) -> String {
    let leaf = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    match leaf.rsplit_once('.') {
        Some((s, ext)) if !s.is_empty() && !ext.is_empty() => ext.to_ascii_uppercase(),
        _ => String::new(),
    }
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
}

pub trait DeviceSession: Send {
    fn detected_model(&self) -> Option<KindleModel> {
        None
    }
    fn device_serial(&self) -> Option<&str> {
        None
    }
    fn ensure_kindle_thing_folder(&mut self) -> Result<u64>;
    /// Return the handle for the Kindle `documents/` folder when full-device scanning is supported.
    fn documents_folder(&mut self) -> Result<Option<u64>> {
        Ok(None)
    }
    fn ensure_subfolder(&mut self, _parent: u64, _name: &str) -> Result<Option<u64>> {
        Ok(None)
    }
    fn ensure_system_thumbnails_folder(&mut self) -> Result<Option<u64>> {
        Ok(None)
    }
    fn ensure_system_kll_folder(&mut self) -> Result<Option<u64>> {
        Ok(None)
    }
    fn ensure_root_folder(&mut self, _name: &str) -> Result<Option<u64>> {
        Ok(None)
    }
    fn storage_info(&mut self) -> Result<Option<KindleStorageSummary>> {
        Ok(None)
    }
    /// Returns `(handle, filename, size, is_folder)` for every child of `folder`.
    fn list_folder_entries(&mut self, _folder: u64) -> Result<Vec<(u64, String, u64, bool)>> {
        Ok(Vec::new())
    }
    /// Called once before scanning books in `KindleDevice::list_books` so sessions can
    /// build an O(T) thumbnail index instead of re-scanning `system/thumbnails/` per book.
    fn begin_book_listing(&mut self) {}
    /// Called once after `KindleDevice::list_books` finishes (even on error) to release
    /// any per-listing caches.
    fn end_book_listing(&mut self) {}
    fn inspect_remote_book(
        &mut self,
        _handle: u64,
        _filename: &str,
        _size: u64,
    ) -> Option<RemoteBookMeta> {
        None
    }
    /// Read a bounded byte range from an object on the Kindle without downloading the whole file.
    #[allow(dead_code)]
    fn read_object_range(&mut self, _handle: u64, _offset: u64, _len: usize) -> Result<Vec<u8>> {
        bail!("Range read not supported by this session.")
    }
    /// Returns `true` if `filename` already exists in `system/thumbnails` (allowing MTP
    /// sessions to cache the existing thumbnail set across batch transfers).
    fn has_thumbnail(&mut self, thumbs_folder: u64, filename: &str) -> Result<bool> {
        Ok(self.find_file(thumbs_folder, filename)?.is_some())
    }
    fn delete_object(&mut self, _handle: u64) -> Result<()> {
        bail!("Delete is not supported by this session.")
    }
    fn download_documents_file(&mut self, _filename: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
    #[allow(dead_code)]
    fn download_system_file(&mut self, _rel_parts: &[&str]) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
    #[allow(dead_code)]
    fn download_object(&mut self, _handle: u64) -> Result<Vec<u8>> {
        bail!("Download not supported.")
    }
    fn find_file(&mut self, folder: u64, filename: &str) -> Result<Option<u64>>;
    fn put_file(
        &mut self,
        folder: u64,
        filename: &str,
        source: &Path,
        size: u64,
        on_progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<u64>;
    fn put_file_cancellable(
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
        self.put_file(folder, filename, source, size, on_progress)
    }
    #[allow(dead_code)]
    fn put_bytes(&mut self, _folder: u64, _filename: &str, _bytes: &[u8]) -> Result<u64> {
        bail!("Upload not supported.")
    }
    /// Atomically replace or upload a file in `folder` (on UMS writes temp + rename; on MTP checks
    /// free space before deleting an existing handle so failed writes don't wipe existing data).
    fn replace_bytes(&mut self, folder: u64, filename: &str, bytes: &[u8]) -> Result<u64> {
        if let Ok(Some(st)) = self.storage_info()
            && st.free_bytes < (bytes.len() as u64).saturating_add(64 * 1024)
        {
            bail!("Not enough free space on your Kindle to restore '{filename}'.");
        }
        if let Some(existing) = self.find_file(folder, filename)? {
            self.delete_object(existing)?;
        }
        self.put_bytes(folder, filename, bytes)
    }
    /// Batch-friendly variant of [`replace_bytes`](Self::replace_bytes) that skips per-file
    /// `fsync()` on USB Mass Storage volumes; follow a batch with [`flush_writes`](Self::flush_writes).
    #[allow(dead_code)]
    fn replace_bytes_unsynced(&mut self, folder: u64, filename: &str, bytes: &[u8]) -> Result<u64> {
        self.replace_bytes(folder, filename, bytes)
    }
    /// Enable or disable deferred-sync mode for [`replace_bytes`](Self::replace_bytes) batches
    /// (used by bulk `.sdr` restores to avoid hundreds of flash-stalling `fsync()` calls).
    fn set_defer_sync(&mut self, _defer: bool) {}
    /// Flush any deferred writes/directories to durable storage.
    fn flush_writes(&mut self) -> Result<()> {
        Ok(())
    }
    fn get_file_size(&mut self, handle: u64) -> Result<u64>;
    fn is_alive(&self) -> bool {
        true
    }
    fn close(&mut self) -> Result<()>;
    fn eject(&mut self) -> Result<()> {
        self.close()
    }
}

/// Returns `true` if `name` matches a Windows reserved device name (e.g. `CON`, `NUL`, `COM1`, `LPT1.txt`).
pub(crate) fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end_matches([' ', '.']);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Validates that `name` is a single safe path segment with no directory separators, drive prefixes,
/// traversal segments, NUL bytes, or Windows reserved device names.
pub(crate) fn is_safe_single_component(name: &str) -> bool {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.contains(':')
        || is_windows_reserved_name(name)
    {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(
        (comps.next(), comps.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

struct RecycledUploadBuffer {
    buf: Option<Vec<u8>>,
    len: usize,
    recycle_tx: async_channel::Sender<Vec<u8>>,
}

impl AsRef<[u8]> for RecycledUploadBuffer {
    fn as_ref(&self) -> &[u8] {
        match &self.buf {
            Some(buf) => &buf[..self.len],
            None => &[],
        }
    }
}

impl Drop for RecycledUploadBuffer {
    fn drop(&mut self) {
        if let Some(buf) = self.buf.take() {
            let _ = self.recycle_tx.try_send(buf);
        }
    }
}

struct ScopeChannelShutdown {
    stop: Arc<AtomicBool>,
    data_rx_close: async_channel::Receiver<std::io::Result<Bytes>>,
    recycle_close: async_channel::Sender<Vec<u8>>,
}

impl Drop for ScopeChannelShutdown {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.data_rx_close.close();
        self.recycle_close.close();
    }
}

fn read_full_chunk(
    reader: &mut impl Read,
    buf: &mut [u8],
    stop: &AtomicBool,
    cancel: Option<&AtomicBool>,
) -> std::io::Result<usize> {
    let mut filled = 0usize;
    while filled < buf.len() {
        if stop.load(Ordering::Relaxed) || is_cancelled(cancel) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "Transfer cancelled.",
            ));
        }
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// Runs `consume` against an async stream of `Bytes` chunks fed by a scoped background reader
/// thread using a small recycled buffer pool (3 × 512 KiB for large files) so disk reads
/// overlap USB bulk-out transfers without per-chunk allocations or short-read fragmentation.
fn with_overlapped_reader_stream<R, T, F>(
    mut reader: R,
    size_hint: u64,
    cancel: Option<&AtomicBool>,
    consume: F,
) -> Result<T>
where
    R: Read + Send,
    F: FnOnce(async_channel::Receiver<std::io::Result<Bytes>>) -> Result<T>,
{
    if size_hint == 0 {
        let (data_tx, data_rx) = async_channel::bounded::<std::io::Result<Bytes>>(1);
        drop(data_tx);
        return consume(data_rx);
    }

    let (chunk_bytes, num_buffers) = if size_hint < MTP_UPLOAD_CHUNK_BYTES as u64 {
        (
            (size_hint as usize)
                .saturating_add(1)
                .min(MTP_UPLOAD_CHUNK_BYTES),
            1,
        )
    } else {
        (MTP_UPLOAD_CHUNK_BYTES, MTP_UPLOAD_POOL_BUFFERS)
    };

    let (data_tx, data_rx) = async_channel::bounded::<std::io::Result<Bytes>>(num_buffers);
    let (recycle_tx, recycle_rx) = async_channel::bounded::<Vec<u8>>(num_buffers);
    for _ in 0..num_buffers {
        let _ = recycle_tx.try_send(vec![0u8; chunk_bytes]);
    }
    let stop = Arc::new(AtomicBool::new(false));

    std::thread::scope(|scope| {
        let shutdown_guard = ScopeChannelShutdown {
            stop: Arc::clone(&stop),
            data_rx_close: data_rx.clone(),
            recycle_close: recycle_tx.clone(),
        };
        let reader_stop = Arc::clone(&stop);
        let reader_recycle_tx = recycle_tx;
        scope.spawn(move || {
            loop {
                if reader_stop.load(Ordering::Relaxed) || is_cancelled(cancel) {
                    let _ = data_tx.send_blocking(Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "Transfer cancelled.",
                    )));
                    break;
                }
                let Ok(mut buf) = recycle_rx.recv_blocking() else {
                    break;
                };
                match read_full_chunk(&mut reader, &mut buf, &reader_stop, cancel) {
                    Ok(0) => break,
                    Ok(filled) => {
                        let hit_eof = filled < buf.len();
                        let chunk = Bytes::from_owner(RecycledUploadBuffer {
                            buf: Some(buf),
                            len: filled,
                            recycle_tx: reader_recycle_tx.clone(),
                        });
                        if data_tx.send_blocking(Ok(chunk)).is_err() {
                            break;
                        }
                        if hit_eof {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = data_tx.send_blocking(Err(e));
                        break;
                    }
                }
            }
        });

        let result = consume(data_rx);
        drop(shutdown_guard);
        result
    })
}

struct UsbMtpSession {
    device: Option<MtpDevice>,
    storage: Storage,
    documents: ObjectHandle,
    location_id: u64,
    product_id: u16,
    serial: Option<String>,
    detected_model: Option<KindleModel>,
    /// Cached `documents/Kindle Thing` folder handle.
    kindle_thing_folder: Option<u64>,
    /// Cached `(parent_handle, lowercase_folder_name) -> child_folder_handle` (`None` = storage root).
    folder_cache: FxHashMap<(Option<u64>, String), u64>,
    /// Cached `system/thumbnails` folder handle (`Some(None)` if `system/` doesn't exist).
    system_thumbnails_folder: Option<Option<u64>>,
    /// Cached lowercase filenames present in `system/thumbnails` across batch transfers.
    existing_thumbnails: Option<FxHashSet<String>>,
}

impl UsbMtpSession {
    fn invalidate_caches(&mut self) {
        self.kindle_thing_folder = None;
        self.folder_cache.clear();
        self.system_thumbnails_folder = None;
        self.existing_thumbnails = None;
    }

    fn connect_with_known(
        known_amazon: &[(u16, u16)],
        usb_serial: Option<String>,
    ) -> Result<(Self, String)> {
        let devices: Vec<_> = MtpDevice::list_devices_with_known(known_amazon)
            .context("Couldn't scan USB devices.")?
            .into_iter()
            .filter(|d| d.vendor_id == AMAZON_VENDOR_ID)
            .collect();
        if devices.is_empty() {
            bail!("Connect your Kindle with a USB data cable, then try again.");
        }
        if devices.len() > 1 {
            bail!("Connect only the Kindle you want to copy to.");
        }
        let target = &devices[0];
        let name = target
            .product
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Kindle".into());
        let location = target.location_id;
        let usb_pid = target.product_id;

        smol::block_on(async move {
            let device = MtpDevice::builder()
                .known_devices(known_amazon)
                .open_by_location(location)
                .await
                .map_err(|e| {
                    anyhow::anyhow!(
                        "The Kindle is unavailable ({e}). {}",
                        crate::platform::usb_busy_hint()
                    )
                })?;
            let storages = match device.storages().await {
                Ok(s) => s,
                Err(e) => {
                    let _ = device.close().await;
                    bail!("Couldn't read Kindle storage ({e}).");
                }
            };
            if storages.len() != 1 {
                let _ = device.close().await;
                bail!("The Kindle storage could not be identified safely.");
            }
            let storage = storages.into_iter().next().unwrap();
            let root_objects = match storage.list_objects(None).await {
                Ok(objs) => objs,
                Err(e) => {
                    let _ = device.close().await;
                    bail!("Couldn't list Kindle folders ({e}).");
                }
            };
            let mut folder_cache = FxHashMap::default();
            for obj in &root_objects {
                if obj.is_folder() {
                    folder_cache.insert((None, obj.filename.to_ascii_lowercase()), obj.handle.0);
                }
            }
            let Some(&documents_id) = folder_cache.get(&(None, "documents".into())) else {
                let _ = device.close().await;
                bail!("This device has no Kindle documents folder.");
            };
            let documents = ObjectHandle(documents_id);
            let mtp_info = device.device_info();
            let product_hint = if mtp_info.model.trim().is_empty() {
                name.clone()
            } else {
                format!("{name} {}", mtp_info.model.trim())
            };
            let ver_hint = (!mtp_info.device_version.trim().is_empty())
                .then_some(mtp_info.device_version.as_str());
            let detected_model =
                KindleModel::detect_from_device_info(&product_hint, ver_hint, Some(usb_pid));
            let serial = Some(mtp_info.serial_number.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or(usb_serial);
            Ok((
                Self {
                    device: Some(device),
                    storage,
                    documents,
                    location_id: location,
                    product_id: usb_pid,
                    serial,
                    detected_model,
                    kindle_thing_folder: None,
                    folder_cache,
                    system_thumbnails_folder: None,
                    existing_thumbnails: None,
                },
                name,
            ))
        })
    }
}

impl DeviceSession for UsbMtpSession {
    fn detected_model(&self) -> Option<KindleModel> {
        self.detected_model
    }

    fn device_serial(&self) -> Option<&str> {
        self.serial.as_deref()
    }

    fn is_alive(&self) -> bool {
        if self.device.is_none() {
            return false;
        }
        let known = [(AMAZON_VENDOR_ID, self.product_id)];
        MtpDevice::list_devices_with_known(&known)
            .map(|list| {
                list.into_iter()
                    .any(|d| d.vendor_id == AMAZON_VENDOR_ID && d.location_id == self.location_id)
            })
            .unwrap_or(false)
    }

    fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
        if let Some(cached) = self.kindle_thing_folder {
            return Ok(cached);
        }
        let key = (
            Some(self.documents.0),
            REMOTE_SUBFOLDER.to_ascii_lowercase(),
        );
        if let Some(&cached) = self.folder_cache.get(&key) {
            self.kindle_thing_folder = Some(cached);
            return Ok(cached);
        }
        let res = smol::block_on(async {
            let children = self.storage.list_objects(Some(self.documents)).await?;
            for obj in &children {
                if obj.is_folder() {
                    self.folder_cache.insert(
                        (Some(self.documents.0), obj.filename.to_ascii_lowercase()),
                        obj.handle.0,
                    );
                }
            }
            if let Some(&existing) = self.folder_cache.get(&key) {
                return Ok(existing);
            }
            let handle = self
                .storage
                .create_folder(Some(self.documents), REMOTE_SUBFOLDER)
                .await?;
            self.folder_cache.insert(key, handle.0);
            Ok(handle.0)
        });
        match res {
            Ok(handle) => {
                self.kindle_thing_folder = Some(handle);
                Ok(handle)
            }
            Err(err) => {
                self.invalidate_caches();
                Err(err)
            }
        }
    }

    fn ensure_subfolder(&mut self, parent: u64, name: &str) -> Result<Option<u64>> {
        let key = (Some(parent), name.to_ascii_lowercase());
        if let Some(&cached) = self.folder_cache.get(&key) {
            return Ok(Some(cached));
        }
        let res = smol::block_on(async {
            let children = self
                .storage
                .list_objects(Some(ObjectHandle(parent)))
                .await?;
            for obj in &children {
                if obj.is_folder() {
                    self.folder_cache.insert(
                        (Some(parent), obj.filename.to_ascii_lowercase()),
                        obj.handle.0,
                    );
                }
            }
            if let Some(&existing) = self.folder_cache.get(&key) {
                return Ok(Some(existing));
            }
            let handle = self
                .storage
                .create_folder(Some(ObjectHandle(parent)), name)
                .await?;
            self.folder_cache.insert(key, handle.0);
            Ok(Some(handle.0))
        });
        if res.is_err() {
            self.invalidate_caches();
        }
        res
    }

    fn ensure_system_thumbnails_folder(&mut self) -> Result<Option<u64>> {
        if let Some(cached) = self.system_thumbnails_folder {
            return Ok(cached);
        }
        let res: Result<Option<u64>> = smol::block_on(async {
            let sys_key = (None, "system".to_owned());
            let system_dir = if let Some(&h) = self.folder_cache.get(&sys_key) {
                Some(h)
            } else {
                let root_objects = self.storage.list_objects(None).await?;
                for obj in &root_objects {
                    if obj.is_folder() {
                        self.folder_cache
                            .insert((None, obj.filename.to_ascii_lowercase()), obj.handle.0);
                    }
                }
                self.folder_cache.get(&sys_key).copied()
            };
            let Some(system_dir) = system_dir else {
                self.system_thumbnails_folder = Some(None);
                return Ok(None);
            };
            let thumbs_key = (Some(system_dir), "thumbnails".to_owned());
            if let Some(&h) = self.folder_cache.get(&thumbs_key) {
                self.system_thumbnails_folder = Some(Some(h));
                return Ok(Some(h));
            }
            let sys_children = self
                .storage
                .list_objects(Some(ObjectHandle(system_dir)))
                .await?;
            for obj in &sys_children {
                if obj.is_folder() {
                    self.folder_cache.insert(
                        (Some(system_dir), obj.filename.to_ascii_lowercase()),
                        obj.handle.0,
                    );
                }
            }
            if let Some(&h) = self.folder_cache.get(&thumbs_key) {
                self.system_thumbnails_folder = Some(Some(h));
                return Ok(Some(h));
            }
            if let Ok(handle) = self
                .storage
                .create_folder(Some(ObjectHandle(system_dir)), "thumbnails")
                .await
            {
                self.folder_cache.insert(thumbs_key, handle.0);
                self.system_thumbnails_folder = Some(Some(handle.0));
                self.existing_thumbnails = Some(FxHashSet::default());
                return Ok(Some(handle.0));
            }
            Ok(None)
        });
        if res.is_err() {
            self.invalidate_caches();
        }
        res
    }

    fn ensure_system_kll_folder(&mut self) -> Result<Option<u64>> {
        let sys_key = (None, "system".to_owned());
        let system_dir = if let Some(&h) = self.folder_cache.get(&sys_key) {
            Some(h)
        } else {
            let root_objects = smol::block_on(self.storage.list_objects(None))?;
            for obj in &root_objects {
                if obj.is_folder() {
                    self.folder_cache
                        .insert((None, obj.filename.to_ascii_lowercase()), obj.handle.0);
                }
            }
            self.folder_cache.get(&sys_key).copied()
        };
        let Some(system_dir) = system_dir else {
            return Ok(None);
        };
        self.ensure_subfolder(system_dir, "kll")
    }

    fn ensure_root_folder(&mut self, name: &str) -> Result<Option<u64>> {
        let key = (None, name.to_ascii_lowercase());
        if let Some(&cached) = self.folder_cache.get(&key) {
            return Ok(Some(cached));
        }
        let res = smol::block_on(async {
            let root_objects = self.storage.list_objects(None).await?;
            for obj in &root_objects {
                if obj.is_folder() {
                    self.folder_cache
                        .insert((None, obj.filename.to_ascii_lowercase()), obj.handle.0);
                }
            }
            if let Some(&existing) = self.folder_cache.get(&key) {
                return Ok(Some(existing));
            }
            let handle = self.storage.create_folder(None, name).await?;
            self.folder_cache.insert(key, handle.0);
            Ok(Some(handle.0))
        });
        if res.is_err() {
            self.invalidate_caches();
        }
        res
    }

    fn has_thumbnail(&mut self, thumbs_folder: u64, filename: &str) -> Result<bool> {
        if self.system_thumbnails_folder == Some(Some(thumbs_folder)) {
            if self.existing_thumbnails.is_none() {
                let res: Result<FxHashSet<String>> = smol::block_on(async {
                    let children = self
                        .storage
                        .list_objects(Some(ObjectHandle(thumbs_folder)))
                        .await?;
                    let mut names = FxHashSet::default();
                    for obj in children {
                        if !obj.is_folder() {
                            names.insert(obj.filename.to_ascii_lowercase());
                        }
                    }
                    Ok(names)
                });
                match res {
                    Ok(names) => self.existing_thumbnails = Some(names),
                    Err(err) => {
                        self.invalidate_caches();
                        return Err(err);
                    }
                }
            }
            let key = filename.to_ascii_lowercase();
            return Ok(self
                .existing_thumbnails
                .as_ref()
                .is_some_and(|set| set.contains(&key)));
        }
        Ok(self.find_file(thumbs_folder, filename)?.is_some())
    }

    fn storage_info(&mut self) -> Result<Option<KindleStorageSummary>> {
        let res = smol::block_on(async {
            self.storage
                .refresh()
                .await
                .context("Kindle MTP connection was lost.")?;
            let info = self.storage.info();
            if info.total_capacity == 0 {
                return Ok(None);
            }
            Ok(Some(KindleStorageSummary {
                free_bytes: info.free_space,
                total_bytes: info.total_capacity,
            }))
        });
        if res.is_err() {
            self.invalidate_caches();
        }
        res
    }

    fn documents_folder(&mut self) -> Result<Option<u64>> {
        Ok(Some(self.documents.0))
    }

    fn list_folder_entries(&mut self, folder: u64) -> Result<Vec<(u64, String, u64, bool)>> {
        let res: Result<Vec<(u64, String, u64, bool)>> = smol::block_on(async {
            let children = self
                .storage
                .list_objects(Some(ObjectHandle(folder)))
                .await?;
            let mut out = Vec::with_capacity(children.len());
            for obj in children {
                let is_folder = obj.is_folder();
                if is_folder {
                    self.folder_cache.insert(
                        (Some(folder), obj.filename.to_ascii_lowercase()),
                        obj.handle.0,
                    );
                }
                out.push((obj.handle.0, obj.filename, obj.size, is_folder));
            }
            Ok(out)
        });
        if res.is_err() {
            self.invalidate_caches();
        }
        res
    }

    fn read_object_range(&mut self, handle: u64, offset: u64, len: usize) -> Result<Vec<u8>> {
        let len_u32 = u32::try_from(len).context("MTP range read length overflow")?;
        smol::block_on(async {
            let bytes = self
                .storage
                .read_range(ObjectHandle(handle), offset, len_u32)
                .await?;
            Ok(bytes)
        })
    }

    fn inspect_remote_book(
        &mut self,
        handle: u64,
        filename: &str,
        size: u64,
    ) -> Option<RemoteBookMeta> {
        if size == 0 {
            return None;
        }
        let ext = Path::new(filename)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        match ext.as_str() {
            "kfx" => {
                let res = crate::engine::kfx::KfxContainer::inspect_from_range(
                    size,
                    &mut |offset, len| self.read_object_range(handle, offset, len),
                )
                .ok()?;
                Some(remote_meta_from_kfx_inspect(res))
            }
            "mobi" | "azw3" | "azw" | "prc" => inspect_mobi_from_range(size, &mut |offset, len| {
                self.read_object_range(handle, offset, len)
            })
            .ok(),
            _ => None,
        }
    }

    fn delete_object(&mut self, handle: u64) -> Result<()> {
        let res: Result<()> = smol::block_on(async {
            self.storage.delete(ObjectHandle(handle)).await?;
            Ok(())
        });
        if res.is_err() {
            self.invalidate_caches();
            return res;
        }
        if self.kindle_thing_folder == Some(handle) {
            self.kindle_thing_folder = None;
        }
        if self.system_thumbnails_folder == Some(Some(handle)) {
            self.system_thumbnails_folder = None;
            self.existing_thumbnails = None;
        }
        self.folder_cache
            .retain(|(parent, _), &mut child| child != handle && *parent != Some(handle));
        Ok(())
    }

    fn download_documents_file(&mut self, filename: &str) -> Result<Option<Vec<u8>>> {
        let res = smol::block_on(async {
            let children = self.storage.list_objects(Some(self.documents)).await?;
            let Some(found) = children
                .into_iter()
                .find(|obj| !obj.is_folder() && obj.filename.eq_ignore_ascii_case(filename))
            else {
                return Ok(None);
            };
            let bytes = self.storage.download_to_vec(found.handle).await?;
            Ok(Some(bytes))
        });
        if res.is_err() {
            self.invalidate_caches();
        }
        res
    }

    fn download_system_file(&mut self, rel_parts: &[&str]) -> Result<Option<Vec<u8>>> {
        if rel_parts.is_empty() {
            return Ok(None);
        }
        let res = smol::block_on(async {
            let sys_key = (None, "system".to_owned());
            let mut cur_folder = if let Some(&h) = self.folder_cache.get(&sys_key) {
                ObjectHandle(h)
            } else {
                let root_objects = self.storage.list_objects(None).await?;
                for obj in &root_objects {
                    if obj.is_folder() {
                        self.folder_cache
                            .insert((None, obj.filename.to_ascii_lowercase()), obj.handle.0);
                    }
                }
                let Some(&h) = self.folder_cache.get(&sys_key) else {
                    return Ok(None);
                };
                ObjectHandle(h)
            };
            for &dir_name in &rel_parts[..rel_parts.len() - 1] {
                let key = (Some(cur_folder.0), dir_name.to_ascii_lowercase());
                if let Some(&next) = self.folder_cache.get(&key) {
                    cur_folder = ObjectHandle(next);
                    continue;
                }
                let children = self.storage.list_objects(Some(cur_folder)).await?;
                for obj in &children {
                    if obj.is_folder() {
                        self.folder_cache.insert(
                            (Some(cur_folder.0), obj.filename.to_ascii_lowercase()),
                            obj.handle.0,
                        );
                    }
                }
                let Some(&next) = self.folder_cache.get(&key) else {
                    return Ok(None);
                };
                cur_folder = ObjectHandle(next);
            }
            let target_name = rel_parts[rel_parts.len() - 1];
            let children = self.storage.list_objects(Some(cur_folder)).await?;
            let Some(found) = children
                .into_iter()
                .find(|obj| !obj.is_folder() && obj.filename.eq_ignore_ascii_case(target_name))
            else {
                return Ok(None);
            };
            let bytes = self.storage.download_to_vec(found.handle).await?;
            Ok(Some(bytes))
        });
        if res.is_err() {
            self.invalidate_caches();
        }
        res
    }

    fn download_object(&mut self, handle: u64) -> Result<Vec<u8>> {
        let res = smol::block_on(async {
            let bytes = self.storage.download_to_vec(ObjectHandle(handle)).await?;
            Ok(bytes)
        });
        if res.is_err() {
            self.invalidate_caches();
        }
        res
    }

    fn find_file(&mut self, folder: u64, filename: &str) -> Result<Option<u64>> {
        let res = smol::block_on(async {
            let children = self
                .storage
                .list_objects(Some(ObjectHandle(folder)))
                .await?;
            Ok(children
                .into_iter()
                .find(|obj| !obj.is_folder() && obj.filename.eq_ignore_ascii_case(filename))
                .map(|obj| obj.handle.0))
        });
        if res.is_err() {
            self.invalidate_caches();
        }
        res
    }

    fn put_file(
        &mut self,
        folder: u64,
        filename: &str,
        source: &Path,
        size: u64,
        on_progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<u64> {
        self.put_file_cancellable(folder, filename, source, size, None, on_progress)
    }

    fn put_file_cancellable(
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
        let file = File::open(source)
            .with_context(|| format!("Couldn't read {} for upload.", source.display()))?;
        let info = NewObjectInfo::file(filename, size);
        let mut last_report = Instant::now() - Duration::from_secs(1);
        let upload_res = with_overlapped_reader_stream(file, size, cancel, |chunk_stream| {
            smol::block_on(async {
                let res = self
                    .storage
                    .upload_with_progress(
                        Some(ObjectHandle(folder)),
                        info,
                        Box::pin(chunk_stream),
                        |p| {
                            if is_cancelled(cancel) {
                                return ControlFlow::Break(());
                            }
                            let total = p.total_bytes.unwrap_or(size).max(1);
                            let done = p.bytes_transferred.min(total);
                            if done >= total || last_report.elapsed() >= Duration::from_millis(80) {
                                on_progress(done, total);
                                last_report = Instant::now();
                            }
                            ControlFlow::Continue(())
                        },
                    )
                    .await;
                match res {
                    Ok(handle) => {
                        on_progress(size, size);
                        Ok(handle.0)
                    }
                    Err(err) => {
                        if let Some(partial) = err.partial {
                            let _ = self.storage.delete(partial).await;
                        }
                        if is_cancelled(cancel) || matches!(err.source, mtp_rs::Error::Cancelled) {
                            bail!("Transfer cancelled.");
                        }
                        Err(anyhow::anyhow!("Kindle upload failed: {}", err.source))
                    }
                }
            })
        });
        match upload_res {
            Ok(handle) => {
                if self.system_thumbnails_folder == Some(Some(folder))
                    && let Some(existing) = self.existing_thumbnails.as_mut()
                {
                    existing.insert(filename.to_ascii_lowercase());
                }
                Ok(handle)
            }
            Err(err) => {
                self.invalidate_caches();
                Err(err)
            }
        }
    }

    fn put_bytes(&mut self, folder: u64, filename: &str, bytes: &[u8]) -> Result<u64> {
        let size = bytes.len() as u64;
        let info = NewObjectInfo::file(filename, size);
        let chunk_stream = stream::iter(
            bytes
                .chunks(MTP_UPLOAD_CHUNK_BYTES)
                .map(|chunk| Ok::<Bytes, std::io::Error>(Bytes::copy_from_slice(chunk))),
        );
        let res = smol::block_on(async {
            let handle = self
                .storage
                .upload(Some(ObjectHandle(folder)), info, chunk_stream)
                .await
                .map_err(|e| anyhow::anyhow!("Kindle upload failed: {e}"))?;
            Ok(handle.0)
        });
        match res {
            Ok(handle) => {
                if self.system_thumbnails_folder == Some(Some(folder))
                    && let Some(existing) = self.existing_thumbnails.as_mut()
                {
                    existing.insert(filename.to_ascii_lowercase());
                }
                Ok(handle)
            }
            Err(err) => {
                self.invalidate_caches();
                Err(err)
            }
        }
    }

    fn get_file_size(&mut self, handle: u64) -> Result<u64> {
        let res = smol::block_on(async {
            let info = self.storage.get_object_info(ObjectHandle(handle)).await?;
            Ok(info.size)
        });
        if res.is_err() {
            self.invalidate_caches();
        }
        res
    }

    fn close(&mut self) -> Result<()> {
        self.invalidate_caches();
        if let Some(device) = self.device.take() {
            smol::block_on(device.close())?;
        }
        Ok(())
    }
}

/// Mounted USB Mass Storage Kindle session (e.g. Paperwhite 10th/11th gen, Oasis, Basic).
pub struct UsbMassStorageSession {
    root: PathBuf,
    canon_root: PathBuf,
    handles: Vec<PathBuf>,
    handle_index: HashMap<PathBuf, u64>,
    serial: Option<String>,
    detected_model: Option<KindleModel>,
    thumbnail_index: Option<FxHashMap<String, PathBuf>>,
    defer_sync: bool,
    dirty_dirs: FxHashSet<PathBuf>,
    last_unsynced_file: Option<PathBuf>,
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
        let detected_model =
            KindleModel::detect_from_device_info(&vol_name, version_txt.as_deref(), None).or_else(
                || {
                    let (usb_name, usb_pid) = match usb_info.as_ref() {
                        Some((name, pid, _)) => (Some(name.as_str()), Some(*pid)),
                        None => (None, None),
                    };
                    let product = usb_name.unwrap_or(&vol_name);
                    KindleModel::detect_from_device_info(product, version_txt.as_deref(), usb_pid)
                },
            );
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

    fn connect_with_snapshot(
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

    fn handle_for(&mut self, path: PathBuf) -> u64 {
        if let Some(&handle) = self.handle_index.get(&path) {
            return handle;
        }
        let handle = (self.handles.len() + 1) as u64;
        self.handle_index.insert(path.clone(), handle);
        self.handles.push(path);
        handle
    }

    fn path_for(&self, handle: u64) -> Result<&PathBuf> {
        let idx = usize::try_from(handle.saturating_sub(1))
            .ok()
            .filter(|_| handle > 0)
            .ok_or_else(|| anyhow::anyhow!("Invalid Kindle file handle."))?;
        self.handles
            .get(idx)
            .ok_or_else(|| anyhow::anyhow!("Unknown Kindle file handle."))
    }

    fn verify_inside_root(&self, path: &Path) -> Result<()> {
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

    fn resolve_child_case_insensitive(dir: &Path, target: &str) -> Option<PathBuf> {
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

    fn build_thumbnail_index(&self) -> FxHashMap<String, PathBuf> {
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

    fn find_thumbnail_for_asin(&self, asin: &str) -> Option<Vec<u8>> {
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

    fn replace_bytes_inner(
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
        if let Err(err) = crate::platform::replace_file(&tmp, &dest) {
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
}

impl DeviceSession for UsbMassStorageSession {
    fn detected_model(&self) -> Option<KindleModel> {
        self.detected_model
    }

    fn device_serial(&self) -> Option<&str> {
        self.serial.as_deref()
    }

    fn begin_book_listing(&mut self) {
        self.thumbnail_index = Some(self.build_thumbnail_index());
    }

    fn end_book_listing(&mut self) {
        self.thumbnail_index = None;
    }

    fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
        let docs = Self::resolve_child_case_insensitive(&self.root, "documents")
            .unwrap_or_else(|| self.root.join("documents"));
        let folder = docs.join(REMOTE_SUBFOLDER);
        fs::create_dir_all(&folder)
            .with_context(|| format!("Couldn't create {}", folder.display()))?;
        Ok(self.handle_for(folder))
    }

    fn documents_folder(&mut self) -> Result<Option<u64>> {
        let Some(docs) = Self::resolve_child_case_insensitive(&self.root, "documents") else {
            return Ok(None);
        };
        if !docs.is_dir() {
            return Ok(None);
        }
        Ok(Some(self.handle_for(docs)))
    }

    fn ensure_subfolder(&mut self, parent: u64, name: &str) -> Result<Option<u64>> {
        if !is_safe_single_component(name) {
            bail!("Invalid Kindle folder name '{name}'.");
        }
        let parent_dir = self.path_for(parent)?.clone();
        self.verify_inside_root(&parent_dir)?;
        let folder = Self::resolve_child_case_insensitive(&parent_dir, name)
            .unwrap_or_else(|| parent_dir.join(name));
        self.verify_inside_root(&folder)?;
        fs::create_dir_all(&folder)
            .with_context(|| format!("Couldn't create {}", folder.display()))?;
        Ok(Some(self.handle_for(folder)))
    }

    fn ensure_system_thumbnails_folder(&mut self) -> Result<Option<u64>> {
        let Some(sys) = Self::resolve_child_case_insensitive(&self.root, "system") else {
            return Ok(None);
        };
        if !sys.is_dir() {
            return Ok(None);
        }
        let thumbs = Self::resolve_child_case_insensitive(&sys, "thumbnails")
            .unwrap_or_else(|| sys.join("thumbnails"));
        fs::create_dir_all(&thumbs)?;
        Ok(Some(self.handle_for(thumbs)))
    }

    fn ensure_system_kll_folder(&mut self) -> Result<Option<u64>> {
        let Some(sys) = Self::resolve_child_case_insensitive(&self.root, "system") else {
            return Ok(None);
        };
        if !sys.is_dir() {
            return Ok(None);
        }
        let kll =
            Self::resolve_child_case_insensitive(&sys, "kll").unwrap_or_else(|| sys.join("kll"));
        fs::create_dir_all(&kll)?;
        Ok(Some(self.handle_for(kll)))
    }

    fn ensure_root_folder(&mut self, name: &str) -> Result<Option<u64>> {
        let folder = Self::resolve_child_case_insensitive(&self.root, name)
            .unwrap_or_else(|| self.root.join(name));
        fs::create_dir_all(&folder)?;
        Ok(Some(self.handle_for(folder)))
    }

    fn storage_info(&mut self) -> Result<Option<KindleStorageSummary>> {
        Ok(volume_storage_info(&self.root))
    }

    fn list_folder_entries(&mut self, folder: u64) -> Result<Vec<(u64, String, u64, bool)>> {
        let dir = self.path_for(folder)?.clone();
        let mut out = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_dir = meta.is_dir();
            let size = if is_dir { 0 } else { meta.len() };
            let handle = self.handle_for(path);
            out.push((handle, name, size, is_dir));
        }
        Ok(out)
    }

    fn read_object_range(&mut self, handle: u64, offset: u64, len: usize) -> Result<Vec<u8>> {
        use std::io::{Seek as _, SeekFrom};
        let path = self.path_for(handle)?.clone();
        let mut file = File::open(&path)?;
        file.seek(SeekFrom::Start(offset))?;
        let mut buf = vec![0u8; len];
        file.read_exact(&mut buf)?;
        Ok(buf)
    }

    fn inspect_remote_book(
        &mut self,
        handle: u64,
        filename: &str,
        size: u64,
    ) -> Option<RemoteBookMeta> {
        let path = self.path_for(handle).ok()?.clone();
        let ext = Path::new(filename)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();

        let mut meta = match ext.as_str() {
            "kfx" => {
                let res = crate::engine::kfx::KfxContainer::inspect_file_with_drm(&path).ok()?;
                remote_meta_from_kfx_inspect(res)
            }
            "mobi" | "azw3" | "azw" | "prc" => {
                let file_len = size.max(fs::metadata(&path).ok().map(|m| m.len()).unwrap_or(0));
                let mut file = File::open(&path).ok()?;
                inspect_mobi_from_range(file_len, &mut |offset, len| {
                    use std::io::{Seek as _, SeekFrom};
                    file.seek(SeekFrom::Start(offset))?;
                    let mut buf = vec![0u8; len];
                    file.read_exact(&mut buf)?;
                    Ok(buf)
                })
                .ok()?
            }
            "epub" => inspect_epub_quick(&path)?,
            _ => return None,
        };

        if meta.cover_jpeg.is_none()
            && let Some(asin) = meta.asin.as_deref()
        {
            meta.cover_jpeg = self.find_thumbnail_for_asin(asin);
        }

        if meta.title.is_none()
            && meta.author.is_none()
            && meta.asin.is_none()
            && meta.cover_jpeg.is_none()
            && !meta.is_drm_protected
        {
            None
        } else {
            Some(meta)
        }
    }

    fn delete_object(&mut self, handle: u64) -> Result<()> {
        let path = self.path_for(handle)?.clone();
        if !path.exists() {
            return Ok(());
        }
        self.verify_inside_root(&path)?;
        if path.is_dir() {
            fs::remove_dir_all(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
        invalidate_volume_storage_cache(&self.root);
        Ok(())
    }

    fn download_documents_file(&mut self, filename: &str) -> Result<Option<Vec<u8>>> {
        let Some(docs) = Self::resolve_child_case_insensitive(&self.root, "documents") else {
            return Ok(None);
        };
        let Some(found) = Self::resolve_child_case_insensitive(&docs, filename) else {
            return Ok(None);
        };
        if !found.is_file() {
            return Ok(None);
        }
        Ok(Some(fs::read(&found)?))
    }

    fn download_system_file(&mut self, rel_parts: &[&str]) -> Result<Option<Vec<u8>>> {
        if rel_parts.is_empty() {
            return Ok(None);
        }
        let Some(mut cur) = Self::resolve_child_case_insensitive(&self.root, "system") else {
            return Ok(None);
        };
        for &part in rel_parts {
            if part.is_empty()
                || part == "."
                || part == ".."
                || part.contains('/')
                || part.contains('\\')
            {
                return Ok(None);
            }
            let Some(next) = Self::resolve_child_case_insensitive(&cur, part) else {
                return Ok(None);
            };
            cur = next;
        }
        if !cur.is_file() {
            return Ok(None);
        }
        self.verify_inside_root(&cur)?;
        Ok(Some(fs::read(&cur)?))
    }

    fn download_object(&mut self, handle: u64) -> Result<Vec<u8>> {
        let path = self.path_for(handle)?.clone();
        self.verify_inside_root(&path)?;
        if !path.is_file() {
            bail!("Selected Kindle object is not a file.");
        }
        Ok(fs::read(&path)?)
    }

    fn find_file(&mut self, folder: u64, filename: &str) -> Result<Option<u64>> {
        let dir = self.path_for(folder)?.clone();
        if let Some(found) = Self::resolve_child_case_insensitive(&dir, filename)
            && found.is_file()
        {
            return Ok(Some(self.handle_for(found)));
        }
        Ok(None)
    }

    fn put_file(
        &mut self,
        folder: u64,
        filename: &str,
        source: &Path,
        size: u64,
        on_progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<u64> {
        self.put_file_cancellable(folder, filename, source, size, None, on_progress)
    }

    fn put_file_cancellable(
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

    fn put_bytes(&mut self, folder: u64, filename: &str, bytes: &[u8]) -> Result<u64> {
        if !is_safe_single_component(filename) {
            bail!("Invalid Kindle filename '{filename}'.");
        }
        let dir = self.path_for(folder)?.clone();
        self.verify_inside_root(&dir)?;
        let dest = dir.join(filename);
        let mut writer = File::create(&dest)
            .with_context(|| format!("Couldn't create {} on Kindle.", dest.display()))?;
        let write_res = writer
            .write_all(bytes)
            .context("Couldn't write file to Kindle.")
            .and_then(|()| {
                writer
                    .sync_all()
                    .context("Couldn't flush file to Kindle volume.")
            });
        drop(writer);
        if let Err(err) = write_res {
            let _ = fs::remove_file(&dest);
            return Err(err);
        }
        invalidate_volume_storage_cache(&self.root);
        Ok(self.handle_for(dest))
    }

    fn replace_bytes(&mut self, folder: u64, filename: &str, bytes: &[u8]) -> Result<u64> {
        let sync_now = !self.defer_sync;
        self.replace_bytes_inner(folder, filename, bytes, sync_now)
    }

    fn replace_bytes_unsynced(&mut self, folder: u64, filename: &str, bytes: &[u8]) -> Result<u64> {
        self.replace_bytes_inner(folder, filename, bytes, false)
    }

    fn set_defer_sync(&mut self, defer: bool) {
        self.defer_sync = defer;
    }

    fn flush_writes(&mut self) -> Result<()> {
        let dirty_dirs: Vec<PathBuf> = self.dirty_dirs.drain().collect();
        let last_file = self.last_unsynced_file.take();
        if dirty_dirs.is_empty() && last_file.is_none() {
            return Ok(());
        }
        // On macOS, a single `sync_all()` issues `F_FULLFSYNC` and flushes the entire USB drive
        // write cache once; on other Unixes, sync each unique dirty directory plus the last file;
        // on Windows, open and sync the last written file (directory opens require backup flags).
        #[cfg(all(unix, not(target_os = "macos")))]
        for dir in &dirty_dirs {
            if let Ok(dir_file) = File::open(dir) {
                let _ = dir_file.sync_all();
            }
        }
        if let Some(path) = last_file {
            if let Ok(file) = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .or_else(|_| File::open(&path))
            {
                let _ = file.sync_all();
            }
        } else if let Some(first_dir) = dirty_dirs.first() {
            #[cfg(unix)]
            if let Ok(dir_file) = File::open(first_dir) {
                let _ = dir_file.sync_all();
            }
            #[cfg(not(unix))]
            let _ = first_dir;
        }
        invalidate_volume_storage_cache(&self.root);
        Ok(())
    }

    fn get_file_size(&mut self, handle: u64) -> Result<u64> {
        let path = self.path_for(handle)?;
        Ok(fs::metadata(path)?.len())
    }

    fn is_alive(&self) -> bool {
        is_kindle_volume_dir(&self.root)
    }

    fn close(&mut self) -> Result<()> {
        let _ = self.flush_writes();
        self.thumbnail_index = None;
        Ok(())
    }

    fn eject(&mut self) -> Result<()> {
        let _ = self.flush_writes();
        self.thumbnail_index = None;
        invalidate_volume_storage_cache(&self.root);
        if !self.root.exists() {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        {
            let status = std::process::Command::new("diskutil")
                .arg("eject")
                .arg(&self.root)
                .status();
            if let Ok(st) = status
                && !st.success()
            {
                let _ = std::process::Command::new("diskutil")
                    .arg("unmount")
                    .arg(&self.root)
                    .status();
            }
        }
        #[cfg(target_os = "linux")]
        {
            let _ = std::process::Command::new("umount")
                .arg(&self.root)
                .status();
        }
        Ok(())
    }
}

fn remote_meta_from_kfx_inspect(res: crate::engine::kfx::KfxInspectResult) -> RemoteBookMeta {
    let kfx_meta = res.meta;
    let title = (!kfx_meta.title.trim().is_empty()).then(|| kfx_meta.title.trim().to_owned());
    let author = (!kfx_meta.authors.is_empty()).then(|| kfx_meta.authors.join("; "));
    let series = (!kfx_meta.series.trim().is_empty()).then(|| kfx_meta.series.trim().to_owned());
    let series_index =
        (!kfx_meta.series_index.trim().is_empty()).then(|| kfx_meta.series_index.trim().to_owned());
    let publisher =
        (!kfx_meta.publisher.trim().is_empty()).then(|| kfx_meta.publisher.trim().to_owned());
    let description =
        (!kfx_meta.description.trim().is_empty()).then(|| kfx_meta.description.trim().to_owned());
    let pub_date =
        (!kfx_meta.pub_date.trim().is_empty()).then(|| kfx_meta.pub_date.trim().to_owned());
    let language =
        (!kfx_meta.language.trim().is_empty()).then(|| kfx_meta.language.trim().to_owned());
    let asin = (!kfx_meta.asin.trim().is_empty()).then(|| kfx_meta.asin.trim().to_owned());
    let cover_jpeg = res.cover.and_then(|(_, bytes)| normalize_cover_jpeg(bytes));
    RemoteBookMeta {
        title,
        author,
        series,
        series_index,
        tags: kfx_meta.tags,
        publisher,
        description,
        pub_date,
        language,
        asin,
        cde_content_type: kfx_meta.cde_content_type,
        is_comic: kfx_meta.is_comic,
        direction: kfx_meta.direction,
        is_drm_protected: res.is_drm_protected,
        max_pid: kfx_meta.max_pid,
        cover_jpeg,
    }
}

/// Fast O(1)-RAM PalmDB + MOBI + EXTH header reader backed by byte-range reads (only ~8 KB over MTP!).
fn inspect_mobi_from_range<F>(file_len: u64, read_range: &mut F) -> Result<RemoteBookMeta>
where
    F: FnMut(u64, usize) -> Result<Vec<u8>>,
{
    if file_len < 78 {
        bail!("File too short to be MOBI/AZW3");
    }
    let header = read_range(0, 78)?;
    if header.len() < 78 {
        bail!("Short read on PalmDB header");
    }
    let pdb_name = header[0..32]
        .split(|&b| b == 0)
        .next()
        .map(|s| String::from_utf8_lossy(s).trim().to_owned())
        .unwrap_or_default();
    let num_records = u16::from_be_bytes([header[76], header[77]]) as usize;
    if num_records == 0 || 78 + (num_records as u64) * 8 > file_len {
        bail!("Invalid PalmDB record table");
    }
    // Only need record 0 and record 1 offsets to determine record 0's exact range!
    let needed_table_bytes = num_records.min(2) * 8;
    let table = read_range(78, needed_table_bytes)?;
    if table.len() < needed_table_bytes {
        bail!("Short read on PalmDB record table");
    }
    let rec0_start = u32::from_be_bytes(table[0..4].try_into().unwrap()) as u64;
    let rec0_end = if num_records > 1 {
        u32::from_be_bytes(table[8..12].try_into().unwrap()) as u64
    } else {
        file_len
    };
    let rec0_len = rec0_end.saturating_sub(rec0_start);
    if !(32..=2 * 1024 * 1024).contains(&rec0_len) || rec0_end > file_len {
        bail!("Invalid MOBI record 0 bounds");
    }
    let rec0 = read_range(rec0_start, rec0_len as usize)?;
    if rec0.len() < 32 || &rec0[16..20] != b"MOBI" {
        bail!("Missing MOBI header signature");
    }
    let text_length = u32::from_be_bytes([rec0[4], rec0[5], rec0[6], rec0[7]]);
    let encryption = u16::from_be_bytes([rec0[12], rec0[13]]);
    let is_drm_protected = encryption != 0;

    let mut title = String::new();
    let mut authors = Vec::new();
    let mut publisher = String::new();
    let mut description = String::new();
    let mut pub_date = String::new();
    let mut language = String::new();
    let mut tags: Vec<String> = Vec::new();
    let mut asin = String::new();

    if rec0.len() >= 92 {
        let fn_off = u32::from_be_bytes(rec0[84..88].try_into().unwrap()) as usize;
        let fn_len = u32::from_be_bytes(rec0[88..92].try_into().unwrap()) as usize;
        if fn_len > 0 && fn_off.saturating_add(fn_len) <= rec0.len() {
            title = String::from_utf8_lossy(&rec0[fn_off..fn_off + fn_len])
                .trim()
                .to_owned();
        }
    }

    let mobi_hdr_len = u32::from_be_bytes(rec0[20..24].try_into().unwrap()) as usize;
    let exth_flags = if rec0.len() >= 132 {
        u32::from_be_bytes(rec0[128..132].try_into().unwrap())
    } else {
        0
    };
    let exth_start = 16usize.saturating_add(mobi_hdr_len);
    if exth_flags & 0x40 != 0
        && exth_start.saturating_add(12) <= rec0.len()
        && &rec0[exth_start..exth_start + 4] == b"EXTH"
    {
        let count =
            u32::from_be_bytes(rec0[exth_start + 8..exth_start + 12].try_into().unwrap()) as usize;
        let mut pos = exth_start + 12;
        for _ in 0..count.min(256) {
            if pos + 8 > rec0.len() {
                break;
            }
            let rtype = u32::from_be_bytes(rec0[pos..pos + 4].try_into().unwrap());
            let rlen = u32::from_be_bytes(rec0[pos + 4..pos + 8].try_into().unwrap()) as usize;
            if rlen < 8 || pos.saturating_add(rlen) > rec0.len() {
                break;
            }
            let payload = &rec0[pos + 8..pos + rlen];
            match rtype {
                100 => {
                    let a = String::from_utf8_lossy(payload).trim().to_owned();
                    if !a.is_empty() && !authors.iter().any(|e| e == &a) {
                        authors.push(a);
                    }
                }
                101 if publisher.is_empty() => {
                    publisher = String::from_utf8_lossy(payload).trim().to_owned();
                }
                103 if description.is_empty() => {
                    description = String::from_utf8_lossy(payload).trim().to_owned();
                }
                105 => {
                    for part in String::from_utf8_lossy(payload).split([';', ',']) {
                        let t = part.trim();
                        if !t.is_empty() && !tags.iter().any(|e| e.eq_ignore_ascii_case(t)) {
                            tags.push(t.to_owned());
                        }
                    }
                }
                106 if pub_date.is_empty() => {
                    pub_date = String::from_utf8_lossy(payload).trim().to_owned();
                }
                113 | 504 if asin.is_empty() => {
                    let raw = String::from_utf8_lossy(payload).trim().to_owned();
                    if let Some(norm) = crate::engine::metadata::normalize_asin(&raw) {
                        asin = norm;
                    }
                }
                503 => {
                    let updated = String::from_utf8_lossy(payload).trim().to_owned();
                    if !updated.is_empty() {
                        title = updated;
                    }
                }
                524 if language.is_empty() => {
                    language = String::from_utf8_lossy(payload).trim().to_owned();
                }
                _ => {}
            }
            pos += rlen;
        }
    }

    if title.is_empty() && !pdb_name.is_empty() {
        title = pdb_name.replace('_', " ");
    }

    Ok(RemoteBookMeta {
        title: (!title.is_empty()).then_some(title),
        author: (!authors.is_empty()).then(|| authors.join("; ")),
        publisher: (!publisher.is_empty()).then_some(publisher),
        description: (!description.is_empty()).then_some(description),
        pub_date: (!pub_date.is_empty()).then_some(pub_date),
        language: (!language.is_empty()).then_some(language),
        asin: (!asin.is_empty()).then_some(asin),
        tags,
        is_drm_protected,
        max_pid: (text_length > 0).then_some(i64::from(text_length)),
        ..Default::default()
    })
}

fn is_ignored_documents_subdir(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with('.')
        || lower.ends_with(".sdr")
        || lower == "dictionaries"
        || lower == "my clippings"
        || lower == "userguides"
}

struct RemoteBookLocation {
    parent_folder: u64,
    handle: u64,
    filename: String,
    size: u64,
    relative_path: String,
    documents_path: String,
    in_kindle_thing: bool,
}

const MAX_PROGRESS_SIDECAR_BYTES: u64 = 512 * 1024;

fn read_sdr_reading_progress(
    session: &mut dyn DeviceSession,
    sdr_handle: u64,
    total_units: Option<i64>,
) -> Option<crate::engine::sdr_progress::SdrReadingProgress> {
    let children = session.list_folder_entries(sdr_handle).ok()?;
    let mut best: Option<(u8, u64, String)> = None;
    for (handle, name, size, is_dir) in children {
        if is_dir || size == 0 || size > MAX_PROGRESS_SIDECAR_BYTES {
            continue;
        }
        let prio = crate::engine::sdr_progress::progress_sidecar_priority(&name);
        if prio == 0 {
            continue;
        }
        if best.as_ref().is_none_or(|(bp, _, _)| prio > *bp) {
            best = Some((prio, handle, name));
        }
    }
    let (_, handle, filename) = best?;
    let bytes = session.download_object(handle).ok()?;
    crate::engine::sdr_progress::parse_sdr_progress(&filename, &bytes, total_units)
}

#[allow(clippy::too_many_arguments)]
fn collect_books_recursive(
    session: &mut dyn DeviceSession,
    folder: u64,
    docs_prefix: &str,
    kt_prefix: Option<&str>,
    depth: usize,
    out: &mut Vec<RemoteBookEntry>,
) -> Result<()> {
    let entries = session.list_folder_entries(folder)?;
    let mut sdr_folders: FxHashMap<String, u64> = FxHashMap::default();
    for (handle, name, _, is_dir) in &entries {
        if *is_dir
            && let Some(stem) = name
                .strip_suffix(".sdr")
                .or_else(|| name.strip_suffix(".SDR"))
            && !stem.is_empty()
        {
            sdr_folders.insert(stem.to_ascii_lowercase(), *handle);
        }
    }
    for (handle, name, size, is_dir) in entries {
        if name.starts_with('.') {
            continue;
        }
        if is_dir {
            if is_ignored_documents_subdir(&name) {
                continue;
            }
            if depth < MAX_BOOK_TRAVERSAL_DEPTH {
                let next_docs = if docs_prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{docs_prefix}/{name}")
                };
                let next_kt_owned: Option<String> = match kt_prefix {
                    Some(prefix) => Some(if prefix.is_empty() {
                        name
                    } else {
                        format!("{prefix}/{name}")
                    }),
                    None if docs_prefix.is_empty()
                        && name.eq_ignore_ascii_case(REMOTE_SUBFOLDER) =>
                    {
                        Some(String::new())
                    }
                    None => None,
                };
                collect_books_recursive(
                    session,
                    handle,
                    &next_docs,
                    next_kt_owned.as_deref(),
                    depth + 1,
                    out,
                )?;
            }
        } else {
            if name.eq_ignore_ascii_case("My Clippings.txt") || !is_kindle_book_filename(&name) {
                continue;
            }
            let documents_path = if docs_prefix.is_empty() {
                name.clone()
            } else {
                format!("{docs_prefix}/{name}")
            };
            let in_kindle_thing = kt_prefix.is_some();
            let relative_path = match kt_prefix {
                Some("") => name.clone(),
                Some(prefix) => format!("{prefix}/{name}"),
                None => documents_path.clone(),
            };
            let hash_prefix = parse_hash_prefix_from_filename(&name);
            let format = format_from_filename(&name);
            let fallback_title = clean_title_from_filename(&name);
            let inspected = session.inspect_remote_book(handle, &name, size);
            let max_pid = inspected.as_ref().and_then(|m| m.max_pid);
            let stem_lower = Path::new(&name)
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            let (has_sdr, sdr_prog) = match sdr_folders.get(&stem_lower).copied() {
                Some(sdr_handle) => (
                    true,
                    read_sdr_reading_progress(session, sdr_handle, max_pid),
                ),
                None => (false, None),
            };
            let (reading_progress_pct, is_finished, has_opened, last_read_epoch_ms) = match sdr_prog
            {
                Some(p) => (p.percent, p.is_finished, p.has_opened, p.last_read_epoch_ms),
                None => (None, false, false, None),
            };
            let (
                title,
                author,
                series,
                series_index,
                tags,
                publisher,
                description,
                pub_date,
                language,
                asin,
                cde_content_type,
                is_comic,
                direction,
                is_drm_protected,
                cover_jpeg,
            ) = match inspected {
                Some(meta) => (
                    meta.title
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(fallback_title),
                    meta.author.unwrap_or_default(),
                    meta.series.unwrap_or_default(),
                    meta.series_index.unwrap_or_default(),
                    meta.tags,
                    meta.publisher.unwrap_or_default(),
                    meta.description.unwrap_or_default(),
                    meta.pub_date.unwrap_or_default(),
                    meta.language.unwrap_or_default(),
                    meta.asin.filter(|s| !s.trim().is_empty()),
                    meta.cde_content_type,
                    meta.is_comic,
                    meta.direction,
                    meta.is_drm_protected,
                    meta.cover_jpeg,
                ),
                None => (
                    fallback_title,
                    String::new(),
                    String::new(),
                    String::new(),
                    Vec::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    None,
                    String::new(),
                    false,
                    String::new(),
                    false,
                    None,
                ),
            };
            out.push(RemoteBookEntry {
                handle,
                filename: name,
                size,
                relative_path,
                documents_path,
                in_kindle_thing,
                title,
                author,
                series,
                series_index,
                tags,
                publisher,
                description,
                pub_date,
                language,
                format,
                asin,
                cde_content_type,
                hash_prefix,
                is_comic,
                direction,
                is_drm_protected,
                reading_progress_pct,
                is_finished,
                has_opened,
                last_read_epoch_ms,
                has_sdr,
                cover_jpeg,
            });
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn collect_book_locations_recursive(
    session: &mut dyn DeviceSession,
    folder: u64,
    docs_prefix: &str,
    kt_prefix: Option<&str>,
    depth: usize,
    out: &mut Vec<RemoteBookLocation>,
    siblings_by_folder: &mut FxHashMap<u64, Vec<(u64, String, bool)>>,
) -> Result<()> {
    let entries = session.list_folder_entries(folder)?;
    let mut siblings = Vec::with_capacity(entries.len());
    for (handle, name, size, is_dir) in entries {
        if name.starts_with('.') {
            continue;
        }
        siblings.push((handle, name.clone(), is_dir));
        if is_dir {
            if is_ignored_documents_subdir(&name) {
                continue;
            }
            if depth < MAX_BOOK_TRAVERSAL_DEPTH {
                let next_docs = if docs_prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{docs_prefix}/{name}")
                };
                let next_kt_owned: Option<String> = match kt_prefix {
                    Some(prefix) => Some(if prefix.is_empty() {
                        name
                    } else {
                        format!("{prefix}/{name}")
                    }),
                    None if docs_prefix.is_empty()
                        && name.eq_ignore_ascii_case(REMOTE_SUBFOLDER) =>
                    {
                        Some(String::new())
                    }
                    None => None,
                };
                collect_book_locations_recursive(
                    session,
                    handle,
                    &next_docs,
                    next_kt_owned.as_deref(),
                    depth + 1,
                    out,
                    siblings_by_folder,
                )?;
            }
        } else {
            if name.eq_ignore_ascii_case("My Clippings.txt") || !is_kindle_book_filename(&name) {
                continue;
            }
            let documents_path = if docs_prefix.is_empty() {
                name.clone()
            } else {
                format!("{docs_prefix}/{name}")
            };
            let in_kindle_thing = kt_prefix.is_some();
            let relative_path = match kt_prefix {
                Some("") => name.clone(),
                Some(prefix) => format!("{prefix}/{name}"),
                None => documents_path.clone(),
            };
            out.push(RemoteBookLocation {
                parent_folder: folder,
                handle,
                filename: name,
                size,
                relative_path,
                documents_path,
                in_kindle_thing,
            });
        }
    }
    siblings_by_folder.insert(folder, siblings);
    Ok(())
}

fn is_kindle_book_filename(name: &str) -> bool {
    if name.starts_with('.') {
        return false;
    }
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "kfx" | "azw3" | "azw" | "azw4" | "mobi" | "prc" | "pdf" | "epub" | "txt"
            )
        })
}

fn copy_folder_recursive(
    session: &mut dyn DeviceSession,
    src_folder: u64,
    dst_folder: u64,
    depth: usize,
) -> Result<()> {
    if depth > 6 {
        return Ok(());
    }
    let children = session.list_folder_entries(src_folder)?;
    for (handle, name, _, is_dir) in children {
        if is_dir {
            if let Some(next_dst) = session.ensure_subfolder(dst_folder, &name)? {
                copy_folder_recursive(session, handle, next_dst, depth + 1)?;
            }
        } else {
            let bytes = session.download_object(handle)?;
            session.replace_bytes(dst_folder, &name, &bytes)?;
        }
    }
    Ok(())
}

fn delete_folder_recursive(session: &mut dyn DeviceSession, folder_handle: u64, depth: usize) {
    if depth <= 8
        && let Ok(children) = session.list_folder_entries(folder_handle)
    {
        for (ch_handle, _, _, is_dir) in children {
            if is_dir {
                delete_folder_recursive(session, ch_handle, depth + 1);
            } else {
                let _ = session.delete_object(ch_handle);
            }
        }
    }
    let _ = session.delete_object(folder_handle);
}

pub struct KindleDevice {
    session: Option<Box<dyn DeviceSession>>,
    name: String,
    serial: Option<String>,
    storage: Option<KindleStorageSummary>,
    detected_model: Option<KindleModel>,
    defer_sync: bool,
}

impl Default for KindleDevice {
    fn default() -> Self {
        Self::new()
    }
}

impl KindleDevice {
    pub fn new() -> Self {
        Self {
            session: None,
            name: "Kindle".into(),
            serial: None,
            storage: None,
            detected_model: None,
            defer_sync: false,
        }
    }

    #[cfg(test)]
    pub fn with_session(session: Box<dyn DeviceSession>, name: impl Into<String>) -> Self {
        let detected_model = session.detected_model();
        let serial = session.device_serial().map(str::to_owned);
        Self {
            session: Some(session),
            name: name.into(),
            serial,
            storage: None,
            detected_model,
            defer_sync: false,
        }
    }

    #[cfg(test)]
    pub fn is_connected(&self) -> bool {
        self.session.is_some()
    }

    #[allow(dead_code)]
    pub fn device_name(&self) -> &str {
        &self.name
    }

    #[allow(dead_code)]
    pub(crate) fn session_mut(&mut self) -> Result<&mut (dyn DeviceSession + 'static)> {
        self.session
            .as_deref_mut()
            .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))
    }

    /// Enable or disable deferred-sync mode for batch file replacements (e.g. `.sdr` restores).
    #[allow(dead_code)]
    pub fn set_defer_sync(&mut self, defer: bool) {
        self.defer_sync = defer;
        if let Some(session) = self.session.as_mut() {
            session.set_defer_sync(defer);
        }
    }

    /// Flush any deferred batch writes on the active session.
    #[allow(dead_code)]
    pub fn flush_writes(&mut self) -> Result<()> {
        if let Some(session) = self.session.as_mut() {
            session.flush_writes()?;
        }
        Ok(())
    }

    pub fn info(&self) -> DeviceInfoState {
        DeviceInfoState {
            connected: self.session.is_some(),
            name: self.name.clone(),
            serial: self.serial.clone(),
            free_bytes: self.storage.map(|s| s.free_bytes),
            total_bytes: self.storage.map(|s| s.total_bytes),
            detected_model: self.detected_model,
        }
    }

    pub fn is_session_alive(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.is_alive())
    }

    pub fn connect(&mut self) -> Result<DeviceInfoState> {
        if let Some(session) = self.session.as_mut() {
            if session.is_alive() {
                session.set_defer_sync(self.defer_sync);
                if let Ok(st) = session.storage_info() {
                    self.storage = st;
                }
                if self.detected_model.is_none() {
                    self.detected_model = session.detected_model();
                }
                if self.serial.is_none() {
                    self.serial = session.device_serial().map(str::to_owned);
                }
                return Ok(self.info());
            }
            let _ = self.disconnect();
        }

        let usb = UsbKindleSnapshot::capture();
        let mtp_present = usb.has_mtp();
        let ums_usb_present = usb.has_ums();
        let volumes = scan_mounted_kindle_volumes();
        let volumes_present = !volumes.is_empty();

        if mtp_present && (volumes_present || ums_usb_present) {
            bail!("Connect only the Kindle you want to copy to.");
        }

        let (mut session, name): (Box<dyn DeviceSession>, String) = if mtp_present {
            let (s, n) = UsbMtpSession::connect_with_known(&usb.mtp_vid_pids, usb.mtp_serial)?;
            (Box::new(s), n)
        } else if volumes_present || ums_usb_present {
            let (s, n) = UsbMassStorageSession::connect_with_snapshot(volumes, usb.ums_device)?;
            (Box::new(s), n)
        } else {
            // Fall back to MTP connect for standard error messaging
            let (s, n) = UsbMtpSession::connect_with_known(&usb.mtp_vid_pids, usb.mtp_serial)?;
            (Box::new(s), n)
        };

        session.set_defer_sync(self.defer_sync);
        self.storage = session.storage_info().ok().flatten();
        self.detected_model = session.detected_model();
        self.serial = session.device_serial().map(str::to_owned);
        self.session = Some(session);
        self.name = name;
        Ok(self.info())
    }

    pub fn disconnect(&mut self) -> Result<()> {
        self.storage = None;
        self.detected_model = None;
        self.serial = None;
        if let Some(mut session) = self.session.take() {
            session.close()?;
        }
        Ok(())
    }

    pub fn eject(&mut self) -> Result<()> {
        self.storage = None;
        self.detected_model = None;
        self.serial = None;
        if let Some(mut session) = self.session.take() {
            session.eject()?;
        } else {
            let volumes = scan_mounted_kindle_volumes();
            if volumes.len() == 1
                && let Ok(mut session) = UsbMassStorageSession::open(volumes[0].0.clone())
            {
                let _ = session.eject();
            }
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub fn refresh_storage(&mut self) -> Result<Option<KindleStorageSummary>> {
        self.connect()?;
        let st = self
            .session
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?
            .storage_info()?;
        self.storage = st;
        Ok(st)
    }

    /// List all books stored across `documents/` (both inside `Kindle Thing/` and elsewhere on
    /// the Kindle), skipping system dictionaries, `.sdr` sidecars, and `My Clippings.txt`.
    pub fn list_books(&mut self) -> Result<Vec<RemoteBookEntry>> {
        self.connect()?;
        let res = (|| -> Result<Vec<RemoteBookEntry>> {
            let session = self
                .session
                .as_deref_mut()
                .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
            session.begin_book_listing();
            let list_res = (|| -> Result<Vec<RemoteBookEntry>> {
                let mut books = Vec::new();
                if let Some(docs_folder) = session.documents_folder()? {
                    collect_books_recursive(session, docs_folder, "", None, 0, &mut books)?;
                } else {
                    let folder = session.ensure_kindle_thing_folder()?;
                    collect_books_recursive(
                        session,
                        folder,
                        REMOTE_SUBFOLDER,
                        Some(""),
                        0,
                        &mut books,
                    )?;
                }
                books.sort_by(|a, b| {
                    b.in_kindle_thing
                        .cmp(&a.in_kindle_thing)
                        .then_with(|| cmp_str_ci(&a.relative_path, &b.relative_path))
                });
                Ok(books)
            })();
            session.end_book_listing();
            list_res
        })();
        if res.is_err() {
            let _ = self.disconnect();
        }
        res
    }

    /// Delete one or more book files from `documents/` (matching `documents_path`, `relative_path`,
    /// or `filename`) along with any unshared sibling `.sdr` folder.
    pub fn delete_books(&mut self, targets: &[String]) -> Result<usize> {
        if targets.is_empty() {
            return Ok(0);
        }
        self.connect()?;
        let res = (|| -> Result<usize> {
            let session = self
                .session
                .as_deref_mut()
                .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
            let mut locations = Vec::new();
            let mut siblings_by_folder: FxHashMap<u64, Vec<(u64, String, bool)>> =
                FxHashMap::default();
            if let Some(docs_folder) = session.documents_folder()? {
                collect_book_locations_recursive(
                    session,
                    docs_folder,
                    "",
                    None,
                    0,
                    &mut locations,
                    &mut siblings_by_folder,
                )?;
            } else {
                let root_folder = session.ensure_kindle_thing_folder()?;
                collect_book_locations_recursive(
                    session,
                    root_folder,
                    REMOTE_SUBFOLDER,
                    Some(""),
                    0,
                    &mut locations,
                    &mut siblings_by_folder,
                )?;
            }

            let mut deleted_handles: FxHashSet<u64> = FxHashSet::default();
            let mut deleted_count = 0usize;
            for target in targets {
                let target_norm = target.replace('\\', "/");
                let target_trimmed = target_norm.trim_matches('/');
                let matched = locations
                    .iter()
                    .find(|loc| {
                        !deleted_handles.contains(&loc.handle)
                            && loc.documents_path.eq_ignore_ascii_case(target_trimmed)
                    })
                    .or_else(|| {
                        locations.iter().find(|loc| {
                            !deleted_handles.contains(&loc.handle)
                                && loc.relative_path.eq_ignore_ascii_case(target_trimmed)
                        })
                    })
                    .or_else(|| {
                        locations.iter().find(|loc| {
                            !deleted_handles.contains(&loc.handle)
                                && loc.filename.eq_ignore_ascii_case(target_trimmed)
                        })
                    });
                let Some(matched) = matched else {
                    if targets.len() == 1 {
                        bail!("Couldn't find '{target}' on your Kindle.");
                    }
                    continue;
                };
                let parent_folder = matched.parent_folder;
                let book_handle = matched.handle;
                let matched_filename = matched.filename.clone();
                session.delete_object(book_handle)?;
                deleted_handles.insert(book_handle);
                deleted_count += 1;

                let stem = Path::new(&matched_filename)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&matched_filename);
                let sdr_name = format!("{stem}.sdr");

                // Best-effort cleanup of matching .sdr sidecar folder using cached parent
                // siblings (updated in-place), ONLY if no other remaining book file in the
                // same folder shares the same stem (e.g., Book.kfx + Book.epub).
                if let Some(siblings) = siblings_by_folder.get_mut(&parent_folder) {
                    siblings.retain(|(h, _, _)| *h != book_handle);
                    let another_book_shares_stem = siblings.iter().any(|(_, name, is_dir)| {
                        !*is_dir
                            && !name.eq_ignore_ascii_case(&matched_filename)
                            && Path::new(name)
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .is_some_and(|s| s.eq_ignore_ascii_case(stem))
                            && is_kindle_book_filename(name)
                    });
                    if !another_book_shares_stem {
                        let sdr_handles: Vec<u64> = siblings
                            .iter()
                            .filter(|(_, name, is_dir)| {
                                *is_dir && name.eq_ignore_ascii_case(&sdr_name)
                            })
                            .map(|(h, _, _)| *h)
                            .collect();
                        if !sdr_handles.is_empty() {
                            siblings.retain(|(h, _, _)| !sdr_handles.contains(h));
                            for handle in sdr_handles {
                                delete_folder_recursive(session, handle, 0);
                            }
                        }
                    }
                }
            }
            self.storage = session.storage_info().ok().flatten();
            Ok(deleted_count)
        })();
        if res.is_err() {
            let _ = self.disconnect();
        }
        res
    }

    /// Delete a book file from `documents/` (matching `documents_path`, `relative_path`, or
    /// `filename`) along with its unshared sibling `.sdr` folder.
    pub fn delete_book(&mut self, target: &str) -> Result<()> {
        self.delete_books(&[target.to_owned()])?;
        Ok(())
    }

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

            let mut locations = Vec::new();
            let mut siblings_by_folder: FxHashMap<u64, Vec<(u64, String, bool)>> =
                FxHashMap::default();
            if let Some(docs_folder) = session.documents_folder()? {
                collect_book_locations_recursive(
                    session,
                    docs_folder,
                    "",
                    None,
                    0,
                    &mut locations,
                    &mut siblings_by_folder,
                )?;
            } else {
                let root_folder = session.ensure_kindle_thing_folder()?;
                collect_book_locations_recursive(
                    session,
                    root_folder,
                    REMOTE_SUBFOLDER,
                    Some(""),
                    0,
                    &mut locations,
                    &mut siblings_by_folder,
                )?;
            }

            let mut report = DeviceMetadataUpdateReport::default();
            let total = opts.targets.len();
            let mut processed_handles: FxHashSet<u64> = FxHashSet::default();
            let mut seq_num: u32 = opts.start_index.max(1);

            for (idx, target) in opts.targets.iter().enumerate() {
                let target_norm = target.replace('\\', "/");
                let target_trimmed = target_norm.trim_matches('/');
                let matched = locations
                    .iter()
                    .find(|loc| {
                        !processed_handles.contains(&loc.handle)
                            && loc.documents_path.eq_ignore_ascii_case(target_trimmed)
                    })
                    .or_else(|| {
                        locations.iter().find(|loc| {
                            !processed_handles.contains(&loc.handle)
                                && loc.relative_path.eq_ignore_ascii_case(target_trimmed)
                        })
                    })
                    .or_else(|| {
                        locations.iter().find(|loc| {
                            !processed_handles.contains(&loc.handle)
                                && loc.filename.eq_ignore_ascii_case(target_trimmed)
                        })
                    });
                let Some(matched) = matched else {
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

                let patched = match crate::engine::kfx::patch_kfx_metadata(&raw_bytes, &per_patch) {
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
                if per_patch.asin.is_some()
                    && !patched.meta.asin.trim().is_empty()
                    && let Ok(container) =
                        crate::engine::kfx::KfxContainer::deserialize(&patched.bytes)
                    && let Some((_, cov_bytes)) = container.extract_cover_bytes()
                    && let Some(norm_jpg) = normalize_cover_jpeg(cov_bytes)
                    && let Ok(Some(thumbs_folder)) = session.ensure_system_thumbnails_folder()
                {
                    let cde = if patched.meta.cde_content_type.eq_ignore_ascii_case("EBOK") {
                        "EBOK"
                    } else {
                        "PDOC"
                    };
                    let thumb_name = format!(
                        "thumbnail_{}_{}_portrait.jpg",
                        patched.meta.asin.trim(),
                        cde
                    );
                    let _ = session.replace_bytes(thumbs_folder, &thumb_name, &norm_jpg);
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
    /// books in a single device scan (used by one-click "Auto-group series").
    pub fn update_books_metadata_batch<F>(
        &mut self,
        patches: &[(String, crate::engine::kfx::KfxMetadataPatch)],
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
            let mut locations = Vec::new();
            let mut siblings_by_folder: FxHashMap<u64, Vec<(u64, String, bool)>> =
                FxHashMap::default();
            if let Some(docs_folder) = session.documents_folder()? {
                collect_book_locations_recursive(
                    session,
                    docs_folder,
                    "",
                    None,
                    0,
                    &mut locations,
                    &mut siblings_by_folder,
                )?;
            } else {
                let root_folder = session.ensure_kindle_thing_folder()?;
                collect_book_locations_recursive(
                    session,
                    root_folder,
                    REMOTE_SUBFOLDER,
                    Some(""),
                    0,
                    &mut locations,
                    &mut siblings_by_folder,
                )?;
            }

            let mut report = DeviceMetadataUpdateReport::default();
            let total = patches.len();
            let mut processed_handles: FxHashSet<u64> = FxHashSet::default();

            for (idx, (target, patch)) in patches.iter().enumerate() {
                let target_norm = target.replace('\\', "/");
                let target_trimmed = target_norm.trim_matches('/');
                let matched = locations
                    .iter()
                    .find(|loc| {
                        !processed_handles.contains(&loc.handle)
                            && loc.documents_path.eq_ignore_ascii_case(target_trimmed)
                    })
                    .or_else(|| {
                        locations.iter().find(|loc| {
                            !processed_handles.contains(&loc.handle)
                                && loc.relative_path.eq_ignore_ascii_case(target_trimmed)
                        })
                    })
                    .or_else(|| {
                        locations.iter().find(|loc| {
                            !processed_handles.contains(&loc.handle)
                                && loc.filename.eq_ignore_ascii_case(target_trimmed)
                        })
                    });
                let Some(matched) = matched else {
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
                let patched = match crate::engine::kfx::patch_kfx_metadata(&raw_bytes, patch) {
                    Ok(p) => p,
                    Err(err) => {
                        report.skipped += 1;
                        report.errors.push(format!("{}: {err}", matched.filename));
                        continue;
                    }
                };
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
                // (e.g. PDOC -> EBOK upgrades need `thumbnail_<ASIN>_EBOK_portrait.jpg`).
                if patch.asin.is_some()
                    && !patched.meta.asin.trim().is_empty()
                    && let Ok(container) =
                        crate::engine::kfx::KfxContainer::deserialize(&patched.bytes)
                    && let Some((_, cov_bytes)) = container.extract_cover_bytes()
                    && let Ok(Some(thumbs_folder)) = session.ensure_system_thumbnails_folder()
                {
                    let thumb_jpg =
                        crate::engine::sidecars::generate_kindle_cover_thumbnail(&cov_bytes)
                            .ok()
                            .or_else(|| normalize_cover_jpeg(cov_bytes));
                    if let Some(thumb_jpg) = thumb_jpg {
                        let cde = if patched.meta.cde_content_type.eq_ignore_ascii_case("EBOK") {
                            "EBOK"
                        } else {
                            "PDOC"
                        };
                        let thumb_name = crate::engine::sidecars::kindle_thumbnail_filename(
                            patched.meta.asin.trim(),
                            cde,
                        );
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

    /// Replace the embedded cover inside a DRM-free `.kfx` file on the connected Kindle in-place
    /// (preserving comic page 0 and `.sdr` reading progress) AND overwrite Kindle's lockscreen
    /// thumbnail in `system/thumbnails/`. Returns `(ui_cover_jpeg, updated_meta)`.
    pub fn swap_book_cover_in_place(
        &mut self,
        target: &str,
        cover_bytes: &[u8],
    ) -> Result<(Vec<u8>, crate::engine::kfx::KfxBookMetadata)> {
        if cover_bytes.is_empty() {
            bail!("Cover image is empty.");
        }
        self.connect()?;
        let res = (|| -> Result<(Vec<u8>, crate::engine::kfx::KfxBookMetadata)> {
            let session = self
                .session
                .as_deref_mut()
                .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
            let mut locations = Vec::new();
            let mut siblings_by_folder: FxHashMap<u64, Vec<(u64, String, bool)>> =
                FxHashMap::default();
            if let Some(docs_folder) = session.documents_folder()? {
                collect_book_locations_recursive(
                    session,
                    docs_folder,
                    "",
                    None,
                    0,
                    &mut locations,
                    &mut siblings_by_folder,
                )?;
            } else {
                let root_folder = session.ensure_kindle_thing_folder()?;
                collect_book_locations_recursive(
                    session,
                    root_folder,
                    REMOTE_SUBFOLDER,
                    Some(""),
                    0,
                    &mut locations,
                    &mut siblings_by_folder,
                )?;
            }

            let target_norm = target.replace('\\', "/");
            let target_trimmed = target_norm.trim_matches('/');
            let matched = locations
                .iter()
                .find(|loc| loc.documents_path.eq_ignore_ascii_case(target_trimmed))
                .or_else(|| {
                    locations
                        .iter()
                        .find(|loc| loc.relative_path.eq_ignore_ascii_case(target_trimmed))
                })
                .or_else(|| {
                    locations
                        .iter()
                        .find(|loc| loc.filename.eq_ignore_ascii_case(target_trimmed))
                })
                .ok_or_else(|| anyhow::anyhow!("Couldn't find '{target}' on your Kindle."))?;

            let is_kfx = Path::new(&matched.filename)
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("kfx"));
            if !is_kfx {
                bail!("In-place cover swapping supports DRM-free KFX books.");
            }

            let raw_bytes = session
                .download_object(matched.handle)
                .with_context(|| format!("Couldn't read '{}' from Kindle.", matched.filename))?;
            let patched = crate::engine::kfx::patch_kfx_cover(&raw_bytes, cover_bytes)?;
            session
                .replace_bytes(matched.parent_folder, &matched.filename, &patched.bytes)
                .with_context(|| format!("Couldn't save '{}' to Kindle.", matched.filename))?;

            // Unconditionally overwrite Kindle lockscreen cover thumbnail in system/thumbnails/.
            let asin_trimmed = patched.meta.asin.trim();
            if !asin_trimmed.is_empty()
                && let Ok(Some(thumbs_folder)) = session.ensure_system_thumbnails_folder()
            {
                let cde = if patched.meta.cde_content_type.eq_ignore_ascii_case("EBOK") {
                    "EBOK"
                } else {
                    "PDOC"
                };
                let thumb_name =
                    crate::engine::sidecars::kindle_thumbnail_filename(asin_trimmed, cde);
                let thumb_jpg = crate::engine::sidecars::generate_kindle_cover_thumbnail(
                    &patched.normalized_cover_jpeg,
                )
                .unwrap_or_else(|_| patched.normalized_cover_jpeg.clone());
                let _ = session.replace_bytes(thumbs_folder, &thumb_name, &thumb_jpg);
            }

            let _ = session.flush_writes();
            self.storage = session.storage_info().ok().flatten();
            let ui_cover = normalize_cover_jpeg(patched.normalized_cover_jpeg.clone())
                .unwrap_or(patched.normalized_cover_jpeg);
            Ok((ui_cover, patched.meta))
        })();
        if res.is_err() {
            let _ = self.disconnect();
        }
        res
    }

    /// Download one or more books from the connected Kindle into `dest_dir` for reprocessing in
    /// Kindle Thing. DRM-free fixed-layout comic `.kfx` files are extracted losslessly into `.cbz`
    /// archives (reconstructing HDV tiles if present); `.epub`, `.pdf`, `.azw3`, `.mobi`, `.txt`
    /// are saved directly.
    pub fn download_books_for_reprocess<F>(
        &mut self,
        targets: &[String],
        dest_dir: &Path,
        mut on_progress: F,
    ) -> Result<(Vec<PulledDeviceBook>, Vec<String>)>
    where
        F: FnMut(usize, usize, &str),
    {
        if targets.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        fs::create_dir_all(dest_dir)?;
        self.connect()?;
        let res = (|| -> Result<(Vec<PulledDeviceBook>, Vec<String>)> {
            let session = self
                .session
                .as_deref_mut()
                .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
            session.begin_book_listing();
            let pull_res = (|| -> Result<(Vec<PulledDeviceBook>, Vec<String>)> {
                let mut locations = Vec::new();
                let mut siblings_by_folder: FxHashMap<u64, Vec<(u64, String, bool)>> =
                    FxHashMap::default();
                if let Some(docs_folder) = session.documents_folder()? {
                    collect_book_locations_recursive(
                        session,
                        docs_folder,
                        "",
                        None,
                        0,
                        &mut locations,
                        &mut siblings_by_folder,
                    )?;
                } else {
                    let root_folder = session.ensure_kindle_thing_folder()?;
                    collect_book_locations_recursive(
                        session,
                        root_folder,
                        REMOTE_SUBFOLDER,
                        Some(""),
                        0,
                        &mut locations,
                        &mut siblings_by_folder,
                    )?;
                }

                let mut pulled = Vec::new();
                let mut errors = Vec::new();
                let mut seen: FxHashSet<u64> = FxHashSet::default();
                let total = targets.len();

                for (idx, target) in targets.iter().enumerate() {
                    let target_norm = target.replace('\\', "/");
                    let target_trimmed = target_norm.trim_matches('/');
                    let matched = locations
                        .iter()
                        .find(|loc| {
                            !seen.contains(&loc.handle)
                                && loc.documents_path.eq_ignore_ascii_case(target_trimmed)
                        })
                        .or_else(|| {
                            locations.iter().find(|loc| {
                                !seen.contains(&loc.handle)
                                    && loc.relative_path.eq_ignore_ascii_case(target_trimmed)
                            })
                        })
                        .or_else(|| {
                            locations.iter().find(|loc| {
                                !seen.contains(&loc.handle)
                                    && loc.filename.eq_ignore_ascii_case(target_trimmed)
                            })
                        });
                    let Some(matched) = matched else {
                        errors.push(format!("Couldn't find '{target}' on Kindle."));
                        continue;
                    };
                    seen.insert(matched.handle);
                    on_progress(idx + 1, total, &matched.filename);

                    let inspected = session.inspect_remote_book(
                        matched.handle,
                        &matched.filename,
                        matched.size,
                    );
                    if inspected.as_ref().is_some_and(|m| m.is_drm_protected) {
                        errors.push(format!(
                            "{}: DRM-protected Amazon store books cannot be reprocessed.",
                            matched.filename
                        ));
                        continue;
                    }

                    let ext = Path::new(&matched.filename)
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(str::to_ascii_lowercase)
                        .unwrap_or_default();
                    let bytes = match session.download_object(matched.handle) {
                        Ok(b) => b,
                        Err(err) => {
                            errors.push(format!(
                                "{}: couldn't download from Kindle ({err}).",
                                matched.filename
                            ));
                            continue;
                        }
                    };

                    let clean_stem = sanitize_slug(&clean_title_from_filename(&matched.filename));
                    let unique = &uuid::Uuid::new_v4().simple().to_string()[..8];

                    let (local_path, mut entry_meta) = if ext == "kfx" {
                        let cbz_path = dest_dir.join(format!("{clean_stem}-{unique}.cbz"));
                        match crate::engine::kfx::extract_kfx_comic_to_cbz(&bytes, &cbz_path) {
                            Ok(extracted) => {
                                let kfx_m = extracted.meta;
                                let meta = RemoteBookEntry {
                                    handle: matched.handle,
                                    filename: matched.filename.clone(),
                                    size: matched.size,
                                    relative_path: matched.relative_path.clone(),
                                    documents_path: matched.documents_path.clone(),
                                    in_kindle_thing: matched.in_kindle_thing,
                                    title: if kfx_m.title.trim().is_empty() {
                                        clean_title_from_filename(&matched.filename)
                                    } else {
                                        kfx_m.title
                                    },
                                    author: kfx_m.authors.join("; "),
                                    series: kfx_m.series,
                                    series_index: kfx_m.series_index,
                                    tags: kfx_m.tags,
                                    publisher: kfx_m.publisher,
                                    description: kfx_m.description,
                                    pub_date: kfx_m.pub_date,
                                    language: kfx_m.language,
                                    format: "KFX".into(),
                                    asin: (!kfx_m.asin.trim().is_empty()).then_some(kfx_m.asin),
                                    cde_content_type: kfx_m.cde_content_type,
                                    hash_prefix: parse_hash_prefix_from_filename(&matched.filename),
                                    is_comic: true,
                                    direction: if kfx_m.direction.is_empty() {
                                        "ltr".into()
                                    } else {
                                        kfx_m.direction
                                    },
                                    is_drm_protected: false,
                                    reading_progress_pct: None,
                                    is_finished: false,
                                    has_opened: false,
                                    last_read_epoch_ms: None,
                                    has_sdr: false,
                                    cover_jpeg: None,
                                };
                                (cbz_path, meta)
                            }
                            Err(err) => {
                                let msg = err.to_string();
                                if msg.contains("reflowable") {
                                    errors.push(format!(
                                        "{}: reflowable KFX metadata can be edited in-place; full reprocessing is available for KFX comics, EPUB, PDF, AZW3, and MOBI.",
                                        matched.filename
                                    ));
                                } else {
                                    errors.push(format!("{}: {msg}", matched.filename));
                                }
                                continue;
                            }
                        }
                    } else if matches!(
                        ext.as_str(),
                        "epub" | "pdf" | "azw3" | "mobi" | "azw" | "prc" | "txt"
                    ) {
                        let out_path = dest_dir.join(format!("{clean_stem}-{unique}.{ext}"));
                        if let Err(err) = fs::write(&out_path, &bytes) {
                            errors.push(format!(
                                "{}: couldn't save locally ({err}).",
                                matched.filename
                            ));
                            continue;
                        }
                        let meta = RemoteBookEntry {
                            handle: matched.handle,
                            filename: matched.filename.clone(),
                            size: matched.size,
                            relative_path: matched.relative_path.clone(),
                            documents_path: matched.documents_path.clone(),
                            in_kindle_thing: matched.in_kindle_thing,
                            title: inspected
                                .as_ref()
                                .and_then(|m| m.title.clone())
                                .unwrap_or_else(|| clean_title_from_filename(&matched.filename)),
                            author: inspected
                                .as_ref()
                                .and_then(|m| m.author.clone())
                                .unwrap_or_default(),
                            series: inspected
                                .as_ref()
                                .and_then(|m| m.series.clone())
                                .unwrap_or_default(),
                            series_index: inspected
                                .as_ref()
                                .and_then(|m| m.series_index.clone())
                                .unwrap_or_default(),
                            tags: inspected
                                .as_ref()
                                .map(|m| m.tags.clone())
                                .unwrap_or_default(),
                            publisher: inspected
                                .as_ref()
                                .and_then(|m| m.publisher.clone())
                                .unwrap_or_default(),
                            description: inspected
                                .as_ref()
                                .and_then(|m| m.description.clone())
                                .unwrap_or_default(),
                            pub_date: inspected
                                .as_ref()
                                .and_then(|m| m.pub_date.clone())
                                .unwrap_or_default(),
                            language: inspected
                                .as_ref()
                                .and_then(|m| m.language.clone())
                                .unwrap_or_default(),
                            format: ext.to_ascii_uppercase(),
                            asin: inspected.as_ref().and_then(|m| m.asin.clone()),
                            cde_content_type: inspected
                                .as_ref()
                                .map(|m| m.cde_content_type.clone())
                                .unwrap_or_default(),
                            hash_prefix: parse_hash_prefix_from_filename(&matched.filename),
                            is_comic: false,
                            direction: "ltr".into(),
                            is_drm_protected: false,
                            reading_progress_pct: None,
                            is_finished: false,
                            has_opened: false,
                            last_read_epoch_ms: None,
                            has_sdr: false,
                            cover_jpeg: None,
                        };
                        (out_path, meta)
                    } else {
                        errors.push(format!(
                            "{}: unsupported format for reprocessing.",
                            matched.filename
                        ));
                        continue;
                    };

                    if let Some(ref insp) = inspected
                        && entry_meta.cover_jpeg.is_none()
                    {
                        entry_meta.cover_jpeg = insp.cover_jpeg.clone();
                    }
                    pulled.push(PulledDeviceBook {
                        local_path,
                        origin_documents_path: matched.documents_path.clone(),
                        meta: entry_meta,
                    });
                }

                Ok((pulled, errors))
            })();
            session.end_book_listing();
            pull_res
        })();
        if res.is_err() {
            let _ = self.disconnect();
        }
        res
    }

    /// Install custom `.ttf` or `.otf` reading fonts into the Kindle's root `fonts/` folder.
    pub fn install_fonts(&mut self, font_paths: &[std::path::PathBuf]) -> Result<usize> {
        if font_paths.is_empty() {
            return Ok(0);
        }
        self.connect()?;
        let res = (|| -> Result<usize> {
            let session = self
                .session
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
            let Some(fonts_folder) = session.ensure_root_folder("fonts")? else {
                bail!("Couldn't access or create the Kindle fonts/ folder.");
            };

            let mut installed = 0usize;
            for path in font_paths {
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_default();
                if ext != "ttf" && ext != "otf" {
                    continue;
                }
                let raw_head = {
                    let mut f = File::open(path)
                        .with_context(|| format!("Couldn't read font {}", path.display()))?;
                    let mut head = [0u8; 4];
                    if f.read_exact(&mut head).is_err() {
                        continue;
                    }
                    head
                };
                // Verify TTF (\x00\x01\x00\x00 / "true") or OTF ("OTTO") magic header
                if !matches!(&raw_head, b"\x00\x01\x00\x00" | b"OTTO" | b"true") {
                    continue;
                }
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let size = fs::metadata(path)?.len();
                if size == 0 || size > 64 * 1024 * 1024 {
                    continue;
                }
                if session.find_file(fonts_folder, fname)?.is_some() {
                    continue;
                }
                let mut noop = |_, _| {};
                session.put_file(fonts_folder, fname, path, size, &mut noop)?;
                installed += 1;
            }
            self.storage = session.storage_info().ok().flatten();
            Ok(installed)
        })();
        if res.is_err() {
            let _ = self.disconnect();
        }
        res
    }

    /// Read `documents/My Clippings.txt` from the connected Kindle.
    pub fn read_clippings_text(&mut self) -> Result<Option<String>> {
        self.connect()?;
        let res = (|| -> Result<Option<String>> {
            let session = self
                .session
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
            let Some(bytes) = session.download_documents_file("My Clippings.txt")? else {
                return Ok(None);
            };
            Ok(Some(crate::engine::doc_formats::decode_text_bytes(&bytes)))
        })();
        if res.is_err() {
            let _ = self.disconnect();
        }
        res
    }

    /// Read `system/vocabulary/vocab.db` and optional `vocab.db-wal` from the connected Kindle.
    #[allow(clippy::type_complexity)]
    pub fn read_vocab_db_with_wal(&mut self) -> Result<Option<(Vec<u8>, Option<Vec<u8>>)>> {
        self.connect()?;
        let res = (|| -> Result<_> {
            let session = self
                .session
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
            let Some(db) = session.download_system_file(&["vocabulary", "vocab.db"])? else {
                return Ok(None);
            };
            let wal = session
                .download_system_file(&["vocabulary", "vocab.db-wal"])
                .ok()
                .flatten();
            Ok(Some((db, wal)))
        })();
        if res.is_err() {
            let _ = self.disconnect();
        }
        res
    }

    /// Read `system/vocabulary/vocab.db` from the connected Kindle.
    #[allow(dead_code)]
    pub fn read_vocab_db_bytes(&mut self) -> Result<Option<Vec<u8>>> {
        Ok(self.read_vocab_db_with_wal()?.map(|(db, _)| db))
    }

    #[cfg(test)]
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

    #[allow(dead_code)]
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
        let need_upload = if replace_in_place {
            if let Some(old_same) = existing_handle {
                let reclaimed = session.get_file_size(old_same).unwrap_or(0);
                if let Ok(Some(st)) = session.storage_info()
                    && st.free_bytes.saturating_add(reclaimed)
                        < expected_size.saturating_add(64 * 1024)
                {
                    bail!("Not enough free space on your Kindle to replace '{filename}'.");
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
            // If we reprocessed e.g. `.azw3` / `.epub` -> `.kfx`, remove the old source file now
            // that the new `.kfx` is verified on the Kindle (leaving its `.sdr` intact!).
            if let Some(old_diff_handle) = replace_old_handle {
                let _ = session.delete_object(old_diff_handle);
            }
        }

        // Best-effort upload of generated Kindle sidecars (lockscreen cover thumbnail + .sdr X-Ray / Word Wise)
        if !is_cancelled(options.cancel)
            && let Some(sidecars_dir) = output.parent().map(|p| p.join("sidecars"))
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
                            && let Ok(klld_bytes) =
                                crate::engine::sidecars::build_wordwise_dictionary_klld(dict_id)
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

fn fit_remote_cover_dimensions(w: u32, h: u32) -> Option<(u32, u32)> {
    if w == 0 || h == 0 || (w <= MAX_REMOTE_COVER_WIDTH && h <= MAX_REMOTE_COVER_HEIGHT) {
        return None;
    }
    let scale =
        (MAX_REMOTE_COVER_WIDTH as f64 / w as f64).min(MAX_REMOTE_COVER_HEIGHT as f64 / h as f64);
    let dst_w = ((w as f64 * scale).round() as u32).clamp(1, MAX_REMOTE_COVER_WIDTH);
    let dst_h = ((h as f64 * scale).round() as u32).clamp(1, MAX_REMOTE_COVER_HEIGHT);
    Some((dst_w, dst_h))
}

fn normalize_cover_jpeg(bytes: Vec<u8>) -> Option<Vec<u8>> {
    if bytes.is_empty() || bytes.len() > MAX_REMOTE_COVER_BYTES {
        return None;
    }
    let is_jpeg = bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF;
    if is_jpeg {
        let dims =
            image::ImageReader::with_format(std::io::Cursor::new(&bytes), image::ImageFormat::Jpeg)
                .into_dimensions()
                .ok();
        let Some((w, h)) = dims else {
            // Preserve minimal/stub JPEG headers that aren't full decodable bitstreams.
            return Some(bytes);
        };
        let Some((dst_w, dst_h)) = fit_remote_cover_dimensions(w, h) else {
            return Some(bytes);
        };
        if (w as u64).saturating_mul(h as u64) > MAX_REMOTE_COVER_PIXELS {
            return Some(bytes);
        }
        let Ok(img) = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg) else {
            return Some(bytes);
        };
        let rgb = img.to_rgb8();
        let resized = crate::engine::filters::resize_rgb_fast(
            &rgb,
            dst_w,
            dst_h,
            pic_scale::ResamplingFunction::CatmullRom,
        );
        return crate::engine::images::encode_opaque_jpeg_rgb(&resized, 82)
            .ok()
            .or(Some(bytes));
    }

    let img = image::load_from_memory(&bytes).ok()?;
    let mut rgb = img.to_rgb8();
    if let Some((dst_w, dst_h)) = fit_remote_cover_dimensions(rgb.width(), rgb.height()) {
        rgb = crate::engine::filters::resize_rgb_fast(
            &rgb,
            dst_w,
            dst_h,
            pic_scale::ResamplingFunction::CatmullRom,
        );
    }
    crate::engine::images::encode_opaque_jpeg_rgb(&rgb, 82).ok()
}

fn resolve_zip_relative_path(base_file: &str, href: &str) -> String {
    let without_frag = href.split(['#', '?']).next().unwrap_or(href);
    let decoded = crate::engine::books::percent_decode(without_frag);
    let mut parts: Vec<&str> = Vec::new();
    if !decoded.starts_with('/')
        && let Some((dir, _)) = base_file.rsplit_once('/')
    {
        for seg in dir.split('/') {
            if !seg.is_empty() && seg != "." {
                parts.push(seg);
            }
        }
    }
    for seg in decoded.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn read_zip_string_capped(
    archive: &mut zip::ZipArchive<File>,
    name: &str,
    limit: u64,
) -> Option<String> {
    let entry = archive.by_name(name).ok()?;
    let mut out = String::new();
    entry.take(limit).read_to_string(&mut out).ok()?;
    Some(out)
}

fn read_zip_bytes_capped(
    archive: &mut zip::ZipArchive<File>,
    name: &str,
    limit: u64,
) -> Option<Vec<u8>> {
    let entry = archive.by_name(name).ok()?;
    if entry.size() > limit {
        return None;
    }
    let mut out = Vec::new();
    entry.take(limit + 1).read_to_end(&mut out).ok()?;
    if out.len() as u64 > limit {
        return None;
    }
    Some(out)
}

fn inspect_epub_quick(path: &Path) -> Option<RemoteBookMeta> {
    let file = File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let container_xml = read_zip_string_capped(&mut archive, "META-INF/container.xml", 64 * 1024)?;
    let container_doc = roxmltree::Document::parse(&container_xml).ok()?;
    let opf_path = container_doc
        .descendants()
        .find(|n| n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))?
        .to_owned();
    let opf_xml = read_zip_string_capped(&mut archive, &opf_path, 2 * 1024 * 1024)?;
    let opf_doc = roxmltree::Document::parse(&opf_xml).ok()?;

    let mut title: Option<String> = None;
    let mut authors: Vec<String> = Vec::new();
    let mut asin: Option<String> = None;
    let mut asin_explicit = false;
    let mut meta_cover_id: Option<String> = None;

    if let Some(meta_node) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "metadata")
    {
        for child in meta_node.children().filter(|n| n.is_element()) {
            match child.tag_name().name() {
                "title" if title.is_none() => {
                    if let Some(t) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        title = Some(t.to_owned());
                    }
                }
                "creator" => {
                    if let Some(a) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        authors.push(a.to_owned());
                    }
                }
                "identifier" => {
                    if let Some(raw_id) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        let scheme = child
                            .attributes()
                            .find(|a| a.name() == "scheme")
                            .map(|a| a.value().to_ascii_lowercase())
                            .unwrap_or_default();
                        let id_attr = child
                            .attribute("id")
                            .map(str::to_ascii_lowercase)
                            .unwrap_or_default();
                        let raw_lower = raw_id.to_ascii_lowercase();
                        let explicit_asin = scheme.contains("asin")
                            || scheme.contains("amazon")
                            || id_attr.contains("asin")
                            || raw_lower.starts_with("amazon:")
                            || raw_lower.starts_with("mobi-asin:")
                            || raw_lower.starts_with("asin:");
                        if let Some(found) = crate::engine::metadata::normalize_asin(raw_id)
                            && (asin.is_none() || (explicit_asin && !asin_explicit))
                        {
                            asin = Some(found);
                            asin_explicit = explicit_asin;
                        }
                    }
                }
                "meta" => {
                    if child.attribute("name") == Some("cover")
                        && let Some(c) = child.attribute("content")
                    {
                        meta_cover_id = Some(c.to_owned());
                    }
                }
                _ => {}
            }
        }
    }

    let mut cover_href: Option<String> = None;
    let mut id_href: Option<String> = None;
    if let Some(manifest) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "manifest")
    {
        for item in manifest
            .children()
            .filter(|n| n.tag_name().name() == "item")
        {
            let Some(href) = item.attribute("href") else {
                continue;
            };
            if item
                .attribute("properties")
                .is_some_and(|p| p.split_whitespace().any(|tok| tok == "cover-image"))
            {
                cover_href = Some(href.to_owned());
                break;
            }
            if id_href.is_none()
                && let Some(cid) = meta_cover_id.as_deref()
                && item.attribute("id") == Some(cid)
            {
                id_href = Some(href.to_owned());
            }
        }
    }

    let cover_jpeg = cover_href.or(id_href).and_then(|href| {
        let resolved = resolve_zip_relative_path(&opf_path, &href);
        read_zip_bytes_capped(&mut archive, &resolved, MAX_REMOTE_COVER_BYTES as u64)
            .and_then(normalize_cover_jpeg)
    });

    let author = (!authors.is_empty()).then(|| authors.join(", "));
    Some(RemoteBookMeta {
        title,
        author,
        asin,
        cover_jpeg,
        ..Default::default()
    })
}

fn format_transfer_progress(verb: &str, done: u64, total: u64, started: Instant) -> String {
    let bytes_text = if total >= 1_048_576 {
        format!(
            "{:.1} / {:.1} MB",
            done as f64 / 1_048_576.0,
            total as f64 / 1_048_576.0
        )
    } else if total >= 1024 {
        format!(
            "{:.0} / {:.0} KB",
            done as f64 / 1024.0,
            total as f64 / 1024.0
        )
    } else {
        format!("{done} / {total} B")
    };
    let elapsed = started.elapsed().as_secs_f64();
    if elapsed >= 0.25 && done >= 256 * 1024 {
        let mb_per_sec = (done as f64 / 1_048_576.0) / elapsed;
        format!("{verb} · {bytes_text} ({mb_per_sec:.1} MB/s)")
    } else {
        format!("{verb} · {bytes_text}")
    }
}

fn cmp_str_ci(a: &str, b: &str) -> std::cmp::Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut ai = 0usize;
    let mut bi = 0usize;
    loop {
        match (ai < ab.len(), bi < bb.len()) {
            (false, false) => return a.cmp(b),
            (false, true) => return std::cmp::Ordering::Less,
            (true, false) => return std::cmp::Ordering::Greater,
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
            let a_num = ab[a_start..ai]
                .iter()
                .position(|&c| c != b'0')
                .map_or(&ab[ai..ai], |p| &ab[a_start + p..ai]);
            let b_num = bb[b_start..bi]
                .iter()
                .position(|&c| c != b'0')
                .map_or(&bb[bi..bi], |p| &bb[b_start + p..bi]);
            let ord = a_num.len().cmp(&b_num.len()).then_with(|| a_num.cmp(b_num));
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
            let len_ord = (ai - a_start).cmp(&(bi - b_start));
            if len_ord != std::cmp::Ordering::Equal {
                return len_ord;
            }
            continue;
        }
        let ca = a[ai..].chars().next().unwrap();
        let cb = b[bi..].chars().next().unwrap();
        ai += ca.len_utf8();
        bi += cb.len_utf8();
        let ord = ca.to_lowercase().cmp(cb.to_lowercase());
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
}

fn sanitize_slug(title: &str) -> String {
    let filtered: String = title
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '_' | ' ' | '.' | '-'))
        .collect();
    let trimmed = filtered.trim_matches(|c| c == ' ' || c == '.');
    let truncated: String = trimmed.chars().take(80).collect();
    let final_slug = truncated.trim_matches(|c| c == ' ' || c == '.');
    if final_slug.is_empty() {
        "Book".into()
    } else if is_windows_reserved_name(final_slug) {
        format!("{final_slug}_")
    } else {
        final_slug.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn make_mock_kindle_vol(label: &str, version_txt: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("kt-device-test-{label}-{}", uuid::Uuid::new_v4()));
        let vol = root.join("Kindle");
        fs::create_dir_all(vol.join("documents")).unwrap();
        fs::create_dir_all(vol.join("system/thumbnails")).unwrap();
        fs::write(vol.join("system/version.txt"), version_txt).unwrap();
        vol
    }

    fn write_minimal_epub(path: &Path, title: &str, author: &str, asin: &str) {
        let file = File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("META-INF/container.xml", stored).unwrap();
        zip.write_all(
            br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
        )
        .unwrap();
        zip.start_file("OEBPS/content.opf", stored).unwrap();
        let opf = format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
    <dc:title>{title}</dc:title>
    <dc:creator>{author}</dc:creator>
    <dc:identifier opf:scheme="AMAZON">{asin}</dc:identifier>
  </metadata>
  <manifest/>
</package>"#
        );
        zip.write_all(opf.as_bytes()).unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn parses_hash_prefix_clean_title_and_format_from_filenames() {
        assert_eq!(
            parse_hash_prefix_from_filename("Dune-abcdef0123456789.kfx"),
            Some("abcdef0123456789".into())
        );
        assert_eq!(
            parse_hash_prefix_from_filename("Frank Herbert/Dune-ABCDEF0123456789.kfx"),
            Some("abcdef0123456789".into())
        );
        assert_eq!(parse_hash_prefix_from_filename("Catch-22.epub"), None);
        assert_eq!(parse_hash_prefix_from_filename("Book-12345678.kfx"), None);
        assert_eq!(
            parse_hash_prefix_from_filename("Book-zzzzzzzzzzzzzzzz.kfx"),
            None
        );
        assert_eq!(
            clean_title_from_filename("Dune-abcdef0123456789.kfx"),
            "Dune"
        );
        assert_eq!(clean_title_from_filename("Catch-22.epub"), "Catch-22");
        assert_eq!(format_from_filename("Dune-abcdef0123456789.kfx"), "KFX");
        assert_eq!(format_from_filename("book.azw3"), "AZW3");
    }

    #[test]
    fn ums_detects_kindle_model_from_version_txt() {
        let vol = make_mock_kindle_vol("model", "Kindle Colorsoft 5.18.1 (123456)\n");
        let root = vol.parent().unwrap().to_path_buf();
        let session = UsbMassStorageSession::open(vol).unwrap();
        let dev = KindleDevice::with_session(Box::new(session), "Kindle");
        assert_eq!(dev.info().detected_model, Some(KindleModel::Colorsoft));
        assert_eq!(dev.device_name(), "Kindle");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn copy_with_options_subfolders_inspect_metadata_and_nested_delete() {
        let vol = make_mock_kindle_vol("nested", "Kindle Scribe 5.17.3\n");
        let root = vol.parent().unwrap().to_path_buf();
        let thumb_bytes = b"\xff\xd8\xff\xe0dummythumbjpg";
        fs::write(
            vol.join("system/thumbnails/thumbnail_B00DUNE999_EBOK_portrait.jpg"),
            thumb_bytes,
        )
        .unwrap();

        let local_dir = root.join("local");
        fs::create_dir_all(local_dir.join("sidecars")).unwrap();
        let epub_src = local_dir.join("dune.epub");
        write_minimal_epub(&epub_src, "Dune", "Frank Herbert", "B00DUNE999");
        let epub_size = fs::metadata(&epub_src).unwrap().len();
        fs::write(
            local_dir.join("sidecars/XRAY.entities.B00DUNE999.asc"),
            b"xray-data",
        )
        .unwrap();

        let second_src = local_dir.join("akira.pdf");
        fs::write(&second_src, b"%PDF-1.4 dummy").unwrap();
        let second_size = fs::metadata(&second_src).unwrap().len();

        let session = UsbMassStorageSession::open(vol.clone()).unwrap();
        let mut dev = KindleDevice::with_session(Box::new(session), "Kindle Scribe");
        assert_eq!(dev.info().detected_model, Some(KindleModel::Scribe));

        let receipt = dev
            .copy_with_options(
                &epub_src,
                "0123456789abcdef9999",
                epub_size,
                "Dune",
                CopyOptions {
                    folder_layout: DeviceFolderLayout::ByAuthorSeries,
                    author: "Frank Herbert",
                    series: "Dune Chronicles",
                    cancel: None,
                    replace_documents_path: None,
                },
                |_, _, _| {},
            )
            .unwrap();
        assert_eq!(
            receipt.path,
            vec![
                "documents",
                "Kindle Thing",
                "Frank Herbert",
                "Dune Chronicles",
                "Dune-0123456789abcdef.epub",
            ]
        );
        assert!(
            vol.join("documents/Kindle Thing/Frank Herbert/Dune Chronicles/Dune-0123456789abcdef.sdr/XRAY.entities.B00DUNE999.asc")
                .is_file()
        );

        let receipt2 = dev
            .copy_with_options(
                &second_src,
                "fedcba9876543210aaaa",
                second_size,
                "Akira",
                CopyOptions {
                    folder_layout: DeviceFolderLayout::ByAuthor,
                    author: "Katsuhiro Otomo",
                    series: "",
                    cancel: None,
                    replace_documents_path: None,
                },
                |_, _, _| {},
            )
            .unwrap();
        assert_eq!(
            receipt2.path,
            vec![
                "documents",
                "Kindle Thing",
                "Katsuhiro Otomo",
                "Akira-fedcba9876543210.pdf",
            ]
        );

        let books = dev.list_books().unwrap();
        assert_eq!(books.len(), 2);

        let dune = books
            .iter()
            .find(|b| b.filename == "Dune-0123456789abcdef.epub")
            .unwrap();
        assert_eq!(
            dune.relative_path,
            "Frank Herbert/Dune Chronicles/Dune-0123456789abcdef.epub"
        );
        assert_eq!(dune.title, "Dune");
        assert_eq!(dune.author, "Frank Herbert");
        assert_eq!(dune.format, "EPUB");
        assert_eq!(dune.asin.as_deref(), Some("B00DUNE999"));
        assert_eq!(dune.hash_prefix.as_deref(), Some("0123456789abcdef"));
        assert_eq!(dune.cover_jpeg.as_deref(), Some(thumb_bytes.as_slice()));

        let akira = books
            .iter()
            .find(|b| b.filename == "Akira-fedcba9876543210.pdf")
            .unwrap();
        assert_eq!(
            akira.relative_path,
            "Katsuhiro Otomo/Akira-fedcba9876543210.pdf"
        );
        assert_eq!(akira.title, "Akira");
        assert_eq!(akira.format, "PDF");
        assert_eq!(akira.hash_prefix.as_deref(), Some("fedcba9876543210"));

        // Delete first by relative_path (removes book + sibling .sdr)
        dev.delete_book("Frank Herbert/Dune Chronicles/Dune-0123456789abcdef.epub")
            .unwrap();
        assert!(
            !vol.join(
                "documents/Kindle Thing/Frank Herbert/Dune Chronicles/Dune-0123456789abcdef.sdr"
            )
            .exists()
        );
        // Delete second by bare filename inside nested subfolder
        dev.delete_book("Akira-fedcba9876543210.pdf").unwrap();
        assert!(dev.list_books().unwrap().is_empty());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn copy_with_options_honors_cancellation_and_cleans_up_partial_file() {
        let vol = make_mock_kindle_vol("cancel", "Kindle 5.19.2\n");
        let root = vol.parent().unwrap().to_path_buf();
        let src = root.join("large.kfx");
        let payload = vec![0x42u8; 600 * 1024];
        fs::write(&src, &payload).unwrap();

        // 1. Pre-cancelled transfer
        let pre_cancel = AtomicBool::new(true);
        let session = UsbMassStorageSession::open(vol.clone()).unwrap();
        let mut dev = KindleDevice::with_session(Box::new(session), "Kindle");
        let err = dev
            .copy_with_options(
                &src,
                "1111222233334444",
                payload.len() as u64,
                "Cancelled Book",
                CopyOptions {
                    cancel: Some(&pre_cancel),
                    ..CopyOptions::default()
                },
                |_, _, _| {},
            )
            .unwrap_err();
        assert!(err.to_string().to_ascii_lowercase().contains("cancelled"));
        assert!(
            !vol.join("documents/Kindle Thing/Cancelled Book-1111222233334444.kfx")
                .exists()
        );

        // 2. Mid-transfer cancellation after first 256 KiB chunk removes partial file
        let mid_cancel = Arc::new(AtomicBool::new(false));
        let mid_cancel_cb = Arc::clone(&mid_cancel);
        let session2 = UsbMassStorageSession::open(vol.clone()).unwrap();
        let mut dev2 = KindleDevice::with_session(Box::new(session2), "Kindle");
        let err2 = dev2
            .copy_with_options(
                &src,
                "5555666677778888",
                payload.len() as u64,
                "Mid Cancel",
                CopyOptions {
                    cancel: Some(mid_cancel.as_ref()),
                    ..CopyOptions::default()
                },
                move |_, msg, _| {
                    if msg.contains("Copying to Kindle ·") {
                        mid_cancel_cb.store(true, Ordering::Relaxed);
                    }
                },
            )
            .unwrap_err();
        assert!(err2.to_string().to_ascii_lowercase().contains("cancelled"));
        assert!(
            !vol.join("documents/Kindle Thing/Mid Cancel-5555666677778888.kfx")
                .exists()
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn read_vocab_db_bytes_and_session_download_put_bytes() {
        let vol = make_mock_kindle_vol("vocab", "Kindle 5.19.2\n");
        let root = vol.parent().unwrap().to_path_buf();
        fs::create_dir_all(vol.join("system/vocabulary")).unwrap();
        let fake_db = b"SQLite format 3\0vocab-test-bytes";
        fs::write(vol.join("system/vocabulary/vocab.db"), fake_db).unwrap();

        let session = UsbMassStorageSession::open(vol.clone()).unwrap();
        let mut dev = KindleDevice::with_session(Box::new(session), "Kindle");
        let got = dev.read_vocab_db_bytes().unwrap().unwrap();
        assert_eq!(got, fake_db);

        let sess = dev.session_mut().unwrap();
        let folder = sess.ensure_kindle_thing_folder().unwrap();
        let handle = sess.put_bytes(folder, "state.bin", b"hello-sdr").unwrap();
        let downloaded = sess.download_object(handle).unwrap();
        assert_eq!(downloaded, b"hello-sdr");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn overlapped_reader_stream_coalesces_short_reads_recycles_buffers_and_honors_cancel() {
        struct ShortReader {
            data: Vec<u8>,
            pos: usize,
            max_step: usize,
        }
        impl Read for ShortReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.pos >= self.data.len() {
                    return Ok(0);
                }
                let n = buf.len().min(self.max_step).min(self.data.len() - self.pos);
                buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
                self.pos += n;
                Ok(n)
            }
        }

        // 1. Multi-chunk payload (> 3 * 512 KiB) with 17 KiB short reads coalesces into full
        //    512 KiB chunks and recycles at most MTP_UPLOAD_POOL_BUFFERS backing allocations.
        let total_len = 2 * 1024 * 1024 + 123_456;
        let expected: Vec<u8> = (0..total_len)
            .map(|i| ((i * 31 + 7) & 0xFF) as u8)
            .collect();
        let reader = ShortReader {
            data: expected.clone(),
            pos: 0,
            max_step: 17 * 1024,
        };
        let mut received = Vec::with_capacity(total_len);
        let mut chunk_lens = Vec::new();
        let mut seen_ptrs = FxHashSet::default();
        with_overlapped_reader_stream(reader, total_len as u64, None, |rx| {
            while let Ok(item) = rx.recv_blocking() {
                let bytes = item?;
                chunk_lens.push(bytes.len());
                seen_ptrs.insert(bytes.as_ptr() as usize);
                received.extend_from_slice(&bytes);
                // Drop `bytes` explicitly so its backing Vec recycles into the pool.
                drop(bytes);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(received, expected);
        assert_eq!(chunk_lens.len(), 5);
        assert!(chunk_lens[..4].iter().all(|&l| l == MTP_UPLOAD_CHUNK_BYTES));
        assert_eq!(chunk_lens[4], 123_456);
        assert!(
            seen_ptrs.len() <= MTP_UPLOAD_POOL_BUFFERS,
            "expected <= {} recycled buffers, saw {} unique addresses",
            MTP_UPLOAD_POOL_BUFFERS,
            seen_ptrs.len()
        );

        // 2. Empty file produces 0 chunks cleanly.
        let empty_count = with_overlapped_reader_stream(std::io::empty(), 0, None, |rx| {
            let mut n = 0usize;
            while rx.recv_blocking().is_ok() {
                n += 1;
            }
            Ok(n)
        })
        .unwrap();
        assert_eq!(empty_count, 0);

        // 3. Cancellation stops the scoped reader immediately without hanging.
        let cancel = AtomicBool::new(false);
        let reader2 = ShortReader {
            data: expected,
            pos: 0,
            max_step: 16 * 1024,
        };
        let cancel_res =
            with_overlapped_reader_stream(reader2, total_len as u64, Some(&cancel), |rx| {
                let first = rx.recv_blocking().unwrap()?;
                assert_eq!(first.len(), MTP_UPLOAD_CHUNK_BYTES);
                cancel.store(true, Ordering::Relaxed);
                drop(first);
                Ok(())
            });
        assert!(cancel_res.is_ok());
    }

    #[test]
    fn normalize_cover_jpeg_resizes_oversized_covers_and_keeps_compact_jpegs() {
        // 1. Oversized 1000x1500 JPEG is downscaled to fit within 280x400 (~267x400)
        let big_rgb = image::RgbImage::from_fn(1000, 1500, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x ^ y) % 256) as u8])
        });
        let big_jpg = crate::engine::images::encode_opaque_jpeg_rgb(&big_rgb, 92).unwrap();
        let compact = normalize_cover_jpeg(big_jpg.clone()).unwrap();
        let (cw, ch) = image::ImageReader::with_format(
            std::io::Cursor::new(&compact),
            image::ImageFormat::Jpeg,
        )
        .into_dimensions()
        .unwrap();
        assert!(cw <= MAX_REMOTE_COVER_WIDTH && ch <= MAX_REMOTE_COVER_HEIGHT);
        assert_eq!((cw, ch), (267, 400));
        assert!(compact.len() < big_jpg.len());

        // 2. Compact 200x300 JPEG passes through unchanged with zero re-encoding
        let small_rgb = image::RgbImage::from_pixel(200, 300, image::Rgb([40, 120, 200]));
        let small_jpg = crate::engine::images::encode_opaque_jpeg_rgb(&small_rgb, 85).unwrap();
        let kept = normalize_cover_jpeg(small_jpg.clone()).unwrap();
        assert_eq!(kept, small_jpg);

        // 3. Oversized 900x1200 PNG is resized to <= 280x400 and encoded as JPEG
        let png_img = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            900,
            1200,
            image::Rgb([220, 80, 50]),
        ));
        let mut png_bytes = Vec::new();
        png_img
            .write_to(
                &mut std::io::Cursor::new(&mut png_bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        let from_png = normalize_cover_jpeg(png_bytes).unwrap();
        assert!(from_png.starts_with(&[0xFF, 0xD8, 0xFF]));
        let (pw, ph) = image::ImageReader::with_format(
            std::io::Cursor::new(&from_png),
            image::ImageFormat::Jpeg,
        )
        .into_dimensions()
        .unwrap();
        assert!(pw <= MAX_REMOTE_COVER_WIDTH && ph <= MAX_REMOTE_COVER_HEIGHT);
        assert_eq!((pw, ph), (280, 373));
    }

    #[test]
    fn ums_list_books_uses_thumbnail_index_and_resizes_large_thumbnails() {
        let vol = make_mock_kindle_vol("thumb-index", "Kindle Paperwhite 12 5.19.2\n");
        let root = vol.parent().unwrap().to_path_buf();
        let kt_dir = vol.join("documents/Kindle Thing");
        fs::create_dir_all(&kt_dir).unwrap();

        let big_rgb = image::RgbImage::from_pixel(800, 1200, image::Rgb([30, 150, 210]));
        let big_jpg = crate::engine::images::encode_opaque_jpeg_rgb(&big_rgb, 90).unwrap();
        let small_rgb = image::RgbImage::from_pixel(180, 260, image::Rgb([190, 90, 40]));
        let small_jpg = crate::engine::images::encode_opaque_jpeg_rgb(&small_rgb, 85).unwrap();

        fs::write(
            vol.join("system/thumbnails/thumbnail_B00BIG0001_EBOK_portrait.jpg"),
            &big_jpg,
        )
        .unwrap();
        fs::write(
            vol.join("system/thumbnails/thumbnail_B00SML0002_EBOK_portrait.jpg"),
            &small_jpg,
        )
        .unwrap();

        write_minimal_epub(
            &kt_dir.join("Big Cover.epub"),
            "Big Cover",
            "Author A",
            "B00BIG0001",
        );
        write_minimal_epub(
            &kt_dir.join("Small Cover.epub"),
            "Small Cover",
            "Author B",
            "B00SML0002",
        );

        let session = UsbMassStorageSession::open(vol).unwrap();
        let mut dev = KindleDevice::with_session(Box::new(session), "Kindle");
        let books = dev.list_books().unwrap();
        assert_eq!(books.len(), 2);

        let b1 = books.iter().find(|b| b.title == "Big Cover").unwrap();
        let b1_cov = b1.cover_jpeg.as_ref().expect("missing big cover");
        let (w1, h1) =
            image::ImageReader::with_format(std::io::Cursor::new(b1_cov), image::ImageFormat::Jpeg)
                .into_dimensions()
                .unwrap();
        assert!(w1 <= MAX_REMOTE_COVER_WIDTH && h1 <= MAX_REMOTE_COVER_HEIGHT);

        let b2 = books.iter().find(|b| b.title == "Small Cover").unwrap();
        assert_eq!(b2.cover_jpeg.as_deref(), Some(small_jpg.as_slice()));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn delete_books_caches_parent_siblings_and_preserves_shared_stem_sdr() {
        use std::sync::Mutex;

        struct CountingState {
            // folder_handle -> Vec<(handle, name, is_dir)>
            folders: HashMap<u64, Vec<(u64, String, bool)>>,
            list_calls: HashMap<u64, usize>,
            deleted: Vec<u64>,
        }
        struct CountingSession(Arc<Mutex<CountingState>>);

        impl DeviceSession for CountingSession {
            fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
                Ok(1)
            }
            fn list_folder_entries(
                &mut self,
                folder: u64,
            ) -> Result<Vec<(u64, String, u64, bool)>> {
                let mut st = self.0.lock().unwrap();
                *st.list_calls.entry(folder).or_insert(0) += 1;
                Ok(st
                    .folders
                    .get(&folder)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(h, n, d)| (h, n, 128, d))
                    .collect())
            }
            fn delete_object(&mut self, handle: u64) -> Result<()> {
                let mut st = self.0.lock().unwrap();
                st.deleted.push(handle);
                st.folders.remove(&handle);
                for entries in st.folders.values_mut() {
                    entries.retain(|(h, _, _)| *h != handle);
                }
                Ok(())
            }
            fn find_file(&mut self, _folder: u64, _filename: &str) -> Result<Option<u64>> {
                Ok(None)
            }
            fn put_file(
                &mut self,
                _folder: u64,
                _filename: &str,
                _source: &Path,
                _size: u64,
                _on_progress: &mut (dyn FnMut(u64, u64) + Send),
            ) -> Result<u64> {
                bail!("unused")
            }
            fn get_file_size(&mut self, _handle: u64) -> Result<u64> {
                Ok(0)
            }
            fn close(&mut self) -> Result<()> {
                Ok(())
            }
        }

        let state = Arc::new(Mutex::new(CountingState {
            folders: HashMap::from([
                (
                    1,
                    vec![
                        (10, "Shared.kfx".into(), false),
                        (11, "Shared.epub".into(), false),
                        (12, "Shared.sdr".into(), true),
                        (20, "Solo1.kfx".into(), false),
                        (21, "Solo1.sdr".into(), true),
                        (30, "Solo2.kfx".into(), false),
                        (31, "Solo2.sdr".into(), true),
                    ],
                ),
                (12, vec![]),
                (21, vec![]),
                (31, vec![]),
            ]),
            list_calls: HashMap::new(),
            deleted: Vec::new(),
        }));

        let mut dev = KindleDevice::with_session(
            Box::new(CountingSession(Arc::clone(&state))),
            "Mock Kindle",
        );
        let removed = dev
            .delete_books(&["Shared.kfx".into(), "Solo1.kfx".into(), "Solo2.kfx".into()])
            .unwrap();
        assert_eq!(removed, 3);
        {
            let st = state.lock().unwrap();
            // Root folder 1 was listed ONCE for the whole 3-book batch (zero per-book re-lists).
            assert_eq!(st.list_calls.get(&1).copied(), Some(1));
            assert!(st.deleted.contains(&10));
            assert!(st.deleted.contains(&20));
            assert!(st.deleted.contains(&21));
            assert!(st.deleted.contains(&30));
            assert!(st.deleted.contains(&31));
            // Shared.sdr (12) must remain because Shared.epub (11) is still present!
            assert!(!st.deleted.contains(&12));
        }

        // Deleting the second format now cleans up Shared.sdr (12).
        dev.delete_book("Shared.epub").unwrap();
        assert!(state.lock().unwrap().deleted.contains(&12));
    }

    #[test]
    fn ums_deferred_sync_and_unsynced_replace_persist_and_flush() {
        let vol = make_mock_kindle_vol("defer-sync", "Kindle 5.19.2\n");
        let root = vol.parent().unwrap().to_path_buf();
        let session = UsbMassStorageSession::open(vol.clone()).unwrap();
        let mut dev = KindleDevice::with_session(Box::new(session), "Kindle");

        dev.set_defer_sync(true);
        let sess = dev.session_mut().unwrap();
        let kt = sess.ensure_kindle_thing_folder().unwrap();
        let sdr = sess.ensure_subfolder(kt, "Book.sdr").unwrap().unwrap();
        sess.replace_bytes(sdr, "a.mbp1", b"state-a").unwrap();
        sess.replace_bytes_unsynced(sdr, "b.mbp1", b"state-b")
            .unwrap();
        dev.flush_writes().unwrap();
        dev.set_defer_sync(false);

        assert_eq!(
            fs::read(vol.join("documents/Kindle Thing/Book.sdr/a.mbp1")).unwrap(),
            b"state-a"
        );
        assert_eq!(
            fs::read(vol.join("documents/Kindle Thing/Book.sdr/b.mbp1")).unwrap(),
            b"state-b"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn volume_storage_info_caches_within_ttl_and_invalidates() {
        let vol = make_mock_kindle_vol("df-cache", "Kindle 5.19.2\n");
        let root = vol.parent().unwrap().to_path_buf();

        invalidate_volume_storage_cache(&vol);
        let first = volume_storage_info(&vol).expect("df -Pk should report temp dir storage");
        assert!(first.total_bytes > 0);
        {
            let cache = VOLUME_STORAGE_CACHE.get().unwrap().lock().unwrap();
            assert!(cache.contains_key(&vol));
        }
        let second = volume_storage_info(&vol).unwrap();
        assert_eq!(first, second);

        invalidate_volume_storage_cache(&vol);
        {
            let cache = VOLUME_STORAGE_CACHE.get().unwrap().lock().unwrap();
            assert!(!cache.contains_key(&vol));
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn full_documents_detection_in_place_kfx_metadata_update_and_comic_reprocess() {
        use crate::engine::{
            images::{MediaBlob, PreparedPage},
            kfx::{KfxContainer, KfxMetadataPatch, extract_kfx_comic_to_cbz},
            kfx_comic::{ComicKfxOptions, write_comic_kfx_with_options},
        };

        let vol = make_mock_kindle_vol("in-place-meta", "Kindle Scribe Colorsoft 5.20.3\n");
        let root = vol.parent().unwrap().to_path_buf();
        let docs = vol.join("documents");
        let downloads = docs.join("Downloads");
        let dicts = docs.join("dictionaries");
        fs::create_dir_all(&downloads).unwrap();
        fs::create_dir_all(&dicts).unwrap();
        fs::write(docs.join("My Clippings.txt"), b"clippings").unwrap();
        fs::write(dicts.join("Oxford.kfx"), b"ignored-dict").unwrap();

        // Build two real DRM-free comic KFX files OUTSIDE `Kindle Thing/` (one with HDV tiles!)
        let make_page = |w: u32, h: u32, rgb: [u8; 3], idx: usize| -> PreparedPage {
            let img = image::RgbImage::from_pixel(w, h, image::Rgb(rgb));
            let jpg = crate::engine::images::encode_opaque_jpeg_rgb(&img, 88).unwrap();
            let len = jpg.len() as u64;
            PreparedPage {
                blob: MediaBlob::Memory(jpg),
                width: w,
                height: h,
                source_bytes: len,
                bytes: len,
                color: true,
                format: "jpg".into(),
                psnr: 99.0,
                chapter: None,
                source_page_index: idx,
                was_split: false,
                was_webtoon_sliced: false,
                has_rst_marker: false,
            }
        };

        let kfx1_path = downloads.join("Berserk A.kfx");
        let mut pages1 = vec![
            make_page(400, 600, [200, 40, 40], 0),
            make_page(2000, 1200, [240, 240, 240], 1), // >1920px => triggers HDV tiling!
        ];
        let opts_hdv = ComicKfxOptions {
            panel_mode: crate::settings::ComicPanelMode::Off,
            facing_pages: false,
            hdv_tiles: true,
            thumbnails: true,
            ..Default::default()
        };
        write_comic_kfx_with_options(
            &mut pages1,
            &kfx1_path,
            "The Black Swordsman",
            "Unknown",
            "rtl",
            "11111111111111111111111111111111",
            None,
            &opts_hdv,
            |_, _| {},
        )
        .unwrap();

        let kfx2_path = docs.join("Berserk B.kfx");
        let mut pages2 = vec![
            make_page(400, 600, [40, 40, 200], 0),
            make_page(400, 600, [230, 230, 230], 1),
        ];
        write_comic_kfx_with_options(
            &mut pages2,
            &kfx2_path,
            "Brand of Sacrifice",
            "Unknown",
            "rtl",
            "22222222222222222222222222222222",
            None,
            &ComicKfxOptions {
                panel_mode: crate::settings::ComicPanelMode::Off,
                facing_pages: false,
                hdv_tiles: false,
                thumbnails: false,
                ..Default::default()
            },
            |_, _| {},
        )
        .unwrap();

        // Add sibling .sdr reading progress to Berserk A so we verify it survives untouched!
        let sdr1 = downloads.join("Berserk A.sdr");
        fs::create_dir_all(&sdr1).unwrap();
        fs::write(sdr1.join("progress.kfx-yjr"), b"page-42-bookmark").unwrap();

        let session = UsbMassStorageSession::open(vol.clone()).unwrap();
        let mut dev = KindleDevice::with_session(Box::new(session), "Kindle Scribe");

        // 1. Full documents/ scan sees BOTH books outside `Kindle Thing/` and ignores dictionaries & clippings
        let books = dev.list_books().unwrap();
        assert_eq!(books.len(), 2);
        assert!(books.iter().all(|b| !b.in_kindle_thing));
        assert!(books.iter().all(|b| b.is_comic && b.direction == "rtl"));
        assert!(
            books
                .iter()
                .any(|b| b.documents_path == "Downloads/Berserk A.kfx")
        );
        assert!(books.iter().any(|b| b.documents_path == "Berserk B.kfx"));

        // 2. Bulk in-place metadata + series + auto-number + tags update (preserving .sdr!)
        let update_opts = DeviceMetadataUpdateOptions {
            targets: vec!["Downloads/Berserk A.kfx".into(), "Berserk B.kfx".into()],
            patch: KfxMetadataPatch {
                author: Some("Kentaro Miura".into()),
                series: Some("Berserk".into()),
                series_title_format: Some(crate::settings::SeriesTitleFormat::PrefixSeries),
                tags: Some(vec!["Manga".into(), "Dark Fantasy".into()]),
                publisher: Some("Dark Horse".into()),
                language: Some("en".into()),
                ..Default::default()
            },
            auto_number_series: true,
            start_index: 1,
            organize_folder_layout: None,
        };
        let report = dev
            .update_books_metadata_in_place(&update_opts, |_, _, _| {})
            .unwrap();
        assert_eq!(report.updated, 2);
        assert_eq!(report.skipped, 0);
        assert!(report.errors.is_empty());

        // Verify .sdr reading progress survived completely untouched in place!
        assert_eq!(
            fs::read(sdr1.join("progress.kfx-yjr")).unwrap(),
            b"page-42-bookmark"
        );

        // Verify re-listing reads back updated title, author, series, series_index, tags, publisher!
        let after = dev.list_books().unwrap();
        let b1 = after
            .iter()
            .find(|b| b.documents_path == "Downloads/Berserk A.kfx")
            .unwrap();
        assert_eq!(b1.title, "Berserk 01 - The Black Swordsman");
        assert_eq!(b1.author, "Kentaro Miura");
        assert_eq!(b1.series, "Berserk");
        assert_eq!(b1.series_index, "1");
        assert_eq!(b1.tags, vec!["Manga", "Dark Fantasy"]);
        assert_eq!(b1.publisher, "Dark Horse");

        let b2 = after
            .iter()
            .find(|b| b.documents_path == "Berserk B.kfx")
            .unwrap();
        assert_eq!(b2.title, "Berserk 02 - Brand of Sacrifice");
        assert_eq!(b2.series, "Berserk");
        assert_eq!(b2.series_index, "2");

        // Verify M7 compliance: kindle_title_metadata has ZERO forbidden non-standard keys!
        let kfx1_bytes = fs::read(&kfx1_path).unwrap();
        let parsed1 = KfxContainer::deserialize(&kfx1_bytes).unwrap();
        let md1 = parsed1.root_ion(490).unwrap();
        let cats = md1.field(491).and_then(|v| v.as_list()).unwrap();
        let title_cat = cats
            .iter()
            .find(|c| c.field(495).and_then(|v| v.as_str()) == Some("kindle_title_metadata"))
            .unwrap();
        for entry in title_cat.field(258).and_then(|v| v.as_list()).unwrap() {
            let k = entry.field(492).and_then(|v| v.as_str()).unwrap_or("");
            assert!(
                !matches!(
                    k,
                    "series_name" | "series_position" | "title_sort" | "author_sort" | "subject"
                ),
                "M7 violation in patched KFX: forbidden key {k}"
            );
        }

        // 3. Pull HDV-tiled KFX comic for reprocessing -> extracts lossless CBZ reconstructing 2000x1200 page!
        let pull_dir = root.join("pulled");
        let (pulled, errs) = dev
            .download_books_for_reprocess(
                &["Downloads/Berserk A.kfx".into()],
                &pull_dir,
                |_, _, _| {},
            )
            .unwrap();
        assert!(errs.is_empty(), "unexpected errors: {errs:?}");
        assert_eq!(pulled.len(), 1);
        assert_eq!(pulled[0].origin_documents_path, "Downloads/Berserk A.kfx");
        assert_eq!(pulled[0].meta.series, "Berserk");
        assert_eq!(pulled[0].meta.tags, vec!["Manga", "Dark Fantasy"]);

        // Verify extracted CBZ has BOTH pages with exact reconstructed 2000x1200 dimensions + ComicInfo.xml!
        let extracted = extract_kfx_comic_to_cbz(&kfx1_bytes, &pull_dir.join("check.cbz")).unwrap();
        assert_eq!(extracted.pages, 2);
        let cbz_file = File::open(&pulled[0].local_path).unwrap();
        let mut zip = zip::ZipArchive::new(cbz_file).unwrap();
        assert_eq!(zip.len(), 3); // 0001.jpg, 0002.jpg, ComicInfo.xml
        let mut p2_bytes = Vec::new();
        zip.by_name("0002.jpg")
            .unwrap()
            .read_to_end(&mut p2_bytes)
            .unwrap();
        let p2_img = image::load_from_memory(&p2_bytes).unwrap();
        assert_eq!((p2_img.width(), p2_img.height()), (2000, 1200));

        // 4. Copying reprocessed book back with `replace_documents_path` replaces in-place & keeps .sdr!
        let replacement_src = root.join("reprocessed.kfx");
        fs::write(&replacement_src, &kfx1_bytes).unwrap();
        let receipt = dev
            .copy_with_options(
                &replacement_src,
                "aaaaaaaaaaaaaaaa",
                kfx1_bytes.len() as u64,
                "Berserk 01",
                CopyOptions {
                    replace_documents_path: Some("Downloads/Berserk A.kfx"),
                    ..CopyOptions::default()
                },
                |_, _, _| {},
            )
            .unwrap();
        assert_eq!(
            receipt.path,
            vec!["documents", "Downloads", "Berserk A.kfx"]
        );
        assert_eq!(
            fs::read(sdr1.join("progress.kfx-yjr")).unwrap(),
            b"page-42-bookmark"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn pdoc_to_ebok_batch_upgrade_flips_cde_and_writes_lockscreen_thumbnail() {
        use crate::engine::{
            images::{MediaBlob, PreparedPage},
            kfx::{KfxContainer, KfxMetadataPatch},
            kfx_comic::{ComicKfxOptions, write_comic_kfx_with_options},
            pdoc_upgrade::is_pdoc_kfx_entry,
        };

        let vol = make_mock_kindle_vol("pdoc-ebok", "Kindle Paperwhite 5.20.3\n");
        let root = vol.parent().unwrap().to_path_buf();
        let docs = vol.join("documents");
        let downloads = docs.join("Downloads");
        fs::create_dir_all(&downloads).unwrap();

        let make_page = |w: u32, h: u32, rgb: [u8; 3], idx: usize| -> PreparedPage {
            let img = image::RgbImage::from_pixel(w, h, image::Rgb(rgb));
            let jpg = crate::engine::images::encode_opaque_jpeg_rgb(&img, 88).unwrap();
            let len = jpg.len() as u64;
            PreparedPage {
                blob: MediaBlob::Memory(jpg),
                width: w,
                height: h,
                source_bytes: len,
                bytes: len,
                color: true,
                format: "jpg".into(),
                psnr: 99.0,
                chapter: None,
                source_page_index: idx,
                was_split: false,
                was_webtoon_sliced: false,
                has_rst_marker: false,
            }
        };

        let kfx_path = downloads.join("Berserk Vol 1.kfx");
        let mut pages = vec![
            make_page(400, 600, [180, 30, 30], 0),
            make_page(400, 600, [240, 240, 240], 1),
        ];
        write_comic_kfx_with_options(
            &mut pages,
            &kfx_path,
            "Berserk Vol. 1",
            "Kentaro Miura",
            "rtl",
            "11111111111111111111111111111111",
            None,
            &ComicKfxOptions {
                panel_mode: crate::settings::ComicPanelMode::Off,
                facing_pages: false,
                hdv_tiles: false,
                thumbnails: false,
                ..Default::default()
            },
            |_, _| {},
        )
        .unwrap();

        let session = UsbMassStorageSession::open(vol.clone()).unwrap();
        let mut dev = KindleDevice::with_session(Box::new(session), "Kindle Paperwhite");

        let before = dev.list_books().unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].cde_content_type, "PDOC");
        assert!(
            before[0]
                .asin
                .as_deref()
                .and_then(crate::engine::metadata::normalize_asin)
                .is_none()
        );
        assert!(is_pdoc_kfx_entry(&before[0]));

        let patches = vec![(
            before[0].documents_path.clone(),
            KfxMetadataPatch {
                asin: Some("B073ZJV2VG".into()),
                publisher: Some("Dark Horse Manga".into()),
                ..KfxMetadataPatch::default()
            },
        )];
        let report = dev
            .update_books_metadata_batch(&patches, |_, _, _| {})
            .unwrap();
        assert_eq!(report.updated, 1);
        assert_eq!(report.skipped, 0);
        assert!(report.errors.is_empty());

        // Re-inspect directly on disk and via list_books()
        let (inspected, _) = KfxContainer::inspect_file(&kfx_path).unwrap();
        assert_eq!(inspected.asin, "B073ZJV2VG");
        assert_eq!(inspected.cde_content_type, "EBOK");
        assert_eq!(inspected.publisher, "Dark Horse Manga");
        assert_eq!(inspected.title, "Berserk Vol. 1");

        let after = dev.list_books().unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].cde_content_type, "EBOK");
        assert_eq!(after[0].asin.as_deref(), Some("B073ZJV2VG"));
        assert!(!is_pdoc_kfx_entry(&after[0]));

        // Verify EBOK lockscreen cover thumbnail was automatically written!
        let thumb_path = vol
            .join("system")
            .join("thumbnails")
            .join("thumbnail_B073ZJV2VG_EBOK_portrait.jpg");
        assert!(
            thumb_path.exists(),
            "expected EBOK thumbnail at {}",
            thumb_path.display()
        );
        let thumb_bytes = fs::read(&thumb_path).unwrap();
        let thumb_img = image::load_from_memory(&thumb_bytes).unwrap();
        assert!(thumb_img.width() > 0 && thumb_img.height() > 0);

        let _ = fs::remove_dir_all(root);
    }
}
