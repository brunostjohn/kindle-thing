//! Lock-free, zero-overhead progress reporting primitives shared across every conversion pipeline.
//!
//! Design goals:
//! - **Zero mutex contention on parallel worker hot paths**: workers perform a single relaxed
//!   `AtomicUsize::fetch_add(1)` per item (~3 ns) and NEVER lock a mutex until the very last
//!   worker exits its scope.
//! - **Zero latency overhead on fast conversions**: the last worker's `Drop` guard wakes the
//!   coordinator thread immediately via `Condvar::notify_all()`, so a 5 ms conversion finishes
//!   in 5 ms with no sleep polling delay.
//! - **Smooth ~28 Hz visibility on long conversions**: the coordinator wakes every 35 ms while
//!   workers run, emitting monotonic progress only when `done` actually advanced.

use anyhow::{Context, Result, bail};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
    sync::{
        Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

/// Default cadence (~28 Hz) for progress updates in sequential and parallel conversion loops.
pub(crate) const DEFAULT_PROGRESS_INTERVAL: Duration = Duration::from_millis(35);

/// Lock-free progress tracker for `std::thread::scope` worker pools.
///
/// Workers call [`ParallelProgress::inc`] (a single relaxed atomic increment) and hold a
/// [`ParallelWorkerGuard`] returned by [`ParallelProgress::worker_guard`]. The coordinator
/// thread calls [`ParallelProgress::wait_and_report`] while waiting for workers to complete.
pub(crate) struct ParallelProgress {
    done: AtomicUsize,
    total: usize,
    active_workers: AtomicUsize,
    finish_lock: Mutex<bool>,
    finish_cvar: Condvar,
}

pub(crate) struct ParallelWorkerGuard<'a> {
    parent: &'a ParallelProgress,
}

impl Drop for ParallelWorkerGuard<'_> {
    fn drop(&mut self) {
        // Only the VERY LAST worker locks the mutex and signals the Condvar.
        if self.parent.active_workers.fetch_sub(1, Ordering::AcqRel) == 1 {
            let mut finished = self
                .parent
                .finish_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *finished = true;
            self.parent.finish_cvar.notify_all();
        }
    }
}

impl ParallelProgress {
    pub(crate) fn new(total: usize, workers: usize) -> Self {
        Self {
            done: AtomicUsize::new(0),
            total: total.max(1),
            active_workers: AtomicUsize::new(workers),
            finish_lock: Mutex::new(workers == 0),
            finish_cvar: Condvar::new(),
        }
    }

    /// Acquire a RAII guard inside each spawned worker thread. Dropping the final guard wakes
    /// [`Self::wait_and_report`] immediately, even if a worker unwinds via panic.
    #[inline]
    pub(crate) fn worker_guard(&self) -> ParallelWorkerGuard<'_> {
        ParallelWorkerGuard { parent: self }
    }

    /// Record one completed unit of work (lock-free, single relaxed atomic increment).
    #[inline]
    pub(crate) fn inc(&self) {
        self.done.fetch_add(1, Ordering::Relaxed);
    }

    /// Record `n` completed units of work (lock-free, single relaxed atomic add).
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn add(&self, n: usize) {
        self.done.fetch_add(n, Ordering::Relaxed);
    }

    /// Wait until all worker guards are dropped (or `cancel` is set), invoking `on_progress(done, total)`
    /// at most once per `interval` whenever progress advances, plus once immediately on completion.
    pub(crate) fn wait_and_report<F>(
        &self,
        cancel: Option<&AtomicBool>,
        interval: Duration,
        mut on_progress: F,
    ) where
        F: FnMut(usize, usize),
    {
        let mut last_reported = 0usize;
        let mut guard = self.finish_lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                drop(guard);
                return;
            }
            let finished = *guard;
            let cur = self.done.load(Ordering::Relaxed).min(self.total);
            if cur > last_reported {
                drop(guard);
                on_progress(cur, self.total);
                last_reported = cur;
                if finished {
                    return;
                }
                guard = self.finish_lock.lock().unwrap_or_else(|e| e.into_inner());
                if *guard {
                    let final_cur = self.done.load(Ordering::Relaxed).min(self.total);
                    drop(guard);
                    if final_cur > last_reported {
                        on_progress(final_cur, self.total);
                    }
                    return;
                }
            } else if finished {
                drop(guard);
                return;
            }
            let (g, _) = self
                .finish_cvar
                .wait_timeout(guard, interval)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
    }
}

/// Lightweight time-gated throttler for sequential conversion loops.
///
/// Always passes the first (`done <= 1`) and final (`done >= total`) milestones immediately,
/// and throttles intermediate ticks to `min_interval` so formatting & channel overhead stay
/// effectively zero even on 10,000-item loops.
pub(crate) struct ProgressThrottler {
    last_emit: Option<Instant>,
    min_interval: Duration,
}

impl ProgressThrottler {
    #[inline]
    pub(crate) fn new(min_interval: Duration) -> Self {
        Self {
            last_emit: None,
            min_interval,
        }
    }

    #[inline]
    pub(crate) fn default_cadence() -> Self {
        Self::new(DEFAULT_PROGRESS_INTERVAL)
    }

    /// Return `true` when progress should be formatted and emitted for `(done, total)`.
    #[inline]
    pub(crate) fn should_emit(&mut self, done: usize, total: usize) -> bool {
        if done <= 1 || done >= total {
            self.last_emit = Some(Instant::now());
            return true;
        }
        if self
            .last_emit
            .is_none_or(|prev| prev.elapsed() >= self.min_interval)
        {
            self.last_emit = Some(Instant::now());
            true
        } else {
            false
        }
    }

    /// Strided variant that avoids even reading the system clock on non-stride iterations.
    #[inline]
    pub(crate) fn should_emit_strided(&mut self, done: usize, total: usize, stride: usize) -> bool {
        if done <= 1 || done >= total {
            self.last_emit = Some(Instant::now());
            return true;
        }
        if stride > 1 && !done.is_multiple_of(stride) {
            return false;
        }
        if self
            .last_emit
            .is_none_or(|prev| prev.elapsed() >= self.min_interval)
        {
            self.last_emit = Some(Instant::now());
            true
        } else {
            false
        }
    }

    /// Byte-oriented variant for file copies and KFX container streaming.
    #[inline]
    pub(crate) fn should_emit_u64(&mut self, done: u64, total: u64) -> bool {
        if done >= total {
            self.last_emit = Some(Instant::now());
            return true;
        }
        if self
            .last_emit
            .is_none_or(|prev| prev.elapsed() >= self.min_interval)
        {
            self.last_emit = Some(Instant::now());
            true
        } else {
            false
        }
    }
}

/// Format a byte-streaming progress label with clean human units (MB / KB).
pub(crate) fn format_bytes_progress(verb: &str, written: u64, total: u64) -> String {
    let clamped = written.min(total);
    if total >= 1024 * 1024 {
        let done_mb = clamped as f64 / (1024.0 * 1024.0);
        let total_mb = total as f64 / (1024.0 * 1024.0);
        format!("{verb} · {done_mb:.1} / {total_mb:.1} MB")
    } else if total >= 1024 {
        let done_kb = clamped / 1024;
        let total_kb = total / 1024;
        format!("{verb} · {done_kb} / {total_kb} KB")
    } else {
        verb.to_owned()
    }
}

/// Copy a file in 256 KiB chunks with cancellation checks and throttled byte progress.
pub(crate) fn copy_file_with_progress<F>(
    src: &Path,
    dst: &Path,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<u64>
where
    F: FnMut(u64, u64),
{
    let mut reader = File::open(src).with_context(|| format!("Couldn't open {}", src.display()))?;
    let total = reader.metadata().map(|m| m.len()).unwrap_or(0);
    let mut writer =
        File::create(dst).with_context(|| format!("Couldn't create {}", dst.display()))?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut copied = 0u64;
    let mut throttler = ProgressThrottler::default_cadence();
    if total > 0 {
        on_progress(0, total);
    }
    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            bail!("Conversion cancelled.");
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
        copied += n as u64;
        if total > 0 && throttler.should_emit_u64(copied, total) {
            on_progress(copied.min(total), total);
        }
    }
    writer.flush()?;
    if total > 0 {
        on_progress(copied.max(total), copied.max(total));
    }
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_progress_reports_monotonically_and_exits_immediately() {
        let total = 200usize;
        let workers = 4usize;
        let tracker = ParallelProgress::new(total, workers);
        let next = AtomicUsize::new(0);
        let mut updates = Vec::new();

        std::thread::scope(|scope| {
            for _ in 0..workers {
                let t = &tracker;
                let n = &next;
                scope.spawn(move || {
                    let _g = t.worker_guard();
                    loop {
                        let i = n.fetch_add(1, Ordering::Relaxed);
                        if i >= total {
                            break;
                        }
                        t.inc();
                    }
                });
            }
            tracker.wait_and_report(None, Duration::from_millis(20), |done, tot| {
                updates.push((done, tot));
            });
        });

        assert!(!updates.is_empty());
        assert_eq!(updates.last().copied(), Some((total, total)));
        for w in updates.windows(2) {
            assert!(w[1].0 >= w[0].0);
        }
    }

    #[test]
    fn throttler_emits_endpoints_and_formats_byte_progress_cleanly() {
        let mut th = ProgressThrottler::new(Duration::from_secs(60));
        assert!(th.should_emit(1, 100));
        assert!(!th.should_emit(2, 100));
        assert!(!th.should_emit_strided(5, 100, 8));
        assert!(th.should_emit(100, 100));

        assert_eq!(
            format_bytes_progress("Streaming KFX", 2 * 1024 * 1024, 10 * 1024 * 1024),
            "Streaming KFX · 2.0 / 10.0 MB"
        );
        assert_eq!(
            format_bytes_progress("Streaming KFX", 32 * 1024, 128 * 1024),
            "Streaming KFX · 32 / 128 KB"
        );
        assert_eq!(
            format_bytes_progress("Streaming KFX", 256, 512),
            "Streaming KFX"
        );
    }
}
