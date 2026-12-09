use super::format_code_pre_html;
use super::latex_helpers::{
    extract_latex_cmd_arg, extract_lstlisting_language, read_latex_brace, read_latex_opt_bracket,
    resolve_latex_image, skip_latex_opt_bracket, strip_latex_comments,
};
use super::latex_inline::render_latex_inline;
use crate::doc_formats::{
    NormalizedBook, NormalizedChapter, NormalizedFootnote, NormalizedImage, decode_text_bytes,
    xml_escape,
};
use crate::doc_text::latex_math_to_mathml;
use anyhow::{Context, Result};
use std::{fs, path::Path};

pub fn parse_latex_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let raw = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    let text = decode_text_bytes(&raw);
    let base_dir = path.parent().unwrap_or(Path::new("."));
    parse_latex_str(&text, base_dir, fallback_title)
}

pub fn parse_latex_str(
    input: &str,
    base_dir: &Path,
    fallback_title: &str,
) -> Result<NormalizedBook> {
    let cleaned = strip_latex_comments(&input.replace("\r\n", "\n"));
    let mut book = NormalizedBook {
        title: extract_latex_cmd_arg(&cleaned, "title")
            .unwrap_or_else(|| fallback_title.to_owned()),
        language: "en".into(),
        ..Default::default()
    };
    if let Some(author) = extract_latex_cmd_arg(&cleaned, "author") {
        for part in author.split("\\and") {
            let a = part.trim();
            if !a.is_empty() {
                book.authors.push(a.to_owned());
            }
        }
    }
    if let Some(date) = extract_latex_cmd_arg(&cleaned, "date")
        && !date.contains("\\today")
    {
        book.issue_date = Some(date);
    }

    let body = if let Some(b_pos) = cleaned.find("\\begin{document}") {
        let after = &cleaned[b_pos + "\\begin{document}".len()..];
        after.split("\\end{document}").next().unwrap_or(after)
    } else {
        &cleaned
    };

    let split_on_section = !body.contains("\\chapter");
    let mut cur_title = book.title.clone();
    let mut cur_html = String::new();
    let mut has_lead = false;

    let mut i = 0usize;
    let mut para_buf = String::new();

    let flush_para = |para_buf: &mut String,
                      cur_html: &mut String,
                      has_lead: &mut bool,
                      base_dir: &Path,
                      images: &mut Vec<NormalizedImage>,
                      footnotes: &mut Vec<NormalizedFootnote>| {
        let raw = para_buf.trim().to_owned();
        para_buf.clear();
        if raw.is_empty() {
            return;
        }
        let inner = render_latex_inline(&raw, base_dir, images, footnotes);
        if inner.trim().is_empty() {
            return;
        }
        if !*has_lead && !inner.starts_with("<img ") && !inner.starts_with("<math ") {
            cur_html.push_str(&format!("<p class=\"chapter-lead\">{inner}</p>\n"));
            *has_lead = true;
        } else {
            cur_html.push_str(&format!("<p>{inner}</p>\n"));
        }
    };

    let bytes = body.as_bytes();
    while i < bytes.len() {
        // Paragraph boundary (\n\n)
        if bytes[i] == b'\n' && bytes.get(i + 1) == Some(&b'\n') {
            flush_para(
                &mut para_buf,
                &mut cur_html,
                &mut has_lead,
                base_dir,
                &mut book.images,
                &mut book.footnotes,
            );
            while i < bytes.len() && bytes[i] == b'\n' {
                i += 1;
            }
            continue;
        }

        // Display math \[ ... \] or $$ ... $$
        if body[i..].starts_with("\\[")
            && let Some(end) = body[i + 2..].find("\\]")
        {
            flush_para(
                &mut para_buf,
                &mut cur_html,
                &mut has_lead,
                base_dir,
                &mut book.images,
                &mut book.footnotes,
            );
            let mml = latex_math_to_mathml(&body[i + 2..i + 2 + end], true);
            if !mml.is_empty() {
                cur_html.push_str(&format!("<div>{mml}</div>\n"));
            }
            i += end + 4;
            continue;
        }
        if body[i..].starts_with("$$")
            && let Some(end) = body[i + 2..].find("$$")
        {
            flush_para(
                &mut para_buf,
                &mut cur_html,
                &mut has_lead,
                base_dir,
                &mut book.images,
                &mut book.footnotes,
            );
            let mml = latex_math_to_mathml(&body[i + 2..i + 2 + end], true);
            if !mml.is_empty() {
                cur_html.push_str(&format!("<div>{mml}</div>\n"));
            }
            i += end + 4;
            continue;
        }

        // Block environments \begin{env}...\end{env}
        if body[i..].starts_with("\\begin{")
            && let Some((env, after_begin)) = read_latex_brace(body, i + "\\begin".len())
        {
            let end_tag = format!("\\end{{{env}}}");
            if let Some(end_rel) = body[after_begin..].find(&end_tag) {
                flush_para(
                    &mut para_buf,
                    &mut cur_html,
                    &mut has_lead,
                    base_dir,
                    &mut book.images,
                    &mut book.footnotes,
                );
                let env_body = &body[after_begin..after_begin + end_rel];
                let base_env = env.trim_end_matches('*');
                match base_env {
                    "equation" | "align" | "gather" | "displaymath" => {
                        let mml = latex_math_to_mathml(env_body, true);
                        if !mml.is_empty() {
                            cur_html.push_str(&format!("<div>{mml}</div>\n"));
                        }
                    }
                    "verbatim" | "lstlisting" | "minted" => {
                        let mut code_slice = env_body;
                        let mut lang: Option<String> = None;
                        if base_env == "lstlisting" {
                            if let Some((opts, next)) = read_latex_opt_bracket(code_slice, 0) {
                                lang = extract_lstlisting_language(&opts);
                                code_slice = &code_slice[next..];
                            }
                        } else if base_env == "minted" {
                            let after_opt = skip_latex_opt_bracket(code_slice, 0);
                            if let Some((minted_lang, next)) =
                                read_latex_brace(code_slice, after_opt)
                            {
                                let trimmed_lang = minted_lang.trim();
                                if !trimmed_lang.is_empty() {
                                    lang = Some(trimmed_lang.to_ascii_lowercase());
                                }
                                code_slice = &code_slice[next..];
                            }
                        }
                        cur_html.push_str(&format_code_pre_html(
                            code_slice.trim_matches('\n'),
                            lang.as_deref(),
                        ));
                    }
                    "quote" | "quotation" | "abstract" => {
                        let inner = render_latex_inline(
                            env_body.trim(),
                            base_dir,
                            &mut book.images,
                            &mut book.footnotes,
                        );
                        cur_html.push_str(&format!("<blockquote><p>{inner}</p></blockquote>\n"));
                    }
                    "itemize" | "enumerate" => {
                        let tag = if base_env == "enumerate" { "ol" } else { "ul" };
                        cur_html.push_str(&format!("<{tag}>\n"));
                        for item in env_body.split("\\item").skip(1) {
                            let clean = item.trim();
                            if !clean.is_empty() {
                                let inner = render_latex_inline(
                                    clean,
                                    base_dir,
                                    &mut book.images,
                                    &mut book.footnotes,
                                );
                                cur_html.push_str(&format!("  <li>{inner}</li>\n"));
                            }
                        }
                        cur_html.push_str(&format!("</{tag}>\n"));
                    }
                    "tabular" => {
                        // Skip column spec {lcr}
                        let tbl_src = if let Some((_, next)) = read_latex_brace(env_body, 0) {
                            &env_body[next..]
                        } else {
                            env_body
                        };
                        cur_html.push_str("<table>\n");
                        for (ri, raw_row) in tbl_src.split("\\\\").enumerate() {
                            let row = raw_row
                                .replace("\\hline", "")
                                .replace("\\toprule", "")
                                .replace("\\midrule", "")
                                .replace("\\bottomrule", "");
                            if row.trim().is_empty() {
                                continue;
                            }
                            let ctag = if ri == 0 { "th" } else { "td" };
                            cur_html.push_str("  <tr>");
                            for cell in row.split('&') {
                                let inner = render_latex_inline(
                                    cell.trim(),
                                    base_dir,
                                    &mut book.images,
                                    &mut book.footnotes,
                                );
                                cur_html.push_str(&format!("<{ctag}>{inner}</{ctag}>"));
                            }
                            cur_html.push_str("</tr>\n");
                        }
                        cur_html.push_str("</table>\n");
                    }
                    "figure" => {
                        let cap = extract_latex_cmd_arg(env_body, "caption");
                        if let Some(inc_pos) = env_body.find("\\includegraphics") {
                            let after_opt = skip_latex_opt_bracket(
                                env_body,
                                inc_pos + "\\includegraphics".len(),
                            );
                            if let Some((img_path, _)) = read_latex_brace(env_body, after_opt)
                                && let Some(href) =
                                    resolve_latex_image(&img_path, base_dir, &mut book.images)
                            {
                                cur_html.push_str("<figure>");
                                cur_html.push_str(&format!(
                                    "<img src=\"{}\" alt=\"{}\"/>",
                                    xml_escape(&href),
                                    xml_escape(cap.as_deref().unwrap_or(""))
                                ));
                                if let Some(c) = cap {
                                    cur_html.push_str(&format!(
                                        "<figcaption>{}</figcaption>",
                                        render_latex_inline(
                                            &c,
                                            base_dir,
                                            &mut book.images,
                                            &mut book.footnotes
                                        )
                                    ));
                                }
                                cur_html.push_str("</figure>\n");
                            }
                        }
                    }
                    _ => {
                        let inner = render_latex_inline(
                            env_body.trim(),
                            base_dir,
                            &mut book.images,
                            &mut book.footnotes,
                        );
                        if !inner.trim().is_empty() {
                            cur_html.push_str(&format!("<p>{inner}</p>\n"));
                        }
                    }
                }
                i = after_begin + end_rel + end_tag.len();
                continue;
            }
        }

        // Sectioning commands (\part, \chapter, \section, \subsection, \subsubsection)
        if bytes[i] == b'\\' {
            let mut handled_sec = false;
            for (cmd, lvl, is_split) in [
                ("\\part", 1u8, true),
                ("\\chapter", 1u8, true),
                (
                    "\\section",
                    if split_on_section { 1 } else { 2 },
                    split_on_section,
                ),
                ("\\subsection", 3, false),
                ("\\subsubsection", 4, false),
            ] {
                if body[i..].starts_with(cmd) {
                    let mut after = i + cmd.len();
                    if bytes.get(after) == Some(&b'*') {
                        after += 1;
                    }
                    after = skip_latex_opt_bracket(body, after);
                    if let Some((heading, next)) = read_latex_brace(body, after) {
                        flush_para(
                            &mut para_buf,
                            &mut cur_html,
                            &mut has_lead,
                            base_dir,
                            &mut book.images,
                            &mut book.footnotes,
                        );
                        if is_split && !cur_html.trim().is_empty() {
                            let href = format!("ch{}.xhtml", book.chapters.len());
                            book.chapters.push(NormalizedChapter {
                                title: cur_title.clone(),
                                href,
                                body_xhtml: std::mem::take(&mut cur_html),
                            });
                            has_lead = false;
                        }
                        let inner = render_latex_inline(
                            &heading,
                            base_dir,
                            &mut book.images,
                            &mut book.footnotes,
                        );
                        if is_split && !heading.trim().is_empty() {
                            cur_title = heading.trim().to_owned();
                        }
                        cur_html.push_str(&format!("<h{lvl}>{inner}</h{lvl}>\n"));
                        i = next;
                        handled_sec = true;
                        break;
                    }
                }
            }
            if handled_sec {
                continue;
            }
            // Skip boilerplate document commands
            for skip in [
                "\\maketitle",
                "\\tableofcontents",
                "\\newpage",
                "\\clearpage",
            ] {
                if body[i..].starts_with(skip) {
                    i += skip.len();
                    handled_sec = true;
                    break;
                }
            }
            if handled_sec {
                continue;
            }
        }

        let ch = body[i..].chars().next().unwrap();
        para_buf.push(ch);
        i += ch.len_utf8();
    }

    flush_para(
        &mut para_buf,
        &mut cur_html,
        &mut has_lead,
        base_dir,
        &mut book.images,
        &mut book.footnotes,
    );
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
