//! Shared DOM query extensions and canonical key normalization for comic connectors.

use kt_core::{dom_util::dom_attr, text::collapse_whitespace};
use markup5ever_rcdom::{Handle, NodeData};

pub(super) fn element_has_class(handle: &Handle, class_name: &str) -> bool {
    dom_attr(handle, "class").is_some_and(|c| {
        c.split_whitespace()
            .any(|tok| tok.eq_ignore_ascii_case(class_name))
    })
}

pub(super) fn find_element_by_id(handle: &Handle, target_id: &str) -> Option<Handle> {
    if let NodeData::Element { .. } = handle.data
        && dom_attr(handle, "id").is_some_and(|id| id == target_id)
    {
        return Some(handle.clone());
    }
    for child in handle.children.borrow().iter() {
        if let Some(found) = find_element_by_id(child, target_id) {
            return Some(found);
        }
    }
    None
}

pub(super) fn collect_text(handle: &Handle) -> String {
    let mut out = String::new();
    fn walk(h: &Handle, buf: &mut String) {
        match h.data {
            NodeData::Text { ref contents } => {
                buf.push_str(&contents.borrow());
                buf.push(' ');
            }
            NodeData::Element { ref name, .. } => {
                let tag = name.local.as_ref();
                if tag.eq_ignore_ascii_case("script") || tag.eq_ignore_ascii_case("style") {
                    return;
                }
                for child in h.children.borrow().iter() {
                    walk(child, buf);
                }
            }
            _ => {
                for child in h.children.borrow().iter() {
                    walk(child, buf);
                }
            }
        }
    }
    walk(handle, &mut out);
    out
}

pub(super) fn capitalize_word(s: &str) -> String {
    let mut chars = s.trim().chars();
    match chars.next() {
        Some(c) => format!(
            "{}{}",
            c.to_uppercase(),
            chars.as_str().to_ascii_lowercase()
        ),
        None => String::new(),
    }
}

pub(super) fn canonical_comic_key(s: &str) -> String {
    let mapped: String = s
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect();
    collapse_whitespace(&mapped)
}
