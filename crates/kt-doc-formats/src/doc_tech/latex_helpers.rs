use crate::doc_formats::{NormalizedImage, xml_escape};
use crate::doc_text::register_local_or_data_image;
use std::path::Path;

pub(super) fn strip_latex_comments(src: &str) -> String {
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

pub(super) fn extract_latex_cmd_arg(src: &str, cmd: &str) -> Option<String> {
    let needle = format!("\\{cmd}{{");
    let pos = src.find(&needle)?;
    let (arg, _) = read_latex_brace(src, pos + needle.len() - 1)?;
    let cleaned = arg.split_whitespace().collect::<Vec<_>>().join(" ");
    (!cleaned.is_empty()).then_some(cleaned)
}

pub(super) fn read_latex_brace(src: &str, start: usize) -> Option<(String, usize)> {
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

pub(super) fn skip_latex_opt_bracket(src: &str, mut i: usize) -> usize {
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

pub(super) fn read_latex_opt_bracket(src: &str, mut i: usize) -> Option<(String, usize)> {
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

pub(super) fn extract_lstlisting_language(opts: &str) -> Option<String> {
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

pub(super) fn resolve_latex_image(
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

pub(super) fn read_latex_accent_target(s: &str, start: usize) -> Option<(char, usize)> {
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

pub(super) fn push_latex_accented_char(out: &mut String, accent: u8, base: char) {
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
