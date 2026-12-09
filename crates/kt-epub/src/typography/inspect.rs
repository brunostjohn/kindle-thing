use super::{
    excerpt::extract_excerpt_from_xhtml,
    toc_parse::{parse_epub2_ncx_toc, parse_epub3_nav_toc},
    types::{LiveBookExcerpt, TocEntry},
};
use anyhow::{Context as _, Result, bail};
use kt_core::{
    text::collapse_whitespace,
    zip_util::{read_zip_entry_bounded, resolve_zip_relative},
};
use std::{collections::HashMap, fs::File, path::Path};

// ============================================================================
// EPUB Table of Contents & Real Book Excerpt Inspector
// ============================================================================

pub(super) const MAX_TOC_ENTRIES: usize = 250;
const MAX_CONTAINER_XML_BYTES: u64 = 64 * 1024;
const MAX_OPF_OR_NAV_BYTES: u64 = 2 * 1024 * 1024;
const MAX_EXCERPT_DOC_BYTES: u64 = 512 * 1024;
const MAX_INSPECTED_SPINE_DOCS: usize = 5;

struct EpubManifestItem {
    resolved_path: String,
    media_type: String,
    properties: String,
}

fn read_epub_entry_bounded(
    archive: &mut zip::ZipArchive<File>,
    path: &str,
    max_bytes: u64,
) -> Option<Vec<u8>> {
    read_zip_entry_bounded(archive, path, max_bytes).or_else(|| {
        let trimmed = path.trim_start_matches('/');
        (trimmed != path)
            .then(|| read_zip_entry_bounded(archive, trimmed, max_bytes))
            .flatten()
    })
}

/// Inspect an EPUB archive to extract its Table of Contents (EPUB 3 `nav`, falling back to
/// EPUB 2 `toc.ncx`, falling back to spine items, capped at 250 entries) and a real opening
/// chapter excerpt for live typography preview rendering.
pub fn inspect_epub_toc_and_excerpt(
    path: &Path,
) -> Result<(Vec<TocEntry>, Option<LiveBookExcerpt>)> {
    let file =
        File::open(path).with_context(|| format!("Couldn't open EPUB {}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("Couldn't open EPUB ZIP archive.")?;

    let container_bytes = read_epub_entry_bounded(
        &mut archive,
        "META-INF/container.xml",
        MAX_CONTAINER_XML_BYTES,
    )
    .context("Invalid EPUB: missing META-INF/container.xml.")?;
    let container_xml = String::from_utf8_lossy(&container_bytes);
    let container_doc =
        roxmltree::Document::parse(&container_xml).context("Invalid EPUB container.xml.")?;
    let opf_path = container_doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("Invalid EPUB: missing OPF rootfile path.")?
        .to_owned();

    let opf_bytes = read_epub_entry_bounded(&mut archive, &opf_path, MAX_OPF_OR_NAV_BYTES)
        .with_context(|| format!("Invalid EPUB: missing OPF file {opf_path}."))?;
    let opf_xml = String::from_utf8_lossy(&opf_bytes);
    let opf_doc = roxmltree::Document::parse(&opf_xml).context("Invalid EPUB OPF document.")?;

    let book_title = opf_doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "metadata")
        .and_then(|meta| {
            meta.children()
                .filter(|n| n.is_element() && n.tag_name().name() == "title")
                .find_map(|t| {
                    let clean = collapse_whitespace(t.text().unwrap_or(""));
                    (!clean.is_empty()).then_some(clean)
                })
        })
        .unwrap_or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .map(format_spine_stem_title)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Untitled Book".to_owned())
        });

    let mut manifest: HashMap<String, EpubManifestItem> = HashMap::new();
    let mut nav_path: Option<String> = None;
    let mut fallback_ncx_path: Option<String> = None;
    if let Some(manifest_node) = opf_doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "manifest")
    {
        for item in manifest_node
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "item")
        {
            let Some(id) = item
                .attribute("id")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(href) = item
                .attribute("href")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let resolved_path = resolve_zip_relative(&opf_path, href);
            let media_type = item.attribute("media-type").unwrap_or("").trim().to_owned();
            let properties = item.attribute("properties").unwrap_or("").trim().to_owned();

            if nav_path.is_none()
                && properties
                    .split_whitespace()
                    .any(|p| p.eq_ignore_ascii_case("nav"))
            {
                nav_path = Some(resolved_path.clone());
            }
            if fallback_ncx_path.is_none()
                && (media_type.eq_ignore_ascii_case("application/x-dtbncx+xml")
                    || resolved_path.to_ascii_lowercase().ends_with(".ncx"))
            {
                fallback_ncx_path = Some(resolved_path.clone());
            }

            manifest.insert(
                id.to_owned(),
                EpubManifestItem {
                    resolved_path,
                    media_type,
                    properties,
                },
            );
        }
    }

    let spine_node = opf_doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "spine");
    let ncx_path = spine_node
        .and_then(|s| s.attribute("toc"))
        .and_then(|toc_id| manifest.get(toc_id.trim()))
        .map(|item| item.resolved_path.clone())
        .or(fallback_ncx_path);

    let mut spine_paths: Vec<String> = Vec::new();
    if let Some(spine) = spine_node {
        for itemref in spine
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "itemref")
        {
            if let Some(idref) = itemref.attribute("idref").map(str::trim)
                && let Some(item) = manifest.get(idref)
                && is_html_manifest_item(item)
            {
                spine_paths.push(item.resolved_path.clone());
            }
        }
    }

    // 1. Extract Table of Contents: EPUB 3 nav -> EPUB 2 toc.ncx -> spine fallback
    let mut toc: Vec<TocEntry> = Vec::new();
    if let Some(ref np) = nav_path
        && let Some(bytes) = read_epub_entry_bounded(&mut archive, np, MAX_OPF_OR_NAV_BYTES)
    {
        toc = parse_epub3_nav_toc(&bytes, np);
    }
    if toc.is_empty()
        && let Some(ref ncx) = ncx_path
        && let Some(bytes) = read_epub_entry_bounded(&mut archive, ncx, MAX_OPF_OR_NAV_BYTES)
    {
        toc = parse_epub2_ncx_toc(&bytes, ncx);
    }
    if toc.is_empty() {
        for (idx, sp) in spine_paths.iter().take(MAX_TOC_ENTRIES).enumerate() {
            let title = format_spine_path_title(sp, idx + 1);
            toc.push(TocEntry {
                title,
                href: sp.clone(),
                depth: 0,
            });
        }
    }
    if toc.len() > MAX_TOC_ENTRIES {
        toc.truncate(MAX_TOC_ENTRIES);
    }

    // 2. Extract Real Book Excerpt from first substantive content spine item (up to first 5)
    let mut toc_title_by_doc: HashMap<String, String> = HashMap::new();
    for entry in &toc {
        let base_doc = entry.href.split('#').next().unwrap_or(&entry.href);
        if !base_doc.is_empty() {
            toc_title_by_doc
                .entry(base_doc.to_owned())
                .or_insert_with(|| entry.title.clone());
        }
    }

    let mut excerpt: Option<LiveBookExcerpt> = None;
    for sp in spine_paths
        .iter()
        .filter(|p| Some(p.as_str()) != nav_path.as_deref())
        .take(MAX_INSPECTED_SPINE_DOCS)
    {
        let Some(bytes) = read_epub_entry_bounded(&mut archive, sp, MAX_EXCERPT_DOC_BYTES) else {
            continue;
        };
        if let Some(mut extracted) = extract_excerpt_from_xhtml(&bytes, &book_title) {
            if extracted.chapter_title.is_empty() {
                extracted.chapter_title = toc_title_by_doc
                    .get(sp)
                    .cloned()
                    .unwrap_or_else(|| "Chapter 1".to_owned());
            }
            excerpt = Some(extracted);
            break;
        }
    }

    if toc.is_empty() && spine_paths.is_empty() {
        bail!("EPUB archive contains no spine documents.");
    }

    Ok((toc, excerpt))
}

fn is_html_manifest_item(item: &EpubManifestItem) -> bool {
    let mt = item.media_type.to_ascii_lowercase();
    if mt.contains("xhtml") || mt.contains("html") {
        return true;
    }
    if !item.properties.is_empty() && mt.is_empty() {
        return true;
    }
    let lower = item.resolved_path.to_ascii_lowercase();
    lower.ends_with(".xhtml")
        || lower.ends_with(".html")
        || lower.ends_with(".htm")
        || lower.ends_with(".xml")
}

fn format_spine_stem_title(stem: &str) -> String {
    let cleaned = stem.replace(['_', '-'], " ");
    let collapsed = collapse_whitespace(&cleaned);
    if collapsed.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(collapsed.len());
    for (idx, word) in collapsed.split_whitespace().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            for up in first.to_uppercase() {
                out.push(up);
            }
            out.push_str(chars.as_str());
        }
    }
    out
}

fn format_spine_path_title(path: &str, index: usize) -> String {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    let stem = file_name.rsplit_once('.').map_or(file_name, |(s, _)| s);
    let formatted = format_spine_stem_title(stem);
    if formatted.is_empty() {
        format!("Section {index}")
    } else {
        formatted
    }
}
