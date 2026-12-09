//! Sidecar metadata writers for `ComicInfo.xml` and Calibre-compatible `metadata.opf`.

use crate::{
    filename_parser::year_in_tag_regex,
    identifiers::{normalize_asin, normalize_isbn},
    series::{compute_author_sort, compute_sort_title},
};
use anyhow::{Context, Result};
use kt_core::{
    comic_info::{ComicInfoSpec, build_comic_info_xml, dedupe_tags, parse_pub_date_parts},
    fs_util::replace_file,
    text::xml_escape,
};
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default)]
pub struct SidecarMetadata {
    pub title: String,
    pub author: String,
    pub series: String,
    pub series_index: String,
    pub isbn: String,
    pub asin: String,
    pub description: String,
    pub publisher: String,
    pub pub_date: String,
    pub language: String,
    pub tags: Vec<String>,
    pub sort_title: String,
    pub author_sort: String,
    pub direction: String,
}

fn parse_sidecar_pub_date(raw: &str) -> (Option<u32>, Option<u32>, Option<u32>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (None, None, None);
    }
    let normalized = if trimmed.contains('/') {
        trimmed.replace('/', "-")
    } else {
        trimmed.to_owned()
    };
    let (year, month, day) = parse_pub_date_parts(&normalized);
    if year.is_some() {
        return (year, month, day);
    }
    let fallback_year = year_in_tag_regex()
        .captures(trimmed)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u32>().ok());
    (fallback_year, None, None)
}

fn build_sidecar_comic_info_xml(meta: &SidecarMetadata) -> String {
    let (year, month, day) = parse_sidecar_pub_date(&meta.pub_date);

    let clean_tags = dedupe_tags(&meta.tags);
    let (genres, tags) = if clean_tags.is_empty() {
        (None, None)
    } else {
        let g = clean_tags
            .iter()
            .copied()
            .take(3)
            .collect::<Vec<_>>()
            .join(", ");
        let t = clean_tags.join(", ");
        (Some(g), Some(t))
    };

    let dir = meta.direction.trim();
    let manga = if dir.eq_ignore_ascii_case("rtl") {
        Some("YesAndRightToLeft")
    } else if dir.eq_ignore_ascii_case("ltr") {
        Some("No")
    } else {
        None
    };

    let isbn = normalize_isbn(&meta.isbn).unwrap_or_else(|| meta.isbn.trim().to_owned());
    let asin = normalize_asin(&meta.asin).unwrap_or_else(|| meta.asin.trim().to_owned());

    let mut note_parts = Vec::new();
    if !isbn.is_empty() {
        note_parts.push(format!("ISBN: {isbn}"));
    }
    if !asin.is_empty() {
        note_parts.push(format!("ASIN: {asin}"));
    }
    let notes = (!note_parts.is_empty()).then(|| note_parts.join("; "));

    let spec = ComicInfoSpec {
        include_xsd_ns: true,
        title: &meta.title,
        series: &meta.series,
        number: &meta.series_index,
        volume: None,
        writer: &meta.author,
        summary: &meta.description,
        publisher: &meta.publisher,
        year,
        month,
        day,
        language_iso: &meta.language,
        genres,
        tags,
        manga,
        gtin: (!isbn.is_empty()).then_some(isbn.as_str()),
        notes,
        page_count: None,
        front_cover_page0: false,
    };
    build_comic_info_xml(&spec)
}

/// Build an OPF 2.0 metadata sidecar, preserving existing Calibre metadata elements
/// (`uuid_id`, `calibre_id`, `calibre:timestamp`, `calibre:rating`, custom columns, `<guide>`)
/// when updating an existing `metadata.opf` file in place.
pub(crate) fn build_metadata_opf_merging(
    meta: &SidecarMetadata,
    existing_xml: Option<&str>,
) -> String {
    let mut existing_uuid: Option<String> = None;
    let mut preserved_identifiers: Vec<String> = Vec::new();
    let mut preserved_metas: Vec<String> = Vec::new();
    let mut preserved_guide: Option<String> = None;

    if let Some(raw) = existing_xml
        && let Ok(doc) = roxmltree::Document::parse(raw)
    {
        if let Some(meta_node) = doc
            .descendants()
            .find(|n| n.is_element() && n.tag_name().name() == "metadata")
        {
            for child in meta_node.children().filter(|c| c.is_element()) {
                match child.tag_name().name() {
                    "identifier" => {
                        let id_attr = child.attribute("id").unwrap_or("");
                        let scheme = child
                            .attributes()
                            .find(|a| a.name() == "scheme")
                            .map(|a| a.value())
                            .unwrap_or("");
                        if id_attr == "uuid_id" || scheme.eq_ignore_ascii_case("uuid") {
                            if let Some(txt) = child.text().map(str::trim).filter(|s| !s.is_empty())
                            {
                                existing_uuid = Some(txt.to_owned());
                            }
                        } else if !scheme.eq_ignore_ascii_case("ISBN")
                            && !scheme.eq_ignore_ascii_case("AMAZON")
                        {
                            let r = child.range();
                            preserved_identifiers.push(raw[r].trim().to_owned());
                        }
                    }
                    "meta" => {
                        let name = child.attribute("name").unwrap_or("").trim();
                        let prop = child.attribute("property").unwrap_or("").trim();
                        let is_managed_series_or_sort = name
                            .eq_ignore_ascii_case("calibre:title_sort")
                            || name.eq_ignore_ascii_case("calibre:series")
                            || name.eq_ignore_ascii_case("calibre:series_index")
                            || prop.eq_ignore_ascii_case("belongs-to-collection")
                            || prop.eq_ignore_ascii_case("collection-type")
                            || prop.eq_ignore_ascii_case("group-position");
                        if !is_managed_series_or_sort {
                            let r = child.range();
                            preserved_metas.push(raw[r].trim().to_owned());
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some(guide_node) = doc
            .descendants()
            .find(|n| n.is_element() && n.tag_name().name() == "guide")
        {
            let r = guide_node.range();
            preserved_guide = Some(raw[r].trim().to_owned());
        }
    }

    let uuid_val = existing_uuid.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let mut xml = String::with_capacity(1024);
    xml.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    xml.push_str(
        "<package xmlns=\"http://www.idpf.org/2007/opf\" unique-identifier=\"uuid_id\" version=\"2.0\">\n",
    );
    xml.push_str(
        "  <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:opf=\"http://www.idpf.org/2007/opf\">\n",
    );
    let esc_uuid = xml_escape(&uuid_val);
    let _ = writeln!(
        xml,
        "    <dc:identifier opf:scheme=\"uuid\" id=\"uuid_id\">{esc_uuid}</dc:identifier>"
    );
    for id_elem in &preserved_identifiers {
        let _ = writeln!(xml, "    {id_elem}");
    }

    let title = meta.title.trim();
    if !title.is_empty() {
        let esc = xml_escape(title);
        let _ = writeln!(xml, "    <dc:title>{esc}</dc:title>");
    }

    let authors: Vec<&str> = meta
        .author
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let author_sorts: Vec<&str> = meta
        .author_sort
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    for (idx, author) in authors.iter().enumerate() {
        let file_as = author_sorts
            .get(idx)
            .copied()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| compute_author_sort(author));
        let esc_author = xml_escape(author);
        let esc_sort = xml_escape(&file_as);
        let _ = writeln!(
            xml,
            "    <dc:creator opf:role=\"aut\" opf:file-as=\"{esc_sort}\">{esc_author}</dc:creator>"
        );
    }

    let description = meta.description.trim();
    if !description.is_empty() {
        let esc = xml_escape(description);
        let _ = writeln!(xml, "    <dc:description>{esc}</dc:description>");
    }

    let publisher = meta.publisher.trim();
    if !publisher.is_empty() {
        let esc = xml_escape(publisher);
        let _ = writeln!(xml, "    <dc:publisher>{esc}</dc:publisher>");
    }

    let pub_date = meta.pub_date.trim();
    if !pub_date.is_empty() {
        let esc = xml_escape(pub_date);
        let _ = writeln!(xml, "    <dc:date>{esc}</dc:date>");
    }

    let language = meta.language.trim();
    if !language.is_empty() {
        let esc = xml_escape(language);
        let _ = writeln!(xml, "    <dc:language>{esc}</dc:language>");
    }

    for tag in dedupe_tags(&meta.tags) {
        let esc = xml_escape(tag);
        let _ = writeln!(xml, "    <dc:subject>{esc}</dc:subject>");
    }

    let isbn = normalize_isbn(&meta.isbn).unwrap_or_else(|| meta.isbn.trim().to_owned());
    if !isbn.is_empty() {
        let esc = xml_escape(&isbn);
        let _ = writeln!(
            xml,
            "    <dc:identifier opf:scheme=\"ISBN\">{esc}</dc:identifier>"
        );
    }

    let asin = normalize_asin(&meta.asin).unwrap_or_else(|| meta.asin.trim().to_owned());
    if !asin.is_empty() {
        let esc = xml_escape(&asin);
        let _ = writeln!(
            xml,
            "    <dc:identifier opf:scheme=\"AMAZON\">{esc}</dc:identifier>"
        );
    }

    let sort_title = if !meta.sort_title.trim().is_empty() {
        meta.sort_title.trim().to_owned()
    } else if !title.is_empty() {
        compute_sort_title(title)
    } else {
        String::new()
    };
    if !sort_title.is_empty() {
        let esc = xml_escape(&sort_title);
        let _ = writeln!(
            xml,
            "    <meta name=\"calibre:title_sort\" content=\"{esc}\"/>"
        );
    }

    let series = meta.series.trim();
    if !series.is_empty() {
        let esc = xml_escape(series);
        let _ = writeln!(xml, "    <meta name=\"calibre:series\" content=\"{esc}\"/>");
    }

    let series_index = meta.series_index.trim();
    if !series_index.is_empty() {
        let esc = xml_escape(series_index);
        let _ = writeln!(
            xml,
            "    <meta name=\"calibre:series_index\" content=\"{esc}\"/>"
        );
    }

    for meta_elem in &preserved_metas {
        let _ = writeln!(xml, "    {meta_elem}");
    }

    xml.push_str("  </metadata>\n");
    if let Some(guide_elem) = preserved_guide {
        let _ = writeln!(xml, "  {guide_elem}");
    }
    xml.push_str("</package>\n");
    xml
}

/// Write a `ComicInfo.xml` (for comics/manga) or Calibre-compatible `metadata.opf` / `{stem}.opf`
/// sidecar next to or inside `source`, atomically via temp file + `kt_core::fs_util::replace_file`.
pub fn write_metadata_sidecar(
    source: &Path,
    is_comic: bool,
    meta: &SidecarMetadata,
) -> Result<PathBuf> {
    let target = if source.is_dir() {
        source.join(if is_comic {
            "ComicInfo.xml"
        } else {
            "metadata.opf"
        })
    } else {
        let parent = source
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let stem = source
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("book");
        if is_comic {
            parent.join(format!("{stem}.ComicInfo.xml"))
        } else {
            parent.join(format!("{stem}.opf"))
        }
    };

    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("Couldn't create directory {}", parent.display()))?;
    }

    let xml = if is_comic {
        build_sidecar_comic_info_xml(meta)
    } else {
        let existing = fs::read_to_string(&target).ok();
        build_metadata_opf_merging(meta, existing.as_deref())
    };

    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sidecar");
    let tmp_path = target.with_file_name(format!(
        ".{file_name}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));

    if let Err(err) = fs::write(&tmp_path, xml.as_bytes()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err)
            .with_context(|| format!("Couldn't write temporary sidecar {}", tmp_path.display()));
    }
    if let Err(err) = replace_file(&tmp_path, &target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err)
            .with_context(|| format!("Couldn't save metadata sidecar {}", target.display()));
    }

    Ok(target)
}
