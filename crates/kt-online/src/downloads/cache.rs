//! Bounded TTL caches for online search results, comic series details, and book series groups.

use super::types::UnifiedSearchResults;
use crate::{comics_online::ComicSeriesDetails, zlibrary::BookSeriesGroup};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

pub(super) const SEARCH_CACHE_TTL: Duration = Duration::from_secs(300);
pub(super) const SEARCH_CACHE_MAX_ENTRIES: usize = 12;
pub(super) const DETAIL_CACHE_TTL: Duration = Duration::from_secs(600);
pub(super) const DETAIL_CACHE_MAX_ENTRIES: usize = 16;
pub(super) const PROGRESS_SNAPSHOT_THROTTLE: Duration = Duration::from_millis(120);

pub(super) type SearchCache = Mutex<HashMap<String, (Instant, UnifiedSearchResults)>>;
pub(super) type ComicDetailsCache = Mutex<HashMap<String, (Instant, ComicSeriesDetails)>>;
pub(super) type BookSeriesCache =
    Mutex<HashMap<(String, String, String), (Instant, BookSeriesGroup)>>;

pub(super) fn cache_get<K: Eq + std::hash::Hash, V: Clone>(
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

pub(super) fn cache_put<K: Eq + std::hash::Hash + Clone, V>(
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
