//! Async queue & comic-details helpers for `kt online`.

use crate::{
    error::{CliError, CliResult, ErrorCode},
    progress::{ProgressMetrics, ProgressReporter},
};
use kt_online::{
    comics_online::{ComicSeriesDetails, ComicSeriesResult, ComicVolume},
    downloads::{DownloadQueueSnapshot, DownloadTaskStatus, OnlineEvent, OnlineManager},
};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

pub fn fetch_comic_details(
    mgr: &Arc<OnlineManager>,
    rx: &mpsc::Receiver<OnlineEvent>,
    series: ComicSeriesResult,
    prog: &ProgressReporter,
) -> CliResult<ComicSeriesDetails> {
    prog.update(
        "comic_details",
        &format!("Loading chapters & volumes for {}…", series.title),
        0.5,
        ProgressMetrics::default(),
    );
    mgr.load_comic_details(1, series);
    let deadline = Instant::now() + Duration::from_secs(45);
    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(rem) {
            Ok(OnlineEvent::ComicSeriesDetailsReady {
                request_id: 1,
                details,
            }) => return Ok(details),
            Ok(OnlineEvent::ComicSeriesDetailsError {
                request_id: 1,
                message,
            }) => return Err(CliError::new(ErrorCode::TransientNetwork, message)),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    Err(CliError::new(
        ErrorCode::TransientNetwork,
        "Timed out loading comic series details.",
    ))
}

/// Match a `ComicVolume` (whose `volume_number` is a string like `"1"`, `"02"`, `"12.5"`, or `"Extras"`)
/// against a parsed `--volumes` filter list, falling back to 1-based ordinal when non-numeric.
pub fn volume_matches_filter(vol: &ComicVolume, idx_1based: u32, wanted: &[u32]) -> bool {
    let parsed = vol
        .volume_number
        .trim()
        .trim_start_matches(|c: char| !c.is_ascii_digit())
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|s| s.parse::<u32>().ok());
    parsed
        .map(|n| wanted.contains(&n))
        .unwrap_or_else(|| wanted.contains(&idx_1based))
}

pub fn wait_for_download_queue(
    rx: &mpsc::Receiver<OnlineEvent>,
    prog: &ProgressReporter,
) -> (Vec<PathBuf>, DownloadQueueSnapshot, Vec<String>) {
    let mut completed_paths = Vec::new();
    let mut last_snap = DownloadQueueSnapshot::default();
    let mut notices = Vec::new();
    let mut saw_tasks = false;
    let idle_deadline = Duration::from_secs(30);
    let mut last_activity = Instant::now();

    loop {
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(OnlineEvent::DownloadQueueUpdated { snapshot }) => {
                last_activity = Instant::now();
                if !snapshot.tasks.is_empty() {
                    saw_tasks = true;
                }
                let speed_mb = if snapshot.aggregate_speed_bps > 0 {
                    Some(snapshot.aggregate_speed_bps as f64 / 1_048_576.0)
                } else {
                    None
                };
                let active_msg = snapshot
                    .tasks
                    .iter()
                    .find(|t| t.status == DownloadTaskStatus::Downloading)
                    .map(|t| format!("{} — {}", t.title, t.detail))
                    .unwrap_or_else(|| {
                        format!(
                            "Downloading {}/{} completed",
                            snapshot.completed_count,
                            snapshot.tasks.len()
                        )
                    });
                prog.update(
                    "download",
                    &active_msg,
                    snapshot.aggregate_progress,
                    ProgressMetrics {
                        current: Some(snapshot.finished_count as u64),
                        total: Some(snapshot.tasks.len() as u64),
                        rate: speed_mb,
                        rate_unit: speed_mb.map(|_| "MB/s".to_owned()),
                        detail: Some(json!({
                            "active": snapshot.active_count,
                            "queued": snapshot.queued_count,
                            "completed": snapshot.completed_count,
                            "failed": snapshot.failed_count,
                        })),
                    },
                );
                let all_done = saw_tasks
                    && snapshot.active_count == 0
                    && snapshot.queued_count == 0
                    && snapshot.finished_count >= snapshot.tasks.len();
                last_snap = snapshot;
                if all_done {
                    break;
                }
            }
            Ok(OnlineEvent::OnlineDownloadCompleted { path, .. }) => {
                last_activity = Instant::now();
                if !completed_paths.contains(&path) {
                    completed_paths.push(path);
                }
            }
            Ok(OnlineEvent::OnlineNotice { message }) => {
                notices.push(message);
                if !saw_tasks {
                    break;
                }
            }
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !saw_tasks && last_activity.elapsed() >= idle_deadline {
                    break;
                }
                if saw_tasks && last_snap.active_count == 0 && last_snap.queued_count == 0 {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    for task in &last_snap.tasks {
        if task.status == DownloadTaskStatus::Completed
            && let Some(p) = &task.output_path
            && !completed_paths.contains(p)
        {
            completed_paths.push(p.clone());
        }
    }
    prog.finish(
        last_snap.failed_count == 0 && !completed_paths.is_empty(),
        completed_paths.len(),
        last_snap.failed_count,
    );
    (completed_paths, last_snap, notices)
}
