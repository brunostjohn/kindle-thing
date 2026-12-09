//! Z-Library book file download orchestration with same-origin cookie scoping, retry logic,
//! and seamless handoff to parallel byte-range downloads or single-stream buffered I/O.

use super::{
    download_range::{ParallelRangeOutcome, try_parallel_range_download},
    download_stream::{
        RedirectOutcome, ResponseValidation, StreamOutcome, cleanup_pair,
        follow_download_redirects, stream_single_response, validate_download_response,
    },
    filename::reserve_unique_dest_path,
    http::{eapi_request, shared_download_client, urls_same_origin},
    parse::url_path_segment,
    types::{DEFAULT_DOWNLOAD_RETRIES, RANGE_DOWNLOAD_MIN_BYTES, ZlibBook, ZlibError, ZlibSession},
};
use kt_core::{fs_util::replace_file, text::absolutize_url};
use reqwest::{Client, StatusCode, header::ACCEPT_RANGES};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use url::Url;
use uuid::Uuid;

/// Download a Z-Library book to `dest_dir` with live byte progress and cancellation support.
///
/// Works for authenticated accounts (via `/eapi/book/{id}/{hash}/file`) and also attempts
/// unauthenticated downloads cleanly, translating daily-limit and login-required responses into
/// explicit `ZlibError` variants.
pub async fn download_book<F>(
    client: &Client,
    domain: &str,
    session: Option<&ZlibSession>,
    book: &ZlibBook,
    dest_dir: &Path,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> std::result::Result<PathBuf, ZlibError>
where
    F: FnMut(u64, Option<u64>, &str),
{
    if cancel.load(Ordering::Relaxed) {
        return Err(ZlibError::Cancelled);
    }
    if book.id.is_empty() || book.hash.is_empty() {
        return Err(ZlibError::Unavailable {
            message: "Book is missing its Z-Library download identifier.".to_owned(),
        });
    }

    on_progress(0, None, "Requesting download link…");
    let file_path = format!(
        "/eapi/book/{}/{}/file",
        url_path_segment(&book.id),
        url_path_segment(&book.hash)
    );

    let resolved_url = match eapi_request(
        client,
        domain,
        reqwest::Method::GET,
        &file_path,
        None,
        session,
    )
    .await
    {
        Ok(json) => {
            let link = json
                .get("file")
                .and_then(|f| f.get("downloadLink"))
                .and_then(serde_json::Value::as_str)
                .or_else(|| json.get("downloadLink").and_then(serde_json::Value::as_str))
                .or_else(|| json.get("url").and_then(serde_json::Value::as_str))
                .or_else(|| json.get("link").and_then(serde_json::Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| absolutize_url(domain, s));
            match link {
                Some(u) => u,
                None => {
                    return Err(ZlibError::Unavailable {
                        message: "Z-Library did not return a download link for this book."
                            .to_owned(),
                    });
                }
            }
        }
        Err(ZlibError::AuthRequired { message }) => {
            // Unauthenticated fallback: if the mirror exposes a direct `/dl/...` path without a
            // challenge or login wall, try it gracefully; otherwise return the clean error.
            if !book.dl_path.trim().is_empty() {
                let candidate = absolutize_url(domain, &book.dl_path);
                match try_direct_download(
                    domain,
                    None,
                    &candidate,
                    book,
                    dest_dir,
                    cancel,
                    &mut on_progress,
                )
                .await
                {
                    Ok(path) => return Ok(path),
                    Err(ZlibError::DailyLimitReached { message }) => {
                        return Err(ZlibError::DailyLimitReached { message });
                    }
                    Err(ZlibError::Cancelled) => return Err(ZlibError::Cancelled),
                    Err(_) => return Err(ZlibError::AuthRequired { message }),
                }
            }
            return Err(ZlibError::AuthRequired { message });
        }
        Err(other) => return Err(other),
    };

    try_direct_download(
        domain,
        session,
        &resolved_url,
        book,
        dest_dir,
        cancel,
        &mut on_progress,
    )
    .await
}

pub(super) async fn try_direct_download<F>(
    domain: &str,
    session: Option<&ZlibSession>,
    download_url: &str,
    book: &ZlibBook,
    dest_dir: &Path,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> std::result::Result<PathBuf, ZlibError>
where
    F: FnMut(u64, Option<u64>, &str),
{
    let dl_client = shared_download_client();
    let base_parsed = Url::parse(domain).ok();

    let mut last_err: Option<ZlibError> = None;
    for attempt in 0..=DEFAULT_DOWNLOAD_RETRIES {
        if cancel.load(Ordering::Relaxed) {
            return Err(ZlibError::Cancelled);
        }
        if attempt > 0 {
            let backoff = Duration::from_secs(1 << (attempt - 1));
            tokio::time::sleep(backoff).await;
        }

        let (resp, current_url) = match follow_download_redirects(
            dl_client,
            domain,
            base_parsed.as_ref(),
            session,
            download_url,
            cancel,
        )
        .await
        {
            RedirectOutcome::Ready(resp, url) => (resp, url),
            RedirectOutcome::Retry(err) => {
                last_err = Some(err);
                continue;
            }
            RedirectOutcome::Fatal(err) => return Err(err),
        };

        let status = resp.status();
        let (resp, filename) = match validate_download_response(resp, domain, book).await {
            ResponseValidation::Ready { resp, filename } => (resp, filename),
            ResponseValidation::Retry(err) => {
                last_err = Some(err);
                continue;
            }
            ResponseValidation::Fatal(err) => return Err(err),
        };

        let dest_dir_owned = dest_dir.to_path_buf();
        let filename_owned = filename.clone();
        let final_path = tokio::task::spawn_blocking(move || -> std::io::Result<PathBuf> {
            fs::create_dir_all(&dest_dir_owned)?;
            reserve_unique_dest_path(&dest_dir_owned, &filename_owned)
        })
        .await
        .map_err(|e| ZlibError::Network(format!("Download task failed: {e}")))?
        .map_err(|e| ZlibError::Network(format!("Couldn't prepare download file: {e}")))?;

        let tmp_path = final_path.with_extension(format!(
            "part-{}",
            &Uuid::new_v4().simple().to_string()[..8]
        ));

        let exact_content_len = resp.content_length();
        let total_bytes =
            exact_content_len.or_else(|| (book.filesize_bytes > 0).then_some(book.filesize_bytes));
        let accepts_ranges = status == StatusCode::OK
            && resp
                .headers()
                .get(ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| s.to_ascii_lowercase().contains("bytes"));

        let mut resp_for_single: Option<reqwest::Response> = Some(resp);
        let mut downloaded = 0u64;
        let mut retry_attempt = false;

        if accepts_ranges
            && let Some(exact_len) = exact_content_len
            && exact_len >= RANGE_DOWNLOAD_MIN_BYTES
        {
            let same_origin = base_parsed
                .as_ref()
                .is_some_and(|b| urls_same_origin(b, &current_url));
            let range_cookie = if same_origin {
                session.filter(|s| s.is_authenticated()).map(|s| {
                    format!(
                        "remix_userid={}; remix_userkey={}",
                        s.user_id.trim(),
                        s.user_key.trim()
                    )
                })
            } else {
                None
            };
            let range_referer = same_origin.then(|| format!("{}/", domain.trim_end_matches('/')));
            let original_resp = resp_for_single.take().unwrap();
            match try_parallel_range_download(
                dl_client,
                &current_url,
                base_parsed.as_ref(),
                original_resp,
                exact_len,
                range_referer.as_deref(),
                range_cookie.as_deref(),
                &tmp_path,
                cancel,
                on_progress,
            )
            .await
            {
                ParallelRangeOutcome::Completed(written) => {
                    downloaded = written;
                }
                ParallelRangeOutcome::FallbackSingle(orig_resp) => {
                    let rm_tmp = tmp_path.clone();
                    let _ = tokio::task::spawn_blocking(move || fs::remove_file(rm_tmp)).await;
                    resp_for_single = Some(orig_resp);
                }
                ParallelRangeOutcome::Err(ZlibError::Cancelled) => {
                    cleanup_pair(&tmp_path, &final_path).await;
                    return Err(ZlibError::Cancelled);
                }
                ParallelRangeOutcome::Err(err) => {
                    cleanup_pair(&tmp_path, &final_path).await;
                    last_err = Some(err);
                    retry_attempt = true;
                }
            }
        }

        if retry_attempt {
            continue;
        }

        if let Some(resp) = resp_for_single {
            match stream_single_response(resp, &tmp_path, total_bytes, cancel, on_progress).await {
                StreamOutcome::Completed(written) => {
                    downloaded = written;
                }
                StreamOutcome::Retry(err) => {
                    cleanup_pair(&tmp_path, &final_path).await;
                    last_err = Some(err);
                    continue;
                }
                StreamOutcome::Fatal(err) => {
                    cleanup_pair(&tmp_path, &final_path).await;
                    return Err(err);
                }
            }
        }

        if downloaded == 0 {
            cleanup_pair(&tmp_path, &final_path).await;
            return Err(ZlibError::Unavailable {
                message: "Downloaded file was empty.".to_owned(),
            });
        }

        let (src_tmp, dst_final) = (tmp_path.clone(), final_path.clone());
        tokio::task::spawn_blocking(move || replace_file(&src_tmp, &dst_final))
            .await
            .map_err(|e| ZlibError::Network(format!("Couldn't finalize download: {e}")))?
            .map_err(|e| ZlibError::Network(format!("Couldn't finalize download: {e}")))?;
        return Ok(final_path);
    }

    Err(last_err.unwrap_or_else(|| ZlibError::Network("Download failed.".to_owned())))
}
