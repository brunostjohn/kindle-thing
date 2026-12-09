use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use kt_core::{
    dom_util::dom_text,
    text::collapse_whitespace,
    zip_util::{read_zip_entry, resolve_zip_relative},
};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use rustc_hash::FxHashSet;
use std::{fs::File, io::Cursor};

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
                let label = collapse_whitespace(&label);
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

pub fn parse_nav_list_entries_from_dom(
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

pub fn parse_page_list_from_ncx_doc(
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
            .map(collapse_whitespace)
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

pub fn parse_landmarks_from_dom(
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
        && let Some(bytes) = read_zip_entry(archive, path)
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
    let Some(bytes) = read_zip_entry(archive, path) else {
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
        let bytes = read_zip_entry(archive, path)?;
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
