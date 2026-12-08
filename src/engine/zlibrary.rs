use crate::engine::metadata::{
    extract_isbn_from_text, normalize_asin, normalize_isbn, parse_filename_metadata,
};
use anyhow::{Context, Result};
use futures::StreamExt as _;
use reqwest::{
    Client, StatusCode,
    header::{
        ACCEPT, ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_TYPE, COOKIE, HeaderMap, HeaderValue,
        RANGE, REFERER,
    },
    redirect,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fmt,
    fs::{self, File},
    io::{BufWriter, Write as _},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use url::Url;
use uuid::Uuid;

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const EAPI_SOURCE_HEADER: &str = "android";
const SESSION_FILE_NAME: &str = "zlib_session.json";
const MAX_EAPI_BODY_BYTES: usize = 32 * 1024 * 1024;
const DEFAULT_DOWNLOAD_RETRIES: usize = 2;
/// Minimum file size to engage parallel byte-range segmented downloads when `Accept-Ranges: bytes`
/// is supported by the CDN.
const RANGE_DOWNLOAD_MIN_BYTES: u64 = 2 * 1024 * 1024;

/// Official Z-Library domains ordered with the most reliably EAPI-reachable domains first.
/// Users can also configure any custom or personal domain (e.g. `https://z-lib.sk`).
pub const KNOWN_ZLIB_DOMAINS: &[&str] = &[
    "https://z-lib.by",
    "https://z-library.ec",
    "https://z-library.website",
    "https://z-lib.gd",
    "https://z-lib.gl",
    "https://z-library.qa",
    "https://zlib.bz",
    "https://z-lib.sk",
    "https://z-library.sk",
    "https://1lib.sk",
    "https://z-lib.fm",
    "https://z-library.im",
    "https://article.sk",
    "https://articles.sk",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZlibError {
    DailyLimitReached { message: String },
    AuthRequired { message: String },
    SessionExpired { message: String },
    BotProtection { domain: String, status: u16 },
    LoginFailed { message: String },
    NoWorkingDomain { message: String },
    Unavailable { message: String },
    Cancelled,
    Network(String),
}

impl ZlibError {
    pub fn is_daily_limit(&self) -> bool {
        matches!(self, Self::DailyLimitReached { .. })
    }

    pub fn is_auth_required(&self) -> bool {
        matches!(
            self,
            Self::AuthRequired { .. } | Self::SessionExpired { .. }
        )
    }
}

impl fmt::Display for ZlibError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DailyLimitReached { message } => write!(f, "{message}"),
            Self::AuthRequired { message } => write!(f, "{message}"),
            Self::SessionExpired { message } => write!(f, "{message}"),
            Self::BotProtection { domain, status } => write!(
                f,
                "Z-Library domain {domain} requested browser verification (HTTP {status}). Switch to Auto or another working mirror in Settings → Z-Library."
            ),
            Self::LoginFailed { message } => write!(f, "{message}"),
            Self::NoWorkingDomain { message } => write!(f, "{message}"),
            Self::Unavailable { message } => write!(f, "{message}"),
            Self::Cancelled => write!(f, "Download cancelled."),
            Self::Network(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for ZlibError {}

/// Persisted Z-Library session (stores only session tokens returned by login, never the password).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ZlibSession {
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub user_id: String,
    #[serde(default)]
    pub user_key: String,
    #[serde(default)]
    pub daily_used: Option<u32>,
    #[serde(default)]
    pub daily_limit: Option<u32>,
    #[serde(default)]
    pub personal_domains: Vec<String>,
}

impl ZlibSession {
    pub fn is_authenticated(&self) -> bool {
        !self.user_id.trim().is_empty() && !self.user_key.trim().is_empty()
    }

    pub fn daily_remaining(&self) -> Option<u32> {
        Some(
            self.daily_limit?
                .saturating_sub(self.daily_used.unwrap_or(0)),
        )
    }

    pub fn quota_summary(&self) -> Option<String> {
        let limit = self.daily_limit?;
        let rem = self.daily_remaining()?;
        Some(format!("{rem} of {limit} downloads remaining today"))
    }

    pub fn load(root: &Path) -> Self {
        let path = root.join(SESSION_FILE_NAME);
        fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, root: &Path) -> Result<()> {
        fs::create_dir_all(root)?;
        let path = root.join(SESSION_FILE_NAME);
        let tmp = root.join(format!(
            ".{SESSION_FILE_NAME}.{}.tmp",
            &Uuid::new_v4().simple().to_string()[..8]
        ));
        let payload = serde_json::to_vec_pretty(self)?;
        let write_res = (|| -> std::io::Result<()> {
            #[cfg(unix)]
            let mut file = {
                use std::os::unix::fs::OpenOptionsExt as _;
                fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(&tmp)?
            };
            #[cfg(not(unix))]
            let mut file = File::create(&tmp)?;
            file.write_all(&payload)?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(err.into());
        }
        if let Err(err) = crate::platform::replace_file(&tmp, &path) {
            let _ = fs::remove_file(&tmp);
            return Err(err.into());
        }
        Ok(())
    }

    pub fn clear_file(root: &Path) {
        let _ = fs::remove_file(root.join(SESSION_FILE_NAME));
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ZlibBook {
    pub id: String,
    pub hash: String,
    pub title: String,
    pub author: String,
    pub series: String,
    pub volume: String,
    pub year: String,
    pub edition: String,
    pub publisher: String,
    pub isbn: String,
    pub asin: String,
    pub language: String,
    pub pages: Option<u32>,
    pub cover_url: Option<String>,
    pub extension: String,
    pub filesize_bytes: u64,
    pub filesize_label: String,
    pub description: String,
    pub categories: Vec<String>,
    pub rating: String,
    pub quality: String,
    pub dl_path: String,
    pub href: String,
}

impl ZlibBook {
    pub fn dedupe_key(&self) -> String {
        if !self.id.is_empty() && !self.hash.is_empty() {
            format!("{}:{}", self.id, self.hash)
        } else if !self.id.is_empty() {
            self.id.clone()
        } else {
            format!("{}|{}|{}", self.title, self.author, self.extension)
        }
    }

    /// Kindle-friendliness ranking (higher is preferred when picking the best edition of a book).
    pub fn kindle_format_score(&self) -> u32 {
        match self.extension.trim().to_ascii_lowercase().as_str() {
            "epub" => 100,
            "azw3" => 90,
            "mobi" => 80,
            "fb2" => 75,
            "cbz" | "cbr" => 70,
            "pdf" => 55,
            "docx" | "odt" => 45,
            "rtf" | "txt" => 35,
            _ => 15,
        }
    }

    pub fn display_extension(&self) -> String {
        let ext = self.extension.trim();
        if ext.is_empty() {
            "BOOK".to_owned()
        } else {
            ext.to_ascii_uppercase()
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ZlibSearchResult {
    pub books: Vec<ZlibBook>,
    pub page: u32,
    pub total_pages: u32,
    pub domain_used: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ZlibDomainProbe {
    pub domain: String,
    pub healthy: bool,
    pub detail: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BookSeriesGroup {
    pub series_name: String,
    pub author: String,
    pub cover_url: Option<String>,
    pub language: String,
    pub sample_count: usize,
    pub books: Vec<ZlibBook>,
}

/// Normalize a user-supplied Z-Library domain into a bare origin (`https://host`), rejecting
/// invalid schemes, paths, or credentials.
pub fn normalize_domain(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&candidate).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?.trim().to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let port_part = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
    Some(format!("{}://{host}{port_part}", parsed.scheme()))
}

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

async fn read_response_bytes_capped(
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
fn verify_content_range(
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

/// Shared pooled HTTP client for file downloads with manual redirect handling so sensitive
/// Z-Library session cookies stay strictly scoped to the configured origin while preserving DNS,
/// TLS session tickets, and HTTP/2 connection pools across consecutive book downloads.
fn shared_download_client() -> &'static Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(300))
            .connect_timeout(Duration::from_secs(10))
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

fn write_all_at_offset(file: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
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

fn urls_same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str()
            .zip(b.host_str())
            .is_some_and(|(ah, bh)| ah.eq_ignore_ascii_case(bh))
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Probe a single Z-Library domain's unauthenticated `/eapi/info/domains` endpoint.
pub async fn probe_domain(client: &Client, domain: &str) -> ZlibDomainProbe {
    let Some(norm) = normalize_domain(domain) else {
        return ZlibDomainProbe {
            domain: domain.to_owned(),
            healthy: false,
            detail: "Invalid domain URL".to_owned(),
        };
    };
    let url = format!("{norm}/eapi/info/domains");
    let resp = client
        .get(&url)
        .header(ACCEPT, "application/json")
        .header("source", EAPI_SOURCE_HEADER)
        .timeout(Duration::from_secs(6))
        .send()
        .await;
    match resp {
        Ok(r) => {
            let status = r.status();
            let ctype = r
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let body = r.bytes().await.unwrap_or_default();
            if is_bot_protection(status, &ctype, &body) {
                return ZlibDomainProbe {
                    domain: norm,
                    healthy: false,
                    detail: format!("Browser verification required (HTTP {})", status.as_u16()),
                };
            }
            if !status.is_success() {
                return ZlibDomainProbe {
                    domain: norm,
                    healthy: false,
                    detail: format!("HTTP {}", status.as_u16()),
                };
            }
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body)
                && v.get("success").and_then(serde_json::Value::as_i64) == Some(1)
            {
                return ZlibDomainProbe {
                    domain: norm,
                    healthy: true,
                    detail: "EAPI reachable".to_owned(),
                };
            }
            ZlibDomainProbe {
                domain: norm,
                healthy: false,
                detail: "Unexpected non-EAPI response".to_owned(),
            }
        }
        Err(err) => ZlibDomainProbe {
            domain: norm,
            healthy: false,
            detail: if err.is_timeout() {
                "Timed out".to_owned()
            } else {
                "Unreachable".to_owned()
            },
        },
    }
}

/// Probe candidate Z-Library domains concurrently and return the first healthy EAPI domain.
pub async fn find_healthy_domain(
    client: &Client,
    preferred: Option<&str>,
    personal_domains: &[String],
) -> std::result::Result<String, ZlibError> {
    let mut candidates: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push_candidate = |raw: &str| {
        if let Some(norm) = normalize_domain(raw)
            && seen.insert(norm.clone())
        {
            candidates.push(norm);
        }
    };

    if let Some(pref) = preferred {
        push_candidate(pref);
    }
    for d in personal_domains {
        push_candidate(d);
    }
    for &d in KNOWN_ZLIB_DOMAINS {
        push_candidate(d);
    }

    // Try the user's preferred domain first if explicitly supplied.
    if let Some(pref) = preferred.and_then(normalize_domain) {
        let check = probe_domain(client, &pref).await;
        if check.healthy {
            return Ok(check.domain);
        }
    }

    // Race top official EAPI candidates concurrently and return immediately on the FIRST healthy
    // mirror instead of waiting for slow/unreachable mirrors to time out.
    let probe_list: Vec<String> = candidates.into_iter().take(10).collect();
    let mut set = tokio::task::JoinSet::new();
    for domain in probe_list {
        let client_clone = client.clone();
        set.spawn(async move { probe_domain(&client_clone, &domain).await });
    }
    while let Some(joined) = set.join_next().await {
        if let Ok(probe) = joined
            && probe.healthy
        {
            set.abort_all();
            return Ok(probe.domain);
        }
    }

    Err(ZlibError::NoWorkingDomain {
        message: "Couldn't reach any Z-Library EAPI domain right now. Check your network or set a custom personal domain in Settings → Z-Library.".to_owned(),
    })
}

fn is_bot_protection(status: StatusCode, content_type: &str, body: &[u8]) -> bool {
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

fn classify_eapi_error(error_text: &str, authenticated: bool) -> ZlibError {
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

async fn eapi_request(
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
        // NEVER send `remix-userid` / `remix-userkey` / session cookies to off-origin hosts!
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

/// Sign in to Z-Library using email + password. Tries `/eapi/user/login` first and falls back to
/// `sertraline/zlibrary`'s `/rpc.php` endpoint if `/eapi/user/login` rejects the account with
/// upstream's separate login control ("Authorization failed").
pub async fn login_with_password(
    client: &Client,
    domain: &str,
    email: &str,
    password: &str,
) -> std::result::Result<ZlibSession, ZlibError> {
    let email = email.trim();
    if email.is_empty() || password.is_empty() {
        return Err(ZlibError::LoginFailed {
            message: "Enter both your Z-Library email and password.".to_owned(),
        });
    }

    let params = vec![
        ("email".to_owned(), email.to_owned()),
        ("password".to_owned(), password.to_owned()),
    ];
    let eapi_res = eapi_request(
        client,
        domain,
        reqwest::Method::POST,
        "/eapi/user/login",
        Some(&params),
        None,
    )
    .await;

    let mut session_opt: Option<ZlibSession> = None;
    let mut eapi_err_msg: Option<String> = None;

    match eapi_res {
        Ok(json) => {
            if json.get("success").and_then(serde_json::Value::as_i64) == Some(1) {
                let user = json.get("user").unwrap_or(&serde_json::Value::Null);
                let uid = json_scalar_string(user.get("id"));
                let ukey = json_scalar_string(user.get("remix_userkey"))
                    .or_else(|| json_scalar_string(user.get("remix_user_key")));
                if let (Some(user_id), Some(user_key)) = (uid, ukey)
                    && !user_id.is_empty()
                    && !user_key.is_empty()
                {
                    session_opt = Some(ZlibSession {
                        domain: domain.to_owned(),
                        email: json_scalar_string(user.get("email"))
                            .unwrap_or_else(|| email.to_owned()),
                        name: json_scalar_string(user.get("name")).unwrap_or_default(),
                        user_id,
                        user_key,
                        ..Default::default()
                    });
                }
            } else {
                eapi_err_msg = json
                    .get("error")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
            }
        }
        Err(err) => {
            eapi_err_msg = Some(err.to_string());
        }
    }

    // Fallback to sertraline/zlibrary's `/rpc.php` login when EAPI password login is gated
    // (don't fall back on explicit wrong credentials).
    let wrong_creds = eapi_err_msg.as_deref().is_some_and(|m| {
        let l = m.to_ascii_lowercase();
        l.contains("incorrect email") || l.contains("wrong password")
    });
    if session_opt.is_none()
        && !wrong_creds
        && let Ok(rpc_sess) = login_via_rpc(client, domain, email, password).await
    {
        session_opt = Some(rpc_sess);
    }

    let Some(mut session) = session_opt else {
        let base_msg = eapi_err_msg.unwrap_or_else(|| "Login was rejected.".to_owned());
        let hint = if base_msg
            .to_ascii_lowercase()
            .contains("authorization failed")
        {
            " (Z-Library sometimes restricts mobile password login on certain accounts — you can sign in using your browser's remix_userid & remix_userkey cookies right below.)"
        } else {
            ""
        };
        return Err(ZlibError::LoginFailed {
            message: format!("Z-Library login failed: {base_msg}{hint}"),
        });
    };

    // Enrich with live profile & daily download quota.
    if let Ok(profile) = fetch_profile(client, domain, &session).await {
        session = profile;
    }
    Ok(session)
}

/// Fallback login via `POST /rpc.php` (matching `sertraline/zlibrary`).
async fn login_via_rpc(
    client: &Client,
    domain: &str,
    email: &str,
    password: &str,
) -> std::result::Result<ZlibSession, ZlibError> {
    let url = format!("{}/rpc.php", domain.trim_end_matches('/'));
    let params = [
        ("isModal", "true"),
        ("email", email),
        ("password", password),
        ("site_mode", "books"),
        ("action", "login"),
        ("isSingleLogin", "1"),
        ("redirectUrl", ""),
        ("gg_json_mode", "1"),
    ];
    let resp = client
        .post(&url)
        .form(&params)
        .send()
        .await
        .map_err(|e| ZlibError::Network(e.to_string()))?;

    let mut user_id = String::new();
    let mut user_key = String::new();
    for val in resp.headers().get_all(reqwest::header::SET_COOKIE) {
        if let Ok(raw) = val.to_str()
            && let Some((name, rest)) = raw.split_once('=')
        {
            let value = rest.split(';').next().unwrap_or("").trim();
            match name.trim() {
                "remix_userid" if !value.is_empty() => user_id = value.to_owned(),
                "remix_userkey" if !value.is_empty() => user_key = value.to_owned(),
                _ => {}
            }
        }
    }

    let body = resp
        .bytes()
        .await
        .map_err(|e| ZlibError::Network(e.to_string()))?;
    if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&body) {
        let inner = json.get("response").unwrap_or(&json);
        if inner
            .get("validationError")
            .is_some_and(|v| !v.is_null() && v.as_bool() != Some(false))
        {
            return Err(ZlibError::LoginFailed {
                message: "Incorrect email or password.".to_owned(),
            });
        }
        if user_id.is_empty()
            && let Some(uid) = json_scalar_string(inner.get("user_id"))
        {
            user_id = uid;
        }
        if user_key.is_empty()
            && let Some(ukey) = json_scalar_string(inner.get("user_key"))
        {
            user_key = ukey;
        }
    }

    if user_id.is_empty() || user_key.is_empty() {
        return Err(ZlibError::LoginFailed {
            message: "RPC login did not return remix_userid / remix_userkey.".to_owned(),
        });
    }

    Ok(ZlibSession {
        domain: domain.to_owned(),
        email: email.to_owned(),
        user_id,
        user_key,
        ..Default::default()
    })
}

/// Validate manually supplied `remix_userid` and `remix_userkey` cookies against `/eapi/user/profile`.
pub async fn login_with_session_keys(
    client: &Client,
    domain: &str,
    user_id: &str,
    user_key: &str,
) -> std::result::Result<ZlibSession, ZlibError> {
    let uid = user_id.trim();
    let ukey = user_key.trim();
    if uid.is_empty() || ukey.is_empty() {
        return Err(ZlibError::LoginFailed {
            message: "Enter both remix_userid and remix_userkey.".to_owned(),
        });
    }
    let seed = ZlibSession {
        domain: domain.to_owned(),
        user_id: uid.to_owned(),
        user_key: ukey.to_owned(),
        ..Default::default()
    };
    fetch_profile(client, domain, &seed).await
}

/// Fetch the authenticated user's profile and current daily download limits.
pub async fn fetch_profile(
    client: &Client,
    domain: &str,
    session: &ZlibSession,
) -> std::result::Result<ZlibSession, ZlibError> {
    if !session.is_authenticated() {
        return Err(ZlibError::AuthRequired {
            message: "Not signed in to Z-Library.".to_owned(),
        });
    }
    let json = eapi_request(
        client,
        domain,
        reqwest::Method::GET,
        "/eapi/user/profile",
        None,
        Some(session),
    )
    .await?;

    let user = json.get("user").ok_or_else(|| ZlibError::SessionExpired {
        message: "Z-Library profile response did not contain user data.".to_owned(),
    })?;

    let daily_used =
        json_u32(user.get("downloads_today")).or_else(|| json_u32(user.get("dailyDownloadsCount")));
    let daily_limit =
        json_u32(user.get("downloads_limit")).or_else(|| json_u32(user.get("dailyDownloadLimit")));
    let personal_domains = user
        .get("personalDomains")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .filter_map(normalize_domain)
                .collect()
        })
        .unwrap_or_default();

    Ok(ZlibSession {
        domain: domain.to_owned(),
        email: json_scalar_string(user.get("email")).unwrap_or_else(|| session.email.clone()),
        name: json_scalar_string(user.get("name")).unwrap_or_else(|| session.name.clone()),
        user_id: json_scalar_string(user.get("id")).unwrap_or_else(|| session.user_id.clone()),
        user_key: session.user_key.clone(),
        daily_used,
        daily_limit,
        personal_domains,
    })
}

/// Search Z-Library books via `POST /eapi/book/search`. Works both authenticated AND unauthenticated!
#[allow(clippy::too_many_arguments)]
pub async fn search_books(
    client: &Client,
    domain: &str,
    session: Option<&ZlibSession>,
    query: &str,
    page: u32,
    limit: u32,
    extensions: &[&str],
    languages: &[&str],
) -> std::result::Result<ZlibSearchResult, ZlibError> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(ZlibSearchResult {
            domain_used: domain.to_owned(),
            ..Default::default()
        });
    }

    let mut params = vec![
        ("message".to_owned(), q.to_owned()),
        ("page".to_owned(), page.max(1).to_string()),
        ("limit".to_owned(), limit.clamp(1, 50).to_string()),
    ];
    for ext in extensions {
        let e = ext.trim().to_ascii_lowercase();
        if !e.is_empty() {
            params.push(("extensions[]".to_owned(), e));
        }
    }
    for lang in languages {
        let l = lang.trim().to_ascii_lowercase();
        if !l.is_empty() {
            params.push(("languages[]".to_owned(), l));
        }
    }

    let json = eapi_request(
        client,
        domain,
        reqwest::Method::POST,
        "/eapi/book/search",
        Some(&params),
        session,
    )
    .await?;

    let books = json
        .get("books")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| parse_eapi_book(domain, v))
                .collect()
        })
        .unwrap_or_default();

    let pagination = json.get("pagination");
    let current_page = pagination
        .and_then(|p| json_u32(p.get("current")))
        .unwrap_or(page.max(1));
    let total_pages = pagination
        .and_then(|p| json_u32(p.get("total_pages")))
        .unwrap_or(1);

    Ok(ZlibSearchResult {
        books,
        page: current_page,
        total_pages,
        domain_used: domain.to_owned(),
    })
}

/// Fetch full single-book details from `GET /eapi/book/{id}/{hash}`.
#[allow(dead_code)]
pub async fn fetch_book_details(
    client: &Client,
    domain: &str,
    session: Option<&ZlibSession>,
    id: &str,
    hash: &str,
) -> std::result::Result<ZlibBook, ZlibError> {
    let path = format!(
        "/eapi/book/{}/{}",
        url_path_segment(id),
        url_path_segment(hash)
    );
    let json = eapi_request(client, domain, reqwest::Method::GET, &path, None, session).await?;
    let book_val = json.get("book").ok_or_else(|| ZlibError::Unavailable {
        message: "Book details were missing from Z-Library response.".to_owned(),
    })?;
    parse_eapi_book(domain, book_val).ok_or_else(|| ZlibError::Unavailable {
        message: "Couldn't parse book details from Z-Library.".to_owned(),
    })
}

/// Group search results into detected book series so users can spot and one-click download
/// an entire book series directly from search results.
pub fn extract_book_series_groups(books: &[ZlibBook]) -> Vec<BookSeriesGroup> {
    let mut groups: HashMap<String, BookSeriesGroup> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    for book in books {
        let series_clean = normalize_series_name(&book.series);
        if series_clean.is_empty() {
            continue;
        }
        let key = series_clean.to_ascii_lowercase();
        let entry = groups.entry(key.clone()).or_insert_with(|| {
            order.push(key);
            BookSeriesGroup {
                series_name: series_clean.clone(),
                author: book.author.clone(),
                cover_url: book.cover_url.clone(),
                language: book.language.clone(),
                sample_count: 0,
                books: Vec::new(),
            }
        });
        entry.sample_count += 1;
        if entry.author.is_empty() && !book.author.is_empty() {
            entry.author = book.author.clone();
        }
        if entry.cover_url.is_none() && book.cover_url.is_some() {
            entry.cover_url = book.cover_url.clone();
        }
        if entry.language.is_empty() && !book.language.is_empty() {
            entry.language = book.language.clone();
        }
        entry.books.push(book.clone());
    }

    let mut out: Vec<BookSeriesGroup> = order
        .into_iter()
        .filter_map(|k| groups.remove(&k))
        .map(|mut g| {
            g.books = select_best_series_editions(&g.series_name, &g.author, &g.language, g.books);
            g
        })
        .collect();
    out.sort_by(|a, b| {
        b.books
            .len()
            .cmp(&a.books.len())
            .then_with(|| b.sample_count.cmp(&a.sample_count))
    });
    out
}

/// Resolve all volumes of a book series on Z-Library, deduplicating editions and picking the
/// highest-quality Kindle-friendly format (`EPUB > AZW3 > MOBI > FB2 > PDF`) for each volume.
pub async fn resolve_book_series(
    client: &Client,
    domain: &str,
    session: Option<&ZlibSession>,
    series_name: &str,
    author: &str,
    preferred_language: &str,
    seed_books: &[ZlibBook],
) -> std::result::Result<Vec<ZlibBook>, ZlibError> {
    let clean_series = normalize_series_name(series_name);
    if clean_series.is_empty() {
        return Ok(seed_books.to_vec());
    }
    let primary_author = author.split([';', ',']).next().unwrap_or("").trim();
    let query = if primary_author.is_empty() {
        clean_series.clone()
    } else {
        format!("{clean_series} {primary_author}")
    };

    let lang_filter: Vec<&str> = if preferred_language.trim().is_empty() {
        Vec::new()
    } else {
        vec![preferred_language.trim()]
    };

    let page1 = search_books(client, domain, session, &query, 1, 50, &[], &lang_filter).await?;
    let mut pool = Vec::with_capacity(seed_books.len() + page1.books.len() + 50);
    pool.extend_from_slice(seed_books);
    pool.extend(page1.books);

    // If the series has more results, pull page 2 too so long series (10–20 books) are complete.
    if page1.total_pages > 1
        && let Ok(page2) =
            search_books(client, domain, session, &query, 2, 50, &[], &lang_filter).await
    {
        pool.extend(page2.books);
    }

    Ok(select_best_series_editions(
        &clean_series,
        author,
        preferred_language,
        pool,
    ))
}

/// Deduplicate raw Z-Library candidates belonging to a book series into an ordered volume list,
/// picking the best format & quality edition for each distinct volume/title.
pub fn select_best_series_editions(
    series_name: &str,
    author: &str,
    preferred_language: &str,
    candidates: Vec<ZlibBook>,
) -> Vec<ZlibBook> {
    let target_series_norm = canonical_alpha_key(series_name);
    let target_author_tokens: Vec<String> = author
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|t| t.len() >= 3)
        .collect();
    let pref_lang = preferred_language.trim().to_ascii_lowercase();

    // Filter to candidates that plausibly belong to this series.
    let mut filtered: Vec<ZlibBook> = candidates
        .into_iter()
        .filter(|book| {
            let book_series_norm = canonical_alpha_key(&book.series);
            let title_norm = canonical_alpha_key(&book.title);
            let series_match = !book_series_norm.is_empty()
                && (book_series_norm == target_series_norm
                    || book_series_norm.contains(&target_series_norm)
                    || target_series_norm.contains(&book_series_norm));
            let title_match =
                !target_series_norm.is_empty() && title_norm.contains(&target_series_norm);
            if !series_match && !title_match {
                return false;
            }
            if !target_author_tokens.is_empty() && !book.author.is_empty() {
                let author_l = book.author.to_ascii_lowercase();
                if !target_author_tokens
                    .iter()
                    .any(|tok| author_l.contains(tok))
                {
                    return false;
                }
            }
            // Skip box-sets / omnibus bundles if title explicitly declares a multi-book collection.
            let title_l = book.title.to_ascii_lowercase();
            let is_bundle = title_l.contains("box set")
                || title_l.contains("boxed set")
                || title_l.contains("complete series")
                || title_l.contains("complete collection")
                || title_l.contains("trilogy") && book.volume.trim().is_empty()
                || title_l.contains("books 1-")
                || title_l.contains("volumes 1-");
            !is_bundle
        })
        .collect();

    if filtered.is_empty() {
        return Vec::new();
    }

    // Group by volume slot (volume number if present, else canonical title).
    let mut by_slot: HashMap<String, Vec<ZlibBook>> = HashMap::new();
    for book in filtered.drain(..) {
        let vol = normalize_book_volume(&book.volume).or_else(|| {
            let parsed = parse_filename_metadata(&book.title);
            normalize_book_volume(&parsed.series_index)
        });
        let slot_key = match vol {
            Some(ref v) => format!("vol:{v}"),
            None => format!("title:{}", canonical_alpha_key(&book.title)),
        };
        by_slot.entry(slot_key).or_default().push(book);
    }

    let mut chosen: Vec<(Option<f64>, String, ZlibBook)> = Vec::new();
    for (slot_key, mut editions) in by_slot {
        editions.sort_by(|a, b| {
            edition_rank(b, &pref_lang)
                .cmp(&edition_rank(a, &pref_lang))
                .then_with(|| b.filesize_bytes.cmp(&a.filesize_bytes))
        });
        if let Some(mut best) = editions.into_iter().next() {
            if best.series.trim().is_empty() {
                best.series = series_name.to_owned();
            }
            let vol_num = slot_key
                .strip_prefix("vol:")
                .and_then(|v| v.parse::<f64>().ok());
            if best.volume.trim().is_empty()
                && let Some(v) = slot_key.strip_prefix("vol:")
            {
                best.volume = v.to_owned();
            }
            chosen.push((vol_num, best.title.to_ascii_lowercase(), best));
        }
    }

    chosen.sort_by(|a, b| match (a.0, b.0) {
        (Some(va), Some(vb)) => va.total_cmp(&vb).then_with(|| a.1.cmp(&b.1)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.1.cmp(&b.1),
    });

    chosen.into_iter().map(|(_, _, b)| b).collect()
}

fn edition_rank(book: &ZlibBook, pref_lang: &str) -> (u32, u32, u32, u32) {
    let lang_match = if pref_lang.is_empty() {
        1
    } else if book
        .language
        .trim()
        .to_ascii_lowercase()
        .starts_with(pref_lang)
        || pref_lang.starts_with(&book.language.trim().to_ascii_lowercase())
    {
        2
    } else {
        0
    };
    let fmt_score = book.kindle_format_score();
    let quality = (book.quality.parse::<f32>().unwrap_or(0.0) * 10.0).round() as u32;
    let has_cover = u32::from(book.cover_url.is_some());
    (lang_match, fmt_score, quality, has_cover)
}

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

async fn try_direct_download<F>(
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

        // Follow up to 10 redirects manually so session cookies are NEVER sent to off-origin CDN hosts.
        let mut current_url = match Url::parse(download_url) {
            Ok(u) => u,
            Err(err) => {
                return Err(ZlibError::Unavailable {
                    message: format!("Invalid download URL: {err}"),
                });
            }
        };
        let mut resp_opt: Option<reqwest::Response> = None;
        let mut hop_err: Option<ZlibError> = None;
        for hop in 0..=10 {
            if cancel.load(Ordering::Relaxed) {
                return Err(ZlibError::Cancelled);
            }
            let same_origin = base_parsed
                .as_ref()
                .is_some_and(|b| urls_same_origin(b, &current_url));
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
            let r = match req.send().await {
                Ok(r) => r,
                Err(err) => {
                    hop_err = Some(ZlibError::Network(format!(
                        "Download request failed: {err}"
                    )));
                    break;
                }
            };
            if r.status().is_redirection() {
                if hop >= 10 {
                    return Err(ZlibError::Unavailable {
                        message: "Too many redirects while downloading book.".to_owned(),
                    });
                }
                let Some(loc) = r
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                else {
                    resp_opt = Some(r);
                    break;
                };
                match current_url.join(loc.trim()) {
                    Ok(next) if matches!(next.scheme(), "http" | "https") => {
                        current_url = next;
                        continue;
                    }
                    _ => {
                        return Err(ZlibError::Unavailable {
                            message: "Z-Library returned an invalid download redirect.".to_owned(),
                        });
                    }
                }
            }
            resp_opt = Some(r);
            break;
        }
        if let Some(err) = hop_err {
            last_err = Some(err);
            continue;
        }
        let Some(resp) = resp_opt else {
            last_err = Some(ZlibError::Network("Empty download response.".to_owned()));
            continue;
        };

        let status = resp.status();
        if matches!(
            status,
            StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT
        ) {
            // Inspect body (capped to 256 KiB) in case it's a browser check instead of a transient gateway blip.
            let ctype = resp
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let peek = read_response_bytes_capped(resp, 256 * 1024)
                .await
                .unwrap_or_default();
            if is_bot_protection(status, &ctype, &peek) {
                return Err(ZlibError::BotProtection {
                    domain: domain.to_owned(),
                    status: status.as_u16(),
                });
            }
            last_err = Some(ZlibError::Network(format!(
                "Z-Library CDN returned HTTP {}",
                status.as_u16()
            )));
            continue;
        }

        let ctype = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();

        if !status.is_success() {
            let body = read_response_bytes_capped(resp, 256 * 1024)
                .await
                .unwrap_or_default();
            if is_bot_protection(status, &ctype, &body) {
                return Err(ZlibError::BotProtection {
                    domain: domain.to_owned(),
                    status: status.as_u16(),
                });
            }
            let text = String::from_utf8_lossy(&body);
            if text.to_ascii_lowercase().contains("daily limit")
                || text.to_ascii_lowercase().contains("download limit")
            {
                return Err(ZlibError::DailyLimitReached {
                    message: "Z-Library daily download limit reached. Try again after the daily reset or sign in for a higher quota.".to_owned(),
                });
            }
            return Err(ZlibError::Unavailable {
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
        let ctype_is_html = ctype.to_ascii_lowercase().contains("text/html")
            || ctype.to_ascii_lowercase().contains("application/xhtml+xml");
        if ctype_is_html && !ext_is_html {
            let body = read_response_bytes_capped(resp, 256 * 1024)
                .await
                .unwrap_or_default();
            if is_bot_protection(status, &ctype, &body) {
                return Err(ZlibError::BotProtection {
                    domain: domain.to_owned(),
                    status: status.as_u16(),
                });
            }
            let lower = String::from_utf8_lossy(&body).to_ascii_lowercase();
            if lower.contains("daily limit")
                || lower.contains("download limit")
                || lower.contains("too many downloads")
            {
                return Err(ZlibError::DailyLimitReached {
                    message: "You've reached your Z-Library daily download limit. Try again tomorrow or sign in for more daily downloads.".to_owned(),
                });
            }
            if lower.contains("sign in")
                || lower.contains("log in")
                || lower.contains("please login")
            {
                return Err(ZlibError::AuthRequired {
                    message: "Z-Library requires signing in to download this file. Sign in under Settings → Z-Library.".to_owned(),
                });
            }
            return Err(ZlibError::Unavailable {
                message: "Z-Library returned a web page instead of the book file.".to_owned(),
            });
        }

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

        // Adaptive 4–6-way parallel byte-range segmented download for large files (>= 2 MB)
        // whenever the CDN advertises `Accept-Ranges: bytes`. Falls back seamlessly to the
        // already-open response stream if the server ignores `Range`!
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
                    let (rm_tmp, rm_final) = (tmp_path.clone(), final_path.clone());
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = fs::remove_file(rm_tmp);
                        let _ = fs::remove_file(rm_final);
                    })
                    .await;
                    return Err(ZlibError::Cancelled);
                }
                ParallelRangeOutcome::Err(err) => {
                    let (rm_tmp, rm_final) = (tmp_path.clone(), final_path.clone());
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = fs::remove_file(rm_tmp);
                        let _ = fs::remove_file(rm_final);
                    })
                    .await;
                    last_err = Some(err);
                    retry_attempt = true;
                }
            }
        }

        if retry_attempt {
            continue;
        }

        if let Some(resp) = resp_for_single {
            let (tx, rx) = async_channel::bounded::<bytes::Bytes>(32);
            let writer_tmp = tmp_path.clone();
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

            while let Some(chunk_res) = stream.next().await {
                if cancel.load(Ordering::Relaxed) {
                    stream_err = Some(ZlibError::Cancelled);
                    break;
                }
                let chunk = match chunk_res {
                    Ok(c) => c,
                    Err(err) => {
                        stream_err =
                            Some(ZlibError::Network(format!("Download interrupted: {err}")));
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
                    Some(tot) if tot > 0 => format!(
                        "{} / {}",
                        crate::model::human_bytes(downloaded),
                        crate::model::human_bytes(tot)
                    ),
                    _ => crate::model::human_bytes(downloaded),
                };
                on_progress(downloaded, total_bytes, &status_msg);
            }
            drop(tx);
            let writer_res = writer_handle.await;

            if let Some(err) = stream_err {
                let (rm_tmp, rm_final) = (tmp_path.clone(), final_path.clone());
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = fs::remove_file(rm_tmp);
                    let _ = fs::remove_file(rm_final);
                })
                .await;
                if matches!(err, ZlibError::Cancelled) {
                    return Err(err);
                }
                last_err = Some(err);
                continue;
            }
            match writer_res {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    let (rm_tmp, rm_final) = (tmp_path.clone(), final_path.clone());
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = fs::remove_file(rm_tmp);
                        let _ = fs::remove_file(rm_final);
                    })
                    .await;
                    return Err(ZlibError::Network(format!(
                        "Failed saving downloaded file: {err}"
                    )));
                }
                Err(err) => {
                    let (rm_tmp, rm_final) = (tmp_path.clone(), final_path.clone());
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = fs::remove_file(rm_tmp);
                        let _ = fs::remove_file(rm_final);
                    })
                    .await;
                    return Err(ZlibError::Network(format!("Download writer failed: {err}")));
                }
            }
        }

        if downloaded == 0 {
            let (rm_tmp, rm_final) = (tmp_path.clone(), final_path.clone());
            let _ = tokio::task::spawn_blocking(move || {
                let _ = fs::remove_file(rm_tmp);
                let _ = fs::remove_file(rm_final);
            })
            .await;
            return Err(ZlibError::Unavailable {
                message: "Downloaded file was empty.".to_owned(),
            });
        }

        let (src_tmp, dst_final) = (tmp_path.clone(), final_path.clone());
        tokio::task::spawn_blocking(move || crate::platform::replace_file(&src_tmp, &dst_final))
            .await
            .map_err(|e| ZlibError::Network(format!("Couldn't finalize download: {e}")))?
            .map_err(|e| ZlibError::Network(format!("Couldn't finalize download: {e}")))?;
        return Ok(final_path);
    }

    Err(last_err.unwrap_or_else(|| ZlibError::Network("Download failed.".to_owned())))
}

enum ParallelRangeOutcome {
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
async fn try_parallel_range_download<F>(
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
    // AND a strictly verified `Content-Range` header before activating segmented mode!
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
    // range-resume via `stream_range_segment` if the initial stream drops early!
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
            let mut offset = 0u64;
            let mut stream = original_resp.bytes_stream();
            while offset < seg0_limit {
                if cancel_shared.load(Ordering::Relaxed) {
                    return Err(ZlibError::Cancelled);
                }
                match stream.next().await {
                    Some(Ok(chunk)) => {
                        let take = ((seg0_limit - offset) as usize).min(chunk.len());
                        if take > 0 {
                            let f = Arc::clone(&file);
                            let slice = chunk.slice(..take);
                            let write_off = offset;
                            tokio::task::spawn_blocking(move || {
                                write_all_at_offset(&f, &slice, write_off)
                            })
                            .await
                            .map_err(|e| {
                                ZlibError::Network(format!("Download write task failed: {e}"))
                            })?
                            .map_err(|e| ZlibError::Network(format!("Failed writing file: {e}")))?;
                            offset += take as u64;
                            bytes_written.fetch_add(take as u64, Ordering::Relaxed);
                        }
                    }
                    Some(Err(_)) | None => break,
                }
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

    // Segment 1: stream from the already-established `206 Partial Content` probe response!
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

    // Segments 2..segments: download remaining byte ranges in parallel!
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

    // Poll progress smoothly every 80ms while all range workers stream concurrently!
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
                let msg = format!(
                    "{} / {}",
                    crate::model::human_bytes(done),
                    crate::model::human_bytes(total_bytes)
                );
                on_progress(done, Some(total_bytes), &msg);
            }
        }
    }

    // Always drain every worker before dropping `file` so handles are closed before cleanup!
    while join_set.join_next().await.is_some() {}

    if let Some(err) = first_err {
        drop(file);
        return ParallelRangeOutcome::Err(err);
    }

    let final_done = bytes_written.load(Ordering::Relaxed);
    let msg = format!(
        "{} / {}",
        crate::model::human_bytes(final_done.min(total_bytes)),
        crate::model::human_bytes(total_bytes)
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

        let mut stream = resp.bytes_stream();
        let mut stream_ok = true;
        while pos < target_end_exclusive {
            if cancel.load(Ordering::Relaxed) {
                return Err(ZlibError::Cancelled);
            }
            match stream.next().await {
                Some(Ok(chunk)) => {
                    let take = ((target_end_exclusive - pos) as usize).min(chunk.len());
                    if take > 0 {
                        let f = Arc::clone(file);
                        let slice = chunk.slice(..take);
                        let write_off = pos;
                        tokio::task::spawn_blocking(move || {
                            write_all_at_offset(&f, &slice, write_off)
                        })
                        .await
                        .map_err(|e| {
                            ZlibError::Network(format!("Download write task failed: {e}"))
                        })?
                        .map_err(|e| ZlibError::Network(format!("Failed writing file: {e}")))?;
                        pos += take as u64;
                        bytes_written.fetch_add(take as u64, Ordering::Relaxed);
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
        if stream_ok && pos >= target_end_exclusive {
            return Ok(());
        }
    }

    Err(ZlibError::Network(
        "Range segment ended incomplete.".to_owned(),
    ))
}

// ============================================================================
// Parsing & Normalization Helpers
// ============================================================================

fn parse_eapi_book(domain: &str, val: &serde_json::Value) -> Option<ZlibBook> {
    let title = json_scalar_string(val.get("title"))?.trim().to_owned();
    if title.is_empty() {
        return None;
    }

    let id = json_scalar_string(val.get("id")).unwrap_or_default();
    let hash = json_scalar_string(val.get("hash")).unwrap_or_default();
    let mut author = json_scalar_string(val.get("author"))
        .unwrap_or_default()
        .trim()
        .to_owned();
    if author.eq_ignore_ascii_case(&title)
        || author.eq_ignore_ascii_case("unknown")
        || author.eq_ignore_ascii_case("unknown author")
    {
        author.clear();
    }
    let mut series = json_scalar_string(val.get("series")).unwrap_or_default();
    let mut volume = json_scalar_string(val.get("volume")).unwrap_or_default();
    if series.is_empty() {
        let parsed = parse_filename_metadata(&title);
        if !parsed.series.is_empty() {
            series = parsed.series;
            if volume.is_empty() {
                volume = parsed.series_index;
            }
        }
    }
    let year = json_scalar_string(val.get("year"))
        .filter(|y| y != "0")
        .unwrap_or_default();
    let edition = json_scalar_string(val.get("edition")).unwrap_or_default();
    let publisher = json_scalar_string(val.get("publisher")).unwrap_or_default();
    let language = json_scalar_string(val.get("language")).unwrap_or_default();
    let pages = json_u32(val.get("pages")).filter(|&p| p > 0);
    let extension = json_scalar_string(val.get("extension"))
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let filesize_bytes = val
        .get("filesize")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        })
        .unwrap_or(0);
    let filesize_label = json_scalar_string(val.get("filesizeString"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if filesize_bytes > 0 {
                crate::model::human_bytes(filesize_bytes)
            } else {
                String::new()
            }
        });

    let cover_url = json_scalar_string(val.get("cover"))
        .map(|u| u.trim().to_owned())
        .filter(|u| {
            let lower = u.to_ascii_lowercase();
            !u.is_empty()
                && !lower.contains("cover-not-exists")
                && !lower.contains("no-cover")
                && !lower.contains("nocover")
        })
        .map(|u| absolutize_url(domain, &u));

    let raw_desc = json_scalar_string(val.get("description")).unwrap_or_default();
    let description = clean_zlib_description(&raw_desc);

    let (isbn, asin) = extract_identifiers(val);
    let categories = extract_categories(val.get("categories").or_else(|| val.get("category")));

    let rating = json_scalar_string(val.get("interestScore"))
        .filter(|s| s != "0" && s != "0.0")
        .unwrap_or_default();
    let quality = json_scalar_string(val.get("qualityScore"))
        .filter(|s| s != "0" && s != "0.0")
        .unwrap_or_default();
    let dl_path = json_scalar_string(val.get("dl")).unwrap_or_default();
    let href = json_scalar_string(val.get("href"))
        .map(|h| absolutize_url(domain, &h))
        .unwrap_or_default();

    Some(ZlibBook {
        id,
        hash,
        title,
        author,
        series,
        volume,
        year,
        edition,
        publisher,
        isbn,
        asin,
        language,
        pages,
        cover_url,
        extension,
        filesize_bytes,
        filesize_label,
        description,
        categories,
        rating,
        quality,
        dl_path,
        href,
    })
}

fn extract_identifiers(val: &serde_json::Value) -> (String, String) {
    let mut isbn13: Option<String> = None;
    let mut isbn10: Option<String> = None;
    let mut asin: Option<String> = None;

    for key in ["isbn13", "isbn10", "identifier", "isbn"] {
        let Some(raw) = json_scalar_string(val.get(key)) else {
            continue;
        };
        for token in raw.split([',', ';', '|', '\n']) {
            let trimmed = token.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(norm) = normalize_isbn(trimmed) {
                if norm.len() == 13 && isbn13.is_none() {
                    isbn13 = Some(norm);
                } else if norm.len() == 10 && isbn10.is_none() {
                    isbn10 = Some(norm);
                }
            } else if asin.is_none()
                && let Some(a) = normalize_asin(trimmed)
            {
                asin = Some(a);
            }
        }
        if isbn13.is_none()
            && isbn10.is_none()
            && let Some(found) = extract_isbn_from_text(&raw)
        {
            if found.len() == 13 {
                isbn13 = Some(found);
            } else {
                isbn10 = Some(found);
            }
        }
    }

    (
        isbn13.or(isbn10).unwrap_or_default(),
        asin.unwrap_or_default(),
    )
}

fn extract_categories(val: Option<&serde_json::Value>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    fn push_cat(s: &str, out: &mut Vec<String>, seen: &mut HashSet<String>) {
        for part in s.split(['-', ',', ';']) {
            let clean = part.trim();
            if clean.len() >= 2
                && clean.len() <= 48
                && !clean.eq_ignore_ascii_case("other")
                && seen.insert(clean.to_ascii_lowercase())
            {
                out.push(clean.to_owned());
            }
        }
    }
    match val {
        Some(serde_json::Value::String(s)) => push_cat(s, &mut out, &mut seen),
        Some(serde_json::Value::Array(arr)) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    push_cat(s, &mut out, &mut seen);
                } else if let Some(obj) = item.as_object() {
                    for k in ["name", "title"] {
                        if let Some(s) = obj.get(k).and_then(serde_json::Value::as_str) {
                            push_cat(s, &mut out, &mut seen);
                        }
                    }
                }
            }
        }
        Some(serde_json::Value::Object(map)) => {
            for v in map.values() {
                if let Some(s) = v.as_str() {
                    push_cat(s, &mut out, &mut seen);
                }
            }
        }
        _ => {}
    }
    out.truncate(6);
    out
}

fn json_scalar_string(val: Option<&serde_json::Value>) -> Option<String> {
    match val? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn json_u32(val: Option<&serde_json::Value>) -> Option<u32> {
    match val? {
        serde_json::Value::Number(n) => n.as_u64().and_then(|v| u32::try_from(v).ok()),
        serde_json::Value::String(s) => s.trim().parse::<u32>().ok(),
        _ => None,
    }
}

fn strip_basic_html(raw: &str) -> String {
    if !raw.contains('<') && !raw.contains('&') {
        return raw.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    let mut tag_buf = String::new();
    for ch in raw.chars() {
        match ch {
            '<' => {
                in_tag = true;
                tag_buf.clear();
            }
            '>' if in_tag => {
                in_tag = false;
                let tag_name = tag_buf
                    .trim_start_matches('/')
                    .split(|c: char| c.is_whitespace() || c == '/')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(
                    tag_name.as_str(),
                    "p" | "br"
                        | "div"
                        | "li"
                        | "tr"
                        | "td"
                        | "th"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                        | "blockquote"
                        | "hr"
                        | "section"
                        | "article"
                        | "ul"
                        | "ol"
                ) && !out.ends_with(' ')
                    && !out.is_empty()
                {
                    out.push(' ');
                }
            }
            _ if in_tag => {
                if tag_buf.len() < 24 {
                    tag_buf.push(ch);
                }
            }
            _ => out.push(ch),
        }
    }
    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&mdash;", "—")
        .replace("&ndash;", "–")
        .replace("&hellip;", "…");
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Clean a Z-Library description: decode HTML, unescape double-escaped JSON/database quotes
/// (`\"`, `\'`, `\n`, `\t`), and strip MARC/WorldCat physical library collation prefixes such as
/// `"195 p. : 19 cm, "` or `"1 v. (unpaged) : 20 cm"`.
fn clean_zlib_description(raw: &str) -> String {
    let stripped = strip_basic_html(raw);
    if stripped.is_empty() {
        return String::new();
    }
    // Unescape double-encoded backslash sequences commonly found in Internet Archive / MARC records.
    let unescaped = unescape_backslash_sequences(&stripped);

    // Strip leading MARC physical description prefixes (e.g. "195 p. : 19 cm, ", "178, [3] p. : 19 cm, ",
    // "1 v. (unpaged) : 20 cm", "xii, 312 pages : chiefly illustrations ; 24 cm.").
    static MARC_PREFIX_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let marc_re = MARC_PREFIX_RE.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)^\s*(?:[ivxlcdm]+,\s*)?(?:\d+(?:\s*,\s*\[\d+\])?|\[\d+\])\s*(?:p\.|pages?|v\.|vol(?:s)?\.|volumes?)(?:\s*\([^)]{0,40}\))?(?:\s*[:;,]\s*(?:[^.;]{0,80}?))?(?:\s*[:;,]\s*)?\d+(?:\.\d+)?\s*(?:cm|mm|in)\.?(?:\s*[,;:.–—-]+\s*|\s*$)"#,
        )
        .expect("valid marc regex")
    });
    let mut cleaned = marc_re.replace(&unescaped, "").trim().to_owned();

    // Strip trailing MARC citation notes like `--P. [4] of cover.` or `--Back cover.`.
    static MARC_SUFFIX_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let suffix_re = MARC_SUFFIX_RE.get_or_init(|| {
        regex::Regex::new(r#"(?i)\s*--+\s*(?:p\.\s*\[?\d+\]?\s*of\s*cover|back\s*cover|page\s*\d+\s*of\s*cover|cover|container|publisher(?:'s)?\s*description)\.?\s*$"#)
            .expect("valid marc suffix regex")
    });
    cleaned = suffix_re.replace(&cleaned, "").trim().to_owned();

    // If the cleaned blurb was wrapped in matching outer quotes (typical of MARC 520 notes), unwrap.
    if cleaned.len() >= 2 && cleaned.starts_with('"') && cleaned.ends_with('"') {
        cleaned = cleaned[1..cleaned.len() - 1].trim().to_owned();
    }
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn unescape_backslash_sequences(s: &str) -> String {
    if !s.contains('\\') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(&next) = chars.peek()
        {
            match next {
                '"' => {
                    chars.next();
                    out.push('"');
                    continue;
                }
                '\'' => {
                    chars.next();
                    out.push('\'');
                    continue;
                }
                'n' | 't' => {
                    chars.next();
                    out.push(' ');
                    continue;
                }
                'r' => {
                    chars.next();
                    continue;
                }
                '\\' => {
                    chars.next();
                    out.push('\\');
                    continue;
                }
                _ => {}
            }
        }
        out.push(ch);
    }
    out
}

fn absolutize_url(domain: &str, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed.to_owned();
    }
    if trimmed.starts_with("//") {
        return format!("https:{trimmed}");
    }
    if trimmed.starts_with('/') {
        format!("{}{trimmed}", domain.trim_end_matches('/'))
    } else {
        format!("{}/{trimmed}", domain.trim_end_matches('/'))
    }
}

fn url_path_segment(raw: &str) -> String {
    url::form_urlencoded::byte_serialize(raw.trim().as_bytes()).collect()
}

fn normalize_series_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // Strip trailing ", Book 1" or "#1" from Z-Library's series string if embedded.
    let mut s = trimmed.to_owned();
    if let Some((head, tail)) = s.rsplit_once('#')
        && tail.trim().chars().all(|c| c.is_ascii_digit() || c == '.')
    {
        s = head.trim().to_owned();
    }
    s.trim_matches(|c: char| matches!(c, ',' | ';' | '-' | '–' | '—') || c.is_whitespace())
        .to_owned()
}

fn normalize_book_volume(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let digits: String = trimmed
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if digits.is_empty() {
        return None;
    }
    let parsed: f64 = digits.parse().ok()?;
    if parsed.fract() == 0.0 {
        Some(format!("{}", parsed as i64))
    } else {
        Some(
            digits
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_owned(),
        )
    }
}

fn canonical_alpha_key(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn derive_download_filename(headers: &HeaderMap, book: &ZlibBook) -> String {
    if let Some(cd) = headers
        .get(CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        && let Some(name) = parse_content_disposition_filename(cd)
    {
        let cleaned = clean_zlib_filename(&name);
        if !cleaned.is_empty() {
            return sanitize_filename(&cleaned);
        }
    }
    let ext = if book.extension.trim().is_empty() {
        "epub"
    } else {
        book.extension.trim()
    };
    let stem = if !book.author.trim().is_empty() {
        format!("{} - {}", book.title.trim(), book.author.trim())
    } else {
        book.title.trim().to_owned()
    };
    sanitize_filename(&format!("{stem}.{ext}"))
}

fn parse_content_disposition_filename(cd: &str) -> Option<String> {
    // Prefer RFC 5987 `filename*=UTF-8''...` if present.
    for part in cd.split(';') {
        let p = part.trim();
        if let Some(rest) = p
            .strip_prefix("filename*=")
            .or_else(|| p.strip_prefix("FILENAME*="))
        {
            let val = rest.trim().trim_matches('"');
            let encoded = val.split_once("''").map(|(_, e)| e).unwrap_or(val);
            let decoded = crate::engine::books::percent_decode(encoded);
            if !decoded.trim().is_empty() {
                return Some(decoded);
            }
        }
    }
    for part in cd.split(';') {
        let p = part.trim();
        if let Some(rest) = p
            .strip_prefix("filename=")
            .or_else(|| p.strip_prefix("FILENAME="))
        {
            let val = rest.trim().trim_matches(['"', '\'']);
            if !val.is_empty() {
                return Some(val.to_owned());
            }
        }
    }
    None
}

fn clean_zlib_filename(name: &str) -> String {
    let p = Path::new(name);
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let mut base = stem.to_owned();
    if let Some(idx) = base.rfind(" (") {
        let tail = &base[idx + 2..];
        if tail.ends_with(')') && (tail.contains("z-lib") || tail.contains("Z-Library")) {
            base.truncate(idx);
        }
    }
    let base = base.trim();
    if base.is_empty() {
        return name.to_owned();
    }
    if ext.is_empty() {
        base.to_owned()
    } else {
        format!("{base}.{ext}")
    }
}

pub fn sanitize_filename(raw: &str) -> String {
    let base = raw
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or("book")
        .to_owned();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "book.epub".to_owned()
    } else {
        trimmed.chars().take(160).collect()
    }
}

/// Atomically reserve a unique filename in `dest_dir` using `OpenOptions::create_new(true)` so
/// two concurrent downloads can never race and overwrite each other's output file.
fn reserve_unique_dest_path(dest_dir: &Path, filename: &str) -> std::io::Result<PathBuf> {
    let try_create = |p: &Path| -> std::io::Result<bool> {
        match fs::OpenOptions::new().write(true).create_new(true).open(p) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(e),
        }
    };

    let candidate = dest_dir.join(filename);
    if try_create(&candidate)? {
        return Ok(candidate);
    }
    let path = Path::new(filename);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("book");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    for n in 2..1000 {
        let name = if ext.is_empty() {
            format!("{stem} ({n})")
        } else {
            format!("{stem} ({n}).{ext}")
        };
        let next = dest_dir.join(name);
        if try_create(&next)? {
            return Ok(next);
        }
    }
    let fallback = dest_dir.join(format!(
        "{}-{filename}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    let _ = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&fallback)?;
    Ok(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_valid_and_rejects_bad_domains() {
        assert_eq!(
            normalize_domain("z-lib.sk/"),
            Some("https://z-lib.sk".to_owned())
        );
        assert_eq!(
            normalize_domain("https://Z-Lib.BY/"),
            Some("https://z-lib.by".to_owned())
        );
        assert_eq!(normalize_domain(""), None);
        assert_eq!(normalize_domain("ftp://z-lib.sk"), None);
        assert_eq!(normalize_domain("https://user:pass@z-lib.sk"), None);
    }

    #[test]
    fn parses_eapi_book_and_identifiers() {
        let sample = serde_json::json!({
            "id": 11735659,
            "hash": "7659fb",
            "title": "Dune",
            "author": "Frank Herbert",
            "series": "Dune Saga",
            "volume": "1",
            "year": 2019,
            "publisher": "Penguin",
            "identifier": "9780593099322,059309932X,B00B7NPRY8",
            "language": "English",
            "pages": 690,
            "cover": "https://covers.example.com/dune.jpg",
            "filesize": 1936779,
            "filesizeString": "1.85 MB",
            "extension": "epub",
            "dl": "/dl/abc123",
            "categories": { "577": "Science Fiction - Space Opera" },
            "description": "<p>Set on <i>Arrakis</i>&mdash;a desert world.</p>"
        });

        let book = parse_eapi_book("https://z-lib.by", &sample).unwrap();
        assert_eq!(book.id, "11735659");
        assert_eq!(book.hash, "7659fb");
        assert_eq!(book.title, "Dune");
        assert_eq!(book.series, "Dune Saga");
        assert_eq!(book.volume, "1");
        assert_eq!(book.isbn, "9780593099322");
        assert_eq!(book.asin, "B00B7NPRY8");
        assert_eq!(book.pages, Some(690));
        assert_eq!(book.description, "Set on Arrakis—a desert world.");
        assert!(book.categories.contains(&"Science Fiction".to_owned()));
    }

    #[test]
    fn classifies_daily_limit_and_auth_errors() {
        assert!(classify_eapi_error("Daily limit reached (5/5)", false).is_daily_limit());
        assert!(classify_eapi_error("Please login", false).is_auth_required());
        assert!(matches!(
            classify_eapi_error("Invalid credentials", true),
            ZlibError::SessionExpired { .. }
        ));
    }

    #[test]
    fn deduplicates_and_orders_book_series_preferring_epub() {
        let mk = |id: &str, title: &str, vol: &str, ext: &str, lang: &str| ZlibBook {
            id: id.into(),
            hash: "abc".into(),
            title: title.into(),
            author: "Frank Herbert".into(),
            series: "Dune Saga".into(),
            volume: vol.into(),
            language: lang.into(),
            extension: ext.into(),
            filesize_bytes: 1_000_000,
            ..Default::default()
        };
        let candidates = vec![
            mk("1", "Dune", "1", "pdf", "English"),
            mk("2", "Dune", "1", "epub", "English"),
            mk("3", "Dune Messiah", "2", "mobi", "English"),
            mk("4", "Dune Messiah", "2", "epub", "English"),
            mk("5", "Children of Dune", "3", "azw3", "English"),
            mk(
                "6",
                "Dune Complete Box Set (Books 1-6)",
                "",
                "epub",
                "English",
            ),
        ];

        let resolved =
            select_best_series_editions("Dune Saga", "Frank Herbert", "English", candidates);
        assert_eq!(resolved.len(), 3);
        assert_eq!(resolved[0].id, "2"); // EPUB beats PDF for Vol 1
        assert_eq!(resolved[1].id, "4"); // EPUB beats MOBI for Vol 2
        assert_eq!(resolved[2].id, "5"); // Vol 3 AZW3 kept, Box Set excluded
    }

    #[test]
    fn cleans_zlib_domain_suffix_from_filenames() {
        assert_eq!(
            clean_zlib_filename("Dune (Frank Herbert) (z-library.sk, 1lib.sk).epub"),
            "Dune (Frank Herbert).epub"
        );
        assert_eq!(
            parse_content_disposition_filename("attachment; filename*=UTF-8''Dune%20Messiah.epub"),
            Some("Dune Messiah.epub".to_owned())
        );
    }

    #[test]
    fn session_round_trip_persistence() {
        let dir = std::env::temp_dir().join(format!("kt-zlib-sess-{}", Uuid::new_v4()));
        let sess = ZlibSession {
            domain: "https://z-lib.by".into(),
            email: "reader@example.com".into(),
            name: "Reader".into(),
            user_id: "12345".into(),
            user_key: "secretkey".into(),
            daily_used: Some(2),
            daily_limit: Some(10),
            personal_domains: vec!["https://personal.z-lib.by".into()],
        };
        sess.save(&dir).unwrap();
        let loaded = ZlibSession::load(&dir);
        assert_eq!(loaded, sess);
        assert_eq!(loaded.daily_remaining(), Some(8));
        assert_eq!(
            loaded.quota_summary().as_deref(),
            Some("8 of 10 downloads remaining today")
        );
        ZlibSession::clear_file(&dir);
        assert!(!ZlibSession::load(&dir).is_authenticated());
        let _ = fs::remove_dir_all(&dir);
    }

    fn spawn_mock_http_server<F>(handler: F) -> String
    where
        F: Fn(&str, &str, &str) -> Vec<u8> + Send + Sync + 'static,
    {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = std::sync::Arc::new(handler);
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let h = std::sync::Arc::clone(&handler);
                std::thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let mut header_end = None;
                    let mut content_len = 0usize;
                    while let Ok(n) = stream.read(&mut tmp) {
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if header_end.is_none()
                            && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            header_end = Some(pos + 4);
                            let head_str = String::from_utf8_lossy(&buf[..pos]);
                            for line in head_str.lines() {
                                if let Some((k, v)) = line.split_once(':')
                                    && k.trim().eq_ignore_ascii_case("content-length")
                                {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                        if let Some(end) = header_end
                            && buf.len() >= end + content_len
                        {
                            break;
                        }
                    }
                    let req_str = String::from_utf8_lossy(&buf);
                    let first_line = req_str.lines().next().unwrap_or("");
                    let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                    let (headers, body) = req_str.split_once("\r\n\r\n").unwrap_or((&req_str, ""));
                    let resp = h(path, headers, body);
                    let _ = stream.write_all(&resp);
                    let _ = stream.flush();
                });
            }
        });
        format!("http://127.0.0.1:{}", addr.port())
    }

    fn http_json(status: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[test]
    fn mock_eapi_search_login_daily_limit_and_off_origin_cdn_download() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool as StdAtomicBool, Ordering as StdOrdering},
        };

        let saw_android_source = Arc::new(StdAtomicBool::new(false));
        let cdn_leaked_cookie = Arc::new(StdAtomicBool::new(false));
        let cdn_leaked_cookie_srv = Arc::clone(&cdn_leaked_cookie);

        // Separate CDN host (different port = different origin) to verify cookie stripping!
        let cdn_base = spawn_mock_http_server(move |_path, headers, _body| {
            let h_lower = headers.to_ascii_lowercase();
            if h_lower.contains("remix_userid") || h_lower.contains("remix_userkey") {
                cdn_leaked_cookie_srv.store(true, StdOrdering::SeqCst);
            }
            let payload = b"PK\x03\x04FAKE-EPUB-BYTES-1234567890";
            let mut resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/epub+zip\r\nContent-Disposition: attachment; filename=\"Dune (z-library.sk).epub\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            )
            .into_bytes();
            resp.extend_from_slice(payload);
            resp
        });

        let saw_android_srv = Arc::clone(&saw_android_source);
        let cdn_for_origin = cdn_base.clone();
        let origin_base = spawn_mock_http_server(move |path, headers, _body| {
            let h_lower = headers.to_ascii_lowercase();
            if path == "/eapi/book/search" {
                if h_lower.contains("source: android") {
                    saw_android_srv.store(true, StdOrdering::SeqCst);
                }
                return http_json(
                    "200 OK",
                    r#"{"success":1,"books":[{"id":42,"hash":"ab12","title":"Dune","author":"Frank Herbert","extension":"epub","filesize":12345,"dl":"/dl/42"}],"pagination":{"current":1,"total_pages":1,"total_items":1}}"#,
                );
            }
            if path == "/eapi/user/login" {
                return http_json("200 OK", r#"{"success":0,"error":"Authorization failed"}"#);
            }
            if path == "/rpc.php" {
                return http_json(
                    "200 OK",
                    r#"{"response":{"user_id":9001,"user_key":"supersecret","email":"reader@example.com","name":"Reader","validationError":false}}"#,
                );
            }
            if path == "/eapi/user/profile" {
                return http_json(
                    "200 OK",
                    r#"{"success":1,"user":{"email":"reader@example.com","name":"Reader","downloads_today":3,"downloads_limit":10}}"#,
                );
            }
            if path == "/eapi/book/42/ab12/file" {
                if !h_lower.contains("remix-userid: 9001") {
                    return http_json("200 OK", r#"{"success":0,"error":"Please login"}"#);
                }
                return http_json(
                    "200 OK",
                    r#"{"success":1,"file":{"downloadLink":"/dl/redirect-42"}}"#,
                );
            }
            if path == "/dl/redirect-42" {
                return format!(
                    "HTTP/1.1 302 Found\r\nLocation: {cdn_for_origin}/files/dune.epub\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .into_bytes();
            }
            if path == "/dl/42" {
                let html = "<html><body>Please sign in to download this book</body></html>";
                return format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
                    html.len()
                )
                .into_bytes();
            }
            if path == "/eapi/book/99/lim9/file" {
                return http_json(
                    "200 OK",
                    r#"{"success":0,"error":"Daily limit reached (10/10)"}"#,
                );
            }
            http_json("404 Not Found", r#"{"success":0,"error":"Not found"}"#)
        });

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let client = build_http_client(10).unwrap();

        rt.block_on(async {
            // 1. Unauthenticated search verifies `source: android` header and result parsing.
            let page = search_books(&client, &origin_base, None, "Dune", 1, 10, &[], &[])
                .await
                .unwrap();
            assert!(saw_android_source.load(StdOrdering::SeqCst));
            assert_eq!(page.books.len(), 1);
            let book = page.books[0].clone();
            assert_eq!(book.title, "Dune");

            // 2. Unauthenticated download returns AuthRequired cleanly.
            let dest = std::env::temp_dir().join(format!("kt-zlib-dl-{}", Uuid::new_v4()));
            let cancel = AtomicBool::new(false);
            let unauth_err = download_book(
                &client,
                &origin_base,
                None,
                &book,
                &dest,
                &cancel,
                |_, _, _| {},
            )
            .await
            .unwrap_err();
            assert!(unauth_err.is_auth_required());

            // 3. Login falls back to /rpc.php when /eapi/user/login fails, then loads profile quota.
            let session = login_with_password(&client, &origin_base, "reader@example.com", "pw123")
                .await
                .unwrap();
            assert_eq!(session.user_id, "9001");
            assert_eq!(session.user_key, "supersecret");
            assert_eq!(session.daily_used, Some(3));
            assert_eq!(session.daily_limit, Some(10));

            // 4. Authenticated download follows redirect to CDN without leaking credentials.
            let downloaded = download_book(
                &client,
                &origin_base,
                Some(&session),
                &book,
                &dest,
                &cancel,
                |_, _, _| {},
            )
            .await
            .unwrap();
            assert!(
                !cdn_leaked_cookie.load(StdOrdering::SeqCst),
                "Z-Library session cookies must NEVER be forwarded to an off-origin CDN!"
            );
            assert_eq!(
                downloaded.file_name().and_then(|n| n.to_str()),
                Some("Dune.epub")
            );
            assert_eq!(
                fs::read(&downloaded).unwrap(),
                b"PK\x03\x04FAKE-EPUB-BYTES-1234567890"
            );

            // 5. Daily limit error returns DailyLimitReached cleanly.
            let limited_book = ZlibBook {
                id: "99".into(),
                hash: "lim9".into(),
                title: "Limit Test".into(),
                extension: "epub".into(),
                ..Default::default()
            };
            let limit_err = download_book(
                &client,
                &origin_base,
                Some(&session),
                &limited_book,
                &dest,
                &cancel,
                |_, _, _| {},
            )
            .await
            .unwrap_err();
            assert!(limit_err.is_daily_limit());

            let _ = fs::remove_dir_all(&dest);
        });
    }

    #[test]
    fn cleans_marc_physical_dimensions_and_escapes_in_zlib_descriptions() {
        assert_eq!(
            clean_zlib_description(
                r#"195 p. : 19 cm, \"Shocked by the death of his foster father and the revelation that his real father is the demon lord.\"--P. [4] of cover."#
            ),
            "Shocked by the death of his foster father and the revelation that his real father is the demon lord."
        );
        assert_eq!(clean_zlib_description("1 v. (unpaged) : 20 cm"), "");
        assert_eq!(
            clean_zlib_description(r#"178, [3] p. : 19 cm, \"A new journey begins.\""#),
            "A new journey begins."
        );
    }

    #[test]
    fn parse_eapi_book_dedupes_title_copied_into_author_and_drops_placeholder_covers() {
        let raw = serde_json::json!({
            "id": 999,
            "hash": "abc123",
            "title": "Blue Exorcist v16 (2016)",
            "author": "Blue Exorcist v16 (2016)",
            "extension": "cbz",
            "cover": "https://z-lib.by/img/cover-not-exists.png",
            "description": r#"195 p. : 19 cm, \"Shocked by the death...\""#
        });
        let book = parse_eapi_book("https://z-lib.by", &raw).expect("valid book");
        assert_eq!(book.title, "Blue Exorcist v16 (2016)");
        assert!(
            book.author.is_empty(),
            "duplicate title-as-author should be cleared"
        );
        assert!(
            book.cover_url.is_none(),
            "placeholder cover should be dropped"
        );
        assert_eq!(book.description, "Shocked by the death...");
    }

    #[test]
    fn parallel_range_download_matches_bytes_and_falls_back_cleanly() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        // Build a deterministic 3 MiB pseudo-EPUB payload so parallel byte-range kicks in (>= 2 MiB).
        let payload: Arc<Vec<u8>> = Arc::new({
            let mut v = Vec::with_capacity(3 * 1024 * 1024 + 137);
            v.extend_from_slice(b"PK\x03\x04");
            for i in 4usize..(3 * 1024 * 1024 + 137) {
                v.push(((i.wrapping_mul(31) ^ (i >> 7)) & 0xFF) as u8);
            }
            v
        });

        rt.block_on(async {
            for support_ranges in [true, false] {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap();
                let range_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let payload_srv = Arc::clone(&payload);
                let hits_srv = Arc::clone(&range_hits);

                let server = tokio::spawn(async move {
                    loop {
                        let Ok((mut sock, _)) = listener.accept().await else {
                            break;
                        };
                        let data = Arc::clone(&payload_srv);
                        let hits = Arc::clone(&hits_srv);
                        tokio::spawn(async move {
                            let mut buf = vec![0u8; 4096];
                            let Ok(n) = sock.read(&mut buf).await else {
                                return;
                            };
                            let req = String::from_utf8_lossy(&buf[..n]);
                            let range_hdr = req.lines().find_map(|line| {
                                let (k, v) = line.split_once(':')?;
                                k.trim().eq_ignore_ascii_case("range").then(|| v.trim().to_owned())
                            });

                            if let Some(rh) = range_hdr
                                && let Some(spec) = rh.strip_prefix("bytes=")
                                && let Some((s, e)) = spec.split_once('-')
                                && let (Ok(start), Ok(end)) = (s.parse::<usize>(), e.parse::<usize>())
                                && start <= end
                                && end < data.len()
                            {
                                hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                if support_ranges {
                                    let slice = &data[start..=end];
                                    let head = format!(
                                        "HTTP/1.1 206 Partial Content\r\n\
                                         Content-Type: application/epub+zip\r\n\
                                         Accept-Ranges: bytes\r\n\
                                         Content-Range: bytes {start}-{end}/{}\r\n\
                                         Content-Length: {}\r\n\
                                         Connection: close\r\n\r\n",
                                        data.len(),
                                        slice.len()
                                    );
                                    let _ = sock.write_all(head.as_bytes()).await;
                                    let _ = sock.write_all(slice).await;
                                    return;
                                }
                            }

                            let head = format!(
                                "HTTP/1.1 200 OK\r\n\
                                 Content-Type: application/epub+zip\r\n\
                                 Accept-Ranges: bytes\r\n\
                                 Content-Disposition: attachment; filename=\"sample.epub\"\r\n\
                                 Content-Length: {}\r\n\
                                 Connection: close\r\n\r\n",
                                data.len()
                            );
                            let _ = sock.write_all(head.as_bytes()).await;
                            let _ = sock.write_all(&data).await;
                        });
                    }
                });

                let tmp_dir = std::env::temp_dir().join(format!(
                    "kindle-thing-range-test-{}",
                    Uuid::new_v4().simple()
                ));
                let book = ZlibBook {
                    title: "Range Test Book".to_owned(),
                    extension: "epub".to_owned(),
                    ..Default::default()
                };
                let url = format!("http://{addr}/book.epub");
                let domain = format!("http://{addr}");
                let cancel = AtomicBool::new(false);
                let mut progress_calls = 0usize;
                let out_path = try_direct_download(
                    &domain,
                    None,
                    &url,
                    &book,
                    &tmp_dir,
                    &cancel,
                    &mut |_, _, _| {
                        progress_calls += 1;
                    },
                )
                .await
                .expect("download should succeed");

                let got = fs::read(&out_path).unwrap();
                assert_eq!(got.len(), payload.len(), "length mismatch (ranges={support_ranges})");
                assert_eq!(got, *payload, "byte mismatch (ranges={support_ranges})");
                assert!(progress_calls >= 1);
                if support_ranges {
                    assert!(
                        range_hits.load(std::sync::atomic::Ordering::Relaxed) >= 3,
                        "expected multi-segment parallel range requests"
                    );
                } else {
                    assert_eq!(
                        range_hits.load(std::sync::atomic::Ordering::Relaxed),
                        1,
                        "fallback mode should only send 1 probe range request and reuse original 200 stream"
                    );
                }

                server.abort();
                let _ = fs::remove_dir_all(&tmp_dir);
            }
        });
    }

    #[test]
    #[ignore = "live network smoke test against real Z-Library and hidden comic providers"]
    fn live_smoke_zlibrary_and_comics() {
        use std::time::Instant;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let client = build_http_client(20).unwrap();

        rt.block_on(async {
            let t0 = Instant::now();
            let domain = find_healthy_domain(&client, None, &[])
                .await
                .expect("should find a healthy Z-Library EAPI domain");
            let t_domain = t0.elapsed();
            let t1 = Instant::now();
            let page = search_books(&client, &domain, None, "Blue Exorcist", 1, 10, &[], &[])
                .await
                .expect("unauthenticated Z-Library EAPI search should succeed");
            let t_zlib_search = t1.elapsed();
            assert!(!page.books.is_empty(), "Z-Library search returned 0 books");
            for b in &page.books {
                assert!(
                    !b.description.contains("19 cm") && !b.description.contains("\\\""),
                    "description still uncleaned: {:?}",
                    b.description
                );
                assert!(
                    b.author.is_empty() || !b.author.eq_ignore_ascii_case(&b.title),
                    "title duplicated in author: {:?}",
                    b.title
                );
            }
            eprintln!(
                "[LIVE ZLIB] domain={domain} ({t_domain:?}) search={t_zlib_search:?} books={} first={:?}",
                page.books.len(),
                page.books[0].title
            );

            let t_search = Instant::now();
            let mut first_comic_at: Option<Duration> = None;
            let mut batches = 0usize;
            let comics = crate::engine::comics_online::search_comics_progressive(
                &client,
                "Fullmetal Alchemist",
                |done, total, ranked| {
                    batches += 1;
                    if first_comic_at.is_none() && !ranked.is_empty() {
                        first_comic_at = Some(t_search.elapsed());
                    }
                    eprintln!(
                        "[LIVE PROGRESSIVE +{:?}] {done}/{total} -> {} comics",
                        t_search.elapsed(),
                        ranked.len()
                    );
                },
            )
            .await;
            let t_search_total = t_search.elapsed();
            eprintln!(
                "[LIVE COMIC SEARCH] first_results={first_comic_at:?} total={t_search_total:?} batches={batches}"
            );
            assert!(batches >= 3, "expected progressive streaming batches");
            assert!(!comics.is_empty(), "Comic search returned 0 series");
            let fma = comics
                .iter()
                .find(|c| {
                    c.title.eq_ignore_ascii_case("Fullmetal Alchemist")
                        && !c.media_type.eq_ignore_ascii_case("webtoon")
                })
                .unwrap_or(&comics[0]);
            let t_detail = Instant::now();
            let details = crate::engine::comics_online::load_comic_series_details(&client, fma)
                .await
                .expect("should load comic series details and reintegrate chapters into volumes");
            eprintln!(
                "[LIVE FMA DETAIL {:?}] title={:?} chapters={} volumes={} first_vol={:?} estimated={}",
                t_detail.elapsed(),
                details.series.title,
                details.total_chapters,
                details.volumes.len(),
                details.volumes[0].title,
                details.volumes[0].is_estimated
            );
            assert_eq!(
                details.volumes.len(),
                27,
                "Fullmetal Alchemist manga should resolve to exactly 27 official volumes, got {}",
                details.volumes.len()
            );
            assert!(!details.volumes[0].is_estimated, "Vol 1 should be official, not auto-grouped");

            // Verify individual volume covers (MangaDex uploads.mangadex.org) actually fetch valid
            // JPEG bytes through the shared UI thumbnail client (not a 200 text/html page)!
            let thumb_client = crate::engine::downloads::shared_thumb_client();
            for v_idx in 0..3 {
                let vol = &details.volumes[v_idx];
                let bytes = crate::engine::downloads::fetch_remote_thumb_bytes_with_fallbacks(
                    thumb_client,
                    vol.cover_url.as_deref(),
                    details.series.cover_url.as_deref(),
                    None,
                )
                .await
                .unwrap_or_else(|| {
                    panic!(
                        "Volume {} cover should load: {:?}",
                        vol.volume_number, vol.cover_url
                    )
                });
                assert!(
                    bytes.len() > 2000 && image::load_from_memory(&bytes).is_ok(),
                    "Volume {} cover should decode as a real image (got {} bytes from {:?})",
                    vol.volume_number,
                    bytes.len(),
                    vol.cover_url
                );
                eprintln!(
                    "[LIVE FMA VOL {} COVER] {} bytes from {:?}",
                    vol.volume_number,
                    bytes.len(),
                    vol.cover_url
                );
            }

            // End-to-end live download benchmark of Fullmetal Alchemist Vol. 1 via the 32-way
            // pipelined streaming CBZ assembler!
            let dl_tmp = std::env::temp_dir().join(format!(
                "kindle-thing-live-cbz-{}",
                Uuid::new_v4().simple()
            ));
            let cancel = AtomicBool::new(false);
            let mut total_pages_dl = 0usize;
            let t_vol = Instant::now();
            let cbz_path = crate::engine::comics_online::download_comic_volume_to_cbz(
                &client,
                &details.series,
                &details.volumes[0],
                &dl_tmp,
                &cancel,
                |prog| {
                    total_pages_dl = prog.pages_total;
                },
            )
            .await
            .expect("Vol 1 CBZ download should succeed");
            let vol_elapsed = t_vol.elapsed();
            let cbz_bytes = fs::metadata(&cbz_path).unwrap().len();
            let mb_per_s = (cbz_bytes as f64 / (1024.0 * 1024.0)) / vol_elapsed.as_secs_f64();
            eprintln!(
                "[LIVE FMA VOL 1 CBZ] chapters={} pages={total_pages_dl} size={:.2} MB elapsed={vol_elapsed:?} throughput={mb_per_s:.2} MB/s",
                details.volumes[0].chapters.len(),
                cbz_bytes as f64 / (1024.0 * 1024.0),
            );
            let archive = zip::ZipArchive::new(File::open(&cbz_path).unwrap()).unwrap();
            assert!(archive.len() > total_pages_dl, "expected pages + ComicInfo.xml in CBZ");
            let _ = fs::remove_dir_all(&dl_tmp);

            let looked = crate::engine::metadata::lookup_open_library(
                "Fullmetal Alchemist Vol. 1",
                "Hiromu Arakawa",
                "",
                "",
            );
            eprintln!("[LIVE OL FMA V1] {looked:?}");
            assert!(looked.isbn.is_some(), "expected ISBN for Fullmetal Alchemist Vol. 1");
            assert!(looked.asin.is_some(), "expected ASIN for Fullmetal Alchemist Vol. 1");
        });
    }
}
