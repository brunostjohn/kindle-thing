//! Pooled Z-Library HTTP clients, same-origin redirect guards, EAPI calls, and range checks.

use super::types::{EAPI_SOURCE_HEADER, MAX_EAPI_BODY_BYTES, USER_AGENT, ZlibError, ZlibSession};
use anyhow::{Context, Result};
use futures::StreamExt as _;
use reqwest::{
    Client, StatusCode,
    header::{ACCEPT, CONTENT_TYPE, COOKIE, HeaderMap, HeaderValue},
    redirect,
};
use std::{fs::File, sync::OnceLock, time::Duration};
use url::Url;

pub fn build_http_client(timeout_secs: u64) -> Result<Client> {
    Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(timeout_secs))
        .connect_timeout(Duration::from_secs(6))
        .pool_max_idle_per_host(16)
        .pool_idle_timeout(Duration::from_secs(30))
        .tcp_nodelay(true)
        .tcp_keepalive(Some(Duration::from_secs(30)))
        .http2_adaptive_window(true)
        .http2_initial_stream_window_size(1024 * 1024)
        .http2_initial_connection_window_size(4 * 1024 * 1024)
        .redirect(redirect::Policy::limited(8))
        .build()
        .context("Failed to initialize HTTP client")
}

/// Dedicated no-redirect EAPI client so sensitive `remix-userid` / `remix-userkey` headers are
/// strictly scoped to same-origin hops and never exfiltrated on cross-origin redirects.
fn shared_eapi_client() -> &'static Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(25))
            .connect_timeout(Duration::from_secs(6))
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(30))
            .tcp_nodelay(true)
            .tcp_keepalive(Some(Duration::from_secs(30)))
            .http2_adaptive_window(true)
            .http2_initial_stream_window_size(512 * 1024)
            .http2_initial_connection_window_size(2 * 1024 * 1024)
            .redirect(redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| Client::new())
    })
}

/// Shared pooled HTTP client for file downloads with manual redirect handling so sensitive
/// Z-Library session cookies stay strictly scoped to the configured origin while preserving DNS,
/// TLS session tickets, and HTTP/2 connection pools across consecutive book downloads.
pub(super) fn shared_download_client() -> &'static Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        Client::builder()
            .user_agent(USER_AGENT)
            .read_timeout(Duration::from_secs(60))
            .connect_timeout(Duration::from_secs(20))
            .pool_max_idle_per_host(16)
            .pool_idle_timeout(Duration::from_secs(30))
            .tcp_nodelay(true)
            .tcp_keepalive(Some(Duration::from_secs(30)))
            .http2_adaptive_window(true)
            .http2_initial_stream_window_size(1024 * 1024)
            .http2_initial_connection_window_size(4 * 1024 * 1024)
            .redirect(redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| Client::new())
    })
}

pub(super) async fn read_response_bytes_capped(
    resp: reqwest::Response,
    max_bytes: usize,
) -> std::result::Result<Vec<u8>, ZlibError> {
    if let Some(len) = resp.content_length()
        && len > max_bytes as u64
    {
        return Err(ZlibError::Network(
            "Z-Library returned an unexpectedly large response.".to_owned(),
        ));
    }
    let mut out = Vec::with_capacity(
        resp.content_length()
            .map_or(0, |l| (l as usize).min(max_bytes).min(256 * 1024)),
    );
    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res
            .map_err(|e| ZlibError::Network(format!("Failed reading Z-Library response: {e}")))?;
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ZlibError::Network(
                "Z-Library returned an unexpectedly large response.".to_owned(),
            ));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Strictly verify `Content-Range: bytes {start}-{end}/{total}` matches the requested byte range
/// so a misbehaving proxy/CDN returning `206` with offset `0` can never silently corrupt a file.
pub(super) fn verify_content_range(
    headers: &HeaderMap,
    expected_start: u64,
    expected_end: u64,
    expected_total: u64,
) -> bool {
    let Some(raw) = headers
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let trimmed = raw.trim();
    let Some(rest) = trimmed
        .strip_prefix("bytes ")
        .or_else(|| trimmed.strip_prefix("BYTES "))
    else {
        return false;
    };
    let Some((range_part, total_part)) = rest.trim().split_once('/') else {
        return false;
    };
    let Some((s_str, e_str)) = range_part.trim().split_once('-') else {
        return false;
    };
    let (Ok(start), Ok(end)) = (s_str.trim().parse::<u64>(), e_str.trim().parse::<u64>()) else {
        return false;
    };
    let total_ok = total_part.trim() == "*"
        || total_part
            .trim()
            .parse::<u64>()
            .is_ok_and(|t| t == expected_total);
    total_ok && start == expected_start && end >= expected_start && end <= expected_end
}

pub(super) fn write_all_at_offset(file: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt as _;
        file.write_all_at(buf, offset)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt as _;
        let mut remaining = buf;
        let mut pos = offset;
        while !remaining.is_empty() {
            let n = file.seek_write(remaining, pos)?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "failed to write whole buffer",
                ));
            }
            remaining = &remaining[n..];
            pos += n as u64;
        }
        Ok(())
    }
}

pub(super) fn urls_same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str()
            .zip(b.host_str())
            .is_some_and(|(ah, bh)| ah.eq_ignore_ascii_case(bh))
        && a.port_or_known_default() == b.port_or_known_default()
}

pub(super) fn is_bot_protection(status: StatusCode, content_type: &str, body: &[u8]) -> bool {
    let code = status.as_u16();
    if code == 513 || code == 517 {
        return true;
    }
    let is_html = content_type.is_empty()
        || content_type.to_ascii_lowercase().contains("text/html")
        || content_type
            .to_ascii_lowercase()
            .contains("application/xhtml+xml");
    if !is_html {
        return false;
    }
    let head_len = body.len().min(8192);
    let head = String::from_utf8_lossy(&body[..head_len]).to_ascii_lowercase();
    head.contains("<title>access denied | diamwall</title>")
        || head.contains("<title>checking your browser")
        || head.contains("diamwall") && head.contains("<title")
        || (head.contains("cf-browser-verification") || head.contains("just a moment..."))
}

pub(super) fn classify_eapi_error(error_text: &str, authenticated: bool) -> ZlibError {
    let lower = error_text.trim().to_ascii_lowercase();
    if lower.contains("daily limit")
        || lower.contains("limit reached")
        || lower.contains("downloads limit")
        || lower.contains("download limit")
        || lower.contains("too many downloads")
        || lower.contains("24 hours")
        || lower.contains("exceeded")
    {
        return ZlibError::DailyLimitReached {
            message: format!(
                "Z-Library daily download limit reached: {}",
                error_text.trim()
            ),
        };
    }
    if lower.contains("please login")
        || lower.contains("not authorized")
        || lower.contains("unauthorized")
        || lower.contains("authorization required")
        || lower.contains("invalid credentials")
    {
        if authenticated {
            return ZlibError::SessionExpired {
                message: "Your Z-Library session expired or was revoked. Please sign in again in Settings → Z-Library.".to_owned(),
            };
        }
        return ZlibError::AuthRequired {
            message: "Z-Library requires signing in to download this book (free accounts get 10 downloads/day). Sign in under Settings → Z-Library.".to_owned(),
        };
    }
    ZlibError::Unavailable {
        message: if error_text.trim().is_empty() {
            "Z-Library rejected the request.".to_owned()
        } else {
            format!("Z-Library: {}", error_text.trim())
        },
    }
}

fn apply_session_headers(headers: &mut HeaderMap, session: Option<&ZlibSession>) {
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers.insert("source", HeaderValue::from_static(EAPI_SOURCE_HEADER));
    if let Some(sess) = session
        && sess.is_authenticated()
    {
        if let Ok(v) = HeaderValue::from_str(sess.user_id.trim()) {
            headers.insert("remix-userid", v);
        }
        if let Ok(v) = HeaderValue::from_str(sess.user_key.trim()) {
            headers.insert("remix-userkey", v);
        }
        let cookie_str = format!(
            "remix_userid={}; remix_userkey={}",
            sess.user_id.trim(),
            sess.user_key.trim()
        );
        if let Ok(v) = HeaderValue::from_str(&cookie_str) {
            headers.insert(COOKIE, v);
        }
    }
}

pub(super) async fn eapi_request(
    _client: &Client,
    domain: &str,
    method: reqwest::Method,
    path: &str,
    form_params: Option<&[(String, String)]>,
    session: Option<&ZlibSession>,
) -> std::result::Result<serde_json::Value, ZlibError> {
    let eapi_client = shared_eapi_client();
    let base_parsed = Url::parse(domain).ok();
    let mut current_url = Url::parse(&format!("{}{}", domain.trim_end_matches('/'), path))
        .map_err(|err| ZlibError::Network(format!("Invalid Z-Library URL: {err}")))?;
    let mut cur_method = method;
    let mut cur_form = form_params;

    let mut resp_opt = None;
    for hop in 0..=4 {
        let same_origin = base_parsed
            .as_ref()
            .is_some_and(|b| urls_same_origin(b, &current_url));
        let mut headers = HeaderMap::new();
        // NEVER send `remix-userid` / `remix-userkey` / session cookies to off-origin hosts.
        apply_session_headers(&mut headers, if same_origin { session } else { None });

        let mut req = eapi_client
            .request(cur_method.clone(), current_url.clone())
            .headers(headers);
        if let Some(params) = cur_form {
            req = req.form(params);
        }

        let r = req.send().await.map_err(|err| {
            if err.is_timeout() {
                ZlibError::Network(format!("Timed out contacting Z-Library ({domain})."))
            } else {
                ZlibError::Network(format!("Couldn't reach Z-Library ({domain}): {err}"))
            }
        })?;

        if r.status().is_redirection() {
            if hop >= 4 {
                return Err(ZlibError::Network(
                    "Too many redirects contacting Z-Library.".to_owned(),
                ));
            }
            let Some(loc) = r
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                resp_opt = Some(r);
                break;
            };
            let next_url = current_url
                .join(loc.trim())
                .map_err(|_| ZlibError::Network("Invalid redirect from Z-Library.".to_owned()))?;
            // Reject cross-origin redirects for authenticated API requests to prevent token leaks.
            if session.is_some_and(ZlibSession::is_authenticated)
                && !base_parsed
                    .as_ref()
                    .is_some_and(|b| urls_same_origin(b, &next_url))
            {
                return Err(ZlibError::Network(
                    "Z-Library mirror redirected to an untrusted host.".to_owned(),
                ));
            }
            if matches!(
                r.status(),
                StatusCode::SEE_OTHER | StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND
            ) {
                cur_method = reqwest::Method::GET;
                cur_form = None;
            }
            current_url = next_url;
            continue;
        }
        resp_opt = Some(r);
        break;
    }

    let resp =
        resp_opt.ok_or_else(|| ZlibError::Network("Empty Z-Library response.".to_owned()))?;
    let status = resp.status();
    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let body = read_response_bytes_capped(resp, MAX_EAPI_BODY_BYTES).await?;
    if is_bot_protection(status, &content_type, &body) {
        return Err(ZlibError::BotProtection {
            domain: domain.to_owned(),
            status: status.as_u16(),
        });
    }

    if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&body) {
        if json.get("success").and_then(serde_json::Value::as_i64) == Some(0) {
            let err_msg = json
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let authenticated = session.is_some_and(ZlibSession::is_authenticated);
            if path != "/eapi/user/login" {
                return Err(classify_eapi_error(err_msg, authenticated));
            }
            return Ok(json);
        }
        return Ok(json);
    }

    if !status.is_success() {
        return Err(ZlibError::Network(format!(
            "Z-Library returned HTTP {} from {domain}",
            status.as_u16()
        )));
    }
    Err(ZlibError::Network(
        "Z-Library returned an unreadable response.".to_owned(),
    ))
}
