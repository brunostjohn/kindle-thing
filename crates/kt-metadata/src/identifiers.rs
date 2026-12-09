//! Book identifier (ASIN, ISBN) and search-title normalization re-exports from `kt-core`.

pub use kt_core::ids::{
    amazon_search_url, extract_asin_from_url, extract_isbn_from_text, is_kindle_asin,
    is_valid_isbn10, is_valid_isbn13, normalize_asin, normalize_isbn,
};
pub use kt_core::text::clean_search_title;
