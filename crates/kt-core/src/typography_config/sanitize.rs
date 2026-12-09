//! Custom user CSS sanitization (control chars, HTML breakout tags, `@import`, unsafe URIs).

use super::MAX_CUSTOM_CSS_BYTES;

fn is_trivially_clean_custom_css(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() > MAX_CUSTOM_CSS_BYTES {
        return false;
    }
    let mut has_colon = false;
    for &b in bytes {
        if !matches!(b, 0x20..=0x7E | b'\n' | b'\t') {
            return false;
        }
        if matches!(b, b'<' | b'>' | b'@' | b'(') {
            return false;
        }
        if b == b':' {
            has_colon = true;
        }
    }
    if has_colon {
        if bytes.len() >= 8
            && bytes
                .windows(8)
                .any(|w| w.eq_ignore_ascii_case(b"behavior") || w.eq_ignore_ascii_case(b"vbscript"))
        {
            return false;
        }
        if bytes.len() >= 10
            && bytes
                .windows(10)
                .any(|w| w.eq_ignore_ascii_case(b"javascript"))
        {
            return false;
        }
        if bytes.len() >= 12
            && bytes
                .windows(12)
                .any(|w| w.eq_ignore_ascii_case(b"-moz-binding"))
        {
            return false;
        }
    }
    true
}

/// Sanitize user-supplied custom CSS by removing control characters, HTML breakout tags,
/// `@import` rules, unsafe script/network URIs, and legacy script expressions, then safely
/// capping the UTF-8 byte length at [`MAX_CUSTOM_CSS_BYTES`] (32 KiB).
pub fn sanitize_custom_css(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    if is_trivially_clean_custom_css(raw) {
        return raw.trim().to_owned();
    }

    let mut normalized = String::with_capacity(raw.len().min(MAX_CUSTOM_CSS_BYTES + 256));
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            normalized.push('\n');
            continue;
        }
        if ch == '\n' || ch == '\t' {
            normalized.push(ch);
            continue;
        }
        if ch.is_control()
            || matches!(
                ch,
                '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
            )
        {
            continue;
        }
        normalized.push(ch);
    }

    let mut current = normalized;
    for _ in 0..4 {
        let next = sanitize_custom_css_pass(&current);
        if next == current {
            break;
        }
        current = next;
    }

    let trimmed = current.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let mut result = trimmed.to_owned();
    if result.len() > MAX_CUSTOM_CSS_BYTES {
        let mut end = MAX_CUSTOM_CSS_BYTES;
        while end > 0 && !result.is_char_boundary(end) {
            end -= 1;
        }
        result.truncate(end);
        let trimmed_len = result.trim_end().len();
        result.truncate(trimmed_len);
    }
    result
}

fn skip_css_ws_and_comments(s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes[idx].is_ascii_whitespace() {
            idx += 1;
            continue;
        }
        if idx + 1 < bytes.len() && bytes[idx] == b'/' && bytes[idx + 1] == b'*' {
            if let Some(end_rel) = s[idx + 2..].find("*/") {
                idx += 2 + end_rel + 2;
                continue;
            } else {
                return bytes.len();
            }
        }
        break;
    }
    idx
}

fn strip_css_comments_for_inspection(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut idx = 0usize;
    while idx < bytes.len() {
        if idx + 1 < bytes.len() && bytes[idx] == b'/' && bytes[idx + 1] == b'*' {
            if let Some(end_rel) = s[idx + 2..].find("*/") {
                idx += 2 + end_rel + 2;
                continue;
            } else {
                break;
            }
        }
        let ch = s[idx..].chars().next().unwrap();
        out.push(ch);
        idx += ch.len_utf8();
    }
    out
}

fn sanitize_custom_css_pass(normalized: &str) -> String {
    let lower = normalized.to_ascii_lowercase();
    let bytes = normalized.as_bytes();
    let lower_bytes = lower.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len.min(MAX_CUSTOM_CSS_BYTES));
    let mut i = 0usize;

    while i < len {
        let rest_lower = &lower[i..];

        if rest_lower.starts_with("<script") {
            if let Some(close_rel) = rest_lower.find("</script") {
                i += close_rel + "</script".len();
                if let Some(gt) = lower[i..].find('>') {
                    i += gt + 1;
                }
            } else {
                break;
            }
            continue;
        }

        if rest_lower.starts_with("</style")
            || rest_lower.starts_with("<style")
            || rest_lower.starts_with("</script")
        {
            if let Some(gt) = rest_lower.find('>') {
                i += gt + 1;
            } else {
                break;
            }
            continue;
        }
        if rest_lower.starts_with("<!--") {
            i += 4;
            continue;
        }
        if rest_lower.starts_with("-->") {
            i += 3;
            continue;
        }

        if rest_lower.starts_with("@import")
            && lower_bytes
                .get(i + "@import".len())
                .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'-' && *b != b'_')
        {
            i += "@import".len();
            let mut quote: Option<u8> = None;
            while i < len {
                let b = bytes[i];
                if let Some(q) = quote {
                    if b == b'\\' && i + 1 < len {
                        i += 2;
                        continue;
                    }
                    if b == q {
                        quote = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b';' {
                    i += 1;
                    break;
                } else if b == b'\n' {
                    break;
                }
                i += 1;
            }
            continue;
        }

        if let Some(after_kw) = rest_lower.strip_prefix("expression")
            && (i == 0
                || !lower_bytes[i - 1].is_ascii_alphanumeric()
                    && lower_bytes[i - 1] != b'-'
                    && lower_bytes[i - 1] != b'_')
        {
            let ws_len = skip_css_ws_and_comments(after_kw);
            if after_kw[ws_len..].starts_with('(') {
                i += "expression".len() + ws_len + 1;
                let mut depth = 1i32;
                while i < len && depth > 0 {
                    match bytes[i] {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        b'}' => break,
                        _ => {}
                    }
                    i += 1;
                }
                continue;
            }
        }

        let prev_is_ident = i > 0
            && (lower_bytes[i - 1].is_ascii_alphanumeric()
                || lower_bytes[i - 1] == b'-'
                || lower_bytes[i - 1] == b'_');
        if !prev_is_ident
            && let Some(after_kw) = rest_lower
                .strip_prefix("behavior")
                .or_else(|| rest_lower.strip_prefix("-moz-binding"))
        {
            let ws_len = skip_css_ws_and_comments(after_kw);
            if after_kw[ws_len..].starts_with(':') {
                while i < len && bytes[i] != b';' && bytes[i] != b'}' && bytes[i] != b'\n' {
                    i += 1;
                }
                if i < len && bytes[i] == b';' {
                    i += 1;
                }
                continue;
            }
        }

        if !prev_is_ident && let Some(after_kw) = rest_lower.strip_prefix("url") {
            let ws_len = skip_css_ws_and_comments(after_kw);
            if after_kw[ws_len..].starts_with('(')
                && let Some(close_rel) = rest_lower["url".len() + ws_len + 1..].find(')')
            {
                let inner_start = "url".len() + ws_len + 1;
                let inner_clean = strip_css_comments_for_inspection(
                    &rest_lower[inner_start..inner_start + close_rel],
                );
                let inner = inner_clean
                    .trim()
                    .trim_matches(|c: char| c == '"' || c == '\'' || c.is_ascii_whitespace());
                let is_unsafe = inner.starts_with("http:")
                    || inner.starts_with("https:")
                    || inner.starts_with("//")
                    || inner.starts_with("file:")
                    || inner.starts_with("ftp:")
                    || inner.starts_with("javascript:")
                    || inner.starts_with("vbscript:")
                    || inner.starts_with("data:");
                if is_unsafe {
                    i += inner_start + close_rel + 1;
                    continue;
                }
            }
        }

        if rest_lower.starts_with("javascript:") {
            i += "javascript:".len();
            continue;
        }
        if rest_lower.starts_with("vbscript:") {
            i += "vbscript:".len();
            continue;
        }

        let ch = normalized[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}
