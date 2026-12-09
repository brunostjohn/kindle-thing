use super::{
    dict::{
        has_pdf_name_value, parse_exact_indirect_ref, parse_first_indirect_ref,
        parse_indirect_ref_array, parse_pdf_rect_str, pdf_dict_get,
    },
    index::PdfObjectSource,
    lex::{is_pdf_whitespace, is_pdf_ws_or_delim, scan_pdf_dict_end},
};
use std::borrow::Cow;

#[inline]
pub(crate) fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[inline]
pub(crate) fn decode_hex_nibbles_into(hex_bytes: &[u8], dst: &mut Vec<u8>) {
    dst.clear();
    let mut hi: Option<u8> = None;
    for &b in hex_bytes {
        let Some(nibble) = hex_nibble(b) else {
            continue;
        };
        if let Some(h) = hi.take() {
            dst.push((h << 4) | nibble);
        } else {
            hi = Some(nibble);
        }
    }
    if let Some(h) = hi {
        dst.push(h << 4);
    }
}

pub(crate) fn unescape_pdf_name(name: &str) -> String {
    if !name.contains('#') {
        return name.to_owned();
    }
    let bytes = name.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'#'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn parse_pdf_raw_string_bytes(val: &str) -> Option<Vec<u8>> {
    let trimmed = val.trim();
    if let Some(rest) = trimmed.strip_prefix('(') {
        let bytes = rest.as_bytes();
        let mut out = Vec::new();
        let mut i = 0usize;
        let mut depth = 1usize;
        while i < bytes.len() && depth > 0 {
            match bytes[i] {
                b'\\' if i + 1 < bytes.len() => {
                    i += 1;
                    match bytes[i] {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'\n' => {}
                        b'\r' => {
                            if bytes.get(i + 1) == Some(&b'\n') {
                                i += 1;
                            }
                        }
                        b'0'..=b'7' => {
                            let mut oct = (bytes[i] - b'0') as u16;
                            for _ in 0..2 {
                                if bytes.get(i + 1).is_some_and(|b| (b'0'..=b'7').contains(b)) {
                                    i += 1;
                                    oct = (oct << 3) | ((bytes[i] - b'0') as u16);
                                } else {
                                    break;
                                }
                            }
                            out.push((oct & 0xFF) as u8);
                        }
                        other => out.push(other),
                    }
                }
                b'(' => {
                    depth += 1;
                    out.push(b'(');
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(b')');
                }
                other => out.push(other),
            }
            i += 1;
        }
        Some(out)
    } else if let Some(rest) = trimmed.strip_prefix('<')
        && !rest.starts_with('<')
    {
        let end = rest.find('>')?;
        let hex_bytes = &rest.as_bytes()[..end];
        let mut out = Vec::with_capacity(hex_bytes.len().div_ceil(2));
        decode_hex_nibbles_into(hex_bytes, &mut out);
        Some(out)
    } else {
        None
    }
}

pub(crate) fn parse_pdf_string_value(val: &str) -> Option<String> {
    let bytes = parse_pdf_raw_string_bytes(val)?;
    let decoded = if bytes.starts_with(&[0xFE, 0xFF]) && bytes.len() >= 4 {
        let mut s = String::with_capacity((bytes.len() - 2) / 2);
        for ch in char::decode_utf16(
            bytes[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&c| u16::from_be_bytes(c)),
        ) {
            s.push(ch.unwrap_or(char::REPLACEMENT_CHARACTER));
        }
        s
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let clean = decoded.trim().to_owned();
    (!clean.is_empty()).then_some(clean)
}

pub(crate) fn split_pdf_array_elements(arr_str: &str) -> Vec<&str> {
    let trimmed = arr_str.trim();
    let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Vec::new();
    };
    let bytes = inner.as_bytes();
    let mut elems = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && is_pdf_whitespace(bytes[i]) {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'%' {
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        let start = i;
        let end = match bytes[i] {
            b'<' if bytes.get(i + 1) == Some(&b'<') => {
                scan_pdf_dict_end(bytes, i).unwrap_or(bytes.len())
            }
            b'<' => {
                let mut k = i + 1;
                while k < bytes.len() && bytes[k] != b'>' {
                    k += 1;
                }
                if k < bytes.len() { k + 1 } else { k }
            }
            b'(' => {
                let mut k = i + 1;
                let mut depth = 1usize;
                while k < bytes.len() && depth > 0 {
                    match bytes[k] {
                        b'\\' => {
                            k = k.saturating_add(2).min(bytes.len());
                            continue;
                        }
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    k += 1;
                }
                k
            }
            b'[' => {
                let mut k = i + 1;
                let mut depth = 1usize;
                while k < bytes.len() && depth > 0 {
                    match bytes[k] {
                        b'[' => depth += 1,
                        b']' => depth -= 1,
                        _ => {}
                    }
                    k += 1;
                }
                k
            }
            b'/' => {
                let mut k = i + 1;
                while k < bytes.len() && !is_pdf_ws_or_delim(bytes[k]) {
                    k += 1;
                }
                k
            }
            _ => {
                let mut k = i;
                while k < bytes.len() && !is_pdf_ws_or_delim(bytes[k]) {
                    k += 1;
                }
                // Check for indirect ref `N G R`
                if k > i && bytes[i..k].iter().all(|b| b.is_ascii_digit()) {
                    let mut g = k;
                    while g < bytes.len() && is_pdf_whitespace(bytes[g]) {
                        g += 1;
                    }
                    let g_start = g;
                    while g < bytes.len() && bytes[g].is_ascii_digit() {
                        g += 1;
                    }
                    if g > g_start && bytes.get(g).is_some_and(|&b| is_pdf_ws_or_delim(b)) {
                        let mut r = g;
                        while r < bytes.len() && is_pdf_whitespace(bytes[r]) {
                            r += 1;
                        }
                        if bytes.get(r) == Some(&b'R')
                            && bytes.get(r + 1).is_none_or(|&b| is_pdf_ws_or_delim(b))
                        {
                            k = r + 1;
                        }
                    }
                }
                k.max(i + 1)
            }
        };
        if let Some(tok) = inner.get(start..end) {
            elems.push(tok.trim());
        }
        i = if end > start { end } else { start + 1 };
    }
    elems
}

pub(crate) fn resolve_pdf_value_cow<'a>(
    val: &'a str,
    src: &mut impl PdfObjectSource,
) -> Cow<'a, str> {
    let trimmed = val.trim();
    let Some(first_ref) = parse_exact_indirect_ref(trimmed) else {
        return Cow::Borrowed(trimmed);
    };
    let Some(mut cur_obj) = src.get_object(first_ref) else {
        return Cow::Borrowed(trimmed);
    };
    for _ in 0..7 {
        let next_trimmed = cur_obj.dict.trim();
        if let Some(next_ref) = parse_exact_indirect_ref(next_trimmed)
            && let Some(next_obj) = src.get_object(next_ref)
        {
            cur_obj = next_obj;
        } else {
            break;
        }
    }
    Cow::Owned(cur_obj.dict.trim().to_owned())
}

pub(crate) fn resolve_pdf_int_from_raw(raw: &str, src: &mut impl PdfObjectSource) -> Option<i64> {
    let resolved = resolve_pdf_value_cow(raw, src);
    resolved.trim().parse::<i64>().ok()
}

pub(crate) fn find_catalog_obj_num_from_source(src: &mut impl PdfObjectSource) -> Option<u32> {
    if let Some(root) = src.root_obj() {
        return Some(root);
    }
    for num in src.all_object_nums() {
        if let Some(obj) = src.get_object(num)
            && has_pdf_name_value(&obj.dict, "/Type", "/Catalog")
        {
            return Some(num);
        }
    }
    None
}

pub(crate) fn extract_pdf_rect_from_raw(
    raw: &str,
    src: &mut impl PdfObjectSource,
) -> Option<[f64; 4]> {
    let resolved = resolve_pdf_value_cow(raw, src);
    parse_pdf_rect_str(&resolved)
}

pub(crate) fn parse_kids_refs_from_raw(raw: &str, src: &mut impl PdfObjectSource) -> Vec<u32> {
    let resolved = resolve_pdf_value_cow(raw, src);
    if !resolved.starts_with('[') {
        return Vec::new();
    }
    parse_indirect_ref_array(&resolved)
}

pub(crate) fn extract_pdf_string_from_raw(
    raw: &str,
    src: &mut impl PdfObjectSource,
) -> Option<String> {
    let resolved = resolve_pdf_value_cow(raw, src);
    parse_pdf_string_value(&resolved)
}

pub(crate) fn extract_pdf_string_field_from_source(
    body: &str,
    key: &str,
    src: &mut impl PdfObjectSource,
) -> Option<String> {
    let raw = pdf_dict_get(body, key)?;
    extract_pdf_string_from_raw(raw, src)
}

pub(crate) fn parse_contents_refs_from_source(
    body: &str,
    src: &mut impl PdfObjectSource,
) -> Vec<u32> {
    let Some(raw) = pdf_dict_get(body, "/Contents") else {
        return Vec::new();
    };
    let trimmed = raw.trim();
    if trimmed.starts_with('[') {
        return parse_indirect_ref_array(trimmed);
    }
    if let Some(obj_num) = parse_exact_indirect_ref(trimmed) {
        if let Some(obj) = src.get_object(obj_num)
            && obj.stream_range.is_none()
            && obj.dict.trim_start().starts_with('[')
        {
            return parse_indirect_ref_array(&obj.dict);
        }
        return vec![obj_num];
    }
    parse_first_indirect_ref(trimmed).into_iter().collect()
}
