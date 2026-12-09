use kt_core::text::win1252_byte_to_char;
use rustc_hash::FxHashMap;
use std::borrow::Cow;

pub(super) fn rewrite_recindex_images<'a>(
    html: &'a str,
    image_ext_by_recindex: &[(usize, String)],
) -> Cow<'a, str> {
    if image_ext_by_recindex.is_empty() || !html.contains("recindex=") {
        return Cow::Borrowed(html);
    }
    let map: FxHashMap<usize, &str> = image_ext_by_recindex
        .iter()
        .map(|(idx, fname)| (*idx, fname.as_str()))
        .collect();

    let needle = "recindex=";
    let mut out = String::with_capacity(html.len() + 64);
    let mut copied = 0usize;
    let mut search_pos = 0usize;
    let bytes = html.as_bytes();

    while let Some(rel) = html[search_pos..].find(needle) {
        let attr_start = search_pos + rel;
        let val_start = attr_start + needle.len();
        if val_start >= bytes.len() {
            break;
        }
        let matched = match bytes[val_start] {
            q @ (b'"' | b'\'') => {
                let mut end = val_start + 1;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
                if end > val_start + 1 && end < bytes.len() && bytes[end] == q {
                    html[val_start + 1..end]
                        .parse::<usize>()
                        .ok()
                        .and_then(|id| map.get(&id).copied())
                        .map(|fname| (end + 1, fname))
                } else {
                    None
                }
            }
            b'0'..=b'9' => {
                let end = val_start + 5;
                if end <= bytes.len() && bytes[val_start..end].iter().all(u8::is_ascii_digit) {
                    html[val_start..end]
                        .parse::<usize>()
                        .ok()
                        .and_then(|id| map.get(&id).copied())
                        .map(|fname| (end, fname))
                } else {
                    None
                }
            }
            _ => None,
        };

        if let Some((attr_end, fname)) = matched {
            out.push_str(&html[copied..attr_start]);
            out.push_str("src=\"images/");
            out.push_str(fname);
            out.push('"');
            copied = attr_end;
            search_pos = attr_end;
        } else {
            search_pos = val_start;
        }
    }

    if copied == 0 {
        return Cow::Borrowed(html);
    }
    out.push_str(&html[copied..]);
    Cow::Owned(out)
}

pub(super) fn find_ascii_ignore_case(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let n = needle.len();
    if n == 0 {
        return Some(0);
    }
    if haystack.len() < n {
        return None;
    }
    let first = needle[0];
    let first_upper = first.to_ascii_uppercase();
    let last_start = haystack.len() - n;
    let mut i = 0;
    if first == first_upper {
        while i <= last_start {
            let rel = haystack[i..=last_start].iter().position(|&b| b == first)?;
            let pos = i + rel;
            if haystack[pos..pos + n].eq_ignore_ascii_case(needle) {
                return Some(pos);
            }
            i = pos + 1;
        }
        return None;
    }
    while i <= last_start {
        if (haystack[i] == first || haystack[i] == first_upper)
            && haystack[i..i + n].eq_ignore_ascii_case(needle)
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

pub(super) fn rfind_ascii_ignore_case(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let n = needle.len();
    if n == 0 {
        return Some(haystack.len());
    }
    if haystack.len() < n {
        return None;
    }
    let first = needle[0];
    let first_upper = first.to_ascii_uppercase();
    let mut end = haystack.len() - n + 1;
    if first == first_upper {
        while end > 0 {
            let pos = haystack[..end].iter().rposition(|&b| b == first)?;
            if haystack[pos..pos + n].eq_ignore_ascii_case(needle) {
                return Some(pos);
            }
            end = pos;
        }
        return None;
    }
    for pos in (0..=haystack.len() - n).rev() {
        if (haystack[pos] == first || haystack[pos] == first_upper)
            && haystack[pos..pos + n].eq_ignore_ascii_case(needle)
        {
            return Some(pos);
        }
    }
    None
}

pub(super) fn is_tag_name_boundary(b: u8) -> bool {
    matches!(b, b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n' | 0x0C)
}

pub(super) fn is_close_tag_boundary(b: u8) -> bool {
    matches!(b, b'>' | b' ' | b'\t' | b'\r' | b'\n' | 0x0C)
}

pub(super) fn find_comment_end(bytes: &[u8], mut i: usize) -> usize {
    while i + 2 < bytes.len() {
        if &bytes[i..i + 3] == b"-->" {
            return i + 3;
        }
        i += 1;
    }
    bytes.len()
}

pub(super) fn find_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'>' => return Some(i),
                _ => {}
            }
        }
        i += 1;
    }
    // Fallback for malformed HTML with an unclosed quote inside a tag
    bytes[start..]
        .iter()
        .position(|&b| b == b'>')
        .map(|rel| start + rel)
}

pub(super) fn is_self_closing_tag(bytes: &[u8], after_name: usize, gt: usize) -> bool {
    let mut j = gt;
    while j > after_name && bytes[j - 1].is_ascii_whitespace() {
        j -= 1;
    }
    j > after_name && bytes[j - 1] == b'/'
}

pub(super) fn find_closing_tag(
    bytes: &[u8],
    mut i: usize,
    tag_name: &[u8],
    skip_nested_tags: bool,
) -> Option<(usize, usize)> {
    let n = tag_name.len();
    while i < bytes.len() {
        let rel = bytes[i..].iter().position(|&b| b == b'<')?;
        let lt = i + rel;
        if skip_nested_tags && bytes[lt..].starts_with(b"<!--") {
            i = find_comment_end(bytes, lt + 4);
            continue;
        }
        if lt + 2 + n < bytes.len()
            && bytes[lt + 1] == b'/'
            && bytes[lt + 2..lt + 2 + n].eq_ignore_ascii_case(tag_name)
            && is_close_tag_boundary(bytes[lt + 2 + n])
            && let Some(gt) = find_tag_end(bytes, lt + 2 + n)
        {
            return Some((lt, gt + 1));
        }
        if skip_nested_tags
            && lt + 1 < bytes.len()
            && (bytes[lt + 1].is_ascii_alphabetic() || matches!(bytes[lt + 1], b'/' | b'!' | b'?'))
        {
            i = find_tag_end(bytes, lt + 1).map_or(bytes.len(), |gt| gt + 1);
        } else {
            i = lt + 1;
        }
    }
    None
}

pub(super) fn skip_non_content_element(bytes: &[u8], lt: usize) -> Option<usize> {
    for tag in [b"script".as_slice(), b"style".as_slice()] {
        let name_end = lt + 1 + tag.len();
        if name_end < bytes.len()
            && bytes[lt + 1..name_end].eq_ignore_ascii_case(tag)
            && is_tag_name_boundary(bytes[name_end])
        {
            let Some(gt) = find_tag_end(bytes, name_end) else {
                return Some(bytes.len());
            };
            if is_self_closing_tag(bytes, name_end, gt) {
                return Some(gt + 1);
            }
            return Some(
                find_closing_tag(bytes, gt + 1, tag, false)
                    .map_or(bytes.len(), |(_, close_end)| close_end),
            );
        }
    }
    None
}

pub(super) fn decode_html_entity(s: &str) -> Option<(char, usize)> {
    let bytes = s.as_bytes();
    if bytes.first().copied() != Some(b'&') {
        return None;
    }
    let max_scan = bytes.len().min(16);
    let mut semi = None;
    for (idx, &b) in bytes.iter().enumerate().take(max_scan).skip(1) {
        if b == b';' {
            semi = Some(idx);
            break;
        }
        if b == b'&' || b.is_ascii_whitespace() || b == b'<' {
            return None;
        }
    }
    let semi = semi?;
    if semi <= 1 {
        return None;
    }
    let body = &s[1..semi];
    let consumed = semi + 1;

    if let Some(num) = body.strip_prefix('#') {
        let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
            if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            u32::from_str_radix(hex, 16).ok()?
        } else {
            if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            num.parse::<u32>().ok()?
        };
        let ch = if (0x80..=0x9F).contains(&code) {
            win1252_byte_to_char(code as u8)
        } else {
            char::from_u32(code)?
        };
        return Some((ch, consumed));
    }

    let mut lower = [0u8; 16];
    let body_bytes = body.as_bytes();
    if body_bytes.len() > lower.len() {
        return None;
    }
    for (dst, &src) in lower.iter_mut().zip(body_bytes) {
        *dst = src.to_ascii_lowercase();
    }
    let ch = match &lower[..body_bytes.len()] {
        b"amp" => '&',
        b"lt" => '<',
        b"gt" => '>',
        b"quot" => '"',
        b"apos" => '\'',
        b"nbsp" => '\u{00A0}',
        b"mdash" => '\u{2014}',
        b"ndash" => '\u{2013}',
        b"hellip" => '\u{2026}',
        b"lsquo" => '\u{2018}',
        b"rsquo" => '\u{2019}',
        b"ldquo" => '\u{201C}',
        b"rdquo" => '\u{201D}',
        b"ensp" => '\u{2002}',
        b"emsp" => '\u{2003}',
        b"thinsp" => '\u{2009}',
        b"laquo" => '\u{00AB}',
        b"raquo" => '\u{00BB}',
        b"copy" => '\u{00A9}',
        b"reg" => '\u{00AE}',
        b"trade" => '\u{2122}',
        b"sect" => '\u{00A7}',
        b"middot" => '\u{00B7}',
        b"bull" => '\u{2022}',
        b"times" => '\u{00D7}',
        _ => return None,
    };
    Some((ch, consumed))
}
