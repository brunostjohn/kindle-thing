//! Internal download queue state and aggregate progress/speed/ETA snapshot computation.

use super::{
    speed::SpeedTracker,
    types::{DownloadQueueSnapshot, DownloadTaskSnapshot, DownloadTaskStatus},
};
use crate::{
    comics_online::{ComicSeriesResult, ComicVolume},
    zlibrary::ZlibBook,
};
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

#[derive(Clone)]
pub(super) enum DownloadPayload {
    ZlibBook(ZlibBook),
    ComicVolume {
        series: ComicSeriesResult,
        volume: ComicVolume,
    },
}

pub(super) struct InternalDownloadTask {
    pub snapshot: DownloadTaskSnapshot,
    pub payload: DownloadPayload,
    pub cancel: Arc<AtomicBool>,
    pub tracker: SpeedTracker,
}

pub(super) struct QueueState {
    pub tasks: Vec<InternalDownloadTask>,
    pub active_count: usize,
    pub batch_started_at: Option<Instant>,
}

impl QueueState {
    pub(super) fn to_snapshot(&self, max_parallel: usize) -> DownloadQueueSnapshot {
        let mut active_count = 0usize;
        let mut queued_count = 0usize;
        let mut completed_count = 0usize;
        let mut failed_count = 0usize;
        let mut aggregate_speed_bps = 0u64;

        let mut progress_sum = 0.0f32;
        let mut batch_total = 0usize;
        let mut batch_completed = 0usize;

        let mut active_eta_sum = 0.0f64;
        let mut active_eta_max = 0u64;
        let mut active_eta_known = 0usize;
        let mut estimated_total_dur_sum = 0.0f64;
        let mut estimated_total_dur_count = 0usize;
        let mut completed_dur_sum = 0.0f64;
        let mut completed_dur_count = 0usize;

        let batch_cutoff = self.batch_started_at;

        let tasks: Vec<DownloadTaskSnapshot> = self
            .tasks
            .iter()
            .map(|t| {
                match t.snapshot.status {
                    DownloadTaskStatus::Downloading => {
                        active_count += 1;
                        batch_total += 1;
                        progress_sum += t.snapshot.progress.clamp(0.0, 1.0);
                        aggregate_speed_bps =
                            aggregate_speed_bps.saturating_add(t.snapshot.speed_bps);
                        if let Some(eta) = t.snapshot.eta_secs {
                            active_eta_sum += eta as f64;
                            active_eta_max = active_eta_max.max(eta);
                            active_eta_known += 1;
                            let rem_frac = (1.0 - t.snapshot.progress as f64).max(0.05);
                            estimated_total_dur_sum += (eta as f64 / rem_frac).clamp(2.0, 1800.0);
                            estimated_total_dur_count += 1;
                        }
                    }
                    DownloadTaskStatus::Queued => {
                        queued_count += 1;
                        batch_total += 1;
                    }
                    DownloadTaskStatus::Completed => {
                        completed_count += 1;
                        let in_current_batch = match (batch_cutoff, t.tracker.completed_at) {
                            (Some(cutoff), Some(done_at)) => done_at >= cutoff,
                            (Some(_), None) => false,
                            (None, _) => true,
                        };
                        if in_current_batch {
                            batch_completed += 1;
                            batch_total += 1;
                            progress_sum += 1.0;
                            if let Some(d) = t.tracker.finished_duration_secs {
                                completed_dur_sum += d as f64;
                                completed_dur_count += 1;
                            }
                        }
                    }
                    DownloadTaskStatus::Failed => failed_count += 1,
                    DownloadTaskStatus::Cancelled => {}
                }
                t.snapshot.clone()
            })
            .collect();
        let finished_count = tasks.iter().filter(|t| t.status.is_finished()).count();

        let aggregate_progress = if batch_total == 0 {
            0.0
        } else {
            (progress_sum / batch_total as f32).clamp(0.0, 1.0)
        };

        let aggregate_eta_secs = if active_count + queued_count == 0 {
            None
        } else {
            let avg_item_secs = if completed_dur_count > 0 {
                Some(completed_dur_sum / completed_dur_count as f64)
            } else if estimated_total_dur_count > 0 {
                Some(estimated_total_dur_sum / estimated_total_dur_count as f64)
            } else {
                None
            };
            if active_eta_known > 0 || (queued_count > 0 && avg_item_secs.is_some()) {
                let unknown_active = active_count.saturating_sub(active_eta_known);
                let mut total_remaining_work = active_eta_sum;
                if let Some(avg) = avg_item_secs {
                    total_remaining_work += (unknown_active as f64) * avg * 0.5;
                    total_remaining_work += (queued_count as f64) * avg;
                }
                let eff_parallel = max_parallel.min(active_count + queued_count).max(1) as f64;
                let parallel_eta = (total_remaining_work / eff_parallel).ceil() as u64;
                Some(parallel_eta.max(active_eta_max).max(1))
            } else {
                None
            }
        };

        DownloadQueueSnapshot {
            tasks,
            max_parallel,
            active_count,
            queued_count,
            completed_count,
            failed_count,
            finished_count,
            aggregate_progress,
            aggregate_speed_bps,
            aggregate_eta_secs,
            batch_completed,
            batch_total,
        }
    }
}
