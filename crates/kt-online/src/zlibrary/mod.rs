//! Z-Library EAPI domain probing, authentication, book/series search, and segmented downloads.

mod auth;
mod domains;
mod download;
mod download_range;
mod download_stream;
mod filename;
mod http;
mod parse;
mod search;
#[cfg(test)]
mod tests;
mod types;

pub use auth::{fetch_profile, login_with_password, login_with_session_keys};
pub use domains::{find_healthy_domain, normalize_domain, probe_domain};
pub use download::download_book;
pub use filename::sanitize_filename;
pub use http::build_http_client;
pub use search::{
    extract_book_series_groups, fetch_book_details, resolve_book_series, search_books,
    select_best_series_editions,
};
pub use types::{
    BookSeriesGroup, KNOWN_ZLIB_DOMAINS, ZlibBook, ZlibDomainProbe, ZlibError, ZlibSearchResult,
    ZlibSession,
};
