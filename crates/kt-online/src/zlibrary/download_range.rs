//! Adaptive 4–6-way parallel byte-range segmented downloads with strict `Content-Range`
//! verification and seamless single-stream fallback.

use super::{
    http::{urls_same_origin, verify_content_range, write_all_at_offset},
    types::ZlibError,
};
use futures::StreamExt as _;
use kt_core::fs_util::human_bytes;
use reqwest::{
    Client, StatusCode,
    header::{COOKIE, RANGE, REFERER},
};
use std::{
    fs::File,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use url::Url;

pub(super) enum ParallelRangeOutcome {
    Completed(u64),
    FallbackSingle(reqwest::Response),
    Err(ZlibError),
}

async fn send_range_with_redirects(
    client: &Client,
    initial_url: &Url,
    base_origin: Option<&Url>,
    referer: Option<&str>,
    cookie: Option<&str>,
    range_header: &str,
) -> std::result::Result<reqwest::Response, ZlibError> {
    let mut current_url = initial_url.clone();
    for hop in 0..=6 {
        let same_origin = base_origin.is_some_and(|b| urls_same_origin(b, &current_url));
        let mut req = client.get(current_url.clone()).header(RANGE, range_header);
        if same_origin {
            if let Some(r) = referer {
                req = req.header(REFERER, r);
            }
            if let Some(c) = cookie {
                req = req.header(COOKIE, c);
            }
        }
        let resp = req
            .send()
            .await
            .map_err(|e| ZlibError::Network(format!("Range request failed: {e}")))?;
        if resp.status().is_redirection() {
            if hop >= 6 {
                return Err(ZlibError::Network("Too many range redirects.".to_owned()));
            }
            let Some(loc) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                return Ok(resp);
            };
            match current_url.join(loc.trim()) {
                Ok(next) if matches!(next.scheme(), "http" | "https") => {
                    current_url = next;
                    continue;
                }
                _ => {
                    return Err(ZlibError::Network("Invalid range redirect URL.".to_owned()));
                }
            }
        }
        return Ok(resp);
    }
    Err(ZlibError::Network("Too many range redirects.".to_owned()))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn try_parallel_range_download<F>(
    client: &Client,
    url: &Url,
    base_origin: Option<&Url>,
    original_resp: reqwest::Response,
    total_bytes: u64,
    referer: Option<&str>,
    cookie: Option<&str>,
    tmp_path: &Path,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> ParallelRangeOutcome
where
    F: FnMut(u64, Option<u64>, &str),
{
    let segments: u64 = if total_bytes >= 20 * 1024 * 1024 {
        6
    } else {
        4
    };
    let seg_size = total_bytes.div_ceil(segments);
    let seg1_start = seg_size;
    if seg1_start >= total_bytes {
        return ParallelRangeOutcome::FallbackSingle(original_resp);
    }
    let seg1_end = (seg1_start + seg_size - 1).min(total_bytes - 1);

    // Probe segment 1 first while `original_resp` stays open; require BOTH `206 Partial Content`
    // AND a strictly verified `Content-Range` header before activating segmented mode.
    let probe_hdr = format!("bytes={seg1_start}-{seg1_end}");
    let probe_resp = match tokio::time::timeout(
        Duration::from_secs(6),
        send_range_with_redirects(client, url, base_origin, referer, cookie, &probe_hdr),
    )
    .await
    {
        Ok(Ok(r))
            if r.status() == StatusCode::PARTIAL_CONTENT
                && verify_content_range(r.headers(), seg1_start, seg1_end, total_bytes) =>
        {
            r
        }
        _ => return ParallelRangeOutcome::FallbackSingle(original_resp),
    };

    // Pre-allocate destination file off-Tokio so parallel workers write lock-free at exact offsets.
    let alloc_path = tmp_path.to_path_buf();
    let file = match tokio::task::spawn_blocking(move || -> std::io::Result<File> {
        let f = File::create(&alloc_path)?;
        f.set_len(total_bytes)?;
        Ok(f)
    })
    .await
    {
        Ok(Ok(f)) => Arc::new(f),
        _ => return ParallelRangeOutcome::FallbackSingle(original_resp),
    };

    let bytes_written = Arc::new(AtomicU64::new(0));
    let cancel_shared = Arc::new(AtomicBool::new(false));
    let mut join_set: tokio::task::JoinSet<std::result::Result<(), ZlibError>> =
        tokio::task::JoinSet::new();

    // Segment 0: read `[0, seg1_start)` from the already-open original response, with automatic
    // range-resume via `stream_range_segment` if the initial stream drops early.
    {
        let file = Arc::clone(&file);
        let bytes_written = Arc::clone(&bytes_written);
        let cancel_shared = Arc::clone(&cancel_shared);
        let client = client.clone();
        let url = url.clone();
        let base_origin = base_origin.cloned();
        let referer = referer.map(str::to_owned);
        let cookie = cookie.map(str::to_owned);
        let seg0_limit = seg1_start;
        join_set.spawn(async move {
            const FLUSH_THRESHOLD: usize = 512 * 1024;
            let mut offset = 0u64;
            let mut pending_off = 0u64;
            let mut pending: Vec<u8> = Vec::with_capacity(FLUSH_THRESHOLD);
            let mut stream = original_resp.bytes_stream();
            while offset < seg0_limit {
                if cancel_shared.load(Ordering::Relaxed) {
                    return Err(ZlibError::Cancelled);
                }
                match stream.next().await {
                    Some(Ok(chunk)) => {
                        let take = ((seg0_limit - offset) as usize).min(chunk.len());
                        if take > 0 {
                            if pending.is_empty() {
                                pending_off = offset;
                            }
                            pending.extend_from_slice(&chunk[..take]);
                            offset += take as u64;
                            bytes_written.fetch_add(take as u64, Ordering::Relaxed);
                            if pending.len() >= FLUSH_THRESHOLD {
                                let buf = std::mem::replace(
                                    &mut pending,
                                    Vec::with_capacity(FLUSH_THRESHOLD),
                                );
                                let f = Arc::clone(&file);
                                let write_off = pending_off;
                                tokio::task::spawn_blocking(move || {
                                    write_all_at_offset(&f, &buf, write_off)
                                })
                                .await
                                .map_err(|e| {
                                    ZlibError::Network(format!("Download write task failed: {e}"))
                                })?
                                .map_err(|e| {
                                    ZlibError::Network(format!("Failed writing file: {e}"))
                                })?;
                            }
                        }
                    }
                    Some(Err(_)) | None => break,
                }
            }
            if !pending.is_empty() {
                let f = Arc::clone(&file);
                let write_off = pending_off;
                tokio::task::spawn_blocking(move || write_all_at_offset(&f, &pending, write_off))
                    .await
                    .map_err(|e| ZlibError::Network(format!("Download write task failed: {e}")))?
                    .map_err(|e| ZlibError::Network(format!("Failed writing file: {e}")))?;
            }
            if offset < seg0_limit {
                return stream_range_segment(
                    &client,
                    &url,
                    base_origin.as_ref(),
                    referer.as_deref(),
                    cookie.as_deref(),
                    None,
                    offset,
                    seg0_limit - 1,
                    total_bytes,
                    &file,
                    &bytes_written,
                    &cancel_shared,
                )
                .await;
            }
            Ok(())
        });
    }

    // Segment 1: stream from the already-established `206 Partial Content` probe response.
    {
        let file = Arc::clone(&file);
        let bytes_written = Arc::clone(&bytes_written);
        let cancel_shared = Arc::clone(&cancel_shared);
        let client = client.clone();
        let url = url.clone();
        let base_origin = base_origin.cloned();
        let referer = referer.map(str::to_owned);
        let cookie = cookie.map(str::to_owned);
        join_set.spawn(async move {
            stream_range_segment(
                &client,
                &url,
                base_origin.as_ref(),
                referer.as_deref(),
                cookie.as_deref(),
                Some(probe_resp),
                seg1_start,
                seg1_end,
                total_bytes,
                &file,
                &bytes_written,
                &cancel_shared,
            )
            .await
        });
    }

    // Segments 2..segments: download remaining byte ranges in parallel.
    for seg_idx in 2..segments {
        let start = seg_idx * seg_size;
        if start >= total_bytes {
            break;
        }
        let end = (start + seg_size - 1).min(total_bytes - 1);
        let file = Arc::clone(&file);
        let bytes_written = Arc::clone(&bytes_written);
        let cancel_shared = Arc::clone(&cancel_shared);
        let client = client.clone();
        let url = url.clone();
        let base_origin = base_origin.cloned();
        let referer = referer.map(str::to_owned);
        let cookie = cookie.map(str::to_owned);
        join_set.spawn(async move {
            stream_range_segment(
                &client,
                &url,
                base_origin.as_ref(),
                referer.as_deref(),
                cookie.as_deref(),
                None,
                start,
                end,
                total_bytes,
                &file,
                &bytes_written,
                &cancel_shared,
            )
            .await
        });
    }

    // Poll progress smoothly every 80ms while all range workers stream concurrently.
    let mut tick = tokio::time::interval(Duration::from_millis(80));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut first_err: Option<ZlibError> = None;

    loop {
        if cancel.load(Ordering::Relaxed) {
            cancel_shared.store(true, Ordering::Relaxed);
            join_set.abort_all();
            first_err = Some(ZlibError::Cancelled);
            break;
        }
        tokio::select! {
            joined = join_set.join_next() => {
                match joined {
                    Some(Ok(Ok(()))) => {}
                    Some(Ok(Err(err))) => {
                        cancel_shared.store(true, Ordering::Relaxed);
                        join_set.abort_all();
                        first_err = Some(err);
                        break;
                    }
                    Some(Err(join_err)) => {
                        cancel_shared.store(true, Ordering::Relaxed);
                        join_set.abort_all();
                        first_err = Some(ZlibError::Network(format!("Download task failed: {join_err}")));
                        break;
                    }
                    None => break,
                }
            }
            _ = tick.tick() => {
                let done = bytes_written.load(Ordering::Relaxed).min(total_bytes);
                let msg = format!("{} / {}", human_bytes(done), human_bytes(total_bytes));
                on_progress(done, Some(total_bytes), &msg);
            }
        }
    }

    // Always drain every worker before dropping `file` so handles are closed before cleanup.
    while join_set.join_next().await.is_some() {}

    if let Some(err) = first_err {
        drop(file);
        return ParallelRangeOutcome::Err(err);
    }

    let final_done = bytes_written.load(Ordering::Relaxed);
    let msg = format!(
        "{} / {}",
        human_bytes(final_done.min(total_bytes)),
        human_bytes(total_bytes)
    );
    on_progress(final_done.min(total_bytes), Some(total_bytes), &msg);

    let sync_res = tokio::task::spawn_blocking(move || file.sync_data()).await;
    match sync_res {
        Ok(Ok(())) => ParallelRangeOutcome::Completed(final_done),
        Ok(Err(err)) => ParallelRangeOutcome::Err(ZlibError::Network(format!(
            "Failed flushing downloaded file: {err}"
        ))),
        Err(err) => ParallelRangeOutcome::Err(ZlibError::Network(format!(
            "Failed flushing downloaded file: {err}"
        ))),
    }
}

#[allow(clippy::too_many_arguments)]
async fn stream_range_segment(
    client: &Client,
    url: &Url,
    base_origin: Option<&Url>,
    referer: Option<&str>,
    cookie: Option<&str>,
    mut initial_resp: Option<reqwest::Response>,
    start: u64,
    end: u64,
    total_bytes: u64,
    file: &Arc<File>,
    bytes_written: &AtomicU64,
    cancel: &AtomicBool,
) -> std::result::Result<(), ZlibError> {
    let mut pos = start;
    let target_end_exclusive = end + 1;

    for attempt in 0..3 {
        if cancel.load(Ordering::Relaxed) {
            return Err(ZlibError::Cancelled);
        }
        let resp = if let Some(r) = initial_resp.take() {
            r
        } else {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(200 * (attempt as u64))).await;
            }
            let range_hdr = format!("bytes={pos}-{end}");
            match send_range_with_redirects(client, url, base_origin, referer, cookie, &range_hdr)
                .await
            {
                Ok(r)
                    if r.status() == StatusCode::PARTIAL_CONTENT
                        && verify_content_range(r.headers(), pos, end, total_bytes) =>
                {
                    r
                }
                Ok(r) => {
                    if attempt == 2 {
                        return Err(ZlibError::Network(format!(
                            "Range request returned invalid HTTP {}",
                            r.status().as_u16()
                        )));
                    }
                    continue;
                }
                Err(err) => {
                    if attempt == 2 {
                        return Err(err);
                    }
                    continue;
                }
            }
        };

        const FLUSH_THRESHOLD: usize = 512 * 1024;
        let mut stream = resp.bytes_stream();
        let mut stream_ok = true;
        let mut pending_off = pos;
        let mut pending: Vec<u8> = Vec::with_capacity(FLUSH_THRESHOLD);
        while pos < target_end_exclusive {
            if cancel.load(Ordering::Relaxed) {
                return Err(ZlibError::Cancelled);
            }
            match stream.next().await {
                Some(Ok(chunk)) => {
                    let take = ((target_end_exclusive - pos) as usize).min(chunk.len());
                    if take > 0 {
                        if pending.is_empty() {
                            pending_off = pos;
                        }
                        pending.extend_from_slice(&chunk[..take]);
                        pos += take as u64;
                        bytes_written.fetch_add(take as u64, Ordering::Relaxed);
                        if pending.len() >= FLUSH_THRESHOLD {
                            let buf = std::mem::replace(
                                &mut pending,
                                Vec::with_capacity(FLUSH_THRESHOLD),
                            );
                            let f = Arc::clone(file);
                            let write_off = pending_off;
                            tokio::task::spawn_blocking(move || {
                                write_all_at_offset(&f, &buf, write_off)
                            })
                            .await
                            .map_err(|e| {
                                ZlibError::Network(format!("Download write task failed: {e}"))
                            })?
                            .map_err(|e| ZlibError::Network(format!("Failed writing file: {e}")))?;
                        }
                    }
                }
                Some(Err(err)) => {
                    if attempt == 2 {
                        return Err(ZlibError::Network(format!("Segment interrupted: {err}")));
                    }
                    stream_ok = false;
                    break;
                }
                None => break,
            }
        }
        if !pending.is_empty() {
            let f = Arc::clone(file);
            let write_off = pending_off;
            tokio::task::spawn_blocking(move || write_all_at_offset(&f, &pending, write_off))
                .await
                .map_err(|e| ZlibError::Network(format!("Download write task failed: {e}")))?
                .map_err(|e| ZlibError::Network(format!("Failed writing file: {e}")))?;
        }
        if stream_ok && pos >= target_end_exclusive {
            return Ok(());
        }
    }

    Err(ZlibError::Network(
        "Range segment ended incomplete.".to_owned(),
    ))
}
