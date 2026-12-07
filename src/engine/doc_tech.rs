use crate::engine::{
    doc_formats::{
        NormalizedBook, NormalizedChapter, NormalizedFootnote, NormalizedImage, decode_text_bytes,
        xml_escape,
    },
    doc_text::{latex_math_to_mathml, register_local_or_data_image},
};
use anyhow::{Context, Result};
use std::{collections::HashMap, fs, path::Path};

// ============================================================================
// Pure-Rust LaTeX (.tex) Parser -> Enhanced Typesetting + MathML + Popups
// ============================================================================

pub fn parse_latex_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let raw = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    let text = decode_text_bytes(&raw);
    let base_dir = path.parent().unwrap_or(Path::new("."));
    parse_latex_str(&text, base_dir, fallback_title)
}

fn strip_latex_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for line in src.lines() {
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\\' {
                out.push(c);
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '%' {
                break;
            } else {
                out.push(c);
            }
        }
        out.push('\n');
    }
    out
}

fn extract_latex_cmd_arg(src: &str, cmd: &str) -> Option<String> {
    let needle = format!("\\{cmd}{{");
    let pos = src.find(&needle)?;
    let (arg, _) = read_latex_brace(src, pos + needle.len() - 1)?;
    let cleaned = arg.split_whitespace().collect::<Vec<_>>().join(" ");
    (!cleaned.is_empty()).then_some(cleaned)
}

fn read_latex_brace(src: &str, start: usize) -> Option<(String, usize)> {
    let bytes = src.as_bytes();
    let mut i = start;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    let content_start = i + 1;
    let mut depth = 1usize;
    i += 1;
    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth -= 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    let end = if depth == 0 { i - 1 } else { i };
    Some((src[content_start..end].to_owned(), i))
}

fn skip_latex_opt_bracket(src: &str, mut i: usize) -> usize {
    let bytes = src.as_bytes();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) == Some(&b'[') {
        i += 1;
        let mut depth = 1usize;
        while i < bytes.len() && depth > 0 {
            if bytes[i] == b'[' {
                depth += 1;
            } else if bytes[i] == b']' {
                depth -= 1;
            }
            i += 1;
        }
    }
    i
}

fn read_latex_opt_bracket(src: &str, mut i: usize) -> Option<(String, usize)> {
    let bytes = src.as_bytes();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) != Some(&b'[') {
        return None;
    }
    let content_start = i + 1;
    i += 1;
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        if bytes[i] == b'[' {
            depth += 1;
        } else if bytes[i] == b']' {
            depth -= 1;
        }
        i += 1;
    }
    let end = if depth == 0 { i - 1 } else { i };
    Some((src[content_start..end].to_owned(), i))
}

fn extract_lstlisting_language(opts: &str) -> Option<String> {
    for part in opts.split(',') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("language") {
            let clean = v
                .trim()
                .trim_matches(|c| matches!(c, '{' | '}' | '"' | '\''))
                .trim();
            if !clean.is_empty() {
                return Some(clean.to_ascii_lowercase());
            }
        }
    }
    None
}

fn format_code_pre_html(code: &str, lang: Option<&str>) -> String {
    if let Some(l) = lang.map(str::trim).filter(|l| {
        !l.is_empty()
            && l.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '#' | '-' | '_'))
    }) {
        format!(
            "<pre><code class=\"language-{}\">{}</code></pre>\n",
            xml_escape(&l.to_ascii_lowercase()),
            xml_escape(code)
        )
    } else {
        format!("<pre><code>{}</code></pre>\n", xml_escape(code))
    }
}

pub(crate) fn parse_latex_str(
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

fn resolve_latex_image(
    raw: &str,
    base_dir: &Path,
    images: &mut Vec<NormalizedImage>,
) -> Option<String> {
    if let Some(h) = register_local_or_data_image(raw, base_dir, images) {
        return Some(h);
    }
    for ext in ["png", "jpg", "jpeg", "webp", "gif"] {
        let candidate = format!("{raw}.{ext}");
        if let Some(h) = register_local_or_data_image(&candidate, base_dir, images) {
            return Some(h);
        }
    }
    None
}

fn render_latex_inline(
    s: &str,
    base_dir: &Path,
    images: &mut Vec<NormalizedImage>,
    footnotes: &mut Vec<NormalizedFootnote>,
) -> String {
    let mut out = String::with_capacity(s.len() + 32);
    let bytes = s.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if s[i..].starts_with("``") {
            out.push('\u{201C}');
            i += 2;
            continue;
        }
        if s[i..].starts_with("''") {
            out.push('\u{201D}');
            i += 2;
            continue;
        }
        if s[i..].starts_with("---") {
            out.push('\u{2014}');
            i += 3;
            continue;
        }
        if s[i..].starts_with("--") {
            out.push('\u{2013}');
            i += 2;
            continue;
        }
        if bytes[i] == b'~' {
            out.push('\u{00A0}');
            i += 1;
            continue;
        }
        // Inline math $...$ or \(...\)
        if bytes[i] == b'$'
            && let Some(end) = s[i + 1..].find('$')
        {
            out.push_str(&latex_math_to_mathml(&s[i + 1..i + 1 + end], false));
            i += end + 2;
            continue;
        }
        if s[i..].starts_with("\\(")
            && let Some(end) = s[i + 2..].find("\\)")
        {
            out.push_str(&latex_math_to_mathml(&s[i + 2..i + 2 + end], false));
            i += end + 4;
            continue;
        }
        if bytes[i] == b'\\' {
            if bytes.get(i + 1) == Some(&b'\\') {
                out.push_str("<br/>");
                i += 2;
                continue;
            }
            if let Some(&esc) = bytes.get(i + 1)
                && matches!(esc, b'%' | b'$' | b'&' | b'#' | b'_' | b'{' | b'}')
            {
                out.push_str(&xml_escape(&(esc as char).to_string()));
                i += 2;
                continue;
            }
            // Non-alphabetic spacing commands (`\,`, `\:`, `\;`, `\ `, `\!`, `\-`)
            if let Some(&sp) = bytes.get(i + 1)
                && matches!(sp, b',' | b':' | b';' | b' ' | b'!' | b'-')
            {
                match sp {
                    b',' => out.push('\u{2009}'),
                    b':' | b';' | b' ' => out.push(' '),
                    _ => {}
                }
                i += 2;
                continue;
            }
            // Non-alphabetic LaTeX accent commands (`\'`, `` \` ``, `\"`, `\^`, `\~`, `\=`, `\.`)
            if let Some(&acc) = bytes.get(i + 1)
                && matches!(acc, b'\'' | b'`' | b'"' | b'^' | b'~' | b'=' | b'.')
            {
                if let Some((base_ch, next)) = read_latex_accent_target(s, i + 2) {
                    push_latex_accented_char(&mut out, acc, base_ch);
                    i = next;
                } else {
                    i += 2;
                }
                continue;
            }
            let cmd_start = i + 1;
            let mut j = cmd_start;
            while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                j += 1;
            }
            let cmd = &s[cmd_start..j];
            match cmd {
                "c" | "v" | "u" | "H" | "r" | "d" => {
                    let acc = cmd.as_bytes()[0];
                    if let Some((base_ch, next)) = read_latex_accent_target(s, j) {
                        push_latex_accented_char(&mut out, acc, base_ch);
                        i = next;
                        continue;
                    }
                    i = j;
                    continue;
                }
                "o" | "O" | "ae" | "AE" | "oe" | "OE" | "aa" | "AA" | "l" | "L" | "ss" | "SS"
                | "i" | "j" | "dag" | "ddag" | "S" | "P" | "copyright" | "pounds"
                | "textdegree" | "ldots" | "dots" | "textemdash" | "textendash" => {
                    let sym = match cmd {
                        "o" => "\u{00F8}",
                        "O" => "\u{00D8}",
                        "ae" => "\u{00E6}",
                        "AE" => "\u{00C6}",
                        "oe" => "\u{0153}",
                        "OE" => "\u{0152}",
                        "aa" => "\u{00E5}",
                        "AA" => "\u{00C5}",
                        "l" => "\u{0142}",
                        "L" => "\u{0141}",
                        "ss" => "\u{00DF}",
                        "SS" => "\u{1E9E}",
                        "i" => "\u{0131}",
                        "j" => "\u{0237}",
                        "dag" => "\u{2020}",
                        "ddag" => "\u{2021}",
                        "S" => "\u{00A7}",
                        "P" => "\u{00B6}",
                        "copyright" => "\u{00A9}",
                        "pounds" => "\u{00A3}",
                        "textdegree" => "\u{00B0}",
                        "ldots" | "dots" => "\u{2026}",
                        "textemdash" => "\u{2014}",
                        "textendash" => "\u{2013}",
                        _ => unreachable!(),
                    };
                    out.push_str(sym);
                    i = if s[j..].starts_with("{}") { j + 2 } else { j };
                    continue;
                }
                "textbf" | "bf" => {
                    if let Some((arg, next)) = read_latex_brace(s, j) {
                        out.push_str(&format!(
                            "<strong>{}</strong>",
                            render_latex_inline(&arg, base_dir, images, footnotes)
                        ));
                        i = next;
                        continue;
                    }
                }
                "textit" | "emph" | "it" => {
                    if let Some((arg, next)) = read_latex_brace(s, j) {
                        out.push_str(&format!(
                            "<em>{}</em>",
                            render_latex_inline(&arg, base_dir, images, footnotes)
                        ));
                        i = next;
                        continue;
                    }
                }
                "texttt" => {
                    if let Some((arg, next)) = read_latex_brace(s, j) {
                        out.push_str(&format!("<code>{}</code>", xml_escape(&arg)));
                        i = next;
                        continue;
                    }
                }
                "underline" => {
                    if let Some((arg, next)) = read_latex_brace(s, j) {
                        out.push_str(&format!(
                            "<u>{}</u>",
                            render_latex_inline(&arg, base_dir, images, footnotes)
                        ));
                        i = next;
                        continue;
                    }
                }
                "textsc" => {
                    if let Some((arg, next)) = read_latex_brace(s, j) {
                        out.push_str(&format!(
                            "<span class=\"scaps\">{}</span>",
                            render_latex_inline(&arg, base_dir, images, footnotes)
                        ));
                        i = next;
                        continue;
                    }
                }
                "textsuperscript" => {
                    if let Some((arg, next)) = read_latex_brace(s, j) {
                        out.push_str(&format!(
                            "<sup>{}</sup>",
                            render_latex_inline(&arg, base_dir, images, footnotes)
                        ));
                        i = next;
                        continue;
                    }
                }
                "textsubscript" => {
                    if let Some((arg, next)) = read_latex_brace(s, j) {
                        out.push_str(&format!(
                            "<sub>{}</sub>",
                            render_latex_inline(&arg, base_dir, images, footnotes)
                        ));
                        i = next;
                        continue;
                    }
                }
                "footnote" => {
                    if let Some((arg, next)) = read_latex_brace(s, j) {
                        let num = footnotes.len() + 1;
                        let id = format!("tex_fn_{num}");
                        let mut dummy = Vec::new();
                        let fn_html = render_latex_inline(&arg, base_dir, images, &mut dummy);
                        footnotes.push(NormalizedFootnote {
                            id: id.clone(),
                            body_xhtml: format!("<p>{fn_html}</p>"),
                        });
                        out.push_str(&format!(
                            "<a epub:type=\"noteref\" href=\"notes.xhtml#{id}\"><sup>{num}</sup></a>"
                        ));
                        i = next;
                        continue;
                    }
                }
                "href" => {
                    if let Some((url, n1)) = read_latex_brace(s, j)
                        && let Some((lbl, n2)) = read_latex_brace(s, n1)
                    {
                        let inner = render_latex_inline(&lbl, base_dir, images, footnotes);
                        if url.starts_with("http://") || url.starts_with("https://") {
                            out.push_str(&format!("<a href=\"{}\">{inner}</a>", xml_escape(&url)));
                        } else {
                            out.push_str(&inner);
                        }
                        i = n2;
                        continue;
                    }
                }
                "url" => {
                    if let Some((url, next)) = read_latex_brace(s, j) {
                        out.push_str(&format!(
                            "<a href=\"{}\">{}</a>",
                            xml_escape(&url),
                            xml_escape(&url)
                        ));
                        i = next;
                        continue;
                    }
                }
                "includegraphics" => {
                    let after_opt = skip_latex_opt_bracket(s, j);
                    if let Some((img_path, next)) = read_latex_brace(s, after_opt) {
                        if let Some(href) = resolve_latex_image(&img_path, base_dir, images) {
                            out.push_str(&format!("<img src=\"{}\" alt=\"\"/>", xml_escape(&href)));
                        }
                        i = next;
                        continue;
                    }
                }
                "label" | "ref" | "cite" => {
                    if let Some((arg, next)) = read_latex_brace(s, j) {
                        if cmd == "cite" {
                            out.push_str(&format!("[{}]", xml_escape(&arg)));
                        }
                        i = next;
                        continue;
                    }
                }
                _ => {
                    i = j;
                    continue;
                }
            }
        }
        if bytes[i] == b'{' || bytes[i] == b'}' {
            i += 1;
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        if ch == '\n' {
            out.push(' ');
        } else {
            out.push_str(&xml_escape(&ch.to_string()));
        }
        i += ch.len_utf8();
    }
    out
}

fn read_latex_accent_target(s: &str, start: usize) -> Option<(char, usize)> {
    let bytes = s.as_bytes();
    let mut i = start;
    while i < bytes.len() && bytes[i] == b' ' {
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }
    if bytes[i] == b'{' {
        let (inner, next) = read_latex_brace(s, i)?;
        let t = inner.trim();
        let ch = if t == "\\i" {
            'i'
        } else if t == "\\j" {
            'j'
        } else {
            t.chars().next()?
        };
        return Some((ch, next));
    }
    if s[i..].starts_with("\\i") && !bytes.get(i + 2).is_some_and(u8::is_ascii_alphabetic) {
        return Some(('i', i + 2));
    }
    if s[i..].starts_with("\\j") && !bytes.get(i + 2).is_some_and(u8::is_ascii_alphabetic) {
        return Some(('j', i + 2));
    }
    let ch = s[i..].chars().next()?;
    Some((ch, i + ch.len_utf8()))
}

fn push_latex_accented_char(out: &mut String, accent: u8, base: char) {
    let precomposed: Option<char> = match (accent, base) {
        // Acute (\')
        (b'\'', 'a') => Some('\u{00E1}'),
        (b'\'', 'e') => Some('\u{00E9}'),
        (b'\'', 'i') => Some('\u{00ED}'),
        (b'\'', 'o') => Some('\u{00F3}'),
        (b'\'', 'u') => Some('\u{00FA}'),
        (b'\'', 'y') => Some('\u{00FD}'),
        (b'\'', 'c') => Some('\u{0107}'),
        (b'\'', 'n') => Some('\u{0144}'),
        (b'\'', 's') => Some('\u{015B}'),
        (b'\'', 'z') => Some('\u{017A}'),
        (b'\'', 'A') => Some('\u{00C1}'),
        (b'\'', 'E') => Some('\u{00C9}'),
        (b'\'', 'I') => Some('\u{00CD}'),
        (b'\'', 'O') => Some('\u{00D3}'),
        (b'\'', 'U') => Some('\u{00DA}'),
        (b'\'', 'Y') => Some('\u{00DD}'),
        (b'\'', 'C') => Some('\u{0106}'),
        (b'\'', 'N') => Some('\u{0143}'),
        (b'\'', 'S') => Some('\u{015A}'),
        (b'\'', 'Z') => Some('\u{0179}'),
        // Grave (\`)
        (b'`', 'a') => Some('\u{00E0}'),
        (b'`', 'e') => Some('\u{00E8}'),
        (b'`', 'i') => Some('\u{00EC}'),
        (b'`', 'o') => Some('\u{00F2}'),
        (b'`', 'u') => Some('\u{00F9}'),
        (b'`', 'A') => Some('\u{00C0}'),
        (b'`', 'E') => Some('\u{00C8}'),
        (b'`', 'I') => Some('\u{00CC}'),
        (b'`', 'O') => Some('\u{00D2}'),
        (b'`', 'U') => Some('\u{00D9}'),
        // Diaeresis / Umlaut (\")
        (b'"', 'a') => Some('\u{00E4}'),
        (b'"', 'e') => Some('\u{00EB}'),
        (b'"', 'i') => Some('\u{00EF}'),
        (b'"', 'o') => Some('\u{00F6}'),
        (b'"', 'u') => Some('\u{00FC}'),
        (b'"', 'y') => Some('\u{00FF}'),
        (b'"', 'A') => Some('\u{00C4}'),
        (b'"', 'E') => Some('\u{00CB}'),
        (b'"', 'I') => Some('\u{00CF}'),
        (b'"', 'O') => Some('\u{00D6}'),
        (b'"', 'U') => Some('\u{00DC}'),
        (b'"', 'Y') => Some('\u{0178}'),
        // Circumflex (\^)
        (b'^', 'a') => Some('\u{00E2}'),
        (b'^', 'e') => Some('\u{00EA}'),
        (b'^', 'i') => Some('\u{00EE}'),
        (b'^', 'o') => Some('\u{00F4}'),
        (b'^', 'u') => Some('\u{00FB}'),
        (b'^', 'c') => Some('\u{0109}'),
        (b'^', 'g') => Some('\u{011D}'),
        (b'^', 'h') => Some('\u{0125}'),
        (b'^', 'j') => Some('\u{0135}'),
        (b'^', 's') => Some('\u{015D}'),
        (b'^', 'w') => Some('\u{0175}'),
        (b'^', 'y') => Some('\u{0177}'),
        (b'^', 'A') => Some('\u{00C2}'),
        (b'^', 'E') => Some('\u{00CA}'),
        (b'^', 'I') => Some('\u{00CE}'),
        (b'^', 'O') => Some('\u{00D4}'),
        (b'^', 'U') => Some('\u{00DB}'),
        // Tilde (\~)
        (b'~', 'a') => Some('\u{00E3}'),
        (b'~', 'n') => Some('\u{00F1}'),
        (b'~', 'o') => Some('\u{00F5}'),
        (b'~', 'A') => Some('\u{00C3}'),
        (b'~', 'N') => Some('\u{00D1}'),
        (b'~', 'O') => Some('\u{00D5}'),
        // Macron (\=)
        (b'=', 'a') => Some('\u{0101}'),
        (b'=', 'e') => Some('\u{0113}'),
        (b'=', 'i') => Some('\u{012B}'),
        (b'=', 'o') => Some('\u{014D}'),
        (b'=', 'u') => Some('\u{016B}'),
        (b'=', 'A') => Some('\u{0100}'),
        (b'=', 'E') => Some('\u{0112}'),
        (b'=', 'I') => Some('\u{012A}'),
        (b'=', 'O') => Some('\u{014C}'),
        (b'=', 'U') => Some('\u{016A}'),
        // Dot above (\.)
        (b'.', 'c') => Some('\u{010B}'),
        (b'.', 'e') => Some('\u{0117}'),
        (b'.', 'g') => Some('\u{0121}'),
        (b'.', 'z') => Some('\u{017C}'),
        (b'.', 'I') => Some('\u{0130}'),
        (b'.', 'C') => Some('\u{010A}'),
        (b'.', 'E') => Some('\u{0116}'),
        (b'.', 'G') => Some('\u{0120}'),
        (b'.', 'Z') => Some('\u{017B}'),
        // Cedilla (\c)
        (b'c', 'c') => Some('\u{00E7}'),
        (b'c', 'C') => Some('\u{00C7}'),
        (b'c', 's') => Some('\u{015F}'),
        (b'c', 'S') => Some('\u{015E}'),
        (b'c', 't') => Some('\u{0163}'),
        (b'c', 'T') => Some('\u{0162}'),
        // Caron (\v)
        (b'v', 'c') => Some('\u{010D}'),
        (b'v', 'C') => Some('\u{010C}'),
        (b'v', 's') => Some('\u{0161}'),
        (b'v', 'S') => Some('\u{0160}'),
        (b'v', 'z') => Some('\u{017E}'),
        (b'v', 'Z') => Some('\u{017D}'),
        (b'v', 'r') => Some('\u{0159}'),
        (b'v', 'R') => Some('\u{0158}'),
        (b'v', 'e') => Some('\u{011B}'),
        (b'v', 'E') => Some('\u{011A}'),
        (b'v', 'n') => Some('\u{0148}'),
        (b'v', 'N') => Some('\u{0147}'),
        (b'v', 'd') => Some('\u{010F}'),
        (b'v', 'D') => Some('\u{010E}'),
        (b'v', 't') => Some('\u{0165}'),
        (b'v', 'T') => Some('\u{0164}'),
        // Breve (\u)
        (b'u', 'a') => Some('\u{0103}'),
        (b'u', 'A') => Some('\u{0102}'),
        (b'u', 'g') => Some('\u{011F}'),
        (b'u', 'G') => Some('\u{011E}'),
        // Double acute (\H)
        (b'H', 'o') => Some('\u{0151}'),
        (b'H', 'O') => Some('\u{0150}'),
        (b'H', 'u') => Some('\u{0171}'),
        (b'H', 'U') => Some('\u{0170}'),
        // Ring above (\r)
        (b'r', 'a') => Some('\u{00E5}'),
        (b'r', 'A') => Some('\u{00C5}'),
        (b'r', 'u') => Some('\u{016F}'),
        (b'r', 'U') => Some('\u{016E}'),
        _ => None,
    };
    if let Some(ch) = precomposed {
        out.push(ch);
        return;
    }
    out.push_str(&xml_escape(&base.to_string()));
    let combining = match accent {
        b'\'' => Some('\u{0301}'),
        b'`' => Some('\u{0300}'),
        b'"' => Some('\u{0308}'),
        b'^' => Some('\u{0302}'),
        b'~' => Some('\u{0303}'),
        b'=' => Some('\u{0304}'),
        b'.' => Some('\u{0307}'),
        b'c' => Some('\u{0327}'),
        b'v' => Some('\u{030C}'),
        b'u' => Some('\u{0306}'),
        b'H' => Some('\u{030B}'),
        b'r' => Some('\u{030A}'),
        b'd' => Some('\u{0323}'),
        _ => None,
    };
    if let Some(comb) = combining {
        out.push(comb);
    }
}

// ============================================================================
// Pure-Rust Org-Mode (.org) Parser
// ============================================================================

pub fn parse_org_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let raw = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    let text = decode_text_bytes(&raw);
    let base_dir = path.parent().unwrap_or(Path::new("."));
    parse_org_str(&text, base_dir, fallback_title)
}

pub(crate) fn parse_org_str(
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
                    let norm = crate::engine::metadata::normalize_series_index(val);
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

// ============================================================================
// Pure-Rust AsciiDoc (.adoc / .asciidoc) Parser
// ============================================================================

pub fn parse_asciidoc_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let raw = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    let text = decode_text_bytes(&raw);
    let base_dir = path.parent().unwrap_or(Path::new("."));
    parse_asciidoc_str(&text, base_dir, fallback_title)
}

pub(crate) fn parse_asciidoc_str(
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
                        let norm = crate::engine::metadata::normalize_series_index(val);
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

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn parses_latex_chapters_math_tables_and_footnotes() {
        let dir = std::env::temp_dir().join(format!("kindle-tex-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let tex = r#"
\documentclass{book}
\title{Principia Mathematica}
\author{Isaac Newton}
\begin{document}
\chapter{Laws of Motion}
Force equals $\vec{F} = m a$\footnote{Second law of motion.}.
\begin{equation}
\frac{dp}{dt} = F
\end{equation}
\begin{tabular}{ll}
Quantity & Unit \\
Force & Newton \\
\end{tabular}
\end{document}
"#;
        let book = parse_latex_str(tex, &dir, "Fallback").unwrap();
        assert_eq!(book.title, "Principia Mathematica");
        assert_eq!(book.authors, vec!["Isaac Newton"]);
        assert_eq!(book.footnotes.len(), 1);
        assert!(book.chapters[0].body_xhtml.contains("<math "));
        assert!(book.chapters[0].body_xhtml.contains("<mfrac>"));
        assert!(book.chapters[0].body_xhtml.contains("<table>"));
        assert!(book.chapters[0].body_xhtml.contains("notes.xhtml#tex_fn_1"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parses_org_mode_headings_tables_code_and_footnotes() {
        let dir = std::env::temp_dir().join(format!("kindle-org-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let org = r#"
#+TITLE: Systems Handbook
#+AUTHOR: Alan Turing
#+SERIES: CS Notes
#+VOLUME: 2

* Chapter One
This has *bold* text[fn:n1] and inline[fn::Inline note text].

| Key | Value |
|-----+-------|
| CPU | RISC  |

#+BEGIN_SRC rust
fn main() {}
#+END_SRC

[fn:n1] Named Org footnote.
"#;
        let book = parse_org_str(org, &dir, "Fallback").unwrap();
        assert_eq!(book.title, "Systems Handbook");
        assert_eq!(book.authors, vec!["Alan Turing"]);
        assert_eq!(book.series.as_deref(), Some("CS Notes"));
        assert_eq!(book.series_index.as_deref(), Some("2"));
        assert_eq!(book.footnotes.len(), 2);
        assert!(
            book.chapters[0]
                .body_xhtml
                .contains("<strong>bold</strong>")
        );
        assert!(book.chapters[0].body_xhtml.contains("<table>"));
        assert!(
            book.chapters[0]
                .body_xhtml
                .contains("<pre><code class=\"language-rust\">")
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parses_latex_accents_and_lstlisting_language_without_leaking_options() {
        let dir = std::env::temp_dir().join(format!("kindle-tex-acc-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let tex = r#"
\documentclass{book}
\title{Spectral Methods}
\begin{document}
\chapter{Optics}
Suppresses chromatic moir\'e, na\"{\i}ve fa\c{c}ade, Schr\"odinger, \v{s}um, \o, \ae, \ss.

\begin{lstlisting}[language=Rust]
pub fn radial_freq(fx: f32, fy: f32) -> f32 {
    (fx * fx + fy * fy).sqrt()
}
\end{lstlisting}

\begin{minted}[linenos]{python}
def f(x): return x + 1
\end{minted}
\end{document}
"#;
        let book = parse_latex_str(tex, &dir, "Fallback").unwrap();
        let html = &book.chapters[0].body_xhtml;
        assert!(html.contains("moir\u{00E9}"), "expected moiré in {html}");
        assert!(!html.contains("moir'e"), "unexpected literal moir'e");
        assert!(html.contains("na\u{00EF}ve"), "expected naïve in {html}");
        assert!(html.contains("fa\u{00E7}ade"), "expected façade in {html}");
        assert!(
            html.contains("Schr\u{00F6}dinger"),
            "expected Schrödinger in {html}"
        );
        assert!(html.contains("\u{0161}um"), "expected šum in {html}");
        assert!(html.contains("\u{00F8}"), "expected ø in {html}");
        assert!(html.contains("\u{00E6}"), "expected æ in {html}");
        assert!(html.contains("\u{00DF}"), "expected ß in {html}");
        assert!(
            html.contains("<pre><code class=\"language-rust\">pub fn radial_freq"),
            "expected language-rust class and stripped [language=Rust]: {html}"
        );
        assert!(
            !html.contains("[language=Rust]"),
            "[language=Rust] option must be stripped from code body"
        );
        assert!(
            html.contains("<pre><code class=\"language-python\">def f(x):"),
            "expected language-python class for minted: {html}"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parses_asciidoc_chapters_admonitions_math_tables_and_footnotes() {
        let dir = std::env::temp_dir().join(format!("kindle-adoc-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let adoc = r#"
= Practical Compilers
Grace Hopper <grace@navy.mil>
:series: Compiler Craft
:volume: 1

== Lexical Analysis

Tokens use *regular* rulesfootnote:[Deterministic finite automata.] with stem:[\alpha + \beta].

NOTE: Keep scanners linear-time.

|===
| Token | Pattern
| ID | [a-z]+
|===
"#;
        let book = parse_asciidoc_str(adoc, &dir, "Fallback").unwrap();
        assert_eq!(book.title, "Practical Compilers");
        assert_eq!(book.authors, vec!["Grace Hopper"]);
        assert_eq!(book.series.as_deref(), Some("Compiler Craft"));
        assert_eq!(book.series_index.as_deref(), Some("1"));
        assert_eq!(book.footnotes.len(), 1);
        assert!(
            book.chapters[0]
                .body_xhtml
                .contains("<strong>NOTE:</strong>")
        );
        assert!(book.chapters[0].body_xhtml.contains("<math "));
        assert!(book.chapters[0].body_xhtml.contains("<table>"));
        assert!(
            book.chapters[0]
                .body_xhtml
                .contains("notes.xhtml#adoc_fn_1")
        );
        let _ = fs::remove_dir_all(dir);
    }
}
