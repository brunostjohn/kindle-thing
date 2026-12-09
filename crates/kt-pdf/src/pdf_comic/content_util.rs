use super::{
    MAX_UNION_RECTS,
    types::{Matrix, PdfRect},
};
use crate::pdf_lowlevel::{PdfObjectSource, hex_nibble, pdf_dict_get, resolve_pdf_value_cow};

pub(super) fn count_pdf_literal_chars(
    stream: &[u8],
    start: usize,
    raw: &mut Vec<u8>,
) -> (usize, usize) {
    let mut i = start.saturating_add(1);
    let mut depth = 1usize;
    raw.clear();
    while i < stream.len() && depth > 0 {
        match stream[i] {
            b'\\' if i + 1 < stream.len() => {
                i += 1;
                match stream[i] {
                    b'n' => raw.push(b'\n'),
                    b'r' => raw.push(b'\r'),
                    b't' => raw.push(b'\t'),
                    b'b' | b'f' => {}
                    b'\n' => {}
                    b'\r' => {
                        if stream.get(i + 1) == Some(&b'\n') {
                            i += 1;
                        }
                    }
                    b'0'..=b'7' => {
                        let mut oct = (stream[i] - b'0') as u16;
                        for _ in 0..2 {
                            if stream.get(i + 1).is_some_and(|b| (b'0'..=b'7').contains(b)) {
                                i += 1;
                                oct = (oct << 3) | ((stream[i] - b'0') as u16);
                            } else {
                                break;
                            }
                        }
                        raw.push((oct & 0xFF) as u8);
                    }
                    other => raw.push(other),
                }
            }
            b'(' => {
                depth += 1;
                raw.push(b'(');
            }
            b')' => {
                depth -= 1;
                if depth > 0 {
                    raw.push(b')');
                }
            }
            other => raw.push(other),
        }
        i += 1;
    }
    (count_decoded_pdf_text_bytes(raw), i)
}

pub(super) fn count_pdf_hex_chars(
    stream: &[u8],
    start: usize,
    raw: &mut Vec<u8>,
) -> (usize, usize) {
    let mut i = start.saturating_add(1);
    raw.clear();
    let mut hi: Option<u8> = None;
    while i < stream.len() && stream[i] != b'>' {
        if let Some(n) = hex_nibble(stream[i]) {
            if let Some(h) = hi.take() {
                raw.push((h << 4) | n);
            } else {
                hi = Some(n);
            }
        }
        i += 1;
    }
    if let Some(h) = hi {
        raw.push(h << 4);
    }
    if i < stream.len() {
        i += 1;
    }
    (count_decoded_pdf_text_bytes(raw), i)
}

fn count_decoded_pdf_text_bytes(raw: &[u8]) -> usize {
    if raw.starts_with(&[0xFE, 0xFF]) && raw.len() >= 4 {
        return raw[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .filter(|&&c| u16::from_be_bytes(c) > 0x20)
            .count();
    }
    // Heuristic for 2-byte Identity-H CID glyph IDs like <0028 0041 004C>:
    if raw.len() >= 2 && raw.len().is_multiple_of(2) {
        let pairs = raw.as_chunks::<2>().0;
        let zero_hi = pairs.iter().filter(|c| c[0] == 0x00).count();
        if zero_hi * 2 >= pairs.len() {
            return pairs
                .iter()
                .filter(|&&c| u16::from_be_bytes(c) > 0x0003 && c != [0x00, 0x20])
                .count();
        }
    }
    raw.iter().filter(|&&b| b > 0x20).count()
}

pub(super) fn count_pdf_array_text_chars(
    stream: &[u8],
    start: usize,
    scratch: &mut Vec<u8>,
) -> (usize, usize) {
    let mut i = start.saturating_add(1);
    let mut total = 0usize;
    let mut depth = 1usize;
    while i < stream.len() && depth > 0 {
        match stream[i] {
            b'%' => {
                while i < stream.len() && stream[i] != b'\n' && stream[i] != b'\r' {
                    i += 1;
                }
            }
            b'(' => {
                let (c, next) = count_pdf_literal_chars(stream, i, scratch);
                total = total.saturating_add(c);
                i = next;
            }
            b'<' if stream.get(i + 1) != Some(&b'<') => {
                let (c, next) = count_pdf_hex_chars(stream, i, scratch);
                total = total.saturating_add(c);
                i = next;
            }
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth -= 1;
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    (total, i)
}

pub(super) fn parse_pdf_matrix(
    dict: &str,
    key: &str,
    src: &mut impl PdfObjectSource,
) -> Option<Matrix> {
    let raw = pdf_dict_get(dict, key)?;
    let resolved = resolve_pdf_value_cow(raw, src);
    let inner = resolved.strip_prefix('[')?.strip_suffix(']')?;
    let mut nums = [0.0_f64; 6];
    let mut count = 0usize;
    for t in inner.split_whitespace() {
        if let Ok(v) = t.parse::<f64>()
            && v.is_finite()
        {
            nums[count] = v;
            count += 1;
            if count == 6 {
                return Some(Matrix {
                    a: nums[0],
                    b: nums[1],
                    c: nums[2],
                    d: nums[3],
                    e: nums[4],
                    f: nums[5],
                });
            }
        }
    }
    None
}

/// Exact union area of axis-aligned rectangles via X-coordinate sweep (zero-alloc fast path for 1 rect).
pub(super) fn union_rect_area(rects: &[PdfRect]) -> f64 {
    if rects.is_empty() {
        return 0.0;
    }
    if rects.len() == 1 {
        return rects[0].area();
    }
    let slice = &rects[..rects.len().min(MAX_UNION_RECTS)];
    let mut xs: Vec<f64> = Vec::with_capacity(slice.len() * 2);
    for r in slice {
        if r.width() > 0.0 && r.height() > 0.0 {
            xs.push(r.x0);
            xs.push(r.x1);
        }
    }
    if xs.len() < 2 {
        return 0.0;
    }
    xs.sort_by(|a, b| a.total_cmp(b));
    let mut dedup_xs: Vec<f64> = Vec::with_capacity(xs.len());
    for x in xs {
        if dedup_xs.last().is_none_or(|&prev| (x - prev) > 1e-6) {
            dedup_xs.push(x);
        }
    }

    let mut total_area = 0.0_f64;
    let mut ys: Vec<(f64, f64)> = Vec::new();
    for pair in dedup_xs.windows(2) {
        let x_lo = pair[0];
        let x_hi = pair[1];
        let dx = x_hi - x_lo;
        if dx <= 1e-6 {
            continue;
        }
        let x_mid = 0.5 * (x_lo + x_hi);
        ys.clear();
        for r in slice {
            if r.x0 <= x_mid && r.x1 >= x_mid && r.y1 > r.y0 {
                ys.push((r.y0, r.y1));
            }
        }
        if ys.is_empty() {
            continue;
        }
        ys.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut cur_y0 = ys[0].0;
        let mut cur_y1 = ys[0].1;
        let mut covered_y = 0.0_f64;
        for &(y0, y1) in &ys[1..] {
            if y0 <= cur_y1 {
                cur_y1 = cur_y1.max(y1);
            } else {
                covered_y += cur_y1 - cur_y0;
                cur_y0 = y0;
                cur_y1 = y1;
            }
        }
        covered_y += cur_y1 - cur_y0;
        total_area += dx * covered_y;
    }
    total_area
}
