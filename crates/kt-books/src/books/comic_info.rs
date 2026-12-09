//! `ComicInfo.xml` parsing, sibling sidecar merging, and comic source fingerprint paths.

use super::metadata::is_rtl_language;
use crate::common::MAX_COMIC_INFO_BYTES;
use anyhow::Result;
use kt_kfx::kfx_comic::SpreadSide;
use kt_media::images::image_paths;
use kt_metadata::{extract_asin_from_url, normalize_isbn, normalize_series_index};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::Read as _,
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(super) struct ComicInfo {
    pub(super) direction: Option<&'static str>,
    pub(super) title: Option<String>,
    pub(super) writer: Option<String>,
    pub(super) series: Option<String>,
    pub(super) series_index: Option<String>,
    pub(super) isbn: Option<String>,
    pub(super) asin: Option<String>,
    pub(super) publisher: Option<String>,
    pub(super) summary: Option<String>,
    pub(super) issue_date: Option<String>,
    pub(super) illustrator: Option<String>,
    pub(super) language: Option<String>,
    pub(super) tags: Vec<String>,
    pub(super) page_spread_sides: HashMap<usize, SpreadSide>,
    pub(super) chapter_starts: Vec<usize>,
}

pub(super) fn comic_dir_fingerprint_paths_from(
    dir: &Path,
    image_files: &[PathBuf],
) -> Vec<PathBuf> {
    let mut paths = image_files.to_vec();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case("ComicInfo.xml"))
            {
                paths.push(p);
                break;
            }
        }
    }
    paths
}

pub(super) fn comic_dir_fingerprint_paths(dir: &Path) -> Result<Vec<PathBuf>> {
    let imgs = image_paths(dir)?;
    Ok(comic_dir_fingerprint_paths_from(dir, &imgs))
}

fn find_sibling_comic_info_path(source: &Path) -> Option<PathBuf> {
    let parent = source.parent()?;
    let stem = source.file_stem()?.to_str()?;
    if stem.is_empty() {
        return None;
    }
    let exact = parent.join(format!("{stem}.ComicInfo.xml"));
    if exact.is_file() {
        return Some(exact);
    }
    let target = format!("{stem}.comicinfo.xml");
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(&target))
            {
                return Some(p);
            }
        }
    }
    None
}

pub(super) fn file_fingerprint_paths(source: &Path) -> Vec<PathBuf> {
    let mut paths = vec![source.to_path_buf()];
    if let Some(ci_path) = find_sibling_comic_info_path(source) {
        paths.push(ci_path);
    }
    paths
}

pub(super) fn read_sibling_comic_info(source: &Path) -> Option<ComicInfo> {
    let xml_path = find_sibling_comic_info_path(source)?;
    if fs::metadata(&xml_path)
        .map(|m| m.len() > MAX_COMIC_INFO_BYTES)
        .unwrap_or(true)
    {
        return None;
    }
    let raw = fs::read_to_string(&xml_path).ok()?;
    Some(parse_comic_info_xml(&raw))
}

pub(super) fn with_sibling_comic_info_fallback(
    mut embedded: ComicInfo,
    source: &Path,
) -> ComicInfo {
    let Some(sibling) = read_sibling_comic_info(source) else {
        return embedded;
    };
    let series_replaced = sibling.series.as_deref().is_some_and(|s| {
        embedded
            .series
            .as_deref()
            .is_some_and(|old| !old.eq_ignore_ascii_case(s))
    });
    if sibling.direction.is_some() {
        embedded.direction = sibling.direction;
    }
    if sibling.title.is_some() {
        embedded.title = sibling.title;
    }
    if sibling.writer.is_some() {
        embedded.writer = sibling.writer;
    }
    if sibling.series.is_some() {
        embedded.series = sibling.series;
    }
    if sibling.series_index.is_some() {
        embedded.series_index = sibling.series_index;
    } else if series_replaced {
        embedded.series_index = None;
    }
    if sibling.isbn.is_some() {
        embedded.isbn = sibling.isbn;
    }
    if sibling.asin.is_some() {
        embedded.asin = sibling.asin;
    }
    if sibling.publisher.is_some() {
        embedded.publisher = sibling.publisher;
    }
    if sibling.summary.is_some() {
        embedded.summary = sibling.summary;
    }
    if sibling.issue_date.is_some() {
        embedded.issue_date = sibling.issue_date;
    }
    if sibling.illustrator.is_some() {
        embedded.illustrator = sibling.illustrator;
    }
    if sibling.language.is_some() {
        embedded.language = sibling.language;
    }
    if !sibling.tags.is_empty() {
        embedded.tags = sibling.tags;
    }
    if !sibling.page_spread_sides.is_empty() {
        embedded.page_spread_sides = sibling.page_spread_sides;
    }
    if !sibling.chapter_starts.is_empty() {
        embedded.chapter_starts = sibling.chapter_starts;
    }
    embedded
}

pub(super) fn parse_comic_info_xml(raw: &str) -> ComicInfo {
    let Ok(doc) = roxmltree::Document::parse(raw) else {
        return ComicInfo::default();
    };
    let mut info = ComicInfo::default();
    let mut lang_dir: Option<&'static str> = None;
    let mut number: Option<String> = None;
    let mut volume: Option<String> = None;
    let (mut year, mut month, mut day): (Option<u32>, Option<u32>, Option<u32>) =
        (None, None, None);

    for node in doc.descendants().filter(|n| n.is_element()) {
        if node.tag_name().name() == "Page"
            && let Some(idx) = node
                .attribute("Image")
                .and_then(|v| v.trim().parse::<usize>().ok())
        {
            if node
                .attribute("Bookmark")
                .is_some_and(|v| !v.trim().is_empty())
            {
                info.chapter_starts.push(idx);
            }
            if node
                .attribute("DoublePage")
                .is_some_and(|v| v.eq_ignore_ascii_case("true"))
            {
                info.page_spread_sides.insert(idx, SpreadSide::Center);
            } else if let Some(pt) = node.attribute("Type") {
                match pt.trim().to_ascii_lowercase().as_str() {
                    "doublepage" => {
                        info.page_spread_sides.insert(idx, SpreadSide::Center);
                    }
                    "frontcover" | "innercover" | "backcover" => {
                        info.page_spread_sides.insert(idx, SpreadSide::Single);
                    }
                    _ => {}
                }
            }
            continue;
        }
        let Some(text) = node.text().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        match node.tag_name().name() {
            "Manga" => match text.to_ascii_lowercase().as_str() {
                "yes" | "yesandrighttoleft" => info.direction = Some("rtl"),
                "no" => info.direction = Some("ltr"),
                _ => {}
            },
            "LanguageISO" => {
                let lower = text.to_ascii_lowercase();
                if info.language.is_none() {
                    info.language = Some(text.to_owned());
                }
                if is_rtl_language(&lower) {
                    lang_dir = Some("rtl");
                } else if matches!(lower.split(['-', '_']).next(), Some("ko" | "kor")) {
                    lang_dir = Some("ltr");
                }
            }
            "Title" if info.title.is_none() => {
                info.title = Some(text.to_owned());
            }
            "Writer" if info.writer.is_none() => {
                info.writer = Some(text.to_owned());
            }
            "Series" if info.series.is_none() => {
                info.series = Some(text.to_owned());
            }
            "Number" if number.is_none() => {
                number = Some(text.to_owned());
            }
            "Volume" if volume.is_none() => {
                volume = Some(text.to_owned());
            }
            "Publisher" if info.publisher.is_none() => {
                info.publisher = Some(text.to_owned());
            }
            "Summary" if info.summary.is_none() => {
                info.summary = Some(text.to_owned());
            }
            "Genre" | "Tags" => {
                for part in text.split([',', ';']) {
                    let tag = part.trim();
                    if !tag.is_empty()
                        && !info
                            .tags
                            .iter()
                            .any(|existing| existing.eq_ignore_ascii_case(tag))
                    {
                        info.tags.push(tag.to_owned());
                    }
                }
            }
            "Penciller" | "Inker" | "CoverArtist" if info.illustrator.is_none() => {
                info.illustrator = Some(text.to_owned());
            }
            "Year" => year = text.parse::<u32>().ok(),
            "Month" => month = text.parse::<u32>().ok(),
            "Day" => day = text.parse::<u32>().ok(),
            "GTIN" if info.isbn.is_none() => {
                info.isbn = normalize_isbn(text);
            }
            "Web" if info.asin.is_none() => {
                for token in text.split_whitespace() {
                    if let Some(found) = extract_asin_from_url(token) {
                        info.asin = Some(found);
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    info.series_index = number
        .or(volume)
        .map(|raw_idx| normalize_series_index(&raw_idx))
        .filter(|s| !s.is_empty());
    if let Some(y) = year {
        info.issue_date = Some(match (month, day) {
            (Some(m), Some(d)) => format!("{y:04}-{m:02}-{d:02}"),
            (Some(m), None) => format!("{y:04}-{m:02}"),
            _ => format!("{y:04}"),
        });
    }
    if info.direction.is_none() {
        info.direction = lang_dir;
    }
    info
}

pub(super) fn read_comic_info_folder(folder: &Path) -> ComicInfo {
    let Ok(entries) = fs::read_dir(folder) else {
        return ComicInfo::default();
    };
    let xml_path = entries.flatten().map(|e| e.path()).find(|p| {
        p.is_file()
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("ComicInfo.xml"))
    });
    let Some(xml_path) = xml_path else {
        return ComicInfo::default();
    };
    if fs::metadata(&xml_path)
        .map(|m| m.len() > MAX_COMIC_INFO_BYTES)
        .unwrap_or(true)
    {
        return ComicInfo::default();
    }
    fs::read_to_string(&xml_path)
        .map(|raw| parse_comic_info_xml(&raw))
        .unwrap_or_default()
}

pub(super) fn read_zip_entry_bytes(
    archive: &mut zip::ZipArchive<File>,
    entry_name: &str,
) -> Option<Vec<u8>> {
    let mut entry = archive.by_name(entry_name).ok()?;
    let mut buf = Vec::with_capacity(entry.size().min(32 * 1024 * 1024) as usize);
    entry.read_to_end(&mut buf).ok()?;
    Some(buf)
}

pub(super) fn read_comic_info_from_zip(
    archive: &mut zip::ZipArchive<File>,
    comic_info_name: Option<&str>,
) -> ComicInfo {
    let Some(name) = comic_info_name else {
        return ComicInfo::default();
    };
    let Ok(entry) = archive.by_name(name) else {
        return ComicInfo::default();
    };
    if entry.size() > MAX_COMIC_INFO_BYTES {
        return ComicInfo::default();
    }
    let mut raw_bytes = Vec::with_capacity(entry.size().min(64 * 1024) as usize);
    if entry
        .take(MAX_COMIC_INFO_BYTES + 1)
        .read_to_end(&mut raw_bytes)
        .is_ok()
        && raw_bytes.len() as u64 <= MAX_COMIC_INFO_BYTES
    {
        let raw = String::from_utf8_lossy(&raw_bytes);
        parse_comic_info_xml(&raw)
    } else {
        ComicInfo::default()
    }
}
