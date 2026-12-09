//! Coalescing "latest request wins" preview worker mailbox with per-book generation filtering.

use crate::{
    book_preview,
    event::{Event, emit},
    preview,
};
use async_channel::Sender;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

type PreviewGenMap = Arc<Mutex<HashMap<String, u64>>>;

pub(crate) enum PreviewJob {
    Comic {
        book_id: String,
        request_id: u64,
        source: PathBuf,
        request: preview::ComicPreviewRequest,
    },
    Book {
        book_id: String,
        request_id: u64,
        source: PathBuf,
        request: book_preview::BookPreviewRequest,
    },
}

impl PreviewJob {
    fn key(&self) -> String {
        match self {
            Self::Comic { book_id, .. } => format!("comic:{book_id}"),
            Self::Book { book_id, .. } => format!("book:{book_id}"),
        }
    }

    fn request_id(&self) -> u64 {
        match self {
            Self::Comic { request_id, .. } | Self::Book { request_id, .. } => *request_id,
        }
    }
}

#[derive(Default)]
struct PreviewSlots {
    comic: Option<PreviewJob>,
    book: Option<PreviewJob>,
}

/// Single lazily-spawned live preview worker fed by a coalescing "latest request wins"
/// mailbox with independent slots for comic and book previews, eliminating unbounded
/// per-tick thread spawning while preserving per-book generation/staleness filtering.
pub(crate) struct PreviewMailbox {
    slot: Arc<(Mutex<PreviewSlots>, Condvar)>,
    closed: Arc<AtomicBool>,
    spawned: Mutex<bool>,
    latest: PreviewGenMap,
    events: Sender<Event>,
}

impl PreviewMailbox {
    pub(crate) fn new(events: Sender<Event>) -> Self {
        Self {
            slot: Arc::new((Mutex::new(PreviewSlots::default()), Condvar::new())),
            closed: Arc::new(AtomicBool::new(false)),
            spawned: Mutex::new(false),
            latest: Arc::new(Mutex::new(HashMap::new())),
            events,
        }
    }

    fn ensure_worker_spawned(&self) {
        let mut spawned = self
            .spawned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *spawned || self.closed.load(Ordering::Acquire) {
            return;
        }
        let slot = Arc::clone(&self.slot);
        let closed = Arc::clone(&self.closed);
        let latest = Arc::clone(&self.latest);
        let events = self.events.clone();
        if std::thread::Builder::new()
            .name("kindle-thing-preview".into())
            .spawn(move || {
                loop {
                    let job = {
                        let (lock, cv) = &*slot;
                        let mut guard = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        loop {
                            if let Some(job) = guard.book.take().or_else(|| guard.comic.take()) {
                                break job;
                            }
                            if closed.load(Ordering::Acquire) {
                                return;
                            }
                            guard = cv
                                .wait(guard)
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                    };

                    let job_key = job.key();
                    let job_req_id = job.request_id();
                    let is_stale = || {
                        latest
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .get(&job_key)
                            .is_some_and(|&newest| job_req_id < newest)
                    };
                    if is_stale() {
                        continue;
                    }
                    match job {
                        PreviewJob::Comic {
                            book_id,
                            request_id,
                            source,
                            request,
                        } => match preview::render_comic_page_preview(&source, &request) {
                            Ok(out) => {
                                if is_stale() {
                                    continue;
                                }
                                emit(
                                    &events,
                                    Event::ComicPreviewReady {
                                        book_id,
                                        request_id,
                                        page_index: out.page_index,
                                        total_pages: out.total_pages,
                                        preview_jpeg: out.preview_jpeg,
                                        stitched_with_page: out.stitched_with_page,
                                    },
                                );
                            }
                            Err(err) => {
                                if is_stale() {
                                    continue;
                                }
                                emit(
                                    &events,
                                    Event::ComicPreviewError {
                                        book_id,
                                        request_id,
                                        message: err.to_string(),
                                    },
                                );
                            }
                        },
                        PreviewJob::Book {
                            book_id,
                            request_id,
                            source,
                            request,
                        } => match book_preview::render_book_section_preview(&source, &request) {
                            Ok(output) => {
                                if is_stale() {
                                    continue;
                                }
                                emit(
                                    &events,
                                    Event::BookPreviewReady {
                                        book_id,
                                        request_id,
                                        output,
                                    },
                                );
                            }
                            Err(err) => {
                                if is_stale() {
                                    continue;
                                }
                                emit(
                                    &events,
                                    Event::BookPreviewError {
                                        book_id,
                                        request_id,
                                        message: err.to_string(),
                                    },
                                );
                            }
                        },
                    }
                }
            })
            .is_ok()
        {
            *spawned = true;
        }
    }

    pub(crate) fn submit(&self, job: PreviewJob) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        let job_key = job.key();
        let job_req_id = job.request_id();
        {
            let mut latest = self
                .latest
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = latest.entry(job_key).or_insert(0);
            if job_req_id > *entry {
                *entry = job_req_id;
            } else if job_req_id < *entry {
                return;
            }
        }
        self.ensure_worker_spawned();
        let (lock, cv) = &*self.slot;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        match job {
            PreviewJob::Comic { .. } => guard.comic = Some(job),
            PreviewJob::Book { .. } => guard.book = Some(job),
        }
        cv.notify_one();
    }

    pub(crate) fn close(&self) {
        let (lock, cv) = &*self.slot;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.closed.store(true, Ordering::Release);
        guard.comic = None;
        guard.book = None;
        drop(guard);
        cv.notify_all();
    }
}
