use super::css_sheet::{collect_plain_text, elem_attr, elem_tag_eq};
use super::inline_walk::resolve_link_href;
use super::types::TocEntry;
use crate::epub_rich::contains_ascii_ignore_case;
use kt_core::text::collapse_whitespace;
use markup5ever_rcdom::{Handle, NodeData};

pub(super) const MAX_TOC_DEPTH: usize = 64;

pub(super) fn parse_nav_toc_from_dom(doc: &Handle, nav_path: &str) -> Vec<TocEntry> {
    let Some(toc_nav) = find_toc_nav(doc) else {
        return Vec::new();
    };
    for child in toc_nav.children.borrow().iter() {
        if elem_tag_eq(child, "ol") || elem_tag_eq(child, "ul") {
            return parse_nav_list(child, nav_path);
        }
    }
    Vec::new()
}

fn find_toc_nav(root: &Handle) -> Option<Handle> {
    let mut stack = vec![root.clone()];
    while let Some(node) = stack.pop() {
        if let NodeData::Element { name, attrs, .. } = &node.data
            && name.local.as_ref().eq_ignore_ascii_case("nav")
        {
            let matches_toc = {
                let attrs_ref = attrs.borrow();
                let mut epub_ty: Option<&str> = None;
                let mut ty: Option<&str> = None;
                for a in attrs_ref.iter() {
                    let l = a.name.local.as_ref();
                    if epub_ty.is_none() && l.eq_ignore_ascii_case("epub:type") {
                        epub_ty = Some(&a.value);
                    } else if ty.is_none() && l.eq_ignore_ascii_case("type") {
                        ty = Some(&a.value);
                    }
                }
                match epub_ty.or(ty) {
                    Some(t) => t.is_empty() || contains_ascii_ignore_case(t, "toc"),
                    None => true,
                }
            };
            if matches_toc {
                return Some(node);
            }
        }
        for child in node.children.borrow().iter().rev() {
            stack.push(child.clone());
        }
    }
    None
}

fn parse_nav_list(list_node: &Handle, nav_path: &str) -> Vec<TocEntry> {
    parse_nav_list_depth(list_node, nav_path, 0)
}

fn parse_nav_list_depth(list_node: &Handle, nav_path: &str, depth: usize) -> Vec<TocEntry> {
    if depth >= MAX_TOC_DEPTH {
        return Vec::new();
    }
    let mut entries = Vec::new();
    for child in list_node.children.borrow().iter() {
        if !elem_tag_eq(child, "li") {
            continue;
        }
        let mut label = String::new();
        let mut href = String::new();
        let mut children = Vec::new();
        for item in child.children.borrow().iter() {
            if let NodeData::Element { name, .. } = &item.data {
                let tag = name.local.as_ref();
                if tag.eq_ignore_ascii_case("a") && href.is_empty() {
                    collect_plain_text(item, &mut label);
                    if let Some(h) = elem_attr(item, "href") {
                        href = resolve_link_href(nav_path, h.trim());
                    }
                } else if tag.eq_ignore_ascii_case("span") && label.is_empty() {
                    collect_plain_text(item, &mut label);
                } else if tag.eq_ignore_ascii_case("ol") || tag.eq_ignore_ascii_case("ul") {
                    children.extend(parse_nav_list_depth(item, nav_path, depth + 1));
                }
            }
        }
        let clean_label = collapse_whitespace(&label);
        if !clean_label.is_empty() && !href.is_empty() {
            entries.push(TocEntry {
                label: clean_label,
                href,
                children,
            });
        }
    }
    entries
}

pub(super) fn parse_toc_ncx_doc(doc: &roxmltree::Document<'_>, ncx_path: &str) -> Vec<TocEntry> {
    let Some(nav_map) = doc.descendants().find(|n| n.tag_name().name() == "navMap") else {
        return Vec::new();
    };
    nav_map
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "navPoint")
        .filter_map(|np| parse_ncx_point(np, ncx_path, 0))
        .collect()
}

fn parse_ncx_point(
    node: roxmltree::Node<'_, '_>,
    ncx_path: &str,
    depth: usize,
) -> Option<TocEntry> {
    if depth >= MAX_TOC_DEPTH {
        return None;
    }
    let label = node
        .children()
        .find(|n| n.tag_name().name() == "navLabel")
        .and_then(|nl| nl.descendants().find(|n| n.tag_name().name() == "text"))
        .and_then(|t| t.text())
        .map(collapse_whitespace)
        .unwrap_or_default();
    let src = node
        .children()
        .find(|n| n.tag_name().name() == "content")
        .and_then(|c| c.attribute("src"))
        .map(|s| resolve_link_href(ncx_path, s.trim()))
        .unwrap_or_default();
    let children: Vec<TocEntry> = node
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "navPoint")
        .filter_map(|np| parse_ncx_point(np, ncx_path, depth + 1))
        .collect();
    if label.is_empty() || src.is_empty() {
        return None;
    }
    Some(TocEntry {
        label,
        href: src,
        children,
    })
}
