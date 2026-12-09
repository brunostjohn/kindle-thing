use crate::{
    app::{KindleThing, components},
    engine::downloads::{
        fetch_remote_thumb_bytes_with_fallbacks, read_thumb_disk_cache, shared_thumb_client,
        shared_thumb_runtime, write_thumb_disk_cache,
    },
};
use gpui_kit::*;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

const MAX_ONLINE_COVERS: usize = 96;
const MAX_COVER_IN_FLIGHT: usize = 32;
const MAX_COVER_PENDING: usize = 192;
const MAX_COVER_PREFETCH_PENDING: usize = 96;
const MAX_COVER_FAILED: usize = 512;
const THUMB_MAX_W: u32 = 160;
const THUMB_MAX_H: u32 = 240;

struct UrlCoverEntry {
    image: Arc<RenderImage>,
    last_used: u64,
}

struct PendingCoverJob {
    key: String,
    primary_url: Option<String>,
    secondary_url: Option<String>,
    fallback_isbn: Option<String>,
}

struct ResolvedCoverRequest<'a> {
    key: String,
    primary: Option<&'a str>,
    secondary: Option<&'a str>,
    isbn: Option<&'a str>,
}

/// Bounded-LRU, single-flight, 32-way parallel remote cover thumbnail cache with persistent
/// on-disk downscaled JPEG caching, off-screen overscan prefetching, and single-consumer
/// batched GPUI UI notifications.
///
/// - Deduplicates identical cover URLs across cards/volumes so each unique image is fetched once.
/// - Checks a persistent bounded on-disk JPEG cache (`<root>/cache/online-thumbs/`) first via
///   SIMD `zune-jpeg` (<1ms, zero network) before hitting the network.
/// - Prioritizes currently visible rows (LIFO) ahead of off-screen overscan prefetch rows (FIFO,
///   closest rows first) so scrolling feels instantaneous without stalling visible covers.
/// - Dispatches HTTP fetches directly on Tokio (never blocking GPUI's executor) with a hard 6s
///   timeout and per-host circuit breaker, so a slow/blocked host can never wedge thumbnail slots.
/// - Coalesces burst cover arrivals in ONE persistent GPUI consumer task so 20 covers arriving
///   together trigger a single frame re-render instead of 20.
type RemoteCoverMsg = (u64, String, Option<Arc<RenderImage>>);

pub struct RemoteUrlThumbCache {
    cache_dir: Arc<PathBuf>,
    entries: HashMap<String, UrlCoverEntry>,
    clock: u64,
    clear_gen: u64,
    in_flight: HashSet<String>,
    pending: VecDeque<PendingCoverJob>,
    pending_set: HashSet<String>,
    prefetch_pending: VecDeque<PendingCoverJob>,
    prefetch_set: HashSet<String>,
    failed: HashSet<String>,
    done_tx: async_channel::Sender<RemoteCoverMsg>,
    done_rx: Option<async_channel::Receiver<RemoteCoverMsg>>,
}

impl RemoteUrlThumbCache {
    pub fn new(cache_dir: PathBuf) -> Self {
        let (done_tx, done_rx) = async_channel::unbounded();
        Self {
            cache_dir: Arc::new(cache_dir),
            entries: HashMap::new(),
            clock: 0,
            clear_gen: 0,
            in_flight: HashSet::new(),
            pending: VecDeque::new(),
            pending_set: HashSet::new(),
            prefetch_pending: VecDeque::new(),
            prefetch_set: HashSet::new(),
            failed: HashSet::new(),
            done_tx,
            done_rx: Some(done_rx),
        }
    }

    fn resolve_key_and_urls<'a>(
        primary_url: Option<&'a str>,
        secondary_url: Option<&'a str>,
        fallback_isbn: Option<&'a str>,
    ) -> Option<ResolvedCoverRequest<'a>> {
        let primary = primary_url.map(str::trim).filter(|s| !s.is_empty());
        let secondary = secondary_url
            .map(str::trim)
            .filter(|s| !s.is_empty() && primary != Some(*s));
        let isbn = fallback_isbn.map(str::trim).filter(|s| !s.is_empty());

        let key = if let Some(u) = primary {
            u.to_owned()
        } else if let Some(s) = secondary {
            s.to_owned()
        } else {
            let i = isbn?;
            format!("isbn:{i}")
        };
        Some(ResolvedCoverRequest {
            key,
            primary,
            secondary,
            isbn,
        })
    }

    pub fn get_or_request(
        &mut self,
        primary_url: Option<&str>,
        fallback_isbn: Option<&str>,
        cx: &mut Context<KindleThing>,
    ) -> Option<Arc<RenderImage>> {
        self.get_or_request_with_fallback(primary_url, None, fallback_isbn, cx)
    }

    pub fn get_or_request_with_fallback(
        &mut self,
        primary_url: Option<&str>,
        secondary_url: Option<&str>,
        fallback_isbn: Option<&str>,
        cx: &mut Context<KindleThing>,
    ) -> Option<Arc<RenderImage>> {
        let ResolvedCoverRequest {
            key,
            primary,
            secondary,
            isbn,
        } = Self::resolve_key_and_urls(primary_url, secondary_url, fallback_isbn)?;

        if let Some(entry) = self.entries.get_mut(&key) {
            self.clock = self.clock.wrapping_add(1);
            entry.last_used = self.clock;
            return Some(entry.image.clone());
        }
        if self.failed.contains(&key) || self.in_flight.contains(&key) {
            return None;
        }
        if self.prefetch_set.remove(&key) {
            self.prefetch_pending.retain(|j| j.key != key);
        }
        if !self.pending_set.contains(&key) {
            if self.pending.len() >= MAX_COVER_PENDING
                && let Some(stale) = self.pending.pop_front()
            {
                self.pending_set.remove(&stale.key);
            }
            self.pending_set.insert(key.clone());
            self.pending.push_back(PendingCoverJob {
                key,
                primary_url: primary.map(str::to_owned),
                secondary_url: secondary.map(str::to_owned),
                fallback_isbn: isbn.map(str::to_owned),
            });
        }
        self.pump(cx);
        None
    }

    /// Warm a remote cover thumbnail for an off-screen overscan row at lower priority than
    /// visible rows. Dispatched FIFO (closest rows first) once visible `pending` is empty.
    pub fn prefetch(
        &mut self,
        primary_url: Option<&str>,
        secondary_url: Option<&str>,
        fallback_isbn: Option<&str>,
        cx: &mut Context<KindleThing>,
    ) {
        let Some(ResolvedCoverRequest {
            key,
            primary,
            secondary,
            isbn,
        }) = Self::resolve_key_and_urls(primary_url, secondary_url, fallback_isbn)
        else {
            return;
        };
        if self.entries.contains_key(&key)
            || self.failed.contains(&key)
            || self.in_flight.contains(&key)
            || self.pending_set.contains(&key)
            || self.prefetch_set.contains(&key)
        {
            return;
        }
        if self.prefetch_pending.len() >= MAX_COVER_PREFETCH_PENDING
            && let Some(stale) = self.prefetch_pending.pop_back()
        {
            self.prefetch_set.remove(&stale.key);
        }
        self.prefetch_set.insert(key.clone());
        self.prefetch_pending.push_back(PendingCoverJob {
            key,
            primary_url: primary.map(str::to_owned),
            secondary_url: secondary.map(str::to_owned),
            fallback_isbn: isbn.map(str::to_owned),
        });
        self.pump(cx);
    }

    pub fn clear(&mut self, cx: &mut App) {
        self.clear_gen = self.clear_gen.wrapping_add(1);
        for (_, entry) in self.entries.drain() {
            cx.drop_image(entry.image, None);
        }
        self.pending.clear();
        self.pending_set.clear();
        self.prefetch_pending.clear();
        self.prefetch_set.clear();
        self.failed.clear();
        self.in_flight.clear();
    }

    fn ensure_consumer_loop(&mut self, cx: &mut Context<KindleThing>) {
        let Some(rx) = self.done_rx.take() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            while let Ok(first) = rx.recv().await {
                let mut batch = vec![first];
                while let Ok(item) = rx.try_recv() {
                    batch.push(item);
                }
                if batch.len() < 8 {
                    cx.background_executor()
                        .timer(Duration::from_millis(8))
                        .await;
                    while let Ok(item) = rx.try_recv() {
                        batch.push(item);
                    }
                }
                let ok = this.update(cx, |app, cx| {
                    let mut any_succeeded = false;
                    for (epoch, key, decoded) in batch {
                        if app
                            .online_search
                            .cover_cache
                            .finish_decode(epoch, key, decoded, cx)
                        {
                            any_succeeded = true;
                        }
                    }
                    app.online_search.cover_cache.pump(cx);
                    if app.online_search_view && any_succeeded {
                        cx.notify();
                    }
                });
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn pump(&mut self, cx: &mut Context<KindleThing>) {
        if self.pending.is_empty() && self.prefetch_pending.is_empty() {
            return;
        }
        self.ensure_consumer_loop(cx);

        while self.in_flight.len() < MAX_COVER_IN_FLIGHT {
            // LIFO visible rows always win over FIFO off-screen overscan rows!
            let job = if let Some(job) = self.pending.pop_back() {
                self.pending_set.remove(&job.key);
                job
            } else if let Some(job) = self.prefetch_pending.pop_front() {
                self.prefetch_set.remove(&job.key);
                job
            } else {
                break;
            };
            if self.entries.contains_key(&job.key)
                || self.failed.contains(&job.key)
                || !self.in_flight.insert(job.key.clone())
            {
                continue;
            }
            let key = job.key;
            let primary_url = job.primary_url;
            let secondary_url = job.secondary_url;
            let fallback_isbn = job.fallback_isbn;
            let cache_dir = Arc::clone(&self.cache_dir);
            let done_tx = self.done_tx.clone();
            let epoch = self.clear_gen;

            shared_thumb_runtime().spawn(async move {
                // Fast path: check persistent on-disk downscaled JPEG cache (<1ms, zero network).
                let disk_key = key.clone();
                let disk_dir = Arc::clone(&cache_dir);
                let disk_hit = tokio::task::spawn_blocking(move || {
                    let cached = read_thumb_disk_cache(&disk_dir, &disk_key)?;
                    components::decode_downscaled_render_image_bytes(
                        &cached,
                        THUMB_MAX_W,
                        THUMB_MAX_H,
                    )
                })
                .await
                .ok()
                .flatten();

                let decoded = if let Some(img) = disk_hit {
                    Some(img)
                } else {
                    let save_key = key.clone();
                    tokio::time::timeout(Duration::from_secs(6), async move {
                        let bytes = fetch_remote_thumb_bytes_with_fallbacks(
                            shared_thumb_client(),
                            primary_url.as_deref(),
                            secondary_url.as_deref(),
                            fallback_isbn.as_deref(),
                        )
                        .await?;
                        tokio::task::spawn_blocking(move || {
                            let (img, jpeg_opt) = components::decode_and_encode_thumb_jpeg(
                                &bytes,
                                THUMB_MAX_W,
                                THUMB_MAX_H,
                            )?;
                            if let Some(jpeg) = jpeg_opt {
                                write_thumb_disk_cache(&cache_dir, &save_key, &jpeg);
                            }
                            Some(img)
                        })
                        .await
                        .ok()
                        .flatten()
                    })
                    .await
                    .ok()
                    .flatten()
                };
                let _ = done_tx.send((epoch, key, decoded)).await;
            });
        }
    }

    fn finish_decode(
        &mut self,
        epoch: u64,
        key: String,
        decoded: Option<Arc<RenderImage>>,
        cx: &mut App,
    ) -> bool {
        if epoch != self.clear_gen {
            if let Some(img) = decoded {
                cx.drop_image(img, None);
            }
            return false;
        }
        self.in_flight.remove(&key);
        let Some(image) = decoded else {
            if self.failed.len() >= MAX_COVER_FAILED {
                self.failed.clear();
            }
            self.failed.insert(key);
            return false;
        };
        if let Some(prev) = self.entries.remove(&key) {
            cx.drop_image(prev.image, None);
        }
        while self.entries.len() >= MAX_ONLINE_COVERS {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone());
            let Some(evict_key) = oldest else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&evict_key) {
                cx.drop_image(evicted.image, None);
            }
        }
        self.clock = self.clock.wrapping_add(1);
        self.entries.insert(
            key,
            UrlCoverEntry {
                image,
                last_used: self.clock,
            },
        );
        true
    }
}
