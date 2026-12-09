use super::markdown_inline::register_local_or_data_image;
use crate::doc_formats::{
    NormalizedBook, NormalizedChapter, NormalizedImage, decode_text_bytes, safe_read_local_asset,
    xml_escape,
};
use anyhow::{Context, Result};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use kt_core::dom_util::{dom_attr, dom_tag, dom_text};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use std::{fs, io::Cursor, path::Path};

pub fn parse_html_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let raw = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    let html = decode_text_bytes(&raw);
    let base_dir = path.parent().unwrap_or(Path::new("."));
    parse_html_str(&html, base_dir, fallback_title)
}

pub fn parse_html_str(html: &str, base_dir: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let dom = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(html.as_bytes()))
        .context("Couldn't parse HTML document.")?;

    let mut book = NormalizedBook {
        title: fallback_title.to_owned(),
        language: "en".into(),
        ..Default::default()
    };

    extract_html_head_meta(&dom.document, base_dir, &mut book);

    let body = find_html_tag(&dom.document, "body").unwrap_or_else(|| dom.document.clone());
    let mut xhtml = String::new();
    for child in body.children.borrow().iter() {
        serialize_html_node_to_xhtml(child, base_dir, &mut book.images, &mut xhtml);
    }

    if !xhtml.trim().is_empty() {
        book.chapters.push(NormalizedChapter {
            title: book.title.clone(),
            href: "ch0.xhtml".into(),
            body_xhtml: xhtml,
        });
    }
    Ok(book)
}

fn find_html_tag(node: &Handle, target: &str) -> Option<Handle> {
    if dom_tag(node).as_deref() == Some(target) {
        return Some(node.clone());
    }
    for c in node.children.borrow().iter() {
        if let Some(found) = find_html_tag(c, target) {
            return Some(found);
        }
    }
    None
}

fn extract_html_head_meta(node: &Handle, base_dir: &Path, book: &mut NormalizedBook) {
    if let Some(tag) = dom_tag(node) {
        match tag.as_str() {
            "html" => {
                if let Some(lang) = dom_attr(node, "lang")
                    && !lang.trim().is_empty()
                {
                    book.language = lang.trim().to_owned();
                }
                if dom_attr(node, "dir").is_some_and(|d| d.eq_ignore_ascii_case("rtl")) {
                    book.rtl = true;
                }
            }
            "title" => {
                let mut t = String::new();
                dom_text(node, &mut t);
                let clean = t.split_whitespace().collect::<Vec<_>>().join(" ");
                if !clean.is_empty() {
                    book.title = clean;
                }
            }
            "meta" => {
                let name = dom_attr(node, "name")
                    .or_else(|| dom_attr(node, "property"))
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let content = dom_attr(node, "content").unwrap_or_default();
                let val = content.trim();
                if !val.is_empty() {
                    match name.as_str() {
                        "author" | "dc.creator" | "article:author" => {
                            if !book.authors.iter().any(|a| a == val) {
                                book.authors.push(val.to_owned());
                            }
                        }
                        "description" | "og:description" | "dc.description"
                            if book.description.is_none() =>
                        {
                            book.description = Some(val.to_owned());
                        }
                        "dc.publisher" | "publisher" if book.publisher.is_none() => {
                            book.publisher = Some(val.to_owned());
                        }
                        "dc.language" | "language" => book.language = val.to_owned(),
                        "isbn" => book.isbn = Some(val.to_owned()),
                        "series" => book.series = Some(val.to_owned()),
                        "series_index" => {
                            let norm = kt_metadata::normalize_series_index(val);
                            if !norm.is_empty() {
                                book.series_index = Some(norm);
                            }
                        }
                        _ => {}
                    }
                }
            }
            "style" => {
                let mut css = String::new();
                dom_text(node, &mut css);
                if !css.trim().is_empty() && book.extra_css.len() < 256 * 1024 {
                    book.extra_css.push('\n');
                    book.extra_css.push_str(&css);
                }
            }
            "link" => {
                let rel = dom_attr(node, "rel").unwrap_or_default();
                if rel.to_ascii_lowercase().contains("stylesheet")
                    && let Some(href) = dom_attr(node, "href")
                    && let Some(bytes) = safe_read_local_asset(base_dir, &href, 256 * 1024)
                    && book.extra_css.len() < 256 * 1024
                {
                    book.extra_css.push('\n');
                    book.extra_css.push_str(&decode_text_bytes(&bytes));
                }
            }
            _ => {}
        }
    }
    for c in node.children.borrow().iter() {
        extract_html_head_meta(c, base_dir, book);
    }
}

fn serialize_html_node_to_xhtml(
    node: &Handle,
    base_dir: &Path,
    images: &mut Vec<NormalizedImage>,
    out: &mut String,
) {
    match &node.data {
        NodeData::Text { contents } => {
            out.push_str(&xml_escape(&contents.borrow()));
        }
        NodeData::Element { name, attrs, .. } => {
            let tag = name.local.as_ref().to_ascii_lowercase();
            if matches!(
                tag.as_str(),
                "script" | "style" | "noscript" | "iframe" | "object" | "embed" | "form" | "head"
            ) {
                return;
            }
            if tag == "img" {
                let src = dom_attr(node, "src").unwrap_or_default();
                let alt = dom_attr(node, "alt").unwrap_or_default();
                if let Some(href) = register_local_or_data_image(&src, base_dir, images) {
                    let mut extra = String::new();
                    if let Some(st) = dom_attr(node, "style") {
                        extra.push_str(&format!(" style=\"{}\"", xml_escape(&st)));
                    }
                    if let Some(cl) = dom_attr(node, "class") {
                        extra.push_str(&format!(" class=\"{}\"", xml_escape(&cl)));
                    }
                    out.push_str(&format!(
                        "<img src=\"{}\" alt=\"{}\"{extra}/>",
                        xml_escape(&href),
                        xml_escape(&alt)
                    ));
                }
                return;
            }

            let is_void = matches!(
                tag.as_str(),
                "br" | "hr" | "wbr" | "col" | "area" | "source"
            );
            out.push('<');
            out.push_str(&tag);
            for attr in attrs.borrow().iter() {
                let local = attr.name.local.as_ref();
                let lower = local.to_ascii_lowercase();
                if lower.starts_with("on") || lower == "xmlns" {
                    continue;
                }
                if lower == "epub:type" || (lower == "type" && tag == "aside") {
                    out.push_str(&format!(" epub:type=\"{}\"", xml_escape(&attr.value)));
                    continue;
                }
                let allowed = matches!(
                    lower.as_str(),
                    "id" | "class"
                        | "style"
                        | "dir"
                        | "lang"
                        | "href"
                        | "role"
                        | "title"
                        | "colspan"
                        | "rowspan"
                        | "type"
                        | "start"
                        | "viewbox"
                        | "width"
                        | "height"
                        | "d"
                        | "fill"
                        | "stroke"
                        | "stroke-width"
                        | "cx"
                        | "cy"
                        | "r"
                        | "rx"
                        | "ry"
                        | "x"
                        | "y"
                        | "x1"
                        | "y1"
                        | "x2"
                        | "y2"
                        | "points"
                        | "transform"
                        | "display"
                );
                if allowed {
                    let qname = if lower == "viewbox" { "viewBox" } else { local };
                    out.push_str(&format!(" {qname}=\"{}\"", xml_escape(&attr.value)));
                }
            }
            if is_void {
                out.push_str("/>");
                return;
            }
            out.push('>');
            for c in node.children.borrow().iter() {
                serialize_html_node_to_xhtml(c, base_dir, images, out);
            }
            out.push_str(&format!("</{tag}>"));
        }
        _ => {}
    }
}
