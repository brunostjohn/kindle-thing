use super::{dict::parse_first_indirect_ref, xref_io::find_startxref_in_tail};

#[inline]
pub(crate) fn is_pdf_whitespace(b: u8) -> bool {
    matches!(b, 0x00 | b'\t' | b'\n' | 0x0C | b'\r' | b' ')
}

#[inline]
pub(crate) fn is_pdf_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

#[inline]
pub(crate) fn is_pdf_ws_or_delim(b: u8) -> bool {
    is_pdf_whitespace(b) || is_pdf_delimiter(b)
}

#[inline]
pub(crate) fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let (&first, rest) = needle.split_first()?;
    if needle.len() > haystack.len() {
        return None;
    }
    if rest.is_empty() {
        return haystack.iter().position(|&b| b == first);
    }
    let last_start = haystack.len() - needle.len();
    let mut pos = 0usize;
    while pos <= last_start {
        let rel = haystack[pos..=last_start]
            .iter()
            .position(|&b| b == first)?;
        let idx = pos + rel;
        if &haystack[idx + 1..idx + needle.len()] == rest {
            return Some(idx);
        }
        pos = idx + 1;
    }
    None
}

#[inline]
pub(crate) fn rfind_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let (&first, rest) = needle.split_first()?;
    if needle.len() > haystack.len() {
        return None;
    }
    if rest.is_empty() {
        return haystack.iter().rposition(|&b| b == first);
    }
    let mut end = haystack.len() - needle.len() + 1;
    while end > 0 {
        let idx = haystack[..end].iter().rposition(|&b| b == first)?;
        if &haystack[idx + 1..idx + needle.len()] == rest {
            return Some(idx);
        }
        end = idx;
    }
    None
}

fn slice_has_encrypt_marker(slice: &[u8]) -> bool {
    let mut pos = 0usize;
    while let Some(rel) = find_subslice(&slice[pos..], b"/Encrypt") {
        let after = pos + rel + 8;
        if let Some(&next) = slice.get(after)
            && (is_pdf_whitespace(next) || (next == b'<' && slice.get(after + 1) == Some(&b'<')))
        {
            let mut ws = after;
            while ws < slice.len() && is_pdf_whitespace(slice[ws]) {
                ws += 1;
            }
            if !slice[ws..].starts_with(b"null") {
                return true;
            }
        }
        pos = after;
    }
    false
}

pub(crate) fn has_encrypt_marker(data: &[u8]) -> bool {
    // Fast path for small PDFs (<= 256 KiB): scan full buffer with SIMD-accelerated search.
    if data.len() <= 256 * 1024 {
        return slice_has_encrypt_marker(data);
    }
    // On large PDFs (up to multi-GB comics), `/Encrypt` lives in the trailer / XRef stream
    // at the tail or linearized head — never scan gigabytes of compressed JPEG image streams.
    const WINDOW: usize = 64 * 1024;
    if slice_has_encrypt_marker(&data[data.len() - WINDOW..])
        || slice_has_encrypt_marker(&data[..WINDOW])
    {
        return true;
    }
    // Also check the window around `startxref` if it sits outside the head/tail 64 KiB.
    if let Some(off) = find_startxref_in_tail(&data[data.len() - WINDOW..]) {
        let base = find_subslice(&data[..1024], b"%PDF-").unwrap_or(0);
        if let Some(abs) = base.checked_add(off as usize)
            && abs < data.len()
        {
            let win_end = abs.saturating_add(WINDOW).min(data.len());
            if slice_has_encrypt_marker(&data[abs..win_end]) {
                return true;
            }
        }
    }
    false
}

pub(crate) fn find_ref_after_bytes(data: &[u8], key: &[u8]) -> Option<u32> {
    let mut end = data.len();
    while let Some(pos) = rfind_subslice(&data[..end], key) {
        let after_start = pos + key.len();
        if data
            .get(after_start)
            .is_some_and(|&b| is_pdf_ws_or_delim(b))
        {
            let after_end = (after_start + 64).min(data.len());
            let snippet = String::from_utf8_lossy(&data[after_start..after_end]);
            if let Some(obj_num) = parse_first_indirect_ref(snippet.trim_start()) {
                return Some(obj_num);
            }
        }
        if pos == 0 {
            break;
        }
        end = pos;
    }
    None
}

pub(crate) fn skip_pdf_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if is_pdf_whitespace(bytes[i]) {
            i += 1;
        } else if bytes[i] == b'%' {
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
        } else {
            break;
        }
    }
    i
}

pub(crate) fn skip_pdf_literal_string(bytes: &[u8], start: usize) -> usize {
    let mut i = start.saturating_add(1);
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'\\' => {
                i = i.saturating_add(2).min(bytes.len());
                continue;
            }
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    i
}

pub(crate) fn skip_pdf_hex_string(bytes: &[u8], start: usize) -> usize {
    let mut i = start.saturating_add(1);
    while i < bytes.len() && bytes[i] != b'>' {
        i += 1;
    }
    if i < bytes.len() { i + 1 } else { i }
}

pub(crate) fn scan_pdf_dict_end(bytes: &[u8], start: usize) -> Option<usize> {
    if !bytes.get(start..)?.starts_with(b"<<") {
        return None;
    }
    let mut i = start;
    let mut depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
            }
            b'(' => {
                i = skip_pdf_literal_string(bytes, i);
            }
            b'<' => {
                if bytes.get(i + 1) == Some(&b'<') {
                    depth += 1;
                    i += 2;
                } else {
                    i = skip_pdf_hex_string(bytes, i);
                }
            }
            b'>' if bytes.get(i + 1) == Some(&b'>') => {
                i += 2;
                if depth == 0 {
                    return None;
                }
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {
                i += 1;
            }
        }
    }
    None
}

pub(crate) fn scan_pdf_array_end(bytes: &[u8], start: usize) -> usize {
    if bytes.get(start) != Some(&b'[') {
        return start;
    }
    let mut i = start;
    let mut depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
            }
            b'(' => {
                i = skip_pdf_literal_string(bytes, i);
            }
            b'<' => {
                if bytes.get(i + 1) == Some(&b'<') {
                    i = scan_pdf_dict_end(bytes, i).unwrap_or(bytes.len());
                } else {
                    i = skip_pdf_hex_string(bytes, i);
                }
            }
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                i += 1;
                if depth <= 1 {
                    return i;
                }
                depth -= 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    bytes.len()
}

pub(crate) fn scan_pdf_name_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start.saturating_add(1);
    while i < bytes.len() && !is_pdf_ws_or_delim(bytes[i]) {
        i += 1;
    }
    i
}

pub(crate) fn scan_pdf_value_end(bytes: &[u8], start: usize) -> usize {
    let i = skip_pdf_ws_and_comments(bytes, start);
    if i >= bytes.len() {
        return bytes.len();
    }
    match bytes[i] {
        b'<' if bytes.get(i + 1) == Some(&b'<') => {
            scan_pdf_dict_end(bytes, i).unwrap_or(bytes.len())
        }
        b'<' => skip_pdf_hex_string(bytes, i),
        b'(' => skip_pdf_literal_string(bytes, i),
        b'[' => scan_pdf_array_end(bytes, i),
        b'/' => scan_pdf_name_end(bytes, i),
        _ => {
            let mut end1 = i;
            while end1 < bytes.len() && !is_pdf_ws_or_delim(bytes[end1]) {
                end1 += 1;
            }
            if end1 > i && bytes[i..end1].iter().all(|b| b.is_ascii_digit()) {
                let g_start = skip_pdf_ws_and_comments(bytes, end1);
                let mut g_end = g_start;
                while g_end < bytes.len() && bytes[g_end].is_ascii_digit() {
                    g_end += 1;
                }
                if g_end > g_start && bytes.get(g_end).is_some_and(|&b| is_pdf_ws_or_delim(b)) {
                    let r_pos = skip_pdf_ws_and_comments(bytes, g_end);
                    if bytes.get(r_pos) == Some(&b'R')
                        && bytes.get(r_pos + 1).is_none_or(|&b| is_pdf_ws_or_delim(b))
                    {
                        return r_pos + 1;
                    }
                }
            }
            end1.max(i + 1)
        }
    }
}
