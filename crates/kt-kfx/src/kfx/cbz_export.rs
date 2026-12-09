use super::{EntityPayload, KfxBookMetadata, KfxContainer, SID_RAW_MEDIA, detect_image_ext};
use anyhow::{Context, Result, bail};
use kt_core::comic_info::{ComicInfoSpec, build_comic_info_xml as render_comic_info_xml};
use kt_ion::IonValue;
use std::{
    borrow::Cow,
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
};

#[derive(Clone, Debug)]
pub struct ExtractedKfxComic {
    pub pages: usize,
    pub meta: KfxBookMetadata,
}

fn collect_resource_sids_from_ion(val: &IonValue, out: &mut Vec<u32>) {
    match val {
        IonValue::Struct(fields) => {
            // Skip `$439` Guided View zoom_target overlays (they repeat the page image resource)
            let is_zoom_target = fields
                .iter()
                .any(|(k, v)| *k == 159 && v.as_symbol() == Some(439));
            if is_zoom_target {
                return;
            }
            // Image leaf node (`$159: $271` image with `$175` resource_name)
            let is_image = fields
                .iter()
                .any(|(k, v)| *k == 159 && v.as_symbol() == Some(271));
            if is_image {
                if let Some(sid) = fields
                    .iter()
                    .find(|(k, _)| *k == 175)
                    .and_then(|(_, v)| v.as_symbol())
                {
                    out.push(sid);
                }
                return;
            }
            for (k, v) in fields {
                // Skip `$214` thumbnail links
                if *k == 214 {
                    continue;
                }
                collect_resource_sids_from_ion(v, out);
            }
        }
        IonValue::List(items) => {
            for item in items {
                collect_resource_sids_from_ion(item, out);
            }
        }
        IonValue::Annotated(_, inner) => collect_resource_sids_from_ion(inner, out),
        _ => {}
    }
}

fn build_comic_info_xml(meta: &KfxBookMetadata, page_count: usize) -> String {
    let writer = meta.authors.join("; ");
    let year = meta
        .pub_date
        .trim()
        .get(..4)
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u32>().ok());
    let tags = (!meta.tags.is_empty()).then(|| meta.tags.join(", "));
    let manga = meta
        .direction
        .eq_ignore_ascii_case("rtl")
        .then_some("YesAndRightToLeft");
    render_comic_info_xml(&ComicInfoSpec {
        include_xsd_ns: false,
        title: &meta.title,
        series: &meta.series,
        number: &meta.series_index,
        volume: None,
        writer: &writer,
        summary: &meta.description,
        publisher: &meta.publisher,
        year,
        month: None,
        day: None,
        language_iso: &meta.language,
        genres: None,
        tags,
        manga,
        gtin: None,
        notes: None,
        page_count: Some(page_count),
        front_cover_page0: false,
    })
}

fn ion_to_u32(val: &IonValue) -> Option<u32> {
    match val {
        IonValue::Int(n) => u32::try_from(*n).ok(),
        IonValue::Decimal { coeff, exp } => {
            if *coeff < 0 {
                return None;
            }
            if *exp == 0 {
                u32::try_from(*coeff).ok()
            } else if *exp > 0 {
                let mult = 10i128.checked_pow(*exp as u32)?;
                u32::try_from(coeff.checked_mul(mult)?).ok()
            } else {
                let div = 10i128.checked_pow((-*exp) as u32)?;
                u32::try_from(*coeff / div).ok()
            }
        }
        IonValue::Annotated(_, inner) => ion_to_u32(inner),
        _ => None,
    }
}

fn reconstruct_hdv_tiled_image(
    container: &KfxContainer,
    hd_res: &IonValue,
) -> Result<Option<(&'static str, Vec<u8>)>> {
    let Some(rows) = hd_res.field(636).and_then(IonValue::as_list) else {
        return Ok(None);
    };
    let Some(full_w) = hd_res.field(422).and_then(ion_to_u32) else {
        return Ok(None);
    };
    let Some(full_h) = hd_res.field(423).and_then(ion_to_u32) else {
        return Ok(None);
    };
    let Some(tile_w) = hd_res.field(637).and_then(ion_to_u32) else {
        return Ok(None);
    };
    let Some(tile_h) = hd_res.field(638).and_then(ion_to_u32) else {
        return Ok(None);
    };
    if full_w == 0 || full_h == 0 || tile_w == 0 || tile_h == 0 {
        return Ok(None);
    }
    if u64::from(full_w) * u64::from(full_h) > 120_000_000 {
        bail!("KFX HDV image dimensions ({full_w}x{full_h}) exceed safety limit.");
    }
    let padding = hd_res.field(797).and_then(ion_to_u32).unwrap_or(0);

    // Decode all tiles first so a missing/corrupt tile cleanly falls back to SD rather than
    // silently leaving white rectangular holes, and preserve L8 grayscale when every tile is L8.
    let mut decoded_tiles: Vec<(u32, u32, u32, u32, image::DynamicImage)> = Vec::new();
    let mut all_luma = true;
    for (ty, row_val) in rows.iter().enumerate() {
        let Some(cols) = row_val.as_list() else {
            return Ok(None);
        };
        let dst_y = (ty as u32).saturating_mul(tile_h);
        if dst_y >= full_h {
            continue;
        }
        let top_pad = if ty == 0 { 0 } else { padding };
        for (tx, loc_val) in cols.iter().enumerate() {
            let dst_x = (tx as u32).saturating_mul(tile_w);
            if dst_x >= full_w {
                continue;
            }
            let Some(loc) = loc_val.as_str() else {
                return Ok(None);
            };
            let Some(raw_sid) = container.symtab.lookup(loc) else {
                return Ok(None);
            };
            let Some(raw_bytes) = container.entity_raw(SID_RAW_MEDIA, raw_sid) else {
                return Ok(None);
            };
            let tile_img = image::load_from_memory(raw_bytes)
                .with_context(|| format!("Failed to decode KFX HDV tile {loc}"))?;
            if !matches!(tile_img, image::DynamicImage::ImageLuma8(_)) {
                all_luma = false;
            }
            let left_pad = if tx == 0 { 0 } else { padding };
            decoded_tiles.push((dst_x, dst_y, left_pad, top_pad, tile_img));
        }
    }
    if decoded_tiles.is_empty() {
        return Ok(None);
    }

    if all_luma {
        let mut canvas = vec![255u8; (full_w as usize) * (full_h as usize)];
        let full_stride = full_w as usize;
        for (dst_x, dst_y, left_pad, top_pad, tile_img) in decoded_tiles {
            let gray = tile_img.into_luma8();
            let copy_w = tile_w
                .min(full_w - dst_x)
                .min(gray.width().saturating_sub(left_pad)) as usize;
            let copy_h = tile_h
                .min(full_h - dst_y)
                .min(gray.height().saturating_sub(top_pad)) as usize;
            let src_stride = gray.width() as usize;
            let src_raw = gray.as_raw();
            for y in 0..copy_h {
                let s_off = (top_pad as usize + y) * src_stride + left_pad as usize;
                let d_off = (dst_y as usize + y) * full_stride + dst_x as usize;
                canvas[d_off..d_off + copy_w].copy_from_slice(&src_raw[s_off..s_off + copy_w]);
            }
        }
        let jpg = kt_media::images::encode_opaque_jpeg_luma(&canvas, full_w, full_h, 95)?;
        Ok(Some(("jpg", jpg)))
    } else {
        let mut canvas = image::RgbImage::from_pixel(full_w, full_h, image::Rgb([255, 255, 255]));
        let full_stride = (full_w as usize) * 3;
        let dst_raw = canvas.as_mut();
        for (dst_x, dst_y, left_pad, top_pad, tile_img) in decoded_tiles {
            let tile_rgb = tile_img.into_rgb8();
            let copy_w = tile_w
                .min(full_w - dst_x)
                .min(tile_rgb.width().saturating_sub(left_pad)) as usize;
            let copy_h = tile_h
                .min(full_h - dst_y)
                .min(tile_rgb.height().saturating_sub(top_pad)) as usize;
            let src_stride = (tile_rgb.width() as usize) * 3;
            let src_raw = tile_rgb.as_raw();
            let row_bytes = copy_w * 3;
            for y in 0..copy_h {
                let s_off = (top_pad as usize + y) * src_stride + (left_pad as usize) * 3;
                let d_off = (dst_y as usize + y) * full_stride + (dst_x as usize) * 3;
                dst_raw[d_off..d_off + row_bytes]
                    .copy_from_slice(&src_raw[s_off..s_off + row_bytes]);
            }
        }
        let jpg = kt_media::images::encode_opaque_jpeg_rgb(&canvas, 95)?;
        Ok(Some(("jpg", jpg)))
    }
}

/// Extract all full-resolution pages in reading order (reconstructing HDV `$636` tiles when
/// present) + `ComicInfo.xml` from a DRM-free fixed-layout comic `.kfx` into a `.cbz` archive.
pub fn extract_kfx_comic_to_cbz(kfx_bytes: &[u8], out_cbz: &Path) -> Result<ExtractedKfxComic> {
    let container = KfxContainer::deserialize(kfx_bytes)?;
    let meta = container.extract_metadata();
    if !meta.is_comic {
        bail!("This KFX book is reflowable text, not a fixed-layout comic.");
    }

    // Walk primary reading order (`$538` -> `$169` -> first order `$170` sections -> `$260` -> `$259`)
    let mut section_sids: Vec<u32> = Vec::new();
    if let Some(doc_data) = container.root_ion(538).or_else(|| container.root_ion(258))
        && let Some(orders) = doc_data.field(169).and_then(IonValue::as_list)
        && let Some(first_order) = orders.first()
        && let Some(secs) = first_order.field(170).and_then(IonValue::as_list)
    {
        for s in secs {
            if let Some(sid) = s.as_symbol() {
                section_sids.push(sid);
            }
        }
    }

    // Dedup ONLY within each section/storyline (not globally across the book!) so repeated blank
    // spacer pages sharing a resource SID never get dropped and shift double-page spread alignment.
    let mut page_res_sids: Vec<u32> = Vec::new();

    for sec_sid in section_sids {
        let Some(sec) = container.entity_ion(260, sec_sid) else {
            continue;
        };
        let mut story_sids: Vec<u32> = Vec::new();
        if let Some(pts) = sec.field(141).and_then(IonValue::as_list) {
            for pt in pts {
                if let Some(story_sid) = pt.field(176).and_then(IonValue::as_symbol)
                    && !story_sids.contains(&story_sid)
                {
                    story_sids.push(story_sid);
                }
            }
        }
        let mut seen_in_sec: rustc_hash::FxHashSet<u32> = rustc_hash::FxHashSet::default();
        for story_sid in story_sids {
            if let Some(story) = container.entity_ion(259, story_sid) {
                let mut found = Vec::new();
                collect_resource_sids_from_ion(story, &mut found);
                for rsid in found {
                    if seen_in_sec.insert(rsid) {
                        page_res_sids.push(rsid);
                    }
                }
            }
        }
    }

    // Fallback for third-party fixed-layout KFX structures: scan `$259` storylines in order
    if page_res_sids.is_empty() {
        for entity in &container.entities {
            if entity.ftype == 259
                && let EntityPayload::Ion(ref story) = entity.payload
            {
                let mut found = Vec::new();
                collect_resource_sids_from_ion(story, &mut found);
                let mut seen_in_story: rustc_hash::FxHashSet<u32> =
                    rustc_hash::FxHashSet::default();
                for rsid in found {
                    if seen_in_story.insert(rsid) {
                        page_res_sids.push(rsid);
                    }
                }
            }
        }
    }

    if page_res_sids.is_empty() {
        bail!("Couldn't find any comic pages inside this KFX file.");
    }

    if let Some(parent) = out_cbz.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_path = out_cbz.with_extension("cbz.tmp");
    let file = File::create(&tmp_path)
        .with_context(|| format!("Couldn't create {}", tmp_path.display()))?;
    let mut zip =
        zip::ZipWriter::new(BufWriter::with_capacity(1024 * 1024, file)).set_auto_large_file();
    let store_opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);

    let mut extracted_count = 0usize;
    for rsid in page_res_sids {
        let Some(res) = container.entity_ion(164, rsid) else {
            continue;
        };
        // Prefer direct `$636` tiled image or the highest-resolution `$635` HDV variant;
        // otherwise extract lossless raw `$165` media directly without copying.
        let mut page_img: Option<(&'static str, Cow<'_, [u8]>)> = None;
        if res.field(636).is_some()
            && let Ok(Some((ext, bytes))) = reconstruct_hdv_tiled_image(&container, res)
        {
            page_img = Some((ext, Cow::Owned(bytes)));
        }
        if page_img.is_none()
            && let Some(variants) = res.field(635).and_then(IonValue::as_list)
        {
            let mut hd_candidates: Vec<(u64, &IonValue)> = variants
                .iter()
                .filter_map(|v| v.as_symbol().and_then(|sid| container.entity_ion(164, sid)))
                .map(|hd_res| {
                    let w = u64::from(hd_res.field(422).and_then(ion_to_u32).unwrap_or(0));
                    let h = u64::from(hd_res.field(423).and_then(ion_to_u32).unwrap_or(0));
                    (w.saturating_mul(h), hd_res)
                })
                .collect();
            hd_candidates.sort_by_key(|b| std::cmp::Reverse(b.0));
            for (_, hd_res) in hd_candidates {
                if let Ok(Some((ext, bytes))) = reconstruct_hdv_tiled_image(&container, hd_res) {
                    page_img = Some((ext, Cow::Owned(bytes)));
                    break;
                }
            }
        }
        if page_img.is_none()
            && let Some(loc) = res.field(165).and_then(IonValue::as_str)
            && let Some(raw_sid) = container.symtab.lookup(loc)
            && let Some(raw) = container.entity_raw(SID_RAW_MEDIA, raw_sid)
        {
            let ext = detect_image_ext(raw, res.field(161).and_then(IonValue::as_symbol));
            page_img = Some((ext, Cow::Borrowed(raw)));
        }
        if let Some((ext, bytes)) = page_img {
            extracted_count += 1;
            let entry_name = format!("{extracted_count:04}.{ext}");
            zip.start_file(entry_name, store_opts)?;
            zip.write_all(&bytes)?;
        }
    }

    if extracted_count == 0 {
        drop(zip);
        let _ = fs::remove_file(&tmp_path);
        bail!("Couldn't extract any readable comic pages from this KFX file.");
    }

    let ci_xml = build_comic_info_xml(&meta, extracted_count);
    let deflate_opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("ComicInfo.xml", deflate_opts)?;
    zip.write_all(ci_xml.as_bytes())?;
    zip.finish()?;

    kt_core::fs_util::replace_file(&tmp_path, out_cbz)?;
    Ok(ExtractedKfxComic {
        pages: extracted_count,
        meta,
    })
}
