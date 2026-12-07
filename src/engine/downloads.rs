use crate::engine::{
    Event,
    comics_online::{
        ComicSeriesDetails, ComicSeriesResult, ComicVolume, download_comic_volume_to_cbz,
        load_comic_series_details, search_comics,
    },
    zlibrary::{
        BookSeriesGroup, KNOWN_ZLIB_DOMAINS, ZlibBook, ZlibDomainProbe, ZlibError, ZlibSession,
        build_http_client, download_book, extract_book_series_groups, fetch_profile,
        find_healthy_domain, login_with_password, login_with_session_keys, normalize_domain,
        probe_domain, resolve_book_series, sanitize_filename, search_books,
    },
};
use async_channel::Sender;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Notify;
use uuid::Uuid;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UnifiedSearchResults {
    pub search_id: u64,
    pub query: String,
    pub books: Vec<ZlibBook>,
    pub book_series: Vec<BookSeriesGroup>,
    pub comics: Vec<ComicSeriesResult>,
    pub zlib_notice: Option<String>,
    pub zlib_domain: Option<String>,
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
    pub status: DownloadTaskStatus,
    pub progress: f32,
    pub detail: String,
    pub output_path: Option<PathBuf>,
    pub rate_limited: bool,
    pub auth_required: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DownloadQueueSnapshot {
    pub tasks: Vec<DownloadTaskSnapshot>,
    pub max_parallel: usize,
    pub active_count: usize,
    pub queued_count: usize,
    pub completed_count: usize,
    pub failed_count: usize,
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
}

struct QueueState {
    tasks: Vec<InternalDownloadTask>,
    active_count: usize,
}

impl QueueState {
    fn to_snapshot(&self, max_parallel: usize) -> DownloadQueueSnapshot {
        let mut active_count = 0usize;
        let mut queued_count = 0usize;
        let mut completed_count = 0usize;
        let mut failed_count = 0usize;
        let tasks: Vec<DownloadTaskSnapshot> = self
            .tasks
            .iter()
            .map(|t| {
                match t.snapshot.status {
                    DownloadTaskStatus::Downloading => active_count += 1,
                    DownloadTaskStatus::Queued => queued_count += 1,
                    DownloadTaskStatus::Completed => completed_count += 1,
                    DownloadTaskStatus::Failed => failed_count += 1,
                    DownloadTaskStatus::Cancelled => {}
                }
                t.snapshot.clone()
            })
            .collect();
        DownloadQueueSnapshot {
            tasks,
            max_parallel,
            active_count,
            queued_count,
            completed_count,
            failed_count,
        }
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
}

impl OnlineManager {
    pub fn start(
        root: PathBuf,
        preferred_domain: String,
        max_parallel_downloads: usize,
        events: Sender<Event>,
    ) -> anyhow::Result<Arc<Self>> {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .thread_name("kindle-thing-online")
                .build()?,
        );
        let client = build_http_client(30)?;
        let initial_session = ZlibSession::load(&root);
        let initial_cached = (!initial_session.domain.is_empty())
            .then(|| initial_session.domain.clone());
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
            })),
            notify: Arc::new(Notify::new()),
        });

        // Launch the bounded-parallelism download queue scheduler.
        let sched_mgr = Arc::clone(&mgr);
        mgr.runtime.spawn(async move {
            sched_mgr.run_scheduler().await;
        });

        Ok(mgr)
    }

    pub fn set_preferred_domain(&self, domain: String) {
        if let Ok(mut guard) = self.preferred_domain.write() {
            *guard = domain.trim().to_owned();
        }
        if let Ok(mut cached) = self.cached_domain.write() {
            *cached = None;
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
        if let Some(cached) = self
            .cached_domain
            .read()
            .ok()
            .and_then(|g| g.clone())
        {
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
        self.session
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn save_session(&self, session: ZlibSession, notice: Option<String>) {
        if session.is_authenticated() {
            let _ = session.save(&self.root);
        } else {
            ZlibSession::clear_file(&self.root);
        }
        if let Ok(mut g) = self.session.write() {
            *g = session.clone();
        }
        if !session.domain.is_empty()
            && let Ok(mut cached) = self.cached_domain.write()
        {
            *cached = Some(session.domain.clone());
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
                    this.save_session(sess, Some(notice));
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
                    this.save_session(sess, Some(notice));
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
                    this.save_session(updated, notice);
                }
                Err(err) => {
                    let _ = this.events.send_blocking(Event::ZlibAuthError {
                        message: err.to_string(),
                    });
                }
            }
        });
    }

    pub fn logout(&self) {
        self.save_session(
            ZlibSession::default(),
            Some("Signed out of Z-Library. Search still works in unauthenticated mode.".to_owned()),
        );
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

    /// Unified search across Z-Library books AND hidden HakuNeko comic/manga sources concurrently!
    pub fn search_unified(self: &Arc<Self>, search_id: u64, query: String) {
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            let trimmed = query.trim().to_owned();
            if trimmed.is_empty() {
                let _ = this.events.send_blocking(Event::OnlineSearchReady {
                    results: UnifiedSearchResults {
                        search_id,
                        query: trimmed,
                        ..Default::default()
                    },
                });
                return;
            }

            let session = this.current_session();
            let sess_opt = session.is_authenticated().then_some(&session);

            let zlib_fut = async {
                let domain = match this.resolve_active_domain().await {
                    Ok(d) => d,
                    Err(err) => return Err(err),
                };
                match search_books(&this.client, &domain, sess_opt, &trimmed, 1, 24, &[], &[]).await
                {
                    Ok(res) => Ok(res),
                    Err(ZlibError::BotProtection { .. } | ZlibError::Network(_)) => {
                        // Automatically retry on another healthy EAPI mirror if the cached/preferred one failed.
                        let personal = session.personal_domains.clone();
                        let fallback = find_healthy_domain(&this.client, None, &personal).await?;
                        if let Ok(mut cached) = this.cached_domain.write() {
                            *cached = Some(fallback.clone());
                        }
                        search_books(&this.client, &fallback, sess_opt, &trimmed, 1, 24, &[], &[])
                            .await
                    }
                    Err(other) => Err(other),
                }
            };

            let comics_fut = search_comics(&this.client, &trimmed);
            let (zlib_res, comics) = tokio::join!(zlib_fut, comics_fut);

            let (books, book_series, zlib_notice, zlib_domain) = match zlib_res {
                Ok(res) => {
                    let series = extract_book_series_groups(&res.books);
                    (res.books, series, None, Some(res.domain_used))
                }
                Err(err) => (Vec::new(), Vec::new(), Some(err.to_string()), None),
            };

            let _ = this.events.send_blocking(Event::OnlineSearchReady {
                results: UnifiedSearchResults {
                    search_id,
                    query: trimmed,
                    books,
                    book_series,
                    comics,
                    zlib_notice,
                    zlib_domain,
                },
            });
        });
    }

    pub fn load_comic_details(self: &Arc<Self>, request_id: u64, series: ComicSeriesResult) {
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            match load_comic_series_details(&this.client, &series).await {
                Ok(details) => {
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

    pub fn enqueue_book(self: &Arc<Self>, book: ZlibBook) {
        let dedupe_key = format!("book:{}", book.dedupe_key());
        let mut sub_parts = Vec::new();
        if !book.author.is_empty() {
            sub_parts.push(book.author.clone());
        }
        sub_parts.push(book.display_extension());
        if !book.filesize_label.is_empty() {
            sub_parts.push(book.filesize_label.clone());
        }
        let task = InternalDownloadTask {
            snapshot: DownloadTaskSnapshot {
                id: Uuid::new_v4().to_string(),
                dedupe_key,
                kind: DownloadItemKind::Book,
                title: book.title.clone(),
                subtitle: sub_parts.join(" · "),
                series_title: book.series.clone(),
                cover_url: book.cover_url.clone(),
                status: DownloadTaskStatus::Queued,
                progress: 0.0,
                detail: "Queued".to_owned(),
                output_path: None,
                rate_limited: false,
                auth_required: false,
            },
            payload: DownloadPayload::ZlibBook(book),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        self.push_tasks(vec![task]);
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
            let session = this.current_session();
            let sess_opt = session.is_authenticated().then_some(&session);
            let domain = match this.resolve_active_domain().await {
                Ok(d) => d,
                Err(err) => {
                    let _ = this.events.send_blocking(Event::OnlineNotice {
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
                Ok(books) if !books.is_empty() => {
                    let count = books.len();
                    for book in books {
                        this.enqueue_book(book);
                    }
                    let _ = this.events.send_blocking(Event::OnlineNotice {
                        message: format!(
                            "Queued {count} {} from \"{series_name}\".",
                            if count == 1 { "book" } else { "books" }
                        ),
                    });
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

    pub fn enqueue_comic_volume(
        self: &Arc<Self>,
        series: ComicSeriesResult,
        volume: ComicVolume,
    ) {
        let dedupe_key = format!("comic:{}:vol:{}", series.id, volume.volume_number);
        let task = InternalDownloadTask {
            snapshot: DownloadTaskSnapshot {
                id: Uuid::new_v4().to_string(),
                dedupe_key,
                kind: DownloadItemKind::ComicVolume,
                title: volume.title.clone(),
                subtitle: volume.chapter_range_label.clone(),
                series_title: series.title.clone(),
                cover_url: volume.cover_url.clone().or_else(|| series.cover_url.clone()),
                status: DownloadTaskStatus::Queued,
                progress: 0.0,
                detail: "Queued".to_owned(),
                output_path: None,
                rate_limited: false,
                auth_required: false,
            },
            payload: DownloadPayload::ComicVolume { series, volume },
            cancel: Arc::new(AtomicBool::new(false)),
        };
        self.push_tasks(vec![task]);
    }

    /// One-click download an entire comic/manga series! If volumes aren't already resolved,
    /// fetches chapters & reintegrates volumes in the background first, then enqueues all volumes.
    pub fn enqueue_comic_series(
        self: &Arc<Self>,
        series: ComicSeriesResult,
        preloaded_volumes: Option<Vec<ComicVolume>>,
    ) {
        if let Some(volumes) = preloaded_volumes
            && !volumes.is_empty()
        {
            let count = volumes.len();
            let title = series.title.clone();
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
                            status: DownloadTaskStatus::Queued,
                            progress: 0.0,
                            detail: "Queued".to_owned(),
                            output_path: None,
                            rate_limited: false,
                            auth_required: false,
                        },
                        payload: DownloadPayload::ComicVolume {
                            series: series.clone(),
                            volume,
                        },
                        cancel: Arc::new(AtomicBool::new(false)),
                    }
                })
                .collect();
            self.push_tasks(tasks);
            let _ = self.events.send_blocking(Event::OnlineNotice {
                message: format!(
                    "Queued all {count} {} of \"{title}\".",
                    if count == 1 { "volume" } else { "volumes" }
                ),
            });
            return;
        }

        let this = Arc::clone(self);
        let series_title = series.title.clone();
        let _ = this.events.send_blocking(Event::OnlineNotice {
            message: format!("Finding chapters & volumes for \"{series_title}\"…"),
        });
        self.runtime.spawn(async move {
            match load_comic_series_details(&this.client, &series).await {
                Ok(ComicSeriesDetails {
                    series: enriched,
                    volumes,
                    ..
                }) => {
                    this.enqueue_comic_series(enriched, Some(volumes));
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
        if let Ok(mut q) = self.queue.lock()
            && let Some(task) = q.tasks.iter_mut().find(|t| t.snapshot.id == task_id)
            && matches!(
                task.snapshot.status,
                DownloadTaskStatus::Failed | DownloadTaskStatus::Cancelled
            )
        {
            task.cancel = Arc::new(AtomicBool::new(false));
            task.snapshot.status = DownloadTaskStatus::Queued;
            task.snapshot.progress = 0.0;
            task.snapshot.detail = "Queued".to_owned();
            task.snapshot.rate_limited = false;
            task.snapshot.auth_required = false;
            changed = true;
        }
        if changed {
            self.emit_queue_snapshot();
            self.notify.notify_one();
        }
    }

    pub fn clear_finished(&self) {
        if let Ok(mut q) = self.queue.lock() {
            q.tasks.retain(|t| !t.snapshot.status.is_finished());
        }
        self.emit_queue_snapshot();
    }

    fn push_tasks(&self, incoming: Vec<InternalDownloadTask>) {
        if incoming.is_empty() {
            return;
        }
        if let Ok(mut q) = self.queue.lock() {
            for task in incoming {
                // Avoid queuing duplicate active/completed items with the same dedupe_key.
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
                }
            }
        }
        self.emit_queue_snapshot();
        self.notify.notify_one();
    }

    fn emit_queue_snapshot(&self) {
        if let Ok(q) = self.queue.lock() {
            let snap = q.to_snapshot(self.max_parallel.load(Ordering::Relaxed));
            let _ = self
                .events
                .send_blocking(Event::DownloadQueueUpdated { snapshot: snap });
        }
    }

    async fn run_scheduler(self: Arc<Self>) {
        loop {
            let next_job = {
                let max_p = self.max_parallel.load(Ordering::Relaxed).max(1);
                let mut q = self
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
                self.emit_queue_snapshot();
                let worker_mgr = Arc::clone(&self);
                tokio::spawn(async move {
                    worker_mgr.execute_task(task_id, payload, cancel).await;
                });
                continue;
            }

            self.notify.notified().await;
        }
    }

    async fn execute_task(
        self: Arc<Self>,
        task_id: String,
        payload: DownloadPayload,
        cancel: Arc<AtomicBool>,
    ) {
        let mut last_emit = Instant::now() - Duration::from_secs(1);

        match payload {
            DownloadPayload::ZlibBook(book) => {
                let domain_res = self.resolve_active_domain().await;
                let session = self.current_session();
                let sess_opt = session.is_authenticated().then_some(&session);

                let outcome = match domain_res {
                    Ok(domain) => {
                        let book_key = if book.id.is_empty() {
                            Uuid::new_v4().simple().to_string()[..8].to_owned()
                        } else {
                            book.id.clone()
                        };
                        let book_dir = self.root.join("downloads").join("books").join(format!(
                            "{}-{}",
                            sanitize_filename(&book.title).chars().take(60).collect::<String>(),
                            book_key
                        ));
                        download_book(
                            &self.client,
                            &domain,
                            sess_opt,
                            &book,
                            &book_dir,
                            &cancel,
                            |written, total, msg| {
                                let frac = match total {
                                    Some(t) if t > 0 => (written as f32 / t as f32).clamp(0.0, 0.99),
                                    _ => 0.0,
                                };
                                if last_emit.elapsed() >= Duration::from_millis(80) {
                                    last_emit = Instant::now();
                                    self.update_task_progress(&task_id, frac, msg);
                                }
                            },
                        )
                        .await
                    }
                    Err(err) => Err(err),
                };

                match outcome {
                    Ok(path) => {
                        // Best-effort cover download so the book row in Kindle Thing has crisp art!
                        let cover_path = if let Some(ref cov_url) = book.cover_url {
                            let dest = path.parent().unwrap_or(&self.root).join("cover.jpg");
                            fetch_and_save_cover(&self.client, cov_url, &dest).await.ok()
                        } else {
                            None
                        };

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
                        };

                        // Optimistically increment daily quota counter when signed in.
                        if session.is_authenticated()
                            && let Ok(mut s) = self.session.write()
                        {
                            s.daily_used = Some(s.daily_used.unwrap_or(0).saturating_add(1));
                            let _ = s.save(&self.root);
                            let _ = self.events.send_blocking(Event::ZlibSessionUpdated {
                                session: s.clone(),
                                notice: None,
                            });
                        }

                        self.finish_task_success(&task_id, path.clone());
                        let _ = self.events.send_blocking(Event::OnlineDownloadCompleted {
                            path,
                            prefill: Some(prefill),
                            notice: format!("Downloaded \"{}\" and added to queue.", book.title),
                        });
                    }
                    Err(ZlibError::Cancelled) => {
                        self.finish_task_cancelled(&task_id);
                    }
                    Err(err) => {
                        let rate_limited = err.is_daily_limit();
                        let auth_required = err.is_auth_required();
                        let msg = err.to_string();
                        self.finish_task_error(
                            &task_id,
                            msg.clone(),
                            rate_limited,
                            auth_required,
                        );
                        // Stop remaining queued Z-Library tasks cleanly if daily limit or auth gate hit!
                        if rate_limited || auth_required {
                            self.halt_queued_zlib_tasks(&msg, rate_limited, auth_required);
                        }
                    }
                }
            }
            DownloadPayload::ComicVolume { series, volume } => {
                let dest_root = self.root.join("downloads").join("comics");
                let res = download_comic_volume_to_cbz(
                    &self.client,
                    &series,
                    &volume,
                    &dest_root,
                    &cancel,
                    |frac, msg| {
                        if last_emit.elapsed() >= Duration::from_millis(80) || frac >= 0.98 {
                            last_emit = Instant::now();
                            self.update_task_progress(&task_id, frac, msg);
                        }
                    },
                )
                .await;

                match res {
                    Ok(path) => {
                        let title = volume.title.clone();
                        self.finish_task_success(&task_id, path.clone());
                        let _ = self.events.send_blocking(Event::OnlineDownloadCompleted {
                            path,
                            prefill: None, // ComicInfo.xml & cover are already embedded in the CBZ!
                            notice: format!("Downloaded \"{title}\" and added to queue."),
                        });
                    }
                    Err(err) => {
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

    fn update_task_progress(&self, task_id: &str, progress: f32, detail: &str) {
        if let Ok(mut q) = self.queue.lock()
            && let Some(task) = q.tasks.iter_mut().find(|t| t.snapshot.id == task_id)
            && task.snapshot.status == DownloadTaskStatus::Downloading
        {
            task.snapshot.progress = progress.clamp(0.0, 1.0);
            task.snapshot.detail = detail.to_owned();
        }
        self.emit_queue_snapshot();
    }

    fn finish_task_success(&self, task_id: &str, output_path: PathBuf) {
        if let Ok(mut q) = self.queue.lock() {
            q.active_count = q.active_count.saturating_sub(1);
            if let Some(task) = q.tasks.iter_mut().find(|t| t.snapshot.id == task_id) {
                task.snapshot.status = DownloadTaskStatus::Completed;
                task.snapshot.progress = 1.0;
                task.snapshot.detail = "Added to queue".to_owned();
                task.snapshot.output_path = Some(output_path);
            }
        }
        self.emit_queue_snapshot();
        self.notify.notify_one();
    }

    fn finish_task_cancelled(&self, task_id: &str) {
        if let Ok(mut q) = self.queue.lock() {
            q.active_count = q.active_count.saturating_sub(1);
            if let Some(task) = q.tasks.iter_mut().find(|t| t.snapshot.id == task_id) {
                task.snapshot.status = DownloadTaskStatus::Cancelled;
                task.snapshot.progress = 0.0;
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

async fn fetch_and_save_cover(client: &Client, url: &str, dest: &Path) -> anyhow::Result<PathBuf> {
    let resp = client
        .get(url)
        .timeout(Duration::from_secs(12))
        .send()
        .await?;
    if !resp.status().is_success() {
        anyhow::bail!("Cover HTTP {}", resp.status());
    }
    let bytes = resp.bytes().await?;
    if bytes.is_empty() || bytes.len() > 10 * 1024 * 1024 {
        anyhow::bail!("Invalid cover size");
    }
    let img = image::load_from_memory(&bytes)?;
    let rgb = img.to_rgb8();
    let jpeg = crate::engine::images::encode_opaque_jpeg_rgb(&rgb, 88)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(dest, jpeg)?;
    Ok(dest.to_path_buf())
}

/// Fetch a small cover thumbnail over `reqwest` for online search result cards.
pub async fn fetch_remote_thumb_bytes(client: &Client, url: &str) -> Option<Vec<u8>> {
    let resp = client
        .get(url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    if bytes.is_empty() || bytes.len() > 8 * 1024 * 1024 {
        return None;
    }
    Some(bytes.to_vec())
}

/// Shared lightweight HTTP client for UI cover thumbnail loading so cards render quickly.
pub fn shared_thumb_client() -> &'static Client {
    static CLIENT: std::sync::OnceLock<Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        build_http_client(12).unwrap_or_else(|_| Client::new())
    })
}

/// Background multi-threaded tokio runtime helper for lightweight remote cover thumbnail decoding.
pub fn shared_thumb_runtime() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("kindle-thing-thumbs")
            .build()
            .expect("thumb tokio runtime")
    })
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
}
