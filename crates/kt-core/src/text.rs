//! Shared text, XML, CSV, CSS, URL, and filename normalization utilities.

use std::borrow::Cow;

/// Collapse all runs of Unicode whitespace into single ASCII spaces and trim ends.
pub fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Escape text for safe insertion into XML text nodes and double/single-quoted attributes,
/// stripping disallowed XML 1.0 control characters.
pub fn xml_escape_into(s: &str, out: &mut String) {
    let mut last = 0usize;
    for (i, ch) in s.char_indices() {
        let rep = match ch {
            '&' => Some("&amp;"),
            '<' => Some("&lt;"),
            '>' => Some("&gt;"),
            '"' => Some("&quot;"),
            '\'' => Some("&#39;"),
            c if c.is_control() && !matches!(c, '\n' | '\r' | '\t') => Some(""),
            _ => None,
        };
        if let Some(r) = rep {
            if i > last {
                out.push_str(&s[last..i]);
            }
            out.push_str(r);
            last = i + ch.len_utf8();
        }
    }
    if last < s.len() {
        out.push_str(&s[last..]);
    }
}

pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    xml_escape_into(s, &mut out);
    out
}

/// RFC 4180 CSV field escaping.
pub fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        let mut out = String::with_capacity(field.len() + 2);
        out.push('"');
        for ch in field.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
        out
    } else {
        field.to_owned()
    }
}

/// Strip `/* ... */` CSS block comments, borrowing input without allocation when none exist.
pub fn strip_css_comments(css: &str) -> Cow<'_, str> {
    let Some(first) = css.find("/*") else {
        return Cow::Borrowed(css);
    };
    let mut out = String::with_capacity(css.len());
    out.push_str(&css[..first]);
    let mut rest = &css[first + 2..];
    if let Some(end) = rest.find("*/") {
        rest = &rest[end + 2..];
    } else {
        return Cow::Owned(out);
    }
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        if let Some(end) = rest[start + 2..].find("*/") {
            rest = &rest[start + 2 + end + 2..];
        } else {
            return Cow::Owned(out);
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Decode `%XX` UTF-8 percent-encoded sequences cleanly, preserving invalid sequences verbatim.
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Extract a clean stem from a filename or relative path, stripping trailing `-<16 hex>` hashes.
pub fn clean_filename_stem(filename: &str) -> String {
    let leaf = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    let stem = match leaf.rsplit_once('.') {
        Some((s, ext)) if !s.is_empty() && !ext.is_empty() => s,
        _ => leaf,
    };
    let without_hash = if let Some((prefix, suffix)) = stem.rsplit_once('-')
        && !prefix.is_empty()
        && suffix.len() == 16
        && suffix.bytes().all(|b| b.is_ascii_hexdigit())
    {
        prefix
    } else {
        stem
    };
    let trimmed = without_hash.trim();
    if trimmed.is_empty() {
        stem.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Strip bracketed/parenthetical rip tags and underscores from titles before search queries.
pub fn clean_search_title(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut depth_paren = 0usize;
    let mut depth_bracket = 0usize;
    for ch in raw.chars() {
        match ch {
            '(' => depth_paren += 1,
            ')' => depth_paren = depth_paren.saturating_sub(1),
            '[' => depth_bracket += 1,
            ']' => depth_bracket = depth_bracket.saturating_sub(1),
            _ if depth_paren == 0 && depth_bracket == 0 => {
                if ch == '_' {
                    out.push(' ');
                } else {
                    out.push(ch);
                }
            }
            _ => {}
        }
    }
    let cleaned = collapse_whitespace(&out);
    if cleaned.is_empty() {
        raw.trim().to_owned()
    } else {
        cleaned
    }
}

/// ASCII case-insensitive substring check without allocating.
pub fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    hb.len() >= nb.len() && hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb))
}

/// Zero-allocation case-insensitive substring check where `needle_lower` is already lowercased
/// (fast ASCII byte scan with full Unicode fallback).
#[inline]
pub fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle_lower.is_ascii() {
        let hb = haystack.as_bytes();
        let nb = needle_lower.as_bytes();
        if nb.len() > hb.len() {
            return false;
        }
        let first = nb[0];
        let last = hb.len() - nb.len();
        for i in 0..=last {
            if hb[i].to_ascii_lowercase() == first
                && hb[i + 1..i + nb.len()]
                    .iter()
                    .zip(&nb[1..])
                    .all(|(&h, &n)| h.to_ascii_lowercase() == n)
            {
                return true;
            }
        }
        return false;
    }
    haystack.to_lowercase().contains(needle_lower)
}

/// Strip raw `<...>` HTML tags and collapse whitespace into plain text.
pub fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    collapse_whitespace(&out)
}

/// Resolve a relative or protocol-relative URL against an HTTPS base origin/prefix.
pub fn absolutize_url(base: &str, href: &str) -> String {
    let trimmed = href.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_owned()
    } else if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else if trimmed.starts_with('/') {
        format!("{}{trimmed}", base.trim_end_matches('/'))
    } else {
        format!("{}/{trimmed}", base.trim_end_matches('/'))
    }
}

/// Pure-Rust base64 decoder operating directly on raw ASCII bytes (ignoring ASCII whitespace).
pub fn decode_base64_bytes(input: &[u8]) -> Vec<u8> {
    const B64_LUT: [u8; 256] = {
        let mut t = [0xFFu8; 256];
        let mut i = b'A';
        while i <= b'Z' {
            t[i as usize] = i - b'A';
            i += 1;
        }
        let mut i = b'a';
        while i <= b'z' {
            t[i as usize] = i - b'a' + 26;
            i += 1;
        }
        let mut i = b'0';
        while i <= b'9' {
            t[i as usize] = i - b'0' + 52;
            i += 1;
        }
        t[b'+' as usize] = 62;
        t[b'-' as usize] = 62;
        t[b'/' as usize] = 63;
        t[b'_' as usize] = 63;
        t[b'=' as usize] = 0xFE;
        t
    };

    let mut out = Vec::with_capacity((input.len() * 3) / 4);
    let mut acc = 0u32;
    let mut bits = 0u8;
    for &b in input {
        let val = B64_LUT[b as usize];
        if val < 64 {
            acc = (acc << 6) | (val as u32);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push(((acc >> bits) & 0xFF) as u8);
            }
        } else if val == 0xFE {
            break;
        }
    }
    out
}

/// Pure-Rust base64 decoder ignoring ASCII whitespace (for FB2 `<binary>` & HTML `data:` URIs).
pub fn decode_base64(input: &str) -> Vec<u8> {
    decode_base64_bytes(input.as_bytes())
}

/// Decode UTF-8 (with or without BOM), UTF-16 LE/BE (with BOM), or Windows-1252 bytes into UTF-8.
pub fn decode_text_bytes(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return decode_utf8_or_win1252(rest);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    decode_utf8_or_win1252(bytes)
}

fn decode_utf8_or_win1252(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(bytes.len() + bytes.len() / 8);
    for &b in bytes {
        out.push(win1252_byte_to_char(b));
    }
    out
}

pub fn win1252_byte_to_char(b: u8) -> char {
    match b {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        other => other as char,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_text_helpers_behave_consistently() {
        assert_eq!(collapse_whitespace("  hello \n\t  world  "), "hello world");
        assert_eq!(xml_escape("A & <B> \"'"), "A &amp; &lt;B&gt; &quot;&#39;");
        assert_eq!(csv_escape("plain"), "plain");
        assert_eq!(csv_escape("a, \"b\""), "\"a, \"\"b\"\"\"");
        assert_eq!(
            strip_css_comments("p { /* hi */ color: red; }"),
            "p {  color: red; }"
        );
        assert_eq!(percent_decode("hello%20world%2F1"), "hello world/1");
        assert_eq!(clean_filename_stem("dir/Dune-0123456789abcdef.kfx"), "Dune");
        assert!(contains_ascii_ignore_case("Hello World", "wOrLd"));
        assert!(contains_ci("Hello World", "world"));
        assert!(!contains_ci("Hello World", "planet"));
        assert!(contains_ci("Café Müller", "müller"));
        assert_eq!(strip_html_tags("<p>Hello <b>World</b></p>"), "Hello World");
        assert_eq!(
            absolutize_url("https://example.com/", "/a/b"),
            "https://example.com/a/b"
        );
        assert_eq!(decode_base64("aGVsbG8="), b"hello");
    }
}
