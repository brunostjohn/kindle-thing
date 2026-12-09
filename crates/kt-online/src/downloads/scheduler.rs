//! Bounded-parallelism queue scheduler loop and task state transition helpers.

use super::{
    manager::OnlineManager,
    types::{DownloadItemKind, DownloadTaskStatus},
};
use kt_core::fs_util::release_unused_heap_memory;
use std::{
    path::PathBuf,
    sync::{Arc, Weak, atomic::Ordering},
};

impl OnlineManager {
    pub(super) async fn run_scheduler(weak_mgr: Weak<Self>) {
        loop {
            let Some(mgr) = weak_mgr.upgrade() else {
                return;
            };
            if mgr.shutdown.load(Ordering::Relaxed) {
                return;
            }
            let next_job = {
                let max_p = mgr.max_parallel.load(Ordering::Relaxed).max(1);
                let mut q = mgr
                    .queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if q.active_count < max_p {
                    let chosen = q
                        .tasks
                        .iter_mut()
                        .find(|t| t.snapshot.status == DownloadTaskStatus::Queued)
                        .map(|task| {
                            task.snapshot.status = DownloadTaskStatus::Downloading;
                            task.snapshot.detail = "Starting…".to_owned();
                            task.tracker.start();
                            (
                                task.snapshot.id.clone(),
                                task.payload.clone(),
                                Arc::clone(&task.cancel),
                            )
                        });
                    if chosen.is_some() {
                        q.active_count += 1;
                    }
                    chosen
                } else {
                    None
                }
            };

            if let Some((task_id, payload, cancel)) = next_job {
                mgr.emit_queue_snapshot();
                let worker_mgr = Arc::clone(&mgr);
                tokio::spawn(async move {
                    worker_mgr.execute_task(task_id, payload, cancel).await;
                });
                continue;
            }

            let notified = Arc::clone(&mgr.notify);
            drop(mgr);
            notified.notified().await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn update_task_progress(
        &self,
        task_id: &str,
        progress: f32,
        bytes_downloaded: u64,
        bytes_total: Option<u64>,
        pages_done: usize,
        pages_total: usize,
        detail: &str,
        force: bool,
    ) {
        let mut updated = false;
        if let Ok(mut q) = self.queue.lock()
            && let Some(task) = q.tasks.iter_mut().find(|t| t.snapshot.id == task_id)
            && task.snapshot.status == DownloadTaskStatus::Downloading
        {
            if task.cancel.load(Ordering::Relaxed) {
                return;
            }
            let clamped = progress.clamp(0.0, 1.0);
            let effective_total = bytes_total.or(task.snapshot.bytes_total);
            let (speed_bps, eta_secs) = task.tracker.record(
                bytes_downloaded,
                effective_total,
                pages_done,
                pages_total,
                clamped,
            );
            task.snapshot.progress = clamped;
            task.snapshot.bytes_downloaded = bytes_downloaded;
            task.snapshot.bytes_total = effective_total;
            task.snapshot.pages_done = pages_done;
            task.snapshot.pages_total = pages_total;
            task.snapshot.speed_bps = speed_bps;
            task.snapshot.eta_secs = eta_secs;
            task.snapshot.detail = detail.to_owned();
            updated = true;
        }
        if updated {
            if force {
                self.emit_queue_snapshot();
            } else {
                self.emit_queue_snapshot_throttled();
            }
        }
    }

    pub(super) fn finish_task_success(&self, task_id: &str, output_path: PathBuf) {
        let now_idle = if let Ok(mut q) = self.queue.lock() {
            q.active_count = q.active_count.saturating_sub(1);
            if let Some(task) = q.tasks.iter_mut().find(|t| t.snapshot.id == task_id) {
                task.tracker.finish();
                task.snapshot.status = DownloadTaskStatus::Completed;
                task.snapshot.progress = 1.0;
                task.snapshot.speed_bps = 0;
                task.snapshot.eta_secs = None;
                task.snapshot.detail = "Added to queue".to_owned();
                task.snapshot.output_path = Some(output_path);
            }
            q.active_count == 0
                && !q
                    .tasks
                    .iter()
                    .any(|t| t.snapshot.status.is_active_or_queued())
        } else {
            false
        };
        self.emit_queue_snapshot();
        self.notify.notify_one();
        if now_idle {
            release_unused_heap_memory();
        }
    }

    pub(super) fn finish_task_cancelled(&self, task_id: &str) {
        if let Ok(mut q) = self.queue.lock() {
            q.active_count = q.active_count.saturating_sub(1);
            if let Some(task) = q.tasks.iter_mut().find(|t| t.snapshot.id == task_id) {
                task.snapshot.status = DownloadTaskStatus::Cancelled;
                task.snapshot.progress = 0.0;
                task.snapshot.speed_bps = 0;
                task.snapshot.eta_secs = None;
                task.snapshot.detail = "Cancelled".to_owned();
            }
        }
        self.emit_queue_snapshot();
        self.notify.notify_one();
    }

    pub(super) fn finish_task_error(
        &self,
        task_id: &str,
        message: String,
        rate_limited: bool,
        auth_required: bool,
    ) {
        if let Ok(mut q) = self.queue.lock() {
            q.active_count = q.active_count.saturating_sub(1);
            if let Some(task) = q.tasks.iter_mut().find(|t| t.snapshot.id == task_id) {
                task.snapshot.status = DownloadTaskStatus::Failed;
                task.snapshot.progress = 0.0;
                task.snapshot.speed_bps = 0;
                task.snapshot.eta_secs = None;
                task.snapshot.detail = message;
                task.snapshot.rate_limited = rate_limited;
                task.snapshot.auth_required = auth_required;
            }
        }
        self.emit_queue_snapshot();
        self.notify.notify_one();
    }

    pub(super) fn halt_queued_zlib_tasks(
        &self,
        reason: &str,
        rate_limited: bool,
        auth_required: bool,
    ) {
        if let Ok(mut q) = self.queue.lock() {
            for task in &mut q.tasks {
                if task.snapshot.kind == DownloadItemKind::Book
                    && task.snapshot.status == DownloadTaskStatus::Queued
                {
                    task.snapshot.status = DownloadTaskStatus::Failed;
                    task.snapshot.detail = reason.to_owned();
                    task.snapshot.rate_limited = rate_limited;
                    task.snapshot.auth_required = auth_required;
                }
            }
        }
        self.emit_queue_snapshot();
    }
}
