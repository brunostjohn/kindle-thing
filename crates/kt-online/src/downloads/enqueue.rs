//! Queue admission, cancellation, retry, clearing, and snapshot emission on [`OnlineManager`].

use super::{
    cache::{
        DETAIL_CACHE_MAX_ENTRIES, DETAIL_CACHE_TTL, PROGRESS_SNAPSHOT_THROTTLE, cache_get,
        cache_put,
    },
    events::OnlineEvent,
    manager::OnlineManager,
    queue::{DownloadPayload, InternalDownloadTask},
    speed::SpeedTracker,
    types::{DownloadItemKind, DownloadTaskSnapshot, DownloadTaskStatus},
};
use crate::{
    comics_online::{ComicSeriesResult, ComicVolume, load_comic_series_details},
    zlibrary::{BookSeriesGroup, ZlibBook, resolve_book_series},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use uuid::Uuid;

impl OnlineManager {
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

    fn build_comic_volume_task(
        series: ComicSeriesResult,
        volume: ComicVolume,
    ) -> InternalDownloadTask {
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
            payload: DownloadPayload::ComicVolume { series, volume },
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
                    this.events.emit(OnlineEvent::OnlineNotice {
                        message: format!("Couldn't find individual books for \"{series_name}\"."),
                    });
                }
                Err(err) => {
                    this.events.emit(OnlineEvent::OnlineNotice {
                        message: err.to_string(),
                    });
                }
            }
        });
    }

    pub fn enqueue_comic_volume(self: &Arc<Self>, series: ComicSeriesResult, volume: ComicVolume) {
        self.push_tasks(vec![Self::build_comic_volume_task(series, volume)]);
    }

    /// One-click download an entire comic/manga series. Checks the in-memory details cache first
    /// or fetches chapters & reintegrates volumes in the background, then enqueues all volumes.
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
                .map(|volume| Self::build_comic_volume_task(series.clone(), volume))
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
                    this.events.emit(OnlineEvent::OnlineNotice {
                        message: format!("No downloadable volumes found for \"{series_title}\"."),
                    });
                }
                Err(err) => {
                    this.events.emit(OnlineEvent::OnlineNotice {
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

    pub(super) fn emit_queue_snapshot(&self) {
        if let Ok(mut last) = self.last_progress_emit.lock() {
            *last = Instant::now();
        }
        let snap = self
            .queue
            .lock()
            .ok()
            .map(|q| q.to_snapshot(self.max_parallel.load(Ordering::Relaxed)));
        if let Some(snapshot) = snap {
            self.events
                .emit(OnlineEvent::DownloadQueueUpdated { snapshot });
        }
    }

    pub(super) fn emit_queue_snapshot_throttled(&self) {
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
            self.events
                .emit(OnlineEvent::DownloadQueueUpdated { snapshot });
        }
    }
}
