use super::KindleThing;
use gpui_kit::*;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
};

/// Hard cap on decoded list cover thumbnails kept in RAM / GPU texture atlas.
/// Each 2× Retina thumbnail (`<= 96×136` BGRA) uses ~52 KB, keeping total cover
/// memory under ~5 MB even when scrolling through tens of thousands of books.
const MAX_CACHED_COVERS: usize = 96;
const MAX_IN_FLIGHT: usize = 8;
const MAX_PENDING_QUEUE: usize = 48;
const MAX_PREFETCH_QUEUE: usize = 48;
const MAX_FAILED_CACHE: usize = 256;
const THUMB_MAX_W: u32 = 96;
const THUMB_MAX_H: u32 = 136;

struct CacheEntry {
    image: Arc<RenderImage>,
    last_used: u64,
}

/// Viewport-driven, memory-bounded LRU thumbnail loader for virtualized book lists.
///
/// Decodes and downscales covers incrementally on GPUI's background executor as rows
/// enter the virtual viewport (plus an off-screen overscan prefetch tier at lower priority),
/// prioritizes the most recently requested (visible) rows when scrolling quickly, batches
/// arrivals in ONE persistent 8ms coalescing consumer loop so rapid scrolling never triggers
/// per-cover repaint storms, and explicitly calls `cx.drop_image` on eviction so off-screen
/// covers never leak RAM or GPU atlas space.
type DecodedCoverMsg = (u64, PathBuf, Option<Arc<RenderImage>>);

pub struct CoverThumbCache {
    entries: HashMap<PathBuf, CacheEntry>,
    clock: u64,
    clear_gen: u64,
    in_flight: HashSet<PathBuf>,
    pending: VecDeque<PathBuf>,
    pending_set: HashSet<PathBuf>,
    prefetch_pending: VecDeque<PathBuf>,
    prefetch_set: HashSet<PathBuf>,
    failed: HashSet<PathBuf>,
    done_tx: async_channel::Sender<DecodedCoverMsg>,
    done_rx: Option<async_channel::Receiver<DecodedCoverMsg>>,
}

impl CoverThumbCache {
    pub fn new() -> Self {
        let (done_tx, done_rx) = async_channel::unbounded();
        Self {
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

    /// Return a cached thumbnail immediately (bumping LRU recency), or schedule an
    /// incremental background decode if not yet loaded.
    pub fn get_or_request(
        &mut self,
        path: &Path,
        cx: &mut Context<KindleThing>,
    ) -> Option<Arc<RenderImage>> {
        if let Some(entry) = self.entries.get_mut(path) {
            self.clock = self.clock.wrapping_add(1);
            entry.last_used = self.clock;
            return Some(entry.image.clone());
        }
        if self.failed.contains(path) || self.in_flight.contains(path) {
            return None;
        }
        if self.prefetch_set.remove(path) {
            self.prefetch_pending.retain(|p| p != path);
        }
        if !self.pending_set.contains(path) {
            if self.pending.len() >= MAX_PENDING_QUEUE
                && let Some(stale) = self.pending.pop_front()
            {
                self.pending_set.remove(&stale);
            }
            let owned = path.to_path_buf();
            self.pending.push_back(owned.clone());
            self.pending_set.insert(owned);
        }
        self.pump(cx);
        None
    }

    /// Warm a cover thumbnail for an off-screen overscan row at lower priority than visible rows.
    /// Feeds FIFO (closest rows first) once all visible `pending` rows are dispatched.
    pub fn prefetch(&mut self, path: &Path, cx: &mut Context<KindleThing>) {
        if self.entries.contains_key(path)
            || self.failed.contains(path)
            || self.in_flight.contains(path)
            || self.pending_set.contains(path)
            || self.prefetch_set.contains(path)
        {
            return;
        }
        if self.prefetch_pending.len() >= MAX_PREFETCH_QUEUE
            && let Some(stale) = self.prefetch_pending.pop_back()
        {
            self.prefetch_set.remove(&stale);
        }
        let owned = path.to_path_buf();
        self.prefetch_set.insert(owned.clone());
        self.prefetch_pending.push_back(owned);
        self.pump(cx);
    }

    /// Drop a specific cover path (e.g. when a book's custom cover changes or is deleted).
    pub fn invalidate(&mut self, path: &Path, cx: &mut App) {
        self.clear_gen = self.clear_gen.wrapping_add(1);
        if let Some(removed) = self.entries.remove(path) {
            cx.drop_image(removed.image, None);
        }
        if self.pending_set.remove(path) {
            self.pending.retain(|p| p != path);
        }
        if self.prefetch_set.remove(path) {
            self.prefetch_pending.retain(|p| p != path);
        }
        self.failed.remove(path);
        self.in_flight.remove(path);
    }

    /// Release all cached thumbnail textures back to GPUI / GPU immediately.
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
                if batch.len() < MAX_IN_FLIGHT {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(8))
                        .await;
                    while let Ok(item) = rx.try_recv() {
                        batch.push(item);
                    }
                }
                let ok = this.update(cx, |app, cx| {
                    let mut any_loaded = false;
                    for (epoch, path, decoded) in batch {
                        if app.cover_cache.finish_decode(epoch, path, decoded, cx) {
                            any_loaded = true;
                        }
                    }
                    app.cover_cache.pump(cx);
                    if any_loaded {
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
        while self.in_flight.len() < MAX_IN_FLIGHT {
            // Drain visible rows LIFO first; once visible rows are all in flight, drain
            // off-screen overscan rows FIFO (closest to the viewport first).
            let next_path = if let Some(path) = self.pending.pop_back() {
                self.pending_set.remove(&path);
                path
            } else if let Some(path) = self.prefetch_pending.pop_front() {
                self.prefetch_set.remove(&path);
                path
            } else {
                break;
            };
            if self.entries.contains_key(&next_path)
                || self.failed.contains(&next_path)
                || !self.in_flight.insert(next_path.clone())
            {
                continue;
            }
            let bg_path = next_path.clone();
            let epoch = self.clear_gen;
            let done_tx = self.done_tx.clone();
            cx.background_executor()
                .spawn(async move {
                    let decoded = decode_cover_thumbnail(&bg_path);
                    let _ = done_tx.send((epoch, next_path, decoded)).await;
                })
                .detach();
        }
    }

    fn finish_decode(
        &mut self,
        epoch: u64,
        path: PathBuf,
        decoded: Option<Arc<RenderImage>>,
        cx: &mut App,
    ) -> bool {
        if epoch != self.clear_gen {
            if let Some(img) = decoded {
                cx.drop_image(img, None);
            }
            return false;
        }
        self.in_flight.remove(&path);
        let Some(image) = decoded else {
            if self.failed.len() >= MAX_FAILED_CACHE {
                self.failed.clear();
            }
            self.failed.insert(path);
            return false;
        };

        if let Some(prev) = self.entries.remove(&path) {
            cx.drop_image(prev.image, None);
        }
        while self.entries.len() >= MAX_CACHED_COVERS {
            let oldest_key = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone());
            let Some(key) = oldest_key else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&key) {
                cx.drop_image(evicted.image, None);
            }
        }
        self.clock = self.clock.wrapping_add(1);
        self.entries.insert(
            path,
            CacheEntry {
                image,
                last_used: self.clock,
            },
        );
        true
    }
}

fn decode_cover_thumbnail(path: &Path) -> Option<Arc<RenderImage>> {
    super::components::decode_downscaled_render_image(path, THUMB_MAX_W, THUMB_MAX_H)
}
