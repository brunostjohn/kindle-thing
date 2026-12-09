//! Public web article fetching, Readability-style main-content extraction, and XHTML serialization.

mod extract;
mod fetch;
mod serialize;
#[cfg(test)]
mod tests;

pub use extract::extract_web_article_from_html;
pub use fetch::{fetch_web_article_as_book, validate_public_http_url};
