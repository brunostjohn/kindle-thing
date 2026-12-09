//! USB MTP Kindle session (`DeviceSession` implementation).

use super::{
    AMAZON_VENDOR_ID, DeviceSession, KindleStorageSummary, RemoteBookMeta,
    cover_extract::{inspect_mobi_from_range, remote_meta_from_kfx_inspect},
};
use anyhow::{Context, Result};
use kt_core::settings::KindleModel;
use kt_kfx::kfx::KfxContainer;
use mtp_rs::mtp::{MtpDevice, ObjectHandle, Storage};
use rustc_hash::{FxHashMap, FxHashSet};
use std::{path::Path, sync::atomic::AtomicBool};

pub(super) struct UsbMtpSession {
    pub(super) device: Option<MtpDevice>,
    pub(super) storage: Storage,
    pub(super) documents: ObjectHandle,
    pub(super) location_id: u64,
    pub(super) product_id: u16,
    pub(super) serial: Option<String>,
    pub(super) detected_model: Option<KindleModel>,
    /// Cached `documents/Kindle Thing` folder handle.
    pub(super) kindle_thing_folder: Option<u64>,
    /// Cached `(parent_handle, lowercase_folder_name) -> child_folder_handle` (`None` = storage root).
    pub(super) folder_cache: FxHashMap<(Option<u64>, String), u64>,
    /// Cached `system/thumbnails` folder handle (`Some(None)` if `system/` doesn't exist).
    pub(super) system_thumbnails_folder: Option<Option<u64>>,
    /// Cached lowercase filenames present in `system/thumbnails` across batch transfers.
    pub(super) existing_thumbnails: Option<FxHashSet<String>>,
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
        self.ensure_kindle_thing_folder_impl()
    }

    fn ensure_subfolder(&mut self, parent: u64, name: &str) -> Result<Option<u64>> {
        self.ensure_subfolder_impl(parent, name)
    }

    fn ensure_system_thumbnails_folder(&mut self) -> Result<Option<u64>> {
        self.ensure_system_thumbnails_folder_impl()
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
                let res = KfxContainer::inspect_from_range(size, &mut |offset, len| {
                    self.read_object_range(handle, offset, len)
                })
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
        self.download_system_file_impl(rel_parts)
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
        self.put_file_cancellable_impl(folder, filename, source, size, cancel, on_progress)
    }

    fn put_bytes(&mut self, folder: u64, filename: &str, bytes: &[u8]) -> Result<u64> {
        self.put_bytes_impl(folder, filename, bytes)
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
