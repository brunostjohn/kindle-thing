use anyhow::{Context, Result, bail};
use bytes::Bytes;
use futures::stream;
use mtp_rs::mtp::{MtpDevice, NewObjectInfo, ObjectHandle, Storage};
use nusb::MaybeFuture as _;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::Read,
    ops::ControlFlow,
    path::Path,
    time::{Duration, Instant},
};

const AMAZON_VENDOR_ID: u16 = 0x1949;
const USB_CLASS_MASS_STORAGE: u8 = 0x08;
const REMOTE_SUBFOLDER: &str = "Kindle Thing";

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

pub fn kindle_device_name(dev: &nusb::DeviceInfo) -> String {
    dev.product_string()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "Kindle".into())
}

/// Passive, read-only USB scan of currently attached MTP Kindles (never claims the USB interface).
pub fn scan_connected_kindles() -> Vec<(nusb::DeviceId, String)> {
    let Ok(list) = nusb::list_devices().wait() else {
        return Vec::new();
    };
    list.filter(is_kindle_mtp_device)
        .map(|dev| (dev.id(), kindle_device_name(&dev)))
        .collect()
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
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransferReceipt {
    pub path: Vec<String>,
    pub sha256: String,
    pub bytes: u64,
}

pub trait DeviceSession: Send {
    fn ensure_kindle_thing_folder(&mut self) -> Result<u64>;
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
    fn close(&mut self) -> Result<()>;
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

pub struct KindleDevice {
    session: Option<Box<dyn DeviceSession>>,
    name: String,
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
        }
    }

    #[cfg(test)]
    pub fn with_session(session: Box<dyn DeviceSession>, name: impl Into<String>) -> Self {
        Self {
            session: Some(session),
            name: name.into(),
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
        }
    }

    pub fn connect(&mut self) -> Result<DeviceInfoState> {
        if self.session.is_some() {
            return Ok(self.info());
        }
        let (session, name) = UsbMtpSession::connect()?;
        self.session = Some(Box::new(session));
        self.name = name;
        Ok(self.info())
    }

    pub fn disconnect(&mut self) -> Result<()> {
        if let Some(mut session) = self.session.take() {
            session.close()?;
        }
        Ok(())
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
                progress("copying", &msg, 0.08 + 0.90 * frac);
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
