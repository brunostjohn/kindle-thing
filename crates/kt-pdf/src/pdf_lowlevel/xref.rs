use super::{
    MAX_SINGLE_OBJ_DICT_BYTES, MAX_XREF_BYTES, MAX_XREF_ENTRIES, MAX_XREF_HOPS,
    dict::{PdfDictIter, parse_first_indirect_ref, parse_stream_keyword_start},
    lex::{is_pdf_whitespace, is_pdf_ws_or_delim, scan_pdf_dict_end, skip_pdf_ws_and_comments},
    stream::decode_flate_or_raw_stream_with_parms,
    xref_io::{
        ParsedXRefTable, RandomAccessBytes, XRefCursor, XRefEntry, XRefTrailerInfo,
        find_startxref_in_tail, parse_obj_header_at, parse_trailer_dict_fields, parse_uint_array,
        read_be_uint, scan_stream_len_for_endstream,
    },
};
use rustc_hash::{FxHashMap, FxHashSet};

fn parse_xref_stream_section<S: RandomAccessBytes>(
    src: &mut S,
    offset: u64,
    pdf_base_offset: u64,
    rev_entries: &mut FxHashMap<u32, Option<XRefEntry>>,
    allow_overwrite_free: bool,
) -> Option<XRefTrailerInfo> {
    let total_len = src.total_len();
    if offset >= total_len {
        return None;
    }
    let mut buf = src.read_vec(offset, 8192).ok()?;
    let p = skip_pdf_ws_and_comments(&buf, 0);
    let after_obj = parse_obj_header_at(&buf, p)?.1;
    let body_start = skip_pdf_ws_and_comments(&buf, after_obj);
    if !buf.get(body_start..)?.starts_with(b"<<") {
        return None;
    }
    let dict_end = loop {
        if let Some(end) = scan_pdf_dict_end(&buf, body_start) {
            break end;
        }
        if buf.len() >= MAX_SINGLE_OBJ_DICT_BYTES
            || offset.saturating_add(buf.len() as u64) >= total_len
        {
            return None;
        }
        let extra_len = buf.len().min(MAX_SINGLE_OBJ_DICT_BYTES - buf.len());
        let extra = src
            .read_vec(offset.saturating_add(buf.len() as u64), extra_len)
            .ok()?;
        if extra.is_empty() {
            return None;
        }
        buf.extend_from_slice(&extra);
    };
    let dict_str = String::from_utf8_lossy(&buf[body_start..dict_end]).into_owned();
    let mut is_xref = false;
    let mut size_val: Option<u64> = None;
    let mut w_raw: Option<&str> = None;
    let mut index_raw: Option<&str> = None;
    let mut len_raw: Option<u64> = None;
    let mut filter_raw: Option<&str> = None;
    let mut parms_raw: Option<&str> = None;
    let mut trailer = XRefTrailerInfo::default();
    for (k, v) in PdfDictIter::new(&dict_str) {
        match k {
            "/Type" => is_xref = v == "/XRef",
            "/Size" => size_val = v.parse::<u64>().ok(),
            "/W" => w_raw = Some(v),
            "/Index" => index_raw = Some(v),
            "/Length" => len_raw = v.parse::<u64>().ok(),
            "/Filter" => filter_raw = Some(v),
            "/DecodeParms" => parms_raw = Some(v),
            "/Root" => trailer.root = parse_first_indirect_ref(v),
            "/Info" => trailer.info = parse_first_indirect_ref(v),
            "/Encrypt" => {
                if v != "null" {
                    trailer.is_encrypted = true;
                }
            }
            "/Prev" => trailer.prev = v.parse::<u64>().ok(),
            _ => {}
        }
    }
    if !is_xref {
        return None;
    }
    if trailer.is_encrypted {
        return Some(trailer);
    }

    let w_arr = parse_uint_array(w_raw?)?;
    if w_arr.len() != 3 {
        return None;
    }
    let w0 = usize::try_from(w_arr[0]).ok()?;
    let w1 = usize::try_from(w_arr[1]).ok()?;
    let w2 = usize::try_from(w_arr[2]).ok()?;
    if w0 > 8 || w1 > 8 || w2 > 8 {
        return None;
    }
    let entry_w = w0.checked_add(w1)?.checked_add(w2)?;
    if entry_w == 0 {
        return None;
    }

    let ranges: Vec<(u32, u32)> = if let Some(idx_str) = index_raw {
        let nums = parse_uint_array(idx_str)?;
        if nums.len() < 2 || !nums.len().is_multiple_of(2) {
            return None;
        }
        let mut out = Vec::with_capacity(nums.len() / 2);
        for pair in nums.as_chunks::<2>().0 {
            out.push((u32::try_from(pair[0]).ok()?, u32::try_from(pair[1]).ok()?));
        }
        out
    } else {
        let size = u32::try_from(size_val?).ok()?;
        vec![(0, size)]
    };

    // Ensure `stream\r\n` keyword is buffered right after `dict_end`
    if dict_end + 32 > buf.len()
        && offset.saturating_add(buf.len() as u64) < total_len
        && let Ok(extra) = src.read_vec(offset.saturating_add(buf.len() as u64), 256)
    {
        buf.extend_from_slice(&extra);
    }
    let after_dict = skip_pdf_ws_and_comments(&buf, dict_end);
    let s_start_rel = parse_stream_keyword_start(&buf, after_dict)?;
    let s_start_abs = offset.checked_add(s_start_rel as u64)?;

    let stream_len = match len_raw {
        Some(l) if l as usize <= MAX_XREF_BYTES && s_start_abs.checked_add(l)? <= total_len => {
            l as usize
        }
        _ => scan_stream_len_for_endstream(src, s_start_abs, MAX_XREF_BYTES)? as usize,
    };
    let raw_stream = src.read_vec(s_start_abs, stream_len).ok()?;
    if raw_stream.len() < stream_len {
        return None;
    }

    let decoded =
        decode_flate_or_raw_stream_with_parms(&raw_stream, filter_raw, parms_raw, MAX_XREF_BYTES)?;

    let mut cursor = 0usize;
    let mut total_parsed = 0usize;
    for (first_obj, count) in ranges {
        for k in 0..count {
            if total_parsed >= MAX_XREF_ENTRIES || cursor + entry_w > decoded.len() {
                break;
            }
            let obj_num = first_obj.saturating_add(k);
            let entry_bytes = &decoded[cursor..cursor + entry_w];
            cursor += entry_w;
            total_parsed += 1;

            let f0 = if w0 == 0 {
                1
            } else {
                read_be_uint(&entry_bytes[..w0])
            };
            let f1 = read_be_uint(&entry_bytes[w0..w0 + w1]);
            let f2 = read_be_uint(&entry_bytes[w0 + w1..entry_w]);

            let parsed_entry = match f0 {
                0 => None,
                1 => {
                    let abs_off = f1.checked_add(pdf_base_offset)?;
                    (f1 > 0 && abs_off < total_len)
                        .then_some(XRefEntry::Uncompressed { offset: abs_off })
                }
                2 => {
                    let objstm_num = u32::try_from(f1).ok()?;
                    let _index = u32::try_from(f2).ok()?;
                    Some(XRefEntry::Compressed { objstm_num })
                }
                _ => continue,
            };

            if allow_overwrite_free {
                match rev_entries.get(&obj_num) {
                    Some(Some(_)) => {}
                    _ => {
                        if parsed_entry.is_some() || !rev_entries.contains_key(&obj_num) {
                            rev_entries.insert(obj_num, parsed_entry);
                        }
                    }
                }
            } else {
                rev_entries.entry(obj_num).or_insert(parsed_entry);
            }
        }
    }

    Some(trailer)
}

fn parse_classic_xref_section<S: RandomAccessBytes>(
    src: &mut S,
    offset: u64,
    pdf_base_offset: u64,
    rev_entries: &mut FxHashMap<u32, Option<XRefEntry>>,
) -> Option<XRefTrailerInfo> {
    let total_len = src.total_len();
    let mut cur = XRefCursor::new(src, offset);
    cur.skip_ws_and_comments();
    cur.ensure(16);
    if !cur.rem().starts_with(b"xref") || !cur.rem().get(4).is_some_and(|&b| is_pdf_whitespace(b)) {
        return None;
    }
    cur.pos += 4;

    let mut total_entries = 0usize;
    loop {
        cur.skip_ws_and_comments();
        cur.ensure(16);
        let rem = cur.rem();
        if rem.is_empty() {
            return None;
        }
        if rem.starts_with(b"trailer") && rem.get(7).is_none_or(|&b| is_pdf_ws_or_delim(b)) {
            cur.pos += 7;
            break;
        }
        let first_obj = u32::try_from(cur.read_u64_token()?).ok()?;
        let count = u32::try_from(cur.read_u64_token()?).ok()?;
        if total_entries.saturating_add(count as usize) > MAX_XREF_ENTRIES {
            return None;
        }
        for k in 0..count {
            cur.skip_ws_and_comments();
            cur.ensure(32);
            let rem = cur.rem();
            let (entry_off, flag) = if rem.len() >= 18
                && rem[..10].iter().all(|b| b.is_ascii_digit())
                && rem[10] == b' '
                && rem[11..16].iter().all(|b| b.is_ascii_digit())
                && rem[16] == b' '
                && matches!(rem[17], b'n' | b'f')
            {
                let mut off = 0u64;
                for &d in &rem[..10] {
                    off = off * 10 + u64::from(d - b'0');
                }
                let fl = rem[17];
                cur.pos += 18;
                (off, fl)
            } else {
                let off = cur.read_u64_token()?;
                let _gen = cur.read_u64_token()?;
                cur.skip_ws_and_comments();
                cur.ensure(4);
                let fl = *cur.rem().first()?;
                if !matches!(fl, b'n' | b'f') {
                    return None;
                }
                cur.pos += 1;
                (off, fl)
            };
            let obj_num = first_obj.saturating_add(k);
            total_entries += 1;
            if flag == b'n' {
                if let Some(abs_off) = entry_off.checked_add(pdf_base_offset)
                    && entry_off > 0
                    && abs_off < total_len
                {
                    rev_entries
                        .entry(obj_num)
                        .or_insert(Some(XRefEntry::Uncompressed { offset: abs_off }));
                }
            } else {
                rev_entries.entry(obj_num).or_insert(None);
            }
        }
    }

    // Parse trailer dictionary `<< ... >>`
    cur.skip_ws_and_comments();
    cur.ensure(16);
    if !cur.rem().starts_with(b"<<") {
        return None;
    }
    let mut target_ensure = 8192usize;
    let dict_end = loop {
        cur.ensure(target_ensure);
        if let Some(end) = scan_pdf_dict_end(cur.rem(), 0) {
            break end;
        }
        if cur.eof || target_ensure >= MAX_SINGLE_OBJ_DICT_BYTES {
            return None;
        }
        target_ensure = (target_ensure * 2).min(MAX_SINGLE_OBJ_DICT_BYTES);
    };
    let trailer_str = String::from_utf8_lossy(&cur.rem()[..dict_end]).into_owned();
    Some(parse_trailer_dict_fields(&trailer_str))
}

pub(crate) fn try_parse_xref_from_source<S: RandomAccessBytes>(
    src: &mut S,
    pdf_base_offset: u64,
) -> Option<ParsedXRefTable> {
    let total_len = src.total_len();
    let tail_len = total_len.min(65_536) as usize;
    let tail_off = total_len.saturating_sub(tail_len as u64);
    let tail = src.read_vec(tail_off, tail_len).ok()?;
    let first_xref_rel = find_startxref_in_tail(&tail)?;
    let mut next_offset = first_xref_rel.checked_add(pdf_base_offset)?;
    if next_offset >= total_len {
        return None;
    }

    let mut xref: FxHashMap<u32, XRefEntry> = FxHashMap::default();
    let mut seen_objs: FxHashSet<u32> = FxHashSet::default();
    let mut visited_offsets: FxHashSet<u64> = FxHashSet::default();
    let mut root_obj: Option<u32> = None;
    let mut info_obj: Option<u32> = None;
    let mut is_encrypted = false;

    for _ in 0..MAX_XREF_HOPS {
        if !visited_offsets.insert(next_offset) || next_offset >= total_len {
            break;
        }
        let probe = src.read_vec(next_offset, 64).ok()?;
        let p = skip_pdf_ws_and_comments(&probe, 0);
        let mut rev_entries: FxHashMap<u32, Option<XRefEntry>> = FxHashMap::default();

        let trailer = if probe.get(p..).is_some_and(|s| {
            s.starts_with(b"xref") && s.get(4).is_some_and(|&b| is_pdf_whitespace(b))
        }) {
            let mut tr =
                parse_classic_xref_section(src, next_offset, pdf_base_offset, &mut rev_entries)?;
            // Hybrid-reference PDF (ISO 32000-1 §7.5.8.4): supplement classic xref with `/XRefStm`
            if let Some(stm_rel) = tr.xref_stm
                && let Some(stm_abs) = stm_rel.checked_add(pdf_base_offset)
                && stm_abs < total_len
                && visited_offsets.insert(stm_abs)
                && let Some(stm_tr) =
                    parse_xref_stream_section(src, stm_abs, pdf_base_offset, &mut rev_entries, true)
            {
                if tr.root.is_none() {
                    tr.root = stm_tr.root;
                }
                if tr.info.is_none() {
                    tr.info = stm_tr.info;
                }
                tr.is_encrypted |= stm_tr.is_encrypted;
            }
            tr
        } else {
            parse_xref_stream_section(src, next_offset, pdf_base_offset, &mut rev_entries, false)?
        };

        if trailer.is_encrypted {
            is_encrypted = true;
            break;
        }
        if root_obj.is_none() {
            root_obj = trailer.root;
        }
        if info_obj.is_none() {
            info_obj = trailer.info;
        }

        // Newer revisions win over older `/Prev` revisions (including freed entries).
        for (obj_num, entry_opt) in rev_entries {
            if seen_objs.insert(obj_num)
                && let Some(entry) = entry_opt
            {
                xref.insert(obj_num, entry);
            }
        }

        let Some(prev_rel) = trailer.prev else {
            break;
        };
        let Some(prev_abs) = prev_rel.checked_add(pdf_base_offset) else {
            break;
        };
        next_offset = prev_abs;
    }

    if is_encrypted {
        return Some(ParsedXRefTable {
            xref,
            root_obj,
            info_obj,
            is_encrypted: true,
        });
    }

    if xref.is_empty() || root_obj.is_none() {
        return None;
    }

    Some(ParsedXRefTable {
        xref,
        root_obj,
        info_obj,
        is_encrypted: false,
    })
}
