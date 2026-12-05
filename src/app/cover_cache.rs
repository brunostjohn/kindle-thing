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
const MAX_IN_FLIGHT: usize = 4;
const MAX_PENDING_QUEUE: usize = 32;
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
/// enter the virtual viewport, prioritizes the most recently requested (visible) rows
/// when scrolling quickly, and explicitly calls `cx.drop_image` on eviction so off-screen
/// covers never leak RAM or GPU atlas space.
pub struct CoverThumbCache {
    entries: HashMap<PathBuf, CacheEntry>,
    clock: u64,
    in_flight: HashSet<PathBuf>,
    pending: VecDeque<PathBuf>,
    pending_set: HashSet<PathBuf>,
    failed: HashSet<PathBuf>,
}

impl CoverThumbCache {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            clock: 0,
            in_flight: HashSet::new(),
            pending: VecDeque::new(),
            pending_set: HashSet::new(),
            failed: HashSet::new(),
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

    /// Drop a specific cover path (e.g. when a book's custom cover changes or is deleted).
    pub fn invalidate(&mut self, path: &Path, cx: &mut App) {
        if let Some(removed) = self.entries.remove(path) {
            cx.drop_image(removed.image, None);
        }
        self.failed.remove(path);
    }

    /// Release all cached thumbnail textures back to GPUI / GPU immediately.
    pub fn clear(&mut self, cx: &mut App) {
        for (_, entry) in self.entries.drain() {
            cx.drop_image(entry.image, None);
        }
        self.pending.clear();
        self.pending_set.clear();
        self.failed.clear();
    }

    fn pump(&mut self, cx: &mut Context<KindleThing>) {
        while self.in_flight.len() < MAX_IN_FLIGHT {
            // LIFO pop prioritizes the most recently painted (currently visible) rows
            // when the user scrolls rapidly through large libraries.
            let Some(next_path) = self.pending.pop_back() else {
                break;
            };
            self.pending_set.remove(&next_path);
            if self.entries.contains_key(&next_path)
                || self.failed.contains(&next_path)
                || !self.in_flight.insert(next_path.clone())
            {
                continue;
            }
            let bg_path = next_path.clone();
            cx.spawn(async move |this, cx| {
                let decoded = cx
                    .background_executor()
                    .spawn(async move { decode_cover_thumbnail(&bg_path) })
                    .await;
                let _ = this.update(cx, |app, cx| {
                    app.cover_cache.finish_decode(next_path, decoded, cx);
                    app.cover_cache.pump(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn finish_decode(&mut self, path: PathBuf, decoded: Option<Arc<RenderImage>>, cx: &mut App) {
        self.in_flight.remove(&path);
        let Some(image) = decoded else {
            if self.failed.len() >= MAX_FAILED_CACHE {
                self.failed.clear();
            }
            self.failed.insert(path);
            return;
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
    }
}

fn decode_cover_thumbnail(path: &Path) -> Option<Arc<RenderImage>> {
    let reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    let decoded = reader.decode().ok()?;
    let resized = if decoded.width() > THUMB_MAX_W || decoded.height() > THUMB_MAX_H {
        decoded.resize(
            THUMB_MAX_W,
            THUMB_MAX_H,
            image::imageops::FilterType::Triangle,
        )
    } else {
        decoded
    };
    let mut rgba = resized.into_rgba8();
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}
