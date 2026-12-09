use super::ExtractedMobi;
use super::chapters::split_mobi_html_into_chapters;
use super::html_scan::rewrite_recindex_images;
use super::pdb::{
    HuffCdicDecoder, decompress_palmdoc_into, read_pdb_records, read_record, read_record_into,
    strip_trailing_entries,
};
use anyhow::{Context, Result, bail};
use kt_core::{
    image_sniff::detect_image_ext, progress::ProgressThrottler, text::win1252_byte_to_char,
};
use std::{borrow::Cow, fs::File, path::Path};

const MAX_TOTAL_TEXT_BYTES: usize = 64 * 1024 * 1024;

fn decode_cp1252(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len());
    for &b in bytes {
        s.push(win1252_byte_to_char(b));
    }
    s
}

fn mobi_locale_to_lang(locale: u32) -> &'static str {
    match locale & 0xFF {
        0x09 => "en",
        0x0C => "fr",
        0x07 => "de",
        0x0A => "es",
        0x10 => "it",
        0x16 => "pt",
        0x11 => "ja",
        0x04 => "zh",
        0x12 => "ko",
        0x19 => "ru",
        0x01 => "ar",
        0x0D => "he",
        _ => "en",
    }
}

/// Extract full text chapters, embedded images, and rich EXTH metadata from a DRM-free
/// `.mobi` or `.azw3` (KF8 / combo) file.
#[allow(dead_code)]
pub fn extract_mobi_content(path: &Path) -> Result<ExtractedMobi> {
    extract_mobi_content_with_progress(path, |_, _| {})
}

pub(super) fn extract_mobi_content_with_progress<F>(
    path: &Path,
    mut progress: F,
) -> Result<ExtractedMobi>
where
    F: FnMut(&str, f32),
{
    progress("Reading MOBI/AZW3 headers & metadata…", 0.02);
    let mut file = File::open(path)
        .with_context(|| format!("Couldn't open MOBI/AZW3 file {}", path.display()))?;
    let (pdb_name, spans) = read_pdb_records(&mut file)?;
    let mut hdr_rec_idx = 0usize;
    let mut rec0 = read_record(&mut file, spans[0])?;
    if rec0.len() < 32 || &rec0[16..20] != b"MOBI" {
        bail!("Invalid MOBI/AZW3 header.");
    }
    if u16::from_be_bytes([rec0[12], rec0[13]]) != 0 {
        bail!("DRM-protected books are not supported.");
    }

    // Check EXTH 121 (kf8_boundary) for dual MOBI+KF8 combo files — prefer KF8 if valid!
    let parse_exth = |rec: &[u8]| -> Vec<(u32, Vec<u8>)> {
        let mut out = Vec::new();
        if rec.len() < 132 {
            return out;
        }
        let mobi_hdr_len = u32::from_be_bytes(rec[20..24].try_into().unwrap()) as usize;
        let exth_flags = u32::from_be_bytes(rec[128..132].try_into().unwrap());
        let exth_start = 16usize.saturating_add(mobi_hdr_len);
        if exth_flags & 0x40 == 0
            || exth_start + 12 > rec.len()
            || &rec[exth_start..exth_start + 4] != b"EXTH"
        {
            return out;
        }
        let count =
            u32::from_be_bytes(rec[exth_start + 8..exth_start + 12].try_into().unwrap()) as usize;
        let mut pos = exth_start + 12;
        for _ in 0..count {
            if pos + 8 > rec.len() {
                break;
            }
            let rtype = u32::from_be_bytes(rec[pos..pos + 4].try_into().unwrap());
            let rlen = u32::from_be_bytes(rec[pos + 4..pos + 8].try_into().unwrap()) as usize;
            if rlen < 8 || pos + rlen > rec.len() {
                break;
            }
            out.push((rtype, rec[pos + 8..pos + rlen].to_vec()));
            pos += rlen;
        }
        out
    };

    let mut exth = parse_exth(&rec0);
    if let Some((_, bnd_bytes)) = exth.iter().find(|(t, _)| *t == 121)
        && bnd_bytes.len() >= 4
    {
        let kf8_idx = u32::from_be_bytes(bnd_bytes[0..4].try_into().unwrap()) as usize;
        if kf8_idx > 0
            && kf8_idx < spans.len()
            && let Ok(kf8_rec0) = read_record(&mut file, spans[kf8_idx])
            && kf8_rec0.len() >= 32
            && &kf8_rec0[16..20] == b"MOBI"
            && u16::from_be_bytes([kf8_rec0[12], kf8_rec0[13]]) == 0
        {
            hdr_rec_idx = kf8_idx;
            rec0 = kf8_rec0;
            exth = parse_exth(&rec0);
        }
    }

    let compression = u16::from_be_bytes([rec0[0], rec0[1]]);
    let text_record_count = u16::from_be_bytes([rec0[8], rec0[9]]) as usize;
    let encoding = if rec0.len() >= 32 {
        u32::from_be_bytes(rec0[28..32].try_into().unwrap())
    } else {
        65001
    };
    let locale = if rec0.len() >= 96 {
        u32::from_be_bytes(rec0[92..96].try_into().unwrap())
    } else {
        9
    };
    let first_image_index = if rec0.len() >= 112 {
        u32::from_be_bytes(rec0[108..112].try_into().unwrap()) as usize
    } else {
        usize::MAX
    };
    let huff_rec = if rec0.len() >= 116 {
        u32::from_be_bytes(rec0[112..116].try_into().unwrap()) as usize
    } else {
        0
    };
    let huff_count = if rec0.len() >= 120 {
        u32::from_be_bytes(rec0[116..120].try_into().unwrap()) as usize
    } else {
        0
    };
    let extra_data_flags = if rec0.len() >= 244 {
        u16::from_be_bytes([rec0[242], rec0[243]])
    } else {
        0
    };

    let mut title = String::new();
    if rec0.len() >= 92 {
        let off = u32::from_be_bytes(rec0[84..88].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(rec0[88..92].try_into().unwrap()) as usize;
        if len > 0 && off + len <= rec0.len() {
            title = String::from_utf8_lossy(&rec0[off..off + len])
                .trim()
                .to_owned();
        }
    }

    let mut authors = Vec::new();
    let mut publisher = None;
    let mut description = None;
    let mut issue_date = None;
    let mut language = mobi_locale_to_lang(locale).to_owned();
    let mut cover_offset: Option<usize> = None;

    for (rtype, payload) in &exth {
        let s = String::from_utf8_lossy(payload).trim().to_owned();
        match *rtype {
            100 if !s.is_empty() => authors.push(s),
            101 if !s.is_empty() && publisher.is_none() => publisher = Some(s),
            103 if !s.is_empty() && description.is_none() => description = Some(s),
            106 if !s.is_empty() && issue_date.is_none() => issue_date = Some(s),
            201 if payload.len() >= 4 => {
                cover_offset = Some(u32::from_be_bytes(payload[0..4].try_into().unwrap()) as usize);
            }
            503 if !s.is_empty() => title = s,
            524 if !s.is_empty() => language = s,
            _ => {}
        }
    }
    if title.is_empty() {
        title = pdb_name;
    }

    // Decompress all text records
    let huff_decoder = if compression == 17480 {
        Some(HuffCdicDecoder::load(
            &mut file,
            &spans,
            hdr_rec_idx + huff_rec,
            huff_count,
        )?)
    } else {
        None
    };

    let first_text = hdr_rec_idx + 1;
    let end_text = (first_text + text_record_count).min(spans.len());
    let est_text_bytes: usize = spans[first_text..end_text]
        .iter()
        .map(|(s, e)| e.saturating_sub(*s) as usize)
        .sum::<usize>()
        .saturating_mul(if compression == 1 { 1 } else { 2 })
        .min(MAX_TOTAL_TEXT_BYTES);
    let mut raw_html = Vec::with_capacity(est_text_bytes);
    let mut rec_bytes = Vec::new();
    let total_text_recs = end_text.saturating_sub(first_text).max(1);
    let mut text_throttler = ProgressThrottler::default_cadence();
    for (rec_idx, &span) in spans[first_text..end_text].iter().enumerate() {
        read_record_into(&mut file, span, &mut rec_bytes)?;
        let trimmed = strip_trailing_entries(&rec_bytes, extra_data_flags);
        let prev_len = raw_html.len();
        match compression {
            1 => raw_html.extend_from_slice(trimmed),
            2 => decompress_palmdoc_into(trimmed, &mut raw_html),
            17480 => {
                if let Some(d) = huff_decoder.as_ref() {
                    d.decompress_into(trimmed, &mut raw_html);
                }
            }
            other => bail!("Unsupported MOBI/AZW3 compression type {other}."),
        }
        if raw_html.len() > MAX_TOTAL_TEXT_BYTES {
            raw_html.truncate(prev_len);
            break;
        }
        let done_recs = rec_idx + 1;
        if text_throttler.should_emit_strided(done_recs, total_text_recs, 32) {
            progress(
                &format!("Decompressing MOBI/AZW3 text · record {done_recs} of {total_text_recs}"),
                0.04 + 0.06 * (done_recs as f32 / total_text_recs as f32),
            );
        }
    }
    drop(rec_bytes);
    drop(huff_decoder);

    let html_str = if encoding == 1252 {
        decode_cp1252(&raw_html)
    } else {
        match String::from_utf8(raw_html) {
            Ok(s) => s,
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        }
    };

    // Extract embedded images starting at first_image_index
    let mut images = Vec::new();
    let mut recindex_map = Vec::new();
    let mut cover_image_name = None;
    let img_start = first_image_index;
    if img_start < spans.len() {
        let total_img_recs = spans.len().saturating_sub(img_start).max(1);
        let mut img_throttler = ProgressThrottler::default_cadence();
        for (offset, rec_i) in (img_start..spans.len()).enumerate() {
            let done_img = offset + 1;
            if img_throttler.should_emit_strided(done_img, total_img_recs, 8) {
                progress(
                    &format!("Extracting MOBI/AZW3 media · {done_img} of {total_img_recs}"),
                    0.10 + 0.04 * (done_img as f32 / total_img_recs as f32),
                );
            }
            let Ok(bytes) = read_record(&mut file, spans[rec_i]) else {
                continue;
            };
            if bytes.len() < 16 {
                continue;
            }
            let is_img = bytes.starts_with(&[0xFF, 0xD8, 0xFF])
                || bytes.starts_with(b"\x89PNG\r\n\x1a\n")
                || bytes.starts_with(b"GIF8")
                || (bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP");
            if !is_img {
                continue;
            }
            let ext = detect_image_ext(&bytes);
            let recindex_1based = offset + 1;
            let filename = format!("img_{recindex_1based:05}.{ext}");
            if cover_offset == Some(offset) {
                cover_image_name = Some(filename.clone());
            }
            recindex_map.push((recindex_1based, filename.clone()));
            images.push((filename, bytes));
        }
    }

    progress("Splitting MOBI/AZW3 chapters…", 0.145);

    let rewritten_owned: Option<String> = match rewrite_recindex_images(&html_str, &recindex_map) {
        Cow::Owned(owned) => Some(owned),
        Cow::Borrowed(_) => None,
    };
    let chapters = if let Some(owned) = rewritten_owned {
        drop(html_str);
        split_mobi_html_into_chapters(&owned)
    } else {
        let ch = split_mobi_html_into_chapters(&html_str);
        drop(html_str);
        ch
    };

    Ok(ExtractedMobi {
        title,
        authors,
        publisher,
        description,
        issue_date,
        language,
        chapters,
        images,
        cover_image_name,
    })
}
