use super::odt_parse::OdtStyle;
use super::xml_util::{attr_local, node_text, sanitize_id};
use crate::doc_formats::{NormalizedFootnote, xml_escape, xml_escape_into};
use roxmltree::Node;
use std::collections::HashMap;

pub(super) fn apply_odt_style(mut html: String, st: Option<&OdtStyle>) -> String {
    let Some(s) = st else {
        return html;
    };
    if s.mono {
        html = format!("<code>{html}</code>");
    }
    if s.underline {
        html = format!("<u>{html}</u>");
    }
    if s.strike {
        html = format!("<s>{html}</s>");
    }
    if s.italic {
        html = format!("<em>{html}</em>");
    }
    if s.bold {
        html = format!("<strong>{html}</strong>");
    }
    if s.sup {
        html = format!("<sup>{html}</sup>");
    } else if s.sub {
        html = format!("<sub>{html}</sub>");
    }
    html
}

pub(super) fn render_odt_inlines(
    node: Node<'_, '_>,
    styles: &HashMap<String, OdtStyle>,
    pics: &HashMap<String, String>,
    footnotes: &mut Vec<NormalizedFootnote>,
) -> String {
    let mut out = String::new();
    for child in node.children() {
        if child.is_text() {
            if let Some(t) = child.text() {
                xml_escape_into(t, &mut out);
            }
            continue;
        }
        if !child.is_element() {
            continue;
        }
        match child.tag_name().name() {
            "span" => {
                let st = attr_local(child, "style-name").and_then(|s| styles.get(s));
                let inner = render_odt_inlines(child, styles, pics, footnotes);
                out.push_str(&apply_odt_style(inner, st));
            }
            "s" => {
                let cnt = attr_local(child, "c")
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(1)
                    .min(16);
                for _ in 0..cnt {
                    out.push(' ');
                }
            }
            "tab" => out.push(' '),
            "line-break" => out.push_str("<br/>"),
            "a" => {
                let href = attr_local(child, "href").unwrap_or("").trim();
                let inner = render_odt_inlines(child, styles, pics, footnotes);
                if href.starts_with("http://")
                    || href.starts_with("https://")
                    || href.starts_with("mailto:")
                {
                    out.push_str(&format!("<a href=\"{}\">{inner}</a>", xml_escape(href)));
                } else {
                    out.push_str(&inner);
                }
            }
            "note" => {
                let raw_id = attr_local(child, "id").unwrap_or("");
                let fn_id = if raw_id.is_empty() {
                    format!("odt_fn_{}", footnotes.len() + 1)
                } else {
                    sanitize_id(raw_id)
                };
                let citation = child
                    .children()
                    .find(|c| c.tag_name().name() == "note-citation")
                    .map(node_text)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| (footnotes.len() + 1).to_string());
                let mut note_html = String::new();
                if let Some(body) = child
                    .children()
                    .find(|c| c.tag_name().name() == "note-body")
                {
                    for p in body
                        .children()
                        .filter(|c| c.is_element() && c.tag_name().name() == "p")
                    {
                        let mut dummy = Vec::new();
                        let inner = render_odt_inlines(p, styles, pics, &mut dummy);
                        if !inner.trim().is_empty() {
                            note_html.push_str(&format!("<p>{inner}</p>"));
                        }
                    }
                }
                if !note_html.trim().is_empty() {
                    footnotes.push(NormalizedFootnote {
                        id: fn_id.clone(),
                        body_xhtml: note_html,
                    });
                    out.push_str(&format!(
                        "<a epub:type=\"noteref\" href=\"notes.xhtml#{}\"><sup>{}</sup></a>",
                        xml_escape(&fn_id),
                        xml_escape(&citation)
                    ));
                }
            }
            "frame" => {
                if let Some(img) = child
                    .descendants()
                    .find(|n| n.is_element() && n.tag_name().name() == "image")
                    && let Some(href) = attr_local(img, "href")
                {
                    let key = href.trim().trim_start_matches("./");
                    if let Some(mapped) = pics.get(key) {
                        out.push_str(&format!("<img src=\"{}\" alt=\"\"/>", xml_escape(mapped)));
                    }
                }
            }
            _ => out.push_str(&render_odt_inlines(child, styles, pics, footnotes)),
        }
    }
    out
}

pub(super) fn render_odt_list(
    list: Node<'_, '_>,
    styles: &HashMap<String, OdtStyle>,
    pics: &HashMap<String, String>,
    footnotes: &mut Vec<NormalizedFootnote>,
    out: &mut String,
) {
    out.push_str("<ul>\n");
    for item in list
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "list-item")
    {
        let mut parts = Vec::new();
        for ch in item.children().filter(|n| n.is_element()) {
            match ch.tag_name().name() {
                "p" | "h" => {
                    let inner = render_odt_inlines(ch, styles, pics, footnotes);
                    if !inner.trim().is_empty() {
                        parts.push(inner);
                    }
                }
                "list" => {
                    let mut nested = String::new();
                    render_odt_list(ch, styles, pics, footnotes, &mut nested);
                    parts.push(nested);
                }
                _ => {}
            }
        }
        if !parts.is_empty() {
            out.push_str(&format!("  <li>{}</li>\n", parts.join(" ")));
        }
    }
    out.push_str("</ul>\n");
}

pub(super) fn render_odt_table(
    tbl: Node<'_, '_>,
    styles: &HashMap<String, OdtStyle>,
    pics: &HashMap<String, String>,
    footnotes: &mut Vec<NormalizedFootnote>,
    out: &mut String,
) {
    out.push_str("<table>\n");
    let mut emit_row = |tr: Node<'_, '_>, is_header: bool| {
        let cell_tag = if is_header { "th" } else { "td" };
        out.push_str("  <tr>");
        for tc in tr
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "table-cell")
        {
            let mut attrs = String::new();
            if let Some(cs) = attr_local(tc, "number-columns-spanned")
                && cs.parse::<u16>().is_ok_and(|v| v > 1)
            {
                attrs.push_str(&format!(" colspan=\"{cs}\""));
            }
            if let Some(rs) = attr_local(tc, "number-rows-spanned")
                && rs.parse::<u16>().is_ok_and(|v| v > 1)
            {
                attrs.push_str(&format!(" rowspan=\"{rs}\""));
            }
            let mut parts = Vec::new();
            for p in tc
                .children()
                .filter(|n| n.is_element() && matches!(n.tag_name().name(), "p" | "h"))
            {
                let inner = render_odt_inlines(p, styles, pics, footnotes);
                if !inner.trim().is_empty() {
                    parts.push(inner);
                }
            }
            out.push_str(&format!(
                "<{cell_tag}{attrs}>{}</{cell_tag}>",
                parts.join("<br/>")
            ));
        }
        out.push_str("</tr>\n");
    };

    let mut row_idx = 0usize;
    for child in tbl.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "table-header-rows" => {
                for tr in child
                    .children()
                    .filter(|n| n.is_element() && n.tag_name().name() == "table-row")
                {
                    emit_row(tr, true);
                    row_idx += 1;
                }
            }
            "table-row" => {
                emit_row(child, row_idx == 0);
                row_idx += 1;
            }
            _ => {}
        }
    }
    out.push_str("</table>\n");
}
