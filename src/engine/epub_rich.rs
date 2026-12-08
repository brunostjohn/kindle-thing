use crate::engine::books::{percent_decode, resolve_zip_relative};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use rustc_hash::{FxHashMap, FxHashSet};
use std::{
    fs::File,
    io::{Cursor, Read},
};

const MAX_EMBEDDED_FONT_BYTES: usize = 16 * 1024 * 1024;

// ============================================================================
// Zero-Alloc ASCII Case-Insensitive Helpers
// ============================================================================

#[inline]
pub(crate) fn find_ascii_ignore_case(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let n = needle.len();
    if n == 0 {
        return Some(0);
    }
    if haystack.len() < n {
        return None;
    }
    let first = needle[0];
    let first_upper = first.to_ascii_uppercase();
    let last_start = haystack.len() - n;
    let mut i = 0;
    if first == first_upper {
        while i <= last_start {
            let rel = haystack[i..=last_start].iter().position(|&b| b == first)?;
            let pos = i + rel;
            if haystack[pos..pos + n].eq_ignore_ascii_case(needle) {
                return Some(pos);
            }
            i = pos + 1;
        }
        return None;
    }
    while i <= last_start {
        if (haystack[i] == first || haystack[i] == first_upper)
            && haystack[i..i + n].eq_ignore_ascii_case(needle)
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[inline]
pub(crate) fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    find_ascii_ignore_case(haystack.as_bytes(), needle.as_bytes()).is_some()
}

#[inline]
pub(crate) fn starts_with_ascii_ignore_case(haystack: &str, prefix: &str) -> bool {
    let hb = haystack.as_bytes();
    let pb = prefix.as_bytes();
    hb.len() >= pb.len() && hb[..pb.len()].eq_ignore_ascii_case(pb)
}

#[inline]
pub(crate) fn ends_with_ascii_ignore_case(haystack: &str, suffix: &str) -> bool {
    let hb = haystack.as_bytes();
    let sb = suffix.as_bytes();
    hb.len() >= sb.len() && hb[hb.len() - sb.len()..].eq_ignore_ascii_case(sb)
}

#[inline]
pub(crate) fn strip_suffix_ascii_ignore_case<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    if ends_with_ascii_ignore_case(s, suffix) {
        Some(&s[..s.len() - suffix.len()])
    } else {
        None
    }
}

#[inline]
pub(crate) fn strip_important(val: &str) -> &str {
    if let Some(pos) = find_ascii_ignore_case(val.as_bytes(), b"!important") {
        val[..pos].trim()
    } else {
        val.trim()
    }
}

#[inline]
pub(crate) fn with_ascii_lower<R>(s: &str, f: impl FnOnce(&str) -> R) -> R {
    if !s.bytes().any(|b| b.is_ascii_uppercase()) {
        return f(s);
    }
    if s.len() <= 64 {
        let mut buf = [0u8; 64];
        for (dst, &src) in buf[..s.len()].iter_mut().zip(s.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        if let Ok(lower) = std::str::from_utf8(&buf[..s.len()]) {
            return f(lower);
        }
    }
    let owned = s.to_ascii_lowercase();
    f(&owned)
}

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

fn strip_html_tags(raw: &str) -> String {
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
    out.split_whitespace().collect::<Vec<_>>().join(" ")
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
                let norm = crate::engine::metadata::normalize_series_index(val);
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
            let norm = crate::engine::metadata::normalize_series_index(content_attr);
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
                let clean = strip_html_tags(text);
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

// ============================================================================
// 2. Real Page Numbers (page-list), Landmarks, LOI & LOT
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavLinkEntry {
    pub label: String,
    pub href: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LandmarkKind {
    Cover,
    Toc,
    StartOfContent,
    TitlePage,
    Acknowledgements,
    Preface,
    ListOfIllustrations,
    ListOfTables,
    Glossary,
    FrontMatter,
    BodyMatter,
    BackMatter,
    EndOfContent,
}

impl LandmarkKind {
    pub const fn kfx_symbol(self) -> Option<u32> {
        match self {
            Self::Cover => Some(233),
            Self::Toc => Some(212),
            Self::StartOfContent => Some(396),
            Self::Acknowledgements => Some(398),
            Self::ListOfIllustrations => Some(400),
            Self::ListOfTables => Some(401),
            // Per Amazon KP3 3.107.0, other EPUB landmarks (titlepage, preface, backmatter, etc.)
            // appear in `$236 landmarks` as labeled nav units without `$238`; `$408` is not a valid
            // KFX landmark symbol (`kfxlib` rejects it and Kindle mis-highlights End in the TOC).
            Self::TitlePage
            | Self::Preface
            | Self::Glossary
            | Self::FrontMatter
            | Self::BodyMatter
            | Self::BackMatter
            | Self::EndOfContent => None,
        }
    }

    pub fn from_epub_type(raw: &str) -> Option<Self> {
        for tok in raw.split_whitespace() {
            let t = tok.to_ascii_lowercase();
            let kind = match t.as_str() {
                "cover" | "cover-page" => Some(Self::Cover),
                "toc" => Some(Self::Toc),
                "bodymatter" | "text" | "start" => Some(Self::StartOfContent),
                "body" => Some(Self::BodyMatter),
                "titlepage" | "title-page" | "halftitlepage" => Some(Self::TitlePage),
                "acknowledgments" | "acknowledgements" => Some(Self::Acknowledgements),
                "preface" | "foreword" | "introduction" => Some(Self::Preface),
                "loi" => Some(Self::ListOfIllustrations),
                "lot" => Some(Self::ListOfTables),
                "glossary" => Some(Self::Glossary),
                "frontmatter" => Some(Self::FrontMatter),
                "backmatter" | "appendix" | "afterword" | "bibliography" | "index" => {
                    Some(Self::BackMatter)
                }
                _ => None,
            };
            if kind.is_some() {
                return kind;
            }
        }
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LandmarkEntry {
    pub kind: LandmarkKind,
    pub label: String,
    pub href: String,
}

fn read_zip_bytes(archive: &mut zip::ZipArchive<File>, path: &str) -> Option<Vec<u8>> {
    if let Ok(mut f) = archive.by_name(path) {
        let mut buf = Vec::with_capacity(f.size().min(64 * 1024 * 1024) as usize);
        if f.read_to_end(&mut buf).is_ok() {
            return Some(buf);
        }
    }
    if path.contains('%') {
        let decoded = percent_decode(path);
        if decoded != path
            && let Ok(mut f) = archive.by_name(&decoded)
        {
            let mut buf = Vec::with_capacity(f.size().min(64 * 1024 * 1024) as usize);
            if f.read_to_end(&mut buf).is_ok() {
                return Some(buf);
            }
        }
    }
    None
}

fn resolve_nav_href(base_doc: &str, href: &str) -> String {
    let trimmed = href.trim();
    if let Some(frag) = trimmed.strip_prefix('#') {
        return format!("{base_doc}#{frag}");
    }
    let (p, f) = match trimmed.split_once('#') {
        Some((p, f)) if !f.is_empty() => (p, Some(f)),
        Some((p, _)) => (p, None),
        None => (trimmed, None),
    };
    let resolved = resolve_zip_relative(base_doc, p);
    match f {
        Some(frag) => format!("{resolved}#{frag}"),
        None => resolved,
    }
}

#[cfg(test)]
fn dom_tag(node: &Handle) -> Option<String> {
    if let NodeData::Element { name, .. } = &node.data {
        Some(name.local.as_ref().to_ascii_lowercase())
    } else {
        None
    }
}

fn dom_text(root: &Handle, out: &mut String) {
    let mut stack = vec![root.clone()];
    while let Some(node) = stack.pop() {
        match &node.data {
            NodeData::Text { contents } => out.push_str(&contents.borrow()),
            NodeData::Element { .. } | NodeData::Document => {
                for ch in node.children.borrow().iter().rev() {
                    stack.push(ch.clone());
                }
            }
            _ => {}
        }
    }
}

fn find_nav_by_type(root: &Handle, target_type: &str) -> Option<Handle> {
    let mut stack = vec![root.clone()];
    while let Some(node) = stack.pop() {
        if let NodeData::Element { name, attrs, .. } = &node.data
            && name.local.as_ref().eq_ignore_ascii_case("nav")
        {
            let attrs_ref = attrs.borrow();
            let mut epub_ty: Option<&str> = None;
            let mut ty: Option<&str> = None;
            let mut role: Option<&str> = None;
            for a in attrs_ref.iter() {
                let local = a.name.local.as_ref();
                if epub_ty.is_none() && local.eq_ignore_ascii_case("epub:type") {
                    epub_ty = Some(&a.value);
                } else if ty.is_none() && local.eq_ignore_ascii_case("type") {
                    ty = Some(&a.value);
                } else if role.is_none() && local.eq_ignore_ascii_case("role") {
                    role = Some(&a.value);
                }
            }
            if let Some(raw_ty) = epub_ty.or(ty).or(role)
                && raw_ty.split_whitespace().any(|t| {
                    t.eq_ignore_ascii_case(target_type)
                        || (t.len() == target_type.len() + 4
                            && t.as_bytes()[..4].eq_ignore_ascii_case(b"doc-")
                            && t[4..].eq_ignore_ascii_case(target_type))
                })
            {
                drop(attrs_ref);
                return Some(node);
            }
        }
        for ch in node.children.borrow().iter().rev() {
            stack.push(ch.clone());
        }
    }
    None
}

fn collect_nav_anchors(
    root: &Handle,
    base_doc: &str,
    out: &mut Vec<(String, String, Option<String>)>,
) {
    let mut stack = vec![root.clone()];
    while let Some(node) = stack.pop() {
        if let NodeData::Element { name, attrs, .. } = &node.data
            && name.local.as_ref().eq_ignore_ascii_case("a")
        {
            let (href_opt, epub_type_opt) = {
                let attrs_ref = attrs.borrow();
                let mut href: Option<&str> = None;
                let mut epub_ty: Option<&str> = None;
                let mut ty: Option<&str> = None;
                for a in attrs_ref.iter() {
                    let local = a.name.local.as_ref();
                    if href.is_none() && local.eq_ignore_ascii_case("href") {
                        href = Some(&a.value);
                    } else if epub_ty.is_none() && local.eq_ignore_ascii_case("epub:type") {
                        epub_ty = Some(&a.value);
                    } else if ty.is_none() && local.eq_ignore_ascii_case("type") {
                        ty = Some(&a.value);
                    }
                }
                (
                    href.filter(|h| !h.trim().is_empty()).map(str::to_owned),
                    epub_ty.or(ty).map(str::to_owned),
                )
            };
            if let Some(href) = href_opt {
                let mut label = String::new();
                dom_text(&node, &mut label);
                let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
                if !label.is_empty() {
                    out.push((label, resolve_nav_href(base_doc, &href), epub_type_opt));
                }
                continue;
            }
        }
        for ch in node.children.borrow().iter().rev() {
            stack.push(ch.clone());
        }
    }
}

pub(crate) fn parse_nav_list_entries_from_dom(
    doc: &Handle,
    nav_path: &str,
    nav_epub_type: &str,
) -> Vec<NavLinkEntry> {
    let Some(nav) = find_nav_by_type(doc, nav_epub_type) else {
        return Vec::new();
    };
    let mut raw = Vec::new();
    collect_nav_anchors(&nav, nav_path, &mut raw);
    raw.into_iter()
        .map(|(label, href, _)| NavLinkEntry { label, href })
        .collect()
}

pub(crate) fn parse_page_list_from_ncx_doc(
    ncx_doc: &roxmltree::Document<'_>,
    ncx_path: &str,
) -> Vec<NavLinkEntry> {
    let Some(pl) = ncx_doc
        .descendants()
        .find(|n| n.tag_name().name() == "pageList")
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for pt in pl
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "pageTarget")
    {
        let label = pt
            .descendants()
            .find(|n| n.tag_name().name() == "text")
            .and_then(|t| t.text())
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        let src = pt
            .children()
            .find(|n| n.tag_name().name() == "content")
            .and_then(|c| c.attribute("src"))
            .map(|s| resolve_nav_href(ncx_path, s))
            .unwrap_or_default();
        if !label.is_empty() && !src.is_empty() {
            out.push(NavLinkEntry { label, href: src });
        }
    }
    out
}

pub(crate) fn parse_landmarks_from_dom(
    nav_dom: Option<(&Handle, &str)>,
    opf_doc: &roxmltree::Document<'_>,
    opf_path: &str,
) -> Vec<LandmarkEntry> {
    let mut entries: Vec<LandmarkEntry> = Vec::new();
    let mut seen_kinds = FxHashSet::default();

    if let Some((doc, path)) = nav_dom
        && let Some(nav) = find_nav_by_type(doc, "landmarks")
    {
        let mut raw = Vec::new();
        collect_nav_anchors(&nav, path, &mut raw);
        for (label, href, epub_type) in raw {
            if let Some(ty) = epub_type
                && let Some(kind) = LandmarkKind::from_epub_type(&ty)
                && seen_kinds.insert(kind)
            {
                entries.push(LandmarkEntry { kind, label, href });
            }
        }
    }

    // Merge EPUB 2 OPF <guide> references for any landmark types not yet covered
    if let Some(guide) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "guide")
    {
        for reference in guide
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "reference")
        {
            let Some(ty) = reference.attribute("type") else {
                continue;
            };
            let Some(href) = reference.attribute("href").filter(|s| !s.trim().is_empty()) else {
                continue;
            };
            if let Some(kind) = LandmarkKind::from_epub_type(ty)
                && seen_kinds.insert(kind)
            {
                let label = reference
                    .attribute("title")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(ty)
                    .to_owned();
                entries.push(LandmarkEntry {
                    kind,
                    label,
                    href: resolve_nav_href(opf_path, href),
                });
            }
        }
    }

    entries
}

/// Parse EPUB 3 `<nav epub:type="page-list">` or EPUB 2 NCX `<pageList>`.
#[allow(dead_code)]
pub fn parse_page_list(
    archive: &mut zip::ZipArchive<File>,
    nav_path: Option<&str>,
    ncx_path: Option<&str>,
) -> Vec<NavLinkEntry> {
    if let Some(path) = nav_path {
        let entries = parse_nav_list_entries(archive, Some(path), "page-list");
        if !entries.is_empty() {
            return entries;
        }
    }
    if let Some(path) = ncx_path
        && let Some(bytes) = read_zip_bytes(archive, path)
    {
        let xml = String::from_utf8_lossy(&bytes);
        if let Ok(doc) = roxmltree::Document::parse(&xml) {
            let out = parse_page_list_from_ncx_doc(&doc, path);
            if !out.is_empty() {
                return out;
            }
        }
    }
    Vec::new()
}

/// Parse EPUB 3 `<nav epub:type="loi">`, `<nav epub:type="lot">`, `<nav epub:type="page-list">`, etc.
#[allow(dead_code)]
pub fn parse_nav_list_entries(
    archive: &mut zip::ZipArchive<File>,
    nav_path: Option<&str>,
    nav_epub_type: &str,
) -> Vec<NavLinkEntry> {
    let Some(path) = nav_path else {
        return Vec::new();
    };
    let Some(bytes) = read_zip_bytes(archive, path) else {
        return Vec::new();
    };
    let Ok(dom) = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(bytes.as_slice()))
    else {
        return Vec::new();
    };
    parse_nav_list_entries_from_dom(&dom.document, path, nav_epub_type)
}

/// Parse EPUB 3 `<nav epub:type="landmarks">` and merge with EPUB 2 OPF `<guide>`.
#[allow(dead_code)]
pub fn parse_landmarks(
    archive: &mut zip::ZipArchive<File>,
    nav_path: Option<&str>,
    opf_doc: &roxmltree::Document<'_>,
    opf_path: &str,
) -> Vec<LandmarkEntry> {
    let nav_dom = nav_path.and_then(|path| {
        let bytes = read_zip_bytes(archive, path)?;
        let dom = parse_document(RcDom::default(), ParseOpts::default())
            .from_utf8()
            .read_from(&mut Cursor::new(bytes.as_slice()))
            .ok()?;
        Some((dom, path))
    });
    let nav_ref = nav_dom.as_ref().map(|(d, p)| (&d.document, *p));
    parse_landmarks_from_dom(nav_ref, opf_doc, opf_path)
}

/// Automatically infer the Start Reading Location (`srl` / Chapter 1) when an EPUB has no
/// explicit `bodymatter` / `text` landmark.
pub fn infer_start_of_content_doc(spine_files: &[String]) -> Option<String> {
    const FRONT_MATTER_HINTS: &[&str] = &[
        "cover",
        "title",
        "halftitle",
        "copyright",
        "copy",
        "colophon",
        "dedication",
        "toc",
        "nav",
        "contents",
        "front",
        "epigraph",
        "acknow",
        "blurb",
        "praise",
        "about",
    ];
    for doc in spine_files {
        let lower = doc.rsplit('/').next().unwrap_or(doc).to_ascii_lowercase();
        if !FRONT_MATTER_HINTS.iter().any(|h| lower.contains(h)) {
            return Some(doc.clone());
        }
    }
    spine_files.first().cloned()
}

// ============================================================================
// 3. Embedded Publisher Fonts (@font-face -> $262 font + $418 bcRawFont)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontFaceSpec {
    pub family: String,
    pub italic: bool,
    pub bold: bool,
    pub zip_path: String,
}

#[derive(Clone, Debug)]
pub struct EmbeddedFont {
    pub family: String,
    pub italic: bool,
    pub bold: bool,
    pub kfx_location: String,
    pub bytes: Vec<u8>,
}

pub fn extract_font_face_declarations(css: &str, css_path: &str) -> Vec<FontFaceSpec> {
    let mut specs = Vec::new();
    let css_bytes = css.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel) = find_ascii_ignore_case(&css_bytes[search_from..], b"@font-face") {
        let at_pos = search_from + rel;
        let Some(open_rel) = css[at_pos..].find('{') else {
            break;
        };
        let body_start = at_pos + open_rel + 1;
        let Some(close_rel) = css[body_start..].find('}') else {
            break;
        };
        let body = &css[body_start..body_start + close_rel];
        search_from = body_start + close_rel + 1;

        let mut family = String::new();
        let mut italic = false;
        let mut bold = false;
        let mut url_href = String::new();
        for decl in body.split(';') {
            let Some((k, v)) = decl.split_once(':') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("font-family") {
                family = val
                    .trim_matches(|c| c == '"' || c == '\'' || c == ' ')
                    .to_owned();
            } else if key.eq_ignore_ascii_case("font-style") {
                italic = contains_ascii_ignore_case(val, "italic")
                    || contains_ascii_ignore_case(val, "oblique");
            } else if key.eq_ignore_ascii_case("font-weight") {
                bold = contains_ascii_ignore_case(val, "bold")
                    || val.parse::<u32>().is_ok_and(|n| n >= 600);
            } else if key.eq_ignore_ascii_case("src") {
                // Pick the first url(...) pointing to .ttf or .otf
                let mut rest = val;
                while let Some(u) = find_ascii_ignore_case(rest.as_bytes(), b"url(") {
                    let after = &rest[u + 4..];
                    let Some(end) = after.find(')') else {
                        break;
                    };
                    let candidate = after[..end]
                        .trim()
                        .trim_matches(|c| c == '"' || c == '\'')
                        .split(['?', '#'])
                        .next()
                        .unwrap_or("");
                    if ends_with_ascii_ignore_case(candidate, ".ttf")
                        || ends_with_ascii_ignore_case(candidate, ".otf")
                    {
                        url_href = candidate.to_owned();
                        break;
                    }
                    if url_href.is_empty() && !candidate.is_empty() {
                        url_href = candidate.to_owned();
                    }
                    rest = &after[end + 1..];
                }
            }
        }
        if !family.is_empty() && !url_href.is_empty() {
            specs.push(FontFaceSpec {
                family,
                italic,
                bold,
                zip_path: resolve_zip_relative(css_path, &url_href),
            });
        }
    }
    specs
}

pub fn load_embedded_fonts(
    archive: &mut zip::ZipArchive<File>,
    specs: &[FontFaceSpec],
) -> Vec<EmbeddedFont> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for spec in specs {
        let key = (
            spec.family.to_ascii_lowercase(),
            spec.italic,
            spec.bold,
            spec.zip_path.clone(),
        );
        if !seen.insert(key) {
            continue;
        }
        let Some(bytes) = read_zip_bytes(archive, &spec.zip_path) else {
            continue;
        };
        if bytes.len() < 12 || bytes.len() > MAX_EMBEDDED_FONT_BYTES {
            continue;
        }
        // Validate genuine unencrypted TrueType (00 01 00 00 / "true") or OpenType ("OTTO") magic
        let ext = if &bytes[0..4] == b"OTTO" {
            "otf"
        } else if bytes.starts_with(&[0x00, 0x01, 0x00, 0x00]) || &bytes[0..4] == b"true" {
            "ttf"
        } else {
            continue;
        };
        let kfx_location = format!("resource/font{}.{ext}", out.len());
        out.push(EmbeddedFont {
            family: spec.family.clone(),
            italic: spec.italic,
            bold: spec.bold,
            kfx_location,
            bytes,
        });
    }
    out
}

// ============================================================================
// 4. Popup Footnotes & Endnotes Detection
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FootnoteRole {
    Footnote,
    ChapterNote,
    Endnote,
    Sidenote,
}

impl FootnoteRole {
    pub const fn classification_sid(self) -> u32 {
        match self {
            Self::Footnote => 281,    // footnote
            Self::ChapterNote => 618, // yj.chapternote
            Self::Endnote => 619,     // yj.endnote
            Self::Sidenote => 620,    // yj.sidenote
        }
    }
}

pub fn is_footnote_ref_link(
    epub_type: Option<&str>,
    role: Option<&str>,
    classes: &[&str],
    link_text: &str,
    href: &str,
) -> bool {
    if epub_type.is_some_and(|t| {
        t.split_whitespace()
            .any(|tok| tok.eq_ignore_ascii_case("noteref"))
    }) {
        return true;
    }
    if role.is_some_and(|r| r.eq_ignore_ascii_case("doc-noteref")) {
        return true;
    }
    if classes.iter().any(|c| {
        contains_ascii_ignore_case(c, "noteref")
            || contains_ascii_ignore_case(c, "footnote")
            || contains_ascii_ignore_case(c, "fnref")
            || contains_ascii_ignore_case(c, "endnote")
    }) {
        return true;
    }
    // EPUB 2 heuristic: short numeric/symbolic link pointing to a #fn / #note / #ftn anchor
    if let Some((_, frag)) = href.split_once('#') {
        let looks_like_note_frag = starts_with_ascii_ignore_case(frag, "fn")
            || starts_with_ascii_ignore_case(frag, "ftn")
            || starts_with_ascii_ignore_case(frag, "note")
            || starts_with_ascii_ignore_case(frag, "endnote")
            || starts_with_ascii_ignore_case(frag, "en_")
            || contains_ascii_ignore_case(frag, "footnote");
        let t = link_text
            .trim()
            .trim_matches(|c| matches!(c, '[' | ']' | '(' | ')'));
        let short_marker = !t.is_empty()
            && t.chars().count() <= 4
            && t.chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '*' | '†' | '‡' | '§'));
        if looks_like_note_frag && short_marker {
            return true;
        }
    }
    false
}

pub fn classify_footnote_target(
    tag: &str,
    epub_type: Option<&str>,
    role: Option<&str>,
    classes: &[&str],
    id: Option<&str>,
) -> Option<FootnoteRole> {
    if let Some(et) = epub_type {
        for tok in et.split_whitespace() {
            if tok.eq_ignore_ascii_case("footnote") || tok.eq_ignore_ascii_case("note") {
                return Some(FootnoteRole::Footnote);
            }
            if tok.eq_ignore_ascii_case("rearnote") || tok.eq_ignore_ascii_case("endnote") {
                return Some(FootnoteRole::Endnote);
            }
            if tok.eq_ignore_ascii_case("chapternote") {
                return Some(FootnoteRole::ChapterNote);
            }
            if tok.eq_ignore_ascii_case("sidenote") || tok.eq_ignore_ascii_case("marginalia") {
                return Some(FootnoteRole::Sidenote);
            }
        }
    }
    if let Some(r) = role {
        if r.eq_ignore_ascii_case("doc-footnote") {
            return Some(FootnoteRole::Footnote);
        }
        if r.eq_ignore_ascii_case("doc-endnote") || r.eq_ignore_ascii_case("doc-rearnote") {
            return Some(FootnoteRole::Endnote);
        }
    }
    if tag.eq_ignore_ascii_case("aside") {
        return Some(FootnoteRole::Footnote);
    }
    for c in classes {
        if contains_ascii_ignore_case(c, "endnote") || contains_ascii_ignore_case(c, "rearnote") {
            return Some(FootnoteRole::Endnote);
        }
        if contains_ascii_ignore_case(c, "sidenote") {
            return Some(FootnoteRole::Sidenote);
        }
        if contains_ascii_ignore_case(c, "footnote")
            || c.eq_ignore_ascii_case("fn")
            || c.eq_ignore_ascii_case("note")
        {
            return Some(FootnoteRole::Footnote);
        }
    }
    if let Some(id_str) = id {
        if starts_with_ascii_ignore_case(id_str, "endnote")
            || starts_with_ascii_ignore_case(id_str, "rearnote")
        {
            return Some(FootnoteRole::Endnote);
        }
        if starts_with_ascii_ignore_case(id_str, "fn")
            || starts_with_ascii_ignore_case(id_str, "ftn")
            || starts_with_ascii_ignore_case(id_str, "footnote")
        {
            return Some(FootnoteRole::Footnote);
        }
    }
    None
}

// ============================================================================
// 5. Rich CSS Properties + ARGB Color Parser
// ============================================================================

pub fn parse_css_color_argb(raw: &str) -> Option<u32> {
    crate::engine::kvg::parse_svg_color(raw).flatten()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BorderStyleSpec {
    pub color: Option<u32>,
    pub style_sid: u32, // 0 none, 328 solid, 329 double, 330 dashed, 331 dotted
    pub width_pt_x10: u16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ShadowSpec {
    pub color: u32,
    pub offset_x_pt_x10: i16,
    pub offset_y_pt_x10: i16,
    pub blur_pt_x10: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct RichCssProps {
    pub text_color: Option<u32>,
    pub bg_color: Option<u32>,
    pub bg_opacity_pct: Option<u8>,
    pub border_all: Option<BorderStyleSpec>,
    pub border_top: Option<BorderStyleSpec>,
    pub border_left: Option<BorderStyleSpec>,
    pub border_bottom: Option<BorderStyleSpec>,
    pub border_right: Option<BorderStyleSpec>,
    pub border_radius_pt_x10: Option<u16>,
    pub padding_pt_x10: Option<[u16; 4]>, // [top, right, bottom, left]
    pub box_shadow: Option<ShadowSpec>,
    pub text_shadow: Option<ShadowSpec>,
    pub font_family_custom: Option<String>,
    pub small_caps: Option<u8>, // 1 = small_caps ($369), 2 = all_small_caps ($561)
    pub text_transform_sid: Option<u32>, // $349 none, uppercase/lowercase/capitalize
    pub letterspacing_milli_em: Option<i32>,
    pub dropcap_lines: Option<u8>,
    pub dropcap_chars: Option<u8>,
    pub hang_punctuation: Option<bool>,
    pub hyphens: Option<bool>,
    pub ligatures: Option<bool>,
    pub kerning: Option<bool>,
    pub break_before: Option<u32>, // $352 always, $353 avoid, $383 auto
    pub break_after: Option<u32>,
    pub break_inside: Option<u32>,
    pub keep_lines_together: Option<bool>,
    pub float_sid: Option<u32>,        // $59 left, $61 right
    pub clear_sid: Option<u32>,        // $59 left, $61 right, $421 both
    pub writing_mode_sid: Option<u32>, // $557 horizontal_tb, $558 vertical_lr, $559 vertical_rl
    pub direction_sid: Option<u32>,    // $375 rtl, $376 ltr
    pub bidi_unicode_sid: Option<u32>, // $675..$679
    pub text_combine_upright: Option<bool>,
    pub text_emphasis_style_sid: Option<u32>, // $726..$735
    pub text_emphasis_color: Option<u32>,
    pub border_collapse: Option<bool>,
    pub vertical_align_sid: Option<u32>, // $58 top, $320 center, $60 bottom
    pub list_style_type: Option<crate::engine::kfx_extras::ListStyleKind>,
    pub list_style_position_sid: Option<u32>, // $552 inside, $553 outside
    pub text_flow: crate::engine::kfx_extras::TextFlowExtras,
    pub bg_gradient: Option<crate::engine::kfx_extras::CssGradient>,
    pub bg_gradient_name: Option<String>,
    pub background_image_href: Option<String>,
    pub bg_image_res: Option<String>,
    pub bg_cover: Option<bool>,
    pub column_count: Option<u8>,
}

impl RichCssProps {
    pub fn is_default(&self) -> bool {
        self.text_color.is_none()
            && self.bg_color.is_none()
            && self.bg_opacity_pct.is_none()
            && self.border_all.is_none()
            && self.border_top.is_none()
            && self.border_left.is_none()
            && self.border_bottom.is_none()
            && self.border_right.is_none()
            && self.border_radius_pt_x10.is_none()
            && self.padding_pt_x10.is_none()
            && self.box_shadow.is_none()
            && self.text_shadow.is_none()
            && self.font_family_custom.is_none()
            && self.small_caps.is_none()
            && self.text_transform_sid.is_none()
            && self.letterspacing_milli_em.is_none()
            && self.dropcap_lines.is_none()
            && self.dropcap_chars.is_none()
            && self.hang_punctuation.is_none()
            && self.hyphens.is_none()
            && self.ligatures.is_none()
            && self.kerning.is_none()
            && self.break_before.is_none()
            && self.break_after.is_none()
            && self.break_inside.is_none()
            && self.keep_lines_together.is_none()
            && self.float_sid.is_none()
            && self.clear_sid.is_none()
            && self.writing_mode_sid.is_none()
            && self.direction_sid.is_none()
            && self.bidi_unicode_sid.is_none()
            && self.text_combine_upright.is_none()
            && self.text_emphasis_style_sid.is_none()
            && self.text_emphasis_color.is_none()
            && self.border_collapse.is_none()
            && self.vertical_align_sid.is_none()
            && self.list_style_type.is_none()
            && self.list_style_position_sid.is_none()
            && self.text_flow.is_empty()
            && self.bg_gradient.is_none()
            && self.bg_gradient_name.is_none()
            && self.background_image_href.is_none()
            && self.bg_image_res.is_none()
            && self.bg_cover.is_none()
            && self.column_count.is_none()
    }
}

fn parse_pt_x10(val: &str) -> Option<u16> {
    let s = val.trim();
    if s == "0" {
        return Some(0);
    }
    let pt = if let Some(n) = strip_suffix_ascii_ignore_case(s, "pt") {
        n.trim().parse::<f64>().ok()?
    } else if let Some(n) = strip_suffix_ascii_ignore_case(s, "px") {
        n.trim().parse::<f64>().ok()? * 0.75
    } else if let Some(n) =
        strip_suffix_ascii_ignore_case(s, "rem").or_else(|| strip_suffix_ascii_ignore_case(s, "em"))
    {
        n.trim().parse::<f64>().ok()? * 12.0
    } else if s.eq_ignore_ascii_case("thin") {
        0.5
    } else if s.eq_ignore_ascii_case("medium") {
        1.0
    } else if s.eq_ignore_ascii_case("thick") {
        2.0
    } else {
        return None;
    };
    Some((pt.clamp(0.0, 200.0) * 10.0).round() as u16)
}

fn parse_signed_pt_x10(val: &str) -> Option<i16> {
    let s = val.trim();
    let neg = s.starts_with('-');
    let mag = parse_pt_x10(s.trim_start_matches(['-', '+']))?;
    let v = mag.min(i16::MAX as u16) as i16;
    Some(if neg { -v } else { v })
}

fn split_css_tokens(val: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut tok_start: Option<usize> = None;
    for (idx, ch) in val.char_indices() {
        match ch {
            '(' => {
                if tok_start.is_none() {
                    tok_start = Some(idx);
                }
                depth += 1;
            }
            ')' => {
                depth = (depth - 1).max(0);
            }
            c if c.is_ascii_whitespace() && depth == 0 => {
                if let Some(s) = tok_start.take() {
                    out.push(&val[s..idx]);
                }
            }
            _ => {
                if tok_start.is_none() {
                    tok_start = Some(idx);
                }
            }
        }
    }
    if let Some(s) = tok_start {
        out.push(&val[s..]);
    }
    out
}

fn first_css_comma_segment(val: &str) -> &str {
    let mut depth = 0i32;
    for (idx, ch) in val.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = (depth - 1).max(0),
            ',' if depth == 0 => return val[..idx].trim(),
            _ => {}
        }
    }
    val.trim()
}

fn extract_css_url(val: &str) -> Option<String> {
    let u = find_ascii_ignore_case(val.as_bytes(), b"url(")?;
    let after = &val[u + 4..];
    let end = after.find(')')?;
    let candidate = after[..end]
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    if candidate.is_empty()
        || starts_with_ascii_ignore_case(candidate, "data:")
        || starts_with_ascii_ignore_case(candidate, "http://")
        || starts_with_ascii_ignore_case(candidate, "https://")
    {
        return None;
    }
    Some(candidate.to_owned())
}

fn parse_border_shorthand(val: &str) -> Option<BorderStyleSpec> {
    let mut spec = BorderStyleSpec {
        color: None,
        style_sid: 0,
        width_pt_x10: 10, // 1.0pt default
    };
    for tok in split_css_tokens(val) {
        if tok.eq_ignore_ascii_case("solid") {
            spec.style_sid = 328;
        } else if tok.eq_ignore_ascii_case("double") {
            spec.style_sid = 329;
        } else if tok.eq_ignore_ascii_case("dashed") {
            spec.style_sid = 330;
        } else if tok.eq_ignore_ascii_case("dotted") {
            spec.style_sid = 331;
        } else if tok.eq_ignore_ascii_case("none") || tok.eq_ignore_ascii_case("hidden") {
            spec.style_sid = 349;
            spec.width_pt_x10 = 0;
        } else if let Some(w) = parse_pt_x10(tok) {
            spec.width_pt_x10 = w;
        } else if let Some(c) = parse_css_color_argb(tok) {
            spec.color = Some(c);
        }
    }
    if spec.style_sid != 0 {
        Some(spec)
    } else {
        None
    }
}

fn parse_shadow(val: &str) -> Option<ShadowSpec> {
    let first = first_css_comma_segment(val);
    if first.eq_ignore_ascii_case("none") {
        return None;
    }
    let mut nums = [0i16; 3];
    let mut num_count = 0usize;
    let mut color = 0x5500_0000u32;
    for tok in split_css_tokens(first) {
        if let Some(c) = parse_css_color_argb(tok) {
            color = c;
        } else if let Some(n) = parse_signed_pt_x10(tok)
            && num_count < 3
        {
            nums[num_count] = n;
            num_count += 1;
        }
    }
    if num_count >= 2 {
        Some(ShadowSpec {
            color,
            offset_x_pt_x10: nums[0],
            offset_y_pt_x10: nums[1],
            blur_pt_x10: if num_count >= 3 {
                nums[2].unsigned_abs()
            } else {
                20
            },
        })
    } else {
        None
    }
}

fn parse_break_val(val: &str) -> Option<u32> {
    let v = val.trim();
    if v.eq_ignore_ascii_case("always")
        || v.eq_ignore_ascii_case("page")
        || v.eq_ignore_ascii_case("left")
        || v.eq_ignore_ascii_case("right")
    {
        Some(352)
    } else if v.eq_ignore_ascii_case("avoid")
        || v.eq_ignore_ascii_case("avoid-page")
        || v.eq_ignore_ascii_case("avoid-column")
    {
        Some(353)
    } else if v.eq_ignore_ascii_case("auto") {
        Some(383)
    } else {
        None
    }
}

fn parse_emphasis_style(val: &str) -> Option<u32> {
    let s = val.trim();
    let open = contains_ascii_ignore_case(s, "open");
    if contains_ascii_ignore_case(s, "sesame") {
        Some(if open { 735 } else { 734 })
    } else if contains_ascii_ignore_case(s, "double-circle") {
        Some(if open { 731 } else { 730 })
    } else if contains_ascii_ignore_case(s, "circle") {
        Some(if open { 729 } else { 728 })
    } else if contains_ascii_ignore_case(s, "triangle") {
        Some(if open { 733 } else { 732 })
    } else if contains_ascii_ignore_case(s, "dot")
        || s.eq_ignore_ascii_case("filled")
        || s.eq_ignore_ascii_case("open")
    {
        Some(if open { 727 } else { 726 })
    } else {
        None
    }
}

/// Apply a single already-lowercased CSS declaration (`key_lower`, trimmed `!important`-stripped `raw_val`)
/// into a lazily-boxed `Option<Box<RichCssProps>>`, avoiding any heap allocation unless a rich property matches.
pub(crate) fn apply_rich_css_declaration(
    key_lower: &str,
    raw_val: &str,
    rich: &mut Option<Box<RichCssProps>>,
) {
    match key_lower {
        "text-decoration"
        | "text-decoration-line"
        | "text-decoration-color"
        | "white-space"
        | "word-break"
        | "text-overflow"
        | "line-break"
        | "-epub-line-break"
        | "-webkit-line-break" => {
            let mut tf = crate::engine::kfx_extras::TextFlowExtras::default();
            with_ascii_lower(raw_val, |val_lower| {
                crate::engine::kfx_extras::parse_text_flow_css(key_lower, val_lower, &mut tf);
            });
            if !tf.is_empty() {
                crate::engine::kfx_extras::merge_text_flow(
                    &mut rich.get_or_insert_with(Default::default).text_flow,
                    &tf,
                );
            }
        }
        "color" => {
            if let Some(c) = parse_css_color_argb(raw_val) {
                rich.get_or_insert_with(Default::default).text_color = Some(c);
            }
        }
        "background-color" => {
            if let Some(c) = parse_css_color_argb(raw_val) {
                rich.get_or_insert_with(Default::default).bg_color = Some(c);
            }
        }
        "background-image" => {
            if let Some(grad) = crate::engine::kfx_extras::parse_css_gradient(raw_val) {
                rich.get_or_insert_with(Default::default).bg_gradient = Some(grad);
            } else if let Some(href) = extract_css_url(raw_val) {
                rich.get_or_insert_with(Default::default)
                    .background_image_href = Some(href);
            }
        }
        "background-size" => {
            if raw_val.eq_ignore_ascii_case("cover") {
                rich.get_or_insert_with(Default::default).bg_cover = Some(true);
            } else if raw_val.eq_ignore_ascii_case("contain")
                || raw_val.eq_ignore_ascii_case("auto")
            {
                rich.get_or_insert_with(Default::default).bg_cover = Some(false);
            }
        }
        "background" => {
            if let Some(grad) = crate::engine::kfx_extras::parse_css_gradient(raw_val) {
                rich.get_or_insert_with(Default::default).bg_gradient = Some(grad);
            }
            if let Some(href) = extract_css_url(raw_val) {
                rich.get_or_insert_with(Default::default)
                    .background_image_href = Some(href);
            }
            if let Some(c) = parse_css_color_argb(raw_val) {
                rich.get_or_insert_with(Default::default).bg_color = Some(c);
            } else {
                for tok in split_css_tokens(raw_val) {
                    if let Some(c) = parse_css_color_argb(tok) {
                        rich.get_or_insert_with(Default::default).bg_color = Some(c);
                        break;
                    }
                }
            }
        }
        "column-count" => {
            if let Ok(n) = raw_val.parse::<u8>()
                && n >= 2
            {
                rich.get_or_insert_with(Default::default).column_count = Some(n.min(6));
            }
        }
        "border" => {
            if let Some(b) = parse_border_shorthand(raw_val) {
                rich.get_or_insert_with(Default::default).border_all = Some(b);
            }
        }
        "border-top" => {
            if let Some(b) = parse_border_shorthand(raw_val) {
                rich.get_or_insert_with(Default::default).border_top = Some(b);
            } else if let Some(r) = rich.as_deref_mut() {
                r.border_top = None;
            }
        }
        "border-left" => {
            if let Some(b) = parse_border_shorthand(raw_val) {
                rich.get_or_insert_with(Default::default).border_left = Some(b);
            } else if let Some(r) = rich.as_deref_mut() {
                r.border_left = None;
            }
        }
        "border-bottom" => {
            if let Some(b) = parse_border_shorthand(raw_val) {
                rich.get_or_insert_with(Default::default).border_bottom = Some(b);
            } else if let Some(r) = rich.as_deref_mut() {
                r.border_bottom = None;
            }
        }
        "border-right" => {
            if let Some(b) = parse_border_shorthand(raw_val) {
                rich.get_or_insert_with(Default::default).border_right = Some(b);
            } else if let Some(r) = rich.as_deref_mut() {
                r.border_right = None;
            }
        }
        "border-radius" => {
            if let Some(first) = raw_val.split_whitespace().next()
                && let Some(r) = parse_pt_x10(first)
            {
                rich.get_or_insert_with(Default::default)
                    .border_radius_pt_x10 = Some(r);
            }
        }
        "padding" => {
            let mut parts = [0u16; 4];
            let mut count = 0usize;
            for tok in raw_val.split_whitespace() {
                if let Some(p) = parse_pt_x10(tok) {
                    if count < 4 {
                        parts[count] = p;
                    }
                    count += 1;
                }
            }
            let pad = match count {
                1 => Some([parts[0], parts[0], parts[0], parts[0]]),
                2 => Some([parts[0], parts[1], parts[0], parts[1]]),
                3 => Some([parts[0], parts[1], parts[2], parts[1]]),
                4.. => Some([parts[0], parts[1], parts[2], parts[3]]),
                _ => None,
            };
            if let Some(p) = pad {
                rich.get_or_insert_with(Default::default).padding_pt_x10 = Some(p);
            }
        }
        "padding-top" => {
            if let Some(p) = parse_pt_x10(raw_val) {
                let r = rich.get_or_insert_with(Default::default);
                let mut pad = r.padding_pt_x10.unwrap_or([0; 4]);
                pad[0] = p;
                r.padding_pt_x10 = Some(pad);
            }
        }
        "padding-right" => {
            if let Some(p) = parse_pt_x10(raw_val) {
                let r = rich.get_or_insert_with(Default::default);
                let mut pad = r.padding_pt_x10.unwrap_or([0; 4]);
                pad[1] = p;
                r.padding_pt_x10 = Some(pad);
            }
        }
        "padding-bottom" => {
            if let Some(p) = parse_pt_x10(raw_val) {
                let r = rich.get_or_insert_with(Default::default);
                let mut pad = r.padding_pt_x10.unwrap_or([0; 4]);
                pad[2] = p;
                r.padding_pt_x10 = Some(pad);
            }
        }
        "padding-left" => {
            if let Some(p) = parse_pt_x10(raw_val) {
                let r = rich.get_or_insert_with(Default::default);
                let mut pad = r.padding_pt_x10.unwrap_or([0; 4]);
                pad[3] = p;
                r.padding_pt_x10 = Some(pad);
            }
        }
        "box-shadow" => {
            if let Some(sh) = parse_shadow(raw_val) {
                rich.get_or_insert_with(Default::default).box_shadow = Some(sh);
            } else if let Some(r) = rich.as_deref_mut() {
                r.box_shadow = None;
            }
        }
        "text-shadow" => {
            if let Some(sh) = parse_shadow(raw_val) {
                rich.get_or_insert_with(Default::default).text_shadow = Some(sh);
            } else if let Some(r) = rich.as_deref_mut() {
                r.text_shadow = None;
            }
        }
        "font-family" => {
            let first = raw_val
                .split(',')
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches(|c| c == '"' || c == '\'');
            if !first.is_empty()
                && !first.eq_ignore_ascii_case("serif")
                && !first.eq_ignore_ascii_case("sans-serif")
                && !first.eq_ignore_ascii_case("monospace")
                && !first.eq_ignore_ascii_case("cursive")
                && !first.eq_ignore_ascii_case("fantasy")
                && !first.eq_ignore_ascii_case("inherit")
            {
                rich.get_or_insert_with(Default::default).font_family_custom =
                    Some(first.to_owned());
            }
        }
        "font-variant" | "font-variant-caps" => {
            if contains_ascii_ignore_case(raw_val, "all-small-caps") {
                rich.get_or_insert_with(Default::default).small_caps = Some(2);
            } else if contains_ascii_ignore_case(raw_val, "small-caps") {
                rich.get_or_insert_with(Default::default).small_caps = Some(1);
            } else if raw_val.eq_ignore_ascii_case("normal") {
                rich.get_or_insert_with(Default::default).small_caps = Some(0);
            }
        }
        "text-transform" => {
            let sid = if raw_val.eq_ignore_ascii_case("none") {
                Some(349)
            } else if raw_val.eq_ignore_ascii_case("uppercase") {
                Some(372)
            } else if raw_val.eq_ignore_ascii_case("lowercase") {
                Some(373)
            } else if raw_val.eq_ignore_ascii_case("capitalize") {
                Some(374)
            } else {
                None
            };
            if sid.is_some() {
                rich.get_or_insert_with(Default::default).text_transform_sid = sid;
            }
        }
        "letter-spacing" => {
            if raw_val.eq_ignore_ascii_case("normal") || raw_val == "0" {
                rich.get_or_insert_with(Default::default)
                    .letterspacing_milli_em = Some(0);
            } else if let Some(n) = strip_suffix_ascii_ignore_case(raw_val, "rem")
                .or_else(|| strip_suffix_ascii_ignore_case(raw_val, "em"))
            {
                if let Ok(v) = n.trim().parse::<f64>() {
                    rich.get_or_insert_with(Default::default)
                        .letterspacing_milli_em =
                        Some((v.clamp(-0.25, 1.5) * 1000.0).round() as i32);
                }
            } else if let Some(n) = strip_suffix_ascii_ignore_case(raw_val, "px")
                && let Ok(v) = n.trim().parse::<f64>()
            {
                rich.get_or_insert_with(Default::default)
                    .letterspacing_milli_em =
                    Some(((v / 16.0).clamp(-0.25, 1.5) * 1000.0).round() as i32);
            }
        }
        "hanging-punctuation" => {
            rich.get_or_insert_with(Default::default).hang_punctuation =
                Some(!raw_val.eq_ignore_ascii_case("none"));
        }
        "hyphens" | "-webkit-hyphens" | "adobe-hyphenate" => {
            if raw_val.eq_ignore_ascii_case("auto") {
                rich.get_or_insert_with(Default::default).hyphens = Some(true);
            } else if raw_val.eq_ignore_ascii_case("none") || raw_val.eq_ignore_ascii_case("manual")
            {
                rich.get_or_insert_with(Default::default).hyphens = Some(false);
            }
        }
        "font-variant-ligatures" => {
            rich.get_or_insert_with(Default::default).ligatures =
                Some(!contains_ascii_ignore_case(raw_val, "none"));
        }
        "font-kerning" => {
            rich.get_or_insert_with(Default::default).kerning =
                Some(!raw_val.eq_ignore_ascii_case("none"));
        }
        "page-break-before" | "break-before" => {
            if let Some(b) = parse_break_val(raw_val) {
                rich.get_or_insert_with(Default::default).break_before = Some(b);
            } else if let Some(r) = rich.as_deref_mut() {
                r.break_before = None;
            }
        }
        "page-break-after" | "break-after" => {
            if let Some(b) = parse_break_val(raw_val) {
                rich.get_or_insert_with(Default::default).break_after = Some(b);
            } else if let Some(r) = rich.as_deref_mut() {
                r.break_after = None;
            }
        }
        "page-break-inside" | "break-inside" => {
            if let Some(b) = parse_break_val(raw_val) {
                let r = rich.get_or_insert_with(Default::default);
                r.break_inside = Some(b);
                if b == 353 {
                    r.keep_lines_together = Some(true);
                }
            } else if let Some(r) = rich.as_deref_mut() {
                r.break_inside = None;
            }
        }
        "float" => {
            let sid = if raw_val.eq_ignore_ascii_case("left") {
                Some(59)
            } else if raw_val.eq_ignore_ascii_case("right") {
                Some(61)
            } else {
                None
            };
            if sid.is_some() {
                rich.get_or_insert_with(Default::default).float_sid = sid;
            } else if let Some(r) = rich.as_deref_mut() {
                r.float_sid = None;
            }
        }
        "clear" => {
            let sid = if raw_val.eq_ignore_ascii_case("left") {
                Some(59)
            } else if raw_val.eq_ignore_ascii_case("right") {
                Some(61)
            } else if raw_val.eq_ignore_ascii_case("both") {
                Some(421)
            } else {
                None
            };
            if sid.is_some() {
                rich.get_or_insert_with(Default::default).clear_sid = sid;
            } else if let Some(r) = rich.as_deref_mut() {
                r.clear_sid = None;
            }
        }
        "writing-mode" | "-epub-writing-mode" | "-webkit-writing-mode" => {
            let sid = if raw_val.eq_ignore_ascii_case("vertical-rl") {
                Some(559)
            } else if raw_val.eq_ignore_ascii_case("vertical-lr") {
                Some(558)
            } else if raw_val.eq_ignore_ascii_case("horizontal-tb") {
                Some(557)
            } else {
                None
            };
            if sid.is_some() {
                rich.get_or_insert_with(Default::default).writing_mode_sid = sid;
            }
        }
        "direction" => {
            let sid = if raw_val.eq_ignore_ascii_case("rtl") {
                Some(375)
            } else if raw_val.eq_ignore_ascii_case("ltr") {
                Some(376)
            } else {
                None
            };
            if sid.is_some() {
                rich.get_or_insert_with(Default::default).direction_sid = sid;
            }
        }
        "unicode-bidi" => {
            let sid = if raw_val.eq_ignore_ascii_case("embed") {
                Some(675)
            } else if raw_val.eq_ignore_ascii_case("isolate") {
                Some(676)
            } else if raw_val.eq_ignore_ascii_case("bidi-override")
                || raw_val.eq_ignore_ascii_case("override")
            {
                Some(677)
            } else if raw_val.eq_ignore_ascii_case("isolate-override") {
                Some(678)
            } else if raw_val.eq_ignore_ascii_case("plaintext") {
                Some(679)
            } else {
                None
            };
            if sid.is_some() {
                rich.get_or_insert_with(Default::default).bidi_unicode_sid = sid;
            }
        }
        "text-combine-upright" | "-epub-text-combine" | "-webkit-text-combine" => {
            rich.get_or_insert_with(Default::default)
                .text_combine_upright = Some(!raw_val.eq_ignore_ascii_case("none"));
        }
        "text-emphasis"
        | "text-emphasis-style"
        | "-epub-text-emphasis"
        | "-epub-text-emphasis-style"
        | "-webkit-text-emphasis"
        | "-webkit-text-emphasis-style" => {
            if let Some(s) = parse_emphasis_style(raw_val) {
                rich.get_or_insert_with(Default::default)
                    .text_emphasis_style_sid = Some(s);
            }
        }
        "text-emphasis-color" | "-epub-text-emphasis-color" | "-webkit-text-emphasis-color" => {
            if let Some(c) = parse_css_color_argb(raw_val) {
                rich.get_or_insert_with(Default::default)
                    .text_emphasis_color = Some(c);
            }
        }
        "border-collapse" => {
            rich.get_or_insert_with(Default::default).border_collapse =
                Some(raw_val.eq_ignore_ascii_case("collapse"));
        }
        "vertical-align" => {
            let sid = if raw_val.eq_ignore_ascii_case("top")
                || raw_val.eq_ignore_ascii_case("text-top")
            {
                Some(58)
            } else if raw_val.eq_ignore_ascii_case("middle") {
                Some(320)
            } else if raw_val.eq_ignore_ascii_case("bottom")
                || raw_val.eq_ignore_ascii_case("text-bottom")
            {
                Some(60)
            } else {
                None
            };
            if sid.is_some() {
                rich.get_or_insert_with(Default::default).vertical_align_sid = sid;
            }
        }
        "list-style-type" | "list-style" => {
            for tok in raw_val.split_whitespace() {
                if let Some(kind) = crate::engine::kfx_extras::parse_css_list_style_type(tok) {
                    rich.get_or_insert_with(Default::default).list_style_type = Some(kind);
                }
                if let Some(pos) = crate::engine::kfx_extras::parse_css_list_style_position(tok) {
                    rich.get_or_insert_with(Default::default)
                        .list_style_position_sid = Some(pos);
                }
            }
        }
        "list-style-position" => {
            if let Some(pos) = crate::engine::kfx_extras::parse_css_list_style_position(raw_val) {
                rich.get_or_insert_with(Default::default)
                    .list_style_position_sid = Some(pos);
            } else if let Some(r) = rich.as_deref_mut() {
                r.list_style_position_sid = None;
            }
        }
        _ => {}
    }
}

#[allow(dead_code)]
pub fn parse_rich_css_declarations(decls: &str) -> RichCssProps {
    let mut rich: Option<Box<RichCssProps>> = None;
    for item in decls.split(';') {
        let Some((k, v)) = item.split_once(':') else {
            continue;
        };
        let raw_val = strip_important(v);
        with_ascii_lower(k.trim(), |key| {
            apply_rich_css_declaration(key, raw_val, &mut rich);
        });
    }
    rich.map(|b| *b).unwrap_or_default()
}

/// O(1) no-op when `src` is `None`; otherwise merges `src` into boxed `dst`.
#[inline]
pub(crate) fn merge_rich_css_opt(dst: &mut Option<Box<RichCssProps>>, src: Option<&RichCssProps>) {
    let Some(src) = src else {
        return;
    };
    if let Some(dst_box) = dst.as_deref_mut() {
        merge_rich_css(dst_box, src);
    } else {
        *dst = Some(Box::new(src.clone()));
    }
}

pub fn merge_rich_css(dst: &mut RichCssProps, src: &RichCssProps) {
    macro_rules! opt {
        ($field:ident) => {
            if src.$field.is_some() {
                dst.$field = src.$field.clone();
            }
        };
    }
    opt!(text_color);
    opt!(bg_color);
    opt!(bg_opacity_pct);
    opt!(border_all);
    opt!(border_top);
    opt!(border_left);
    opt!(border_bottom);
    opt!(border_right);
    opt!(border_radius_pt_x10);
    opt!(padding_pt_x10);
    opt!(box_shadow);
    opt!(text_shadow);
    opt!(font_family_custom);
    opt!(small_caps);
    opt!(text_transform_sid);
    opt!(letterspacing_milli_em);
    opt!(dropcap_lines);
    opt!(dropcap_chars);
    opt!(hang_punctuation);
    opt!(hyphens);
    opt!(ligatures);
    opt!(kerning);
    opt!(break_before);
    opt!(break_after);
    opt!(break_inside);
    opt!(keep_lines_together);
    opt!(float_sid);
    opt!(clear_sid);
    opt!(writing_mode_sid);
    opt!(direction_sid);
    opt!(bidi_unicode_sid);
    opt!(text_combine_upright);
    opt!(text_emphasis_style_sid);
    opt!(text_emphasis_color);
    opt!(border_collapse);
    opt!(vertical_align_sid);
    opt!(list_style_type);
    opt!(list_style_position_sid);
    opt!(bg_gradient);
    opt!(bg_gradient_name);
    opt!(background_image_href);
    opt!(bg_image_res);
    opt!(bg_cover);
    opt!(column_count);
    crate::engine::kfx_extras::merge_text_flow(&mut dst.text_flow, &src.text_flow);
}

// ============================================================================
// 6. Ruby / Furigana DOM Parser & Language Reflow Feature Mapper
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RubySegment {
    pub base_text: String,
    pub ruby_text: String,
}

/// Parse `<ruby>` elements (including `<rb>`, `<rt>`, `<rtc>`, and ignoring `<rp>` fallbacks).
pub fn parse_ruby_dom(node: &Handle) -> Vec<RubySegment> {
    let mut segments = Vec::new();
    let mut pending_base = String::new();
    for child in node.children.borrow().iter() {
        match &child.data {
            NodeData::Text { contents } => {
                pending_base.push_str(&contents.borrow());
            }
            NodeData::Element { name, .. } => {
                let tag = name.local.as_ref();
                if tag.eq_ignore_ascii_case("rp") {
                    // Ignore fallback parentheses
                } else if tag.eq_ignore_ascii_case("rb") {
                    dom_text(child, &mut pending_base);
                } else if tag.eq_ignore_ascii_case("rt") || tag.eq_ignore_ascii_case("rtc") {
                    let mut rt = String::new();
                    dom_text(child, &mut rt);
                    let base_clean = pending_base.trim().to_owned();
                    let rt_clean = rt.trim().to_owned();
                    pending_base.clear();
                    if !base_clean.is_empty() {
                        segments.push(RubySegment {
                            base_text: base_clean,
                            ruby_text: rt_clean,
                        });
                    }
                } else {
                    dom_text(child, &mut pending_base);
                }
            }
            _ => {}
        }
    }
    let tail = pending_base.trim().to_owned();
    if !tail.is_empty() {
        segments.push(RubySegment {
            base_text: tail,
            ruby_text: String::new(),
        });
    }
    segments
}

/// Map BCP-47 book language + writing modes to official Amazon `$585 content_features` entries.
pub fn language_reflow_features(
    language: &str,
    has_vertical_writing: bool,
    has_mixed_writing: bool,
) -> Vec<(&'static str, i128)> {
    let lower = language.trim().to_ascii_lowercase();
    let base = lower.split(['-', '_']).next().unwrap_or("");
    let mut feats: Vec<(&'static str, i128)> = Vec::new();
    match base {
        "ja" | "jpn" => {
            feats.push(("jp-reflow-language", 1));
            if has_vertical_writing {
                feats.push(("jpvertical-reflow-language", 2));
            }
        }
        "ar" | "ara" => feats.push(("ar-reflow-language", 1)),
        "he" | "heb" | "iw" => feats.push(("he-reflow-language", 1)),
        "fa" | "fas" | "per" => feats.push(("fa-reflow-language", 1)),
        "zh" | "zho" => {
            if lower.contains("hant")
                || lower.contains("-tw")
                || lower.contains("-hk")
                || lower.contains("-mo")
            {
                feats.push(("tcn-reflow-language", 1));
            } else {
                feats.push(("cn-reflow-language", 1));
            }
        }
        "hi" | "ta" | "ml" | "mr" | "gu" | "bn" | "te" | "kn" | "pa" => {
            feats.push(("reflow-language", 3));
        }
        _ => {}
    }
    if has_mixed_writing {
        feats.push(("yj_mixed_writing_mode", 1));
    }
    feats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rich_opf_metadata_and_pronunciation() {
        let opf = r##"<?xml version="1.0"?>
            <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
                <metadata>
                    <dc:title id="t1">The Way of Kings</dc:title>
                    <meta refines="#t1" property="file-as">Way of Kings, The</meta>
                    <dc:creator id="a1">Brandon Sanderson</dc:creator>
                    <meta refines="#a1" property="file-as">Sanderson, Brandon</meta>
                    <dc:creator id="i1">Michael Whelan</dc:creator>
                    <meta refines="#i1" property="role">ill</meta>
                    <dc:publisher>Tor Books</dc:publisher>
                    <dc:description>&lt;p&gt;Epic &lt;b&gt;fantasy&lt;/b&gt;.&lt;/p&gt;</dc:description>
                    <dc:date>2010-08-31</dc:date>
                    <meta property="rendition:layout">pre-paginated</meta>
                </metadata>
            </package>"##;
        let doc = roxmltree::Document::parse(opf).unwrap();
        let meta = parse_opf_rich_metadata(&doc);
        assert_eq!(meta.publisher.as_deref(), Some("Tor Books"));
        assert_eq!(meta.description.as_deref(), Some("Epic fantasy."));
        assert_eq!(meta.issue_date.as_deref(), Some("2010-08-31"));
        assert_eq!(meta.illustrator.as_deref(), Some("Michael Whelan"));
        assert_eq!(
            meta.title_pronunciation.as_deref(),
            Some("Way of Kings, The")
        );
        assert_eq!(
            meta.author_pronunciation.as_deref(),
            Some("Sanderson, Brandon")
        );
        assert!(meta.is_fixed_layout);
    }

    #[test]
    fn parses_rich_css_colors_borders_typography_bidi_and_emphasis() {
        let css = r#"
            color: #112233;
            background-color: #edf2fa;
            border: 1.5pt solid #335599;
            border-radius: 4pt;
            padding: 6pt 12pt;
            font-variant: small-caps;
            letter-spacing: 0.08em;
            page-break-inside: avoid;
            hyphens: auto;
            writing-mode: vertical-rl;
            direction: rtl;
            unicode-bidi: isolate;
            text-combine-upright: all;
            text-emphasis-style: filled sesame;
            list-style-type: upper-roman;
        "#;
        let p = parse_rich_css_declarations(css);
        assert_eq!(p.text_color, Some(0xFF11_2233));
        assert_eq!(p.bg_color, Some(0xFFED_F2FA));
        assert_eq!(p.border_all.unwrap().style_sid, 328);
        assert_eq!(p.border_radius_pt_x10, Some(40));
        assert_eq!(p.padding_pt_x10, Some([60, 120, 60, 120]));
        assert_eq!(p.small_caps, Some(1));
        assert_eq!(p.letterspacing_milli_em, Some(80));
        assert_eq!(p.break_inside, Some(353));
        assert_eq!(p.keep_lines_together, Some(true));
        assert_eq!(p.hyphens, Some(true));
        assert_eq!(p.writing_mode_sid, Some(559));
        assert_eq!(p.direction_sid, Some(375));
        assert_eq!(p.bidi_unicode_sid, Some(676));
        assert_eq!(p.text_combine_upright, Some(true));
        assert_eq!(p.text_emphasis_style_sid, Some(734));
    }

    #[test]
    fn parses_ruby_furigana_and_font_face_declarations() {
        let html = "<ruby><rb>漢字</rb><rp>(</rp><rt>かんじ</rt><rp>)</rp></ruby>";
        let dom = parse_document(RcDom::default(), ParseOpts::default())
            .from_utf8()
            .read_from(&mut Cursor::new(html.as_bytes()))
            .unwrap();
        fn find_ruby(n: &Handle) -> Option<Handle> {
            if dom_tag(n).as_deref() == Some("ruby") {
                return Some(n.clone());
            }
            for c in n.children.borrow().iter() {
                if let Some(f) = find_ruby(c) {
                    return Some(f);
                }
            }
            None
        }
        let segs = parse_ruby_dom(&find_ruby(&dom.document).unwrap());
        assert_eq!(
            segs,
            vec![RubySegment {
                base_text: "漢字".into(),
                ruby_text: "かんじ".into()
            }]
        );

        let css = r#"@font-face { font-family: "Bookerly Custom"; font-style: italic; font-weight: 700; src: url('../fonts/bookerly.otf') format('opentype'); }"#;
        let specs = extract_font_face_declarations(css, "OEBPS/styles/main.css");
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].family, "Bookerly Custom");
        assert!(specs[0].italic && specs[0].bold);
        assert_eq!(specs[0].zip_path, "OEBPS/fonts/bookerly.otf");
    }

    #[test]
    fn classifies_footnotes_and_language_reflow_features() {
        assert!(is_footnote_ref_link(
            Some("noteref"),
            None,
            &[],
            "1",
            "ch1.xhtml#fn1"
        ));
        assert!(is_footnote_ref_link(
            None,
            None,
            &[],
            "[2]",
            "notes.xhtml#ftn2"
        ));
        assert_eq!(
            classify_footnote_target("aside", Some("rearnote"), None, &[], None),
            Some(FootnoteRole::Endnote)
        );
        let ja = language_reflow_features("ja-JP", true, true);
        assert!(ja.contains(&("jpvertical-reflow-language", 2)));
        assert!(ja.contains(&("yj_mixed_writing_mode", 1)));
        assert_eq!(
            language_reflow_features("zh-Hant", false, false),
            vec![("tcn-reflow-language", 1)]
        );
        assert_eq!(
            language_reflow_features("ar", false, false),
            vec![("ar-reflow-language", 1)]
        );
    }

    #[test]
    fn maps_verified_yj_symbols_for_text_transform_clear_and_font_locations() {
        assert_eq!(
            parse_rich_css_declarations("text-transform: uppercase;").text_transform_sid,
            Some(372)
        );
        assert_eq!(
            parse_rich_css_declarations("text-transform: lowercase;").text_transform_sid,
            Some(373)
        );
        assert_eq!(
            parse_rich_css_declarations("text-transform: capitalize;").text_transform_sid,
            Some(374)
        );
        assert_eq!(
            parse_rich_css_declarations("text-transform: none;").text_transform_sid,
            Some(349)
        );
        assert_eq!(
            parse_rich_css_declarations("clear: left;").clear_sid,
            Some(59)
        );
        assert_eq!(
            parse_rich_css_declarations("clear: right;").clear_sid,
            Some(61)
        );
        assert_eq!(
            parse_rich_css_declarations("clear: both;").clear_sid,
            Some(421)
        );

        let tmp =
            std::env::temp_dir().join(format!("kindle-rich-fonts-{}.zip", uuid::Uuid::new_v4()));
        {
            use std::io::Write as _;
            let f = File::create(&tmp).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default();
            z.start_file("OEBPS/fonts/a.ttf", opt).unwrap();
            z.write_all(&[0x00, 0x01, 0x00, 0x00, 0, 1, 2, 3, 4, 5, 6, 7])
                .unwrap();
            z.start_file("OEBPS/fonts/b.otf", opt).unwrap();
            z.write_all(b"OTTO\x00\x01\x02\x03\x04\x05\x06\x07")
                .unwrap();
            z.start_file("OEBPS/fonts/bad.woff", opt).unwrap();
            z.write_all(b"wOFF\x00\x01\x02\x03\x04\x05\x06\x07")
                .unwrap();
            z.finish().unwrap();
        }
        let mut archive = zip::ZipArchive::new(File::open(&tmp).unwrap()).unwrap();
        let fonts = load_embedded_fonts(
            &mut archive,
            &[
                FontFaceSpec {
                    family: "SerifA".into(),
                    italic: false,
                    bold: false,
                    zip_path: "OEBPS/fonts/a.ttf".into(),
                },
                FontFaceSpec {
                    family: "SerifB".into(),
                    italic: true,
                    bold: true,
                    zip_path: "OEBPS/fonts/b.otf".into(),
                },
                FontFaceSpec {
                    family: "BadFont".into(),
                    italic: false,
                    bold: false,
                    zip_path: "OEBPS/fonts/bad.woff".into(),
                },
            ],
        );
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(fonts.len(), 2);
        assert_eq!(fonts[0].kfx_location, "resource/font0.ttf");
        assert_eq!(fonts[1].kfx_location, "resource/font1.otf");
    }

    #[test]
    fn parses_radial_gradient_bg_image_url_rgba_shadows_and_column_count() {
        let radial_css = r#"
            background: radial-gradient(circle, #fde047 0%, #ea580c 100%);
            background-color: #fed7aa;
            box-shadow: 3pt 3pt 6pt rgba(15, 23, 42, 0.35);
            text-shadow: 1pt 1pt 2pt rgba(0, 0, 0, 0.45);
            column-count: 2;
        "#;
        let p = parse_rich_css_declarations(radial_css);
        assert_eq!(
            p.bg_gradient.as_ref().map(|g| g.kind),
            Some(crate::engine::kfx_extras::GradientKind::Radial)
        );
        assert_eq!(p.bg_color, Some(0xFFFE_D7AA));
        let bsh = p.box_shadow.expect("parsed box-shadow");
        assert_eq!(bsh.offset_x_pt_x10, 30);
        assert_eq!(bsh.offset_y_pt_x10, 30);
        assert_eq!(bsh.blur_pt_x10, 60);
        assert_eq!(bsh.color & 0x00FF_FFFF, 0x000F_172A);
        assert_ne!(bsh.color >> 24, 0xFF);
        let tsh = p.text_shadow.expect("parsed text-shadow");
        assert_eq!(tsh.color & 0x00FF_FFFF, 0x0000_0000);
        assert!(tsh.color >> 24 > 100 && tsh.color >> 24 < 130);
        assert_eq!(p.column_count, Some(2));

        let url_css = r#"
            background-image: url("images/backdrop1.jpg");
            background-color: rgba(37, 99, 235, 0.12);
        "#;
        let u = parse_rich_css_declarations(url_css);
        assert_eq!(
            u.background_image_href.as_deref(),
            Some("images/backdrop1.jpg")
        );
        assert_eq!(u.bg_color.unwrap() & 0x00FF_FFFF, 0x0025_63EB);
        assert!(u.bg_color.unwrap() >> 24 < 40);

        let shorthand = parse_rich_css_declarations(
            "background: url('../images/hero.png') no-repeat center #f1f5f9;",
        );
        assert_eq!(
            shorthand.background_image_href.as_deref(),
            Some("../images/hero.png")
        );
        assert_eq!(shorthand.bg_color, Some(0xFFF1_F5F9));

        // Invalid KFX landmark $408 (EndOfContent / erl) must not emit a KFX symbol
        assert_eq!(LandmarkKind::EndOfContent.kfx_symbol(), None);
        assert_eq!(LandmarkKind::from_epub_type("erl"), None);
        assert_eq!(LandmarkKind::Cover.kfx_symbol(), Some(233));
        assert_eq!(LandmarkKind::Toc.kfx_symbol(), Some(212));
        assert_eq!(LandmarkKind::StartOfContent.kfx_symbol(), Some(396));
    }

    #[test]
    fn parses_epub3_collections_with_refines_and_prefers_series_over_set() {
        let opf = r##"<?xml version="1.0"?>
            <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
                <metadata>
                    <dc:title>Edgedancer</dc:title>
                    <meta property="belongs-to-collection" id="c1">Tor Box Set</meta>
                    <meta refines="#c1" property="collection-type">set</meta>
                    <meta refines="#c1" property="group-position">99</meta>
                    <meta property="belongs-to-collection" id="c2">The Stormlight Archive</meta>
                    <meta refines="#c2" property="collection-type">series</meta>
                    <meta refines="#c2" property="group-position">02.50</meta>
                </metadata>
            </package>"##;
        let doc = roxmltree::Document::parse(opf).unwrap();
        let meta = parse_opf_rich_metadata(&doc);
        assert_eq!(meta.series_name.as_deref(), Some("The Stormlight Archive"));
        assert_eq!(meta.series_position.as_deref(), Some("2.5"));

        // Must not steal group-position from an unrelated `set` collection when `series` has none
        let opf_no_pos = r##"<?xml version="1.0"?>
            <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
                <metadata>
                    <dc:title>Dawnshard</dc:title>
                    <meta property="belongs-to-collection" id="c1">Tor Box Set</meta>
                    <meta refines="#c1" property="collection-type">set</meta>
                    <meta refines="#c1" property="group-position">99</meta>
                    <meta property="belongs-to-collection" id="c2">The Stormlight Archive</meta>
                    <meta refines="#c2" property="collection-type">series</meta>
                </metadata>
            </package>"##;
        let doc2 = roxmltree::Document::parse(opf_no_pos).unwrap();
        let meta2 = parse_opf_rich_metadata(&doc2);
        assert_eq!(meta2.series_name.as_deref(), Some("The Stormlight Archive"));
        assert_eq!(meta2.series_position, None);

        // EPUB 2 calibre:series + calibre:series_index normalization
        let opf_v2 = r##"<?xml version="1.0"?>
            <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="2.0">
                <metadata>
                    <dc:title>The Way of Kings</dc:title>
                    <meta name="calibre:series" content="The Stormlight Archive"/>
                    <meta name="calibre:series_index" content="01.0"/>
                </metadata>
            </package>"##;
        let doc3 = roxmltree::Document::parse(opf_v2).unwrap();
        let meta3 = parse_opf_rich_metadata(&doc3);
        assert_eq!(meta3.series_name.as_deref(), Some("The Stormlight Archive"));
        assert_eq!(meta3.series_position.as_deref(), Some("1"));
    }
}
