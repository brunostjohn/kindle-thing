use crate::engine::books::{percent_decode, resolve_zip_relative};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use std::{
    collections::HashMap,
    fs::File,
    io::{Cursor, Read},
};

const MAX_EMBEDDED_FONT_BYTES: usize = 16 * 1024 * 1024;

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

    // Collect EPUB 3 refines maps (id -> role / file-as)
    let mut refined_role: HashMap<String, String> = HashMap::new();
    let mut refined_file_as: HashMap<String, String> = HashMap::new();
    for child in meta_node.children().filter(|n| n.is_element()) {
        if child.tag_name().name() != "meta" {
            continue;
        }
        let prop = child.attribute("property").unwrap_or("").trim();
        let refines = child
            .attribute("refines")
            .map(|r| r.trim().trim_start_matches('#').to_owned());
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
            "belongs-to-collection" if !val.is_empty() && meta.series_name.is_none() => {
                meta.series_name = Some(val.to_owned());
            }
            "group-position" if !val.is_empty() && meta.series_position.is_none() => {
                meta.series_position = Some(val.to_owned());
            }
            _ => {}
        }
        // EPUB 2 / Calibre / Kindle legacy metadata tags
        let name_attr = child.attribute("name").unwrap_or("").trim();
        let content_attr = child.attribute("content").unwrap_or("").trim();
        if name_attr.eq_ignore_ascii_case("calibre:series")
            && !content_attr.is_empty()
            && meta.series_name.is_none()
        {
            meta.series_name = Some(content_attr.to_owned());
        }
        if name_attr.eq_ignore_ascii_case("calibre:series_index")
            && !content_attr.is_empty()
            && meta.series_position.is_none()
        {
            meta.series_position = Some(content_attr.to_owned());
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
    pub const fn kfx_symbol(self) -> u32 {
        match self {
            Self::Cover => 233,
            Self::Toc => 212,
            Self::StartOfContent => 396,
            Self::TitlePage => 397,
            Self::Acknowledgements => 398,
            Self::Preface => 399,
            Self::ListOfIllustrations => 400,
            Self::ListOfTables => 401,
            Self::Glossary => 404,
            Self::FrontMatter => 405,
            Self::BodyMatter => 406,
            Self::BackMatter => 407,
            Self::EndOfContent => 408,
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
                "erl" => Some(Self::EndOfContent),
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
    let decoded = percent_decode(path);
    let mut buf = Vec::new();
    if let Ok(mut f) = archive.by_name(path)
        && f.read_to_end(&mut buf).is_ok()
    {
        return Some(buf);
    }
    buf.clear();
    if let Ok(mut f) = archive.by_name(&decoded)
        && f.read_to_end(&mut buf).is_ok()
    {
        return Some(buf);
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

fn dom_tag(node: &Handle) -> Option<String> {
    if let NodeData::Element { name, .. } = &node.data {
        Some(name.local.as_ref().to_ascii_lowercase())
    } else {
        None
    }
}

fn dom_attr(node: &Handle, attr_name: &str) -> Option<String> {
    if let NodeData::Element { attrs, .. } = &node.data {
        for a in attrs.borrow().iter() {
            if a.name.local.as_ref().eq_ignore_ascii_case(attr_name) {
                return Some(a.value.to_string());
            }
        }
    }
    None
}

fn dom_text(node: &Handle, out: &mut String) {
    match &node.data {
        NodeData::Text { contents } => out.push_str(&contents.borrow()),
        NodeData::Element { .. } | NodeData::Document => {
            for ch in node.children.borrow().iter() {
                dom_text(ch, out);
            }
        }
        _ => {}
    }
}

fn find_nav_by_type(node: &Handle, target_type: &str) -> Option<Handle> {
    if dom_tag(node).as_deref() == Some("nav") {
        let ty = dom_attr(node, "epub:type")
            .or_else(|| dom_attr(node, "type"))
            .or_else(|| dom_attr(node, "role"))
            .unwrap_or_default()
            .to_ascii_lowercase();
        if ty
            .split_whitespace()
            .any(|t| t == target_type || t == format!("doc-{target_type}"))
        {
            return Some(node.clone());
        }
    }
    for ch in node.children.borrow().iter() {
        if let Some(found) = find_nav_by_type(ch, target_type) {
            return Some(found);
        }
    }
    None
}

fn collect_nav_anchors(
    node: &Handle,
    base_doc: &str,
    out: &mut Vec<(String, String, Option<String>)>,
) {
    if dom_tag(node).as_deref() == Some("a")
        && let Some(href) = dom_attr(node, "href")
        && !href.trim().is_empty()
    {
        let mut label = String::new();
        dom_text(node, &mut label);
        let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
        let epub_type = dom_attr(node, "epub:type").or_else(|| dom_attr(node, "type"));
        if !label.is_empty() {
            out.push((label, resolve_nav_href(base_doc, &href), epub_type));
        }
        return;
    }
    for ch in node.children.borrow().iter() {
        collect_nav_anchors(ch, base_doc, out);
    }
}

/// Parse EPUB 3 `<nav epub:type="page-list">` or EPUB 2 NCX `<pageList>`.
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
        if let Ok(doc) = roxmltree::Document::parse(&xml)
            && let Some(pl) = doc
                .descendants()
                .find(|n| n.tag_name().name() == "pageList")
        {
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
                    .map(|s| resolve_nav_href(path, s))
                    .unwrap_or_default();
                if !label.is_empty() && !src.is_empty() {
                    out.push(NavLinkEntry { label, href: src });
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
    }
    Vec::new()
}

/// Parse EPUB 3 `<nav epub:type="loi">`, `<nav epub:type="lot">`, `<nav epub:type="page-list">`, etc.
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
    let html = String::from_utf8_lossy(&bytes);
    let Ok(dom) = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(html.as_bytes()))
    else {
        return Vec::new();
    };
    let Some(nav) = find_nav_by_type(&dom.document, nav_epub_type) else {
        return Vec::new();
    };
    let mut raw = Vec::new();
    collect_nav_anchors(&nav, path, &mut raw);
    raw.into_iter()
        .map(|(label, href, _)| NavLinkEntry { label, href })
        .collect()
}

/// Parse EPUB 3 `<nav epub:type="landmarks">` and merge with EPUB 2 OPF `<guide>`.
pub fn parse_landmarks(
    archive: &mut zip::ZipArchive<File>,
    nav_path: Option<&str>,
    opf_doc: &roxmltree::Document<'_>,
    opf_path: &str,
) -> Vec<LandmarkEntry> {
    let mut entries: Vec<LandmarkEntry> = Vec::new();
    let mut seen_kinds = std::collections::HashSet::new();

    if let Some(path) = nav_path
        && let Some(bytes) = read_zip_bytes(archive, path)
    {
        let html = String::from_utf8_lossy(&bytes);
        if let Ok(dom) = parse_document(RcDom::default(), ParseOpts::default())
            .from_utf8()
            .read_from(&mut Cursor::new(html.as_bytes()))
            && let Some(nav) = find_nav_by_type(&dom.document, "landmarks")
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
    pub format_sid: u32,
    pub kfx_location: String,
    pub bytes: Vec<u8>,
}

pub fn extract_font_face_declarations(css: &str, css_path: &str) -> Vec<FontFaceSpec> {
    let mut specs = Vec::new();
    let lower = css.to_ascii_lowercase();
    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find("@font-face") {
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
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "font-family" => {
                    family = val
                        .trim_matches(|c| c == '"' || c == '\'' || c == ' ')
                        .to_owned();
                }
                "font-style" => {
                    let lv = val.to_ascii_lowercase();
                    italic = lv.contains("italic") || lv.contains("oblique");
                }
                "font-weight" => {
                    let lv = val.to_ascii_lowercase();
                    bold = lv.contains("bold") || lv.parse::<u32>().is_ok_and(|n| n >= 600);
                }
                "src" => {
                    // Pick the first url(...) pointing to .ttf or .otf
                    let mut rest = val;
                    while let Some(u) = rest.to_ascii_lowercase().find("url(") {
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
                        let lc = candidate.to_ascii_lowercase();
                        if lc.ends_with(".ttf") || lc.ends_with(".otf") {
                            url_href = candidate.to_owned();
                            break;
                        }
                        if url_href.is_empty() && !candidate.is_empty() {
                            url_href = candidate.to_owned();
                        }
                        rest = &after[end + 1..];
                    }
                }
                _ => {}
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
        let (ext, format_sid) = if &bytes[0..4] == b"OTTO" {
            ("otf", 290u32)
        } else if bytes.starts_with(&[0x00, 0x01, 0x00, 0x00]) || &bytes[0..4] == b"true" {
            ("ttf", 289u32)
        } else {
            continue;
        };
        let kfx_location = format!("fonts/f{}.{ext}", out.len());
        out.push(EmbeddedFont {
            family: spec.family.clone(),
            italic: spec.italic,
            bold: spec.bold,
            format_sid,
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
        let l = c.to_ascii_lowercase();
        l.contains("noteref")
            || l.contains("footnote")
            || l.contains("fnref")
            || l.contains("endnote")
    }) {
        return true;
    }
    // EPUB 2 heuristic: short numeric/symbolic link pointing to a #fn / #note / #ftn anchor
    if let Some((_, frag)) = href.split_once('#') {
        let lf = frag.to_ascii_lowercase();
        let looks_like_note_frag = lf.starts_with("fn")
            || lf.starts_with("ftn")
            || lf.starts_with("note")
            || lf.starts_with("endnote")
            || lf.starts_with("en_")
            || lf.contains("footnote");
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
            match tok.to_ascii_lowercase().as_str() {
                "footnote" | "note" => return Some(FootnoteRole::Footnote),
                "rearnote" | "endnote" => return Some(FootnoteRole::Endnote),
                "chapternote" => return Some(FootnoteRole::ChapterNote),
                "sidenote" | "marginalia" => return Some(FootnoteRole::Sidenote),
                _ => {}
            }
        }
    }
    if let Some(r) = role {
        match r.to_ascii_lowercase().as_str() {
            "doc-footnote" => return Some(FootnoteRole::Footnote),
            "doc-endnote" | "doc-rearnote" => return Some(FootnoteRole::Endnote),
            _ => {}
        }
    }
    if tag == "aside" {
        return Some(FootnoteRole::Footnote);
    }
    for c in classes {
        let l = c.to_ascii_lowercase();
        if l.contains("endnote") || l.contains("rearnote") {
            return Some(FootnoteRole::Endnote);
        }
        if l.contains("sidenote") {
            return Some(FootnoteRole::Sidenote);
        }
        if l.contains("footnote") || l == "fn" || l == "note" {
            return Some(FootnoteRole::Footnote);
        }
    }
    if let Some(id_str) = id {
        let l = id_str.to_ascii_lowercase();
        if l.starts_with("endnote") || l.starts_with("rearnote") {
            return Some(FootnoteRole::Endnote);
        }
        if l.starts_with("fn") || l.starts_with("ftn") || l.starts_with("footnote") {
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
    pub clear_sid: Option<u32>,        // $59 left, $61 right, $379 both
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
}

fn parse_pt_x10(val: &str) -> Option<u16> {
    let s = val.trim().to_ascii_lowercase();
    if s == "0" {
        return Some(0);
    }
    let pt = if let Some(n) = s.strip_suffix("pt") {
        n.trim().parse::<f64>().ok()?
    } else if let Some(n) = s.strip_suffix("px") {
        n.trim().parse::<f64>().ok()? * 0.75
    } else if let Some(n) = s.strip_suffix("em").or_else(|| s.strip_suffix("rem")) {
        n.trim().parse::<f64>().ok()? * 12.0
    } else if s == "thin" {
        0.5
    } else if s == "medium" {
        1.0
    } else if s == "thick" {
        2.0
    } else {
        return None;
    };
    Some((pt.clamp(0.0, 200.0) * 10.0).round() as u16)
}

fn parse_signed_pt_x10(val: &str) -> Option<i16> {
    let s = val.trim().to_ascii_lowercase();
    let neg = s.starts_with('-');
    let mag = parse_pt_x10(s.trim_start_matches(['-', '+']))?;
    let v = mag.min(i16::MAX as u16) as i16;
    Some(if neg { -v } else { v })
}

fn parse_border_shorthand(val: &str) -> Option<BorderStyleSpec> {
    let mut spec = BorderStyleSpec {
        color: None,
        style_sid: 0,
        width_pt_x10: 10, // 1.0pt default
    };
    for tok in val.split_whitespace() {
        let lt = tok.to_ascii_lowercase();
        match lt.as_str() {
            "solid" => spec.style_sid = 328,
            "double" => spec.style_sid = 329,
            "dashed" => spec.style_sid = 330,
            "dotted" => spec.style_sid = 331,
            "none" | "hidden" => {
                spec.style_sid = 349;
                spec.width_pt_x10 = 0;
            }
            _ => {
                if let Some(w) = parse_pt_x10(&lt) {
                    spec.width_pt_x10 = w;
                } else if let Some(c) = parse_css_color_argb(tok) {
                    spec.color = Some(c);
                }
            }
        }
    }
    if spec.style_sid != 0 {
        Some(spec)
    } else {
        None
    }
}

fn parse_shadow(val: &str) -> Option<ShadowSpec> {
    if val.trim().eq_ignore_ascii_case("none") {
        return None;
    }
    // Take first shadow if comma-separated outside parens
    let mut nums = Vec::new();
    let mut color = 0x5500_0000u32;
    for tok in val.split_whitespace() {
        if let Some(c) = parse_css_color_argb(tok) {
            color = c;
        } else if let Some(n) = parse_signed_pt_x10(tok) {
            nums.push(n);
        }
    }
    if nums.len() >= 2 {
        Some(ShadowSpec {
            color,
            offset_x_pt_x10: nums[0],
            offset_y_pt_x10: nums[1],
            blur_pt_x10: nums.get(2).copied().unwrap_or(20).unsigned_abs(),
        })
    } else {
        None
    }
}

fn parse_break_val(val: &str) -> Option<u32> {
    match val.trim() {
        "always" | "page" | "left" | "right" => Some(352),
        "avoid" | "avoid-page" | "avoid-column" => Some(353),
        "auto" => Some(383),
        _ => None,
    }
}

fn parse_emphasis_style(val: &str) -> Option<u32> {
    let l = val.trim().to_ascii_lowercase();
    let open = l.contains("open");
    if l.contains("sesame") {
        Some(if open { 735 } else { 734 })
    } else if l.contains("double-circle") {
        Some(if open { 731 } else { 730 })
    } else if l.contains("circle") {
        Some(if open { 729 } else { 728 })
    } else if l.contains("triangle") {
        Some(if open { 733 } else { 732 })
    } else if l.contains("dot") || l == "filled" || l == "open" {
        Some(if open { 727 } else { 726 })
    } else {
        None
    }
}

pub fn parse_rich_css_declarations(decls: &str) -> RichCssProps {
    let mut out = RichCssProps::default();
    for item in decls.split(';') {
        let Some((k, v)) = item.split_once(':') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let raw_val = v.split("!important").next().unwrap_or(v).trim();
        let val = raw_val.to_ascii_lowercase();

        crate::engine::kfx_extras::parse_text_flow_css(&key, &val, &mut out.text_flow);

        match key.as_str() {
            "color" => {
                if let Some(c) = parse_css_color_argb(raw_val) {
                    out.text_color = Some(c);
                }
            }
            "background-color" => {
                if let Some(c) = parse_css_color_argb(raw_val) {
                    out.bg_color = Some(c);
                    let alpha = ((c >> 24) & 0xFF) as u16;
                    if alpha < 255 {
                        out.bg_opacity_pct = Some(((alpha * 100) / 255) as u8);
                    }
                }
            }
            "background" | "background-image" => {
                if let Some(grad) = crate::engine::kfx_extras::parse_css_gradient(raw_val) {
                    out.bg_gradient = Some(grad);
                } else if let Some(c) = parse_css_color_argb(raw_val) {
                    out.bg_color = Some(c);
                }
            }
            "border" => {
                if let Some(b) = parse_border_shorthand(raw_val) {
                    out.border_all = Some(b);
                }
            }
            "border-top" => out.border_top = parse_border_shorthand(raw_val),
            "border-left" => out.border_left = parse_border_shorthand(raw_val),
            "border-bottom" => out.border_bottom = parse_border_shorthand(raw_val),
            "border-right" => out.border_right = parse_border_shorthand(raw_val),
            "border-radius" => {
                if let Some(first) = val.split_whitespace().next()
                    && let Some(r) = parse_pt_x10(first)
                {
                    out.border_radius_pt_x10 = Some(r);
                }
            }
            "padding" => {
                let parts: Vec<u16> = val.split_whitespace().filter_map(parse_pt_x10).collect();
                out.padding_pt_x10 = match parts.len() {
                    1 => Some([parts[0], parts[0], parts[0], parts[0]]),
                    2 => Some([parts[0], parts[1], parts[0], parts[1]]),
                    3 => Some([parts[0], parts[1], parts[2], parts[1]]),
                    4.. => Some([parts[0], parts[1], parts[2], parts[3]]),
                    _ => out.padding_pt_x10,
                };
            }
            "padding-top" => {
                if let Some(p) = parse_pt_x10(&val) {
                    let mut pad = out.padding_pt_x10.unwrap_or([0; 4]);
                    pad[0] = p;
                    out.padding_pt_x10 = Some(pad);
                }
            }
            "padding-right" => {
                if let Some(p) = parse_pt_x10(&val) {
                    let mut pad = out.padding_pt_x10.unwrap_or([0; 4]);
                    pad[1] = p;
                    out.padding_pt_x10 = Some(pad);
                }
            }
            "padding-bottom" => {
                if let Some(p) = parse_pt_x10(&val) {
                    let mut pad = out.padding_pt_x10.unwrap_or([0; 4]);
                    pad[2] = p;
                    out.padding_pt_x10 = Some(pad);
                }
            }
            "padding-left" => {
                if let Some(p) = parse_pt_x10(&val) {
                    let mut pad = out.padding_pt_x10.unwrap_or([0; 4]);
                    pad[3] = p;
                    out.padding_pt_x10 = Some(pad);
                }
            }
            "box-shadow" => out.box_shadow = parse_shadow(raw_val),
            "text-shadow" => out.text_shadow = parse_shadow(raw_val),
            "font-family" => {
                let first = raw_val
                    .split(',')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'');
                let lower_f = first.to_ascii_lowercase();
                if !first.is_empty()
                    && !matches!(
                        lower_f.as_str(),
                        "serif" | "sans-serif" | "monospace" | "cursive" | "fantasy" | "inherit"
                    )
                {
                    out.font_family_custom = Some(first.to_owned());
                }
            }
            "font-variant" | "font-variant-caps" => {
                if val.contains("all-small-caps") {
                    out.small_caps = Some(2);
                } else if val.contains("small-caps") {
                    out.small_caps = Some(1);
                } else if val == "normal" {
                    out.small_caps = Some(0);
                }
            }
            "text-transform" => {
                out.text_transform_sid = match val.as_str() {
                    "none" => Some(349),
                    "uppercase" => Some(366),
                    "lowercase" => Some(367),
                    "capitalize" => Some(368),
                    _ => out.text_transform_sid,
                };
            }
            "letter-spacing" => {
                if val == "normal" || val == "0" {
                    out.letterspacing_milli_em = Some(0);
                } else if let Some(n) = val.strip_suffix("em").or_else(|| val.strip_suffix("rem")) {
                    if let Ok(v) = n.trim().parse::<f64>() {
                        out.letterspacing_milli_em =
                            Some((v.clamp(-0.25, 1.5) * 1000.0).round() as i32);
                    }
                } else if let Some(n) = val.strip_suffix("px")
                    && let Ok(v) = n.trim().parse::<f64>()
                {
                    out.letterspacing_milli_em =
                        Some(((v / 16.0).clamp(-0.25, 1.5) * 1000.0).round() as i32);
                }
            }
            "hanging-punctuation" => {
                out.hang_punctuation = Some(val != "none");
            }
            "hyphens" | "-webkit-hyphens" | "adobe-hyphenate" => {
                if val == "auto" {
                    out.hyphens = Some(true);
                } else if val == "none" || val == "manual" {
                    out.hyphens = Some(false);
                }
            }
            "font-variant-ligatures" => {
                out.ligatures = Some(!val.contains("none"));
            }
            "font-kerning" => {
                out.kerning = Some(val != "none");
            }
            "page-break-before" | "break-before" => {
                out.break_before = parse_break_val(&val);
            }
            "page-break-after" | "break-after" => {
                out.break_after = parse_break_val(&val);
            }
            "page-break-inside" | "break-inside" => {
                out.break_inside = parse_break_val(&val);
                if out.break_inside == Some(353) {
                    out.keep_lines_together = Some(true);
                }
            }
            "float" => {
                out.float_sid = match val.as_str() {
                    "left" => Some(59),
                    "right" => Some(61),
                    _ => None,
                };
            }
            "clear" => {
                out.clear_sid = match val.as_str() {
                    "left" => Some(59),
                    "right" => Some(61),
                    "both" => Some(379),
                    _ => None,
                };
            }
            "writing-mode" | "-epub-writing-mode" | "-webkit-writing-mode" => {
                out.writing_mode_sid = match val.as_str() {
                    "vertical-rl" => Some(559),
                    "vertical-lr" => Some(558),
                    "horizontal-tb" => Some(557),
                    _ => out.writing_mode_sid,
                };
            }
            "direction" => {
                out.direction_sid = match val.as_str() {
                    "rtl" => Some(375),
                    "ltr" => Some(376),
                    _ => out.direction_sid,
                };
            }
            "unicode-bidi" => {
                out.bidi_unicode_sid = match val.as_str() {
                    "embed" => Some(675),
                    "isolate" => Some(676),
                    "bidi-override" | "override" => Some(677),
                    "isolate-override" => Some(678),
                    "plaintext" => Some(679),
                    _ => out.bidi_unicode_sid,
                };
            }
            "text-combine-upright" | "-epub-text-combine" | "-webkit-text-combine" => {
                out.text_combine_upright = Some(val != "none");
            }
            "text-emphasis"
            | "text-emphasis-style"
            | "-epub-text-emphasis"
            | "-epub-text-emphasis-style"
            | "-webkit-text-emphasis"
            | "-webkit-text-emphasis-style" => {
                if let Some(s) = parse_emphasis_style(&val) {
                    out.text_emphasis_style_sid = Some(s);
                }
            }
            "text-emphasis-color" | "-epub-text-emphasis-color" | "-webkit-text-emphasis-color" => {
                if let Some(c) = parse_css_color_argb(raw_val) {
                    out.text_emphasis_color = Some(c);
                }
            }
            "border-collapse" => {
                out.border_collapse = Some(val == "collapse");
            }
            "vertical-align" => {
                out.vertical_align_sid = match val.as_str() {
                    "top" | "text-top" => Some(58),
                    "middle" => Some(320),
                    "bottom" | "text-bottom" => Some(60),
                    _ => out.vertical_align_sid,
                };
            }
            "list-style-type" | "list-style" => {
                for tok in val.split_whitespace() {
                    if let Some(kind) = crate::engine::kfx_extras::parse_css_list_style_type(tok) {
                        out.list_style_type = Some(kind);
                    }
                    if let Some(pos) = crate::engine::kfx_extras::parse_css_list_style_position(tok)
                    {
                        out.list_style_position_sid = Some(pos);
                    }
                }
            }
            "list-style-position" => {
                out.list_style_position_sid =
                    crate::engine::kfx_extras::parse_css_list_style_position(&val);
            }
            _ => {}
        }
    }
    out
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
                match name.local.as_ref().to_ascii_lowercase().as_str() {
                    "rp" => {} // Ignore fallback parentheses
                    "rb" => {
                        dom_text(child, &mut pending_base);
                    }
                    "rt" | "rtc" => {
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
                    }
                    _ => {
                        dom_text(child, &mut pending_base);
                    }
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
}
