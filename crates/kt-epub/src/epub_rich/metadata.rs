use kt_core::text::collapse_whitespace;
use rustc_hash::FxHashMap;

// ============================================================================
// 1. Rich OPF Metadata & Pronunciation
// ============================================================================

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RichEpubMetadata {
    pub publisher: Option<String>,
    pub description: Option<String>,
    pub issue_date: Option<String>,
    pub illustrator: Option<String>,
    pub title_pronunciation: Option<String>,
    pub author_pronunciation: Option<String>,
    pub series_name: Option<String>,
    pub series_position: Option<String>,
    pub tags: Vec<String>,
    pub is_fixed_layout: bool,
    pub rendition_orientation: Option<String>,
    pub rendition_spread: Option<String>,
}

/// Strip HTML markup from an OPF `<dc:description>`, inserting spaces only at block boundaries
/// so inline tags like `<b>word</b>.` do not inject spaces before punctuation.
fn strip_description_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    let mut tag_buf = String::new();
    for ch in raw.chars() {
        match ch {
            '<' => {
                in_tag = true;
                tag_buf.clear();
            }
            '>' => {
                in_tag = false;
                let tag_name = tag_buf
                    .trim_start_matches('/')
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_end_matches('/')
                    .to_ascii_lowercase();
                if matches!(
                    tag_name.as_str(),
                    "p" | "div" | "br" | "li" | "tr" | "td" | "th" | "h1" | "h2" | "h3" | "h4"
                ) && !out.is_empty()
                    && !out.ends_with(' ')
                {
                    out.push(' ');
                }
            }
            c if in_tag => tag_buf.push(c),
            c => out.push(c),
        }
    }
    collapse_whitespace(&out)
}

pub fn parse_opf_rich_metadata(opf_doc: &roxmltree::Document<'_>) -> RichEpubMetadata {
    let mut meta = RichEpubMetadata::default();
    let Some(meta_node) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "metadata")
    else {
        return meta;
    };

    // Collect EPUB 3 refines maps (id -> role / file-as / collection metadata) and Calibre tags
    let mut refined_role: FxHashMap<String, String> = FxHashMap::default();
    let mut refined_file_as: FxHashMap<String, String> = FxHashMap::default();
    let mut calibre_series: Option<String> = None;
    let mut calibre_series_index: Option<String> = None;
    let mut collections: Vec<(Option<String>, String)> = Vec::new();
    let mut collection_types: FxHashMap<String, String> = FxHashMap::default();
    let mut group_positions: FxHashMap<String, String> = FxHashMap::default();
    let mut unrefined_group_position: Option<String> = None;
    for child in meta_node.children().filter(|n| n.is_element()) {
        if child.tag_name().name() != "meta" {
            continue;
        }
        let prop = child.attribute("property").unwrap_or("").trim();
        let refines = child
            .attribute("refines")
            .map(|r| r.trim().trim_start_matches('#').to_owned())
            .filter(|r| !r.is_empty());
        let val = child.text().map(str::trim).unwrap_or("");
        match prop {
            "role" => {
                if let Some(id) = refines {
                    refined_role.insert(id, val.to_ascii_lowercase());
                }
            }
            "file-as" => {
                if let Some(id) = refines
                    && !val.is_empty()
                {
                    refined_file_as.insert(id, val.to_owned());
                }
            }
            "rendition:layout" if val.eq_ignore_ascii_case("pre-paginated") => {
                meta.is_fixed_layout = true;
            }
            "rendition:orientation" if !val.is_empty() => {
                meta.rendition_orientation = Some(val.to_ascii_lowercase());
            }
            "rendition:spread" if !val.is_empty() => {
                meta.rendition_spread = Some(val.to_ascii_lowercase());
            }
            "belongs-to-collection" if !val.is_empty() => {
                let id = child
                    .attribute("id")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                collections.push((id, val.to_owned()));
            }
            "collection-type" if !val.is_empty() => {
                if let Some(id) = refines {
                    collection_types.insert(id, val.to_ascii_lowercase());
                }
            }
            "group-position" if !val.is_empty() => {
                let norm = kt_metadata::normalize_series_index(val);
                if !norm.is_empty() {
                    if let Some(id) = refines {
                        group_positions.entry(id).or_insert(norm);
                    } else if unrefined_group_position.is_none() {
                        unrefined_group_position = Some(norm);
                    }
                }
            }
            _ => {}
        }
        // EPUB 2 / Calibre / Kindle legacy metadata tags
        let name_attr = child.attribute("name").unwrap_or("").trim();
        let content_attr = child.attribute("content").unwrap_or("").trim();
        if name_attr.eq_ignore_ascii_case("calibre:series")
            && !content_attr.is_empty()
            && calibre_series.is_none()
        {
            calibre_series = Some(content_attr.to_owned());
        }
        if name_attr.eq_ignore_ascii_case("calibre:series_index")
            && !content_attr.is_empty()
            && calibre_series_index.is_none()
        {
            let norm = kt_metadata::normalize_series_index(content_attr);
            if !norm.is_empty() {
                calibre_series_index = Some(norm);
            }
        }
        if (name_attr.eq_ignore_ascii_case("fixed-layout")
            && content_attr.eq_ignore_ascii_case("true"))
            || (name_attr.eq_ignore_ascii_case("book-type")
                && matches!(
                    content_attr.to_ascii_lowercase().as_str(),
                    "comic" | "children"
                ))
        {
            meta.is_fixed_layout = true;
        }
        if name_attr.eq_ignore_ascii_case("orientation-lock") && !content_attr.is_empty() {
            meta.rendition_orientation = Some(content_attr.to_ascii_lowercase());
        }
    }

    // Resolve series name & position: Calibre tags first, then EPUB 3 belongs-to-collection
    // (preferring collection-type="series" over "set" and pairing refines="#id" group-position).
    if let Some(ref c_series) = calibre_series {
        meta.series_name = Some(c_series.clone());
        meta.series_position = calibre_series_index.or_else(|| {
            collections
                .iter()
                .find(|(_, name)| name.eq_ignore_ascii_case(c_series))
                .and_then(|(id, _)| id.as_deref().and_then(|k| group_positions.get(k)).cloned())
                .or(unrefined_group_position)
                .or_else(|| {
                    collections.iter().find_map(|(id, _)| {
                        id.as_deref().and_then(|k| group_positions.get(k)).cloned()
                    })
                })
        });
    } else if !collections.is_empty() {
        let chosen = collections
            .iter()
            .find(|(id, _)| {
                id.as_deref()
                    .and_then(|k| collection_types.get(k))
                    .is_some_and(|t| t == "series")
            })
            .or_else(|| {
                collections.iter().find(|(id, _)| {
                    id.as_deref()
                        .and_then(|k| collection_types.get(k))
                        .is_none_or(|t| t != "set")
                })
            })
            .or_else(|| collections.first());
        if let Some((chosen_id, name)) = chosen {
            meta.series_name = Some(name.clone());
            meta.series_position = chosen_id
                .as_deref()
                .and_then(|k| group_positions.get(k))
                .cloned()
                .or(calibre_series_index)
                .or(unrefined_group_position)
                .or_else(|| {
                    (collections.len() == 1)
                        .then(|| {
                            collections
                                .first()
                                .and_then(|(id, _)| id.as_deref())
                                .and_then(|k| group_positions.get(k))
                                .cloned()
                        })
                        .flatten()
                });
        }
    } else {
        meta.series_position = calibre_series_index.or(unrefined_group_position);
    }

    for child in meta_node.children().filter(|n| n.is_element()) {
        let text = child.text().map(str::trim).unwrap_or("");
        if text.is_empty() {
            continue;
        }
        let id = child.attribute("id").map(str::trim);
        match child.tag_name().name() {
            "publisher" if meta.publisher.is_none() => {
                meta.publisher = Some(text.to_owned());
            }
            "description" if meta.description.is_none() => {
                let clean = strip_description_html(text);
                if !clean.is_empty() {
                    meta.description = Some(clean);
                }
            }
            "date" if meta.issue_date.is_none() => {
                meta.issue_date = Some(text.to_owned());
            }
            "title" => {
                if meta.title_pronunciation.is_none() {
                    let file_as = child
                        .attributes()
                        .find(|a| a.name() == "file-as")
                        .map(|a| a.value().trim().to_owned())
                        .or_else(|| id.and_then(|i| refined_file_as.get(i).cloned()));
                    if let Some(fa) = file_as
                        && !fa.is_empty()
                    {
                        meta.title_pronunciation = Some(fa);
                    }
                }
            }
            "creator" | "contributor" => {
                let role = child
                    .attributes()
                    .find(|a| a.name() == "role")
                    .map(|a| a.value().trim().to_ascii_lowercase())
                    .or_else(|| id.and_then(|i| refined_role.get(i).cloned()))
                    .unwrap_or_default();
                if matches!(role.as_str(), "ill" | "art" | "illustrator")
                    && meta.illustrator.is_none()
                {
                    meta.illustrator = Some(text.to_owned());
                } else if child.tag_name().name() == "creator"
                    && meta.author_pronunciation.is_none()
                {
                    let file_as = child
                        .attributes()
                        .find(|a| a.name() == "file-as")
                        .map(|a| a.value().trim().to_owned())
                        .or_else(|| id.and_then(|i| refined_file_as.get(i).cloned()));
                    if let Some(fa) = file_as
                        && !fa.is_empty()
                    {
                        meta.author_pronunciation = Some(fa);
                    }
                }
            }
            _ => {}
        }
    }
    meta
}
