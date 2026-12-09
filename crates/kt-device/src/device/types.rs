//! Public data structures describing Kindle device state, remote books, metadata updates,
//! transfer options, and transfer receipts.

use kt_core::settings::{DeviceFolderLayout, KindleModel};
use kt_kfx::kfx::KfxMetadataPatch;
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::atomic::AtomicBool};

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
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransferReceipt {
    pub path: Vec<String>,
    pub sha256: String,
    pub bytes: u64,
}
