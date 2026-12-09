//! Clean KFX-compatible XHTML serialization for extracted web article DOM subtrees.

use super::extract::{collect_text, is_boilerplate_node, resolve_url};
use kt_core::{
    doc_format::NormalizedImage,
    dom_util::{dom_attr, dom_tag},
    image_sniff::{decode_data_image_uri, sniff_image_mime_and_ext},
    text::{collapse_whitespace, xml_escape},
};
use markup5ever_rcdom::{Handle, NodeData};
use std::collections::HashMap;
use url::Url;

pub(super) struct SerializeCtx<'a> {
    pub base_url: Option<&'a Url>,
    pub images: &'a mut Vec<NormalizedImage>,
    pub cover_href: &'a mut Option<String>,
    pub pending_urls: &'a mut Vec<(String, String)>,
    pub url_to_placeholder: &'a mut HashMap<String, String>,
    pub first_para_done: bool,
    pub title_lower: String,
}

pub(super) fn serialize_clean_article(node: &Handle, out: &mut String, ctx: &mut SerializeCtx<'_>) {
    match &node.data {
        NodeData::Text { contents } => {
            out.push_str(&xml_escape(&contents.borrow()));
        }
        NodeData::Element { attrs, .. } => {
            let Some(tag) = dom_tag(node) else {
                return;
            };
            if is_boilerplate_node(node, true) {
                return;
            }
            if tag == "img" {
                serialize_img(node, out, ctx);
                return;
            }
            // Skip duplicate H1 matching the article title we already emitted.
            if tag == "h1" {
                let mut t = String::new();
                collect_text(node, &mut t);
                if collapse_whitespace(&t).to_ascii_lowercase() == ctx.title_lower {
                    return;
                }
            }
            if matches!(tag.as_str(), "br" | "hr") {
                out.push_str(&format!("<{tag}/>"));
                return;
            }
            // Pass through rich KFX-compatible elements & standard semantic containers.
            if is_kept_tag(&tag) {
                let mut open = format!("<{tag}");
                if tag == "p" && !ctx.first_para_done {
                    let mut txt = String::new();
                    collect_text(node, &mut txt);
                    if txt.trim().len() >= 40 {
                        open.push_str(" class=\"chapter-lead\"");
                        ctx.first_para_done = true;
                    }
                }
                for attr in attrs.borrow().iter() {
                    let k = attr.name.local.as_ref();
                    if is_kept_attr(k) {
                        let attr_name = if attr.name.ns.as_ref() == "http://www.idpf.org/2007/ops"
                            && k == "type"
                        {
                            "epub:type"
                        } else {
                            k
                        };
                        open.push_str(&format!(" {attr_name}=\"{}\"", xml_escape(&attr.value)));
                    }
                }
                open.push('>');
                out.push_str(&open);
                for ch in node.children.borrow().iter() {
                    serialize_clean_article(ch, out, ctx);
                }
                out.push_str(&format!("</{tag}>"));
            } else {
                for ch in node.children.borrow().iter() {
                    serialize_clean_article(ch, out, ctx);
                }
            }
        }
        _ => {
            for ch in node.children.borrow().iter() {
                serialize_clean_article(ch, out, ctx);
            }
        }
    }
}

fn serialize_img(node: &Handle, out: &mut String, ctx: &mut SerializeCtx<'_>) {
    let raw_src = dom_attr(node, "src")
        .or_else(|| dom_attr(node, "data-src"))
        .or_else(|| dom_attr(node, "data-original"))
        .or_else(|| {
            dom_attr(node, "srcset").and_then(|s| {
                s.split(',')
                    .next()
                    .map(|p| p.split_whitespace().next().unwrap_or("").to_owned())
            })
        })
        .unwrap_or_default();
    let alt = dom_attr(node, "alt").unwrap_or_default();
    if let Some(bytes) = decode_data_image_uri(&raw_src)
        && let Some((mime, ext)) = sniff_image_mime_and_ext(&bytes)
    {
        let href = format!("images/web_{}.{ext}", ctx.images.len());
        if ctx.cover_href.is_none() {
            *ctx.cover_href = Some(href.clone());
        }
        ctx.images.push(NormalizedImage {
            href: href.clone(),
            mime: mime.to_owned(),
            bytes,
        });
        out.push_str(&format!(
            "<img src=\"{}\" alt=\"{}\"/>",
            xml_escape(&href),
            xml_escape(&alt)
        ));
    } else if let Some(abs_url) = resolve_url(ctx.base_url, &raw_src) {
        let placeholder = ctx
            .url_to_placeholder
            .entry(abs_url.clone())
            .or_insert_with(|| {
                let idx = ctx.pending_urls.len();
                let ph = format!("__pending_web_img_{idx}__");
                ctx.pending_urls.push((ph.clone(), abs_url));
                ph
            })
            .clone();
        out.push_str(&format!(
            "<img src=\"{}\" alt=\"{}\"/>",
            xml_escape(&placeholder),
            xml_escape(&alt)
        ));
    }
}

fn is_kept_tag(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "blockquote"
            | "pre"
            | "code"
            | "ul"
            | "ol"
            | "li"
            | "table"
            | "thead"
            | "tbody"
            | "tr"
            | "th"
            | "td"
            | "caption"
            | "figure"
            | "figcaption"
            | "aside"
            | "a"
            | "strong"
            | "b"
            | "em"
            | "i"
            | "u"
            | "s"
            | "del"
            | "sup"
            | "sub"
            | "ruby"
            | "rb"
            | "rt"
            | "rp"
            | "svg"
            | "path"
            | "rect"
            | "circle"
            | "ellipse"
            | "line"
            | "polygon"
            | "polyline"
            | "g"
            | "math"
            | "mi"
            | "mn"
            | "mo"
            | "msup"
            | "msub"
            | "mfrac"
            | "msqrt"
            | "mrow"
            | "mtext"
            | "bdi"
            | "bdo"
    )
}

fn is_kept_attr(k: &str) -> bool {
    matches!(
        k,
        "id" | "href"
            | "colspan"
            | "rowspan"
            | "dir"
            | "lang"
            | "type"
            | "role"
            | "display"
            | "viewBox"
            | "width"
            | "height"
            | "d"
            | "x"
            | "y"
            | "cx"
            | "cy"
            | "r"
            | "rx"
            | "ry"
            | "x1"
            | "y1"
            | "x2"
            | "y2"
            | "points"
            | "fill"
            | "stroke"
            | "stroke-width"
    )
}
