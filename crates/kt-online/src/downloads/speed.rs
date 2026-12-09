//! Rolling-window throughput and ETA estimator for active downloads.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct SpeedTracker {
    pub started_at: Option<Instant>,
    pub completed_at: Option<Instant>,
    pub byte_samples: VecDeque<(Instant, u64)>,
    pub page_samples: VecDeque<(Instant, usize)>,
    pub finished_duration_secs: Option<f32>,
}

impl SpeedTracker {
    pub(super) fn start(&mut self) {
        let now = Instant::now();
        self.started_at = Some(now);
        self.completed_at = None;
        self.byte_samples.clear();
        self.page_samples.clear();
        self.byte_samples.push_back((now, 0));
        self.page_samples.push_back((now, 0));
        self.finished_duration_secs = None;
    }

    pub(super) fn record(
        &mut self,
        total_bytes: u64,
        bytes_expected: Option<u64>,
        pages_done: usize,
        pages_total: usize,
        progress: f32,
    ) -> (u64, Option<u64>) {
        let now = Instant::now();
        let started = *self.started_at.get_or_insert(now);

        self.byte_samples.push_back((now, total_bytes));
        while self.byte_samples.len() > 2
            && now.duration_since(self.byte_samples.front().unwrap().0) > Duration::from_secs(4)
        {
            self.byte_samples.pop_front();
        }

        if pages_total > 0 {
            self.page_samples.push_back((now, pages_done));
            while self.page_samples.len() > 2
                && now.duration_since(self.page_samples.front().unwrap().0) > Duration::from_secs(6)
            {
                self.page_samples.pop_front();
            }
        }

        let speed_bps = {
            let (oldest_t, oldest_b) = self.byte_samples.front().copied().unwrap_or((started, 0));
            let dt = now.duration_since(oldest_t).as_secs_f64();
            let delta = total_bytes.saturating_sub(oldest_b);
            if dt >= 0.25 && delta > 0 {
                (delta as f64 / dt).round() as u64
            } else if dt >= 2.0 && delta == 0 {
                0
            } else {
                let total_dt = now.duration_since(started).as_secs_f64();
                if total_dt >= 0.2 && total_bytes > 0 {
                    (total_bytes as f64 / total_dt).round() as u64
                } else {
                    0
                }
            }
        };

        let total_elapsed = now.duration_since(started).as_secs_f64();

        // Compute per-item ETA:
        // 1. Exact bytes remaining when total file size is known.
        // 2. Page-rate ETA for comic volumes once at least 2 pages finished.
        // 3. Fraction-based fallback once progress >= 5%.
        let eta_secs = if let Some(expected) = bytes_expected
            && expected > total_bytes
            && speed_bps > 0
        {
            let rem = expected - total_bytes;
            Some(((rem as f64 / speed_bps as f64).ceil() as u64).max(1))
        } else if pages_total > pages_done && pages_done >= 2 {
            let (oldest_t, oldest_p) = self.page_samples.front().copied().unwrap_or((started, 0));
            let dt = now.duration_since(oldest_t).as_secs_f64();
            let dp = pages_done.saturating_sub(oldest_p);
            let pps = if dt >= 0.5 && dp >= 2 {
                dp as f64 / dt
            } else if total_elapsed >= 0.3 {
                pages_done as f64 / total_elapsed
            } else {
                0.0
            };
            if pps > 0.01 {
                let rem_pages = (pages_total - pages_done) as f64;
                Some(((rem_pages / pps).ceil() as u64).max(1))
            } else {
                None
            }
        } else if (0.05..0.995).contains(&progress) && total_elapsed >= 0.6 {
            let est_rem = total_elapsed * ((1.0 - progress as f64) / progress as f64);
            Some((est_rem.ceil() as u64).max(1))
        } else {
            None
        };

        (speed_bps, eta_secs)
    }

    pub(super) fn finish(&mut self) {
        self.completed_at = Some(Instant::now());
        if let Some(started) = self.started_at {
            self.finished_duration_secs = Some(started.elapsed().as_secs_f32().max(0.5));
        }
    }
}
