//! USB MTP and USB Mass Storage Kindle device abstraction, scanning, transfer,
//! in-place KFX metadata/cover editing, reprocessing, font installation, and notes I/O.

mod cover_extract;
mod cover_swap;
mod delete;
mod fonts;
mod metadata_patch;
mod mtp;
mod mtp_ops;
mod mtp_stream;
mod reprocess;
mod scanner;
mod session;
mod transfer;
mod types;
mod ums;
mod ums_session;
mod usb;

#[cfg(test)]
mod tests;

pub use kt_core::ids::is_windows_reserved_name;
pub use session::{DeviceSession, is_safe_single_component, parse_hash_prefix_from_filename};
pub use types::{
    CopyOptions, DeviceInfoState, DeviceMetadataUpdateOptions, DeviceMetadataUpdateReport,
    KindleStorageSummary, PulledDeviceBook, RemoteBookEntry, RemoteBookMeta, TransferReceipt,
};
pub use ums::UsbMassStorageSession;
pub use usb::{
    is_kindle_mass_storage_device, is_kindle_mtp_device, is_kindle_usb_device,
    is_kindle_volume_dir, kindle_device_name, kindle_device_serial, scan_connected_kindles,
    scan_mounted_kindle_volumes, volume_storage_info,
};

use anyhow::{Result, bail};
use kt_core::settings::KindleModel;
use mtp::UsbMtpSession;
use usb::UsbKindleSnapshot;

pub(super) const AMAZON_VENDOR_ID: u16 = 0x1949;
pub(super) const REMOTE_SUBFOLDER: &str = "Kindle Thing";
pub(super) const MAX_BOOK_TRAVERSAL_DEPTH: usize = 4;
pub(super) const MAX_REMOTE_COVER_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_REMOTE_COVER_WIDTH: u32 = 280;
pub(super) const MAX_REMOTE_COVER_HEIGHT: u32 = 400;
pub(super) const MAX_REMOTE_COVER_PIXELS: u64 = 64_000_000;
pub(super) const MTP_UPLOAD_CHUNK_BYTES: usize = 1024 * 1024;
pub(super) const MTP_UPLOAD_POOL_BUFFERS: usize = 3;
pub(super) const UMS_COPY_BUFFER_BYTES: usize = 1024 * 1024;

pub struct KindleDevice {
    pub(super) session: Option<Box<dyn DeviceSession>>,
    name: String,
    serial: Option<String>,
    pub(super) storage: Option<KindleStorageSummary>,
    detected_model: Option<KindleModel>,
    supports_system_thumbnails: Option<bool>,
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
            supports_system_thumbnails: None,
            defer_sync: false,
        }
    }

    pub fn with_session(mut session: Box<dyn DeviceSession>, name: impl Into<String>) -> Self {
        let detected_model = session.detected_model();
        let serial = session.device_serial().map(str::to_owned);
        let supports_system_thumbnails = session.supports_system_thumbnails();
        Self {
            session: Some(session),
            name: name.into(),
            serial,
            storage: None,
            detected_model,
            supports_system_thumbnails,
            defer_sync: false,
        }
    }

    pub fn is_connected(&self) -> bool {
        self.session.is_some()
    }

    pub fn device_name(&self) -> &str {
        &self.name
    }

    pub fn session_mut(&mut self) -> Result<&mut (dyn DeviceSession + 'static)> {
        self.session
            .as_deref_mut()
            .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))
    }

    /// Enable or disable deferred-sync mode for batch file replacements (e.g. `.sdr` restores).
    pub fn set_defer_sync(&mut self, defer: bool) {
        self.defer_sync = defer;
        if let Some(session) = self.session.as_mut() {
            session.set_defer_sync(defer);
        }
    }

    /// Flush any deferred batch writes on the active session.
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
            supports_system_thumbnails: self.supports_system_thumbnails,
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
                if self.supports_system_thumbnails.is_none() {
                    self.supports_system_thumbnails = session.supports_system_thumbnails();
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
        self.supports_system_thumbnails = session.supports_system_thumbnails();
        self.session = Some(session);
        self.name = name;
        Ok(self.info())
    }

    pub fn disconnect(&mut self) -> Result<()> {
        self.storage = None;
        self.detected_model = None;
        self.serial = None;
        self.supports_system_thumbnails = None;
        if let Some(mut session) = self.session.take() {
            session.close()?;
        }
        Ok(())
    }

    pub fn eject(&mut self) -> Result<()> {
        self.storage = None;
        self.detected_model = None;
        self.serial = None;
        self.supports_system_thumbnails = None;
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
}
