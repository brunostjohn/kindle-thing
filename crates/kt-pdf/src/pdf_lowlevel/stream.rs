use super::{
    dict::{PdfDictIter, has_pdf_name_value},
    index::PdfFileIndex,
    lex::{is_pdf_whitespace, is_pdf_ws_or_delim},
    predictor::apply_pdf_predictor_in_place,
    xref_io::RandomAccessBytes,
};
use anyhow::{Context, Result, bail};
use flate2::read::{DeflateDecoder, ZlibDecoder};
use std::{
    borrow::Cow,
    fs::File,
    io::{Read as _, Seek as _, SeekFrom},
};

pub(crate) enum StreamSource<'a> {
    Slice(&'a [u8]),
    File(&'a mut File),
}

pub(crate) fn slice_pdf_stream_range(raw: &[u8], offset: u64, len: u64) -> Option<&[u8]> {
    let start = usize::try_from(offset).ok()?;
    let size = usize::try_from(len).ok()?;
    let end = start.checked_add(size)?;
    raw.get(start..end)
}

pub(crate) fn read_stream_bytes(
    source: &mut StreamSource<'_>,
    range: (u64, u64),
    max_bytes: usize,
) -> Result<Vec<u8>> {
    let size = usize::try_from(range.1).context("PDF stream size overflow")?;
    if size > max_bytes {
        bail!("PDF stream exceeds safety limit ({max_bytes} bytes)");
    }
    match source {
        StreamSource::Slice(data) => slice_pdf_stream_range(data, range.0, range.1)
            .map(|s| s.to_vec())
            .context("PDF stream range out of bounds"),
        StreamSource::File(file) => {
            file.seek(SeekFrom::Start(range.0))?;
            let mut buf = vec![0u8; size];
            file.read_exact(&mut buf)?;
            Ok(buf)
        }
    }
}

pub(crate) fn read_stream_range_into<'a>(
    index: &'a PdfFileIndex,
    file: Option<&mut File>,
    offset: u64,
    len: u64,
    max_bytes: usize,
    scratch: &'a mut Vec<u8>,
) -> Option<&'a [u8]> {
    let size = usize::try_from(len).ok()?;
    if size > max_bytes {
        return None;
    }
    if let Some(raw) = index.raw_bytes_slice() {
        return slice_pdf_stream_range(raw, offset, len);
    }
    let f = file?;
    scratch.resize(size, 0);
    let n = (f, index.file_len()).read_at(offset, scratch).ok()?;
    if n < size {
        return None;
    }
    Some(scratch.as_slice())
}

pub(crate) fn decode_flate_bytes(raw: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    let limit = max_bytes.saturating_add(1) as u64;
    let mut out = Vec::new();
    let res = ZlibDecoder::new(raw).take(limit).read_to_end(&mut out);
    if out.len() > max_bytes {
        return None;
    }
    if res.is_ok() || !out.is_empty() {
        return Some(out);
    }
    let mut raw_out = Vec::new();
    let raw_res = DeflateDecoder::new(raw)
        .take(limit)
        .read_to_end(&mut raw_out);
    if raw_out.len() > max_bytes {
        return None;
    }
    if raw_res.is_ok() || !raw_out.is_empty() {
        return Some(raw_out);
    }
    None
}

pub(crate) fn decode_flate_or_raw_stream_with_parms(
    raw_stream: &[u8],
    filter_val: Option<&str>,
    decode_parms_val: Option<&str>,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    match filter_val {
        None => (raw_stream.len() <= max_bytes).then(|| raw_stream.to_vec()),
        Some(fv) => {
            let trimmed = fv.trim();
            let is_flate = trimmed == "/FlateDecode"
                || trimmed == "/Fl"
                || (trimmed.starts_with('[')
                    && trimmed.ends_with(']')
                    && matches!(trimmed[1..trimmed.len() - 1].trim(), "/FlateDecode" | "/Fl"));
            if !is_flate {
                return None;
            }
            let mut inflated = decode_flate_bytes(raw_stream, max_bytes)?;
            if let Some(parms) = decode_parms_val {
                let parm_dict = if parms.starts_with('[') && parms.ends_with(']') {
                    parms[1..parms.len() - 1].trim()
                } else {
                    parms.trim()
                };
                if parm_dict.starts_with("<<") {
                    let mut predictor = 1i64;
                    let mut colors = 1usize;
                    let mut bpc = 8usize;
                    let mut columns = 1usize;
                    for (k, v) in PdfDictIter::new(parm_dict) {
                        match k {
                            "/Predictor" => {
                                if let Ok(p) = v.parse::<i64>() {
                                    predictor = p;
                                }
                            }
                            "/Colors" => {
                                if let Ok(c) = v.parse::<usize>() {
                                    colors = c;
                                }
                            }
                            "/BitsPerComponent" => {
                                if let Ok(b) = v.parse::<usize>() {
                                    bpc = b;
                                }
                            }
                            "/Columns" => {
                                if let Ok(c) = v.parse::<usize>() {
                                    columns = c;
                                }
                            }
                            _ => {}
                        }
                    }
                    if predictor > 1 {
                        let pred_u32 = u32::try_from(predictor).ok()?;
                        apply_pdf_predictor_in_place(&mut inflated, pred_u32, columns, colors, bpc)
                            .ok()?;
                    }
                }
            }
            (inflated.len() <= max_bytes).then_some(inflated)
        }
    }
}

pub(crate) fn decode_pdf_stream<'a>(dict: &str, bytes: &'a [u8]) -> Cow<'a, [u8]> {
    if (dict.contains("/FlateDecode") || has_pdf_name_value(dict, "/Filter", "/Fl"))
        && let Some(out) = decode_flate_bytes(bytes, 16 * 1024 * 1024)
        && !out.is_empty()
    {
        return Cow::Owned(out);
    }
    Cow::Borrowed(bytes)
}

pub(crate) fn jpeg_sof_components(data: &[u8]) -> Option<u8> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i < data.len() {
        if data[i] != 0xFF {
            return None;
        }
        while i < data.len() && data[i] == 0xFF {
            i += 1;
        }
        if i >= data.len() {
            return None;
        }
        let marker = data[i];
        i += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if i + 2 > data.len() {
            return None;
        }
        let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > data.len() {
            return None;
        }
        if matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        ) && seg_len >= 8
        {
            return data.get(i + 7).copied();
        }
        i += seg_len;
    }
    None
}

pub(crate) fn skip_pdf_inline_image(stream: &[u8], mut i: usize) -> usize {
    // Scan from after BI to ID, then past binary data to EI delimited by whitespace/EOF.
    while i + 2 <= stream.len() {
        if &stream[i..i + 2] == b"ID"
            && (i == 0 || is_pdf_ws_or_delim(stream[i - 1]))
            && stream.get(i + 2).is_some_and(|&b| is_pdf_whitespace(b))
        {
            i += 3;
            while i + 2 <= stream.len() {
                if &stream[i..i + 2] == b"EI"
                    && is_pdf_whitespace(stream[i - 1])
                    && stream.get(i + 2).is_none_or(|&b| is_pdf_ws_or_delim(b))
                {
                    return i + 2;
                }
                i += 1;
            }
            return stream.len();
        }
        i += 1;
    }
    stream.len()
}
