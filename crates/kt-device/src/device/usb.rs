//! Passive USB discovery, mounted Kindle volume detection, and cached volume storage inspection.

use super::{AMAZON_VENDOR_ID, KindleStorageSummary};
use nusb::MaybeFuture as _;
#[cfg(unix)]
use rustc_hash::FxHashMap;
#[cfg(unix)]
use std::time::{Duration, Instant};
use std::{
    fs,
    path::{Path, PathBuf},
};

const USB_CLASS_MASS_STORAGE: u8 = 0x08;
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

pub(super) fn friendly_volume_name(root: &Path) -> String {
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
pub(super) struct CachedVolumeStorage {
    fetched_at: Instant,
    value: Option<KindleStorageSummary>,
}

#[cfg(unix)]
pub(super) static VOLUME_STORAGE_CACHE: std::sync::OnceLock<
    std::sync::Mutex<FxHashMap<PathBuf, CachedVolumeStorage>>,
> = std::sync::OnceLock::new();

pub(super) fn invalidate_volume_storage_cache(root: &Path) {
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
pub(super) struct UsbKindleSnapshot {
    /// Non-mass-storage Amazon USB VID/PID pairs so `mtp-rs` matches vendor-class (0xFF)
    /// MTP Kindles on Windows WPD without needing raw WinUSB access.
    pub(super) mtp_vid_pids: Vec<(u16, u16)>,
    /// USB serial of the first attached MTP Kindle, if exposed by USB descriptors.
    pub(super) mtp_serial: Option<String>,
    /// First attached USB Mass Storage Kindle `(product_name, product_id, serial)` if any.
    pub(super) ums_device: Option<(String, u16, Option<String>)>,
}

impl UsbKindleSnapshot {
    pub(super) fn capture() -> Self {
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

    pub(super) fn has_mtp(&self) -> bool {
        !self.mtp_vid_pids.is_empty()
    }

    pub(super) fn has_ums(&self) -> bool {
        self.ums_device.is_some()
    }
}
