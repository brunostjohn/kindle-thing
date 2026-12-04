use anyhow::{Context, Result, bail};
use bytes::Bytes;
use futures::stream;
use mtp_rs::mtp::{ByteRange, MtpDevice, NewObjectInfo, ObjectHandle, Storage};
use nusb::MaybeFuture as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path};

const AMAZON_VENDOR_ID: u16 = 0x1949;
const USB_CLASS_MASS_STORAGE: u8 = 0x08;
const REMOTE_SUBFOLDER: &str = "Kindle Thing";

/// Discover Amazon USB VID/PID pairs for non-mass-storage Kindles so `mtp-rs` matches
/// vendor-class (0xFF) MTP Kindles on Windows WPD without needing raw WinUSB access.
fn discover_amazon_mtp_vid_pids() -> Vec<(u16, u16)> {
    let Ok(list) = nusb::list_devices().wait() else {
        return Vec::new();
    };
    let mut pairs = Vec::new();
    for dev in list {
        if dev.vendor_id() != AMAZON_VENDOR_ID {
            continue;
        }
        if dev.class() == USB_CLASS_MASS_STORAGE {
            continue;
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
        if has_intf && all_mass_storage {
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
    pub verified: bool,
}

pub trait DeviceSession: Send {
    fn ensure_kindle_thing_folder(&mut self) -> Result<u64>;
    fn find_file(&mut self, folder: u64, filename: &str) -> Result<Option<u64>>;
    fn put_file(&mut self, folder: u64, filename: &str, source: &Path, size: u64) -> Result<u64>;
    fn read_file_digest(&mut self, handle: u64) -> Result<(String, u64)>;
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
            bail!("Connect your Scribe with a USB data cable, then try again.");
        }
        if devices.len() > 1 {
            bail!("Connect only the Kindle you want to copy to.");
        }
        let target = &devices[0];
        let name = target
            .product
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Kindle Scribe".into());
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

    fn put_file(&mut self, folder: u64, filename: &str, source: &Path, size: u64) -> Result<u64> {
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
        smol::block_on(async {
            let handle = self
                .storage
                .upload(Some(ObjectHandle(folder)), info, Box::pin(chunk_stream))
                .await
                .map_err(|e| anyhow::anyhow!("Kindle upload failed: {e}"))?;
            Ok(handle.0)
        })
    }

    fn read_file_digest(&mut self, handle: u64) -> Result<(String, u64)> {
        smol::block_on(async {
            let mut download = self
                .storage
                .download(ObjectHandle(handle), ByteRange::Full)
                .await?;
            let mut hasher = Sha256::new();
            let mut total = 0u64;
            while let Some(chunk) = download.next_chunk().await {
                let bytes = chunk?;
                hasher.update(&bytes);
                total += bytes.len() as u64;
            }
            Ok((hex::encode(hasher.finalize()), total))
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
            name: "Kindle Scribe".into(),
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
        F: FnMut(&str, &str, f32),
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
        expected_hash: &str,
        expected_size: u64,
        title: &str,
        mut progress: F,
    ) -> Result<TransferReceipt>
    where
        F: FnMut(&str, &str, f32),
    {
        self.connect()?;
        let (local_hash, local_size) = file_digest(output)?;
        if local_hash != expected_hash || local_size != expected_size {
            bail!("The converted file changed. Convert it again before copying.");
        }

        let session = self
            .session
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
        let folder = session.ensure_kindle_thing_folder()?;
        let ext = output
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty())
            .unwrap_or("kfx");
        let slug = sanitize_slug(title);
        let short_hash = &expected_hash[..expected_hash.len().min(16)];
        let filename = format!("{slug}-{short_hash}.{ext}");

        if let Some(remote_handle) = session.find_file(folder, &filename)? {
            progress("verifying", "Checking the existing Kindle copy", 0.94);
            let (remote_hash, remote_size) = session.read_file_digest(remote_handle)?;
            if remote_hash != expected_hash || remote_size != expected_size {
                bail!(
                    "A different file already uses this name on the Kindle. Nothing was overwritten."
                );
            }
        } else {
            progress("copying", "Copying to your Kindle", 0.82);
            let remote_handle = session.put_file(folder, &filename, output, expected_size)?;
            progress("verifying", "Reading back and verifying the copy", 0.94);
            let (remote_hash, remote_size) = session.read_file_digest(remote_handle)?;
            if remote_hash != expected_hash || remote_size != expected_size {
                bail!("The Kindle readback did not match. The book has not been marked complete.");
            }
        }

        Ok(TransferReceipt {
            path: vec!["documents".into(), REMOTE_SUBFOLDER.into(), filename],
            sha256: expected_hash.to_owned(),
            bytes: expected_size,
            verified: true,
        })
    }
}

pub fn file_digest(path: &Path) -> Result<(String, u64)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex::encode(hasher.finalize()), total))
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
