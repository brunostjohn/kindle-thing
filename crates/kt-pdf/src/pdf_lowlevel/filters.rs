use super::{
    MAX_IMAGE_STREAM_BYTES,
    dict::PdfDictIter,
    index::PdfObjectSource,
    lex::is_pdf_whitespace,
    predictor::apply_pdf_predictor_in_place,
    stream::{StreamSource, decode_flate_bytes, read_stream_bytes},
    strings::{
        hex_nibble, resolve_pdf_int_from_raw, resolve_pdf_value_cow, split_pdf_array_elements,
    },
};
use anyhow::{Context, Result, bail};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PdfFilterKind {
    FlateDecode,
    DctDecode,
    AsciiHexDecode,
    Ascii85Decode,
    RunLengthDecode,
    OneBitCodec,
    Unsupported,
}

#[derive(Clone, Debug)]
pub(crate) struct PdfFilterSpec {
    pub kind: PdfFilterKind,
    pub predictor: i64,
    pub colors: Option<usize>,
    pub bpc: Option<usize>,
    pub columns: Option<usize>,
}

pub(crate) struct ImagePredictorHint {
    pub width: usize,
    pub height: usize,
    pub colors: usize,
    pub bpc: usize,
}

pub(crate) fn parse_filters_for_dict(
    dict: &str,
    src: &mut impl PdfObjectSource,
) -> Vec<PdfFilterSpec> {
    let mut filter_raw: Option<&str> = None;
    let mut parms_raw: Option<&str> = None;
    for (k, v) in PdfDictIter::new(dict) {
        match k {
            "/Filter" => filter_raw = Some(v),
            "/DecodeParms" => parms_raw = Some(v),
            _ => {}
        }
    }
    parse_filters_from_parts(filter_raw, parms_raw, src)
}

pub(crate) fn parse_filters_from_parts(
    filter_raw_opt: Option<&str>,
    parms_raw_opt: Option<&str>,
    src: &mut impl PdfObjectSource,
) -> Vec<PdfFilterSpec> {
    let Some(filter_raw) = filter_raw_opt else {
        return Vec::new();
    };
    let filter_resolved = resolve_pdf_value_cow(filter_raw, src);
    let filter_trimmed = filter_resolved.trim();
    let filter_names: Vec<&str> = if filter_trimmed.starts_with('[') {
        split_pdf_array_elements(filter_trimmed)
    } else {
        vec![filter_trimmed]
    };

    let parms_list: Vec<Option<String>> = if let Some(parms_raw) = parms_raw_opt {
        let parms_resolved = resolve_pdf_value_cow(parms_raw, src);
        let parms_trimmed = parms_resolved.trim();
        if parms_trimmed.starts_with('[') {
            split_pdf_array_elements(parms_trimmed)
                .into_iter()
                .map(|elem| {
                    let r = resolve_pdf_value_cow(elem, src);
                    let rt = r.trim();
                    (rt != "null" && rt.starts_with("<<")).then(|| rt.to_owned())
                })
                .collect()
        } else if parms_trimmed != "null" && parms_trimmed.starts_with("<<") {
            vec![Some(parms_trimmed.to_owned())]
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    filter_names
        .into_iter()
        .enumerate()
        .map(|(idx, name)| {
            let kind = match name {
                "/FlateDecode" | "/Fl" => PdfFilterKind::FlateDecode,
                "/DCTDecode" | "/DCT" => PdfFilterKind::DctDecode,
                "/ASCIIHexDecode" | "/AHx" => PdfFilterKind::AsciiHexDecode,
                "/ASCII85Decode" | "/A85" => PdfFilterKind::Ascii85Decode,
                "/RunLengthDecode" | "/RL" => PdfFilterKind::RunLengthDecode,
                "/CCITTFaxDecode" | "/CCF" | "/JBIG2Decode" => PdfFilterKind::OneBitCodec,
                _ => PdfFilterKind::Unsupported,
            };
            let mut predictor = 1i64;
            let mut colors: Option<usize> = None;
            let mut bpc: Option<usize> = None;
            let mut columns: Option<usize> = None;
            if let Some(pdict) = parms_list.get(idx).and_then(|o| o.as_deref()) {
                let mut pred_raw: Option<&str> = None;
                let mut colors_raw: Option<&str> = None;
                let mut bpc_raw: Option<&str> = None;
                let mut cols_raw: Option<&str> = None;
                for (k, v) in PdfDictIter::new(pdict) {
                    match k {
                        "/Predictor" => pred_raw = Some(v),
                        "/Colors" => colors_raw = Some(v),
                        "/BitsPerComponent" => bpc_raw = Some(v),
                        "/Columns" => cols_raw = Some(v),
                        _ => {}
                    }
                }
                if let Some(r) = pred_raw
                    && let Some(v) = resolve_pdf_int_from_raw(r, src)
                {
                    predictor = v;
                }
                colors = colors_raw
                    .and_then(|r| resolve_pdf_int_from_raw(r, src))
                    .and_then(|v| usize::try_from(v).ok());
                bpc = bpc_raw
                    .and_then(|r| resolve_pdf_int_from_raw(r, src))
                    .and_then(|v| usize::try_from(v).ok());
                columns = cols_raw
                    .and_then(|r| resolve_pdf_int_from_raw(r, src))
                    .and_then(|v| usize::try_from(v).ok());
            }
            PdfFilterSpec {
                kind,
                predictor,
                colors,
                bpc,
                columns,
            }
        })
        .collect()
}

pub(crate) fn decode_stream_with_filters(
    source: &mut StreamSource<'_>,
    range: (u64, u64),
    filters: &[PdfFilterSpec],
    img_hint: Option<ImagePredictorHint>,
    max_out_bytes: usize,
) -> Result<Vec<u8>> {
    let buf = read_stream_bytes(source, range, MAX_IMAGE_STREAM_BYTES)?;
    apply_filters_to_buffer(buf, filters, img_hint, max_out_bytes)
}

pub(crate) fn apply_filters_to_buffer(
    mut buf: Vec<u8>,
    filters: &[PdfFilterSpec],
    img_hint: Option<ImagePredictorHint>,
    max_out_bytes: usize,
) -> Result<Vec<u8>> {
    for spec in filters {
        buf = match spec.kind {
            PdfFilterKind::FlateDecode => {
                let mut inflated = decode_flate_bytes(&buf, max_out_bytes)
                    .context("Failed to inflate PDF /FlateDecode stream")?;
                if spec.predictor > 1 {
                    let mut colors = spec.colors.unwrap_or(1);
                    let mut bpc = spec.bpc.unwrap_or(8);
                    let mut columns = spec.columns.unwrap_or(1);
                    if spec.columns.is_none()
                        && let Some(ref hint) = img_hint
                        && hint.width > 0
                        && hint.height > 0
                    {
                        let img_row_bytes = hint
                            .width
                            .saturating_mul(hint.colors)
                            .saturating_mul(hint.bpc)
                            .div_ceil(8);
                        let expected_png =
                            img_row_bytes.saturating_add(1).saturating_mul(hint.height);
                        let expected_tiff = img_row_bytes.saturating_mul(hint.height);
                        if ((10..=15).contains(&spec.predictor) && inflated.len() == expected_png)
                            || (spec.predictor == 2 && inflated.len() == expected_tiff)
                        {
                            columns = hint.width;
                            colors = spec.colors.unwrap_or(hint.colors);
                            bpc = spec.bpc.unwrap_or(hint.bpc);
                        }
                    }
                    let pred_u32 =
                        u32::try_from(spec.predictor).context("Invalid negative PDF predictor")?;
                    apply_pdf_predictor_in_place(&mut inflated, pred_u32, columns, colors, bpc)
                        .context("Failed to reverse PDF /DecodeParms predictor")?;
                    if inflated.len() > max_out_bytes {
                        bail!("PDF predictor output exceeds safety limit ({max_out_bytes} bytes)");
                    }
                }
                inflated
            }
            PdfFilterKind::AsciiHexDecode => decode_ascii_hex(&buf, max_out_bytes)?,
            PdfFilterKind::Ascii85Decode => decode_ascii85(&buf, max_out_bytes)?,
            PdfFilterKind::RunLengthDecode => decode_run_length(&buf, max_out_bytes)?,
            PdfFilterKind::DctDecode | PdfFilterKind::OneBitCodec | PdfFilterKind::Unsupported => {
                bail!("Unsupported non-transport PDF stream filter");
            }
        };
    }
    Ok(buf)
}

fn decode_ascii_hex(input: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() / 2).min(max_bytes));
    let mut hi: Option<u8> = None;
    for &b in input {
        if b == b'>' {
            break;
        }
        if let Some(n) = hex_nibble(b) {
            if let Some(h) = hi.take() {
                if out.len() >= max_bytes {
                    bail!("ASCIIHexDecode stream exceeds limit");
                }
                out.push((h << 4) | n);
            } else {
                hi = Some(n);
            }
        }
    }
    if let Some(h) = hi {
        if out.len() >= max_bytes {
            bail!("ASCIIHexDecode stream exceeds limit");
        }
        out.push(h << 4);
    }
    Ok(out)
}

fn decode_ascii85(input: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() * 4 / 5).min(max_bytes));
    let mut group = [0u8; 5];
    let mut count = 0usize;
    let mut i = 0usize;
    while i < input.len() {
        let b = input[i];
        if is_pdf_whitespace(b) {
            i += 1;
            continue;
        }
        if b == b'~' && input.get(i + 1) == Some(&b'>') {
            break;
        }
        if b == b'z' && count == 0 {
            if out.len().saturating_add(4) > max_bytes {
                bail!("ASCII85Decode stream exceeds limit");
            }
            out.extend_from_slice(&[0, 0, 0, 0]);
            i += 1;
            continue;
        }
        if (b'!'..=b'u').contains(&b) {
            group[count] = b - b'!';
            count += 1;
            if count == 5 {
                let mut val = 0u64;
                for &d in &group {
                    val = val * 85 + u64::from(d);
                }
                let word = u32::try_from(val).context("ASCII85Decode overflow")?;
                if out.len().saturating_add(4) > max_bytes {
                    bail!("ASCII85Decode stream exceeds limit");
                }
                out.extend_from_slice(&word.to_be_bytes());
                count = 0;
            }
        }
        i += 1;
    }
    if count >= 2 {
        for slot in &mut group[count..5] {
            *slot = 84;
        }
        let mut val = 0u64;
        for &d in &group {
            val = val * 85 + u64::from(d);
        }
        let word = u32::try_from(val).context("ASCII85Decode tail overflow")?;
        let bytes = word.to_be_bytes();
        let take = count - 1;
        if out.len().saturating_add(take) > max_bytes {
            bail!("ASCII85Decode stream exceeds limit");
        }
        out.extend_from_slice(&bytes[..take]);
    }
    Ok(out)
}

fn decode_run_length(input: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < input.len() {
        let ctrl = input[i];
        i += 1;
        if ctrl == 128 {
            break;
        }
        if ctrl <= 127 {
            let count = (ctrl as usize) + 1;
            let avail = input.len().saturating_sub(i);
            let take = count.min(avail);
            if out.len().saturating_add(take) > max_bytes {
                bail!("RunLengthDecode stream exceeds limit");
            }
            out.extend_from_slice(&input[i..i + take]);
            i += take;
        } else {
            let repeat = 257usize - (ctrl as usize);
            let Some(&val) = input.get(i) else {
                break;
            };
            i += 1;
            if out.len().saturating_add(repeat) > max_bytes {
                bail!("RunLengthDecode stream exceeds limit");
            }
            out.resize(out.len() + repeat, val);
        }
    }
    Ok(out)
}
