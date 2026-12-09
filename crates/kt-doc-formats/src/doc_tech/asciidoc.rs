use super::format_code_pre_html;
use crate::doc_formats::{
    NormalizedBook, NormalizedChapter, NormalizedFootnote, NormalizedImage, decode_text_bytes,
    xml_escape,
};
use crate::doc_text::{latex_math_to_mathml, register_local_or_data_image};
use anyhow::{Context, Result};
use std::{fs, path::Path};

pub fn parse_asciidoc_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let raw = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    let text = decode_text_bytes(&raw);
    let base_dir = path.parent().unwrap_or(Path::new("."));
    parse_asciidoc_str(&text, base_dir, fallback_title)
}

pub fn parse_asciidoc_str(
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
    let lines: Vec<&str> = normalized.lines().collect();
    let mut i = 0usize;

    // Header: `= Document Title`, optional author line, `:attr: value` lines
    while i < lines.len() && lines[i].trim().is_empty() {
        i += 1;
    }
    if i < lines.len()
        && let Some(doc_title) = lines[i].trim().strip_prefix("= ")
    {
        if !doc_title.trim().is_empty() {
            book.title = doc_title.trim().to_owned();
        }
        i += 1;
        // Optional author line right below `= Title` (doesn't start with `:`, `=`, `[`, or empty)
        if i < lines.len() {
            let next = lines[i].trim();
            if !next.is_empty()
                && !next.starts_with(':')
                && !next.starts_with('=')
                && !next.starts_with('[')
                && !next.starts_with("//")
            {
                let author = next.split('<').next().unwrap_or(next).trim();
                if !author.is_empty() {
                    book.authors.push(author.to_owned());
                }
                i += 1;
            }
        }
    }

    let mut cur_title = book.title.clone();
    let mut cur_html = String::new();
    let mut has_lead = false;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed.is_empty() || trimmed.starts_with("//") {
            i += 1;
            continue;
        }
        // Document attributes `:key: val`
        if let Some(rest) = trimmed.strip_prefix(':')
            && let Some((k, v)) = rest.split_once(':')
            && !k.contains(' ')
        {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if !val.is_empty() {
                match key.as_str() {
                    "author" => {
                        if !book.authors.iter().any(|a| a == val) {
                            book.authors.push(val.to_owned());
                        }
                    }
                    "lang" => book.language = val.to_owned(),
                    "series" => book.series = Some(val.to_owned()),
                    "volume" | "series_index" => {
                        let norm = kt_metadata::normalize_series_index(val);
                        if !norm.is_empty() {
                            book.series_index = Some(norm);
                        }
                    }
                    "publisher" => book.publisher = Some(val.to_owned()),
                    "description" => book.description = Some(val.to_owned()),
                    "isbn" => book.isbn = Some(val.to_owned()),
                    _ => {}
                }
            }
            i += 1;
            continue;
        }
        // Block attribute header `[source,rust]`, `[NOTE]`, `[stem]`
        let block_attr = if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let a = trimmed[1..trimmed.len() - 1].to_ascii_lowercase();
            i += 1;
            Some(a)
        } else {
            None
        };
        if i >= lines.len() {
            break;
        }
        let trimmed = lines[i].trim();

        // Delimited code block ----
        if trimmed == "----" || trimmed == "...." {
            let delim = trimmed;
            i += 1;
            let mut code = Vec::new();
            while i < lines.len() && lines[i].trim() != delim {
                code.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            let adoc_lang = block_attr.as_deref().and_then(|a| {
                let mut parts = a.split(',');
                let first = parts.next()?.trim();
                if first == "source" || first == "listing" {
                    parts.next().map(str::trim).filter(|s| !s.is_empty())
                } else {
                    None
                }
            });
            cur_html.push_str(&format_code_pre_html(&code.join("\n"), adoc_lang));
            continue;
        }
        // Delimited math block ++++
        if trimmed == "++++" {
            i += 1;
            let mut body = Vec::new();
            while i < lines.len() && lines[i].trim() != "++++" {
                body.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            if block_attr
                .as_deref()
                .is_some_and(|a| a.contains("stem") || a.contains("latexmath"))
            {
                let mml = latex_math_to_mathml(&body.join("\n"), true);
                if !mml.is_empty() {
                    cur_html.push_str(&format!("<div>{mml}</div>\n"));
                }
            }
            continue;
        }
        // Delimited quote / admonition ____ or ====
        if trimmed == "____" || trimmed == "====" {
            let delim = trimmed;
            i += 1;
            let mut body = Vec::new();
            while i < lines.len() && lines[i].trim() != delim {
                body.push(lines[i].trim());
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            let prefix = block_attr
                .as_deref()
                .filter(|a| matches!(*a, "note" | "tip" | "important" | "warning" | "caution"))
                .map(|a| format!("<strong>{}:</strong> ", a.to_ascii_uppercase()))
                .unwrap_or_default();
            let inner = render_adoc_inline(
                &body.join(" "),
                base_dir,
                &mut book.images,
                &mut book.footnotes,
            );
            cur_html.push_str(&format!(
                "<blockquote><p>{prefix}{inner}</p></blockquote>\n"
            ));
            continue;
        }
        // AsciiDoc Table |=== ... |===
        if trimmed == "|===" {
            i += 1;
            let mut rows: Vec<Vec<String>> = Vec::new();
            while i < lines.len() && lines[i].trim() != "|===" {
                let row_line = lines[i].trim();
                if let Some(rest) = row_line.strip_prefix('|') {
                    let cells: Vec<String> = rest.split('|').map(|c| c.trim().to_owned()).collect();
                    rows.push(cells);
                }
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            if !rows.is_empty() {
                cur_html.push_str("<table>\n");
                for (ri, cells) in rows.iter().enumerate() {
                    let ctag = if ri == 0 { "th" } else { "td" };
                    cur_html.push_str("  <tr>");
                    for c in cells {
                        let inner =
                            render_adoc_inline(c, base_dir, &mut book.images, &mut book.footnotes);
                        cur_html.push_str(&format!("<{ctag}>{inner}</{ctag}>"));
                    }
                    cur_html.push_str("</tr>\n");
                }
                cur_html.push_str("</table>\n");
            }
            continue;
        }
        // Block image `image::path[alt]`
        if let Some(rest) = trimmed.strip_prefix("image::")
            && let Some((src, bracket)) = rest.split_once('[')
        {
            let alt = bracket
                .trim_end_matches(']')
                .split(',')
                .next()
                .unwrap_or("");
            if let Some(href) = register_local_or_data_image(src.trim(), base_dir, &mut book.images)
            {
                cur_html.push_str(&format!(
                    "<figure><img src=\"{}\" alt=\"{}\"/></figure>\n",
                    xml_escape(&href),
                    xml_escape(alt)
                ));
            }
            i += 1;
            continue;
        }
        // Headings `== `..`====== `
        let eqs = trimmed.bytes().take_while(|&b| b == b'=').count();
        if (2..=6).contains(&eqs) && trimmed.as_bytes().get(eqs) == Some(&b' ') {
            let heading = trimmed[eqs + 1..].trim();
            let lvl = (eqs - 1).clamp(1, 6);
            if lvl == 1 && !cur_html.trim().is_empty() {
                let href = format!("ch{}.xhtml", book.chapters.len());
                book.chapters.push(NormalizedChapter {
                    title: cur_title.clone(),
                    href,
                    body_xhtml: std::mem::take(&mut cur_html),
                });
                has_lead = false;
            }
            if lvl == 1 && !heading.is_empty() {
                cur_title = heading.to_owned();
            }
            let inner =
                render_adoc_inline(heading, base_dir, &mut book.images, &mut book.footnotes);
            cur_html.push_str(&format!("<h{lvl}>{inner}</h{lvl}>\n"));
            i += 1;
            continue;
        }
        // Single-line admonitions (`NOTE: ...`, `TIP: ...`, `WARNING: ...`)
        let mut admonition_matched = false;
        for kw in ["NOTE:", "TIP:", "IMPORTANT:", "WARNING:", "CAUTION:"] {
            if let Some(rest) = trimmed.strip_prefix(kw) {
                let inner = render_adoc_inline(
                    rest.trim(),
                    base_dir,
                    &mut book.images,
                    &mut book.footnotes,
                );
                cur_html.push_str(&format!(
                    "<blockquote><p><strong>{kw}</strong> {inner}</p></blockquote>\n"
                ));
                i += 1;
                admonition_matched = true;
                break;
            }
        }
        if admonition_matched {
            continue;
        }
        // Lists `* ` or `. `
        if trimmed.starts_with("* ") || trimmed.starts_with("- ") || trimmed.starts_with(". ") {
            let ordered = trimmed.starts_with(". ");
            cur_html.push_str(if ordered { "<ol>\n" } else { "<ul>\n" });
            while i < lines.len() {
                let t = lines[i].trim();
                let item = if ordered {
                    t.strip_prefix(". ")
                } else {
                    t.strip_prefix("* ").or_else(|| t.strip_prefix("- "))
                };
                let Some(rest) = item else {
                    break;
                };
                let inner =
                    render_adoc_inline(rest, base_dir, &mut book.images, &mut book.footnotes);
                cur_html.push_str(&format!("  <li>{inner}</li>\n"));
                i += 1;
            }
            cur_html.push_str(if ordered { "</ol>\n" } else { "</ul>\n" });
            continue;
        }
        // Horizontal rule '''
        if trimmed == "'''" {
            cur_html.push_str("<hr/>\n");
            i += 1;
            continue;
        }
        // Paragraph
        let mut p_lines = Vec::new();
        while i < lines.len() {
            let t = lines[i].trim();
            if t.is_empty()
                || t.starts_with("==")
                || t == "----"
                || t == "|==="
                || t == "____"
                || t == "===="
                || t == "++++"
                || t.starts_with("* ")
                || t.starts_with(". ")
                || t.starts_with("image::")
                || (t.starts_with('[') && t.ends_with(']'))
            {
                break;
            }
            p_lines.push(t);
            i += 1;
        }
        let inner = render_adoc_inline(
            &p_lines.join(" "),
            base_dir,
            &mut book.images,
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

fn render_adoc_inline(
    input: &str,
    base_dir: &Path,
    images: &mut Vec<NormalizedImage>,
    footnotes: &mut Vec<NormalizedFootnote>,
) -> String {
    let mut out = String::with_capacity(input.len() + 32);
    let bytes = input.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        // Inline footnote: footnote:[text] or footnote:id[text]
        if input[i..].starts_with("footnote:")
            && let Some(open) = input[i + 9..].find('[')
        {
            let bracket_start = i + 9 + open;
            if let Some(close) = input[bracket_start + 1..].find(']') {
                let text = &input[bracket_start + 1..bracket_start + 1 + close];
                let num = footnotes.len() + 1;
                let id = format!("adoc_fn_{num}");
                footnotes.push(NormalizedFootnote {
                    id: id.clone(),
                    body_xhtml: format!("<p>{}</p>", xml_escape(text.trim())),
                });
                out.push_str(&format!(
                    "<a epub:type=\"noteref\" href=\"notes.xhtml#{id}\"><sup>{num}</sup></a>"
                ));
                i = bracket_start + close + 2;
                continue;
            }
        }
        // Inline stem:[...] or latexmath:[...]
        for prefix in ["stem:[", "latexmath:["] {
            if input[i..].starts_with(prefix)
                && let Some(close) = input[i + prefix.len()..].find(']')
            {
                let expr = &input[i + prefix.len()..i + prefix.len() + close];
                out.push_str(&latex_math_to_mathml(expr, false));
                i += prefix.len() + close + 1;
                continue;
            }
        }
        // Inline image: image:path[alt]
        if input[i..].starts_with("image:")
            && !input[i..].starts_with("image::")
            && let Some(open) = input[i + 6..].find('[')
        {
            let src = &input[i + 6..i + 6 + open];
            let bracket_start = i + 6 + open;
            if let Some(close) = input[bracket_start + 1..].find(']') {
                let alt = &input[bracket_start + 1..bracket_start + 1 + close];
                if let Some(href) = register_local_or_data_image(src.trim(), base_dir, images) {
                    out.push_str(&format!(
                        "<img src=\"{}\" alt=\"{}\"/>",
                        xml_escape(&href),
                        xml_escape(alt)
                    ));
                }
                i = bracket_start + close + 2;
                continue;
            }
        }
        // Inline formatting: *bold*, _italic_, `code`, ^sup^, ~sub~
        let b = bytes[i];
        if matches!(b, b'*' | b'_' | b'`' | b'^' | b'~') {
            let delim = b as char;
            if let Some(end) = input[i + 1..].find(delim)
                && end > 0
                && !input[i + 1..i + 1 + end].starts_with(' ')
                && !input[i + 1..i + 1 + end].ends_with(' ')
            {
                let inner = &input[i + 1..i + 1 + end];
                let tag = match b {
                    b'*' => "strong",
                    b'_' => "em",
                    b'`' => "code",
                    b'^' => "sup",
                    _ => "sub",
                };
                if tag == "code" {
                    out.push_str(&format!("<code>{}</code>", xml_escape(inner)));
                } else {
                    out.push_str(&format!(
                        "<{tag}>{}</{tag}>",
                        render_adoc_inline(inner, base_dir, images, footnotes)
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
