//! Hidden comic/manga connector dispatchers.

mod dynastyscans;
mod madara;
mod mangadex_catalog;
mod mangadex_chapters;
mod mangakatana;
mod mangapill;
mod tcbscans;
mod webtoons;
mod weebcentral;

pub(super) use mangadex_catalog::{
    fetch_mangadex_volume_covers, fetch_mangadex_volume_map, search_mangadex,
};
pub use tcbscans::warm_tcbscans_cache;
pub(super) use weebcentral::fetch_weebcentral_series_meta;

#[cfg(test)]
pub(super) use madara::parse_madara_chapter_pages_html;
#[cfg(test)]
pub(super) use mangakatana::{parse_mangakatana_chapter_pages_html, parse_mangakatana_search_html};
#[cfg(test)]
pub(super) use webtoons::parse_webtoons_search_html;

use super::types::{ComicChapter, ComicSeriesResult, HiddenComicProvider, HiddenComicSourceRef};
use anyhow::Result;
use reqwest::Client;

pub(super) async fn search_single_provider(
    client: &Client,
    provider: HiddenComicProvider,
    query: &str,
) -> Result<Vec<ComicSeriesResult>> {
    match provider {
        HiddenComicProvider::WeebCentral => weebcentral::search_weebcentral(client, query).await,
        HiddenComicProvider::MangaDex => mangadex_catalog::search_mangadex(client, query).await,
        HiddenComicProvider::MangaPill => mangapill::search_mangapill(client, query).await,
        HiddenComicProvider::MangaKatana => mangakatana::search_mangakatana(client, query).await,
        HiddenComicProvider::TcbScans => tcbscans::search_tcbscans(client, query).await,
        HiddenComicProvider::Webtoons => webtoons::search_webtoons(client, query).await,
        HiddenComicProvider::DynastyScans => dynastyscans::search_dynastyscans(client, query).await,
        HiddenComicProvider::MangaRead => {
            madara::search_madara(
                client,
                HiddenComicProvider::MangaRead,
                "https://www.mangaread.org",
                query,
            )
            .await
        }
        HiddenComicProvider::ManhuaPlus => {
            madara::search_madara(
                client,
                HiddenComicProvider::ManhuaPlus,
                "https://manhuaplus.com",
                query,
            )
            .await
        }
    }
}

pub(super) async fn fetch_chapters_for_source(
    client: &Client,
    src: &HiddenComicSourceRef,
) -> Result<Vec<ComicChapter>> {
    match src.provider {
        HiddenComicProvider::WeebCentral => {
            weebcentral::fetch_weebcentral_chapters(client, &src.series_id).await
        }
        HiddenComicProvider::MangaDex => {
            mangadex_chapters::fetch_mangadex_chapters(client, &src.series_id).await
        }
        HiddenComicProvider::MangaPill => {
            mangapill::fetch_mangapill_chapters(client, &src.series_url).await
        }
        HiddenComicProvider::MangaKatana => {
            mangakatana::fetch_mangakatana_chapters(client, &src.series_url).await
        }
        HiddenComicProvider::TcbScans => {
            tcbscans::fetch_tcbscans_chapters(client, &src.series_url).await
        }
        HiddenComicProvider::Webtoons => {
            webtoons::fetch_webtoons_chapters(client, &src.series_id).await
        }
        HiddenComicProvider::DynastyScans => {
            dynastyscans::fetch_dynastyscans_chapters(client, &src.series_id).await
        }
        HiddenComicProvider::MangaRead => {
            madara::fetch_madara_chapters(
                client,
                HiddenComicProvider::MangaRead,
                "https://www.mangaread.org",
                &src.series_url,
            )
            .await
        }
        HiddenComicProvider::ManhuaPlus => {
            madara::fetch_madara_chapters(
                client,
                HiddenComicProvider::ManhuaPlus,
                "https://manhuaplus.com",
                &src.series_url,
            )
            .await
        }
    }
}

pub(super) async fn fetch_pages_for_provider(
    client: &Client,
    provider: HiddenComicProvider,
    ch_id: &str,
    ch_url: &str,
) -> Result<Vec<String>> {
    match provider {
        HiddenComicProvider::MangaDex => {
            mangadex_chapters::fetch_mangadex_chapter_pages(client, ch_id).await
        }
        HiddenComicProvider::WeebCentral => {
            weebcentral::fetch_weebcentral_chapter_pages(client, ch_id).await
        }
        HiddenComicProvider::MangaPill => {
            mangapill::fetch_mangapill_chapter_pages(client, ch_url).await
        }
        HiddenComicProvider::MangaKatana => {
            mangakatana::fetch_mangakatana_chapter_pages(client, ch_url).await
        }
        HiddenComicProvider::TcbScans => {
            tcbscans::fetch_tcbscans_chapter_pages(client, ch_url).await
        }
        HiddenComicProvider::Webtoons => {
            webtoons::fetch_webtoons_chapter_pages(client, ch_url).await
        }
        HiddenComicProvider::DynastyScans => {
            dynastyscans::fetch_dynastyscans_chapter_pages(client, ch_id).await
        }
        HiddenComicProvider::MangaRead | HiddenComicProvider::ManhuaPlus => {
            madara::fetch_madara_chapter_pages(client, provider, ch_url).await
        }
    }
}
