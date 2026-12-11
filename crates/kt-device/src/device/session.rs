//! `DeviceSession` transport trait and shared filename, path-safety, sorting, and progress helpers.

use super::{KindleStorageSummary, RemoteBookMeta};
use anyhow::{Result, bail};
use kt_core::{ids::is_windows_reserved_name, settings::KindleModel};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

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
    /// Returns `Some(true)` if the Kindle exposes `system/thumbnails/` for local cover thumbnails
    /// (USB Mass Storage Kindles), or `Some(false)` if `system/thumbnails/` is hidden (MTP Kindles
    /// like Scribe Colorsoft / Colorsoft / PW12 where `EBOK` covers come exclusively from Amazon).
    fn supports_system_thumbnails(&mut self) -> Option<bool> {
        self.ensure_system_thumbnails_folder()
            .ok()
            .map(|opt| opt.is_some())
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
    fn download_system_file(&mut self, _rel_parts: &[&str]) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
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
    fn put_bytes(&mut self, _folder: u64, _filename: &str, _bytes: &[u8]) -> Result<u64> {
        bail!("Upload not supported.")
    }
    /// Atomically replace or upload a file in `folder` (on UMS writes temp + rename; on MTP checks
    /// free space including the replaced file's reclaimed bytes before deleting, and verifies the
    /// uploaded byte length afterward).
    fn replace_bytes(&mut self, folder: u64, filename: &str, bytes: &[u8]) -> Result<u64> {
        let existing = self.find_file(folder, filename)?;
        let reclaimed = existing
            .and_then(|h| self.get_file_size(h).ok())
            .unwrap_or(0);
        if let Ok(Some(st)) = self.storage_info()
            && st.free_bytes.saturating_add(reclaimed)
                < (bytes.len() as u64).saturating_add(64 * 1024)
        {
            bail!("Not enough free space on your Kindle to restore '{filename}'.");
        }
        if let Some(existing_handle) = existing {
            self.delete_object(existing_handle)?;
        }
        let handle = self.put_bytes(folder, filename, bytes)?;
        let expected = bytes.len() as u64;
        if let Ok(actual) = self.get_file_size(handle)
            && actual != expected
        {
            bail!("Kindle upload size mismatch for '{filename}' ({actual} vs {expected} bytes).");
        }
        Ok(handle)
    }
    /// Batch-friendly variant of [`replace_bytes`](Self::replace_bytes) that skips per-file
    /// `fsync()` on USB Mass Storage volumes; follow a batch with [`flush_writes`](Self::flush_writes).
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

pub(super) fn format_from_filename(filename: &str) -> String {
    let leaf = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    match leaf.rsplit_once('.') {
        Some((s, ext)) if !s.is_empty() && !ext.is_empty() => ext.to_ascii_uppercase(),
        _ => String::new(),
    }
}

pub(super) fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
}

/// Validates that `name` is a single safe path segment with no directory separators, drive prefixes,
/// traversal segments, NUL bytes, or Windows reserved device names.
pub fn is_safe_single_component(name: &str) -> bool {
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

pub(super) fn is_kindle_book_filename(name: &str) -> bool {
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

pub(super) fn format_transfer_progress(
    verb: &str,
    done: u64,
    total: u64,
    started: Instant,
) -> String {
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

pub(super) fn cmp_str_ci(a: &str, b: &str) -> std::cmp::Ordering {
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

pub(super) fn sanitize_slug(title: &str) -> String {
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
