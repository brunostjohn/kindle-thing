//! Calibre library detection, parallel OPF scanning, sidecar lookup, natural sorting, and search.

mod folder;
mod html;
mod library;
mod opf;
mod search;
mod sidecar;
#[cfg(test)]
mod tests;

pub use folder::parse_calibre_book_folder;
pub use library::{
    is_calibre_book_folder, is_calibre_library_root, scan_calibre_library,
    scan_calibre_library_batched,
};
pub use search::{search_calibre_book_indices, search_calibre_books, sort_calibre_books};
pub use sidecar::{find_sibling_calibre_sidecar, find_sibling_stem_opf_sidecar};

use std::path::PathBuf;

pub(super) const MAX_OPF_BYTES: u64 = 4 * 1024 * 1024;
pub(super) const MAX_CALIBRE_BOOKS: usize = 25_000;
pub(super) const MAX_LIBRARY_SCAN_DEPTH: usize = 3;
pub(super) const MAX_ROOT_PROBE_DEPTH: usize = 2;
pub(super) const MAX_ROOT_PROBE_DIRS: usize = 32;
pub(super) const MAX_VISITED_DIRS: usize = 100_000;

pub(super) const COVER_FILENAMES: &[&str] = &["cover.jpg", "cover.jpeg", "cover.png", "cover.webp"];
pub(super) const COVER_IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalibreBookEntry {
    pub book_dir: PathBuf,
    pub primary_file: PathBuf,
    pub primary_format: String,
    pub available_formats: Vec<(String, PathBuf)>,
    pub title: String,
    pub authors: Vec<String>,
    pub series: Option<String>,
    pub series_index: Option<String>,
    pub isbn: Option<String>,
    pub asin: Option<String>,
    pub tags: Vec<String>,
    pub rating: Option<u8>,
    pub publisher: Option<String>,
    pub description: Option<String>,
    pub language: Option<String>,
    pub sort_title: Option<String>,
    pub cover_path: Option<PathBuf>,
}

impl CalibreBookEntry {
    pub fn author_display(&self) -> String {
        self.authors.join("; ")
    }
}
