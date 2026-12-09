//! Book and comic inspection, KFX conversion orchestration, cover normalization, and bundle export.

mod comic_info;
mod comic_split;
mod convert;
mod convert_comic;
mod convert_doc;
mod cover;
mod direction;
mod export;
mod inspect;
mod inspect_comic;
mod inspect_epub;
mod inspect_kfx;
mod inspect_mobi;
mod metadata;

#[cfg(test)]
mod tests;

pub use convert::{ConversionResult, ConvertedVolume, convert, convert_cancellable};
pub use cover::apply_custom_cover_bytes;
pub use export::export_book_bundle;
pub use inspect::inspect_source;
pub use kt_core::image_sniff::detect_image_ext;
pub use kt_core::model::{ConvertJob, InspectedSource};
pub use kt_core::text::percent_decode;
pub use kt_core::zip_util::resolve_zip_relative;

use kt_kfx::kfx::CoverData;

pub(super) struct ParsedBookMetadata {
    pub(super) title: String,
    pub(super) author: String,
    pub(super) series: String,
    pub(super) series_index: String,
    pub(super) isbn: String,
    pub(super) asin: String,
    pub(super) description: String,
    pub(super) publisher: String,
    pub(super) pub_date: String,
    pub(super) language: String,
    pub(super) tags: Vec<String>,
    pub(super) sort_title: String,
    pub(super) author_sort: String,
    pub(super) direction: String,
    pub(super) cover: Option<CoverData>,
}
