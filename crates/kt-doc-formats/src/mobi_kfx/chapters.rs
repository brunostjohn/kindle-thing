use super::html_scan::{
    decode_html_entity, find_ascii_ignore_case, find_closing_tag, find_comment_end, find_tag_end,
    is_self_closing_tag, is_tag_name_boundary, rfind_ascii_ignore_case, skip_non_content_element,
};

const MAX_HEADING_CHARS: usize = 120;

fn push_heading_char(out: &mut String, prev_ws: &mut bool, ch: char) {
    if ch.is_whitespace() {
        if !*prev_ws {
            out.push(' ');
            *prev_ws = true;
        }
    } else if !ch.is_control() {
        out.push(ch);
        *prev_ws = false;
    }
}

fn clean_heading_inner_html(inner: &str) -> Option<String> {
    let bytes = inner.as_bytes();
    let mut out = String::with_capacity(inner.len().min(128));
    let mut prev_ws = true;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'<' {
            if bytes[i..].starts_with(b"<!--") {
                i = find_comment_end(bytes, i + 4);
                continue;
            }
            if let Some(after_skip) = skip_non_content_element(bytes, i) {
                i = after_skip;
                continue;
            }
            if i + 1 < bytes.len()
                && (bytes[i + 1].is_ascii_alphabetic()
                    || matches!(bytes[i + 1], b'/' | b'!' | b'?'))
            {
                let name_start = if bytes[i + 1] == b'/' { i + 2 } else { i + 1 };
                let mut name_end = name_start;
                while name_end < bytes.len() && bytes[name_end].is_ascii_alphanumeric() {
                    name_end += 1;
                }
                let tag_name = &bytes[name_start..name_end];
                let inserts_space = name_end < bytes.len()
                    && is_tag_name_boundary(bytes[name_end])
                    && (tag_name.eq_ignore_ascii_case(b"br")
                        || tag_name.eq_ignore_ascii_case(b"hr")
                        || tag_name.eq_ignore_ascii_case(b"p")
                        || tag_name.eq_ignore_ascii_case(b"div")
                        || tag_name.eq_ignore_ascii_case(b"li")
                        || tag_name.eq_ignore_ascii_case(b"tr"));
                let Some(gt) = find_tag_end(bytes, i + 1) else {
                    break;
                };
                if inserts_space {
                    push_heading_char(&mut out, &mut prev_ws, ' ');
                }
                i = gt + 1;
                continue;
            }
            push_heading_char(&mut out, &mut prev_ws, '<');
            i += 1;
            continue;
        }
        if b == b'&' {
            if let Some((ch, consumed)) = decode_html_entity(&inner[i..]) {
                push_heading_char(&mut out, &mut prev_ws, ch);
                i += consumed;
                continue;
            }
            push_heading_char(&mut out, &mut prev_ws, '&');
            i += 1;
            continue;
        }
        if b.is_ascii() {
            push_heading_char(&mut out, &mut prev_ws, b as char);
            i += 1;
        } else {
            let ch = inner[i..].chars().next().unwrap();
            push_heading_char(&mut out, &mut prev_ws, ch);
            i += ch.len_utf8();
        }
    }

    if out.ends_with(' ') {
        out.pop();
    }
    if out.is_empty() {
        return None;
    }
    if let Some((byte_idx, _)) = out.char_indices().nth(MAX_HEADING_CHARS) {
        out.truncate(byte_idx);
        let trimmed_len = out.trim_end().len();
        out.truncate(trimmed_len);
    }
    if out.is_empty() { None } else { Some(out) }
}

pub(super) fn extract_chunk_heading_title(chunk: &str) -> Option<String> {
    let bytes = chunk.as_bytes();
    let mut i = 0usize;
    let mut first_title_fallback: Option<String> = None;

    while i < bytes.len() {
        let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') else {
            break;
        };
        let lt = i + rel;

        if bytes[lt..].starts_with(b"<!--") {
            i = find_comment_end(bytes, lt + 4);
            continue;
        }

        if let Some(after_skip) = skip_non_content_element(bytes, lt) {
            i = after_skip;
            continue;
        }

        if lt + 3 < bytes.len()
            && bytes[lt + 1].eq_ignore_ascii_case(&b'h')
            && matches!(bytes[lt + 2], b'1'..=b'6')
            && is_tag_name_boundary(bytes[lt + 3])
        {
            let Some(gt) = find_tag_end(bytes, lt + 3) else {
                break;
            };
            if is_self_closing_tag(bytes, lt + 3, gt) {
                i = gt + 1;
                continue;
            }
            let tag_name = [b'h', bytes[lt + 2]];
            if let Some((close_start, close_end)) = find_closing_tag(bytes, gt + 1, &tag_name, true)
            {
                if let Some(title) = clean_heading_inner_html(&chunk[gt + 1..close_start]) {
                    return Some(title);
                }
                i = close_end;
                continue;
            }
            i = gt + 1;
            continue;
        }

        if first_title_fallback.is_none()
            && lt + 6 < bytes.len()
            && bytes[lt + 1..lt + 6].eq_ignore_ascii_case(b"title")
            && is_tag_name_boundary(bytes[lt + 6])
        {
            let Some(gt) = find_tag_end(bytes, lt + 6) else {
                break;
            };
            if !is_self_closing_tag(bytes, lt + 6, gt)
                && let Some((close_start, close_end)) =
                    find_closing_tag(bytes, gt + 1, b"title", true)
            {
                first_title_fallback = clean_heading_inner_html(&chunk[gt + 1..close_start]);
                i = close_end;
                continue;
            }
            i = gt + 1;
            continue;
        }

        if lt + 1 < bytes.len()
            && (bytes[lt + 1].is_ascii_alphabetic() || matches!(bytes[lt + 1], b'/' | b'!' | b'?'))
        {
            i = find_tag_end(bytes, lt + 1).map_or(bytes.len(), |gt| gt + 1);
        } else {
            i = lt + 1;
        }
    }

    first_title_fallback
}

fn chunk_has_visible_content(chunk: &str) -> bool {
    let bytes = chunk.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'<' {
            if bytes[i..].starts_with(b"<!--") {
                i = find_comment_end(bytes, i + 4);
                continue;
            }
            if let Some(after_skip) = skip_non_content_element(bytes, i) {
                i = after_skip;
                continue;
            }
            if i + 4 < bytes.len()
                && (bytes[i + 1..i + 4].eq_ignore_ascii_case(b"img")
                    || bytes[i + 1..i + 4].eq_ignore_ascii_case(b"svg"))
                && is_tag_name_boundary(bytes[i + 4])
            {
                return true;
            }
            if i + 1 < bytes.len()
                && (bytes[i + 1].is_ascii_alphabetic()
                    || matches!(bytes[i + 1], b'/' | b'!' | b'?'))
            {
                let Some(gt) = find_tag_end(bytes, i + 1) else {
                    return false;
                };
                i = gt + 1;
                continue;
            }
            return true;
        }
        if b == b'&' {
            if let Some((ch, consumed)) = decode_html_entity(&chunk[i..]) {
                if !ch.is_whitespace() && !ch.is_control() {
                    return true;
                }
                i += consumed;
                continue;
            }
            return true;
        }
        if b.is_ascii() {
            if !b.is_ascii_whitespace() && !b.is_ascii_control() {
                return true;
            }
            i += 1;
        } else {
            let ch = chunk[i..].chars().next().unwrap();
            if !ch.is_whitespace() && !ch.is_control() {
                return true;
            }
            i += ch.len_utf8();
        }
    }
    false
}

pub(super) fn split_mobi_html_into_chapters(html: &str) -> Vec<(String, String)> {
    // Scan ASCII tag delimiters case-insensitively on raw UTF-8 bytes without allocating
    // a full-book lowercased String copy.
    let bytes = html.as_bytes();
    let body = if let Some(b_start) = find_ascii_ignore_case(bytes, b"<body")
        && let Some(gt) = bytes[b_start..].iter().position(|&b| b == b'>')
    {
        let start = b_start + gt + 1;
        let end = rfind_ascii_ignore_case(&bytes[start..], b"</body>")
            .map(|e| start + e)
            .unwrap_or(bytes.len());
        &html[start..end]
    } else {
        html
    };

    // Split on <mbp:pagebreak/> variants (case-insensitive)
    let body_bytes = body.as_bytes();
    let mut chunks = Vec::new();
    let mut start = 0usize;
    let mut pos = 0usize;
    while let Some(rel) = find_ascii_ignore_case(&body_bytes[pos..], b"<mbp:pagebreak") {
        let tag_start = pos + rel;
        let Some(gt_rel) = body_bytes[tag_start..].iter().position(|&b| b == b'>') else {
            break;
        };
        let chunk = body[start..tag_start].trim();
        if !chunk.is_empty() && chunk_has_visible_content(chunk) {
            chunks.push(chunk.to_owned());
        }
        start = tag_start + gt_rel + 1;
        pos = start;
    }
    let tail = body[start..].trim();
    if !tail.is_empty() && chunk_has_visible_content(tail) {
        chunks.push(tail.to_owned());
    }
    if chunks.is_empty() {
        chunks.push(body.trim().to_owned());
    }

    chunks
        .into_iter()
        .enumerate()
        .map(|(i, chunk)| {
            let label =
                extract_chunk_heading_title(&chunk).unwrap_or_else(|| format!("Section {}", i + 1));
            (label, chunk)
        })
        .collect()
}
