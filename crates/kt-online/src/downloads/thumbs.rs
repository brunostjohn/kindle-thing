//! Circuit-broken remote cover thumbnail fetching, shared HTTP/Tokio pools, and bounded disk cache.

use crate::comics_online::{
    mangadex_thumb_256_url, referer_for_image_url, sniff_image_ext, user_agent_for_image_url,
};
use kt_core::fs_util::replace_file;
use reqwest::{
    Client,
    header::{ACCEPT, CONTENT_TYPE, REFERER, USER_AGENT},
};
use sha2::{Digest as _, Sha256};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use url::Url;
use uuid::Uuid;

const DISK_THUMB_CACHE_MAX_FILES: usize = 1200;
const MAX_REMOTE_THUMB_BYTES: usize = 8 * 1024 * 1024;

/// Per-host circuit breaker for unreachable/blackholed cover CDNs. After 2 consecutive
/// connect/timeout failures, short-circuits that host for 90s so thumbnails never wedge.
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

/// Fetch a remote cover thumbnail with automatic `.256.jpg` fast-path, secondary URL fallback
/// (e.g. series cover when a volume cover is missing/broken), and Open Library ISBN fallback.
pub async fn fetch_remote_thumb_bytes_with_fallbacks(
    client: &Client,
    primary_url: Option<&str>,
    secondary_url: Option<&str>,
    fallback_isbn: Option<&str>,
) -> Option<Vec<u8>> {
    if let Some(url) = primary_url.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(fast_url) = mangadex_thumb_256_url(url)
            && let Some(bytes) = fetch_remote_thumb_bytes(client, &fast_url).await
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
        if let Some(fast_url) = mangadex_thumb_256_url(sec)
            && let Some(bytes) = fetch_remote_thumb_bytes(client, &fast_url).await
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
/// cover URL is missing, broken, or on a circuit-broken host.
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
    let name = hex::encode(&digest[..16]);
    cache_dir.join(format!("{name}.jpg"))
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
        if replace_file(&tmp_path, &final_path).is_err() {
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
