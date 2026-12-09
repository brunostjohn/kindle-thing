use super::{
    cache::{CachedBookSource, CachedEpub},
    helpers::format_stem_title,
    html_inline::collect_plain_text,
    types::MAX_XML_ENTRY_BYTES,
};
use anyhow::{Context, Result, bail};
use kt_core::{
    dom_util::{dom_attr, parse_html_dom},
    text::{collapse_whitespace, percent_decode},
    zip_util::{read_zip_entry_bounded, resolve_zip_relative},
};
use kt_epub::fixed_epub::is_fixed_layout_epub_opf;
use markup5ever_rcdom::{Handle, NodeData};
use std::{collections::HashMap, fs::File, path::Path};

pub(super) fn open_epub_lazy(path: &Path, fallback_title: &str) -> Result<CachedBookSource> {
    let file =
        File::open(path).with_context(|| format!("Couldn't open EPUB {}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("Couldn't open EPUB ZIP archive.")?;

    let container_bytes =
        read_epub_entry_bounded(&mut archive, "META-INF/container.xml", MAX_XML_ENTRY_BYTES)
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

    let opf_bytes = read_epub_entry_bounded(&mut archive, &opf_path, MAX_XML_ENTRY_BYTES)
        .with_context(|| format!("Invalid EPUB: missing OPF file {opf_path}."))?;
    let opf_xml = String::from_utf8_lossy(&opf_bytes);
    let opf_doc = roxmltree::Document::parse(&opf_xml).context("Invalid EPUB OPF document.")?;

    let is_fixed_layout = is_fixed_layout_epub_opf(&opf_doc);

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
        .unwrap_or_else(|| fallback_title.to_owned());

    let cover_meta_id = opf_doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "meta")
        .find(|n| {
            n.attribute("name")
                .is_some_and(|v| v.eq_ignore_ascii_case("cover"))
        })
        .and_then(|n| n.attribute("content"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut manifest: HashMap<String, (String, String, String)> = HashMap::new();
    let mut nav_path: Option<String> = None;
    let mut fallback_ncx_path: Option<String> = None;
    let mut cover_zip_path: Option<String> = None;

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
            let resolved = resolve_epub_path(&opf_path, href);
            let media_type = item.attribute("media-type").unwrap_or("").trim().to_owned();
            let properties = item.attribute("properties").unwrap_or("").trim().to_owned();

            let is_cover_item = properties
                .split_whitespace()
                .any(|p| p.eq_ignore_ascii_case("cover-image"))
                || (cover_zip_path.is_none()
                    && cover_meta_id.as_deref() == Some(id)
                    && media_type.to_ascii_lowercase().starts_with("image/"));
            if is_cover_item {
                cover_zip_path = Some(resolved.clone());
            }

            if nav_path.is_none()
                && properties
                    .split_whitespace()
                    .any(|p| p.eq_ignore_ascii_case("nav"))
            {
                nav_path = Some(resolved.clone());
            }
            if fallback_ncx_path.is_none()
                && (media_type.eq_ignore_ascii_case("application/x-dtbncx+xml")
                    || resolved.to_ascii_lowercase().ends_with(".ncx"))
            {
                fallback_ncx_path = Some(resolved.clone());
            }

            manifest.insert(id.to_owned(), (resolved, media_type, properties));
        }
    }

    let spine_node = opf_doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "spine");
    let ncx_path = spine_node
        .and_then(|s| s.attribute("toc"))
        .and_then(|toc_id| manifest.get(toc_id.trim()))
        .map(|(p, _, _)| p.clone())
        .or(fallback_ncx_path);

    // Lazily parse TOC titles from nav or toc.ncx (tiny single XML file)
    let mut path_to_title: HashMap<String, String> = HashMap::new();
    if let Some(ref np) = nav_path
        && let Ok(bytes) = read_epub_entry_bounded(&mut archive, np, MAX_XML_ENTRY_BYTES)
    {
        collect_nav_titles(np, &String::from_utf8_lossy(&bytes), &mut path_to_title);
    }
    if path_to_title.is_empty()
        && let Some(ref ncx) = ncx_path
        && let Ok(bytes) = read_epub_entry_bounded(&mut archive, ncx, MAX_XML_ENTRY_BYTES)
    {
        collect_ncx_titles(ncx, &String::from_utf8_lossy(&bytes), &mut path_to_title);
    }

    let mut spine_paths = Vec::new();
    let mut spine_titles = Vec::new();
    if let Some(spine) = spine_node {
        for itemref in spine
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "itemref")
        {
            let Some(idref) = itemref.attribute("idref").map(str::trim) else {
                continue;
            };
            let Some((resolved, media_type, _)) = manifest.get(idref) else {
                continue;
            };
            let mt_lower = media_type.to_ascii_lowercase();
            if !mt_lower.contains("html") && !mt_lower.contains("xml") && !mt_lower.is_empty() {
                continue;
            }
            let norm = normalize_lookup_key(resolved);
            let title = path_to_title
                .get(&norm)
                .cloned()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| {
                    let stem = Path::new(resolved)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(format_stem_title)
                        .unwrap_or_default();
                    if stem.is_empty() {
                        format!("Section {}", spine_paths.len() + 1)
                    } else {
                        stem
                    }
                });
            spine_paths.push(resolved.clone());
            spine_titles.push(title);
        }
    }

    if spine_paths.is_empty() {
        bail!("No readable chapters found in that EPUB.");
    }

    Ok(CachedBookSource::Epub(CachedEpub {
        archive: Box::new(archive),
        spine_paths,
        spine_titles,
        cover_zip_path,
        is_fixed_layout,
        book_title,
        css_cache: HashMap::new(),
    }))
}

fn collect_nav_titles(nav_path: &str, nav_html: &str, out: &mut HashMap<String, String>) {
    let dom = parse_html_dom(nav_html);
    collect_nav_links(&dom.document, nav_path, out);
}

fn collect_nav_links(node: &Handle, base_path: &str, out: &mut HashMap<String, String>) {
    if let NodeData::Element { name, .. } = &node.data
        && name.local.as_ref().eq_ignore_ascii_case("a")
        && let Some(href) = dom_attr(node, "href")
    {
        let clean_href = href.split('#').next().unwrap_or("").trim();
        if !clean_href.is_empty() {
            let resolved = resolve_epub_path(base_path, clean_href);
            let title = collapse_whitespace(&collect_plain_text(node));
            if !title.is_empty() {
                out.entry(normalize_lookup_key(&resolved)).or_insert(title);
            }
        }
    }
    for child in node.children.borrow().iter() {
        collect_nav_links(child, base_path, out);
    }
}

fn collect_ncx_titles(ncx_path: &str, ncx_xml: &str, out: &mut HashMap<String, String>) {
    let Ok(doc) = roxmltree::Document::parse(ncx_xml) else {
        return;
    };
    for np in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "navPoint")
    {
        let label = np
            .children()
            .find(|c| c.is_element() && c.tag_name().name() == "navLabel")
            .and_then(|l| {
                l.children()
                    .find(|t| t.is_element() && t.tag_name().name() == "text")
            })
            .and_then(|t| t.text())
            .map(collapse_whitespace)
            .unwrap_or_default();
        let src = np
            .children()
            .find(|c| c.is_element() && c.tag_name().name() == "content")
            .and_then(|c| c.attribute("src"))
            .map(|s| s.split('#').next().unwrap_or("").trim())
            .unwrap_or("");
        if !label.is_empty() && !src.is_empty() {
            let resolved = resolve_epub_path(ncx_path, src);
            out.entry(normalize_lookup_key(&resolved)).or_insert(label);
        }
    }
}

pub(super) fn read_epub_entry_bounded(
    archive: &mut zip::ZipArchive<File>,
    path: &str,
    max_bytes: u64,
) -> Result<Vec<u8>> {
    let trimmed = path.trim_start_matches('/');
    if let Some(bytes) = read_zip_entry_bounded(archive, trimmed, max_bytes) {
        return Ok(bytes);
    }
    let lower_target = percent_decode(trimmed).to_ascii_lowercase();
    let matched = (0..archive.len()).find_map(|i| {
        let raw_name = archive.name_for_index(i)?.ok()?.into_owned();
        let trimmed_name = raw_name.trim_start_matches('/');
        (trimmed_name.eq_ignore_ascii_case(&lower_target)
            || percent_decode(trimmed_name).eq_ignore_ascii_case(&lower_target))
        .then_some(raw_name)
    });
    let Some(matched_name) = matched else {
        bail!("Missing archive entry {path}");
    };
    read_zip_entry_bounded(archive, &matched_name, max_bytes)
        .with_context(|| format!("Archive entry {path} exceeded size limit or couldn't be read"))
}

pub(super) fn resolve_epub_path(base_file: &str, rel: &str) -> String {
    let clean = rel.split('#').next().unwrap_or(rel).trim();
    if clean.starts_with('/') {
        resolve_zip_relative("", clean)
    } else {
        resolve_zip_relative(base_file, clean)
    }
}

fn normalize_lookup_key(path: &str) -> String {
    percent_decode(path.trim_start_matches('/')).to_ascii_lowercase()
}
