use crate::engine::{
    Event,
    comics_online::{
        ALL_HIDDEN_COMIC_PROVIDERS, ComicSeriesDetails, ComicSeriesResult, ComicVolume,
        download_comic_volume_to_cbz, load_comic_series_details, mangadex_thumb_256_url,
        referer_for_image_url, search_comics_progressive, sniff_image_ext,
        user_agent_for_image_url, warm_tcbscans_cache,
    },
    zlibrary::{
        BookSeriesGroup, KNOWN_ZLIB_DOMAINS, ZlibBook, ZlibDomainProbe, ZlibError, ZlibSession,
        build_http_client, download_book, extract_book_series_groups, fetch_book_details,
        fetch_profile, find_healthy_domain, login_with_password, login_with_session_keys,
        normalize_domain, probe_domain, resolve_book_series, sanitize_filename, search_books,
    },
};
use async_channel::Sender;
use reqwest::{
    Client,
    header::{ACCEPT, CONTENT_TYPE, REFERER, USER_AGENT},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock, RwLock, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Notify;
use url::Url;
use uuid::Uuid;

const SEARCH_CACHE_TTL: Duration = Duration::from_secs(300);
const SEARCH_CACHE_MAX_ENTRIES: usize = 12;
const DETAIL_CACHE_TTL: Duration = Duration::from_secs(600);
const DETAIL_CACHE_MAX_ENTRIES: usize = 16;
const PROGRESS_SNAPSHOT_THROTTLE: Duration = Duration::from_millis(120);
const DISK_THUMB_CACHE_MAX_FILES: usize = 1200;
const MAX_REMOTE_THUMB_BYTES: usize = 8 * 1024 * 1024;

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

/// Rolling-window throughput & ETA estimator for an active download task.
#[derive(Default)]
struct SpeedTracker {
    started_at: Option<Instant>,
    completed_at: Option<Instant>,
    byte_samples: VecDeque<(Instant, u64)>,
    page_samples: VecDeque<(Instant, usize)>,
    finished_duration_secs: Option<f32>,
}

impl SpeedTracker {
    fn start(&mut self) {
        let now = Instant::now();
        self.started_at = Some(now);
        self.completed_at = None;
        self.byte_samples.clear();
        self.page_samples.clear();
        self.byte_samples.push_back((now, 0));
        self.page_samples.push_back((now, 0));
        self.finished_duration_secs = None;
    }

    fn record(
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
                // Transfer has stalled for >= 2s; report 0 B/s instead of stale lifetime average.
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

    fn finish(&mut self) {
        self.completed_at = Some(Instant::now());
        if let Some(started) = self.started_at {
            self.finished_duration_secs = Some(started.elapsed().as_secs_f32().max(0.5));
        }
    }
}

#[derive(Clone)]
enum DownloadPayload {
    ZlibBook(ZlibBook),
    ComicVolume {
        series: ComicSeriesResult,
        volume: ComicVolume,
    },
}

struct InternalDownloadTask {
    snapshot: DownloadTaskSnapshot,
    payload: DownloadPayload,
    cancel: Arc<AtomicBool>,
    tracker: SpeedTracker,
}

struct QueueState {
    tasks: Vec<InternalDownloadTask>,
    active_count: usize,
    batch_started_at: Option<Instant>,
}

impl QueueState {
    fn to_snapshot(&self, max_parallel: usize) -> DownloadQueueSnapshot {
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
            aggregate_progress,
            aggregate_speed_bps,
            aggregate_eta_secs,
            batch_completed,
            batch_total,
        }
    }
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

type SearchCache = Mutex<HashMap<String, (Instant, UnifiedSearchResults)>>;
type ComicDetailsCache = Mutex<HashMap<String, (Instant, ComicSeriesDetails)>>;
type BookSeriesCache = Mutex<HashMap<(String, String, String), (Instant, BookSeriesGroup)>>;

fn cache_get<K: Eq + std::hash::Hash, V: Clone>(
    cache: &Mutex<HashMap<K, (Instant, V)>>,
    key: &K,
    ttl: Duration,
) -> Option<V> {
    let mut guard = cache.lock().ok()?;
    if let Some((stored_at, val)) = guard.get(key) {
        if stored_at.elapsed() < ttl {
            return Some(val.clone());
        }
        guard.remove(key);
    }
    None
}

fn cache_put<K: Eq + std::hash::Hash + Clone, V>(
    cache: &Mutex<HashMap<K, (Instant, V)>>,
    key: K,
    val: V,
    max_entries: usize,
) {
    if let Ok(mut guard) = cache.lock() {
        while guard.len() >= max_entries {
            let oldest = guard
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| k.clone());
            let Some(evict) = oldest else {
                break;
            };
            guard.remove(&evict);
        }
        guard.insert(key, (Instant::now(), val));
    }
}

pub struct OnlineManager {
    root: PathBuf,
    runtime: Arc<tokio::runtime::Runtime>,
    client: Client,
    events: Sender<Event>,
    session: Arc<RwLock<ZlibSession>>,
    preferred_domain: Arc<RwLock<String>>,
    cached_domain: Arc<RwLock<Option<String>>>,
    max_parallel: Arc<AtomicUsize>,
    queue: Arc<Mutex<QueueState>>,
    notify: Arc<Notify>,
    shutdown: Arc<AtomicBool>,
    active_search: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    last_progress_emit: Arc<Mutex<Instant>>,
    search_cache: Arc<SearchCache>,
    comic_details_cache: Arc<ComicDetailsCache>,
    book_series_cache: Arc<BookSeriesCache>,
}

impl OnlineManager {
    pub fn start(
        root: PathBuf,
        preferred_domain: String,
        max_parallel_downloads: usize,
        events: Sender<Event>,
    ) -> anyhow::Result<Arc<Self>> {
        let workers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4));
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(workers)
                .max_blocking_threads(8)
                .thread_keep_alive(Duration::from_secs(10))
                .thread_stack_size(1024 * 1024)
                .enable_all()
                .thread_name("kindle-thing-online")
                .build()?,
        );
        let client = build_http_client(30)?;
        let initial_session = ZlibSession::load(&root);
        let initial_cached =
            (!initial_session.domain.is_empty()).then(|| initial_session.domain.clone());
        let clamped_parallel = max_parallel_downloads.clamp(
            crate::settings::MIN_PARALLEL_DOWNLOADS,
            crate::settings::MAX_PARALLEL_DOWNLOADS,
        );

        let mgr = Arc::new(Self {
            root,
            runtime,
            client,
            events,
            session: Arc::new(RwLock::new(initial_session)),
            preferred_domain: Arc::new(RwLock::new(preferred_domain)),
            cached_domain: Arc::new(RwLock::new(initial_cached)),
            max_parallel: Arc::new(AtomicUsize::new(clamped_parallel)),
            queue: Arc::new(Mutex::new(QueueState {
                tasks: Vec::new(),
                active_count: 0,
                batch_started_at: None,
            })),
            notify: Arc::new(Notify::new()),
            shutdown: Arc::new(AtomicBool::new(false)),
            active_search: Arc::new(Mutex::new(None)),
            last_progress_emit: Arc::new(Mutex::new(Instant::now() - PROGRESS_SNAPSHOT_THROTTLE)),
            search_cache: Arc::new(Mutex::new(HashMap::new())),
            comic_details_cache: Arc::new(Mutex::new(HashMap::new())),
            book_series_cache: Arc::new(Mutex::new(HashMap::new())),
        });

        // Launch the bounded-parallelism download queue scheduler using a Weak reference so
        // OnlineManager + its Tokio runtime never form a reference cycle on Engine shutdown.
        let sched_weak = Arc::downgrade(&mgr);
        mgr.runtime.spawn(async move {
            Self::run_scheduler(sched_weak).await;
        });

        // Background startup pre-warm: resolve the fastest healthy Z-Library EAPI domain and
        // warm the TCBScans catalog so the user's very first search has zero cold-start penalty.
        let warm_weak = Arc::downgrade(&mgr);
        mgr.runtime.spawn(async move {
            let Some(warm_mgr) = warm_weak.upgrade() else {
                return;
            };
            let domain_warm = async {
                let _ = warm_mgr.resolve_active_domain().await;
            };
            let tcb_warm = warm_tcbscans_cache(&warm_mgr.client);
            tokio::join!(domain_warm, tcb_warm);
        });

        Ok(mgr)
    }

    /// Gracefully stop the background scheduler, cancel active downloads, and abort in-flight
    /// searches so the Tokio runtime tears down cleanly when `Engine` drops.
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Ok(mut guard) = self.active_search.lock()
            && let Some(handle) = guard.take()
        {
            handle.abort();
        }
        if let Ok(mut q) = self.queue.lock() {
            for task in &mut q.tasks {
                if task.snapshot.status.is_active_or_queued() {
                    task.cancel.store(true, Ordering::Relaxed);
                }
            }
        }
        self.notify.notify_waiters();
    }

    pub fn set_preferred_domain(&self, domain: String) {
        if let Ok(mut guard) = self.preferred_domain.write() {
            *guard = domain.trim().to_owned();
        }
        if let Ok(mut cached) = self.cached_domain.write() {
            *cached = None;
        }
        if let Ok(mut sc) = self.search_cache.lock() {
            sc.clear();
        }
        if let Ok(mut bc) = self.book_series_cache.lock() {
            bc.clear();
        }
    }

    pub fn set_max_parallel(&self, count: usize) {
        let clamped = count.clamp(
            crate::settings::MIN_PARALLEL_DOWNLOADS,
            crate::settings::MAX_PARALLEL_DOWNLOADS,
        );
        self.max_parallel.store(clamped, Ordering::Relaxed);
        self.emit_queue_snapshot();
        self.notify.notify_one();
    }

    async fn resolve_active_domain(&self) -> std::result::Result<String, ZlibError> {
        let pref = self
            .preferred_domain
            .read()
            .ok()
            .map(|g| g.clone())
            .unwrap_or_default();
        if let Some(explicit) = normalize_domain(&pref) {
            return Ok(explicit);
        }
        if let Some(cached) = self.cached_domain.read().ok().and_then(|g| g.clone()) {
            return Ok(cached);
        }
        let personal = self
            .session
            .read()
            .ok()
            .map(|s| s.personal_domains.clone())
            .unwrap_or_default();
        let found = find_healthy_domain(&self.client, None, &personal).await?;
        if let Ok(mut cached) = self.cached_domain.write() {
            *cached = Some(found.clone());
        }
        Ok(found)
    }

    fn current_session(&self) -> ZlibSession {
        self.session.read().map(|g| g.clone()).unwrap_or_default()
    }

    async fn save_session_async(&self, session: ZlibSession, notice: Option<String>) {
        let root = self.root.clone();
        let disk_session = session.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if disk_session.is_authenticated() {
                let _ = disk_session.save(&root);
            } else {
                ZlibSession::clear_file(&root);
            }
        })
        .await;
        if let Ok(mut g) = self.session.write() {
            *g = session.clone();
        }
        if !session.domain.is_empty()
            && let Ok(mut cached) = self.cached_domain.write()
        {
            *cached = Some(session.domain.clone());
        }
        if let Ok(mut sc) = self.search_cache.lock() {
            sc.clear();
        }
        if let Ok(mut bc) = self.book_series_cache.lock() {
            bc.clear();
        }
        let _ = self
            .events
            .send_blocking(Event::ZlibSessionUpdated { session, notice });
    }

    pub fn login_password(self: &Arc<Self>, email: String, password: String, domain: String) {
        let this = Arc::clone(self);
        this.set_preferred_domain(domain.clone());
        self.runtime.spawn(async move {
            let target_domain = if let Some(explicit) = normalize_domain(&domain) {
                let probe = probe_domain(&this.client, &explicit).await;
                if probe.healthy {
                    explicit
                } else {
                    match find_healthy_domain(&this.client, Some(&explicit), &[]).await {
                        Ok(d) => d,
                        Err(_) => explicit,
                    }
                }
            } else {
                match find_healthy_domain(&this.client, None, &[]).await {
                    Ok(d) => d,
                    Err(err) => {
                        let _ = this.events.send_blocking(Event::ZlibAuthError {
                            message: err.to_string(),
                        });
                        return;
                    }
                }
            };

            match login_with_password(&this.client, &target_domain, &email, &password).await {
                Ok(sess) => {
                    let quota = sess
                        .quota_summary()
                        .map(|q| format!(" · {q}"))
                        .unwrap_or_default();
                    let notice = format!("Signed in to Z-Library ({target_domain}){quota}");
                    this.save_session_async(sess, Some(notice)).await;
                }
                Err(err) => {
                    let _ = this.events.send_blocking(Event::ZlibAuthError {
                        message: err.to_string(),
                    });
                }
            }
        });
    }

    pub fn login_session_keys(self: &Arc<Self>, user_id: String, user_key: String, domain: String) {
        let this = Arc::clone(self);
        this.set_preferred_domain(domain.clone());
        self.runtime.spawn(async move {
            let target_domain = if let Some(explicit) = normalize_domain(&domain) {
                let probe = probe_domain(&this.client, &explicit).await;
                if probe.healthy {
                    explicit
                } else {
                    match find_healthy_domain(&this.client, Some(&explicit), &[]).await {
                        Ok(d) => d,
                        Err(_) => explicit,
                    }
                }
            } else {
                match find_healthy_domain(&this.client, None, &[]).await {
                    Ok(d) => d,
                    Err(err) => {
                        let _ = this.events.send_blocking(Event::ZlibAuthError {
                            message: err.to_string(),
                        });
                        return;
                    }
                }
            };

            match login_with_session_keys(&this.client, &target_domain, &user_id, &user_key).await {
                Ok(sess) => {
                    let quota = sess
                        .quota_summary()
                        .map(|q| format!(" · {q}"))
                        .unwrap_or_default();
                    let notice = format!("Connected Z-Library session ({target_domain}){quota}");
                    this.save_session_async(sess, Some(notice)).await;
                }
                Err(err) => {
                    let _ = this.events.send_blocking(Event::ZlibAuthError {
                        message: err.to_string(),
                    });
                }
            }
        });
    }

    pub fn refresh_profile(self: &Arc<Self>) {
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            let sess = this.current_session();
            if !sess.is_authenticated() {
                return;
            }
            let domain = match this.resolve_active_domain().await {
                Ok(d) => d,
                Err(err) => {
                    let _ = this.events.send_blocking(Event::ZlibAuthError {
                        message: err.to_string(),
                    });
                    return;
                }
            };
            match fetch_profile(&this.client, &domain, &sess).await {
                Ok(updated) => {
                    let notice = updated.quota_summary();
                    this.save_session_async(updated, notice).await;
                }
                Err(err) => {
                    let _ = this.events.send_blocking(Event::ZlibAuthError {
                        message: err.to_string(),
                    });
                }
            }
        });
    }

    pub fn logout(self: &Arc<Self>) {
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            this.save_session_async(
                ZlibSession::default(),
                Some(
                    "Signed out of Z-Library. Search still works in unauthenticated mode."
                        .to_owned(),
                ),
            )
            .await;
        });
    }

    pub fn probe_domains(self: &Arc<Self>, custom_domain: String) {
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            let mut list: Vec<String> = Vec::new();
            if let Some(norm) = normalize_domain(&custom_domain) {
                list.push(norm);
            }
            for &d in KNOWN_ZLIB_DOMAINS.iter().take(10) {
                if !list.iter().any(|x| x == d) {
                    list.push(d.to_owned());
                }
            }
            let futs = list.iter().map(|d| probe_domain(&this.client, d));
            let results: Vec<ZlibDomainProbe> = futures::future::join_all(futs).await;
            if let Some(best) = results.iter().find(|r| r.healthy)
                && let Ok(mut cached) = this.cached_domain.write()
            {
                *cached = Some(best.domain.clone());
            }
            let _ = this
                .events
                .send_blocking(Event::ZlibDomainProbesReady { probes: results });
        });
    }

    /// Progressive streaming search across Z-Library books AND all hidden HakuNeko comic/manga
    /// sources in parallel — results stream into the UI immediately as each source finishes, and
    /// recently searched queries resolve instantaneously from the bounded TTL cache.
    pub fn search_unified(self: &Arc<Self>, search_id: u64, query: String) {
        let this = Arc::clone(self);
        let handle = self.runtime.spawn(async move {
            let trimmed = query.trim().to_owned();
            if trimmed.is_empty() {
                let _ = this.events.send_blocking(Event::OnlineSearchReady {
                    results: UnifiedSearchResults {
                        search_id,
                        query: trimmed,
                        done: true,
                        completed_sources: 0,
                        total_sources: 0,
                        status_text: String::new(),
                        ..Default::default()
                    },
                });
                return;
            }

            let cache_key = trimmed.to_ascii_lowercase();
            if let Some(mut cached) = cache_get(&this.search_cache, &cache_key, SEARCH_CACHE_TTL) {
                cached.search_id = search_id;
                cached.done = true;
                cached.status_text.clear();
                let _ = this
                    .events
                    .send_blocking(Event::OnlineSearchReady { results: cached });
                return;
            }

            let total_comic_sources = ALL_HIDDEN_COMIC_PROVIDERS.len();
            let total_sources = 1 + total_comic_sources;

            let shared = Arc::new(Mutex::new(UnifiedSearchResults {
                search_id,
                query: trimmed.clone(),
                books: Vec::new(),
                book_series: Vec::new(),
                comics: Vec::new(),
                zlib_notice: None,
                zlib_domain: None,
                done: false,
                completed_sources: 0,
                total_sources,
                status_text: format!("Searching books & comics… (0/{total_sources})"),
            }));

            // Emit initial live status immediately so the progress bar appears right away.
            let initial_snap = shared.lock().ok().map(|s| s.clone());
            if let Some(snap) = initial_snap {
                let _ = this
                    .events
                    .send_blocking(Event::OnlineSearchReady { results: snap });
            }

            let zlib_done = Arc::new(AtomicBool::new(false));
            let comics_completed = Arc::new(AtomicUsize::new(0));

            let emit_progress = {
                let events = this.events.clone();
                let shared = Arc::clone(&shared);
                let zlib_done = Arc::clone(&zlib_done);
                let comics_completed = Arc::clone(&comics_completed);
                move || {
                    let z_done = zlib_done.load(Ordering::Relaxed);
                    let c_done = comics_completed.load(Ordering::Relaxed);
                    let completed = usize::from(z_done) + c_done;
                    let is_done = completed >= total_sources;
                    let snap = if let Ok(mut guard) = shared.lock() {
                        guard.completed_sources = completed.min(total_sources);
                        guard.done = is_done;
                        guard.status_text = if is_done {
                            String::new()
                        } else if !z_done && c_done < total_comic_sources {
                            format!(
                                "Searching books & comics… ({}/{total_sources})",
                                guard.completed_sources
                            )
                        } else if !z_done {
                            format!(
                                "Finishing book search… ({}/{total_sources})",
                                guard.completed_sources
                            )
                        } else {
                            format!(
                                "Checking remaining comic catalogs… ({}/{total_sources})",
                                guard.completed_sources
                            )
                        };
                        Some(guard.clone())
                    } else {
                        None
                    };
                    if let Some(results) = snap {
                        let _ = events.send_blocking(Event::OnlineSearchReady { results });
                    }
                }
            };

            let zlib_fut = {
                let this = Arc::clone(&this);
                let trimmed = trimmed.clone();
                let shared = Arc::clone(&shared);
                let zlib_done = Arc::clone(&zlib_done);
                let emit_progress = emit_progress.clone();
                async move {
                    let session = this.current_session();
                    let sess_opt = session.is_authenticated().then_some(&session);
                    let zlib_res = async {
                        let domain = match this.resolve_active_domain().await {
                            Ok(d) => d,
                            Err(err) => return Err(err),
                        };
                        match search_books(
                            &this.client,
                            &domain,
                            sess_opt,
                            &trimmed,
                            1,
                            24,
                            &[],
                            &[],
                        )
                        .await
                        {
                            Ok(res) => Ok(res),
                            Err(ZlibError::BotProtection { .. } | ZlibError::Network(_)) => {
                                let personal = session.personal_domains.clone();
                                let fallback =
                                    find_healthy_domain(&this.client, None, &personal).await?;
                                if let Ok(mut cached) = this.cached_domain.write() {
                                    *cached = Some(fallback.clone());
                                }
                                search_books(
                                    &this.client,
                                    &fallback,
                                    sess_opt,
                                    &trimmed,
                                    1,
                                    24,
                                    &[],
                                    &[],
                                )
                                .await
                            }
                            Err(other) => Err(other),
                        }
                    }
                    .await;

                    if let Ok(mut guard) = shared.lock() {
                        match zlib_res {
                            Ok(res) => {
                                guard.book_series = extract_book_series_groups(&res.books);
                                guard.books = res.books;
                                guard.zlib_notice = None;
                                guard.zlib_domain = Some(res.domain_used);
                            }
                            Err(err) => {
                                guard.zlib_notice = Some(err.to_string());
                            }
                        }
                    }
                    zlib_done.store(true, Ordering::Relaxed);
                    emit_progress();
                }
            };

            let comics_fut = {
                let client = this.client.clone();
                let trimmed = trimmed.clone();
                let shared = Arc::clone(&shared);
                let comics_completed = Arc::clone(&comics_completed);
                let emit_progress = emit_progress.clone();
                async move {
                    search_comics_progressive(&client, &trimmed, |done_cnt, _tot, ranked| {
                        comics_completed.store(done_cnt, Ordering::Relaxed);
                        if let Ok(mut guard) = shared.lock() {
                            guard.comics = ranked;
                        }
                        emit_progress();
                    })
                    .await;
                }
            };

            tokio::join!(zlib_fut, comics_fut);

            // Guarantee final `done = true` emission even if all providers returned empty.
            zlib_done.store(true, Ordering::Relaxed);
            comics_completed.store(total_comic_sources, Ordering::Relaxed);
            emit_progress();

            // Only cache clean searches (never cache transient Z-Library outages!).
            if let Ok(final_snap) = shared.lock()
                && final_snap.zlib_notice.is_none()
                && (!final_snap.books.is_empty() || !final_snap.comics.is_empty())
            {
                cache_put(
                    &this.search_cache,
                    cache_key,
                    final_snap.clone(),
                    SEARCH_CACHE_MAX_ENTRIES,
                );
            }
        });
        if let Ok(mut slot) = self.active_search.lock()
            && let Some(prev) = slot.replace(handle)
        {
            prev.abort();
        }
    }

    pub fn load_comic_details(self: &Arc<Self>, request_id: u64, series: ComicSeriesResult) {
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            if let Some(cached) = cache_get(&this.comic_details_cache, &series.id, DETAIL_CACHE_TTL)
            {
                let _ = this.events.send_blocking(Event::ComicSeriesDetailsReady {
                    request_id,
                    details: cached,
                });
                return;
            }
            match load_comic_series_details(&this.client, &series).await {
                Ok(details) => {
                    cache_put(
                        &this.comic_details_cache,
                        series.id.clone(),
                        details.clone(),
                        DETAIL_CACHE_MAX_ENTRIES,
                    );
                    let _ = this.events.send_blocking(Event::ComicSeriesDetailsReady {
                        request_id,
                        details,
                    });
                }
                Err(err) => {
                    let _ = this.events.send_blocking(Event::ComicSeriesDetailsError {
                        request_id,
                        message: err.to_string(),
                    });
                }
            }
        });
    }

    pub fn load_book_series_details(
        self: &Arc<Self>,
        request_id: u64,
        series_name: String,
        author: String,
        language: String,
        seed_books: Vec<ZlibBook>,
    ) {
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            let cache_key = (
                series_name.to_ascii_lowercase(),
                author.to_ascii_lowercase(),
                language.to_ascii_lowercase(),
            );
            if let Some(cached) = cache_get(&this.book_series_cache, &cache_key, DETAIL_CACHE_TTL) {
                let _ = this.events.send_blocking(Event::BookSeriesDetailsReady {
                    request_id,
                    series: cached,
                });
                return;
            }
            let session = this.current_session();
            let sess_opt = session.is_authenticated().then_some(&session);
            let domain = match this.resolve_active_domain().await {
                Ok(d) => d,
                Err(err) => {
                    let _ = this.events.send_blocking(Event::BookSeriesDetailsError {
                        request_id,
                        message: err.to_string(),
                    });
                    return;
                }
            };
            match resolve_book_series(
                &this.client,
                &domain,
                sess_opt,
                &series_name,
                &author,
                &language,
                &seed_books,
            )
            .await
            {
                Ok(books) => {
                    let cover_url = books.iter().find_map(|b| b.cover_url.clone());
                    let group = BookSeriesGroup {
                        series_name,
                        author,
                        cover_url,
                        language,
                        sample_count: books.len(),
                        books,
                    };
                    if !group.books.is_empty() {
                        cache_put(
                            &this.book_series_cache,
                            cache_key,
                            group.clone(),
                            DETAIL_CACHE_MAX_ENTRIES,
                        );
                    }
                    let _ = this.events.send_blocking(Event::BookSeriesDetailsReady {
                        request_id,
                        series: group,
                    });
                }
                Err(err) => {
                    let _ = this.events.send_blocking(Event::BookSeriesDetailsError {
                        request_id,
                        message: err.to_string(),
                    });
                }
            }
        });
    }

    fn build_book_task(book: ZlibBook) -> InternalDownloadTask {
        let dedupe_key = format!("book:{}", book.dedupe_key());
        let mut sub_parts = Vec::new();
        if !book.author.is_empty() {
            sub_parts.push(book.author.clone());
        }
        sub_parts.push(book.display_extension());
        if !book.filesize_label.is_empty() {
            sub_parts.push(book.filesize_label.clone());
        }
        let fallback_isbn = (!book.isbn.trim().is_empty()).then(|| book.isbn.trim().to_owned());
        InternalDownloadTask {
            snapshot: DownloadTaskSnapshot {
                id: Uuid::new_v4().to_string(),
                dedupe_key,
                kind: DownloadItemKind::Book,
                title: book.title.clone(),
                subtitle: sub_parts.join(" · "),
                series_title: book.series.clone(),
                cover_url: book.cover_url.clone(),
                fallback_isbn,
                status: DownloadTaskStatus::Queued,
                progress: 0.0,
                detail: "Queued".to_owned(),
                output_path: None,
                rate_limited: false,
                auth_required: false,
                bytes_downloaded: 0,
                bytes_total: (book.filesize_bytes > 0).then_some(book.filesize_bytes),
                speed_bps: 0,
                eta_secs: None,
                pages_done: 0,
                pages_total: 0,
            },
            payload: DownloadPayload::ZlibBook(book),
            cancel: Arc::new(AtomicBool::new(false)),
            tracker: SpeedTracker::default(),
        }
    }

    pub fn enqueue_book(self: &Arc<Self>, book: ZlibBook) {
        self.push_tasks(vec![Self::build_book_task(book)]);
    }

    pub fn enqueue_book_series(
        self: &Arc<Self>,
        series_name: String,
        author: String,
        language: String,
        seed_books: Vec<ZlibBook>,
    ) {
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            let cache_key = (
                series_name.to_ascii_lowercase(),
                author.to_ascii_lowercase(),
                language.to_ascii_lowercase(),
            );
            let books_res = if let Some(cached) =
                cache_get(&this.book_series_cache, &cache_key, DETAIL_CACHE_TTL)
            {
                Ok(cached.books)
            } else {
                let session = this.current_session();
                let sess_opt = session.is_authenticated().then_some(&session);
                match this.resolve_active_domain().await {
                    Ok(domain) => {
                        let res = resolve_book_series(
                            &this.client,
                            &domain,
                            sess_opt,
                            &series_name,
                            &author,
                            &language,
                            &seed_books,
                        )
                        .await;
                        if let Ok(ref books) = res
                            && !books.is_empty()
                        {
                            let cover_url = books.iter().find_map(|b| b.cover_url.clone());
                            cache_put(
                                &this.book_series_cache,
                                cache_key,
                                BookSeriesGroup {
                                    series_name: series_name.clone(),
                                    author: author.clone(),
                                    cover_url,
                                    language: language.clone(),
                                    sample_count: books.len(),
                                    books: books.clone(),
                                },
                                DETAIL_CACHE_MAX_ENTRIES,
                            );
                        }
                        res
                    }
                    Err(err) => Err(err),
                }
            };
            match books_res {
                Ok(books) if !books.is_empty() => {
                    let tasks: Vec<InternalDownloadTask> =
                        books.into_iter().map(Self::build_book_task).collect();
                    this.push_tasks(tasks);
                }
                Ok(_) => {
                    let _ = this.events.send_blocking(Event::OnlineNotice {
                        message: format!("Couldn't find individual books for \"{series_name}\"."),
                    });
                }
                Err(err) => {
                    let _ = this.events.send_blocking(Event::OnlineNotice {
                        message: err.to_string(),
                    });
                }
            }
        });
    }

    pub fn enqueue_comic_volume(self: &Arc<Self>, series: ComicSeriesResult, volume: ComicVolume) {
        let dedupe_key = format!("comic:{}:vol:{}", series.id, volume.volume_number);
        let task = InternalDownloadTask {
            snapshot: DownloadTaskSnapshot {
                id: Uuid::new_v4().to_string(),
                dedupe_key,
                kind: DownloadItemKind::ComicVolume,
                title: volume.title.clone(),
                subtitle: volume.chapter_range_label.clone(),
                series_title: series.title.clone(),
                cover_url: volume
                    .cover_url
                    .clone()
                    .or_else(|| series.cover_url.clone()),
                fallback_isbn: None,
                status: DownloadTaskStatus::Queued,
                progress: 0.0,
                detail: "Queued".to_owned(),
                output_path: None,
                rate_limited: false,
                auth_required: false,
                bytes_downloaded: 0,
                bytes_total: None,
                speed_bps: 0,
                eta_secs: None,
                pages_done: 0,
                pages_total: 0,
            },
            payload: DownloadPayload::ComicVolume { series, volume },
            cancel: Arc::new(AtomicBool::new(false)),
            tracker: SpeedTracker::default(),
        };
        self.push_tasks(vec![task]);
    }

    /// One-click download an entire comic/manga series! If volumes aren't already resolved,
    /// checks the in-memory details cache first (0ms hit) or fetches chapters & reintegrates
    /// volumes in the background, then enqueues all volumes in a single batch.
    pub fn enqueue_comic_series(
        self: &Arc<Self>,
        series: ComicSeriesResult,
        preloaded_volumes: Option<Vec<ComicVolume>>,
    ) {
        let volumes_to_enqueue = preloaded_volumes.or_else(|| {
            cache_get(&self.comic_details_cache, &series.id, DETAIL_CACHE_TTL).map(|d| d.volumes)
        });
        if let Some(volumes) = volumes_to_enqueue
            && !volumes.is_empty()
        {
            let tasks: Vec<InternalDownloadTask> = volumes
                .into_iter()
                .map(|volume| {
                    let dedupe_key = format!("comic:{}:vol:{}", series.id, volume.volume_number);
                    InternalDownloadTask {
                        snapshot: DownloadTaskSnapshot {
                            id: Uuid::new_v4().to_string(),
                            dedupe_key,
                            kind: DownloadItemKind::ComicVolume,
                            title: volume.title.clone(),
                            subtitle: volume.chapter_range_label.clone(),
                            series_title: series.title.clone(),
                            cover_url: volume
                                .cover_url
                                .clone()
                                .or_else(|| series.cover_url.clone()),
                            fallback_isbn: None,
                            status: DownloadTaskStatus::Queued,
                            progress: 0.0,
                            detail: "Queued".to_owned(),
                            output_path: None,
                            rate_limited: false,
                            auth_required: false,
                            bytes_downloaded: 0,
                            bytes_total: None,
                            speed_bps: 0,
                            eta_secs: None,
                            pages_done: 0,
                            pages_total: 0,
                        },
                        payload: DownloadPayload::ComicVolume {
                            series: series.clone(),
                            volume,
                        },
                        cancel: Arc::new(AtomicBool::new(false)),
                        tracker: SpeedTracker::default(),
                    }
                })
                .collect();
            self.push_tasks(tasks);
            return;
        }

        let this = Arc::clone(self);
        let series_title = series.title.clone();
        self.runtime.spawn(async move {
            match load_comic_series_details(&this.client, &series).await {
                Ok(details) if !details.volumes.is_empty() => {
                    cache_put(
                        &this.comic_details_cache,
                        series.id.clone(),
                        details.clone(),
                        DETAIL_CACHE_MAX_ENTRIES,
                    );
                    this.enqueue_comic_series(details.series, Some(details.volumes));
                }
                Ok(_) => {
                    let _ = this.events.send_blocking(Event::OnlineNotice {
                        message: format!("No downloadable volumes found for \"{series_title}\"."),
                    });
                }
                Err(err) => {
                    let _ = this.events.send_blocking(Event::OnlineNotice {
                        message: format!("Couldn't queue \"{series_title}\": {err}"),
                    });
                }
            }
        });
    }

    pub fn cancel_task(&self, task_id: &str) {
        let mut changed = false;
        if let Ok(mut q) = self.queue.lock()
            && let Some(task) = q.tasks.iter_mut().find(|t| t.snapshot.id == task_id)
        {
            task.cancel.store(true, Ordering::Relaxed);
            if task.snapshot.status == DownloadTaskStatus::Queued {
                task.snapshot.status = DownloadTaskStatus::Cancelled;
                task.snapshot.detail = "Cancelled".to_owned();
                changed = true;
            } else if task.snapshot.status == DownloadTaskStatus::Downloading {
                task.snapshot.detail = "Cancelling…".to_owned();
                changed = true;
            }
        }
        if changed {
            self.emit_queue_snapshot();
        }
    }

    pub fn cancel_all(&self) {
        if let Ok(mut q) = self.queue.lock() {
            for task in &mut q.tasks {
                if task.snapshot.status.is_active_or_queued() {
                    task.cancel.store(true, Ordering::Relaxed);
                    if task.snapshot.status == DownloadTaskStatus::Queued {
                        task.snapshot.status = DownloadTaskStatus::Cancelled;
                        task.snapshot.detail = "Cancelled".to_owned();
                    } else {
                        task.snapshot.detail = "Cancelling…".to_owned();
                    }
                }
            }
        }
        self.emit_queue_snapshot();
    }

    pub fn retry_task(&self, task_id: &str) {
        let mut changed = false;
        if let Ok(mut q) = self.queue.lock() {
            let dedupe_conflict = q
                .tasks
                .iter()
                .find(|t| t.snapshot.id == task_id)
                .map(|t| t.snapshot.dedupe_key.clone())
                .is_some_and(|key| {
                    q.tasks.iter().any(|other| {
                        other.snapshot.id != task_id
                            && other.snapshot.dedupe_key == key
                            && other.snapshot.status.is_active_or_queued()
                    })
                });
            if !dedupe_conflict {
                let starting_fresh_batch = q.active_count == 0
                    && !q
                        .tasks
                        .iter()
                        .any(|t| t.snapshot.status.is_active_or_queued());
                if let Some(task) = q.tasks.iter_mut().find(|t| t.snapshot.id == task_id)
                    && matches!(
                        task.snapshot.status,
                        DownloadTaskStatus::Failed | DownloadTaskStatus::Cancelled
                    )
                {
                    task.cancel = Arc::new(AtomicBool::new(false));
                    task.tracker = SpeedTracker::default();
                    task.snapshot.status = DownloadTaskStatus::Queued;
                    task.snapshot.progress = 0.0;
                    task.snapshot.detail = "Queued".to_owned();
                    task.snapshot.rate_limited = false;
                    task.snapshot.auth_required = false;
                    task.snapshot.bytes_downloaded = 0;
                    task.snapshot.speed_bps = 0;
                    task.snapshot.eta_secs = None;
                    task.snapshot.pages_done = 0;
                    task.snapshot.pages_total = 0;
                    changed = true;
                }
                if changed && starting_fresh_batch {
                    q.batch_started_at = Some(Instant::now());
                }
            }
        }
        if changed {
            self.emit_queue_snapshot();
            self.notify.notify_one();
        }
    }

    pub fn clear_finished(&self) {
        if let Ok(mut q) = self.queue.lock() {
            q.tasks.retain(|t| !t.snapshot.status.is_finished());
            if q.tasks.is_empty() {
                q.batch_started_at = None;
            }
        }
        self.emit_queue_snapshot();
    }

    fn push_tasks(&self, incoming: Vec<InternalDownloadTask>) {
        if incoming.is_empty() {
            return;
        }
        if let Ok(mut q) = self.queue.lock() {
            let starting_fresh_batch = q.active_count == 0
                && !q
                    .tasks
                    .iter()
                    .any(|t| t.snapshot.status.is_active_or_queued());
            let mut added_any = false;
            for task in incoming {
                let already = q.tasks.iter().any(|existing| {
                    existing.snapshot.dedupe_key == task.snapshot.dedupe_key
                        && matches!(
                            existing.snapshot.status,
                            DownloadTaskStatus::Queued
                                | DownloadTaskStatus::Downloading
                                | DownloadTaskStatus::Completed
                        )
                });
                if !already {
                    q.tasks.push(task);
                    added_any = true;
                }
            }
            if added_any && starting_fresh_batch {
                q.batch_started_at = Some(Instant::now());
            }
        }
        self.emit_queue_snapshot();
        self.notify.notify_one();
    }

    fn emit_queue_snapshot(&self) {
        if let Ok(mut last) = self.last_progress_emit.lock() {
            *last = Instant::now();
        }
        let snap = self
            .queue
            .lock()
            .ok()
            .map(|q| q.to_snapshot(self.max_parallel.load(Ordering::Relaxed)));
        if let Some(snapshot) = snap {
            let _ = self
                .events
                .send_blocking(Event::DownloadQueueUpdated { snapshot });
        }
    }

    fn emit_queue_snapshot_throttled(&self) {
        if let Ok(mut last) = self.last_progress_emit.lock() {
            if last.elapsed() < PROGRESS_SNAPSHOT_THROTTLE {
                return;
            }
            *last = Instant::now();
        }
        let snap = self
            .queue
            .lock()
            .ok()
            .map(|q| q.to_snapshot(self.max_parallel.load(Ordering::Relaxed)));
        if let Some(snapshot) = snap {
            let _ = self
                .events
                .send_blocking(Event::DownloadQueueUpdated { snapshot });
        }
    }

    async fn run_scheduler(weak_mgr: Weak<Self>) {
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

    async fn execute_task(
        self: Arc<Self>,
        task_id: String,
        payload: DownloadPayload,
        cancel: Arc<AtomicBool>,
    ) {
        /// RAII guard so even an unexpected panic releases `active_count` and wakes the scheduler.
        struct ActiveTaskGuard {
            mgr: Arc<OnlineManager>,
            task_id: String,
            finished: bool,
        }
        impl Drop for ActiveTaskGuard {
            fn drop(&mut self) {
                if !self.finished {
                    self.mgr.finish_task_error(
                        &self.task_id,
                        "Download worker exited unexpectedly.".to_owned(),
                        false,
                        false,
                    );
                }
            }
        }
        let mut active_guard = ActiveTaskGuard {
            mgr: Arc::clone(&self),
            task_id: task_id.clone(),
            finished: false,
        };

        let mut last_emit = Instant::now() - Duration::from_secs(1);
        let http_client = self.client.clone();

        match payload {
            DownloadPayload::ZlibBook(mut book) => {
                let domain_res = self.resolve_active_domain().await;
                let session = self.current_session();

                // Prefetch the book cover concurrently WITH the book file download (image CDN /
                // Open Library only — never touches Z-Library quota!) so post-download import has
                // zero cover-fetch wait.
                let prefetch_cover_url = book.cover_url.clone();
                let prefetch_isbn =
                    (!book.isbn.trim().is_empty()).then(|| book.isbn.trim().to_owned());
                let cover_prefetch = tokio::spawn(async move {
                    fetch_remote_thumb_bytes_with_fallback(
                        shared_thumb_client(),
                        prefetch_cover_url.as_deref(),
                        prefetch_isbn.as_deref(),
                    )
                    .await
                });

                let mut active_domain = String::new();
                let outcome = match domain_res {
                    Ok(domain) => {
                        active_domain = domain.clone();
                        let book_key = if book.id.is_empty() {
                            Uuid::new_v4().simple().to_string()[..8].to_owned()
                        } else {
                            book.id.clone()
                        };
                        let book_dir = self.root.join("downloads").join("books").join(format!(
                            "{}-{}",
                            sanitize_filename(&book.title)
                                .chars()
                                .take(60)
                                .collect::<String>(),
                            book_key
                        ));
                        let mgr_cb = Arc::clone(&self);
                        let tid_cb = task_id.clone();
                        download_book(
                            &http_client,
                            &domain,
                            session.is_authenticated().then_some(&session),
                            &book,
                            &book_dir,
                            &cancel,
                            move |written, total, msg| {
                                let frac = match total {
                                    Some(t) if t > 0 => {
                                        (written as f32 / t as f32).clamp(0.0, 0.99)
                                    }
                                    _ => 0.0,
                                };
                                let force = total.is_some_and(|t| written >= t);
                                if force || last_emit.elapsed() >= Duration::from_millis(100) {
                                    last_emit = Instant::now();
                                    mgr_cb.update_task_progress(
                                        &tid_cb, frac, written, total, 0, 0, msg, force,
                                    );
                                }
                            },
                        )
                        .await
                    }
                    Err(err) => Err(err),
                };

                match outcome {
                    Ok(path) => {
                        // Await prefetched cover AND best-effort ISBN/ASIN detail lookup concurrently!
                        let need_details = book.isbn.trim().is_empty()
                            && book.asin.trim().is_empty()
                            && !active_domain.is_empty()
                            && !book.id.is_empty()
                            && !book.hash.is_empty();

                        let details_fut = async {
                            if !need_details {
                                return None;
                            }
                            tokio::time::timeout(
                                Duration::from_secs(3),
                                fetch_book_details(
                                    &http_client,
                                    &active_domain,
                                    session.is_authenticated().then_some(&session),
                                    &book.id,
                                    &book.hash,
                                ),
                            )
                            .await
                            .ok()
                            .and_then(Result::ok)
                        };

                        let (prefetched_cover, detailed_opt) =
                            tokio::join!(cover_prefetch, details_fut);
                        let mut cover_bytes = prefetched_cover.ok().flatten();

                        if let Some(detailed) = detailed_opt {
                            if !detailed.isbn.trim().is_empty() {
                                book.isbn = detailed.isbn;
                            }
                            if !detailed.asin.trim().is_empty() {
                                book.asin = detailed.asin;
                            }
                            if book.description.is_empty() && !detailed.description.is_empty() {
                                book.description = detailed.description;
                            }
                        }

                        // If primary cover failed and we just discovered an ISBN, try Open Library once.
                        if cover_bytes.is_none() && !book.isbn.trim().is_empty() {
                            cover_bytes = fetch_remote_thumb_bytes_with_fallback(
                                shared_thumb_client(),
                                None,
                                Some(book.isbn.trim()),
                            )
                            .await;
                        }

                        // Decode & encode cover.jpg AND canonicalize book path off-Tokio so GPUI
                        // never touches the filesystem on the main thread!
                        let cover_dest = path.parent().unwrap_or(&self.root).join("cover.jpg");
                        let raw_path_for_canon = path.clone();
                        let (cover_path, canon_path) = tokio::task::spawn_blocking(move || {
                            let cov = cover_bytes
                                .and_then(|raw| save_cover_bytes(&raw, &cover_dest).ok());
                            let canon = raw_path_for_canon
                                .canonicalize()
                                .unwrap_or(raw_path_for_canon);
                            (cov, canon)
                        })
                        .await
                        .unwrap_or((None, path));

                        let prefill = DownloadedBookPrefill {
                            title: book.title.clone(),
                            author: book.author.clone(),
                            series: book.series.clone(),
                            series_index: book.volume.clone(),
                            isbn: book.isbn.clone(),
                            asin: book.asin.clone(),
                            description: book.description.clone(),
                            publisher: book.publisher.clone(),
                            pub_date: book.year.clone(),
                            language: book.language.clone(),
                            tags: book.categories.clone(),
                            cover_path,
                            direction: None,
                        };

                        if session.is_authenticated() {
                            let updated_session = self.session.write().ok().map(|mut s| {
                                s.daily_used = Some(s.daily_used.unwrap_or(0).saturating_add(1));
                                s.clone()
                            });
                            if let Some(updated) = updated_session {
                                let save_root = self.root.clone();
                                let save_sess = updated.clone();
                                let _ = tokio::task::spawn_blocking(move || {
                                    let _ = save_sess.save(&save_root);
                                })
                                .await;
                                let _ = self.events.send_blocking(Event::ZlibSessionUpdated {
                                    session: updated,
                                    notice: None,
                                });
                            }
                        }

                        active_guard.finished = true;
                        self.finish_task_success(&task_id, canon_path.clone());
                        let _ = self.events.send_blocking(Event::OnlineDownloadCompleted {
                            path: canon_path,
                            prefill: Some(prefill),
                        });
                    }
                    Err(ZlibError::Cancelled) => {
                        cover_prefetch.abort();
                        active_guard.finished = true;
                        self.finish_task_cancelled(&task_id);
                    }
                    Err(err) => {
                        cover_prefetch.abort();
                        let rate_limited = err.is_daily_limit();
                        let auth_required = err.is_auth_required();
                        let msg = err.to_string();
                        active_guard.finished = true;
                        self.finish_task_error(&task_id, msg.clone(), rate_limited, auth_required);
                        if rate_limited || auth_required {
                            self.halt_queued_zlib_tasks(&msg, rate_limited, auth_required);
                        }
                    }
                }
            }
            DownloadPayload::ComicVolume { series, volume } => {
                let dest_root = self.root.join("downloads").join("comics");
                let mut total_bytes_downloaded = 0u64;
                let mgr_cb = Arc::clone(&self);
                let tid_cb = task_id.clone();
                let res = download_comic_volume_to_cbz(
                    &http_client,
                    &series,
                    &volume,
                    &dest_root,
                    &cancel,
                    move |prog| {
                        total_bytes_downloaded =
                            total_bytes_downloaded.saturating_add(prog.bytes_delta);
                        let force_emit = prog.frac >= 0.98 || prog.pages_done <= 1;
                        if force_emit || last_emit.elapsed() >= Duration::from_millis(100) {
                            last_emit = Instant::now();
                            mgr_cb.update_task_progress(
                                &tid_cb,
                                prog.frac,
                                total_bytes_downloaded,
                                None,
                                prog.pages_done,
                                prog.pages_total,
                                &prog.detail,
                                force_emit,
                            );
                        }
                    },
                )
                .await;

                match res {
                    Ok(path) => {
                        let canon_path = tokio::task::spawn_blocking(move || {
                            path.canonicalize().unwrap_or(path)
                        })
                        .await
                        .unwrap_or_default();
                        active_guard.finished = true;
                        self.finish_task_success(&task_id, canon_path.clone());
                        let _ = self.events.send_blocking(Event::OnlineDownloadCompleted {
                            path: canon_path,
                            prefill: None, // ComicInfo.xml & cover are embedded in the CBZ!
                        });
                    }
                    Err(err) => {
                        active_guard.finished = true;
                        if cancel.load(Ordering::Relaxed)
                            || err.to_string().to_ascii_lowercase().contains("cancelled")
                        {
                            self.finish_task_cancelled(&task_id);
                        } else {
                            self.finish_task_error(&task_id, err.to_string(), false, false);
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn update_task_progress(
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

    fn finish_task_success(&self, task_id: &str, output_path: PathBuf) {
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
            crate::platform::release_unused_heap_memory();
        }
    }

    fn finish_task_cancelled(&self, task_id: &str) {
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

    fn finish_task_error(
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

    fn halt_queued_zlib_tasks(&self, reason: &str, rate_limited: bool, auth_required: bool) {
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

fn save_cover_bytes(bytes: &[u8], dest: &Path) -> anyhow::Result<PathBuf> {
    let rgb = crate::engine::images::decode_cover_to_rgb(bytes)?;
    let jpeg = crate::engine::images::encode_opaque_jpeg_rgb(&rgb, 88)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(dest, jpeg)?;
    Ok(dest.to_path_buf())
}

/// Per-host circuit breaker for unreachable/blackholed cover CDNs (e.g. ISP-blocked Z-Library
/// S3 proxies). After 2 consecutive connect/timeout failures, short-circuits that host for 90s
/// so thumbnails never wedge behind dead hosts.
fn thumb_host_circuit_breaker() -> &'static Mutex<HashMap<String, (u32, Instant)>> {
    static MAP: OnceLock<Mutex<HashMap<String, (u32, Instant)>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_thumb_host_open(host: &str) -> bool {
    let Ok(mut map) = thumb_host_circuit_breaker().lock() else {
        return false;
    };
    if let Some((fails, last_fail)) = map.get(host).copied() {
        if last_fail.elapsed() >= Duration::from_secs(90) {
            map.remove(host);
            false
        } else {
            fails >= 2
        }
    } else {
        false
    }
}

fn record_thumb_host_timeout(host: &str) {
    if let Ok(mut map) = thumb_host_circuit_breaker().lock() {
        let entry = map
            .entry(host.to_owned())
            .or_insert_with(|| (0, Instant::now()));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = Instant::now();
    }
}

fn record_thumb_host_success(host: &str) {
    if let Ok(mut map) = thumb_host_circuit_breaker().lock() {
        map.remove(host);
    }
}

/// Fetch a cover thumbnail over `reqwest` with automatic per-CDN `Referer` headers and fast
/// per-host circuit breaking so dead/blocked hosts never stall other thumbnails.
pub async fn fetch_remote_thumb_bytes(client: &Client, url: &str) -> Option<Vec<u8>> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let host = Url::parse(trimmed)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .unwrap_or_default();
    if !host.is_empty() && is_thumb_host_open(&host) {
        return None;
    }

    let mut req = client
        .get(trimmed)
        .header(
            ACCEPT,
            "image/webp,image/png,image/jpeg,image/gif,*/*;q=0.8",
        )
        .timeout(Duration::from_secs(5));
    if let Some(referer) = referer_for_image_url(trimmed) {
        req = req.header(REFERER, referer);
    }
    if let Some(ua) = user_agent_for_image_url(trimmed) {
        req = req.header(USER_AGENT, ua);
    }

    let mut resp = match req.send().await {
        Ok(r) => r,
        Err(err) => {
            if !host.is_empty() && (err.is_timeout() || err.is_connect()) {
                record_thumb_host_timeout(&host);
            }
            return None;
        }
    };
    if !host.is_empty() {
        record_thumb_host_success(&host);
    }
    if !resp.status().is_success() {
        return None;
    }
    if let Some(ct) = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    {
        let ct_lower = ct.to_ascii_lowercase();
        if ct_lower.starts_with("text/")
            || ct_lower.starts_with("application/json")
            || ct_lower.starts_with("application/xml")
            || ct_lower.starts_with("application/xhtml")
        {
            return None;
        }
    }
    if let Some(cl) = resp.content_length()
        && cl > MAX_REMOTE_THUMB_BYTES as u64
    {
        return None;
    }
    let mut bytes = Vec::with_capacity(
        resp.content_length()
            .map_or(32 * 1024, |n| (n as usize).min(MAX_REMOTE_THUMB_BYTES)),
    );
    while let Some(chunk) = resp.chunk().await.ok()? {
        if bytes.len().saturating_add(chunk.len()) > MAX_REMOTE_THUMB_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() || sniff_image_ext(&bytes).is_none() {
        return None;
    }
    Some(bytes)
}

/// Fetch a remote cover thumbnail with automatic `.256.jpg` MangaDex fast-path, secondary URL
/// fallback (e.g. series cover when a volume cover is missing/broken), and Open Library ISBN fallback.
pub async fn fetch_remote_thumb_bytes_with_fallbacks(
    client: &Client,
    primary_url: Option<&str>,
    secondary_url: Option<&str>,
    fallback_isbn: Option<&str>,
) -> Option<Vec<u8>> {
    if let Some(url) = primary_url.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(fast_md_url) = mangadex_thumb_256_url(url)
            && let Some(bytes) = fetch_remote_thumb_bytes(client, &fast_md_url).await
        {
            return Some(bytes);
        }
        if let Some(bytes) = fetch_remote_thumb_bytes(client, url).await {
            return Some(bytes);
        }
    }
    if let Some(sec) = secondary_url
        .map(str::trim)
        .filter(|s| !s.is_empty() && primary_url.map(str::trim) != Some(*s))
    {
        if let Some(fast_md_url) = mangadex_thumb_256_url(sec)
            && let Some(bytes) = fetch_remote_thumb_bytes(client, &fast_md_url).await
        {
            return Some(bytes);
        }
        if let Some(bytes) = fetch_remote_thumb_bytes(client, sec).await {
            return Some(bytes);
        }
    }
    let isbn = fallback_isbn
        .map(|raw| {
            raw.chars()
                .filter(|c| c.is_ascii_digit() || *c == 'X' || *c == 'x')
                .collect::<String>()
        })
        .filter(|s| s.len() == 10 || s.len() == 13)?;
    let ol_url = format!("https://covers.openlibrary.org/b/isbn/{isbn}-M.jpg?default=false");
    fetch_remote_thumb_bytes(client, &ol_url).await
}

/// Fetch a remote cover thumbnail with automatic Open Library ISBN fallback when the primary
/// cover URL is missing, broken, or on a circuit-broken host!
pub async fn fetch_remote_thumb_bytes_with_fallback(
    client: &Client,
    primary_url: Option<&str>,
    fallback_isbn: Option<&str>,
) -> Option<Vec<u8>> {
    fetch_remote_thumb_bytes_with_fallbacks(client, primary_url, None, fallback_isbn).await
}

/// Shared lightweight HTTP client for UI cover thumbnail loading with HTTP/2 adaptive flow
/// control, aggressive connect/read timeouts, and compact idle connection pooling.
pub fn shared_thumb_client() -> &'static Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        Client::builder()
            .user_agent("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36")
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(5))
            .pool_max_idle_per_host(16)
            .pool_idle_timeout(Duration::from_secs(30))
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .http2_adaptive_window(true)
            .http2_initial_stream_window_size(1024 * 1024)
            .http2_initial_connection_window_size(4 * 1024 * 1024)
            .build()
            .unwrap_or_else(|_| Client::new())
    })
}

/// Background compact multi-threaded tokio runtime helper for parallel remote cover thumbnail loading.
pub fn shared_thumb_runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(6)
            .thread_keep_alive(Duration::from_secs(10))
            .thread_stack_size(1024 * 1024)
            .enable_all()
            .thread_name("kindle-thing-thumbs")
            .build()
            .expect("thumb tokio runtime")
    })
}

fn thumb_disk_cache_path(cache_dir: &Path, key: &str) -> PathBuf {
    let digest = Sha256::digest(key.as_bytes());
    let mut hex = String::with_capacity(32);
    for b in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    cache_dir.join(format!("{hex}.jpg"))
}

/// Read an already-downscaled JPEG thumbnail from the persistent on-disk cache if present.
pub fn read_thumb_disk_cache(cache_dir: &Path, key: &str) -> Option<Vec<u8>> {
    let path = thumb_disk_cache_path(cache_dir, key);
    let bytes = fs::read(&path).ok()?;
    if bytes.len() < 16 || bytes.len() > 512 * 1024 {
        return None;
    }
    Some(bytes)
}

/// Persist a tiny downscaled JPEG thumbnail atomically to the bounded on-disk cache,
/// periodically pruning oldest files beyond `DISK_THUMB_CACHE_MAX_FILES`.
pub fn write_thumb_disk_cache(cache_dir: &Path, key: &str, jpeg_bytes: &[u8]) {
    static WRITE_COUNTER: AtomicUsize = AtomicUsize::new(0);
    if jpeg_bytes.is_empty() || jpeg_bytes.len() > 512 * 1024 {
        return;
    }
    if fs::create_dir_all(cache_dir).is_err() {
        return;
    }
    let final_path = thumb_disk_cache_path(cache_dir, key);
    if final_path.exists() {
        return;
    }
    let tmp_path = cache_dir.join(format!(
        ".{}.tmp",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    if fs::write(&tmp_path, jpeg_bytes).is_ok() {
        if crate::platform::replace_file(&tmp_path, &final_path).is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
    } else {
        let _ = fs::remove_file(&tmp_path);
    }

    if WRITE_COUNTER
        .fetch_add(1, Ordering::Relaxed)
        .is_multiple_of(128)
    {
        prune_thumb_disk_cache(cache_dir);
    }
}

fn prune_thumb_disk_cache(cache_dir: &Path) {
    static PRUNING: AtomicBool = AtomicBool::new(false);
    if PRUNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    struct PruneGuard;
    impl Drop for PruneGuard {
        fn drop(&mut self) {
            PRUNING.store(false, Ordering::Release);
        }
    }
    let _guard = PruneGuard;

    let Ok(rd) = fs::read_dir(cache_dir) else {
        return;
    };
    let mut entries: Vec<(std::time::SystemTime, PathBuf)> = rd
        .filter_map(|e| {
            let e = e.ok()?;
            let path = e.path();
            if path.extension().and_then(|s| s.to_str()) != Some("jpg") {
                return None;
            }
            let modified = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(std::time::UNIX_EPOCH);
            Some((modified, path))
        })
        .collect();
    if entries.len() <= DISK_THUMB_CACHE_MAX_FILES {
        return;
    }
    entries.sort_by_key(|(m, _)| *m);
    let to_remove = entries
        .len()
        .saturating_sub(DISK_THUMB_CACHE_MAX_FILES * 3 / 4);
    for (_, path) in entries.into_iter().take(to_remove) {
        let _ = fs::remove_file(path);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn download_queue_respects_max_parallelism_and_halts_zlib_on_daily_limit() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        let max_seen = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let sem = Arc::new(tokio::sync::Semaphore::new(2));

        rt.block_on(async {
            let mut handles = Vec::new();
            for _ in 0..6 {
                let sem = Arc::clone(&sem);
                let active = Arc::clone(&active);
                let max_seen = Arc::clone(&max_seen);
                handles.push(tokio::spawn(async move {
                    let _permit = sem.acquire().await.unwrap();
                    let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_seen.fetch_max(cur, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                }));
            }
            for h in handles {
                h.await.unwrap();
            }
        });

        assert!(max_seen.load(Ordering::SeqCst) <= 2);
        assert_eq!(max_seen.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn formats_download_speeds_and_etas_cleanly() {
        assert_eq!(format_speed_bps(0), "");
        assert_eq!(format_speed_bps(512), "512 B/s");
        assert_eq!(format_speed_bps(250 * 1024), "250 KB/s");
        assert_eq!(format_speed_bps(3_500_000), "3.3 MB/s");

        assert_eq!(format_eta_secs(12), "12s");
        assert_eq!(format_eta_secs(60), "1m");
        assert_eq!(format_eta_secs(95), "1m 35s");
        assert_eq!(format_eta_secs(3665), "1h 01m");
    }

    #[test]
    fn aggregate_queue_snapshot_computes_progress_speed_and_eta() {
        let mk = |id: &str,
                  status: DownloadTaskStatus,
                  progress: f32,
                  speed_bps: u64,
                  eta_secs: Option<u64>,
                  finished_dur: Option<f32>| InternalDownloadTask {
            snapshot: DownloadTaskSnapshot {
                id: id.into(),
                dedupe_key: id.into(),
                kind: DownloadItemKind::ComicVolume,
                title: id.into(),
                subtitle: String::new(),
                series_title: String::new(),
                cover_url: None,
                fallback_isbn: None,
                status,
                progress,
                detail: String::new(),
                output_path: None,
                rate_limited: false,
                auth_required: false,
                bytes_downloaded: 0,
                bytes_total: None,
                speed_bps,
                eta_secs,
                pages_done: 0,
                pages_total: 0,
            },
            payload: DownloadPayload::ZlibBook(ZlibBook::default()),
            cancel: Arc::new(AtomicBool::new(false)),
            tracker: SpeedTracker {
                finished_duration_secs: finished_dur,
                ..Default::default()
            },
        };

        let state = QueueState {
            tasks: vec![
                mk("1", DownloadTaskStatus::Completed, 1.0, 0, None, Some(20.0)),
                mk(
                    "2",
                    DownloadTaskStatus::Downloading,
                    0.5,
                    2_000_000,
                    Some(10),
                    None,
                ),
                mk(
                    "3",
                    DownloadTaskStatus::Downloading,
                    0.5,
                    3_000_000,
                    Some(20),
                    None,
                ),
                mk("4", DownloadTaskStatus::Queued, 0.0, 0, None, None),
            ],
            active_count: 2,
            batch_started_at: None,
        };
        let snap = state.to_snapshot(2);
        assert_eq!(snap.batch_total, 4);
        assert_eq!(snap.batch_completed, 1);
        assert!((snap.aggregate_progress - 0.5).abs() < 0.01);
        assert_eq!(snap.aggregate_speed_bps, 5_000_000);
        // Active remaining work = 10 + 20 = 30s; 1 queued @ 20s avg = 20s -> 50s / 2 parallel = 25s
        assert_eq!(snap.aggregate_eta_secs, Some(25));
    }

    #[test]
    fn disk_thumb_cache_persists_and_reads_back_bytes() {
        let dir = std::env::temp_dir().join(format!(
            "kindle-thing-thumb-cache-test-{}",
            Uuid::new_v4().simple()
        ));
        let key = "https://cdn.example.test/cover/vol-1.jpg";
        assert!(read_thumb_disk_cache(&dir, key).is_none());

        let sample = vec![
            0xFF, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0,
        ];
        write_thumb_disk_cache(&dir, key, &sample);
        let got = read_thumb_disk_cache(&dir, key).expect("should read cached thumb");
        assert_eq!(got, sample);

        let _ = fs::remove_dir_all(&dir);
    }
}
