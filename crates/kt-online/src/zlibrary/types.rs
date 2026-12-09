//! Z-Library error types, session persistence, book/series models, and shared constants.

use anyhow::Result;
use kt_core::fs_util::replace_file;
use serde::{Deserialize, Serialize};
use std::{fmt, fs, io::Write as _, path::Path};
use uuid::Uuid;

pub(super) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
pub(super) const EAPI_SOURCE_HEADER: &str = "android";
const SESSION_FILE_NAME: &str = "zlib_session.json";
pub(super) const MAX_EAPI_BODY_BYTES: usize = 32 * 1024 * 1024;
pub(super) const DEFAULT_DOWNLOAD_RETRIES: usize = 2;
/// Minimum file size to engage parallel byte-range segmented downloads when `Accept-Ranges: bytes`
/// is supported by the CDN.
pub(super) const RANGE_DOWNLOAD_MIN_BYTES: u64 = 2 * 1024 * 1024;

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
            let mut file = fs::File::create(&tmp)?;
            file.write_all(&payload)?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(err.into());
        }
        if let Err(err) = replace_file(&tmp, &path) {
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
