use super::xml_util::{attr_local, contains_ascii_ignore_case};
use crate::doc_formats::{xml_escape, xml_escape_into};
use roxmltree::Node;
use std::collections::HashMap;

pub(super) fn infer_docx_heading_level(s: &str) -> Option<u8> {
    let lower = s.trim().to_ascii_lowercase();
    if lower == "title" {
        return Some(1);
    }
    let rest = lower
        .strip_prefix("heading")
        .or_else(|| lower.strip_prefix("titre"))
        .or_else(|| lower.strip_prefix("überschrift"))?
        .trim();
    let n = rest.parse::<u8>().ok()?;
    (1..=6).contains(&n).then_some(n)
}

pub(super) fn render_docx_p_inlines(
    p: Node<'_, '_>,
    rels: &HashMap<String, (String, bool)>,
    rid_to_img: &HashMap<String, String>,
    footnote_ids: &HashMap<String, String>,
    endnote_ids: &HashMap<String, String>,
) -> String {
    let mut out = String::new();
    for child in p.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "r" => render_docx_run(child, rid_to_img, footnote_ids, endnote_ids, &mut out),
            "hyperlink" => {
                let target = attr_local(child, "id")
                    .and_then(|rid| rels.get(rid))
                    .filter(|(t, ext)| {
                        *ext && (t.starts_with("http://")
                            || t.starts_with("https://")
                            || t.starts_with("mailto:"))
                    })
                    .map(|(t, _)| t.as_str());
                if let Some(url) = target {
                    out.push_str(&format!("<a href=\"{}\">", xml_escape(url)));
                    for r in child
                        .children()
                        .filter(|n| n.is_element() && n.tag_name().name() == "r")
                    {
                        render_docx_run(r, rid_to_img, footnote_ids, endnote_ids, &mut out);
                    }
                    out.push_str("</a>");
                } else {
                    for r in child
                        .children()
                        .filter(|n| n.is_element() && n.tag_name().name() == "r")
                    {
                        render_docx_run(r, rid_to_img, footnote_ids, endnote_ids, &mut out);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn render_docx_run(
    run: Node<'_, '_>,
    rid_to_img: &HashMap<String, String>,
    footnote_ids: &HashMap<String, String>,
    endnote_ids: &HashMap<String, String>,
    out: &mut String,
) {
    let mut bold = false;
    let mut italic = false;
    let mut underline = false;
    let mut strike = false;
    let mut small_caps = false;
    let mut vert: Option<&str> = None;
    let mut is_mono = false;

    if let Some(rpr) = run
        .children()
        .find(|c| c.is_element() && c.tag_name().name() == "rPr")
    {
        let flag_on = |el: Node<'_, '_>| {
            !matches!(
                attr_local(el, "val").unwrap_or("true"),
                "0" | "false" | "none"
            )
        };
        let mut seen_b = false;
        let mut seen_i = false;
        let mut seen_u = false;
        let mut seen_strike = false;
        let mut seen_dstrike = false;
        let mut seen_small_caps = false;
        let mut seen_vert = false;
        let mut seen_fonts = false;
        for c in rpr.children().filter(|c| c.is_element()) {
            match c.tag_name().name() {
                "b" if !seen_b => {
                    seen_b = true;
                    bold = flag_on(c);
                }
                "i" if !seen_i => {
                    seen_i = true;
                    italic = flag_on(c);
                }
                "u" if !seen_u => {
                    seen_u = true;
                    underline = flag_on(c);
                }
                "strike" if !seen_strike => {
                    seen_strike = true;
                    if flag_on(c) {
                        strike = true;
                    }
                }
                "dstrike" if !seen_dstrike => {
                    seen_dstrike = true;
                    if flag_on(c) {
                        strike = true;
                    }
                }
                "smallCaps" if !seen_small_caps => {
                    seen_small_caps = true;
                    small_caps = flag_on(c);
                }
                "vertAlign" if !seen_vert => {
                    seen_vert = true;
                    vert = attr_local(c, "val");
                }
                "rFonts" if !seen_fonts => {
                    seen_fonts = true;
                    if let Some(f) = attr_local(c, "ascii").or_else(|| attr_local(c, "hAnsi")) {
                        let fb = f.as_bytes();
                        is_mono = contains_ascii_ignore_case(fb, b"courier")
                            || contains_ascii_ignore_case(fb, b"consolas")
                            || contains_ascii_ignore_case(fb, b"mono")
                            || contains_ascii_ignore_case(fb, b"menlo");
                    }
                }
                _ => {}
            }
        }
    }

    let mut has_text_children = false;
    for child in run.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "t" | "delText" => {
                if child.text().is_some_and(|t| !t.is_empty()) {
                    has_text_children = true;
                }
            }
            "tab" | "br" | "cr" => has_text_children = true,
            "footnoteReference" => {
                if let Some(fid) = attr_local(child, "id")
                    && let Some(clean_id) = footnote_ids.get(fid)
                {
                    out.push_str("<a epub:type=\"noteref\" href=\"notes.xhtml#");
                    xml_escape_into(clean_id, out);
                    out.push_str("\"><sup>");
                    xml_escape_into(fid, out);
                    out.push_str("</sup></a>");
                }
            }
            "endnoteReference" => {
                if let Some(eid) = attr_local(child, "id")
                    && let Some(clean_id) = endnote_ids.get(eid)
                {
                    out.push_str("<a epub:type=\"noteref\" href=\"notes.xhtml#");
                    xml_escape_into(clean_id, out);
                    out.push_str("\"><sup>");
                    xml_escape_into(eid, out);
                    out.push_str("</sup></a>");
                }
            }
            "drawing" | "pict" => {
                for desc in child.descendants().filter(|n| n.is_element()) {
                    let rid = match desc.tag_name().name() {
                        "blip" => attr_local(desc, "embed"),
                        "imagedata" => attr_local(desc, "id"),
                        _ => None,
                    };
                    if let Some(rid) = rid
                        && let Some(href) = rid_to_img.get(rid)
                    {
                        out.push_str("<img src=\"");
                        xml_escape_into(href, out);
                        out.push_str("\" alt=\"\"/>");
                        break;
                    }
                }
            }
            _ => {}
        }
    }

    if !has_text_children {
        return;
    }

    let start_len = out.len();
    match vert {
        Some("superscript") => out.push_str("<sup>"),
        Some("subscript") => out.push_str("<sub>"),
        _ => {}
    }
    if bold {
        out.push_str("<strong>");
    }
    if italic {
        out.push_str("<em>");
    }
    if strike {
        out.push_str("<s>");
    }
    if underline {
        out.push_str("<u>");
    }
    if small_caps {
        out.push_str("<span class=\"scaps\">");
    }
    if is_mono {
        out.push_str("<code>");
    }

    let body_start = out.len();
    for child in run.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "t" | "delText" => {
                if let Some(t) = child.text() {
                    xml_escape_into(t, out);
                }
            }
            "tab" => out.push(' '),
            "br" | "cr" => out.push_str("<br/>"),
            _ => {}
        }
    }
    if out.len() == body_start {
        out.truncate(start_len);
        return;
    }

    if is_mono {
        out.push_str("</code>");
    }
    if small_caps {
        out.push_str("</span>");
    }
    if underline {
        out.push_str("</u>");
    }
    if strike {
        out.push_str("</s>");
    }
    if italic {
        out.push_str("</em>");
    }
    if bold {
        out.push_str("</strong>");
    }
    match vert {
        Some("superscript") => out.push_str("</sup>"),
        Some("subscript") => out.push_str("</sub>"),
        _ => {}
    }
}

pub(super) fn render_docx_table(
    tbl: Node<'_, '_>,
    rels: &HashMap<String, (String, bool)>,
    rid_to_img: &HashMap<String, String>,
    footnote_ids: &HashMap<String, String>,
    endnote_ids: &HashMap<String, String>,
    out: &mut String,
) {
    struct DocxCell {
        cell_tag: &'static str,
        colspan: u16,
        rowspan: u16,
        html: String,
    }
    let mut grid_rows: Vec<Vec<DocxCell>> = Vec::new();
    let mut active_vmerge: HashMap<usize, (usize, usize)> = HashMap::new();

    for (r_idx, tr) in tbl
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "tr")
        .enumerate()
    {
        let is_header = tr
            .children()
            .find(|c| c.tag_name().name() == "trPr")
            .is_some_and(|p| p.children().any(|c| c.tag_name().name() == "tblHeader"))
            || r_idx == 0;
        let cell_tag = if is_header { "th" } else { "td" };
        let mut row_cells: Vec<DocxCell> = Vec::new();
        let mut col_cursor = 0usize;

        for tc in tr
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "tc")
        {
            let tc_pr = tc.children().find(|c| c.tag_name().name() == "tcPr");
            let colspan = tc_pr
                .and_then(|p| p.children().find(|c| c.tag_name().name() == "gridSpan"))
                .and_then(|g| attr_local(g, "val"))
                .and_then(|v| v.parse::<u16>().ok())
                .unwrap_or(1)
                .max(1);
            let vmerge_node =
                tc_pr.and_then(|p| p.children().find(|c| c.tag_name().name() == "vMerge"));
            let vmerge_val = vmerge_node.map(|vm| attr_local(vm, "val").unwrap_or("continue"));
            let span_width = colspan as usize;

            if matches!(vmerge_val, Some(v) if !v.eq_ignore_ascii_case("restart")) {
                if let Some(&(orig_r, orig_c)) = active_vmerge.get(&col_cursor)
                    && let Some(orig_cell) =
                        grid_rows.get_mut(orig_r).and_then(|r| r.get_mut(orig_c))
                {
                    orig_cell.rowspan = orig_cell.rowspan.saturating_add(1);
                }
                col_cursor += span_width;
                continue;
            }

            let mut cell_parts = Vec::new();
            for p in tc
                .children()
                .filter(|n| n.is_element() && n.tag_name().name() == "p")
            {
                let inner = render_docx_p_inlines(p, rels, rid_to_img, footnote_ids, endnote_ids);
                if !inner.trim().is_empty() {
                    cell_parts.push(inner);
                }
            }
            let cell_idx = row_cells.len();
            row_cells.push(DocxCell {
                cell_tag,
                colspan,
                rowspan: 1,
                html: cell_parts.join("<br/>"),
            });
            if matches!(vmerge_val, Some(v) if v.eq_ignore_ascii_case("restart")) {
                for c in col_cursor..col_cursor + span_width {
                    active_vmerge.insert(c, (r_idx, cell_idx));
                }
            } else {
                for c in col_cursor..col_cursor + span_width {
                    active_vmerge.remove(&c);
                }
            }
            col_cursor += span_width;
        }
        grid_rows.push(row_cells);
    }

    out.push_str("<table>\n");
    for row in grid_rows {
        out.push_str("  <tr>");
        for cell in row {
            let cs_attr = if cell.colspan > 1 {
                format!(" colspan=\"{}\"", cell.colspan)
            } else {
                String::new()
            };
            let rs_attr = if cell.rowspan > 1 {
                format!(" rowspan=\"{}\"", cell.rowspan)
            } else {
                String::new()
            };
            out.push_str(&format!(
                "<{tag}{cs_attr}{rs_attr}>{}</{tag}>",
                cell.html,
                tag = cell.cell_tag
            ));
        }
        out.push_str("</tr>\n");
    }
    out.push_str("</table>\n");
}
