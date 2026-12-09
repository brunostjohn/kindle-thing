//! Multi-chapter comic CBZ volume merging and multi-document EPUB 3 anthology merging.

mod comic;
mod comic_pdf;
mod epub;
mod xhtml;

#[cfg(test)]
mod tests;

pub use comic::merge_comic_chapters_to_cbz;
pub use epub::merge_documents_to_epub;
