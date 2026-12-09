//! Manual redirect walking, download response validation, and single-stream buffered file I/O
//! for Z-Library book downloads.

use super::{
    filename::derive_download_filename,
    http::{is_bot_protection, read_response_bytes_capped, urls_same_origin},
    types::{ZlibBook, ZlibError, ZlibSession},
};
use futures::StreamExt as _;
use kt_core::fs_util::human_bytes;
use reqwest::{
    Client, StatusCode,
    header::{CONTENT_TYPE, COOKIE, LOCATION, REFERER},
};
use std::{
    fs::{self, File},
    io::{BufWriter, Write as _},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use url::Url;

pub(super) enum RedirectOutcome {
    Ready(reqwest::Response, Url),
    Retry(ZlibError),
    Fatal(ZlibError),
}

pub(super) enum ResponseValidation {
    Ready {
        resp: reqwest::Response,
        filename: String,
    },
    Retry(ZlibError),
    Fatal(ZlibError),
}

pub(super) enum StreamOutcome {
    Completed(u64),
    Retry(ZlibError),
    Fatal(ZlibError),
}

/// Follow up to 10 redirects manually so session cookies are NEVER sent to off-origin CDN hosts.
pub(super) async fn follow_download_redirects(
    dl_client: &Client,
    domain: &str,
    base_parsed: Option<&Url>,
    session: Option<&ZlibSession>,
    download_url: &str,
    cancel: &AtomicBool,
) -> RedirectOutcome {
    let mut current_url = match Url::parse(download_url) {
        Ok(u) => u,
        Err(err) => {
            return RedirectOutcome::Fatal(ZlibError::Unavailable {
                message: format!("Invalid download URL: {err}"),
            });
        }
    };

    for hop in 0..=10 {
        if cancel.load(Ordering::Relaxed) {
            return RedirectOutcome::Fatal(ZlibError::Cancelled);
        }
        let same_origin = base_parsed.is_some_and(|b| urls_same_origin(b, &current_url));
        let mut req = dl_client.get(current_url.clone());
        if same_origin {
            req = req.header(REFERER, format!("{}/", domain.trim_end_matches('/')));
            if let Some(sess) = session
                && sess.is_authenticated()
            {
                let cookie = format!(
                    "remix_userid={}; remix_userkey={}",
                    sess.user_id.trim(),
                    sess.user_key.trim()
                );
                req = req.header(COOKIE, cookie);
            }
        }
        let resp = match req.send().await {
            Ok(r) => r,
            Err(err) => {
                return RedirectOutcome::Retry(ZlibError::Network(format!(
                    "Download request failed: {err}"
                )));
            }
        };
        if resp.status().is_redirection() {
            if hop >= 10 {
                return RedirectOutcome::Fatal(ZlibError::Unavailable {
                    message: "Too many redirects while downloading book.".to_owned(),
                });
            }
            let Some(loc) = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()) else {
                return RedirectOutcome::Ready(resp, current_url);
            };
            match current_url.join(loc.trim()) {
                Ok(next) if matches!(next.scheme(), "http" | "https") => {
                    current_url = next;
                    continue;
                }
                _ => {
                    return RedirectOutcome::Fatal(ZlibError::Unavailable {
                        message: "Z-Library returned an invalid download redirect.".to_owned(),
                    });
                }
            }
        }
        return RedirectOutcome::Ready(resp, current_url);
    }

    RedirectOutcome::Retry(ZlibError::Network("Empty download response.".to_owned()))
}

/// Inspect status code and Content-Type to detect transient CDN errors, bot protection,
/// daily-limit HTML pages, and auth walls before creating output files.
pub(super) async fn validate_download_response(
    resp: reqwest::Response,
    domain: &str,
    book: &ZlibBook,
) -> ResponseValidation {
    let status = resp.status();
    let ctype = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();

    if matches!(
        status,
        StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT
    ) {
        let peek = read_response_bytes_capped(resp, 256 * 1024)
            .await
            .unwrap_or_default();
        if is_bot_protection(status, &ctype, &peek) {
            return ResponseValidation::Fatal(ZlibError::BotProtection {
                domain: domain.to_owned(),
                status: status.as_u16(),
            });
        }
        return ResponseValidation::Retry(ZlibError::Network(format!(
            "Z-Library CDN returned HTTP {}",
            status.as_u16()
        )));
    }

    if !status.is_success() {
        let body = read_response_bytes_capped(resp, 256 * 1024)
            .await
            .unwrap_or_default();
        if is_bot_protection(status, &ctype, &body) {
            return ResponseValidation::Fatal(ZlibError::BotProtection {
                domain: domain.to_owned(),
                status: status.as_u16(),
            });
        }
        let lower = String::from_utf8_lossy(&body).to_ascii_lowercase();
        if lower.contains("daily limit") || lower.contains("download limit") {
            return ResponseValidation::Fatal(ZlibError::DailyLimitReached {
                message: "Z-Library daily download limit reached. Try again after the daily reset or sign in for a higher quota.".to_owned(),
            });
        }
        return ResponseValidation::Fatal(ZlibError::Unavailable {
            message: format!("Download failed with HTTP {}", status.as_u16()),
        });
    }

    let filename = derive_download_filename(resp.headers(), book);
    let ext_is_html = matches!(
        Path::new(&filename)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("html" | "htm" | "xhtml")
    );
    let ctype_lower = ctype.to_ascii_lowercase();
    let ctype_is_html =
        ctype_lower.contains("text/html") || ctype_lower.contains("application/xhtml+xml");
    if ctype_is_html && !ext_is_html {
        let body = read_response_bytes_capped(resp, 256 * 1024)
            .await
            .unwrap_or_default();
        if is_bot_protection(status, &ctype, &body) {
            return ResponseValidation::Fatal(ZlibError::BotProtection {
                domain: domain.to_owned(),
                status: status.as_u16(),
            });
        }
        let lower = String::from_utf8_lossy(&body).to_ascii_lowercase();
        if lower.contains("daily limit")
            || lower.contains("download limit")
            || lower.contains("too many downloads")
        {
            return ResponseValidation::Fatal(ZlibError::DailyLimitReached {
                message: "You've reached your Z-Library daily download limit. Try again tomorrow or sign in for more daily downloads.".to_owned(),
            });
        }
        if lower.contains("sign in") || lower.contains("log in") || lower.contains("please login") {
            return ResponseValidation::Fatal(ZlibError::AuthRequired {
                message: "Z-Library requires signing in to download this file. Sign in under Settings → Z-Library.".to_owned(),
            });
        }
        return ResponseValidation::Fatal(ZlibError::Unavailable {
            message: "Z-Library returned a web page instead of the book file.".to_owned(),
        });
    }

    ResponseValidation::Ready { resp, filename }
}

/// Stream a single HTTP response body through a bounded channel into a buffered file writer.
pub(super) async fn stream_single_response<F>(
    resp: reqwest::Response,
    tmp_path: &Path,
    total_bytes: Option<u64>,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> StreamOutcome
where
    F: FnMut(u64, Option<u64>, &str),
{
    let (tx, rx) = async_channel::bounded::<bytes::Bytes>(32);
    let writer_tmp = tmp_path.to_path_buf();
    let writer_handle = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        let file = File::create(&writer_tmp)?;
        let mut out_file = BufWriter::with_capacity(512 * 1024, file);
        while let Ok(chunk) = rx.recv_blocking() {
            out_file.write_all(&chunk)?;
        }
        out_file.flush()?;
        Ok(())
    });

    let mut stream = resp.bytes_stream();
    let mut stream_err: Option<ZlibError> = None;
    let mut downloaded = 0u64;

    while let Some(chunk_res) = stream.next().await {
        if cancel.load(Ordering::Relaxed) {
            stream_err = Some(ZlibError::Cancelled);
            break;
        }
        let chunk = match chunk_res {
            Ok(c) => c,
            Err(err) => {
                stream_err = Some(ZlibError::Network(format!("Download interrupted: {err}")));
                break;
            }
        };
        let chunk_len = chunk.len() as u64;
        if tx.send(chunk).await.is_err() {
            stream_err = Some(ZlibError::Network(
                "Failed saving downloaded file.".to_owned(),
            ));
            break;
        }
        downloaded += chunk_len;
        let status_msg = match total_bytes {
            Some(tot) if tot > 0 => format!("{} / {}", human_bytes(downloaded), human_bytes(tot)),
            _ => human_bytes(downloaded),
        };
        on_progress(downloaded, total_bytes, &status_msg);
    }
    drop(tx);
    let writer_res = writer_handle.await;

    if let Some(err) = stream_err {
        return if matches!(err, ZlibError::Cancelled) {
            StreamOutcome::Fatal(err)
        } else {
            StreamOutcome::Retry(err)
        };
    }

    match writer_res {
        Ok(Ok(())) => StreamOutcome::Completed(downloaded),
        Ok(Err(err)) => StreamOutcome::Fatal(ZlibError::Network(format!(
            "Failed saving downloaded file: {err}"
        ))),
        Err(err) => {
            StreamOutcome::Fatal(ZlibError::Network(format!("Download writer failed: {err}")))
        }
    }
}

pub(super) async fn cleanup_pair(tmp_path: &Path, final_path: &Path) {
    let (rm_tmp, rm_final) = (tmp_path.to_path_buf(), final_path.to_path_buf());
    let _ = tokio::task::spawn_blocking(move || {
        let _ = fs::remove_file(rm_tmp);
        let _ = fs::remove_file(rm_final);
    })
    .await;
}
