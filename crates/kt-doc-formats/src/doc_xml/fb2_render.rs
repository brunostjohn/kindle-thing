use super::xml_util::{attr_local, sanitize_id};
use crate::doc_formats::{xml_escape, xml_escape_into};
use roxmltree::Node;
use std::collections::HashMap;

pub(super) fn render_fb2_section(
    sec: Node<'_, '_>,
    images: &HashMap<String, String>,
    note_ids: &HashMap<String, String>,
    depth: u8,
    out: &mut String,
) {
    let mut marked_lead = false;
    for child in sec.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "section" => {
                render_fb2_section(child, images, note_ids, (depth + 1).min(6), out);
            }
            "p" if !marked_lead && depth == 1 => {
                let mut inner = String::new();
                render_fb2_inlines(child, images, note_ids, &mut inner);
                if !inner.trim().is_empty() {
                    let id_attr = attr_local(child, "id")
                        .map(|id| format!(" id=\"{}\"", xml_escape(&sanitize_id(id))))
                        .unwrap_or_default();
                    out.push_str(&format!("<p class=\"chapter-lead\"{id_attr}>{inner}</p>\n"));
                    marked_lead = true;
                }
            }
            _ => render_fb2_block(child, images, note_ids, depth, out),
        }
    }
}

pub(super) fn render_fb2_block(
    node: Node<'_, '_>,
    images: &HashMap<String, String>,
    note_ids: &HashMap<String, String>,
    depth: u8,
    out: &mut String,
) {
    let id_attr = attr_local(node, "id")
        .map(|id| format!(" id=\"{}\"", xml_escape(&sanitize_id(id))))
        .unwrap_or_default();
    match node.tag_name().name() {
        "title" => {
            let htag = format!("h{}", depth.clamp(1, 6));
            let mut parts = Vec::new();
            for child in node.children().filter(|n| n.is_element()) {
                let mut inner = String::new();
                render_fb2_inlines(child, images, note_ids, &mut inner);
                if !inner.trim().is_empty() {
                    parts.push(inner);
                }
            }
            if !parts.is_empty() {
                out.push_str(&format!(
                    "<{htag}{id_attr}>{}</{htag}>\n",
                    parts.join(" — ")
                ));
            }
        }
        "subtitle" => {
            let htag = format!("h{}", (depth + 1).clamp(2, 6));
            let mut inner = String::new();
            render_fb2_inlines(node, images, note_ids, &mut inner);
            if !inner.trim().is_empty() {
                out.push_str(&format!("<{htag}{id_attr}>{inner}</{htag}>\n"));
            }
        }
        "p" | "text-author" => {
            let mut inner = String::new();
            render_fb2_inlines(node, images, note_ids, &mut inner);
            if !inner.trim().is_empty() {
                let cls = if node.tag_name().name() == "text-author" {
                    " style=\"text-align: right; font-style: italic;\""
                } else {
                    ""
                };
                out.push_str(&format!("<p{id_attr}{cls}>{inner}</p>\n"));
            }
        }
        "empty-line" => {
            out.push_str("<hr/>\n");
        }
        "epigraph" => {
            out.push_str(&format!("<blockquote class=\"epigraph\"{id_attr}>\n"));
            for child in node.children().filter(|n| n.is_element()) {
                render_fb2_block(child, images, note_ids, depth + 1, out);
            }
            out.push_str("</blockquote>\n");
        }
        "cite" => {
            out.push_str(&format!("<blockquote{id_attr}>\n"));
            for child in node.children().filter(|n| n.is_element()) {
                render_fb2_block(child, images, note_ids, depth + 1, out);
            }
            out.push_str("</blockquote>\n");
        }
        "poem" => {
            out.push_str(&format!("<div class=\"poem\"{id_attr}>\n"));
            for child in node.children().filter(|n| n.is_element()) {
                match child.tag_name().name() {
                    "stanza" => {
                        let mut lines = Vec::new();
                        for v in child.children().filter(|n| n.is_element()) {
                            let mut inner = String::new();
                            render_fb2_inlines(v, images, note_ids, &mut inner);
                            if !inner.trim().is_empty() {
                                lines.push(inner);
                            }
                        }
                        if !lines.is_empty() {
                            out.push_str(&format!(
                                "<p class=\"stanza\">{}</p>\n",
                                lines.join("<br/>")
                            ));
                        }
                    }
                    _ => render_fb2_block(child, images, note_ids, depth + 1, out),
                }
            }
            out.push_str("</div>\n");
        }
        "image" => {
            if let Some(href) = attr_local(node, "href") {
                let key = href.trim().trim_start_matches('#');
                if let Some(mapped) = images.get(key) {
                    let alt = attr_local(node, "alt").unwrap_or("");
                    out.push_str(&format!(
                        "<figure><img src=\"{}\" alt=\"{}\"/></figure>\n",
                        xml_escape(mapped),
                        xml_escape(alt)
                    ));
                }
            }
        }
        "table" => {
            out.push_str(&format!("<table{id_attr}>\n"));
            for row in node
                .children()
                .filter(|n| n.is_element() && n.tag_name().name() == "tr")
            {
                out.push_str("  <tr>");
                for cell in row.children().filter(|n| n.is_element()) {
                    let tag = if cell.tag_name().name() == "th" {
                        "th"
                    } else {
                        "td"
                    };
                    let mut attrs = String::new();
                    if let Some(cs) = attr_local(cell, "colspan")
                        && cs.parse::<u16>().is_ok_and(|v| v > 1)
                    {
                        attrs.push_str(&format!(" colspan=\"{cs}\""));
                    }
                    if let Some(rs) = attr_local(cell, "rowspan")
                        && rs.parse::<u16>().is_ok_and(|v| v > 1)
                    {
                        attrs.push_str(&format!(" rowspan=\"{rs}\""));
                    }
                    let mut inner = String::new();
                    render_fb2_inlines(cell, images, note_ids, &mut inner);
                    out.push_str(&format!("<{tag}{attrs}>{inner}</{tag}>"));
                }
                out.push_str("</tr>\n");
            }
            out.push_str("</table>\n");
        }
        _ => {
            for child in node.children().filter(|n| n.is_element()) {
                render_fb2_block(child, images, note_ids, depth, out);
            }
        }
    }
}

fn render_fb2_inlines(
    node: Node<'_, '_>,
    images: &HashMap<String, String>,
    note_ids: &HashMap<String, String>,
    out: &mut String,
) {
    for child in node.children() {
        if child.is_text() {
            if let Some(text) = child.text() {
                xml_escape_into(text, out);
            }
            continue;
        }
        if !child.is_element() {
            continue;
        }
        match child.tag_name().name() {
            "strong" => {
                out.push_str("<strong>");
                render_fb2_inlines(child, images, note_ids, out);
                out.push_str("</strong>");
            }
            "emphasis" => {
                out.push_str("<em>");
                render_fb2_inlines(child, images, note_ids, out);
                out.push_str("</em>");
            }
            "strikethrough" => {
                out.push_str("<s>");
                render_fb2_inlines(child, images, note_ids, out);
                out.push_str("</s>");
            }
            "sup" => {
                out.push_str("<sup>");
                render_fb2_inlines(child, images, note_ids, out);
                out.push_str("</sup>");
            }
            "sub" => {
                out.push_str("<sub>");
                render_fb2_inlines(child, images, note_ids, out);
                out.push_str("</sub>");
            }
            "code" => {
                out.push_str("<code>");
                render_fb2_inlines(child, images, note_ids, out);
                out.push_str("</code>");
            }
            "a" => {
                let raw_href = attr_local(child, "href").unwrap_or("").trim();
                let is_note =
                    attr_local(child, "type").is_some_and(|t| t.eq_ignore_ascii_case("note"));
                let frag = raw_href.trim_start_matches('#');
                if let Some(clean_id) = note_ids.get(frag) {
                    out.push_str(&format!(
                        "<a epub:type=\"noteref\" href=\"notes.xhtml#{}\">",
                        xml_escape(clean_id)
                    ));
                    render_fb2_inlines(child, images, note_ids, out);
                    out.push_str("</a>");
                } else if raw_href.starts_with("http://") || raw_href.starts_with("https://") {
                    out.push_str(&format!("<a href=\"{}\">", xml_escape(raw_href)));
                    render_fb2_inlines(child, images, note_ids, out);
                    out.push_str("</a>");
                } else if is_note {
                    out.push_str("<sup>");
                    render_fb2_inlines(child, images, note_ids, out);
                    out.push_str("</sup>");
                } else {
                    render_fb2_inlines(child, images, note_ids, out);
                }
            }
            "image" => {
                if let Some(href) = attr_local(child, "href") {
                    let key = href.trim().trim_start_matches('#');
                    if let Some(mapped) = images.get(key) {
                        out.push_str(&format!("<img src=\"{}\" alt=\"\"/>", xml_escape(mapped)));
                    }
                }
            }
            _ => render_fb2_inlines(child, images, note_ids, out),
        }
    }
}
