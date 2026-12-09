use super::{
    MAX_OBJSTM_BYTES, MAX_OBJSTM_ENTRIES, PdfParsedObject,
    dict::{
        PdfDictIter, extract_direct_stream_length, has_pdf_name_value, parse_stream_keyword_start,
    },
    lex::{
        find_subslice, is_pdf_whitespace, is_pdf_ws_or_delim, scan_pdf_dict_end,
        skip_pdf_literal_string, skip_pdf_ws_and_comments,
    },
    stream::decode_flate_or_raw_stream_with_parms,
};
use std::collections::HashMap;

pub(crate) fn decode_objstm_entries(dict: &str, raw_stream: &[u8]) -> Vec<(u32, String)> {
    let mut n_raw: Option<i64> = None;
    let mut first_raw: Option<i64> = None;
    let mut filter_val: Option<&str> = None;
    let mut decode_parms: Option<&str> = None;
    for (k, v) in PdfDictIter::new(dict) {
        match k {
            "/N" => n_raw = v.parse::<i64>().ok(),
            "/First" => first_raw = v.parse::<i64>().ok(),
            "/Filter" => filter_val = Some(v),
            "/DecodeParms" => decode_parms = Some(v),
            _ => {}
        }
    }
    let (Some(n_raw), Some(first_raw)) = (n_raw, first_raw) else {
        return Vec::new();
    };
    if n_raw <= 0 || first_raw < 0 {
        return Vec::new();
    }
    let n = (n_raw as usize).min(MAX_OBJSTM_ENTRIES);
    let Ok(first_usize) = usize::try_from(first_raw) else {
        return Vec::new();
    };
    let Some(decoded) = decode_flate_or_raw_stream_with_parms(
        raw_stream,
        filter_val,
        decode_parms,
        MAX_OBJSTM_BYTES,
    ) else {
        return Vec::new();
    };
    if first_usize > decoded.len() {
        return Vec::new();
    }
    let Ok(header_str) = std::str::from_utf8(&decoded[..first_usize]) else {
        return Vec::new();
    };
    let mut toks = header_str.split_ascii_whitespace();
    let mut by_off: Vec<(usize, u32)> = Vec::with_capacity(n.min(4096));
    for _ in 0..n {
        let (Some(num_s), Some(off_s)) = (toks.next(), toks.next()) else {
            break;
        };
        let (Ok(obj_num), Ok(rel_off)) = (num_s.parse::<u32>(), off_s.parse::<usize>()) else {
            break;
        };
        if let Some(abs_off) = first_usize.checked_add(rel_off)
            && abs_off < decoded.len()
        {
            by_off.push((abs_off, obj_num));
        }
    }
    by_off.sort_by_key(|&(off, _)| off);
    let mut out = Vec::with_capacity(by_off.len());
    for (idx, &(obj_start, obj_num)) in by_off.iter().enumerate() {
        let obj_end = by_off
            .get(idx + 1)
            .map(|&(next_off, _)| next_off)
            .unwrap_or(decoded.len())
            .min(decoded.len());
        if obj_end > obj_start
            && let Some(slice) = decoded.get(obj_start..obj_end)
        {
            let body = String::from_utf8_lossy(slice).trim().to_owned();
            if !body.is_empty() {
                out.push((obj_num, body));
            }
        }
    }
    out
}

fn decode_objstm_into_map(
    bytes: &[u8],
    dict: &str,
    range: (u64, u64),
    map: &mut HashMap<u32, PdfParsedObject>,
) {
    let Ok(start) = usize::try_from(range.0) else {
        return;
    };
    let Ok(len) = usize::try_from(range.1) else {
        return;
    };
    let Some(end) = start.checked_add(len) else {
        return;
    };
    let Some(raw_stream) = bytes.get(start..end) else {
        return;
    };
    for (obj_num, body) in decode_objstm_entries(dict, raw_stream) {
        map.insert(
            obj_num,
            PdfParsedObject {
                dict: body,
                stream_range: None,
            },
        );
    }
}

/// Scan indirect objects `N M obj ... endobj` directly from raw PDF bytes, respecting direct
/// `/Length` on binary streams, handling incremental updates in file order, and unpacking
/// PDF 1.5+ compressed Object Streams (`/Type /ObjStm`, safely capped at 32 MiB).
pub(crate) fn parse_pdf_objects_with_streams(bytes: &[u8]) -> HashMap<u32, PdfParsedObject> {
    let mut map: HashMap<u32, PdfParsedObject> = HashMap::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if bytes[i].is_ascii_digit() && (i == 0 || is_pdf_ws_or_delim(bytes[i - 1])) {
            let num_start = i;
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            let num_end = j;
            if j < bytes.len() && is_pdf_whitespace(bytes[j]) {
                while j < bytes.len() && is_pdf_whitespace(bytes[j]) {
                    j += 1;
                }
                let gen_start = j;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                let gen_end = j;
                if gen_end > gen_start && j < bytes.len() && is_pdf_whitespace(bytes[j]) {
                    while j < bytes.len() && is_pdf_whitespace(bytes[j]) {
                        j += 1;
                    }
                    if bytes[j..].starts_with(b"obj")
                        && bytes.get(j + 3).is_none_or(|&b| is_pdf_ws_or_delim(b))
                    {
                        let obj_num = std::str::from_utf8(&bytes[num_start..num_end])
                            .ok()
                            .and_then(|s| s.parse::<u32>().ok());
                        let Some(obj_num) = obj_num else {
                            i = j + 3;
                            continue;
                        };
                        let body_start = skip_pdf_ws_and_comments(bytes, j + 3);
                        if bytes
                            .get(body_start..)
                            .is_some_and(|s| s.starts_with(b"<<"))
                            && let Some(dict_end) = scan_pdf_dict_end(bytes, body_start)
                        {
                            let dict_str =
                                String::from_utf8_lossy(&bytes[body_start..dict_end]).into_owned();
                            let after_dict = skip_pdf_ws_and_comments(bytes, dict_end);
                            if let Some(s_start) = parse_stream_keyword_start(bytes, after_dict) {
                                let located = extract_direct_stream_length(&dict_str)
                                    .and_then(|len| {
                                        let cand_end = s_start.checked_add(len)?;
                                        if cand_end > bytes.len() {
                                            return None;
                                        }
                                        let mut ws_end = cand_end;
                                        let ws_limit = cand_end.saturating_add(64).min(bytes.len());
                                        while ws_end < ws_limit && is_pdf_whitespace(bytes[ws_end])
                                        {
                                            ws_end += 1;
                                        }
                                        bytes[ws_end..]
                                            .starts_with(b"endstream")
                                            .then_some((len, ws_end + 9))
                                    })
                                    .or_else(|| {
                                        let rel = find_subslice(&bytes[s_start..], b"endstream")?;
                                        let es_abs = s_start + rel;
                                        let mut d_end = es_abs;
                                        if d_end >= s_start + 2
                                            && &bytes[d_end - 2..d_end] == b"\r\n"
                                        {
                                            d_end -= 2;
                                        } else if d_end > s_start
                                            && matches!(bytes[d_end - 1], b'\n' | b'\r')
                                        {
                                            d_end -= 1;
                                        }
                                        Some((d_end - s_start, es_abs + 9))
                                    });
                                if let Some((stream_len, after_endstream)) = located {
                                    let after_es = skip_pdf_ws_and_comments(bytes, after_endstream);
                                    let next_i = if bytes[after_es..].starts_with(b"endobj") {
                                        after_es + 6
                                    } else if let Some(rel) =
                                        find_subslice(&bytes[after_es..], b"endobj")
                                    {
                                        after_es + rel + 6
                                    } else {
                                        after_es
                                    };
                                    let range = (s_start as u64, stream_len as u64);
                                    let is_objstm =
                                        has_pdf_name_value(&dict_str, "/Type", "/ObjStm");
                                    if is_objstm {
                                        decode_objstm_into_map(bytes, &dict_str, range, &mut map);
                                    }
                                    map.insert(
                                        obj_num,
                                        PdfParsedObject {
                                            dict: dict_str,
                                            stream_range: Some(range),
                                        },
                                    );
                                    i = next_i;
                                    continue;
                                }
                                i = s_start;
                                continue;
                            }
                            let next_i = if bytes[after_dict..].starts_with(b"endobj") {
                                after_dict + 6
                            } else if let Some(rel) = find_subslice(&bytes[after_dict..], b"endobj")
                            {
                                after_dict + rel + 6
                            } else {
                                after_dict
                            };
                            map.insert(
                                obj_num,
                                PdfParsedObject {
                                    dict: dict_str,
                                    stream_range: None,
                                },
                            );
                            i = next_i;
                            continue;
                        }

                        // Non-dictionary indirect object (array, integer, literal/hex string, name).
                        let search_from = if bytes.get(body_start) == Some(&b'(') {
                            skip_pdf_literal_string(bytes, body_start)
                        } else {
                            body_start
                        };
                        if let Some(end_rel) = find_subslice(&bytes[search_from..], b"endobj") {
                            let end_abs = search_from + end_rel;
                            let raw_body = &bytes[body_start..end_abs];
                            map.insert(
                                obj_num,
                                PdfParsedObject {
                                    dict: String::from_utf8_lossy(raw_body).trim().to_owned(),
                                    stream_range: None,
                                },
                            );
                            i = end_abs + 6;
                            continue;
                        }
                        i = j + 3;
                        continue;
                    }
                }
            }
            i = num_end;
            continue;
        }
        i += 1;
    }
    map
}
