//! 3-tier comic chapter deduplication and volume reintegration engine.

use super::{
    chapters::parse_volume_sort_key,
    types::{ComicChapter, ComicVolume, DEFAULT_CHAPTERS_PER_VOLUME},
};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Deduplicate raw chapters across hidden connectors and reintegrate them into clean Kindle volumes.
///
/// Handles:
/// - Explicit volume tags & cross-referenced official volume boundaries
/// - Fractional & extra chapters (`125.5`, `125a`/`125b`, `0.5`, omakes) glued into the right volume
/// - Duplicate scanlations across groups & sources (keeping alternates as download fallbacks)
/// - Trailing uncollected chapters grouped cleanly into sequential volumes
/// - Volume-less series auto-grouped without ever splitting `.5` chapters from their integer chapter
pub fn reintegrate_chapters_into_volumes(
    series_title: &str,
    series_cover: Option<&str>,
    raw_chapters: Vec<ComicChapter>,
    official_volume_map: &HashMap<String, String>,
    volume_covers: &HashMap<String, String>,
    expected_volume_count: Option<u32>,
) -> Vec<ComicVolume> {
    if raw_chapters.is_empty() {
        return Vec::new();
    }

    // Step 1: Group duplicate chapters by canonical identity `(major, minor_milli, sub_part, is_extra)`
    // so e.g. "Chapter 5" and "Chapter 5: Extra Effort" deduplicate into ONE chapter while keeping
    // distinct "Extra 5" / "Omake 5" specials separate from mainline Chapter 5.
    let mut by_key: BTreeMap<(i64, u32, u16, bool), Vec<ComicChapter>> = BTreeMap::new();
    for ch in raw_chapters {
        by_key
            .entry((
                ch.key.major,
                ch.key.minor_milli,
                ch.key.sub_part,
                ch.key.is_extra,
            ))
            .or_default()
            .push(ch);
    }

    let mut deduped: Vec<ComicChapter> = Vec::with_capacity(by_key.len());
    for (_, mut group) in by_key {
        let shared_vol = group.iter().find_map(|c| c.explicit_volume.clone());

        group.sort_by(|a, b| {
            let a_group_junk = a.raw_title.to_ascii_lowercase().starts_with("group ");
            let b_group_junk = b.raw_title.to_ascii_lowercase().starts_with("group ");
            let a_en = a.language.is_empty() || a.language.eq_ignore_ascii_case("en");
            let b_en = b.language.is_empty() || b.language.eq_ignore_ascii_case("en");
            b_en.cmp(&a_en)
                .then_with(|| a.provider.priority().cmp(&b.provider.priority()))
                .then_with(|| a_group_junk.cmp(&b_group_junk))
                .then_with(|| b.page_count_hint.cmp(&a.page_count_hint))
        });

        let mut iter = group.into_iter();
        let Some(mut best) = iter.next() else {
            continue;
        };
        if best.explicit_volume.is_none() {
            best.explicit_volume = shared_vol;
        }
        // Cross-enrich with official volume map (exact key "125.5" or major "125").
        if best.explicit_volume.is_none() {
            let exact_k = best.key.canonical_lookup_key();
            if let Some(v) = official_volume_map.get(&exact_k) {
                best.explicit_volume = Some(v.clone());
            } else if best.key.is_fractional_or_extra()
                && let Some(v) = official_volume_map.get(&best.key.major.to_string())
            {
                best.explicit_volume = Some(v.clone());
            }
        }
        for alt in iter {
            let entry = (alt.provider, alt.chapter_id, alt.chapter_url);
            if !best.fallback_sources.contains(&entry)
                && (alt.provider != best.provider || entry.1 != best.chapter_id)
            {
                best.fallback_sources.push(entry);
            }
        }
        deduped.push(best);
    }

    // Ensure strict reading order.
    deduped.sort_by(|a, b| a.key.cmp(&b.key));

    // Step 2: Check whether we have official/explicit volume assignments.
    let tagged_count = deduped
        .iter()
        .filter(|c| c.explicit_volume.is_some())
        .count();

    let distinct_major_count = |list: &[ComicChapter]| -> usize {
        let mut seen = HashSet::new();
        for c in list {
            seen.insert(c.key.major);
        }
        seen.len()
    };

    if tagged_count == 0 {
        let target_per_vol = match expected_volume_count {
            Some(exp) if exp >= 2 => {
                let majors = distinct_major_count(&deduped);
                if majors >= exp as usize {
                    ((majors as f32 / exp as f32).round() as usize).clamp(3, 14)
                } else {
                    DEFAULT_CHAPTERS_PER_VOLUME
                }
            }
            _ => DEFAULT_CHAPTERS_PER_VOLUME,
        };
        return chunk_into_auto_volumes(
            series_title,
            series_cover,
            deduped,
            1,
            target_per_vol,
            volume_covers,
        );
    }

    // Compute median chapters-per-official-volume so trailing uncollected volumes match the series's
    // real volume density (e.g. ~4 chapters/vol for monthly manga, ~10 for weekly manga).
    let mut official_counts: HashMap<String, usize> = HashMap::new();
    for ch in &deduped {
        if let Some(ref v) = ch.explicit_volume {
            *official_counts.entry(v.clone()).or_insert(0) += 1;
        }
    }
    let mut counts_vec: Vec<usize> = official_counts
        .values()
        .copied()
        .filter(|&n| n >= 2)
        .collect();
    counts_vec.sort_unstable();
    let typical_vol_size = if counts_vec.is_empty() {
        DEFAULT_CHAPTERS_PER_VOLUME
    } else {
        counts_vec[counts_vec.len() / 2].clamp(4, 12)
    };

    // Find highest official volume and the index of the last chapter that carries an official volume.
    let last_official_idx = deduped
        .iter()
        .rposition(|c| c.explicit_volume.is_some())
        .unwrap_or(0);
    let max_official_vol_num = deduped
        .iter()
        .filter_map(|c| c.explicit_volume.as_deref())
        .filter_map(|v| v.split('.').next()?.parse::<u32>().ok())
        .max()
        .unwrap_or(1);

    // Step 3: Assign interior untagged chapters (like Ch. 125.5 / omakes / prologues) to their
    // proper official volume, while collecting trailing uncollected chapters separately.
    let mut vol_buckets: BTreeMap<(u32, u32, String), Vec<ComicChapter>> = BTreeMap::new();
    let mut trailing_uncollected: Vec<ComicChapter> = Vec::new();

    for idx in 0..deduped.len() {
        if idx > last_official_idx {
            let is_attached_extra = deduped[idx].key.is_fractional_or_extra()
                && deduped[idx].key.major == deduped[last_official_idx].key.major;
            if is_attached_extra
                && let Some(ref last_vol) = deduped[last_official_idx].explicit_volume
            {
                let sk = parse_volume_sort_key(last_vol);
                vol_buckets
                    .entry((sk.0, sk.1, last_vol.clone()))
                    .or_default()
                    .push(deduped[idx].clone());
            } else {
                trailing_uncollected.push(deduped[idx].clone());
            }
            continue;
        }

        let assigned_vol = if let Some(ref v) = deduped[idx].explicit_volume {
            v.clone()
        } else {
            let prev_vol = deduped[..idx]
                .iter()
                .rev()
                .find_map(|c| c.explicit_volume.clone());
            let next_vol = deduped[idx + 1..=last_official_idx]
                .iter()
                .find_map(|c| c.explicit_volume.clone());
            match (prev_vol, next_vol) {
                (Some(pv), Some(nv)) if pv == nv => pv,
                (Some(pv), Some(nv)) => {
                    if deduped[idx].key.is_fractional_or_extra() {
                        pv
                    } else {
                        let pv_count = official_counts.get(&pv).copied().unwrap_or(0);
                        if pv_count < typical_vol_size {
                            *official_counts.entry(pv.clone()).or_insert(0) += 1;
                            pv
                        } else {
                            *official_counts.entry(nv.clone()).or_insert(0) += 1;
                            nv
                        }
                    }
                }
                (None, Some(nv)) => nv,
                (Some(pv), None) => pv,
                (None, None) => "1".to_owned(),
            }
        };

        let sk = parse_volume_sort_key(&assigned_vol);
        vol_buckets
            .entry((sk.0, sk.1, assigned_vol))
            .or_default()
            .push(deduped[idx].clone());
    }

    let mut volumes: Vec<ComicVolume> = Vec::new();
    for ((_, _, vol_str), mut chapters) in vol_buckets {
        chapters.sort_by(|a, b| a.key.cmp(&b.key));
        let cover_url = volume_covers
            .get(&vol_str)
            .cloned()
            .or_else(|| series_cover.map(str::to_owned));
        volumes.push(build_comic_volume(
            series_title,
            vol_str,
            false,
            cover_url,
            chapters,
        ));
    }

    if !trailing_uncollected.is_empty() {
        let trailing_target = match expected_volume_count {
            Some(exp) if exp > max_official_vol_num + 1 => {
                let remaining_vols = (exp - max_official_vol_num) as usize;
                let trailing_majors = distinct_major_count(&trailing_uncollected);
                if trailing_majors >= remaining_vols {
                    ((trailing_majors as f32 / remaining_vols as f32).round() as usize).clamp(3, 14)
                } else {
                    typical_vol_size
                }
            }
            _ => typical_vol_size,
        };
        let extra_vols = chunk_into_auto_volumes(
            series_title,
            series_cover,
            trailing_uncollected,
            max_official_vol_num + 1,
            trailing_target,
            volume_covers,
        );
        volumes.extend(extra_vols);
    }

    volumes
}

/// Group chapters into balanced volumes while NEVER splitting fractional/extra chapters (like `10.5`)
/// away from their parent integer chapter (`10`).
fn chunk_into_auto_volumes(
    series_title: &str,
    series_cover: Option<&str>,
    chapters: Vec<ComicChapter>,
    start_vol: u32,
    chapters_per_vol: usize,
    volume_covers: &HashMap<String, String>,
) -> Vec<ComicVolume> {
    if chapters.is_empty() {
        return Vec::new();
    }
    if start_vol == 1 && chapters.len() <= chapters_per_vol + 2 {
        let vol_str = "1".to_owned();
        let cover = volume_covers
            .get(&vol_str)
            .cloned()
            .or_else(|| series_cover.map(str::to_owned));
        let mut vol = build_comic_volume(series_title, vol_str, true, cover, chapters);
        if vol.chapters.len() == 1 {
            vol.title = series_title.to_owned();
        }
        return vec![vol];
    }

    let mut major_groups: Vec<Vec<ComicChapter>> = Vec::new();
    for ch in chapters {
        if let Some(last) = major_groups.last_mut()
            && last[0].key.major == ch.key.major
        {
            last.push(ch);
        } else {
            major_groups.push(vec![ch]);
        }
    }

    let mut volumes = Vec::new();
    let mut cur_vol_num = start_vol;
    let mut cur_chapters: Vec<ComicChapter> = Vec::new();
    let mut cur_major_count = 0usize;

    for (g_idx, grp) in major_groups.iter().enumerate() {
        let remaining_groups = major_groups.len() - g_idx;
        cur_chapters.extend(grp.iter().cloned());
        cur_major_count += 1;

        let should_flush = cur_major_count >= chapters_per_vol && remaining_groups > 3;
        if should_flush {
            let vol_str = cur_vol_num.to_string();
            let cover = volume_covers
                .get(&vol_str)
                .cloned()
                .or_else(|| series_cover.map(str::to_owned));
            volumes.push(build_comic_volume(
                series_title,
                vol_str,
                true,
                cover,
                std::mem::take(&mut cur_chapters),
            ));
            cur_vol_num += 1;
            cur_major_count = 0;
        }
    }

    if !cur_chapters.is_empty() {
        let vol_str = cur_vol_num.to_string();
        let cover = volume_covers
            .get(&vol_str)
            .cloned()
            .or_else(|| series_cover.map(str::to_owned));
        volumes.push(build_comic_volume(
            series_title,
            vol_str,
            true,
            cover,
            cur_chapters,
        ));
    }

    volumes
}

fn build_comic_volume(
    series_title: &str,
    volume_number: String,
    is_estimated: bool,
    cover_url: Option<String>,
    chapters: Vec<ComicChapter>,
) -> ComicVolume {
    let title = format!("{} Vol. {}", series_title.trim(), volume_number);
    let chapter_range_label = format_chapter_range_label(&chapters);
    ComicVolume {
        volume_number,
        title,
        chapter_range_label,
        is_estimated,
        cover_url,
        chapters,
    }
}

fn format_chapter_range_label(chapters: &[ComicChapter]) -> String {
    if chapters.is_empty() {
        return "0 chapters".to_owned();
    }
    let first = chapters.first().unwrap().key.display_number();
    let last = chapters.last().unwrap().key.display_number();
    let extra_count = chapters
        .iter()
        .filter(|c| c.key.is_fractional_or_extra())
        .count();
    let range = if chapters.len() == 1 || first == last {
        format!("Ch. {first}")
    } else {
        format!("Ch. {first}–{last}")
    };
    let count_word = if chapters.len() == 1 {
        "1 chapter".to_owned()
    } else if extra_count > 0 {
        format!(
            "{} chapters · incl. {extra_count} extra{}",
            chapters.len(),
            if extra_count == 1 { "" } else { "s" }
        )
    } else {
        format!("{} chapters", chapters.len())
    };
    format!("{range} · {count_word}")
}
