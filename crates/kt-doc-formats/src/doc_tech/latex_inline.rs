use super::latex_helpers::{
    push_latex_accented_char, read_latex_accent_target, read_latex_brace, resolve_latex_image,
    skip_latex_opt_bracket,
};
use crate::doc_formats::{NormalizedFootnote, NormalizedImage, xml_escape};
use crate::doc_text::latex_math_to_mathml;
use std::path::Path;

pub(super) fn render_latex_inline(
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
