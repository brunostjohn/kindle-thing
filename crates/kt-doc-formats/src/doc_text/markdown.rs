use super::latex_math::latex_math_to_mathml;
use super::markdown_inline::{
    is_gfm_table_divider, is_md_hr, is_ol_item, is_setext_underline, is_ul_item, parse_atx_heading,
    register_local_or_data_image, render_md_inline, split_gfm_row, strip_md_markup,
};
use crate::doc_formats::{
    NormalizedBook, NormalizedChapter, NormalizedFootnote, decode_text_bytes, xml_escape,
};
use anyhow::{Context, Result};
use std::{collections::HashMap, fs, path::Path};

pub fn parse_markdown_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let raw = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    let text = decode_text_bytes(&raw);
    let base_dir = path.parent().unwrap_or(Path::new("."));
    parse_markdown_str(&text, base_dir, fallback_title)
}

pub fn parse_markdown_str(
    input: &str,
    base_dir: &Path,
    fallback_title: &str,
) -> Result<NormalizedBook> {
    let mut book = NormalizedBook {
        title: fallback_title.to_owned(),
        language: "en".into(),
        ..Default::default()
    };

    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let mut body_text = normalized.as_str();

    // 1. Optional YAML frontmatter
    if let Some(after_start) = body_text.strip_prefix("---\n")
        && let Some(end_idx) = after_start.find("\n---")
    {
        let fm = &after_start[..end_idx];
        for line in fm.lines() {
            let Some((k, v)) = line.split_once(':') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().trim_matches('"').trim_matches('\'').trim();
            if val.is_empty() {
                continue;
            }
            match key.as_str() {
                "title" => book.title = val.to_owned(),
                "author" | "authors" => {
                    for part in val.split([',', ';']) {
                        let a = part.trim();
                        if !a.is_empty() && !book.authors.iter().any(|x| x == a) {
                            book.authors.push(a.to_owned());
                        }
                    }
                }
                "lang" | "language" => {
                    book.language = val.to_owned();
                    let l = val.to_ascii_lowercase();
                    book.rtl = l.starts_with("ar") || l.starts_with("he") || l.starts_with("fa");
                }
                "dir" => book.rtl = val.eq_ignore_ascii_case("rtl"),
                "series" => book.series = Some(val.to_owned()),
                "series_index" | "volume" | "book" => {
                    let norm = kt_metadata::normalize_series_index(val);
                    if !norm.is_empty() {
                        book.series_index = Some(norm);
                    }
                }
                "publisher" => book.publisher = Some(val.to_owned()),
                "description" | "summary" => book.description = Some(val.to_owned()),
                "date" => book.issue_date = Some(val.to_owned()),
                "isbn" => book.isbn = Some(val.to_owned()),
                "asin" => book.asin = Some(val.to_owned()),
                "cover" | "cover-image" => {
                    if let Some(href) =
                        register_local_or_data_image(val, base_dir, &mut book.images)
                    {
                        book.cover_href = Some(href);
                    }
                }
                _ => {}
            }
        }
        let rest_start = end_idx + 4;
        body_text = after_start[rest_start..].trim_start_matches('\n');
    }

    // 2. First pass: extract footnote definitions `[^id]: text`
    let raw_lines: Vec<&str> = body_text.lines().collect();
    let mut kept_lines: Vec<&str> = Vec::with_capacity(raw_lines.len());
    let mut fn_defs: HashMap<String, String> = HashMap::new();
    let mut fn_order: Vec<String> = Vec::new();
    let mut idx = 0usize;
    while idx < raw_lines.len() {
        let line = raw_lines[idx];
        if let Some(rest) = line.strip_prefix("[^")
            && let Some((label, after)) = rest.split_once("]:")
            && !label.is_empty()
            && !label.contains(' ')
        {
            let mut body = after.trim().to_owned();
            idx += 1;
            while idx < raw_lines.len()
                && (raw_lines[idx].starts_with("    ") || raw_lines[idx].starts_with('\t'))
            {
                body.push(' ');
                body.push_str(raw_lines[idx].trim());
                idx += 1;
            }
            if !fn_defs.contains_key(label) {
                fn_order.push(label.to_owned());
            }
            fn_defs.insert(label.to_owned(), body);
            continue;
        }
        kept_lines.push(line);
        idx += 1;
    }

    let mut fn_id_map: HashMap<String, String> = HashMap::new();
    for (n, label) in fn_order.iter().enumerate() {
        let clean_id = format!("md_fn_{}", n + 1);
        fn_id_map.insert(label.clone(), clean_id);
    }
    for (n, label) in fn_order.iter().enumerate() {
        if let (Some(clean_id), Some(body)) = (fn_id_map.get(label), fn_defs.get(label)) {
            let rendered = render_md_inline(body, base_dir, &mut book.images, &fn_id_map);
            let num = n + 1;
            book.footnotes.push(NormalizedFootnote {
                id: clean_id.clone(),
                body_xhtml: format!("<p><strong>{num}.</strong> {rendered}</p>"),
            });
        }
    }

    // 3. Second pass: parse blocks and split chapters on `# Heading`
    let mut cur_title = book.title.clone();
    let mut cur_html = String::new();
    let mut chapter_has_lead = false;
    let mut i = 0usize;

    while i < kept_lines.len() {
        let line = kept_lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Fenced code block (``` or ~~~)
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let fence = if trimmed.starts_with("```") {
                "```"
            } else {
                "~~~"
            };
            let fence_char = fence.as_bytes()[0];
            let fence_len = trimmed.bytes().take_while(|&b| b == fence_char).count();
            let info = trimmed[fence_len..].trim();
            let lang_token = info
                .split(|c: char| c.is_whitespace() || c == ',' || c == '{' || c == ';')
                .next()
                .unwrap_or("")
                .trim_start_matches('.');
            i += 1;
            let mut code = String::new();
            while i < kept_lines.len() && !kept_lines[i].trim_start().starts_with(fence) {
                code.push_str(kept_lines[i]);
                code.push('\n');
                i += 1;
            }
            if i < kept_lines.len() {
                i += 1;
            }
            if !lang_token.is_empty()
                && lang_token
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '#' | '-' | '_'))
            {
                cur_html.push_str(&format!(
                    "<pre><code class=\"language-{}\">{}</code></pre>\n",
                    xml_escape(&lang_token.to_ascii_lowercase()),
                    xml_escape(&code)
                ));
            } else {
                cur_html.push_str(&format!("<pre><code>{}</code></pre>\n", xml_escape(&code)));
            }
            continue;
        }

        // Display math block ($$ ... $$)
        if trimmed.starts_with("$$") {
            let mut math = String::new();
            if let Some(single) = trimmed
                .strip_prefix("$$")
                .and_then(|s| s.strip_suffix("$$"))
                && trimmed.len() > 4
            {
                math.push_str(single);
                i += 1;
            } else {
                math.push_str(trimmed.trim_start_matches("$$"));
                math.push('\n');
                i += 1;
                while i < kept_lines.len() && !kept_lines[i].trim().ends_with("$$") {
                    math.push_str(kept_lines[i]);
                    math.push('\n');
                    i += 1;
                }
                if i < kept_lines.len() {
                    math.push_str(kept_lines[i].trim().trim_end_matches("$$"));
                    i += 1;
                }
            }
            let mml = latex_math_to_mathml(&math, true);
            if !mml.is_empty() {
                cur_html.push_str(&format!("<div>{mml}</div>\n"));
            }
            continue;
        }

        // ATX Headings (#..######)
        if let Some((lvl, heading_text)) = parse_atx_heading(trimmed) {
            let clean_title = strip_md_markup(heading_text);
            if lvl == 1 && !cur_html.trim().is_empty() {
                let href = format!("ch{}.xhtml", book.chapters.len());
                book.chapters.push(NormalizedChapter {
                    title: cur_title.clone(),
                    href,
                    body_xhtml: std::mem::take(&mut cur_html),
                });
                chapter_has_lead = false;
            }
            if lvl == 1 && !clean_title.is_empty() {
                if book.title == fallback_title && book.chapters.is_empty() {
                    book.title = clean_title.clone();
                }
                cur_title = clean_title;
            }
            let inner = render_md_inline(heading_text, base_dir, &mut book.images, &fn_id_map);
            cur_html.push_str(&format!("<h{lvl}>{inner}</h{lvl}>\n"));
            i += 1;
            continue;
        }

        // Setext heading (=== or --- on next line)
        if i + 1 < kept_lines.len() && is_setext_underline(kept_lines[i + 1].trim()) {
            let lvl = if kept_lines[i + 1].trim().starts_with('=') {
                1
            } else {
                2
            };
            let clean_title = strip_md_markup(trimmed);
            if lvl == 1 && !cur_html.trim().is_empty() {
                let href = format!("ch{}.xhtml", book.chapters.len());
                book.chapters.push(NormalizedChapter {
                    title: cur_title.clone(),
                    href,
                    body_xhtml: std::mem::take(&mut cur_html),
                });
                chapter_has_lead = false;
            }
            if lvl == 1 && !clean_title.is_empty() {
                cur_title = clean_title;
            }
            let inner = render_md_inline(trimmed, base_dir, &mut book.images, &fn_id_map);
            cur_html.push_str(&format!("<h{lvl}>{inner}</h{lvl}>\n"));
            i += 2;
            continue;
        }

        // Horizontal rule
        if is_md_hr(trimmed) {
            cur_html.push_str("<hr/>\n");
            i += 1;
            continue;
        }

        // GFM Table
        if trimmed.contains('|')
            && i + 1 < kept_lines.len()
            && is_gfm_table_divider(kept_lines[i + 1].trim())
        {
            let headers = split_gfm_row(trimmed);
            i += 2;
            cur_html.push_str("<table>\n  <thead><tr>");
            for h in &headers {
                cur_html.push_str(&format!(
                    "<th>{}</th>",
                    render_md_inline(h, base_dir, &mut book.images, &fn_id_map)
                ));
            }
            cur_html.push_str("</tr></thead>\n  <tbody>\n");
            while i < kept_lines.len()
                && kept_lines[i].contains('|')
                && !kept_lines[i].trim().is_empty()
            {
                let cells = split_gfm_row(kept_lines[i].trim());
                cur_html.push_str("    <tr>");
                for c in &cells {
                    cur_html.push_str(&format!(
                        "<td>{}</td>",
                        render_md_inline(c, base_dir, &mut book.images, &fn_id_map)
                    ));
                }
                cur_html.push_str("</tr>\n");
                i += 1;
            }
            cur_html.push_str("  </tbody>\n</table>\n");
            continue;
        }

        // Blockquote
        if trimmed.starts_with('>') {
            let mut q_lines = Vec::new();
            while i < kept_lines.len() && kept_lines[i].trim_start().starts_with('>') {
                let s = kept_lines[i]
                    .trim_start()
                    .trim_start_matches('>')
                    .trim_start();
                q_lines.push(s);
                i += 1;
            }
            let joined = q_lines.join(" ");
            let inner = render_md_inline(&joined, base_dir, &mut book.images, &fn_id_map);
            cur_html.push_str(&format!("<blockquote><p>{inner}</p></blockquote>\n"));
            continue;
        }

        // Unordered or Ordered List
        if is_ul_item(trimmed).is_some() || is_ol_item(trimmed).is_some() {
            let ordered = is_ol_item(trimmed).is_some();
            cur_html.push_str(if ordered { "<ol>\n" } else { "<ul>\n" });
            while i < kept_lines.len() {
                let t = kept_lines[i].trim();
                let item_text = if ordered {
                    is_ol_item(t)
                } else {
                    is_ul_item(t)
                };
                let Some(first) = item_text else {
                    break;
                };
                let inner = render_md_inline(first, base_dir, &mut book.images, &fn_id_map);
                cur_html.push_str(&format!("  <li>{inner}</li>\n"));
                i += 1;
            }
            cur_html.push_str(if ordered { "</ol>\n" } else { "</ul>\n" });
            continue;
        }

        // Paragraph
        let mut p_lines = Vec::new();
        while i < kept_lines.len() {
            let l = kept_lines[i];
            let t = l.trim();
            if t.is_empty()
                || t.starts_with("```")
                || t.starts_with("~~~")
                || t.starts_with("$$")
                || t.starts_with('>')
                || parse_atx_heading(t).is_some()
                || is_md_hr(t)
                || is_ul_item(t).is_some()
                || is_ol_item(t).is_some()
            {
                break;
            }
            if i + 1 < kept_lines.len()
                && is_setext_underline(kept_lines[i + 1].trim())
                && !p_lines.is_empty()
            {
                break;
            }
            p_lines.push(l);
            i += 1;
        }
        let mut joined = String::new();
        for (li, pl) in p_lines.iter().enumerate() {
            if li > 0 {
                if p_lines[li - 1].ends_with("  ") {
                    joined.push('\n');
                } else {
                    joined.push(' ');
                }
            }
            joined.push_str(pl.trim());
        }
        let inner = render_md_inline(&joined, base_dir, &mut book.images, &fn_id_map);
        if !inner.trim().is_empty() {
            if !chapter_has_lead && !inner.starts_with("<img ") {
                cur_html.push_str(&format!("<p class=\"chapter-lead\">{inner}</p>\n"));
                chapter_has_lead = true;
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
