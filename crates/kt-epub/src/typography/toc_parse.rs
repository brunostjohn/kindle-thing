use super::{
    excerpt::{MAX_DOM_WALK_DEPTH, collect_dom_plain_text},
    inspect::MAX_TOC_ENTRIES,
    types::TocEntry,
};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use kt_core::{
    dom_util::{dom_attr, dom_tag},
    text::collapse_whitespace,
    zip_util::resolve_zip_relative,
};
use markup5ever_rcdom::{Handle, RcDom};
use std::io::Cursor;

fn resolve_nav_href(base_doc: &str, href: &str) -> String {
    let trimmed = href.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(frag) = trimmed.strip_prefix('#') {
        return format!("{base_doc}#{frag}");
    }
    let (doc_part, frag_opt) = match trimmed.split_once('#') {
        Some((p, f)) if !f.is_empty() => (p, Some(f)),
        Some((p, _)) => (p, None),
        None => (trimmed, None),
    };
    let resolved = resolve_zip_relative(base_doc, doc_part);
    match frag_opt {
        Some(frag) => format!("{resolved}#{frag}"),
        None => resolved,
    }
}

pub(super) fn parse_epub3_nav_toc(bytes: &[u8], nav_path: &str) -> Vec<TocEntry> {
    let html = String::from_utf8_lossy(bytes);
    let Ok(dom) = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(html.as_bytes()))
    else {
        return Vec::new();
    };
    let Some(toc_nav) = find_toc_nav_node(&dom.document) else {
        return Vec::new();
    };
    let Some(list_node) = find_first_list_node(&toc_nav) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    parse_nav_list_recursive(&list_node, nav_path, 0, &mut entries);
    entries
}

fn find_toc_nav_node(root: &Handle) -> Option<Handle> {
    fn search_explicit(node: &Handle, depth: usize) -> Option<Handle> {
        if depth >= MAX_DOM_WALK_DEPTH {
            return None;
        }
        if dom_tag(node).as_deref() == Some("nav") {
            let epub_type = dom_attr(node, "epub:type")
                .or_else(|| dom_attr(node, "type"))
                .unwrap_or_default()
                .to_ascii_lowercase();
            let role = dom_attr(node, "role")
                .unwrap_or_default()
                .to_ascii_lowercase();
            if epub_type.split_whitespace().any(|t| t == "toc")
                || role.split_whitespace().any(|r| r == "doc-toc")
            {
                return Some(node.clone());
            }
        }
        for child in node.children.borrow().iter() {
            if let Some(found) = search_explicit(child, depth + 1) {
                return Some(found);
            }
        }
        None
    }

    fn search_fallback(node: &Handle, depth: usize) -> Option<Handle> {
        if depth >= MAX_DOM_WALK_DEPTH {
            return None;
        }
        if dom_tag(node).as_deref() == Some("nav") {
            let epub_type = dom_attr(node, "epub:type")
                .or_else(|| dom_attr(node, "type"))
                .unwrap_or_default()
                .to_ascii_lowercase();
            let excluded = epub_type
                .split_whitespace()
                .any(|t| matches!(t, "landmarks" | "page-list" | "loi" | "lot" | "loa" | "lov"));
            if !excluded && find_first_list_node(node).is_some() {
                return Some(node.clone());
            }
        }
        for child in node.children.borrow().iter() {
            if let Some(found) = search_fallback(child, depth + 1) {
                return Some(found);
            }
        }
        None
    }

    search_explicit(root, 0).or_else(|| search_fallback(root, 0))
}

fn find_first_list_node(node: &Handle) -> Option<Handle> {
    fn inner(node: &Handle, depth: usize) -> Option<Handle> {
        if depth >= MAX_DOM_WALK_DEPTH {
            return None;
        }
        for child in node.children.borrow().iter() {
            if matches!(dom_tag(child).as_deref(), Some("ol" | "ul")) {
                return Some(child.clone());
            }
            if let Some(found) = inner(child, depth + 1) {
                return Some(found);
            }
        }
        None
    }
    inner(node, 0)
}

fn collect_li_link_or_span(
    node: &Handle,
    nav_path: &str,
    out_title: &mut String,
    out_href: &mut String,
) {
    fn inner(
        node: &Handle,
        nav_path: &str,
        out_title: &mut String,
        out_href: &mut String,
        depth: usize,
    ) {
        if depth >= MAX_DOM_WALK_DEPTH {
            return;
        }
        for child in node.children.borrow().iter() {
            let Some(tag) = dom_tag(child) else {
                continue;
            };
            match tag.as_str() {
                "ol" | "ul" => continue,
                "a" if out_href.is_empty() => {
                    out_title.clear();
                    collect_dom_plain_text(child, out_title, false);
                    if let Some(href) = dom_attr(child, "href") {
                        let trimmed = href.trim();
                        if !trimmed.is_empty() {
                            *out_href = resolve_nav_href(nav_path, trimmed);
                        }
                    }
                }
                "span" if out_title.is_empty() => {
                    collect_dom_plain_text(child, out_title, false);
                }
                "div" | "p" | "em" | "strong" | "i" | "b" if out_href.is_empty() => {
                    inner(child, nav_path, out_title, out_href, depth + 1);
                }
                _ => {}
            }
        }
    }
    inner(node, nav_path, out_title, out_href, 0);
}

fn parse_nav_list_recursive(
    list_node: &Handle,
    nav_path: &str,
    depth: usize,
    out: &mut Vec<TocEntry>,
) {
    if depth > 16 || out.len() >= MAX_TOC_ENTRIES {
        return;
    }
    for child in list_node.children.borrow().iter() {
        if out.len() >= MAX_TOC_ENTRIES {
            return;
        }
        if dom_tag(child).as_deref() != Some("li") {
            continue;
        }
        let mut raw_title = String::new();
        let mut href = String::new();
        collect_li_link_or_span(child, nav_path, &mut raw_title, &mut href);
        let nested_lists: Vec<Handle> = child
            .children
            .borrow()
            .iter()
            .filter(|c| matches!(dom_tag(c).as_deref(), Some("ol" | "ul")))
            .cloned()
            .collect();

        let title = collapse_whitespace(&raw_title);
        let child_depth = if !title.is_empty() && (!href.is_empty() || !nested_lists.is_empty()) {
            out.push(TocEntry { title, href, depth });
            depth + 1
        } else {
            depth
        };

        for nested in &nested_lists {
            parse_nav_list_recursive(nested, nav_path, child_depth, out);
        }
    }
}

pub(super) fn parse_epub2_ncx_toc(bytes: &[u8], ncx_path: &str) -> Vec<TocEntry> {
    let xml = String::from_utf8_lossy(bytes);
    let Ok(doc) = roxmltree::Document::parse(&xml) else {
        return Vec::new();
    };
    let Some(nav_map) = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "navMap")
    else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    parse_ncx_nav_points(nav_map, ncx_path, 0, &mut entries);
    entries
}

fn parse_ncx_nav_points(
    parent: roxmltree::Node<'_, '_>,
    ncx_path: &str,
    depth: usize,
    out: &mut Vec<TocEntry>,
) {
    if depth > 16 || out.len() >= MAX_TOC_ENTRIES {
        return;
    }
    for node in parent
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "navPoint")
    {
        if out.len() >= MAX_TOC_ENTRIES {
            return;
        }
        let title = node
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "navLabel")
            .and_then(|nl| {
                nl.descendants()
                    .find(|n| n.is_element() && n.tag_name().name() == "text")
            })
            .and_then(|t| t.text())
            .map(collapse_whitespace)
            .unwrap_or_default();
        let href = node
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "content")
            .and_then(|c| c.attribute("src"))
            .map(|s| resolve_nav_href(ncx_path, s.trim()))
            .unwrap_or_default();
        let child_depth = if !title.is_empty() {
            out.push(TocEntry { title, href, depth });
            depth + 1
        } else {
            depth
        };
        parse_ncx_nav_points(node, ncx_path, child_depth, out);
    }
}
