use super::lex::{
    is_pdf_ws_or_delim, scan_pdf_dict_end, scan_pdf_name_end, scan_pdf_value_end,
    skip_pdf_ws_and_comments,
};

/// Zero-allocation iterator over top-level `(key, value)` entries in a PDF dictionary string
/// (`<< ... >>` or bare body).
pub(crate) struct PdfDictIter<'a> {
    dict: &'a str,
    bytes: &'a [u8],
    i: usize,
    end: usize,
}

impl<'a> PdfDictIter<'a> {
    pub(crate) fn new(dict: &'a str) -> Self {
        let bytes = dict.as_bytes();
        let mut i = skip_pdf_ws_and_comments(bytes, 0);
        let end = if bytes.get(i..).is_some_and(|s| s.starts_with(b"<<")) {
            let dict_end = scan_pdf_dict_end(bytes, i).unwrap_or(bytes.len());
            i += 2;
            dict_end.saturating_sub(2)
        } else {
            bytes.len()
        };
        Self {
            dict,
            bytes,
            i,
            end,
        }
    }
}

impl<'a> Iterator for PdfDictIter<'a> {
    type Item = (&'a str, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        while self.i < self.end {
            self.i = skip_pdf_ws_and_comments(self.bytes, self.i);
            if self.i >= self.end {
                return None;
            }
            if self.bytes[self.i] == b'>' && self.bytes.get(self.i + 1) == Some(&b'>') {
                self.i = self.end;
                return None;
            }
            if self.bytes[self.i] != b'/' {
                let next = scan_pdf_value_end(self.bytes, self.i).min(self.end);
                self.i = if next > self.i { next } else { self.i + 1 };
                continue;
            }
            let key_start = self.i;
            let key_end = scan_pdf_name_end(self.bytes, key_start).min(self.end);
            let val_start = skip_pdf_ws_and_comments(self.bytes, key_end).min(self.end);
            if val_start >= self.end {
                self.i = self.end;
                return None;
            }
            let val_end = scan_pdf_value_end(self.bytes, val_start).min(self.end);
            self.i = if val_end > key_start {
                val_end
            } else {
                key_start + 1
            };
            if let (Some(k), Some(v)) = (
                self.dict.get(key_start..key_end),
                self.dict.get(val_start..val_end),
            ) {
                return Some((k, v.trim()));
            }
        }
        None
    }
}

/// Look up a top-level dictionary value by exact PDF key name (e.g., `"/Length"`).
/// Scans once with zero heap allocations, returning the last matching value per PDF override rules.
pub(crate) fn pdf_dict_get<'a>(dict: &'a str, target_key: &str) -> Option<&'a str> {
    let mut found = None;
    for (k, v) in PdfDictIter::new(dict) {
        if k == target_key {
            found = Some(v);
        }
    }
    found
}

pub(crate) fn parse_exact_indirect_ref(s: &str) -> Option<u32> {
    let mut parts = s.split_ascii_whitespace();
    let num = parts.next()?.parse::<u32>().ok()?;
    let _gen_num = parts.next()?.parse::<u32>().ok()?;
    let r = parts.next()?;
    if r == "R" && parts.next().is_none() {
        Some(num)
    } else {
        None
    }
}

pub(crate) fn has_pdf_name_value(dict: &str, key: &str, expected_value: &str) -> bool {
    if let Some(val) = pdf_dict_get(dict, key) {
        return val == expected_value;
    }
    false
}

pub(crate) fn extract_direct_stream_length(dict: &str) -> Option<usize> {
    let val = pdf_dict_get(dict, "/Length")?.trim();
    if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    val.parse::<usize>().ok()
}

pub(crate) fn parse_stream_keyword_start(bytes: &[u8], pos: usize) -> Option<usize> {
    if !bytes.get(pos..)?.starts_with(b"stream") {
        return None;
    }
    let mut p = pos + 6;
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    if bytes.get(p..)?.starts_with(b"\r\n") {
        Some(p + 2)
    } else if matches!(bytes.get(p), Some(b'\n' | b'\r')) {
        Some(p + 1)
    } else {
        None
    }
}

pub(crate) fn find_ref_after(text: &str, key: &str) -> Option<u32> {
    if let Some(val) = pdf_dict_get(text, key)
        && let Some(r) = parse_first_indirect_ref(val)
    {
        return Some(r);
    }
    let pos = text.rfind(key)?;
    let after = text[pos + key.len()..].trim_start();
    parse_first_indirect_ref(after)
}

pub(crate) fn parse_first_indirect_ref(s: &str) -> Option<u32> {
    let mut parts = s.split_whitespace();
    let num = parts.next()?.parse::<u32>().ok()?;
    let _gen_num = parts.next()?.parse::<u32>().ok()?;
    let r = parts.next()?;
    if r == "R"
        || (r.starts_with('R') && r.as_bytes().get(1).is_some_and(|&b| is_pdf_ws_or_delim(b)))
    {
        Some(num)
    } else {
        None
    }
}

pub(crate) fn parse_indirect_ref_array(array_str: &str) -> Vec<u32> {
    let trimmed = array_str.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.rfind(']').map(|end| &s[..end]))
        .unwrap_or(trimmed);
    let tokens: Vec<&str> = inner.split_whitespace().collect();
    let mut refs = Vec::new();
    let mut i = 0usize;
    while i + 2 < tokens.len() {
        let r = tokens[i + 2];
        let is_r = r == "R"
            || (r.starts_with('R') && r.as_bytes().get(1).is_some_and(|&b| is_pdf_ws_or_delim(b)));
        if is_r
            && let Ok(num) = tokens[i].parse::<u32>()
            && tokens[i + 1].parse::<u32>().is_ok()
        {
            refs.push(num);
            i += 3;
            continue;
        }
        i += 1;
    }
    refs
}

pub(crate) fn parse_pdf_rect_str(resolved: &str) -> Option<[f64; 4]> {
    let inner = resolved.trim().strip_prefix('[')?.strip_suffix(']')?;
    let mut nums = [0.0_f64; 4];
    let mut count = 0usize;
    for tok in inner.split_whitespace() {
        if let Ok(v) = tok.parse::<f64>()
            && v.is_finite()
        {
            nums[count] = v;
            count += 1;
            if count == 4 {
                break;
            }
        }
    }
    if count == 4 {
        let x0 = nums[0].min(nums[2]);
        let y0 = nums[1].min(nums[3]);
        let x1 = nums[0].max(nums[2]);
        let y1 = nums[1].max(nums[3]);
        if (x1 - x0) > 1.0 && (y1 - y0) > 1.0 {
            return Some([x0, y0, x1, y1]);
        }
    }
    None
}

pub(crate) fn effective_page_rect(media: [f64; 4], crop: Option<[f64; 4]>) -> [f64; 4] {
    if let Some(c) = crop {
        let ix0 = c[0].max(media[0]);
        let iy0 = c[1].max(media[1]);
        let ix1 = c[2].min(media[2]);
        let iy1 = c[3].min(media[3]);
        if (ix1 - ix0) > 1.0 && (iy1 - iy0) > 1.0 {
            return [ix0, iy0, ix1, iy1];
        }
        return c;
    }
    media
}

pub(crate) fn extract_pdf_int(body: &str, key: &str) -> Option<i64> {
    let val = pdf_dict_get(body, key)?.trim();
    val.parse::<i64>().ok()
}

pub(crate) fn apply_rotation_dims(w: f64, h: f64, rot: i32) -> (f64, f64) {
    let r = rot.rem_euclid(360);
    if r == 90 || r == 270 { (h, w) } else { (w, h) }
}
