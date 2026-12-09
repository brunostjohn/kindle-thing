//! Chapter page manifest fallback resolution and cancellable image fetching with retries.

use super::{
    cdn::{referer_for_image_url, sniff_image_ext, user_agent_for_image_url},
    providers::fetch_pages_for_provider,
    types::{ComicChapter, HiddenComicProvider, MAX_CONCURRENT_PAGE_FETCHES, MAX_IMAGE_BYTES},
};
use anyhow::{Result, bail};
use futures::stream::{self, StreamExt as _};
use reqwest::{
    Client,
    header::{ACCEPT, REFERER, USER_AGENT},
};
use std::{
    sync::atomic::{AtomicBool, Ordering as AtomicOrdering},
    time::Duration,
};

pub(super) async fn fetch_chapter_pages_with_fallback(
    client: &Client,
    chapter: &ComicChapter,
    skip_providers: &[HiddenComicProvider],
) -> Result<(HiddenComicProvider, Vec<String>)> {
    let mut attempts: Vec<(HiddenComicProvider, &str, &str)> = Vec::new();
    if !skip_providers.contains(&chapter.provider) {
        attempts.push((
            chapter.provider,
            chapter.chapter_id.as_str(),
            chapter.chapter_url.as_str(),
        ));
    }
    for (prov, id, url) in &chapter.fallback_sources {
        if !skip_providers.contains(prov) {
            attempts.push((*prov, id.as_str(), url.as_str()));
        }
    }

    if attempts.is_empty() {
        bail!(
            "No alternative source available for {}.",
            chapter.display_title
        );
    }

    let attempts_count = attempts.len();
    for (provider, ch_id, ch_url) in attempts {
        let res = fetch_pages_for_provider(client, provider, ch_id, ch_url).await;
        if let Ok(urls) = res
            && !urls.is_empty()
        {
            return Ok((provider, urls));
        }
    }
    bail!(
        "Couldn't load pages for {} (tried {} {}).",
        chapter.display_title,
        attempts_count,
        if attempts_count == 1 {
            "source"
        } else {
            "sources"
        }
    )
}

pub(super) async fn download_chapter_pages_from_fallback(
    client: &Client,
    chapter: &ComicChapter,
    failed_provider: HiddenComicProvider,
    cancel: &AtomicBool,
) -> Result<Vec<(Vec<u8>, &'static str)>> {
    let mut skip = vec![failed_provider];
    while let Ok((provider_used, page_urls)) =
        fetch_chapter_pages_with_fallback(client, chapter, &skip).await
    {
        if cancel.load(AtomicOrdering::Relaxed) {
            bail!("Download cancelled.");
        }
        skip.push(provider_used);
        let fallback_referer = provider_used.referer();
        let fetched: Vec<Result<(Vec<u8>, &'static str)>> = stream::iter(page_urls)
            .map(|url| {
                let client = client.clone();
                let referer = referer_for_image_url(&url).unwrap_or(fallback_referer);
                async move { fetch_image_with_retry(&client, &url, referer, cancel).await }
            })
            .buffered(MAX_CONCURRENT_PAGE_FETCHES)
            .collect()
            .await;

        if fetched.iter().all(Result::is_ok) && !fetched.is_empty() {
            return Ok(fetched.into_iter().filter_map(Result::ok).collect());
        }
    }
    bail!(
        "Couldn't download all pages for {} from any source.",
        chapter.display_title
    )
}

async fn wait_for_cancel(cancel: &AtomicBool) {
    while !cancel.load(AtomicOrdering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn read_image_bytes_capped(
    mut resp: reqwest::Response,
    max_bytes: usize,
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    if let Some(cl) = resp.content_length()
        && cl > max_bytes as u64
    {
        bail!("Page image exceeded size limit.");
    }
    let mut buf = Vec::with_capacity(
        resp.content_length()
            .map_or(64 * 1024, |n| (n as usize).min(max_bytes)),
    );
    loop {
        if cancel.load(AtomicOrdering::Relaxed) {
            bail!("Download cancelled.");
        }
        let next_chunk = tokio::select! {
            biased;
            () = wait_for_cancel(cancel) => bail!("Download cancelled."),
            chunk = resp.chunk() => chunk,
        };
        match next_chunk {
            Ok(Some(chunk)) => {
                if buf.len().saturating_add(chunk.len()) > max_bytes {
                    bail!("Page image exceeded size limit.");
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(err) => {
                if err.is_timeout() {
                    bail!("Page download timed out.");
                }
                bail!("Page download interrupted.");
            }
        }
    }
    Ok(buf)
}

pub(super) async fn fetch_image_with_retry(
    client: &Client,
    url: &str,
    referer: &str,
    cancel: &AtomicBool,
) -> Result<(Vec<u8>, &'static str)> {
    const TIMEOUT_SECS: [u64; 3] = [8, 15, 25];
    const BACKOFF_MS: [u64; 3] = [0, 120, 300];
    let mut last_err = anyhow::anyhow!("Couldn't fetch page image.");
    for attempt in 0..3 {
        if cancel.load(AtomicOrdering::Relaxed) {
            bail!("Download cancelled.");
        }
        if BACKOFF_MS[attempt] > 0 {
            tokio::select! {
                biased;
                () = wait_for_cancel(cancel) => bail!("Download cancelled."),
                () = tokio::time::sleep(Duration::from_millis(BACKOFF_MS[attempt])) => {}
            }
        }
        let mut req = client
            .get(url)
            .header(REFERER, referer)
            .header(
                ACCEPT,
                "image/webp,image/png,image/jpeg,image/gif,*/*;q=0.8",
            )
            .timeout(Duration::from_secs(TIMEOUT_SECS[attempt]));
        if let Some(ua) = user_agent_for_image_url(url) {
            req = req.header(USER_AGENT, ua);
        }
        let req_fut = req.send();
        let resp = tokio::select! {
            biased;
            () = wait_for_cancel(cancel) => bail!("Download cancelled."),
            r = req_fut => match r {
                Ok(r) => r,
                Err(err) => {
                    last_err = if err.is_timeout() {
                        anyhow::anyhow!("Page server timed out.")
                    } else if err.is_connect() {
                        anyhow::anyhow!("Couldn't connect to page server.")
                    } else {
                        anyhow::anyhow!("Page request failed.")
                    };
                    continue;
                }
            }
        };
        let status = resp.status();
        if !status.is_success() {
            last_err = anyhow::anyhow!("Page server returned HTTP {}.", status.as_u16());
            if status.as_u16() == 404 || status.as_u16() == 410 {
                break;
            }
            continue;
        }
        let bytes = match read_image_bytes_capped(resp, MAX_IMAGE_BYTES, cancel).await {
            Ok(b) => b,
            Err(err) => {
                if cancel.load(AtomicOrdering::Relaxed) {
                    return Err(err);
                }
                last_err = err;
                continue;
            }
        };
        if bytes.is_empty() {
            last_err = anyhow::anyhow!("Downloaded page image was empty.");
            continue;
        }
        if let Some(ext) = sniff_image_ext(&bytes) {
            return Ok((bytes, ext));
        }
        last_err = anyhow::anyhow!("Downloaded payload was not a supported image.");
    }
    Err(last_err)
}
