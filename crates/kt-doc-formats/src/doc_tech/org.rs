use super::format_code_pre_html;
use crate::doc_formats::{
    NormalizedBook, NormalizedChapter, NormalizedFootnote, NormalizedImage, decode_text_bytes,
    xml_escape,
};
use crate::doc_text::{latex_math_to_mathml, register_local_or_data_image};
use anyhow::{Context, Result};
use std::{collections::HashMap, fs, path::Path};

pub fn parse_org_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let raw = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    let text = decode_text_bytes(&raw);
    let base_dir = path.parent().unwrap_or(Path::new("."));
    parse_org_str(&text, base_dir, fallback_title)
}

pub fn parse_org_str(input: &str, base_dir: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let mut book = NormalizedBook {
        title: fallback_title.to_owned(),
        language: "en".into(),
        ..Default::default()
    };

    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let raw_lines: Vec<&str> = normalized.lines().collect();

    // Pre-scan metadata keywords and [fn:label] definitions
    let mut fn_defs: HashMap<String, String> = HashMap::new();
    let mut fn_ids: HashMap<String, String> = HashMap::new();
    let mut lines: Vec<&str> = Vec::with_capacity(raw_lines.len());

    for line in raw_lines {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("#+")
            && let Some((k, v)) = rest.split_once(':')
        {
            let key = k.trim().to_ascii_uppercase();
            let val = v.trim();
            match key.as_str() {
                "TITLE" if !val.is_empty() => {
                    book.title = val.to_owned();
                    continue;
                }
                "AUTHOR" if !val.is_empty() => {
                    book.authors.push(val.to_owned());
                    continue;
                }
                "LANGUAGE" if !val.is_empty() => {
                    book.language = val.to_owned();
                    continue;
                }
                "DATE" if !val.is_empty() => {
                    book.issue_date = Some(val.to_owned());
                    continue;
                }
                "DESCRIPTION" if !val.is_empty() => {
                    book.description = Some(val.to_owned());
                    continue;
                }
                "SERIES" if !val.is_empty() => {
                    book.series = Some(val.to_owned());
                    continue;
                }
                "VOLUME" | "SERIES_INDEX" if !val.is_empty() => {
                    let norm = kt_metadata::normalize_series_index(val);
                    if !norm.is_empty() {
                        book.series_index = Some(norm);
                    }
                    continue;
                }
                _ => {}
            }
        }
        if let Some(rest) = trimmed.strip_prefix("[fn:")
            && let Some((label, after)) = rest.split_once(']')
            && !label.is_empty()
            && !label.contains(':')
            && !after.trim().is_empty()
        {
            let clean_id = format!("org_fn_{}", fn_ids.len() + 1);
            fn_ids.insert(label.to_owned(), clean_id);
            fn_defs.insert(label.to_owned(), after.trim().to_owned());
            continue;
        }
        lines.push(line);
    }

    for (label, id) in &fn_ids {
        if let Some(body) = fn_defs.get(label) {
            let mut dummy = Vec::new();
            let rendered = render_org_inline(body, base_dir, &mut book.images, &fn_ids, &mut dummy);
            book.footnotes.push(NormalizedFootnote {
                id: id.clone(),
                body_xhtml: format!("<p>{rendered}</p>"),
            });
        }
    }

    let mut cur_title = book.title.clone();
    let mut cur_html = String::new();
    let mut has_lead = false;
    let mut i = 0usize;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed.is_empty() || (trimmed.starts_with("# ") && !trimmed.starts_with("#+")) {
            i += 1;
            continue;
        }
        // Skip :PROPERTIES: drawers
        if trimmed.eq_ignore_ascii_case(":PROPERTIES:") {
            i += 1;
            while i < lines.len() && !lines[i].trim().eq_ignore_ascii_case(":END:") {
                i += 1;
            }
            i += 1;
            continue;
        }
        // Blocks (#+BEGIN_SRC / QUOTE / VERSE / EXAMPLE)
        let up = trimmed.to_ascii_uppercase();
        if let Some(kind_rest) = up.strip_prefix("#+BEGIN_") {
            let mut kind_parts = kind_rest.split_whitespace();
            let block_kind = kind_parts.next().unwrap_or("");
            let src_lang = if block_kind == "SRC" {
                kind_parts.next()
            } else {
                None
            };
            let end_marker = format!("#+END_{block_kind}");
            i += 1;
            let mut body_lines = Vec::new();
            while i < lines.len()
                && !lines[i]
                    .trim()
                    .to_ascii_uppercase()
                    .starts_with(&end_marker)
            {
                body_lines.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            match block_kind {
                "SRC" | "EXAMPLE" => {
                    cur_html.push_str(&format_code_pre_html(&body_lines.join("\n"), src_lang));
                }
                "QUOTE" => {
                    let inner = render_org_inline(
                        &body_lines.join(" "),
                        base_dir,
                        &mut book.images,
                        &fn_ids,
                        &mut book.footnotes,
                    );
                    cur_html.push_str(&format!("<blockquote><p>{inner}</p></blockquote>\n"));
                }
                "VERSE" => {
                    let rendered_lines: Vec<String> = body_lines
                        .iter()
                        .map(|l| {
                            render_org_inline(
                                l,
                                base_dir,
                                &mut book.images,
                                &fn_ids,
                                &mut book.footnotes,
                            )
                        })
                        .collect();
                    cur_html.push_str(&format!(
                        "<div class=\"poem\"><p class=\"stanza\">{}</p></div>\n",
                        rendered_lines.join("<br/>")
                    ));
                }
                _ => {}
            }
            continue;
        }
        // Skip other #+ directives
        if trimmed.starts_with("#+") {
            i += 1;
            continue;
        }
        // Headings (* .. ******)
        let stars = trimmed.bytes().take_while(|&b| b == b'*').count();
        if (1..=6).contains(&stars) && trimmed.as_bytes().get(stars) == Some(&b' ') {
            let heading = trimmed[stars + 1..].trim();
            if heading.contains(":noexport:") {
                i += 1;
                continue;
            }
            if stars == 1 && !cur_html.trim().is_empty() {
                let href = format!("ch{}.xhtml", book.chapters.len());
                book.chapters.push(NormalizedChapter {
                    title: cur_title.clone(),
                    href,
                    body_xhtml: std::mem::take(&mut cur_html),
                });
                has_lead = false;
            }
            if stars == 1 && !heading.is_empty() {
                cur_title = heading.to_owned();
            }
            let inner = render_org_inline(
                heading,
                base_dir,
                &mut book.images,
                &fn_ids,
                &mut book.footnotes,
            );
            cur_html.push_str(&format!("<h{stars}>{inner}</h{stars}>\n"));
            i += 1;
            continue;
        }
        // Horizontal rule -----
        if trimmed.len() >= 5 && trimmed.bytes().all(|b| b == b'-') {
            cur_html.push_str("<hr/>\n");
            i += 1;
            continue;
        }
        // Org Table
        if trimmed.starts_with('|') {
            let mut rows = Vec::new();
            let mut header_split: Option<usize> = None;
            while i < lines.len() && lines[i].trim().starts_with('|') {
                let t = lines[i].trim();
                if t.starts_with("|-") {
                    header_split = Some(rows.len());
                } else {
                    let cells: Vec<&str> = t.trim_matches('|').split('|').map(str::trim).collect();
                    rows.push(cells);
                }
                i += 1;
            }
            if !rows.is_empty() {
                cur_html.push_str("<table>\n");
                for (ri, cells) in rows.iter().enumerate() {
                    let ctag = if header_split.is_some_and(|hs| ri < hs) {
                        "th"
                    } else {
                        "td"
                    };
                    cur_html.push_str("  <tr>");
                    for c in cells {
                        let inner = render_org_inline(
                            c,
                            base_dir,
                            &mut book.images,
                            &fn_ids,
                            &mut book.footnotes,
                        );
                        cur_html.push_str(&format!("<{ctag}>{inner}</{ctag}>"));
                    }
                    cur_html.push_str("</tr>\n");
                }
                cur_html.push_str("</table>\n");
            }
            continue;
        }
        // Lists
        if trimmed.starts_with("- ") || trimmed.starts_with("+ ") {
            cur_html.push_str("<ul>\n");
            while i < lines.len() {
                let t = lines[i].trim();
                if let Some(rest) = t.strip_prefix("- ").or_else(|| t.strip_prefix("+ ")) {
                    let inner = render_org_inline(
                        rest,
                        base_dir,
                        &mut book.images,
                        &fn_ids,
                        &mut book.footnotes,
                    );
                    cur_html.push_str(&format!("  <li>{inner}</li>\n"));
                    i += 1;
                } else {
                    break;
                }
            }
            cur_html.push_str("</ul>\n");
            continue;
        }
        // Paragraph
        let mut p_lines = Vec::new();
        while i < lines.len() {
            let t = lines[i].trim();
            if t.is_empty()
                || t.starts_with("#+")
                || t.starts_with('|')
                || t.starts_with("- ")
                || t.starts_with("+ ")
                || (t.starts_with('*') && t.trim_start_matches('*').starts_with(' '))
            {
                break;
            }
            p_lines.push(t);
            i += 1;
        }
        let inner = render_org_inline(
            &p_lines.join(" "),
            base_dir,
            &mut book.images,
            &fn_ids,
            &mut book.footnotes,
        );
        if !inner.trim().is_empty() {
            if !has_lead && !inner.starts_with("<img ") {
                cur_html.push_str(&format!("<p class=\"chapter-lead\">{inner}</p>\n"));
                has_lead = true;
            } else {
                cur_html.push_str(&format!("<p>{inner}</p>\n"));
            }
        }
    }

    if !cur_html.trim().is_empty() {
        let href = format!("ch{}.xhtml", book.chapters.len());
        book.chapters.push(NormalizedChapter {
            title: cur_title,
            href,
            body_xhtml: cur_html,
        });
    }
    Ok(book)
}

fn render_org_inline(
    input: &str,
    base_dir: &Path,
    images: &mut Vec<NormalizedImage>,
    fn_ids: &HashMap<String, String>,
    footnotes: &mut Vec<NormalizedFootnote>,
) -> String {
    let mut out = String::with_capacity(input.len() + 32);
    let bytes = input.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        // Inline footnotes [fn:label] or [fn::inline text]
        if input[i..].starts_with("[fn:")
            && let Some(close) = input[i + 4..].find(']')
        {
            let spec = &input[i + 4..i + 4 + close];
            if let Some(inline_body) = spec.strip_prefix(':') {
                let num = footnotes.len() + 1;
                let id = format!("org_inl_{num}");
                footnotes.push(NormalizedFootnote {
                    id: id.clone(),
                    body_xhtml: format!("<p>{}</p>", xml_escape(inline_body.trim())),
                });
                out.push_str(&format!(
                    "<a epub:type=\"noteref\" href=\"notes.xhtml#{id}\"><sup>{num}</sup></a>"
                ));
                i += close + 5;
                continue;
            } else if let Some(id) = fn_ids.get(spec) {
                out.push_str(&format!(
                    "<a epub:type=\"noteref\" href=\"notes.xhtml#{}\"><sup>{}</sup></a>",
                    xml_escape(id),
                    xml_escape(spec)
                ));
                i += close + 5;
                continue;
            }
        }
        // Org links / images: [[target][desc]] or [[target]]
        if input[i..].starts_with("[[")
            && let Some(close) = input[i + 2..].find("]]")
        {
            let inner = &input[i + 2..i + 2 + close];
            let (target, desc) = match inner.split_once("][") {
                Some((t, d)) => (t.trim(), Some(d.trim())),
                None => (inner.trim(), None),
            };
            if let Some(file_path) = target.strip_prefix("file:") {
                if let Some(href) = register_local_or_data_image(file_path, base_dir, images) {
                    out.push_str(&format!(
                        "<img src=\"{}\" alt=\"{}\"/>",
                        xml_escape(&href),
                        xml_escape(desc.unwrap_or(""))
                    ));
                } else if let Some(d) = desc {
                    out.push_str(&xml_escape(d));
                }
            } else if target.starts_with("http://") || target.starts_with("https://") {
                out.push_str(&format!(
                    "<a href=\"{}\">{}</a>",
                    xml_escape(target),
                    xml_escape(desc.unwrap_or(target))
                ));
            } else {
                out.push_str(&xml_escape(desc.unwrap_or(target)));
            }
            i += close + 4;
            continue;
        }
        // Inline math $...$
        if bytes[i] == b'$'
            && let Some(end) = input[i + 1..].find('$')
            && end > 0
        {
            out.push_str(&latex_math_to_mathml(&input[i + 1..i + 1 + end], false));
            i += end + 2;
            continue;
        }
        // Org emphasis markers: *bold*, /italic/, _underline_, +strike+, =code=, ~code~
        let b = bytes[i];
        let boundary_ok = i == 0
            || bytes[i - 1].is_ascii_whitespace()
            || matches!(bytes[i - 1], b'(' | b'"' | b'\'');
        if boundary_ok && matches!(b, b'*' | b'/' | b'_' | b'+' | b'=' | b'~') {
            let delim = b as char;
            if let Some(end) = input[i + 1..].find(delim)
                && end > 0
                && !input[i + 1..i + 1 + end].starts_with(' ')
                && !input[i + 1..i + 1 + end].ends_with(' ')
            {
                let inner = &input[i + 1..i + 1 + end];
                let tag = match b {
                    b'*' => "strong",
                    b'/' => "em",
                    b'_' => "u",
                    b'+' => "s",
                    _ => "code",
                };
                if tag == "code" {
                    out.push_str(&format!("<code>{}</code>", xml_escape(inner)));
                } else {
                    out.push_str(&format!(
                        "<{tag}>{}</{tag}>",
                        render_org_inline(inner, base_dir, images, fn_ids, footnotes)
                    ));
                }
                i += end + 2;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push_str(&xml_escape(&ch.to_string()));
        i += ch.len_utf8();
    }
    out
}
