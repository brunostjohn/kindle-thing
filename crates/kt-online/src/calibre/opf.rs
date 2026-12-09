//! Calibre `metadata.opf` XML parsing and Dublin Core / EPUB 3 identifier extraction.

use super::html::{is_block_html_tag, strip_html_to_plain_text};
use kt_core::text::collapse_whitespace;
use kt_metadata::{normalize_asin, normalize_isbn};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(super) struct ParsedOpfFields {
    pub title: Option<String>,
    pub authors: Vec<String>,
    pub series: Option<String>,
    pub series_index: Option<String>,
    pub isbn: Option<String>,
    pub asin: Option<String>,
    pub tags: Vec<String>,
    pub rating: Option<u8>,
    pub publisher: Option<String>,
    pub description: Option<String>,
    pub language: Option<String>,
    pub sort_title: Option<String>,
    pub guide_cover_href: Option<String>,
}

pub(super) fn parse_opf_document(doc: &roxmltree::Document<'_>) -> ParsedOpfFields {
    let mut out = ParsedOpfFields::default();

    let Some(meta_node) = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "metadata")
    else {
        return out;
    };

    // First pass over <meta> elements: collect Calibre tags and EPUB 3 refines/collections.
    let mut calibre_series: Option<String> = None;
    let mut calibre_series_index: Option<String> = None;
    let mut refined_roles: HashMap<String, String> = HashMap::new();
    let mut collections: Vec<(Option<String>, String)> = Vec::new();
    let mut collection_types: HashMap<String, String> = HashMap::new();
    let mut group_positions: HashMap<String, String> = HashMap::new();
    let mut unrefined_group_position: Option<String> = None;

    for child in meta_node.children().filter(|n| n.is_element()) {
        if child.tag_name().name() != "meta" {
            continue;
        }

        // OPF 2 / Calibre `<meta name="..." content="..."/>`
        let name_attr = child.attribute("name").unwrap_or("").trim();
        let content_attr = child.attribute("content").unwrap_or("").trim();
        if !name_attr.is_empty() && !content_attr.is_empty() {
            if name_attr.eq_ignore_ascii_case("calibre:series") && calibre_series.is_none() {
                calibre_series = Some(content_attr.to_owned());
            } else if name_attr.eq_ignore_ascii_case("calibre:series_index")
                && calibre_series_index.is_none()
            {
                calibre_series_index = normalize_series_index(content_attr);
            } else if name_attr.eq_ignore_ascii_case("calibre:rating") && out.rating.is_none() {
                out.rating = parse_calibre_rating(content_attr);
            } else if name_attr.eq_ignore_ascii_case("calibre:title_sort")
                && out.sort_title.is_none()
            {
                out.sort_title = Some(content_attr.to_owned());
            }
        }

        // EPUB 3 `<meta property="..." [refines="#id"]>value</meta>`
        let prop = child.attribute("property").unwrap_or("").trim();
        let refines = child
            .attribute("refines")
            .map(|r| r.trim().trim_start_matches('#').to_owned())
            .filter(|r| !r.is_empty());
        let text_val = collect_element_text(child);
        let val = text_val.trim();
        if prop.is_empty() || val.is_empty() {
            continue;
        }

        match prop {
            "role" => {
                if let Some(id) = refines {
                    refined_roles.insert(id, val.to_ascii_lowercase());
                }
            }
            "belongs-to-collection" => {
                let id = child
                    .attribute("id")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                collections.push((id, val.to_owned()));
            }
            "collection-type" => {
                if let Some(id) = refines {
                    collection_types.insert(id, val.to_ascii_lowercase());
                }
            }
            "group-position" => {
                if let Some(norm) = normalize_series_index(val) {
                    if let Some(id) = refines {
                        group_positions.entry(id).or_insert(norm);
                    } else if unrefined_group_position.is_none() {
                        unrefined_group_position = Some(norm);
                    }
                }
            }
            _ => {}
        }
    }

    // Resolve series & series_index: Calibre tags first, EPUB 3 fallback second.
    if let Some(ref c_series) = calibre_series {
        out.series = Some(c_series.clone());
        out.series_index = calibre_series_index.or_else(|| {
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
            out.series = Some(name.clone());
            out.series_index = chosen_id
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
        out.series_index = calibre_series_index.or(unrefined_group_position);
    }

    // Second pass over Dublin Core metadata elements.
    let mut all_creators: Vec<(String, Option<String>)> = Vec::new();
    let mut seen_tags: HashSet<String> = HashSet::new();
    let mut asin_rank = 0u8;
    let mut isbn_explicit = false;

    for child in meta_node.children().filter(|n| n.is_element()) {
        let raw_text = collect_element_text(child);
        let text = raw_text.trim();
        if text.is_empty() {
            continue;
        }
        match child.tag_name().name() {
            "title" if out.title.is_none() => {
                let clean = collapse_whitespace(text);
                if !clean.is_empty() {
                    out.title = Some(clean);
                }
            }
            "creator" => {
                let clean = collapse_whitespace(text);
                if !clean.is_empty() {
                    let attr_role = child
                        .attributes()
                        .find(|a| a.name() == "role")
                        .map(|a| a.value().trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty());
                    let role = attr_role.or_else(|| {
                        child
                            .attribute("id")
                            .map(str::trim)
                            .and_then(|id| refined_roles.get(id))
                            .cloned()
                    });
                    all_creators.push((clean, role));
                }
            }
            "publisher" if out.publisher.is_none() => {
                let clean = collapse_whitespace(text);
                if !clean.is_empty() {
                    out.publisher = Some(clean);
                }
            }
            "description" if out.description.is_none() => {
                let clean = strip_html_to_plain_text(text);
                if !clean.is_empty() {
                    out.description = Some(clean);
                }
            }
            "language" if out.language.is_none() => {
                let clean = text.to_ascii_lowercase();
                if !clean.is_empty() {
                    out.language = Some(clean);
                }
            }
            "subject" => {
                let clean = collapse_whitespace(text);
                if !clean.is_empty() && seen_tags.insert(clean.to_lowercase()) {
                    out.tags.push(clean);
                }
            }
            "identifier" => {
                extract_identifier(
                    child,
                    text,
                    &mut out.isbn,
                    &mut isbn_explicit,
                    &mut out.asin,
                    &mut asin_rank,
                );
            }
            _ => {}
        }
    }

    // Prefer creators with role `aut` or unspecified role; fall back to all creators if none match.
    let mut seen_authors: HashSet<String> = HashSet::new();
    let has_primary_author = all_creators
        .iter()
        .any(|(_, role)| role.as_deref().is_none_or(|r| r == "aut"));
    for (name, role) in all_creators {
        if has_primary_author && role.as_deref().is_some_and(|r| r != "aut") {
            continue;
        }
        if seen_authors.insert(name.to_lowercase()) {
            out.authors.push(name);
        }
    }

    // Optional `<guide><reference type="cover" href="..."/></guide>` fallback.
    if let Some(guide) = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "guide")
    {
        for child in guide.children().filter(|n| n.is_element()) {
            if child.tag_name().name() == "reference"
                && child
                    .attribute("type")
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case("cover"))
                && let Some(href) = child
                    .attribute("href")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                out.guide_cover_href = Some(href.to_owned());
                break;
            }
        }
    }

    out
}

fn extract_identifier(
    node: roxmltree::Node<'_, '_>,
    raw_id: &str,
    isbn: &mut Option<String>,
    isbn_explicit: &mut bool,
    asin: &mut Option<String>,
    asin_rank: &mut u8,
) {
    let scheme = node
        .attributes()
        .find(|a| a.name() == "scheme")
        .map(|a| a.value().trim().to_ascii_lowercase())
        .unwrap_or_default();
    let id_attr = node
        .attribute("id")
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let raw_lower = raw_id.to_ascii_lowercase();

    // ASIN classification
    let candidate_asin_rank = if scheme == "mobi-asin" || raw_lower.starts_with("mobi-asin:") {
        3
    } else if scheme.contains("asin")
        || scheme.contains("amazon")
        || id_attr.contains("asin")
        || id_attr.contains("amazon")
        || raw_lower.starts_with("amazon:")
        || raw_lower.starts_with("asin:")
        || raw_lower.starts_with("urn:asin:")
        || raw_lower.starts_with("kindle:")
    {
        2
    } else if scheme.is_empty() || scheme == "uri" || scheme == "url" {
        1
    } else {
        0
    };

    if candidate_asin_rank > 0
        && let Some(found_asin) = normalize_asin(raw_id)
        && (asin.is_none() || candidate_asin_rank > *asin_rank)
    {
        *asin = Some(found_asin);
        *asin_rank = candidate_asin_rank;
    }

    // ISBN classification (avoid mistaking numeric Goodreads/Calibre/Google IDs for ISBN-10)
    let explicit_isbn = scheme.contains("isbn")
        || id_attr.contains("isbn")
        || raw_lower.starts_with("urn:isbn:")
        || raw_lower.starts_with("isbn");
    let allow_isbn = explicit_isbn || scheme.is_empty();

    if allow_isbn && let Some(found_isbn) = normalize_isbn(raw_id) {
        let should_replace = match isbn.as_deref() {
            None => true,
            Some(existing) => {
                (existing.len() == 10 && found_isbn.len() == 13)
                    || (existing.len() == found_isbn.len() && explicit_isbn && !*isbn_explicit)
            }
        };
        if should_replace {
            *isbn = Some(found_isbn);
            *isbn_explicit = explicit_isbn;
        }
    }
}

fn collect_element_text(node: roxmltree::Node<'_, '_>) -> String {
    let mut out = String::new();
    for desc in node.descendants() {
        if desc.is_text()
            && let Some(t) = desc.text()
        {
            out.push_str(t);
        } else if desc.is_element()
            && desc != node
            && is_block_html_tag(&desc.tag_name().name().to_ascii_lowercase())
            && !out.is_empty()
            && !out.ends_with(' ')
        {
            out.push(' ');
        }
    }
    out
}

pub(super) fn parse_calibre_rating(raw: &str) -> Option<u8> {
    let value = raw.trim().parse::<f64>().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let clamped = value.clamp(0.0, 10.0);
    Some(((clamped / 2.0).round() as u8).min(5))
}

fn normalize_series_index(raw: &str) -> Option<String> {
    let norm = kt_metadata::normalize_series_index(raw);
    (!norm.is_empty()).then_some(norm)
}
