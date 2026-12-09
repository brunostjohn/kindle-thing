//! Progressive concurrent comic/manga search, cross-source deduplication, and ranking.

use super::{
    dom::canonical_comic_key,
    providers::search_single_provider,
    types::{ALL_HIDDEN_COMIC_PROVIDERS, ComicSeriesResult, HiddenComicProvider},
};
use reqwest::Client;
use std::{collections::HashMap, time::Duration};

/// Search across all hidden comic/manga connectors concurrently, streaming merged & ranked
/// results via `on_progress` as each connector completes so results appear live instead of
/// blocking on the slowest mirror.
pub async fn search_comics_progressive<F>(
    client: &Client,
    query: &str,
    mut on_progress: F,
) -> Vec<ComicSeriesResult>
where
    F: FnMut(usize, usize, Vec<ComicSeriesResult>),
{
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }

    let total = ALL_HIDDEN_COMIC_PROVIDERS.len();
    let mut set = tokio::task::JoinSet::new();
    for provider in ALL_HIDDEN_COMIC_PROVIDERS {
        let client = client.clone();
        let q = q.to_owned();
        set.spawn(async move {
            let res = tokio::time::timeout(
                Duration::from_millis(4500),
                search_single_provider(&client, provider, &q),
            )
            .await;
            match res {
                Ok(Ok(items)) => items,
                _ => Vec::new(),
            }
        });
    }

    let mut raw: Vec<ComicSeriesResult> = Vec::new();
    let mut completed = 0usize;
    let mut latest_ranked: Vec<ComicSeriesResult> = Vec::new();
    let mut grace_deadline: Option<tokio::time::Instant> = None;

    loop {
        let next = if let Some(deadline) = grace_deadline {
            match tokio::time::timeout_at(deadline, set.join_next()).await {
                Ok(item) => item,
                Err(_) => {
                    // Abort remaining slow/stalled mirrors once the majority have already returned.
                    set.abort_all();
                    if completed < total {
                        on_progress(total, total, latest_ranked.clone());
                    }
                    break;
                }
            }
        } else {
            set.join_next().await
        };

        let Some(joined) = next else {
            break;
        };
        completed += 1;
        if let Ok(items) = joined
            && !items.is_empty()
        {
            raw.extend(items);
            latest_ranked = merge_and_rank_comic_results(raw.clone(), q);
        }
        on_progress(completed, total, latest_ranked.clone());

        if grace_deadline.is_none() && completed >= 5 && !latest_ranked.is_empty() {
            grace_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(1200));
        }
    }

    latest_ranked
}

/// Convenience wrapper returning the final merged comic search results after all hidden connectors
/// complete.
pub async fn search_comics(client: &Client, query: &str) -> Vec<ComicSeriesResult> {
    search_comics_progressive(client, query, |_, _, _| {}).await
}

pub(super) fn is_likely_side_work(title: &str, tags: &[String]) -> bool {
    let lower = title.to_ascii_lowercase();
    lower.contains("doujinshi")
        || lower.contains("anthology")
        || lower.contains("fan colored")
        || tags
            .iter()
            .any(|t| t.eq_ignore_ascii_case("doujinshi") || t.eq_ignore_ascii_case("anthology"))
}

fn merge_and_rank_comic_results(
    raw: Vec<ComicSeriesResult>,
    query: &str,
) -> Vec<ComicSeriesResult> {
    let mut merged: Vec<ComicSeriesResult> = Vec::new();
    // Separate vertical-scroll editions from standard Manga/Comic editions so vertical re-cuts
    // never pollute standard volume chapter lists.
    let mut key_to_idx: HashMap<(String, bool), usize> = HashMap::new();

    for item in raw {
        let primary_key = canonical_comic_key(&item.title);
        if primary_key.is_empty() {
            continue;
        }
        let is_webtoon = item.media_type.eq_ignore_ascii_case("webtoon")
            || item
                .sources
                .iter()
                .any(|s| s.provider == HiddenComicProvider::Webtoons);

        let existing_idx = key_to_idx
            .get(&(primary_key.clone(), is_webtoon))
            .copied()
            .or_else(|| {
                item.alt_titles
                    .iter()
                    .map(|a| canonical_comic_key(a))
                    .find_map(|k| key_to_idx.get(&(k, is_webtoon)).copied())
            });

        if let Some(idx) = existing_idx {
            let dst = &mut merged[idx];
            if dst.author.is_empty() && !item.author.is_empty() {
                dst.author = item.author;
            }
            if dst.description.len() < item.description.len() {
                dst.description = item.description;
            }
            if dst.cover_url.is_none() && item.cover_url.is_some() {
                dst.cover_url = item.cover_url;
            }
            if dst.year.is_empty() && !item.year.is_empty() {
                dst.year = item.year;
            }
            if dst.status.is_empty() && !item.status.is_empty() {
                dst.status = item.status;
            }
            if dst.media_type.is_empty() && !item.media_type.is_empty() {
                dst.media_type = item.media_type;
            }
            if dst.tags.len() < item.tags.len() {
                for tag in &item.tags {
                    if !dst.tags.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
                        dst.tags.push(tag.clone());
                    }
                }
            }
            let incoming_better_catalog = item.mangadex_id.is_some()
                && (dst.mangadex_id.is_none()
                    || item.expected_volume_count.unwrap_or(0)
                        > dst.expected_volume_count.unwrap_or(0));
            if incoming_better_catalog && !is_likely_side_work(&item.title, &item.tags) {
                dst.mangadex_id = item.mangadex_id;
            }
            if let Some(ev) = item.expected_volume_count {
                dst.expected_volume_count = Some(dst.expected_volume_count.unwrap_or(0).max(ev));
            }
            for src in item.sources {
                if !dst
                    .sources
                    .iter()
                    .any(|s| s.provider == src.provider && s.series_id == src.series_id)
                {
                    dst.sources.push(src);
                }
            }
            dst.sources.sort_by_key(|s| s.provider.priority());
            for alt in item.alt_titles {
                let ak = canonical_comic_key(&alt);
                if !ak.is_empty() {
                    key_to_idx.entry((ak, is_webtoon)).or_insert(idx);
                }
            }
        } else {
            let idx = merged.len();
            key_to_idx.insert((primary_key, is_webtoon), idx);
            for alt in &item.alt_titles {
                let ak = canonical_comic_key(alt);
                if !ak.is_empty() {
                    key_to_idx.entry((ak, is_webtoon)).or_insert(idx);
                }
            }
            merged.push(item);
        }
    }

    let q_key = canonical_comic_key(query);
    let q_tokens: Vec<&str> = q_key.split_whitespace().collect();

    merged.sort_by(|a, b| {
        let score = |c: &ComicSeriesResult| -> (u32, u32, usize, u32) {
            let title_key = canonical_comic_key(&c.title);
            let exact = u32::from(title_key == q_key);
            let starts = u32::from(title_key.starts_with(&q_key));
            let overlap = q_tokens
                .iter()
                .filter(|&&tok| title_key.contains(tok))
                .count() as u32;
            let side_penalty = u32::from(!is_likely_side_work(&c.title, &c.tags));
            let has_meta = u32::from(!c.description.is_empty())
                + u32::from(!c.author.is_empty())
                + u32::from(c.cover_url.is_some());
            (
                exact * 10 + starts * 5 + overlap + side_penalty * 2,
                c.sources.len() as u32,
                usize::from(c.mangadex_id.is_some()),
                has_meta,
            )
        };
        score(b).cmp(&score(a)).then_with(|| a.title.cmp(&b.title))
    });

    merged.truncate(40);
    merged
}

pub(super) fn pick_best_catalog_match(
    target_title: &str,
    candidates: Vec<ComicSeriesResult>,
) -> Option<ComicSeriesResult> {
    let target_key = canonical_comic_key(target_title);
    let target_wants_side = is_likely_side_work(target_title, &[]);

    let mut matching: Vec<ComicSeriesResult> = candidates
        .into_iter()
        .filter(|m| {
            let exact = canonical_comic_key(&m.title) == target_key
                || m.alt_titles
                    .iter()
                    .any(|a| canonical_comic_key(a) == target_key);
            if !exact {
                return false;
            }
            target_wants_side || !is_likely_side_work(&m.title, &m.tags)
        })
        .collect();

    matching.sort_by(|a, b| {
        let a_vol = a.expected_volume_count.unwrap_or(0);
        let b_vol = b.expected_volume_count.unwrap_or(0);
        let a_exact_main = u8::from(canonical_comic_key(&a.title) == target_key);
        let b_exact_main = u8::from(canonical_comic_key(&b.title) == target_key);
        b_vol
            .cmp(&a_vol)
            .then_with(|| b_exact_main.cmp(&a_exact_main))
    });
    matching.into_iter().next()
}
