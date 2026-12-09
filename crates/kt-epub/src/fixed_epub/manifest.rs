use crate::epub_rich::{RichEpubMetadata, parse_opf_rich_metadata};
use anyhow::{Context, Result, bail};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use kt_core::{
    dom_util::{dom_attr, dom_text_collapsed},
    zip_util::{read_zip_entry, resolve_zip_relative},
};
use kt_kfx::kfx_comic::SpreadSide;
use markup5ever_rcdom::{NodeData, RcDom};
use rustc_hash::FxHashMap;
use std::{
    fs::File,
    io::{Cursor, Read},
};

pub(super) struct FixedEpubManifest {
    pub(super) rich_meta: RichEpubMetadata,
    pub(super) language: String,
    pub(super) direction: &'static str,
    pub(super) toc_by_doc_path: FxHashMap<String, String>,
    pub(super) spine_entries: Vec<(String, Option<SpreadSide>)>,
    pub(super) opf_subjects: Vec<String>,
    pub(super) opf_sort_title: Option<String>,
}

pub(super) fn parse_fixed_epub_manifest(
    archive: &mut zip::ZipArchive<File>,
) -> Result<FixedEpubManifest> {
    let mut container_xml = String::new();
    archive
        .by_name("META-INF/container.xml")
        .context("Invalid EPUB: missing META-INF/container.xml")?
        .read_to_string(&mut container_xml)?;
    let container_doc =
        roxmltree::Document::parse(&container_xml).context("Invalid EPUB container.xml")?;
    let opf_path = container_doc
        .descendants()
        .find(|n| n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))
        .ok_or_else(|| anyhow::anyhow!("Invalid EPUB: missing OPF rootfile path"))?
        .to_owned();

    let mut opf_xml = String::new();
    archive
        .by_name(&opf_path)
        .with_context(|| format!("Invalid EPUB: missing {opf_path}"))?
        .read_to_string(&mut opf_xml)?;
    let opf_doc = roxmltree::Document::parse(&opf_xml).context("Invalid EPUB OPF")?;
    let rich_meta = parse_opf_rich_metadata(&opf_doc);

    let language = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "language")
        .and_then(|n| n.text())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("en")
        .to_owned();

    let mut manifest_by_id: FxHashMap<String, String> = FxHashMap::default();
    let mut nav_zip_path: Option<String> = None;
    let mut ncx_zip_path: Option<String> = None;
    if let Some(manifest) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "manifest")
    {
        for item in manifest
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "item")
        {
            if let (Some(id), Some(href)) = (item.attribute("id"), item.attribute("href")) {
                let resolved = resolve_zip_relative(&opf_path, href);
                if nav_zip_path.is_none()
                    && item
                        .attribute("properties")
                        .is_some_and(|p| p.split_whitespace().any(|tok| tok == "nav"))
                {
                    nav_zip_path = Some(resolved.clone());
                }
                if ncx_zip_path.is_none()
                    && item.attribute("media-type") == Some("application/x-dtbncx+xml")
                {
                    ncx_zip_path = Some(resolved.clone());
                }
                manifest_by_id.insert(id.to_owned(), resolved);
            }
        }
    }

    // Parse EPUB3 `nav.xhtml` (or fallback EPUB2 `toc.ncx`) to attach chapter titles to spine pages
    // so Kindle builds a working `$389` Table of Contents instead of logging "Could not get table of contents".
    let mut toc_by_doc_path: FxHashMap<String, String> = FxHashMap::default();
    if let Some(ref nav_path) = nav_zip_path
        && let Some(nav_bytes) = read_zip_entry(archive, nav_path)
        && let Ok(nav_dom) = parse_document(RcDom::default(), ParseOpts::default())
            .from_utf8()
            .read_from(&mut Cursor::new(nav_bytes.as_slice()))
    {
        let mut stack = vec![(nav_dom.document.clone(), false)];
        while let Some((node, in_toc)) = stack.pop() {
            let mut next_in_toc = in_toc;
            if let NodeData::Element { name, attrs, .. } = &node.data {
                let tag = name.local.as_ref();
                if tag.eq_ignore_ascii_case("nav") {
                    let is_toc_nav = attrs.borrow().iter().any(|a| {
                        let local = a.name.local.as_ref();
                        (local.eq_ignore_ascii_case("epub:type")
                            || local.eq_ignore_ascii_case("type")
                            || local
                                .rsplit_once(':')
                                .is_some_and(|(_, tail)| tail.eq_ignore_ascii_case("type")))
                            && a.value
                                .split_whitespace()
                                .any(|tok| tok.eq_ignore_ascii_case("toc"))
                    });
                    if is_toc_nav {
                        next_in_toc = true;
                    }
                } else if in_toc
                    && tag.eq_ignore_ascii_case("a")
                    && let Some(href) = dom_attr(&node, "href")
                {
                    let target = resolve_zip_relative(nav_path, &href);
                    let label = dom_text_collapsed(&node);
                    if !label.is_empty() {
                        toc_by_doc_path.entry(target).or_insert(label);
                    }
                }
            }
            for ch in node.children.borrow().iter().rev() {
                stack.push((ch.clone(), next_in_toc));
            }
        }
    }
    if toc_by_doc_path.is_empty()
        && let Some(ref ncx_path) = ncx_zip_path
        && let Some(ncx_bytes) = read_zip_entry(archive, ncx_path)
        && let Ok(ncx_str) = std::str::from_utf8(&ncx_bytes)
        && let Ok(ncx_doc) = roxmltree::Document::parse(ncx_str)
    {
        for np in ncx_doc
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "navPoint")
        {
            let label = np
                .children()
                .find(|c| c.is_element() && c.tag_name().name() == "navLabel")
                .and_then(|nl| {
                    nl.descendants()
                        .find(|t| t.is_element() && t.tag_name().name() == "text")
                })
                .and_then(|t| t.text())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let src = np
                .children()
                .find(|c| c.is_element() && c.tag_name().name() == "content")
                .and_then(|c| c.attribute("src"));
            if let (Some(lbl), Some(href)) = (label, src) {
                let target = resolve_zip_relative(ncx_path, href);
                toc_by_doc_path
                    .entry(target)
                    .or_insert_with(|| lbl.to_owned());
            }
        }
    }

    let mut direction = "ltr";
    let mut spine_entries: Vec<(String, Option<SpreadSide>)> = Vec::new();
    if let Some(spine) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "spine")
    {
        if spine.attribute("page-progression-direction") == Some("rtl") {
            direction = "rtl";
        }
        for itemref in spine
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "itemref")
        {
            if let Some(idref) = itemref.attribute("idref")
                && let Some(path) = manifest_by_id.get(idref)
            {
                let props = itemref.attribute("properties").unwrap_or("");
                let side = if props.contains("page-spread-left") {
                    Some(SpreadSide::Left)
                } else if props.contains("page-spread-right") {
                    Some(SpreadSide::Right)
                } else if props.contains("page-spread-center") {
                    Some(SpreadSide::Center)
                } else {
                    None
                };
                spine_entries.push((path.clone(), side));
            }
        }
    }
    if spine_entries.is_empty() {
        bail!("Fixed-layout EPUB has no spine pages.");
    }

    let mut opf_subjects = Vec::new();
    let mut opf_sort_title = None;
    if let Some(meta_node) = opf_doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "metadata")
    {
        for child in meta_node.children().filter(|c| c.is_element()) {
            match child.tag_name().name() {
                "subject" => {
                    if let Some(s) = child.text().map(str::trim).filter(|s| !s.is_empty())
                        && !opf_subjects
                            .iter()
                            .any(|e: &String| e.eq_ignore_ascii_case(s))
                    {
                        opf_subjects.push(s.to_owned());
                    }
                }
                "meta"
                    if opf_sort_title.is_none()
                        && child.attribute("name").is_some_and(|n| {
                            n.trim().eq_ignore_ascii_case("calibre:title_sort")
                        }) =>
                {
                    opf_sort_title = child
                        .attribute("content")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                }
                _ => {}
            }
        }
    }

    Ok(FixedEpubManifest {
        rich_meta,
        language,
        direction,
        toc_by_doc_path,
        spine_entries,
        opf_subjects,
        opf_sort_title,
    })
}
