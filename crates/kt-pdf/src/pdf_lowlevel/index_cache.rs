use super::{
    MAX_OBJSTM_BYTES, MAX_SINGLE_OBJ_DICT_BYTES, MAX_STREAM_SCAN_BYTES, PdfParsedObject,
    dict::{find_ref_after, parse_exact_indirect_ref, parse_stream_keyword_start, pdf_dict_get},
    lex::{
        find_subslice, is_pdf_whitespace, scan_pdf_array_end, scan_pdf_dict_end,
        skip_pdf_literal_string, skip_pdf_ws_and_comments,
    },
    objstm::decode_objstm_entries,
    xref_io::{
        ParsedXRefTable, RandomAccessBytes, XRefEntry, parse_obj_header_at,
        scan_stream_len_for_endstream,
    },
};
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::{Arc, RwLock};

#[derive(Default)]
pub(crate) struct SeekingObjCache {
    pub(crate) objects: FxHashMap<u32, Arc<PdfParsedObject>>,
    pub(crate) decoded_objstms: FxHashSet<u32>,
    cached_bytes: usize,
}

impl SeekingObjCache {
    pub(crate) fn insert_object(&mut self, obj_num: u32, obj: Arc<PdfParsedObject>) {
        let cost = obj.dict.len().saturating_add(64);
        if self.cached_bytes.saturating_add(cost) > MAX_OBJSTM_BYTES {
            self.objects.clear();
            self.decoded_objstms.clear();
            self.cached_bytes = 0;
        }
        if let Some(prev) = self.objects.insert(obj_num, obj) {
            self.cached_bytes = self
                .cached_bytes
                .saturating_sub(prev.dict.len().saturating_add(64));
        }
        self.cached_bytes = self.cached_bytes.saturating_add(cost);
    }

    pub(crate) fn insert_objstm_entries(
        &mut self,
        objstm_num: u32,
        entries: Vec<(u32, String)>,
        xref: &FxHashMap<u32, XRefEntry>,
    ) {
        // Only cache objects whose active XRef entry still points to THIS `/ObjStm`,
        // preventing stale objects in older `/ObjStm`s from shadowing incremental updates.
        let filtered: Vec<(u32, String)> = entries
            .into_iter()
            .filter(|(num, _)| {
                matches!(
                    xref.get(num),
                    Some(XRefEntry::Compressed { objstm_num: owner }) if *owner == objstm_num
                )
            })
            .collect();
        let batch_cost: usize = filtered
            .iter()
            .map(|(_, body)| body.len().saturating_add(64))
            .sum();
        if self.cached_bytes.saturating_add(batch_cost) > MAX_OBJSTM_BYTES {
            self.objects.clear();
            self.decoded_objstms.clear();
            self.cached_bytes = 0;
        }
        for (num, body) in filtered {
            let cost = body.len().saturating_add(64);
            let arc = Arc::new(PdfParsedObject {
                dict: body,
                stream_range: None,
            });
            if let Some(prev) = self.objects.insert(num, arc) {
                self.cached_bytes = self
                    .cached_bytes
                    .saturating_sub(prev.dict.len().saturating_add(64));
            }
            self.cached_bytes = self.cached_bytes.saturating_add(cost);
        }
        self.decoded_objstms.insert(objstm_num);
    }
}

fn read_uncompressed_object_from_source<S: RandomAccessBytes>(
    src: &mut S,
    xref: &FxHashMap<u32, XRefEntry>,
    cache: Option<&RwLock<SeekingObjCache>>,
    local_cache: Option<&mut SeekingObjCache>,
    obj_num: u32,
    offset: u64,
    depth: usize,
) -> Option<PdfParsedObject> {
    let total_len = src.total_len();
    if depth > 4 || offset >= total_len {
        return None;
    }
    let mut buf = src.read_vec(offset, 4096).ok()?;
    let p = skip_pdf_ws_and_comments(&buf, 0);
    let (found_num, after_obj) = parse_obj_header_at(&buf, p)?;
    if found_num != obj_num {
        return None;
    }
    let body_start = skip_pdf_ws_and_comments(&buf, after_obj);
    if body_start >= buf.len()
        && offset.saturating_add(buf.len() as u64) < total_len
        && let Ok(extra) = src.read_vec(offset.saturating_add(buf.len() as u64), 4096)
    {
        buf.extend_from_slice(&extra);
    }
    if body_start >= buf.len() {
        return None;
    }

    if buf[body_start..].starts_with(b"<<") {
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
        if dict_end + 64 > buf.len()
            && offset.saturating_add(buf.len() as u64) < total_len
            && let Ok(extra) = src.read_vec(offset.saturating_add(buf.len() as u64), 256)
        {
            buf.extend_from_slice(&extra);
        }
        let after_dict = skip_pdf_ws_and_comments(&buf, dict_end);
        let stream_range = if let Some(s_start_rel) = parse_stream_keyword_start(&buf, after_dict) {
            let s_start_abs = offset.checked_add(s_start_rel as u64)?;
            let declared_len: Option<u64> = pdf_dict_get(&dict_str, "/Length").and_then(|raw| {
                let t = raw.trim();
                if let Ok(n) = t.parse::<u64>() {
                    return Some(n);
                }
                if let Some(len_obj_num) = parse_exact_indirect_ref(t)
                    && len_obj_num != obj_num
                {
                    let len_obj = match (cache, local_cache) {
                        (Some(rw), _) => {
                            fetch_seeking_object_rw(src, xref, rw, len_obj_num, depth + 1)
                        }
                        (None, Some(lc)) => {
                            fetch_seeking_object_local(src, xref, lc, len_obj_num, depth + 1)
                        }
                        (None, None) => None,
                    }?;
                    return len_obj.dict.trim().parse::<u64>().ok();
                }
                None
            });
            let resolved_len = declared_len
                .filter(|&len| {
                    let Some(end_abs) = s_start_abs.checked_add(len) else {
                        return false;
                    };
                    if end_abs > total_len {
                        return false;
                    }
                    // If the entire stream + endstream marker already sits inside `buf`, sanity-check it.
                    if let Ok(len_usize) = usize::try_from(len)
                        && let Some(cand_end) = s_start_rel.checked_add(len_usize)
                        && cand_end + 9 <= buf.len()
                    {
                        let mut ws_end = cand_end;
                        let ws_limit = cand_end.saturating_add(64).min(buf.len());
                        while ws_end < ws_limit && is_pdf_whitespace(buf[ws_end]) {
                            ws_end += 1;
                        }
                        if ws_end + 9 <= buf.len() && !buf[ws_end..].starts_with(b"endstream") {
                            return false;
                        }
                    }
                    true
                })
                .or_else(|| scan_stream_len_for_endstream(src, s_start_abs, MAX_STREAM_SCAN_BYTES));
            resolved_len.map(|len| (s_start_abs, len))
        } else {
            None
        };
        return Some(PdfParsedObject {
            dict: dict_str,
            stream_range,
        });
    }

    // Non-dictionary indirect object (integer, array, string, name, bool).
    let end_abs = loop {
        let search_from = match buf[body_start] {
            b'(' => skip_pdf_literal_string(&buf, body_start),
            b'[' => scan_pdf_array_end(&buf, body_start),
            _ => body_start,
        };
        if search_from < buf.len()
            && let Some(rel) = find_subslice(&buf[search_from..], b"endobj")
        {
            break search_from + rel;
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
    let body = String::from_utf8_lossy(&buf[body_start..end_abs])
        .trim()
        .to_owned();
    Some(PdfParsedObject {
        dict: body,
        stream_range: None,
    })
}

pub(crate) fn fetch_seeking_object_rw<S: RandomAccessBytes>(
    src: &mut S,
    xref: &FxHashMap<u32, XRefEntry>,
    cache: &RwLock<SeekingObjCache>,
    obj_num: u32,
    depth: usize,
) -> Option<Arc<PdfParsedObject>> {
    if depth > 4 {
        return None;
    }
    {
        let guard = cache.read().unwrap_or_else(|e| e.into_inner());
        if let Some(obj) = guard.objects.get(&obj_num) {
            return Some(Arc::clone(obj));
        }
    }
    let &entry = xref.get(&obj_num)?;
    match entry {
        XRefEntry::Uncompressed { offset } => {
            let parsed = read_uncompressed_object_from_source(
                src,
                xref,
                Some(cache),
                None,
                obj_num,
                offset,
                depth,
            )?;
            let arc = Arc::new(parsed);
            {
                let mut guard = cache.write().unwrap_or_else(|e| e.into_inner());
                guard.insert_object(obj_num, Arc::clone(&arc));
            }
            Some(arc)
        }
        XRefEntry::Compressed { objstm_num } => {
            if objstm_num == obj_num {
                return None;
            }
            let already_decoded = {
                let guard = cache.read().unwrap_or_else(|e| e.into_inner());
                guard.decoded_objstms.contains(&objstm_num)
            };
            if already_decoded {
                let guard = cache.read().unwrap_or_else(|e| e.into_inner());
                return guard.objects.get(&obj_num).cloned();
            }
            let objstm_obj = fetch_seeking_object_rw(src, xref, cache, objstm_num, depth + 1)?;
            let (s_off, s_len) = objstm_obj.stream_range?;
            if s_len as usize > MAX_OBJSTM_BYTES {
                return None;
            }
            let raw_stream = src.read_vec(s_off, s_len as usize).ok()?;
            let entries = decode_objstm_entries(&objstm_obj.dict, &raw_stream);
            {
                let mut guard = cache.write().unwrap_or_else(|e| e.into_inner());
                guard.insert_objstm_entries(objstm_num, entries, xref);
                guard.objects.get(&obj_num).cloned()
            }
        }
    }
}

pub(crate) fn fetch_seeking_object_local<S: RandomAccessBytes>(
    src: &mut S,
    xref: &FxHashMap<u32, XRefEntry>,
    cache: &mut SeekingObjCache,
    obj_num: u32,
    depth: usize,
) -> Option<Arc<PdfParsedObject>> {
    if depth > 4 {
        return None;
    }
    if let Some(obj) = cache.objects.get(&obj_num) {
        return Some(Arc::clone(obj));
    }
    let &entry = xref.get(&obj_num)?;
    match entry {
        XRefEntry::Uncompressed { offset } => {
            let parsed = read_uncompressed_object_from_source(
                src,
                xref,
                None,
                Some(cache),
                obj_num,
                offset,
                depth,
            )?;
            let arc = Arc::new(parsed);
            cache.insert_object(obj_num, Arc::clone(&arc));
            Some(arc)
        }
        XRefEntry::Compressed { objstm_num } => {
            if objstm_num == obj_num || cache.decoded_objstms.contains(&objstm_num) {
                return cache.objects.get(&obj_num).cloned();
            }
            let objstm_obj = fetch_seeking_object_local(src, xref, cache, objstm_num, depth + 1)?;
            let (s_off, s_len) = objstm_obj.stream_range?;
            if s_len as usize > MAX_OBJSTM_BYTES {
                return None;
            }
            let raw_stream = src.read_vec(s_off, s_len as usize).ok()?;
            let entries = decode_objstm_entries(&objstm_obj.dict, &raw_stream);
            cache.insert_objstm_entries(objstm_num, entries, xref);
            cache.objects.get(&obj_num).cloned()
        }
    }
}

/// Validate that a parsed XRef table resolves `/Root` (and `/Pages` if referenced) cleanly.
pub(crate) fn validate_parsed_xref<S: RandomAccessBytes>(
    src: &mut S,
    parsed: &ParsedXRefTable,
    cache: &mut SeekingObjCache,
) -> bool {
    if parsed.is_encrypted {
        return true;
    }
    let Some(root_num) = parsed.root_obj else {
        return false;
    };
    let Some(root_obj) = fetch_seeking_object_local(src, &parsed.xref, cache, root_num, 0) else {
        return false;
    };
    if !root_obj.dict.trim_start().starts_with("<<") {
        return false;
    }
    if let Some(pages_num) = find_ref_after(&root_obj.dict, "/Pages")
        && fetch_seeking_object_local(src, &parsed.xref, cache, pages_num, 0).is_none()
    {
        return false;
    }
    true
}
