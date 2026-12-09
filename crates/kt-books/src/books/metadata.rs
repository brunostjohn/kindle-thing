//! Source metadata normalization, filename fallback parsing, Calibre sidecar enrichment,
//! and ComicInfo application helpers.

use super::comic_info::ComicInfo;
use kt_core::model::InspectedSource;
use kt_media::images::save_cover_thumbnail_from_file;
use kt_metadata::{
    compute_author_sort, compute_sort_title, extract_series_from_text, normalize_series_index,
    parse_filename_metadata,
};
use kt_online::calibre::{
    CalibreBookEntry, find_sibling_calibre_sidecar, find_sibling_stem_opf_sidecar,
};
use std::{fs, path::Path};

fn title_has_rip_tags(title: &str) -> bool {
    title.contains('[') && title.contains(']')
}

pub(super) fn is_rtl_language(lang: &str) -> bool {
    let base = lang.split(['-', '_']).next().unwrap_or("");
    matches!(
        base,
        "ja" | "jpn" | "ar" | "ara" | "he" | "heb" | "fa" | "ur"
    )
}

pub(super) fn ensure_sort_fields(info: &mut InspectedSource) {
    if info.sort_title.trim().is_empty() && !info.title.trim().is_empty() {
        info.sort_title = compute_sort_title(&info.title);
    }
    if info.author_sort.trim().is_empty() && !info.author.trim().is_empty() {
        info.author_sort = compute_author_sort(&info.author);
    }
}

pub(super) fn apply_filename_fallback_and_sorts(info: &mut InspectedSource, raw_stem: &str) {
    let raw_trimmed = raw_stem.trim();
    let title_trimmed = info.title.trim();
    let title_has_tags = title_has_rip_tags(title_trimmed);
    let title_is_raw =
        title_trimmed.is_empty() || (title_trimmed == raw_trimmed && info.author.trim().is_empty());

    let parse_input = if !title_is_raw && title_has_tags {
        title_trimmed
    } else {
        raw_trimmed
    };
    if !parse_input.is_empty() {
        let had_series = !info.series.trim().is_empty();
        let parsed = parse_filename_metadata(parse_input);
        if (title_is_raw || title_has_tags) && !parsed.title.is_empty() {
            info.title = parsed.title;
        }
        if info.author.trim().is_empty() && !parsed.author.is_empty() {
            info.author = parsed.author;
        }
        if info.series.trim().is_empty() && !parsed.series.is_empty() {
            info.series = parsed.series.clone();
        }
        if info.series_index.trim().is_empty()
            && !parsed.series_index.is_empty()
            && (!had_series
                || parsed.series.is_empty()
                || parsed.series.eq_ignore_ascii_case(info.series.trim()))
        {
            info.series_index = parsed.series_index;
        }
        if info.pub_date.trim().is_empty() && !parsed.year.is_empty() {
            info.pub_date = parsed.year;
        }
    }

    // Also inspect embedded title text (e.g. EPUB `<dc:title>The Way of Kings (Stormlight Archive, Book 1)</dc:title>`)
    // when series is still missing after filename inspection.
    if info.series.trim().is_empty()
        && let Some((s, idx)) = extract_series_from_text(&info.title)
    {
        info.series = s;
        if info.series_index.trim().is_empty() && !idx.is_empty() {
            info.series_index = idx;
        }
    }

    ensure_sort_fields(info);
}

pub(super) fn inspected_comic_from_info(
    raw_stem: &str,
    comic_info: ComicInfo,
    direction: String,
    pages: usize,
    source_bytes: u64,
    cover: String,
) -> InspectedSource {
    InspectedSource {
        kind: "comic".into(),
        title: comic_info.title.unwrap_or_else(|| raw_stem.to_owned()),
        author: comic_info.writer.unwrap_or_default(),
        series: comic_info.series.unwrap_or_default(),
        series_index: comic_info.series_index.unwrap_or_default(),
        isbn: comic_info.isbn.unwrap_or_default(),
        asin: comic_info.asin.unwrap_or_default(),
        description: comic_info.summary.unwrap_or_default(),
        publisher: comic_info.publisher.unwrap_or_default(),
        pub_date: comic_info.issue_date.unwrap_or_default(),
        language: comic_info.language.unwrap_or_default(),
        tags: comic_info.tags,
        sort_title: String::new(),
        author_sort: String::new(),
        direction,
        pages,
        source_bytes,
        cover,
        custom_cover: None,
        pdf_detected_comic: false,
    }
}

pub(super) fn apply_comic_info_enrichment(info: &mut InspectedSource, ci: &ComicInfo) {
    if let Some(ref title) = ci.title {
        info.title = title.clone();
    }
    if let Some(ref writer) = ci.writer {
        info.author = writer.clone();
    }
    if let Some(ref series) = ci.series {
        info.series = series.clone();
    }
    if let Some(ref si) = ci.series_index {
        info.series_index = si.clone();
    }
    if let Some(ref isbn) = ci.isbn {
        info.isbn = isbn.clone();
    }
    if let Some(ref asin) = ci.asin {
        info.asin = asin.clone();
    }
    if let Some(ref summary) = ci.summary {
        info.description = summary.clone();
    }
    if let Some(ref publisher) = ci.publisher {
        info.publisher = publisher.clone();
    }
    if let Some(ref issue_date) = ci.issue_date {
        info.pub_date = issue_date.clone();
    }
    if let Some(ref language) = ci.language {
        info.language = language.clone();
    }
    if !ci.tags.is_empty() {
        info.tags = ci.tags.clone();
    }
    if let Some(dir) = ci.direction {
        info.direction = dir.into();
    }
}

pub(super) fn enrich_inspected_with_calibre(
    info: &mut InspectedSource,
    entry: &CalibreBookEntry,
    folder: &Path,
    prefer_calibre_all: bool,
    fallback_title: Option<&str>,
    has_embedded_cover: bool,
) {
    let new_title = entry.title.trim();
    if !new_title.is_empty()
        && (prefer_calibre_all
            || info.title.trim().is_empty()
            || fallback_title.is_some_and(|ft| info.title == ft))
        && info.title != new_title
    {
        info.title = new_title.to_owned();
        info.sort_title = compute_sort_title(&info.title);
    }
    if let Some(ref st) = entry.sort_title
        && !st.trim().is_empty()
        && (prefer_calibre_all || info.sort_title.trim().is_empty())
    {
        info.sort_title = st.trim().to_owned();
    }
    let author_disp = entry.author_display();
    if !author_disp.is_empty()
        && (prefer_calibre_all || info.author.trim().is_empty())
        && info.author != author_disp
    {
        info.author = author_disp;
        info.author_sort = compute_author_sort(&info.author);
    }
    let mut series_replaced = false;
    if let Some(ref series) = entry.series
        && !series.trim().is_empty()
        && (prefer_calibre_all || info.series.trim().is_empty())
    {
        let next = series.trim();
        if !info.series.trim().is_empty() && !info.series.trim().eq_ignore_ascii_case(next) {
            series_replaced = true;
        }
        info.series = next.to_owned();
    }
    if let Some(ref si) = entry.series_index
        && !si.trim().is_empty()
        && (prefer_calibre_all || info.series_index.trim().is_empty())
    {
        info.series_index = normalize_series_index(si);
    } else if prefer_calibre_all && series_replaced {
        info.series_index.clear();
    }
    if let Some(ref isbn) = entry.isbn
        && !isbn.trim().is_empty()
        && (prefer_calibre_all || info.isbn.trim().is_empty())
    {
        info.isbn = isbn.trim().to_owned();
    }
    if let Some(ref asin) = entry.asin
        && !asin.trim().is_empty()
        && (prefer_calibre_all || info.asin.trim().is_empty())
    {
        info.asin = asin.trim().to_owned();
    }
    if let Some(ref desc) = entry.description
        && !desc.trim().is_empty()
        && (prefer_calibre_all || info.description.trim().is_empty())
    {
        info.description = desc.trim().to_owned();
    }
    if let Some(ref pub_name) = entry.publisher
        && !pub_name.trim().is_empty()
        && (prefer_calibre_all || info.publisher.trim().is_empty())
    {
        info.publisher = pub_name.trim().to_owned();
    }
    if let Some(ref lang) = entry.language
        && !lang.trim().is_empty()
        && (prefer_calibre_all || info.language.trim().is_empty())
    {
        info.language = lang.trim().to_owned();
    }
    if !entry.tags.is_empty() && (prefer_calibre_all || info.tags.is_empty()) {
        info.tags = entry
            .tags
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .collect();
    }
    if let Some(ref cov_path) = entry.cover_path
        && (prefer_calibre_all || !has_embedded_cover)
    {
        let _ = fs::create_dir_all(folder);
        let thumb_path = folder.join("cover-thumb.jpg");
        if save_cover_thumbnail_from_file(cov_path, &thumb_path).is_ok() {
            info.cover = thumb_path.to_string_lossy().into_owned();
        }
        info.custom_cover = Some(cov_path.clone());
    }
}

pub(super) fn enrich_with_sibling_opf_sidecar(
    info: &mut InspectedSource,
    book_file: &Path,
    folder: &Path,
    fallback_title: Option<&str>,
    has_embedded_cover: bool,
) {
    if let Some(stem_sidecar) = find_sibling_stem_opf_sidecar(book_file) {
        enrich_inspected_with_calibre(
            info,
            &stem_sidecar,
            folder,
            true,
            fallback_title,
            has_embedded_cover,
        );
    } else if let Some(calibre_entry) = find_sibling_calibre_sidecar(book_file) {
        enrich_inspected_with_calibre(
            info,
            &calibre_entry,
            folder,
            false,
            fallback_title,
            has_embedded_cover,
        );
    }
}
