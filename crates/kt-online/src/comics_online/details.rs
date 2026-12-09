//! Concurrent comic series detail loading, metadata enrichment, and volume assembly.

use super::{
    providers::{
        fetch_chapters_for_source, fetch_mangadex_volume_covers, fetch_mangadex_volume_map,
        fetch_weebcentral_series_meta, search_mangadex,
    },
    search::pick_best_catalog_match,
    types::{ComicChapter, ComicSeriesDetails, ComicSeriesResult, HiddenComicProvider},
    volumes::reintegrate_chapters_into_volumes,
};
use anyhow::{Result, bail};
use reqwest::Client;
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

/// Fetch complete series metadata, chapters across hidden connectors (with transparent fallback),
/// official volume mapping + per-volume covers, and reintegrate chapters into clean volumes —
/// running all independent network branches concurrently from T=0 with a fast grace window so
/// lagging backup connectors never stall series loading.
pub async fn load_comic_series_details(
    client: &Client,
    series: &ComicSeriesResult,
) -> Result<ComicSeriesDetails> {
    let mut enriched = series.clone();

    // Branch A (T=0): Enrich metadata from primary HTML series page when metadata is sparse.
    let primary_meta_url = enriched
        .sources
        .iter()
        .find(|s| s.provider == HiddenComicProvider::WeebCentral)
        .filter(|_| {
            enriched.description.is_empty()
                || enriched.author.is_empty()
                || enriched.tags.is_empty()
        })
        .map(|s| s.series_url.clone());
    let primary_meta_fut = async {
        let url = primary_meta_url?;
        tokio::time::timeout(
            Duration::from_secs(4),
            fetch_weebcentral_series_meta(client, &url),
        )
        .await
        .ok()
        .and_then(Result::ok)
    };

    // Branch B (T=0): Resolve official volume boundaries & per-volume covers.
    let existing_catalog_id = enriched.mangadex_id.clone();
    let title_for_catalog = enriched.title.clone();
    let volume_meta_fut = async {
        let mut matched_meta: Option<ComicSeriesResult> = None;
        let catalog_id = if let Some(id) = existing_catalog_id {
            Some(id)
        } else if let Ok(Ok(matches)) = tokio::time::timeout(
            Duration::from_secs(4),
            search_mangadex(client, &title_for_catalog),
        )
        .await
            && let Some(matched) = pick_best_catalog_match(&title_for_catalog, matches)
        {
            let id = matched.mangadex_id.clone();
            matched_meta = Some(matched);
            id
        } else {
            None
        };

        let Some(ref cid) = catalog_id else {
            return (matched_meta, HashMap::new(), HashMap::new());
        };
        let (agg, covs) = tokio::join!(
            tokio::time::timeout(
                Duration::from_secs(6),
                fetch_mangadex_volume_map(client, cid)
            ),
            tokio::time::timeout(
                Duration::from_secs(6),
                fetch_mangadex_volume_covers(client, cid)
            ),
        );
        let vol_map = agg.ok().and_then(Result::ok).unwrap_or_default();
        let cover_map = covs.ok().and_then(Result::ok).unwrap_or_default();
        (matched_meta, vol_map, cover_map)
    };

    // Branch C (T=0): Fetch chapters from all attached hidden connectors concurrently via JoinSet.
    // Wait until the highest-priority attached source finishes (or >= 20 chapters arrive from a
    // fast source) before starting a 2.0s grace timer so sparse stubs never truncate a flagship
    // series while lagging backup mirrors still can't stall loading indefinitely.
    let sources = enriched.sources.clone();
    let top_priority = sources
        .iter()
        .map(|s| s.provider.priority())
        .min()
        .unwrap_or(0);
    let chapters_fut = async {
        let mut set = tokio::task::JoinSet::new();
        for src in sources {
            let client = client.clone();
            let prio = src.provider.priority();
            set.spawn(async move {
                let res = tokio::time::timeout(
                    Duration::from_secs(8),
                    fetch_chapters_for_source(&client, &src),
                )
                .await;
                match res {
                    Ok(Ok(chs)) => (prio, chs),
                    _ => (prio, Vec::new()),
                }
            });
        }

        let mut collected: Vec<ComicChapter> = Vec::new();
        let mut grace_deadline: Option<tokio::time::Instant> = None;
        loop {
            if let Some(deadline) = grace_deadline {
                match tokio::time::timeout_at(deadline, set.join_next()).await {
                    Ok(Some(Ok((_, chs)))) if !chs.is_empty() => collected.extend(chs),
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(_) => {
                        set.abort_all();
                        break;
                    }
                }
            } else {
                match set.join_next().await {
                    Some(Ok((prio, chs))) if !chs.is_empty() => {
                        let substantial = chs.len() >= 20 || prio == top_priority;
                        collected.extend(chs);
                        if substantial {
                            grace_deadline =
                                Some(tokio::time::Instant::now() + Duration::from_millis(2000));
                        }
                    }
                    Some(_) => {}
                    None => break,
                }
            }
        }
        collected
    };

    let (primary_meta_opt, (catalog_matched_opt, mut volume_map, mut volume_covers), all_chapters) =
        tokio::join!(primary_meta_fut, volume_meta_fut, chapters_fut);

    if let Some(meta) = primary_meta_opt {
        if enriched.author.is_empty() && !meta.author.is_empty() {
            enriched.author = meta.author;
        }
        if enriched.description.is_empty() && !meta.description.is_empty() {
            enriched.description = meta.description;
        }
        if enriched.year.is_empty() && !meta.year.is_empty() {
            enriched.year = meta.year;
        }
        if enriched.status.is_empty() && !meta.status.is_empty() {
            enriched.status = meta.status;
        }
        if enriched.media_type.is_empty() && !meta.media_type.is_empty() {
            enriched.media_type = meta.media_type.clone();
            if matches!(
                meta.media_type.to_ascii_lowercase().as_str(),
                "manhwa" | "manhua" | "comic" | "oel" | "webtoon"
            ) {
                enriched.direction = "ltr".to_owned();
            }
        }
        if enriched.tags.is_empty() {
            enriched.tags = meta.tags;
        }
        if enriched.cover_url.is_none() && meta.cover_url.is_some() {
            enriched.cover_url = meta.cover_url;
        }
    }

    if let Some(matched) = catalog_matched_opt {
        enriched.mangadex_id = matched.mangadex_id;
        if enriched.expected_volume_count.is_none() {
            enriched.expected_volume_count = matched.expected_volume_count;
        }
        if enriched.description.is_empty() {
            enriched.description = matched.description;
        }
        if enriched.author.is_empty() {
            enriched.author = matched.author;
        }
        if enriched.cover_url.is_none() {
            enriched.cover_url = matched.cover_url;
        }
        if enriched.tags.is_empty() {
            enriched.tags = matched.tags;
        }
    }

    if all_chapters.is_empty() {
        bail!(
            "Couldn't find downloadable chapters for \"{}\".",
            enriched.title
        );
    }

    // Use the highest official cover volume number as a volume-count hint when aggregates are sparse.
    let max_cover_vol = volume_covers
        .keys()
        .filter_map(|v| v.split('.').next()?.parse::<u32>().ok())
        .max();
    if let Some(mcv) = max_cover_vol
        && mcv >= 2
    {
        enriched.expected_volume_count = Some(enriched.expected_volume_count.unwrap_or(0).max(mcv));
    }

    // Double-check whether a flagship catalog entry with richer volume mappings exists for the title.
    let distinct_mapped_vols: HashSet<&String> = volume_map.values().collect();
    if distinct_mapped_vols.len() < 2
        && all_chapters.len() >= 15
        && let Ok(Ok(matches)) = tokio::time::timeout(
            Duration::from_secs(4),
            search_mangadex(client, &enriched.title),
        )
        .await
        && let Some(better) = pick_best_catalog_match(&enriched.title, matches)
        && let Some(better_id) = better.mangadex_id
        && enriched.mangadex_id.as_deref() != Some(better_id.as_str())
    {
        let (agg, covs) = tokio::join!(
            tokio::time::timeout(
                Duration::from_secs(5),
                fetch_mangadex_volume_map(client, &better_id)
            ),
            tokio::time::timeout(
                Duration::from_secs(5),
                fetch_mangadex_volume_covers(client, &better_id)
            ),
        );
        if let Ok(Ok(new_map)) = agg
            && new_map.len() > volume_map.len()
        {
            volume_map = new_map;
            enriched.mangadex_id = Some(better_id);
            if let Some(ev) = better.expected_volume_count {
                enriched.expected_volume_count =
                    Some(enriched.expected_volume_count.unwrap_or(0).max(ev));
            }
        }
        if let Ok(Ok(new_covs)) = covs
            && new_covs.len() > volume_covers.len()
        {
            volume_covers = new_covs;
            if let Some(mcv) = volume_covers
                .keys()
                .filter_map(|v| v.split('.').next()?.parse::<u32>().ok())
                .max()
                && mcv >= 2
            {
                enriched.expected_volume_count =
                    Some(enriched.expected_volume_count.unwrap_or(0).max(mcv));
            }
        }
    }

    let volumes = reintegrate_chapters_into_volumes(
        &enriched.title,
        enriched.cover_url.as_deref(),
        all_chapters,
        &volume_map,
        &volume_covers,
        enriched.expected_volume_count,
    );
    let total_chapters = volumes.iter().map(|v| v.chapters.len()).sum();

    Ok(ComicSeriesDetails {
        series: enriched,
        volumes,
        total_chapters,
    })
}
