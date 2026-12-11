//! Public data structures describing Kindle device state, remote books, metadata updates,
//! transfer options, and transfer receipts.

use kt_core::settings::{DeviceFolderLayout, KindleModel};
use kt_kfx::kfx::KfxMetadataPatch;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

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
    /// `Some(true)` on USB Mass Storage Kindles that expose `system/thumbnails/`;
    /// `Some(false)` on modern MTP Kindles (Scribe Colorsoft, Colorsoft, PW12) where
    /// `system/thumbnails/` is hidden and `EBOK` books rely solely on Amazon's cover CDN.
    #[serde(default)]
    pub supports_system_thumbnails: Option<bool>,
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
    pub cover_jpeg: Option<Vec<u8>>,
}

impl RemoteBookEntry {
    /// Clone metadata fields without duplicating the potentially large `cover_jpeg` payload.
    pub fn clone_without_cover(&self) -> Self {
        Self {
            handle: self.handle,
            filename: self.filename.clone(),
            size: self.size,
            relative_path: self.relative_path.clone(),
            documents_path: self.documents_path.clone(),
            in_kindle_thing: self.in_kindle_thing,
            title: self.title.clone(),
            author: self.author.clone(),
            series: self.series.clone(),
            series_index: self.series_index.clone(),
            tags: self.tags.clone(),
            publisher: self.publisher.clone(),
            description: self.description.clone(),
            pub_date: self.pub_date.clone(),
            language: self.language.clone(),
            format: self.format.clone(),
            asin: self.asin.clone(),
            cde_content_type: self.cde_content_type.clone(),
            hash_prefix: self.hash_prefix.clone(),
            is_comic: self.is_comic,
            direction: self.direction.clone(),
            is_drm_protected: self.is_drm_protected,
            reading_progress_pct: self.reading_progress_pct,
            is_finished: self.is_finished,
            has_opened: self.has_opened,
            last_read_epoch_ms: self.last_read_epoch_ms,
            has_sdr: self.has_sdr,
            cover_jpeg: None,
        }
    }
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
    pub patch: KfxMetadataPatch,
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

#[derive(Clone, Copy, Debug, Default)]
pub struct CopyOptions<'a> {
    pub folder_layout: DeviceFolderLayout,
    pub author: &'a str,
    pub series: &'a str,
    pub cancel: Option<&'a AtomicBool>,
    /// When set (e.g. after reprocessing an on-device book), replace the original file at this
    /// `documents/`-relative path in-place so its sibling `.sdr` reading progress is preserved.
    pub replace_documents_path: Option<&'a str>,
    /// Optional explicit sidecar directory (used for auto-split companion volumes `sidecars_part_NN`);
    /// when `None`, defaults to `output.parent()/sidecars`.
    pub sidecars_dir: Option<&'a Path>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransferReceipt {
    pub path: Vec<String>,
    pub sha256: String,
    pub bytes: u64,
}
