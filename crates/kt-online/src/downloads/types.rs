//! Public snapshots, prefill metadata, download status enums, and display formatting helpers.

use crate::{
    comics_online::ComicSeriesResult,
    zlibrary::{BookSeriesGroup, ZlibBook},
};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::PathBuf};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UnifiedSearchResults {
    pub search_id: u64,
    pub query: String,
    pub books: Vec<ZlibBook>,
    pub book_series: Vec<BookSeriesGroup>,
    pub comics: Vec<ComicSeriesResult>,
    pub zlib_notice: Option<String>,
    pub zlib_domain: Option<String>,
    #[serde(default)]
    pub done: bool,
    #[serde(default)]
    pub completed_sources: usize,
    #[serde(default)]
    pub total_sources: usize,
    #[serde(default)]
    pub status_text: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DownloadedBookPrefill {
    pub title: String,
    pub author: String,
    pub series: String,
    pub series_index: String,
    pub isbn: String,
    pub asin: String,
    pub description: String,
    pub publisher: String,
    pub pub_date: String,
    pub language: String,
    pub tags: Vec<String>,
    pub cover_path: Option<PathBuf>,
    #[serde(default)]
    pub direction: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadItemKind {
    Book,
    ComicVolume,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadTaskStatus {
    Queued,
    Downloading,
    Completed,
    Failed,
    Cancelled,
}

impl DownloadTaskStatus {
    pub fn is_active_or_queued(self) -> bool {
        matches!(self, Self::Queued | Self::Downloading)
    }

    pub fn is_finished(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DownloadTaskSnapshot {
    pub id: String,
    pub dedupe_key: String,
    pub kind: DownloadItemKind,
    pub title: String,
    pub subtitle: String,
    pub series_title: String,
    pub cover_url: Option<String>,
    #[serde(default)]
    pub fallback_isbn: Option<String>,
    pub status: DownloadTaskStatus,
    pub progress: f32,
    pub detail: String,
    pub output_path: Option<PathBuf>,
    pub rate_limited: bool,
    pub auth_required: bool,
    #[serde(default)]
    pub bytes_downloaded: u64,
    #[serde(default)]
    pub bytes_total: Option<u64>,
    #[serde(default)]
    pub speed_bps: u64,
    #[serde(default)]
    pub eta_secs: Option<u64>,
    #[serde(default)]
    pub pages_done: usize,
    #[serde(default)]
    pub pages_total: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DownloadQueueSnapshot {
    pub tasks: Vec<DownloadTaskSnapshot>,
    pub max_parallel: usize,
    pub active_count: usize,
    pub queued_count: usize,
    pub completed_count: usize,
    pub failed_count: usize,
    #[serde(default)]
    pub finished_count: usize,
    #[serde(default)]
    pub aggregate_progress: f32,
    #[serde(default)]
    pub aggregate_speed_bps: u64,
    #[serde(default)]
    pub aggregate_eta_secs: Option<u64>,
    #[serde(default)]
    pub batch_completed: usize,
    #[serde(default)]
    pub batch_total: usize,
}

pub fn format_speed_bps(bps: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    let b = bps as f64;
    if b >= MB {
        format!("{:.1} MB/s", b / MB)
    } else if b >= KB {
        format!("{:.0} KB/s", b / KB)
    } else if bps > 0 {
        format!("{bps} B/s")
    } else {
        String::new()
    }
}

pub fn format_eta_secs(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        let m = secs / 60;
        let s = secs % 60;
        if s == 0 {
            format!("{m}m")
        } else {
            format!("{m}m {s:02}s")
        }
    } else {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        format!("{h}h {m:02}m")
    }
}

/// Build a map from download dedupe_key -> snapshot for fast O(1) button state lookup in the UI.
pub fn index_downloads_by_key(
    snapshot: &DownloadQueueSnapshot,
) -> HashMap<String, DownloadTaskSnapshot> {
    let mut map = HashMap::with_capacity(snapshot.tasks.len());
    for task in &snapshot.tasks {
        map.insert(task.dedupe_key.clone(), task.clone());
    }
    map
}
