//! `DeviceSession` trait implementation for [`UsbMassStorageSession`].

use super::{
    DeviceSession, KindleStorageSummary, REMOTE_SUBFOLDER, RemoteBookMeta,
    cover_extract::{inspect_epub_quick, inspect_mobi_from_range, remote_meta_from_kfx_inspect},
    session::is_safe_single_component,
    ums::UsbMassStorageSession,
    usb::{invalidate_volume_storage_cache, is_kindle_volume_dir, volume_storage_info},
};
use anyhow::{Context, Result, bail};
use kt_core::settings::KindleModel;
use kt_kfx::kfx::KfxContainer;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek as _, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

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
                let res = KfxContainer::inspect_file_with_drm(&path).ok()?;
                remote_meta_from_kfx_inspect(res)
            }
            "mobi" | "azw3" | "azw" | "prc" => {
                let file_len = size.max(fs::metadata(&path).ok().map(|m| m.len()).unwrap_or(0));
                let mut file = File::open(&path).ok()?;
                inspect_mobi_from_range(file_len, &mut |offset, len| {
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
        self.put_file_cancellable_impl(folder, filename, source, size, cancel, on_progress)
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
