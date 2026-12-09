//! Unified online search manager, bounded-parallelism download queue, throughput/ETA tracking,
//! and circuit-broken remote cover thumbnail caching.

mod cache;
mod enqueue;
mod events;
mod manager;
mod queue;
mod scheduler;
mod search;
mod speed;
#[cfg(test)]
mod tests;
mod thumbs;
mod types;
mod worker;

pub use events::{OnlineEvent, OnlineEventSink};
pub use manager::OnlineManager;
pub use thumbs::{
    fetch_remote_thumb_bytes, fetch_remote_thumb_bytes_with_fallback,
    fetch_remote_thumb_bytes_with_fallbacks, read_thumb_disk_cache, shared_thumb_client,
    shared_thumb_runtime, write_thumb_disk_cache,
};
pub use types::{
    DownloadItemKind, DownloadQueueSnapshot, DownloadTaskSnapshot, DownloadTaskStatus,
    DownloadedBookPrefill, UnifiedSearchResults, format_eta_secs, format_speed_bps,
    index_downloads_by_key,
};
