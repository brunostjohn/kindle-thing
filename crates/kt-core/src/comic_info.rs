//! Shared `ComicInfo.xml` builder deduplicated across metadata sidecars, KFX CBZ export, and online comics.

use crate::text::xml_escape;
use std::{collections::HashSet, fmt::Write as _};

/// Parse `(year, month, day)` from an ISO-like `YYYY[-MM[-DD]]` publication date string.
pub fn parse_pub_date_parts(pub_date: &str) -> (Option<u32>, Option<u32>, Option<u32>) {
    let trimmed = pub_date.trim();
    if trimmed.len() < 4 {
        return (None, None, None);
    }
    let Some(y) = trimmed
        .get(..4)
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&y| (1000..=2999).contains(&y))
    else {
        return (None, None, None);
    };
    let rest = &trimmed[4..];
    let rest = rest.strip_prefix('-').unwrap_or(rest);
    let month = if rest.len() >= 2 {
        rest.get(..2)
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|&m| (1..=12).contains(&m))
    } else {
        None
    };
    let day = if month.is_some() && rest.len() >= 4 {
        let after_m = &rest[2..];
        let after_m = after_m.strip_prefix('-').unwrap_or(after_m);
        after_m
            .get(..2)
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|&d| (1..=31).contains(&d))
    } else {
        None
    };
    (Some(y), month, day)
}

#[derive(Clone, Debug, Default)]
pub struct ComicInfoSpec<'a> {
    pub include_xsd_ns: bool,
    pub title: &'a str,
    pub series: &'a str,
    pub number: &'a str,
    pub volume: Option<&'a str>,
    pub writer: &'a str,
    pub summary: &'a str,
    pub publisher: &'a str,
    pub year: Option<u32>,
    pub month: Option<u32>,
    pub day: Option<u32>,
    pub language_iso: &'a str,
    pub genres: Option<String>,
    pub tags: Option<String>,
    pub manga: Option<&'a str>,
    pub gtin: Option<&'a str>,
    pub notes: Option<String>,
    pub page_count: Option<usize>,
    pub front_cover_page0: bool,
}

/// Deduplicate tags preserving order (ASCII case-insensitive).
pub fn dedupe_tags<'a>(tags: &'a [String]) -> Vec<&'a str> {
    let mut clean: Vec<&'a str> = Vec::new();
    let mut seen = HashSet::new();
    for tag in tags {
        let t = tag.trim();
        if !t.is_empty() && seen.insert(t.to_ascii_lowercase()) {
            clean.push(t);
        }
    }
    clean
}

/// Render a well-formed `ComicInfo.xml` payload from a [`ComicInfoSpec`].
pub fn build_comic_info_xml(spec: &ComicInfoSpec<'_>) -> String {
    let mut xml = String::with_capacity(1024);
    xml.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    if spec.include_xsd_ns {
        xml.push_str(
            "<ComicInfo xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\n",
        );
    } else {
        xml.push_str("<ComicInfo>\n");
    }

    let push_tag = |out: &mut String, tag: &str, val: &str| {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            let esc = xml_escape(trimmed);
            let _ = writeln!(out, "  <{tag}>{esc}</{tag}>");
        }
    };

    push_tag(&mut xml, "Title", spec.title);
    push_tag(&mut xml, "Series", spec.series);
    push_tag(&mut xml, "Number", spec.number);
    if let Some(v) = spec.volume {
        push_tag(&mut xml, "Volume", v);
    }
    push_tag(&mut xml, "Writer", spec.writer);
    push_tag(&mut xml, "Summary", spec.summary);
    push_tag(&mut xml, "Publisher", spec.publisher);
    if let Some(y) = spec.year {
        let _ = writeln!(xml, "  <Year>{y}</Year>");
    }
    if let Some(m) = spec.month {
        let _ = writeln!(xml, "  <Month>{m}</Month>");
    }
    if let Some(d) = spec.day {
        let _ = writeln!(xml, "  <Day>{d}</Day>");
    }
    push_tag(&mut xml, "LanguageISO", spec.language_iso);
    if let Some(ref g) = spec.genres {
        push_tag(&mut xml, "Genre", g);
    }
    if let Some(ref t) = spec.tags {
        push_tag(&mut xml, "Tags", t);
    }
    if let Some(manga) = spec.manga {
        push_tag(&mut xml, "Manga", manga);
    }
    if let Some(gtin) = spec.gtin {
        push_tag(&mut xml, "GTIN", gtin);
    }
    if let Some(ref notes) = spec.notes {
        push_tag(&mut xml, "Notes", notes);
    }
    if let Some(pages) = spec.page_count {
        let _ = writeln!(xml, "  <PageCount>{pages}</PageCount>");
    }
    if spec.front_cover_page0 {
        xml.push_str("  <Pages>\n    <Page Image=\"0\" Type=\"FrontCover\" />\n  </Pages>\n");
    }
    xml.push_str("</ComicInfo>\n");
    xml
}
