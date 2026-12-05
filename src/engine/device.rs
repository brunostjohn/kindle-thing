use anyhow::{Context, Result, bail};
use bytes::Bytes;
use futures::stream;
use mtp_rs::mtp::{MtpDevice, NewObjectInfo, ObjectHandle, Storage};
use nusb::MaybeFuture as _;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Write},
    ops::ControlFlow,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const AMAZON_VENDOR_ID: u16 = 0x1949;
const USB_CLASS_MASS_STORAGE: u8 = 0x08;
const REMOTE_SUBFOLDER: &str = "Kindle Thing";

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

/// Passive, read-only USB scan of currently attached Kindles (both MTP and USB Mass Storage).
pub fn scan_connected_kindles() -> Vec<(nusb::DeviceId, String)> {
    let Ok(list) = nusb::list_devices().wait() else {
        return Vec::new();
    };
    list.filter(is_kindle_usb_device)
        .map(|dev| (dev.id(), kindle_device_name(&dev)))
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

pub fn volume_storage_info(root: &Path) -> Option<KindleStorageSummary> {
    #[cfg(unix)]
    {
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
    }
    #[cfg(not(unix))]
    {
        let _ = root;
        None
    }
}

fn has_usb_mass_storage_kindle() -> bool {
    nusb::list_devices()
        .wait()
        .map(|mut list| list.any(|dev| is_kindle_mass_storage_device(&dev)))
        .unwrap_or(false)
}

/// Discover Amazon USB VID/PID pairs for non-mass-storage Kindles so `mtp-rs` matches
/// vendor-class (0xFF) MTP Kindles on Windows WPD without needing raw WinUSB access.
fn discover_amazon_mtp_vid_pids() -> Vec<(u16, u16)> {
    let Ok(list) = nusb::list_devices().wait() else {
        return Vec::new();
    };
    let mut pairs = Vec::new();
    for dev in list {
        if !is_kindle_mtp_device(&dev) {
            continue;
        }
        let pair = (dev.vendor_id(), dev.product_id());
        if !pairs.contains(&pair) {
            pairs.push(pair);
        }
    }
    pairs
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeviceInfoState {
    pub connected: bool,
    pub name: String,
    #[serde(default)]
    pub free_bytes: Option<u64>,
    #[serde(default)]
    pub total_bytes: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindleStorageSummary {
    pub free_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteBookEntry {
    pub handle: u64,
    pub filename: String,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransferReceipt {
    pub path: Vec<String>,
    pub sha256: String,
    pub bytes: u64,
}

pub trait DeviceSession: Send {
    fn ensure_kindle_thing_folder(&mut self) -> Result<u64>;
    fn ensure_subfolder(&mut self, _parent: u64, _name: &str) -> Result<Option<u64>> {
        Ok(None)
    }
    fn ensure_system_thumbnails_folder(&mut self) -> Result<Option<u64>> {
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
    fn delete_object(&mut self, _handle: u64) -> Result<()> {
        bail!("Delete is not supported by this session.")
    }
    fn download_documents_file(&mut self, _filename: &str) -> Result<Option<Vec<u8>>> {
        Ok(None)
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
    fn get_file_size(&mut self, handle: u64) -> Result<u64>;
    fn is_alive(&self) -> bool {
        true
    }
    fn close(&mut self) -> Result<()>;
    fn eject(&mut self) -> Result<()> {
        self.close()
    }
}

struct UsbMtpSession {
    device: Option<MtpDevice>,
    storage: Storage,
    documents: ObjectHandle,
}

impl UsbMtpSession {
    fn connect() -> Result<(Self, String)> {
        let known_amazon = discover_amazon_mtp_vid_pids();
        let devices: Vec<_> = MtpDevice::list_devices_with_known(&known_amazon)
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

        smol::block_on(async move {
            let device = MtpDevice::builder()
                .known_devices(&known_amazon)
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
            let documents = root_objects
                .into_iter()
                .find(|obj| obj.is_folder() && obj.filename.eq_ignore_ascii_case("documents"))
                .map(|obj| obj.handle);
            let Some(documents) = documents else {
                let _ = device.close().await;
                bail!("This device has no Kindle documents folder.");
            };
            Ok((
                Self {
                    device: Some(device),
                    storage,
                    documents,
                },
                name,
            ))
        })
    }
}

impl DeviceSession for UsbMtpSession {
    fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
        smol::block_on(async {
            let children = self.storage.list_objects(Some(self.documents)).await?;
            if let Some(existing) = children
                .into_iter()
                .find(|obj| obj.is_folder() && obj.filename == REMOTE_SUBFOLDER)
            {
                return Ok(existing.handle.0);
            }
            let handle = self
                .storage
                .create_folder(Some(self.documents), REMOTE_SUBFOLDER)
                .await?;
            Ok(handle.0)
        })
    }

    fn ensure_subfolder(&mut self, parent: u64, name: &str) -> Result<Option<u64>> {
        smol::block_on(async {
            let children = self
                .storage
                .list_objects(Some(ObjectHandle(parent)))
                .await?;
            if let Some(existing) = children
                .into_iter()
                .find(|obj| obj.is_folder() && obj.filename == name)
            {
                return Ok(Some(existing.handle.0));
            }
            let handle = self
                .storage
                .create_folder(Some(ObjectHandle(parent)), name)
                .await?;
            Ok(Some(handle.0))
        })
    }

    fn ensure_system_thumbnails_folder(&mut self) -> Result<Option<u64>> {
        smol::block_on(async {
            let root_objects = self.storage.list_objects(None).await?;
            let Some(system_dir) = root_objects
                .into_iter()
                .find(|obj| obj.is_folder() && obj.filename.eq_ignore_ascii_case("system"))
                .map(|obj| obj.handle)
            else {
                return Ok(None);
            };
            let sys_children = self.storage.list_objects(Some(system_dir)).await?;
            if let Some(thumbs) = sys_children
                .into_iter()
                .find(|obj| obj.is_folder() && obj.filename.eq_ignore_ascii_case("thumbnails"))
            {
                return Ok(Some(thumbs.handle.0));
            }
            Ok(self
                .storage
                .create_folder(Some(system_dir), "thumbnails")
                .await
                .ok()
                .map(|h| h.0))
        })
    }

    fn ensure_root_folder(&mut self, name: &str) -> Result<Option<u64>> {
        smol::block_on(async {
            let root_objects = self.storage.list_objects(None).await?;
            if let Some(existing) = root_objects
                .into_iter()
                .find(|obj| obj.is_folder() && obj.filename.eq_ignore_ascii_case(name))
            {
                return Ok(Some(existing.handle.0));
            }
            let handle = self.storage.create_folder(None, name).await?;
            Ok(Some(handle.0))
        })
    }

    fn storage_info(&mut self) -> Result<Option<KindleStorageSummary>> {
        smol::block_on(async {
            let _ = self.storage.refresh().await;
            let info = self.storage.info();
            if info.total_capacity == 0 {
                return Ok(None);
            }
            Ok(Some(KindleStorageSummary {
                free_bytes: info.free_space,
                total_bytes: info.total_capacity,
            }))
        })
    }

    fn list_folder_entries(&mut self, folder: u64) -> Result<Vec<(u64, String, u64, bool)>> {
        smol::block_on(async {
            let children = self
                .storage
                .list_objects(Some(ObjectHandle(folder)))
                .await?;
            Ok(children
                .into_iter()
                .map(|obj| {
                    let is_folder = obj.is_folder();
                    (obj.handle.0, obj.filename, obj.size, is_folder)
                })
                .collect())
        })
    }

    fn delete_object(&mut self, handle: u64) -> Result<()> {
        smol::block_on(async {
            self.storage.delete(ObjectHandle(handle)).await?;
            Ok(())
        })
    }

    fn download_documents_file(&mut self, filename: &str) -> Result<Option<Vec<u8>>> {
        smol::block_on(async {
            let children = self.storage.list_objects(Some(self.documents)).await?;
            let Some(found) = children
                .into_iter()
                .find(|obj| !obj.is_folder() && obj.filename.eq_ignore_ascii_case(filename))
            else {
                return Ok(None);
            };
            let bytes = self.storage.download_to_vec(found.handle).await?;
            Ok(Some(bytes))
        })
    }

    fn find_file(&mut self, folder: u64, filename: &str) -> Result<Option<u64>> {
        smol::block_on(async {
            let children = self
                .storage
                .list_objects(Some(ObjectHandle(folder)))
                .await?;
            Ok(children
                .into_iter()
                .find(|obj| !obj.is_folder() && obj.filename == filename)
                .map(|obj| obj.handle.0))
        })
    }

    fn put_file(
        &mut self,
        folder: u64,
        filename: &str,
        source: &Path,
        size: u64,
        on_progress: &mut (dyn FnMut(u64, u64) + Send),
    ) -> Result<u64> {
        let file = File::open(source)
            .with_context(|| format!("Couldn't read {} for upload.", source.display()))?;
        let chunk_stream = stream::unfold(file, |mut f| async move {
            let mut buf = vec![0u8; 256 * 1024];
            match f.read(&mut buf) {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok(Bytes::from(buf)), f))
                }
                Err(e) => Some((Err(e), f)),
            }
        });
        let info = NewObjectInfo::file(filename, size);
        let mut last_report = Instant::now() - Duration::from_secs(1);
        smol::block_on(async {
            let handle = self
                .storage
                .upload_with_progress(
                    Some(ObjectHandle(folder)),
                    info,
                    Box::pin(chunk_stream),
                    |p| {
                        let total = p.total_bytes.unwrap_or(size).max(1);
                        let done = p.bytes_transferred.min(total);
                        if done >= total || last_report.elapsed() >= Duration::from_millis(80) {
                            on_progress(done, total);
                            last_report = Instant::now();
                        }
                        ControlFlow::Continue(())
                    },
                )
                .await
                .map_err(|e| anyhow::anyhow!("Kindle upload failed: {e}"))?;
            on_progress(size, size);
            Ok(handle.0)
        })
    }

    fn get_file_size(&mut self, handle: u64) -> Result<u64> {
        smol::block_on(async {
            let info = self.storage.get_object_info(ObjectHandle(handle)).await?;
            Ok(info.size)
        })
    }

    fn close(&mut self) -> Result<()> {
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
}

impl UsbMassStorageSession {
    pub fn open(root: PathBuf) -> Result<Self> {
        if !is_kindle_volume_dir(&root) {
            bail!("This volume has no Kindle documents/system folder.");
        }
        let canon_root = root
            .canonicalize()
            .with_context(|| format!("Couldn't open Kindle volume {}", root.display()))?;
        Ok(Self {
            root,
            canon_root,
            handles: Vec::new(),
            handle_index: HashMap::new(),
        })
    }

    fn connect() -> Result<(Self, String)> {
        let mut volumes = scan_mounted_kindle_volumes();
        if volumes.is_empty() && has_usb_mass_storage_kindle() {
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
        let session = Self::open(root)?;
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
        let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if !canon.starts_with(&self.canon_root) || canon == self.canon_root {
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
}

impl DeviceSession for UsbMassStorageSession {
    fn ensure_kindle_thing_folder(&mut self) -> Result<u64> {
        let docs = Self::resolve_child_case_insensitive(&self.root, "documents")
            .unwrap_or_else(|| self.root.join("documents"));
        let folder = docs.join(REMOTE_SUBFOLDER);
        fs::create_dir_all(&folder)
            .with_context(|| format!("Couldn't create {}", folder.display()))?;
        Ok(self.handle_for(folder))
    }

    fn ensure_subfolder(&mut self, parent: u64, name: &str) -> Result<Option<u64>> {
        let parent_dir = self.path_for(parent)?.clone();
        let folder = parent_dir.join(name);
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
        let dir = self.path_for(folder)?.clone();
        let dest = dir.join(filename);
        let mut reader = File::open(source)
            .with_context(|| format!("Couldn't read {} for copy.", source.display()))?;
        let mut writer = File::create(&dest)
            .with_context(|| format!("Couldn't create {} on Kindle.", dest.display()))?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut done = 0u64;
        let total = size.max(1);
        let mut last_report = Instant::now() - Duration::from_secs(1);
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if let Err(err) = writer.write_all(&buf[..n]) {
                drop(writer);
                let _ = fs::remove_file(&dest);
                return Err(err).context("Couldn't finish writing book to Kindle.");
            }
            done = done.saturating_add(n as u64);
            if done >= total || last_report.elapsed() >= Duration::from_millis(80) {
                on_progress(done.min(total), total);
                last_report = Instant::now();
            }
        }
        writer
            .sync_all()
            .context("Couldn't flush book to Kindle volume.")?;
        on_progress(size, size);
        Ok(self.handle_for(dest))
    }

    fn get_file_size(&mut self, handle: u64) -> Result<u64> {
        let path = self.path_for(handle)?;
        Ok(fs::metadata(path)?.len())
    }

    fn is_alive(&self) -> bool {
        is_kindle_volume_dir(&self.root)
    }

    fn close(&mut self) -> Result<()> {
        Ok(())
    }

    fn eject(&mut self) -> Result<()> {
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

pub struct KindleDevice {
    session: Option<Box<dyn DeviceSession>>,
    name: String,
    storage: Option<KindleStorageSummary>,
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
            storage: None,
        }
    }

    #[cfg(test)]
    pub fn with_session(session: Box<dyn DeviceSession>, name: impl Into<String>) -> Self {
        Self {
            session: Some(session),
            name: name.into(),
            storage: None,
        }
    }

    #[cfg(test)]
    pub fn is_connected(&self) -> bool {
        self.session.is_some()
    }

    pub fn info(&self) -> DeviceInfoState {
        DeviceInfoState {
            connected: self.session.is_some(),
            name: self.name.clone(),
            free_bytes: self.storage.map(|s| s.free_bytes),
            total_bytes: self.storage.map(|s| s.total_bytes),
        }
    }

    pub fn is_session_alive(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.is_alive())
    }

    pub fn connect(&mut self) -> Result<DeviceInfoState> {
        if let Some(session) = self.session.as_mut() {
            if session.is_alive() {
                if let Ok(st) = session.storage_info() {
                    self.storage = st;
                }
                return Ok(self.info());
            }
            let _ = self.disconnect();
        }

        let mtp_present = !discover_amazon_mtp_vid_pids().is_empty();
        let volumes_present = !scan_mounted_kindle_volumes().is_empty();
        let ums_usb_present = has_usb_mass_storage_kindle();

        if mtp_present && (volumes_present || ums_usb_present) {
            bail!("Connect only the Kindle you want to copy to.");
        }

        let (mut session, name): (Box<dyn DeviceSession>, String) = if mtp_present {
            let (s, n) = UsbMtpSession::connect()?;
            (Box::new(s), n)
        } else if volumes_present || ums_usb_present {
            let (s, n) = UsbMassStorageSession::connect()?;
            (Box::new(s), n)
        } else {
            // Fall back to MTP connect for standard error messaging
            let (s, n) = UsbMtpSession::connect()?;
            (Box::new(s), n)
        };

        self.storage = session.storage_info().ok().flatten();
        self.session = Some(session);
        self.name = name;
        Ok(self.info())
    }

    pub fn disconnect(&mut self) -> Result<()> {
        self.storage = None;
        if let Some(mut session) = self.session.take() {
            session.close()?;
        }
        Ok(())
    }

    pub fn eject(&mut self) -> Result<()> {
        self.storage = None;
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

    /// List books currently stored in `documents/Kindle Thing/` on the connected Kindle.
    pub fn list_books(&mut self) -> Result<Vec<RemoteBookEntry>> {
        self.connect()?;
        let session = self
            .session
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
        let folder = session.ensure_kindle_thing_folder()?;
        let entries = session.list_folder_entries(folder)?;
        let mut books: Vec<RemoteBookEntry> = entries
            .into_iter()
            .filter(|(_, name, _, is_dir)| !is_dir && !name.starts_with('.'))
            .map(|(handle, filename, size, _)| RemoteBookEntry {
                handle,
                filename,
                size,
            })
            .collect();
        books.sort_by(|a, b| cmp_str_ci(&a.filename, &b.filename));
        Ok(books)
    }

    /// Delete a book file from `documents/Kindle Thing/` along with its matching `.sdr` folder.
    pub fn delete_book(&mut self, filename: &str) -> Result<()> {
        self.connect()?;
        let session = self
            .session
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
        let folder = session.ensure_kindle_thing_folder()?;
        let entries = session.list_folder_entries(folder)?;
        let stem = Path::new(filename)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(filename);
        let sdr_name = format!("{stem}.sdr");

        let mut deleted_book = false;
        for (handle, name, _, is_dir) in &entries {
            if !*is_dir && name == filename {
                session.delete_object(*handle)?;
                deleted_book = true;
            }
        }
        if !deleted_book {
            bail!("Couldn't find '{filename}' in Kindle Thing on your Kindle.");
        }
        // Best-effort cleanup of matching .sdr sidecar folder (recursive delete for MTP devices)
        for (handle, name, _, is_dir) in entries {
            if is_dir && name == sdr_name {
                if let Ok(children) = session.list_folder_entries(handle) {
                    for (ch_handle, _, _, _) in children {
                        let _ = session.delete_object(ch_handle);
                    }
                }
                let _ = session.delete_object(handle);
            }
        }
        self.storage = session.storage_info().ok().flatten();
        Ok(())
    }

    /// Install custom `.ttf` or `.otf` reading fonts into the Kindle's root `fonts/` folder.
    pub fn install_fonts(&mut self, font_paths: &[std::path::PathBuf]) -> Result<usize> {
        if font_paths.is_empty() {
            return Ok(0);
        }
        self.connect()?;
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
    }

    /// Read `documents/My Clippings.txt` from the connected Kindle.
    pub fn read_clippings_text(&mut self) -> Result<Option<String>> {
        self.connect()?;
        let session = self
            .session
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
        let Some(bytes) = session.download_documents_file("My Clippings.txt")? else {
            return Ok(None);
        };
        Ok(Some(crate::engine::doc_formats::decode_text_bytes(&bytes)))
    }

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
        match self.copy_inner(output, expected_hash, expected_size, title, progress) {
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
        mut progress: F,
    ) -> Result<TransferReceipt>
    where
        F: FnMut(&str, &str, f32) + Send,
    {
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
        let folder = session.ensure_kindle_thing_folder()?;
        let ext = output
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty())
            .unwrap_or("kfx");
        let slug = sanitize_slug(title);
        let short_hash = &content_hash[..content_hash.len().min(16)];
        let filename = format!("{slug}-{short_hash}.{ext}");

        if let Some(remote_handle) = session.find_file(folder, &filename)? {
            progress("copying", "Already on Kindle", 0.90);
            let remote_size = session.get_file_size(remote_handle)?;
            if remote_size != expected_size {
                bail!(
                    "A different file already uses this name on the Kindle. Nothing was overwritten."
                );
            }
        } else {
            progress("copying", "Copying to Kindle…", 0.08);
            let upload_started = Instant::now();
            let mut upload_cb = |done: u64, total: u64| {
                let frac = (done as f32 / total.max(1) as f32).clamp(0.0, 1.0);
                let msg =
                    format_transfer_progress("Copying to Kindle", done, total, upload_started);
                progress("copying", &msg, 0.08 + 0.84 * frac);
            };
            let remote_handle =
                session.put_file(folder, &filename, output, expected_size, &mut upload_cb)?;

            let remote_size = session.get_file_size(remote_handle)?;
            if remote_size != expected_size {
                bail!(
                    "The Kindle file size did not match ({remote_size} vs {expected_size} bytes). The book has not been marked complete."
                );
            }
        }

        // Best-effort upload of generated Kindle sidecars (lockscreen cover thumbnail + .sdr X-Ray / Word Wise)
        if let Some(sidecars_dir) = output.parent().map(|p| p.join("sidecars"))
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
                    if session
                        .find_file(thumbs_folder, &fname)
                        .ok()
                        .flatten()
                        .is_none()
                        && let Ok(meta) = fs::metadata(&path)
                    {
                        let mut noop = |_, _| {};
                        let _ =
                            session.put_file(thumbs_folder, &fname, &path, meta.len(), &mut noop);
                    }
                }
            }

            if !sdr_files.is_empty() {
                let sdr_name = format!("{slug}-{short_hash}.sdr");
                if let Ok(Some(sdr_folder)) = session.ensure_subfolder(folder, &sdr_name) {
                    progress("copying", "Copying X-Ray & Word Wise sidecars…", 0.97);
                    for (fname, path) in sdr_files {
                        if session
                            .find_file(sdr_folder, &fname)
                            .ok()
                            .flatten()
                            .is_none()
                            && let Ok(meta) = fs::metadata(&path)
                        {
                            let mut noop = |_, _| {};
                            let _ =
                                session.put_file(sdr_folder, &fname, &path, meta.len(), &mut noop);
                        }
                    }
                }
            }
        }

        progress("copying", "Copied to Kindle", 1.0);
        Ok(TransferReceipt {
            path: vec!["documents".into(), REMOTE_SUBFOLDER.into(), filename],
            sha256: content_hash.to_owned(),
            bytes: expected_size,
        })
    }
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
    if a.is_ascii() && b.is_ascii() {
        for (ba, bb) in a.bytes().zip(b.bytes()) {
            let ord = ba.to_ascii_lowercase().cmp(&bb.to_ascii_lowercase());
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        }
        return a.len().cmp(&b.len());
    }
    a.to_lowercase().cmp(&b.to_lowercase())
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
    } else {
        final_slug.to_owned()
    }
}
