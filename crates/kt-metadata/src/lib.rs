//! Book and comic metadata lookup, filename parsing, series formatting, cover gallery,
//! and sidecar writing for Kindle Thing.

pub mod apple_books;
pub mod asin_verify;
pub mod covers;
pub mod filename_parser;
pub mod goodreads;
pub mod google_books;
pub mod http;
pub mod identifiers;
pub mod manga_providers;
pub mod matching;
pub mod open_library;
pub mod search;
pub mod series;
pub mod sidecar;

#[cfg(test)]
mod tests;

pub const USER_AGENT: &str = concat!(
    "KindleThing/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/brunostjohn/kindle-thing)"
);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LookupResult {
    pub isbn: Option<String>,
    pub asin: Option<String>,
    pub author: Option<String>,
}

pub use asin_verify::{
    AMAZON_COVER_CDN_BASE, AsinCoverStatus, verify_amazon_cover_asin,
    verify_amazon_cover_asin_with_base,
};
pub use covers::{CoverCandidate, download_cover_image, fetch_cover_candidates};
pub use filename_parser::{
    ParsedFilenameMetadata, extract_series_from_text, parse_filename_metadata,
};
pub use goodreads::{GOODREADS_BASE, lookup_goodreads_kindle_asin_with_base};
pub use http::{is_forbidden_ip, is_safe_public_http_url, validate_public_https_url};
pub use identifiers::{
    amazon_search_url, clean_search_title, extract_asin_from_url, extract_isbn_from_text,
    is_kindle_asin, is_valid_isbn10, is_valid_isbn13, normalize_asin, normalize_isbn,
};
pub use matching::{
    normalize_author_for_search, normalize_tokens, normalize_volume_lookup_query,
    text_matches_exact_volume, token_overlap_score,
};
pub use open_library::{
    AsinLookupEndpoints, AsinLookupMatch, lookup_kindle_asin_match_with_base,
    lookup_kindle_asin_match_with_endpoints, lookup_open_library,
};
pub use search::{
    MetadataCandidate, MetadataSearchQuery, MetadataSource, search_metadata_candidates,
};
pub use series::{
    compute_author_sort, compute_sort_title, format_series_badge, format_series_display_index,
    format_series_sort_index, is_default_sort_title, normalize_series_index,
    resolve_series_kfx_metadata,
};
pub use sidecar::{SidecarMetadata, write_metadata_sidecar};
