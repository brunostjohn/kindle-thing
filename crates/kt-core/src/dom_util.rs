//! Shared `html5ever` / `markup5ever_rcdom` DOM parsing and traversal helpers.

use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use std::io::Cursor;

/// Parse an HTML/XHTML fragment or document into an `RcDom`.
pub fn parse_html_dom(html: &str) -> RcDom {
    parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(html.as_bytes()))
        .unwrap_or_default()
}

/// Return the ASCII-lowercased tag name if `node` is an HTML element.
pub fn dom_tag(node: &Handle) -> Option<String> {
    if let NodeData::Element { name, .. } = &node.data {
        Some(name.local.as_ref().to_ascii_lowercase())
    } else {
        None
    }
}

/// Return the value of attribute `attr_name` (case-insensitive) on an element node.
pub fn dom_attr(node: &Handle, attr_name: &str) -> Option<String> {
    if let NodeData::Element { attrs, .. } = &node.data {
        for a in attrs.borrow().iter() {
            if a.name.local.as_ref().eq_ignore_ascii_case(attr_name) {
                return Some(a.value.to_string());
            }
        }
    }
    None
}

/// Return `true` when `node` has attribute `name` equal to `expected` (ASCII case-insensitive).
pub fn dom_attr_eq_ignore_case(node: &Handle, name: &str, expected: &str) -> bool {
    if let NodeData::Element { attrs, .. } = &node.data {
        for a in attrs.borrow().iter() {
            if a.name.local.as_ref().eq_ignore_ascii_case(name)
                && a.value.trim().eq_ignore_ascii_case(expected)
            {
                return true;
            }
        }
    }
    false
}

/// Append all descendant text content of `node` verbatim into `out`.
pub fn dom_text(node: &Handle, out: &mut String) {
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

/// Collect descendant text content of `root`, collapsing runs of whitespace to single spaces.
pub fn dom_text_collapsed(root: &Handle) -> String {
    let mut out = String::new();
    let mut prev_ws = true;
    let mut stack = vec![root.clone()];
    while let Some(node) = stack.pop() {
        match &node.data {
            NodeData::Text { contents } => {
                for ch in contents.borrow().chars() {
                    if ch.is_whitespace() {
                        if !prev_ws {
                            out.push(' ');
                            prev_ws = true;
                        }
                    } else {
                        out.push(ch);
                        prev_ws = false;
                    }
                }
            }
            NodeData::Element { .. } | NodeData::Document => {
                let children = node.children.borrow();
                for ch in children.iter().rev() {
                    stack.push(ch.clone());
                }
            }
            _ => {}
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Recursively collect all descendant elements matching `tag` (ASCII case-insensitive).
pub fn collect_elements_by_tag(handle: &Handle, tag: &str, out: &mut Vec<Handle>) {
    if let NodeData::Element { ref name, .. } = handle.data
        && name.local.as_ref().eq_ignore_ascii_case(tag)
    {
        out.push(handle.clone());
    }
    for child in handle.children.borrow().iter() {
        collect_elements_by_tag(child, tag, out);
    }
}
