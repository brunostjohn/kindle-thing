//! Connection, folder-cache, system-download, and upload helpers for [`UsbMtpSession`].

use super::{
    AMAZON_VENDOR_ID, MTP_UPLOAD_CHUNK_BYTES, REMOTE_SUBFOLDER, mtp::UsbMtpSession,
    mtp_stream::with_overlapped_reader_stream, session::is_cancelled,
};
use anyhow::{Context, Result, bail};
use bytes::Bytes;
use futures::stream;
use kt_core::{fs_util::usb_busy_hint, settings::KindleModel};
use mtp_rs::mtp::{MtpDevice, NewObjectInfo, ObjectHandle, UploadPacing};
use rustc_hash::{FxHashMap, FxHashSet};
use std::{
    fs::File,
    ops::ControlFlow,
    path::Path,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

impl UsbMtpSession {
    pub(super) fn invalidate_caches(&mut self) {
        self.kindle_thing_folder = None;
        self.folder_cache.clear();
        self.system_thumbnails_folder = None;
        self.existing_thumbnails = None;
    }

    pub(super) fn connect_with_known(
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
                    anyhow::anyhow!("The Kindle is unavailable ({e}). {}", usb_busy_hint())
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
            let serial = Some(mtp_info.serial_number.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or(usb_serial);
            let detected_model = KindleModel::detect_from_device_info(
                &product_hint,
                ver_hint,
                Some(usb_pid),
                serial.as_deref(),
            );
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

    pub(super) fn ensure_kindle_thing_folder_impl(&mut self) -> Result<u64> {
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

    pub(super) fn ensure_subfolder_impl(&mut self, parent: u64, name: &str) -> Result<Option<u64>> {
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

    pub(super) fn ensure_system_thumbnails_folder_impl(&mut self) -> Result<Option<u64>> {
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

    pub(super) fn download_system_file_impl(
        &mut self,
        rel_parts: &[&str],
    ) -> Result<Option<Vec<u8>>> {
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
        let file = File::open(source)
            .with_context(|| format!("Couldn't read {} for upload.", source.display()))?;
        let info = NewObjectInfo::file(filename, size);
        let mut last_report = Instant::now() - Duration::from_secs(1);
        let upload_res = with_overlapped_reader_stream(file, size, cancel, |chunk_stream| {
            smol::block_on(async {
                let res = self
                    .storage
                    .upload_with_pacing(
                        Some(ObjectHandle(folder)),
                        info,
                        Box::pin(chunk_stream),
                        UploadPacing::HeldOpen,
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

    pub(super) fn put_bytes_impl(
        &mut self,
        folder: u64,
        filename: &str,
        bytes: &[u8],
    ) -> Result<u64> {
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
                .upload_with_pacing(
                    Some(ObjectHandle(folder)),
                    info,
                    chunk_stream,
                    UploadPacing::HeldOpen,
                    |_| ControlFlow::Continue(()),
                )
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
}
