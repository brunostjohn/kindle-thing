//! Bounded parallel inspection pool, large-file RAM gate semaphore, and metadata lookup worker.

use crate::{
    books::inspect_source,
    event::{Event, emit},
    logging::append_log,
    metadata,
    request::ErrorScope,
};
use anyhow::{Context, Result};
use async_channel::{Sender, unbounded};
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex},
};
use uuid::Uuid;

const LARGE_INSPECT_FILE_BYTES: u64 = 32 * 1024 * 1024;

pub(crate) struct MetadataLookupJob {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) author: String,
    pub(crate) isbn: String,
    pub(crate) asin: String,
    /// When `true` (automatic background inspect on comics), keep `asin` unset so sideloaded
    /// comics stay `PDOC` and Kindle's `kfxextractor` extracts their cover directly from inside
    /// the `.kfx` even over MTP where Amazon hides `/system/thumbnails/`.
    pub(crate) skip_auto_asin: bool,
}

pub(crate) fn spawn_metadata_lookup_worker(events: Sender<Event>) -> Sender<MetadataLookupJob> {
    let (tx, rx) = unbounded::<MetadataLookupJob>();
    let _ = std::thread::Builder::new()
        .name("kindle-thing-metadata".into())
        .spawn(move || {
            while let Ok(job) = rx.recv_blocking() {
                #[cfg(not(test))]
                let found =
                    metadata::lookup_open_library(&job.title, &job.author, &job.isbn, &job.asin);
                #[cfg(test)]
                let found = {
                    let _ = (&job.title, &job.author, &job.isbn, &job.asin);
                    metadata::LookupResult::default()
                };
                emit(
                    &events,
                    Event::MetadataLookedUp {
                        id: job.id,
                        isbn: found.isbn,
                        asin: if job.skip_auto_asin { None } else { found.asin },
                        author: found.author,
                    },
                );
            }
        });
    tx
}

pub(crate) struct LightweightSemaphore {
    available: Mutex<usize>,
    cv: Condvar,
}

pub(crate) struct SemaphorePermit<'a> {
    sem: &'a LightweightSemaphore,
}

impl LightweightSemaphore {
    pub(crate) fn new(permits: usize) -> Self {
        Self {
            available: Mutex::new(permits),
            cv: Condvar::new(),
        }
    }

    pub(crate) fn acquire(&self) -> SemaphorePermit<'_> {
        let mut avail = self
            .available
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *avail == 0 {
            avail = self
                .cv
                .wait(avail)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *avail -= 1;
        SemaphorePermit { sem: self }
    }
}

impl Drop for SemaphorePermit<'_> {
    fn drop(&mut self) {
        let mut avail = self
            .sem
            .available
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *avail += 1;
        self.sem.cv.notify_one();
    }
}

/// Bounded parallel worker pool for `Request::Inspect` so bulk imports inspect 2-4 books
/// concurrently without stalling behind conversions or USB transfers, while gating large
/// files (`>= 32 MiB`) via a lightweight semaphore to bound peak RAM.
pub(crate) fn spawn_inspect_pool(
    root: PathBuf,
    events: Sender<Event>,
    lookup_tx: Sender<MetadataLookupJob>,
    log_lock: Arc<Mutex<()>>,
) -> Sender<(String, PathBuf)> {
    let (tx, rx) = unbounded::<(String, PathBuf)>();
    let cores = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(2);
    let workers = (cores / 2).clamp(2, 4);
    let large_sem = Arc::new(LightweightSemaphore::new((cores / 4).clamp(2, 4)));

    for worker_idx in 0..workers {
        let rx_w = rx.clone();
        let root_w = root.clone();
        let events_w = events.clone();
        let lookup_w = lookup_tx.clone();
        let log_lock_w = Arc::clone(&log_lock);
        let large_sem_w = Arc::clone(&large_sem);
        let log_path = root.join("engine.log");
        let _ = std::thread::Builder::new()
            .name(format!("kindle-thing-inspect-{worker_idx}"))
            .spawn(move || {
                while let Ok((id, source)) = rx_w.recv_blocking() {
                    let res = (|| -> Result<()> {
                        Uuid::parse_str(&id).context("Invalid book identity.")?;
                        let folder = root_w.join("books").join(&id);
                        let is_large = fs::metadata(&source)
                            .map(|m| m.is_file() && m.len() >= LARGE_INSPECT_FILE_BYTES)
                            .unwrap_or(false);
                        let info = {
                            let _large_permit = is_large.then(|| large_sem_w.acquire());
                            inspect_source(&source, &folder)?
                        };
                        let should_lookup = !info.title.trim().is_empty()
                            && (info.isbn.is_empty() || info.asin.is_empty());
                        let lookup_job = should_lookup.then(|| MetadataLookupJob {
                            id: id.clone(),
                            title: info.title.clone(),
                            author: info.author.clone(),
                            isbn: info.isbn.clone(),
                            asin: info.asin.clone(),
                            skip_auto_asin: info.kind == "comic",
                        });
                        // Emit `Event::Inspected` before dispatching lookup so
                        // `Event::MetadataLookedUp` can never overtake `Event::Inspected`.
                        emit(
                            &events_w,
                            Event::Inspected {
                                id: id.clone(),
                                info,
                                lookup_started: lookup_job.is_some(),
                            },
                        );
                        if let Some(job) = lookup_job
                            && lookup_w.send_blocking(job).is_err()
                        {
                            emit(
                                &events_w,
                                Event::MetadataLookedUp {
                                    id: id.clone(),
                                    isbn: None,
                                    asin: None,
                                    author: None,
                                },
                            );
                        }
                        Ok(())
                    })();
                    if let Err(error) = res {
                        append_log(
                            &log_lock_w,
                            &log_path,
                            &format!("Error during 'inspect' (id={id}): {error:#}"),
                        );
                        emit(
                            &events_w,
                            Event::Error {
                                id: Some(id),
                                scope: ErrorScope::Book,
                                message: error.to_string(),
                            },
                        );
                    }
                }
            });
    }
    tx
}
