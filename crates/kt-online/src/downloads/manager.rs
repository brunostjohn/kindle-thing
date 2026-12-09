//! `OnlineManager` lifecycle, Tokio runtime ownership, domain resolution, and Z-Library auth.

use super::{
    cache::{BookSeriesCache, ComicDetailsCache, PROGRESS_SNAPSHOT_THROTTLE, SearchCache},
    events::{OnlineEvent, OnlineEventSink},
    queue::QueueState,
};
use crate::{
    comics_online::warm_tcbscans_cache,
    zlibrary::{
        KNOWN_ZLIB_DOMAINS, ZlibDomainProbe, ZlibError, ZlibSession, build_http_client,
        fetch_profile, find_healthy_domain, login_with_password, login_with_session_keys,
        normalize_domain, probe_domain,
    },
};
use kt_core::settings::{MAX_PARALLEL_DOWNLOADS, MIN_PARALLEL_DOWNLOADS};
use reqwest::Client;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Notify;

pub struct OnlineManager {
    pub(super) root: PathBuf,
    pub(super) runtime: Arc<tokio::runtime::Runtime>,
    pub(super) client: Client,
    pub(super) events: OnlineEventSink,
    pub(super) session: Arc<RwLock<ZlibSession>>,
    pub(super) preferred_domain: Arc<RwLock<String>>,
    pub(super) cached_domain: Arc<RwLock<Option<String>>>,
    pub(super) max_parallel: Arc<AtomicUsize>,
    pub(super) queue: Arc<Mutex<QueueState>>,
    pub(super) notify: Arc<Notify>,
    pub(super) shutdown: Arc<AtomicBool>,
    pub(super) active_search: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    pub(super) last_progress_emit: Arc<Mutex<Instant>>,
    pub(super) search_cache: Arc<SearchCache>,
    pub(super) comic_details_cache: Arc<ComicDetailsCache>,
    pub(super) book_series_cache: Arc<BookSeriesCache>,
}

impl OnlineManager {
    pub fn start<F>(
        root: PathBuf,
        preferred_domain: String,
        max_parallel_downloads: usize,
        on_event: F,
    ) -> anyhow::Result<Arc<Self>>
    where
        F: Fn(OnlineEvent) + Send + Sync + 'static,
    {
        Self::start_with_sink(
            root,
            preferred_domain,
            max_parallel_downloads,
            OnlineEventSink::new(on_event),
        )
    }

    pub fn start_with_sender(
        root: PathBuf,
        preferred_domain: String,
        max_parallel_downloads: usize,
        events: async_channel::Sender<OnlineEvent>,
    ) -> anyhow::Result<Arc<Self>> {
        Self::start_with_sink(
            root,
            preferred_domain,
            max_parallel_downloads,
            OnlineEventSink::from_sender(events),
        )
    }

    pub fn start_with_sink(
        root: PathBuf,
        preferred_domain: String,
        max_parallel_downloads: usize,
        events: OnlineEventSink,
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
        let clamped_parallel =
            max_parallel_downloads.clamp(MIN_PARALLEL_DOWNLOADS, MAX_PARALLEL_DOWNLOADS);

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
        // OnlineManager + its Tokio runtime never form a reference cycle on shutdown.
        let sched_weak = Arc::downgrade(&mgr);
        mgr.runtime.spawn(async move {
            Self::run_scheduler(sched_weak).await;
        });

        // Background startup pre-warm: resolve the fastest healthy Z-Library EAPI domain and
        // warm cached background comic catalog indexes so first search has zero cold-start wait.
        let warm_weak = Arc::downgrade(&mgr);
        mgr.runtime.spawn(async move {
            let Some(warm_mgr) = warm_weak.upgrade() else {
                return;
            };
            let domain_warm = async {
                let _ = warm_mgr.resolve_active_domain().await;
            };
            let catalog_warm = warm_tcbscans_cache(&warm_mgr.client);
            tokio::join!(domain_warm, catalog_warm);
        });

        Ok(mgr)
    }

    /// Gracefully stop the background scheduler, cancel active downloads, and abort in-flight
    /// searches so the Tokio runtime tears down cleanly when the owner drops.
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
        let clamped = count.clamp(MIN_PARALLEL_DOWNLOADS, MAX_PARALLEL_DOWNLOADS);
        self.max_parallel.store(clamped, Ordering::Relaxed);
        self.emit_queue_snapshot();
        self.notify.notify_one();
    }

    pub(super) async fn resolve_active_domain(&self) -> std::result::Result<String, ZlibError> {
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

    pub(super) fn current_session(&self) -> ZlibSession {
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
        self.events
            .emit(OnlineEvent::ZlibSessionUpdated { session, notice });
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
                        this.events.emit(OnlineEvent::ZlibAuthError {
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
                    this.events.emit(OnlineEvent::ZlibAuthError {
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
                        this.events.emit(OnlineEvent::ZlibAuthError {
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
                    this.events.emit(OnlineEvent::ZlibAuthError {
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
                    this.events.emit(OnlineEvent::ZlibAuthError {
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
                    this.events.emit(OnlineEvent::ZlibAuthError {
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
            this.events
                .emit(OnlineEvent::ZlibDomainProbesReady { probes: results });
        });
    }
}
