//! Fast remote book metadata & cover extraction for KFX, MOBI/AZW3, and EPUB files,
//! plus bounded JPEG cover normalization for device listings.

use super::{
    MAX_REMOTE_COVER_BYTES, MAX_REMOTE_COVER_HEIGHT, MAX_REMOTE_COVER_PIXELS,
    MAX_REMOTE_COVER_WIDTH, RemoteBookMeta,
};
use anyhow::{Result, bail};
use kt_core::zip_util::{read_zip_entry_bounded, resolve_zip_relative};
use kt_kfx::kfx::KfxInspectResult;
use kt_media::{filters::resize_rgb_fast, images::encode_opaque_jpeg_rgb};
use kt_metadata::normalize_asin;
use std::{fs::File, path::Path};

pub(super) fn remote_meta_from_kfx_inspect(res: KfxInspectResult) -> RemoteBookMeta {
    let kfx_meta = res.meta;
    let title = (!kfx_meta.title.trim().is_empty()).then(|| kfx_meta.title.trim().to_owned());
    let author = (!kfx_meta.authors.is_empty()).then(|| kfx_meta.authors.join("; "));
    let series = (!kfx_meta.series.trim().is_empty()).then(|| kfx_meta.series.trim().to_owned());
    let series_index =
        (!kfx_meta.series_index.trim().is_empty()).then(|| kfx_meta.series_index.trim().to_owned());
    let publisher =
        (!kfx_meta.publisher.trim().is_empty()).then(|| kfx_meta.publisher.trim().to_owned());
    let description =
        (!kfx_meta.description.trim().is_empty()).then(|| kfx_meta.description.trim().to_owned());
    let pub_date =
        (!kfx_meta.pub_date.trim().is_empty()).then(|| kfx_meta.pub_date.trim().to_owned());
    let language =
        (!kfx_meta.language.trim().is_empty()).then(|| kfx_meta.language.trim().to_owned());
    let asin = (!kfx_meta.asin.trim().is_empty()).then(|| kfx_meta.asin.trim().to_owned());
    let cover_jpeg = res.cover.and_then(|(_, bytes)| normalize_cover_jpeg(bytes));
    RemoteBookMeta {
        title,
        author,
        series,
        series_index,
        tags: kfx_meta.tags,
        publisher,
        description,
        pub_date,
        language,
        asin,
        cde_content_type: kfx_meta.cde_content_type,
        is_comic: kfx_meta.is_comic,
        direction: kfx_meta.direction,
        is_drm_protected: res.is_drm_protected,
        max_pid: kfx_meta.max_pid,
        cover_jpeg,
    }
}

/// Fast O(1)-RAM PalmDB + MOBI + EXTH header reader backed by byte-range reads (only ~8 KB over MTP!).
pub(super) fn inspect_mobi_from_range<F>(
    file_len: u64,
    read_range: &mut F,
) -> Result<RemoteBookMeta>
where
    F: FnMut(u64, usize) -> Result<Vec<u8>>,
{
    if file_len < 78 {
        bail!("File too short to be MOBI/AZW3");
    }
    let header = read_range(0, 78)?;
    if header.len() < 78 {
        bail!("Short read on PalmDB header");
    }
    let pdb_name = header[0..32]
        .split(|&b| b == 0)
        .next()
        .map(|s| String::from_utf8_lossy(s).trim().to_owned())
        .unwrap_or_default();
    let num_records = u16::from_be_bytes([header[76], header[77]]) as usize;
    if num_records == 0 || 78 + (num_records as u64) * 8 > file_len {
        bail!("Invalid PalmDB record table");
    }
    // Only need record 0 and record 1 offsets to determine record 0's exact range!
    let needed_table_bytes = num_records.min(2) * 8;
    let table = read_range(78, needed_table_bytes)?;
    if table.len() < needed_table_bytes {
        bail!("Short read on PalmDB record table");
    }
    let rec0_start = u32::from_be_bytes(table[0..4].try_into().unwrap()) as u64;
    let rec0_end = if num_records > 1 {
        u32::from_be_bytes(table[8..12].try_into().unwrap()) as u64
    } else {
        file_len
    };
    let rec0_len = rec0_end.saturating_sub(rec0_start);
    if !(32..=2 * 1024 * 1024).contains(&rec0_len) || rec0_end > file_len {
        bail!("Invalid MOBI record 0 bounds");
    }
    let rec0 = read_range(rec0_start, rec0_len as usize)?;
    if rec0.len() < 32 || &rec0[16..20] != b"MOBI" {
        bail!("Missing MOBI header signature");
    }
    let text_length = u32::from_be_bytes([rec0[4], rec0[5], rec0[6], rec0[7]]);
    let encryption = u16::from_be_bytes([rec0[12], rec0[13]]);
    let is_drm_protected = encryption != 0;

    let mut title = String::new();
    let mut authors = Vec::new();
    let mut publisher = String::new();
    let mut description = String::new();
    let mut pub_date = String::new();
    let mut language = String::new();
    let mut tags: Vec<String> = Vec::new();
    let mut asin = String::new();

    if rec0.len() >= 92 {
        let fn_off = u32::from_be_bytes(rec0[84..88].try_into().unwrap()) as usize;
        let fn_len = u32::from_be_bytes(rec0[88..92].try_into().unwrap()) as usize;
        if fn_len > 0 && fn_off.saturating_add(fn_len) <= rec0.len() {
            title = String::from_utf8_lossy(&rec0[fn_off..fn_off + fn_len])
                .trim()
                .to_owned();
        }
    }

    let mobi_hdr_len = u32::from_be_bytes(rec0[20..24].try_into().unwrap()) as usize;
    let exth_flags = if rec0.len() >= 132 {
        u32::from_be_bytes(rec0[128..132].try_into().unwrap())
    } else {
        0
    };
    let exth_start = 16usize.saturating_add(mobi_hdr_len);
    if exth_flags & 0x40 != 0
        && exth_start.saturating_add(12) <= rec0.len()
        && &rec0[exth_start..exth_start + 4] == b"EXTH"
    {
        let count =
            u32::from_be_bytes(rec0[exth_start + 8..exth_start + 12].try_into().unwrap()) as usize;
        let mut pos = exth_start + 12;
        for _ in 0..count.min(256) {
            if pos + 8 > rec0.len() {
                break;
            }
            let rtype = u32::from_be_bytes(rec0[pos..pos + 4].try_into().unwrap());
            let rlen = u32::from_be_bytes(rec0[pos + 4..pos + 8].try_into().unwrap()) as usize;
            if rlen < 8 || pos.saturating_add(rlen) > rec0.len() {
                break;
            }
            let payload = &rec0[pos + 8..pos + rlen];
            match rtype {
                100 => {
                    let a = String::from_utf8_lossy(payload).trim().to_owned();
                    if !a.is_empty() && !authors.iter().any(|e| e == &a) {
                        authors.push(a);
                    }
                }
                101 if publisher.is_empty() => {
                    publisher = String::from_utf8_lossy(payload).trim().to_owned();
                }
                103 if description.is_empty() => {
                    description = String::from_utf8_lossy(payload).trim().to_owned();
                }
                105 => {
                    for part in String::from_utf8_lossy(payload).split([';', ',']) {
                        let t = part.trim();
                        if !t.is_empty() && !tags.iter().any(|e| e.eq_ignore_ascii_case(t)) {
                            tags.push(t.to_owned());
                        }
                    }
                }
                106 if pub_date.is_empty() => {
                    pub_date = String::from_utf8_lossy(payload).trim().to_owned();
                }
                113 | 504 if asin.is_empty() => {
                    let raw = String::from_utf8_lossy(payload).trim().to_owned();
                    if let Some(norm) = normalize_asin(&raw) {
                        asin = norm;
                    }
                }
                503 => {
                    let updated = String::from_utf8_lossy(payload).trim().to_owned();
                    if !updated.is_empty() {
                        title = updated;
                    }
                }
                524 if language.is_empty() => {
                    language = String::from_utf8_lossy(payload).trim().to_owned();
                }
                _ => {}
            }
            pos += rlen;
        }
    }

    if title.is_empty() && !pdb_name.is_empty() {
        title = pdb_name.replace('_', " ");
    }

    Ok(RemoteBookMeta {
        title: (!title.is_empty()).then_some(title),
        author: (!authors.is_empty()).then(|| authors.join("; ")),
        publisher: (!publisher.is_empty()).then_some(publisher),
        description: (!description.is_empty()).then_some(description),
        pub_date: (!pub_date.is_empty()).then_some(pub_date),
        language: (!language.is_empty()).then_some(language),
        asin: (!asin.is_empty()).then_some(asin),
        tags,
        is_drm_protected,
        max_pid: (text_length > 0).then_some(i64::from(text_length)),
        ..Default::default()
    })
}

fn fit_remote_cover_dimensions(w: u32, h: u32) -> Option<(u32, u32)> {
    if w == 0 || h == 0 || (w <= MAX_REMOTE_COVER_WIDTH && h <= MAX_REMOTE_COVER_HEIGHT) {
        return None;
    }
    let scale =
        (MAX_REMOTE_COVER_WIDTH as f64 / w as f64).min(MAX_REMOTE_COVER_HEIGHT as f64 / h as f64);
    let dst_w = ((w as f64 * scale).round() as u32).clamp(1, MAX_REMOTE_COVER_WIDTH);
    let dst_h = ((h as f64 * scale).round() as u32).clamp(1, MAX_REMOTE_COVER_HEIGHT);
    Some((dst_w, dst_h))
}

pub(super) fn normalize_cover_jpeg(bytes: Vec<u8>) -> Option<Vec<u8>> {
    if bytes.is_empty() || bytes.len() > MAX_REMOTE_COVER_BYTES {
        return None;
    }
    let is_jpeg = bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF;
    if is_jpeg {
        let dims =
            image::ImageReader::with_format(std::io::Cursor::new(&bytes), image::ImageFormat::Jpeg)
                .into_dimensions()
                .ok();
        let Some((w, h)) = dims else {
            // Preserve minimal/stub JPEG headers that aren't full decodable bitstreams.
            return Some(bytes);
        };
        let Some((dst_w, dst_h)) = fit_remote_cover_dimensions(w, h) else {
            return Some(bytes);
        };
        if (w as u64).saturating_mul(h as u64) > MAX_REMOTE_COVER_PIXELS {
            return Some(bytes);
        }
        let Ok(img) = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg) else {
            return Some(bytes);
        };
        let rgb = img.to_rgb8();
        let resized = resize_rgb_fast(
            &rgb,
            dst_w,
            dst_h,
            pic_scale::ResamplingFunction::CatmullRom,
        );
        return encode_opaque_jpeg_rgb(&resized, 82).ok().or(Some(bytes));
    }

    let img = image::load_from_memory(&bytes).ok()?;
    let mut rgb = img.to_rgb8();
    if let Some((dst_w, dst_h)) = fit_remote_cover_dimensions(rgb.width(), rgb.height()) {
        rgb = resize_rgb_fast(
            &rgb,
            dst_w,
            dst_h,
            pic_scale::ResamplingFunction::CatmullRom,
        );
    }
    encode_opaque_jpeg_rgb(&rgb, 82).ok()
}

pub(super) fn inspect_epub_quick(path: &Path) -> Option<RemoteBookMeta> {
    let file = File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let container_bytes =
        read_zip_entry_bounded(&mut archive, "META-INF/container.xml", 64 * 1024)?;
    let container_xml = String::from_utf8(container_bytes).ok()?;
    let container_doc = roxmltree::Document::parse(&container_xml).ok()?;
    let opf_path = container_doc
        .descendants()
        .find(|n| n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))?
        .to_owned();
    let opf_bytes = read_zip_entry_bounded(&mut archive, &opf_path, 2 * 1024 * 1024)?;
    let opf_xml = String::from_utf8(opf_bytes).ok()?;
    let opf_doc = roxmltree::Document::parse(&opf_xml).ok()?;

    let mut title: Option<String> = None;
    let mut authors: Vec<String> = Vec::new();
    let mut asin: Option<String> = None;
    let mut asin_explicit = false;
    let mut meta_cover_id: Option<String> = None;

    if let Some(meta_node) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "metadata")
    {
        for child in meta_node.children().filter(|n| n.is_element()) {
            match child.tag_name().name() {
                "title" if title.is_none() => {
                    if let Some(t) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        title = Some(t.to_owned());
                    }
                }
                "creator" => {
                    if let Some(a) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        authors.push(a.to_owned());
                    }
                }
                "identifier" => {
                    if let Some(raw_id) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        let scheme = child
                            .attributes()
                            .find(|a| a.name() == "scheme")
                            .map(|a| a.value().to_ascii_lowercase())
                            .unwrap_or_default();
                        let id_attr = child
                            .attribute("id")
                            .map(str::to_ascii_lowercase)
                            .unwrap_or_default();
                        let raw_lower = raw_id.to_ascii_lowercase();
                        let explicit_asin = scheme.contains("asin")
                            || scheme.contains("amazon")
                            || id_attr.contains("asin")
                            || raw_lower.starts_with("amazon:")
                            || raw_lower.starts_with("mobi-asin:")
                            || raw_lower.starts_with("asin:");
                        if let Some(found) = normalize_asin(raw_id)
                            && (asin.is_none() || (explicit_asin && !asin_explicit))
                        {
                            asin = Some(found);
                            asin_explicit = explicit_asin;
                        }
                    }
                }
                "meta" => {
                    if child.attribute("name") == Some("cover")
                        && let Some(c) = child.attribute("content")
                    {
                        meta_cover_id = Some(c.to_owned());
                    }
                }
                _ => {}
            }
        }
    }

    let mut cover_href: Option<String> = None;
    let mut id_href: Option<String> = None;
    if let Some(manifest) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "manifest")
    {
        for item in manifest
            .children()
            .filter(|n| n.tag_name().name() == "item")
        {
            let Some(href) = item.attribute("href") else {
                continue;
            };
            if item
                .attribute("properties")
                .is_some_and(|p| p.split_whitespace().any(|tok| tok == "cover-image"))
            {
                cover_href = Some(href.to_owned());
                break;
            }
            if id_href.is_none()
                && let Some(cid) = meta_cover_id.as_deref()
                && item.attribute("id") == Some(cid)
            {
                id_href = Some(href.to_owned());
            }
        }
    }

    let cover_jpeg = cover_href.or(id_href).and_then(|href| {
        let clean_href = href.split(['#', '?']).next().unwrap_or(&href);
        let resolved = if clean_href.starts_with('/') {
            resolve_zip_relative("", clean_href)
        } else {
            resolve_zip_relative(&opf_path, clean_href)
        };
        read_zip_entry_bounded(&mut archive, &resolved, MAX_REMOTE_COVER_BYTES as u64)
            .and_then(normalize_cover_jpeg)
    });

    let author = (!authors.is_empty()).then(|| authors.join(", "));
    Some(RemoteBookMeta {
        title,
        author,
        asin,
        cover_jpeg,
        ..Default::default()
    })
}
