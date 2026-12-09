use super::{
    reflow_layout::build_visual_lines,
    reflow_stream::extract_positioned_items_from_pdf_stream,
    reflow_types::{
        PdfExtractedFigure, PdfPageLayout, PdfPlacedImage, parse_page_resources_fonts_and_xobjects,
    },
};
use crate::pdf_lowlevel::{
    PdfFileIndex, PdfObjectSource, PdfPageNodeInfo, apply_pdf_predictor_in_place,
    apply_rotation_dims, decode_flate_bytes, decode_pdf_stream, extract_pdf_int, find_subslice,
    has_pdf_name_value, jpeg_sof_components, parse_contents_refs_from_source,
    parse_first_indirect_ref, pdf_dict_get, read_stream_range_into, resolve_pdf_value_cow,
    rfind_subslice,
};
use image::RgbImage;
use kt_media::images::{decode_cover_to_rgb, encode_opaque_jpeg_rgb, is_baseline_jpeg};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    fs::File,
    io::Cursor,
};

fn parse_pdf_image_colorspace_components(
    dict: &str,
    index: &PdfFileIndex,
    file: &mut Option<&mut File>,
) -> Option<usize> {
    let cs_raw = pdf_dict_get(dict, "/ColorSpace")?;
    let mut reader = index.reader(file.as_deref_mut());
    let cs = resolve_pdf_value_cow(cs_raw, &mut reader);
    let trimmed = cs.trim();
    if trimmed.contains("/DeviceRGB") || trimmed == "/RGB" || trimmed.contains("/CalRGB") {
        return Some(3);
    }
    if trimmed.contains("/DeviceGray") || trimmed == "/G" || trimmed.contains("/CalGray") {
        return Some(1);
    }
    if trimmed.contains("/ICCBased")
        && let Some(icc_num) = parse_first_indirect_ref(trimmed)
        && let Some(icc_obj) = reader.get_object(icc_num)
        && let Some(n) = extract_pdf_int(&icc_obj.dict, "/N")
        && matches!(n, 1 | 3)
    {
        return Some(n as usize);
    }
    None
}

fn extract_page_figures(
    index: &PdfFileIndex,
    file: &mut Option<&mut File>,
    xobjects: &HashMap<String, u32>,
    placed: &[PdfPlacedImage],
    page_w: f64,
    page_h: f64,
    raw_buf: &mut Vec<u8>,
) -> Vec<PdfExtractedFigure> {
    if placed.is_empty() || xobjects.is_empty() {
        return Vec::new();
    }
    let page_area = (page_w * page_h).max(1.0);
    let mut figures: Vec<PdfExtractedFigure> = Vec::new();
    let mut seen: HashSet<(u32, i32)> = HashSet::new();

    for draw in placed {
        let w_pt = (draw.x1 - draw.x0).abs();
        let h_pt = (draw.y1 - draw.y0).abs();
        let area_ratio = (w_pt * h_pt) / page_area;
        // Skip tiny icons/rules (< 2% page area) and full-page scan backgrounds (> 65% page area).
        if w_pt < 36.0 || h_pt < 36.0 || !(0.02..=0.65).contains(&area_ratio) {
            continue;
        }
        let Some(&obj_num) = xobjects.get(&draw.xobj_name) else {
            continue;
        };
        let y_top = draw.y0.max(draw.y1);
        let y_bottom = draw.y0.min(draw.y1);
        if !seen.insert((obj_num, y_bottom.round() as i32)) {
            continue;
        }

        let Some(img_obj) = index.get_object_with_file(obj_num, file.as_deref_mut()) else {
            continue;
        };
        if !has_pdf_name_value(&img_obj.dict, "/Subtype", "/Image") {
            continue;
        }
        if pdf_dict_get(&img_obj.dict, "/ImageMask")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
        {
            continue;
        }
        let Some(w_i64) = extract_pdf_int(&img_obj.dict, "/Width") else {
            continue;
        };
        let Some(h_i64) = extract_pdf_int(&img_obj.dict, "/Height") else {
            continue;
        };
        if !(64..=8192).contains(&w_i64) || !(64..=8192).contains(&h_i64) {
            continue;
        }
        let w_px = w_i64 as u32;
        let h_px = h_i64 as u32;

        let Some((offset, len)) = img_obj.stream_range else {
            continue;
        };
        let Some(stream_bytes) = read_stream_range_into(
            index,
            file.as_deref_mut(),
            offset,
            len,
            16 * 1024 * 1024,
            raw_buf,
        ) else {
            continue;
        };
        let owned_stream = stream_bytes.to_vec();

        let filter_raw = pdf_dict_get(&img_obj.dict, "/Filter").unwrap_or("");
        let has_dct = filter_raw.contains("/DCTDecode") || filter_raw.contains("/DCT");
        let has_flate = filter_raw.contains("/FlateDecode")
            || filter_raw.contains("/Fl ")
            || filter_raw.ends_with("/Fl")
            || filter_raw.contains("/Fl]")
            || filter_raw.contains("/Fl/");

        let jpeg_opt: Option<(Vec<u8>, u32, u32)> = if has_dct {
            let candidate_cow: Cow<'_, [u8]> = if has_flate {
                match decode_flate_bytes(&owned_stream, 16 * 1024 * 1024) {
                    Some(v) if !v.is_empty() => Cow::Owned(v),
                    _ => continue,
                }
            } else {
                Cow::Borrowed(&owned_stream)
            };
            let candidate = candidate_cow.as_ref();
            let Some(soi) = find_subslice(candidate, &[0xFF, 0xD8]) else {
                continue;
            };
            let trimmed = if let Some(eoi) = rfind_subslice(&candidate[soi..], &[0xFF, 0xD9]) {
                &candidate[soi..soi + eoi + 2]
            } else {
                &candidate[soi..]
            };
            let comps = jpeg_sof_components(trimmed);
            if matches!(comps, Some(1 | 3))
                && is_baseline_jpeg(trimmed)
                && let Ok(reader) =
                    image::ImageReader::new(Cursor::new(trimmed)).with_guessed_format()
                && let Ok((dw, dh)) = reader.into_dimensions()
                && dw >= 64
                && dh >= 64
            {
                Some((trimmed.to_vec(), dw, dh))
            } else if let Ok(rgb) = decode_cover_to_rgb(trimmed)
                && let Ok(encoded) = encode_opaque_jpeg_rgb(&rgb, 88)
            {
                Some((encoded, rgb.width(), rgb.height()))
            } else {
                None
            }
        } else if has_flate || filter_raw.trim().is_empty() {
            let Some(comps) = parse_pdf_image_colorspace_components(&img_obj.dict, index, file)
            else {
                continue;
            };
            let bpc = extract_pdf_int(&img_obj.dict, "/BitsPerComponent")
                .unwrap_or(8)
                .clamp(1, 16) as usize;
            if !matches!(bpc, 1 | 8) || (bpc == 1 && comps != 1) {
                continue;
            }
            let mut decoded = if has_flate {
                let Some(v) = decode_flate_bytes(&owned_stream, 32 * 1024 * 1024) else {
                    continue;
                };
                v
            } else {
                owned_stream
            };
            if let Some(dp_raw) = pdf_dict_get(&img_obj.dict, "/DecodeParms") {
                let dp = {
                    let mut reader = index.reader(file.as_deref_mut());
                    resolve_pdf_value_cow(dp_raw, &mut reader).into_owned()
                };
                let predictor = extract_pdf_int(&dp, "/Predictor").unwrap_or(1) as u32;
                if predictor > 1 {
                    let p_colors = extract_pdf_int(&dp, "/Colors").unwrap_or(comps as i64) as usize;
                    let p_bpc =
                        extract_pdf_int(&dp, "/BitsPerComponent").unwrap_or(bpc as i64) as usize;
                    let p_cols = extract_pdf_int(&dp, "/Columns").unwrap_or(w_i64) as usize;
                    if apply_pdf_predictor_in_place(
                        &mut decoded,
                        predictor,
                        p_cols,
                        p_colors,
                        p_bpc,
                    )
                    .is_err()
                    {
                        continue;
                    }
                }
            }
            let invert_gray = pdf_dict_get(&img_obj.dict, "/Decode")
                .is_some_and(|d| d.trim().starts_with("[1") || d.trim().starts_with("[ 1"));
            let pixel_count = (w_px as usize).saturating_mul(h_px as usize);
            let rgb_bytes = if comps == 3 && bpc == 8 {
                let need = pixel_count.saturating_mul(3);
                if decoded.len() < need {
                    continue;
                }
                decoded.truncate(need);
                decoded
            } else if comps == 1 && bpc == 8 {
                if decoded.len() < pixel_count {
                    continue;
                }
                let mut rgb = Vec::with_capacity(pixel_count * 3);
                for &g in &decoded[..pixel_count] {
                    let v = if invert_gray { 255 - g } else { g };
                    rgb.extend_from_slice(&[v, v, v]);
                }
                rgb
            } else {
                let row_bytes = (w_px as usize).div_ceil(8);
                if decoded.len() < row_bytes.saturating_mul(h_px as usize) {
                    continue;
                }
                let mut rgb = Vec::with_capacity(pixel_count * 3);
                for row in 0..h_px as usize {
                    let row_slice = &decoded[row * row_bytes..(row + 1) * row_bytes];
                    for x in 0..w_px as usize {
                        let bit = (row_slice[x / 8] >> (7 - (x % 8))) & 1;
                        let is_white = if invert_gray { bit == 0 } else { bit != 0 };
                        let v = if is_white { 255u8 } else { 0u8 };
                        rgb.extend_from_slice(&[v, v, v]);
                    }
                }
                rgb
            };
            if let Some(rgb_img) = RgbImage::from_raw(w_px, h_px, rgb_bytes)
                && let Ok(encoded) = encode_opaque_jpeg_rgb(&rgb_img, 88)
            {
                Some((encoded, w_px, h_px))
            } else {
                None
            }
        } else {
            None
        };

        if let Some((jpeg_bytes, _width_px, _height_px)) = jpeg_opt {
            figures.push(PdfExtractedFigure {
                y_top,
                y_bottom,
                jpeg_bytes,
            });
        }
    }

    figures.sort_by(|a, b| b.y_top.total_cmp(&a.y_top));
    figures
}

pub(super) fn extract_single_page_layout(
    index: &PdfFileIndex,
    node: &PdfPageNodeInfo,
    mut file: Option<&mut File>,
    raw_buf: &mut Vec<u8>,
) -> PdfPageLayout {
    let raw_w = (node.page_box[2] - node.page_box[0]).abs().max(1.0);
    let raw_h = (node.page_box[3] - node.page_box[1]).abs().max(1.0);
    let (width_pt, height_pt) = apply_rotation_dims(raw_w, raw_h, node.rotation);

    let (content_refs, font_styles, xobjects) = {
        let mut reader = index.reader(file.as_deref_mut());
        let Some(page_obj) = reader.get_object(node.obj_num) else {
            return PdfPageLayout {
                height_pt,
                ..Default::default()
            };
        };
        let crefs = parse_contents_refs_from_source(&page_obj.dict, &mut reader);
        let (fonts, xobjs) = parse_page_resources_fonts_and_xobjects(
            &mut reader,
            &page_obj.dict,
            node.resources_raw.as_deref(),
        );
        (crefs, fonts, xobjs)
    };

    // Concatenate decoded page content streams (PDF ISO 32000-1 §7.7.3.3 treats `/Contents` array
    // as one logical byte stream separated by whitespace).
    const MAX_COMBINED_STREAM: usize = 16 * 1024 * 1024;
    let mut combined: Vec<u8> = Vec::new();
    for cref in content_refs {
        if combined.len() >= MAX_COMBINED_STREAM {
            break;
        }
        if let Some(stream_obj) = index.get_object_with_file(cref, file.as_deref_mut())
            && let Some((offset, len)) = stream_obj.stream_range
            && let Some(stream_bytes) = read_stream_range_into(
                index,
                file.as_deref_mut(),
                offset,
                len,
                MAX_COMBINED_STREAM,
                raw_buf,
            )
        {
            let decoded = decode_pdf_stream(&stream_obj.dict, stream_bytes);
            if !combined.is_empty() {
                combined.push(b'\n');
            }
            let avail = MAX_COMBINED_STREAM.saturating_sub(combined.len());
            let take = decoded.len().min(avail);
            combined.extend_from_slice(&decoded[..take]);
        }
    }

    if combined.is_empty() {
        return PdfPageLayout {
            height_pt,
            ..Default::default()
        };
    }

    let (spans, placed_images) = extract_positioned_items_from_pdf_stream(
        &combined,
        node.page_box,
        node.rotation,
        &font_styles,
    );
    let lines = build_visual_lines(spans, width_pt, height_pt);
    let figures = extract_page_figures(
        index,
        &mut file,
        &xobjects,
        &placed_images,
        width_pt,
        height_pt,
        raw_buf,
    );

    PdfPageLayout {
        height_pt,
        lines,
        figures,
    }
}
