//! Online comic/manga search, chapter normalization, volume reintegration, and streaming CBZ
//! packaging across hidden backend connectors.

mod cbz;
mod cbz_fetch;
mod cbz_writer;
mod cdn;
mod chapters;
mod details;
mod dom;
mod providers;
mod search;
#[cfg(test)]
mod tests;
mod types;
mod volumes;

pub use cbz::download_comic_volume_to_cbz;
pub use cdn::{
    mangadex_thumb_256_url, referer_for_image_url, sniff_image_ext, user_agent_for_image_url,
};
pub use chapters::parse_chapter_label;
pub use details::load_comic_series_details;
pub use providers::warm_tcbscans_cache;
pub use search::{search_comics, search_comics_progressive};
pub use types::{
    ALL_HIDDEN_COMIC_PROVIDERS, ChapterKey, ComicChapter, ComicSeriesDetails, ComicSeriesResult,
    ComicVolume, ComicVolumeProgress, HiddenComicProvider, HiddenComicSourceRef,
};
pub use volumes::reintegrate_chapters_into_volumes;
