use super::{
    content::ContentExecCtx,
    types::{BaseColorSpace, DrawnImage, IndexedPaletteSource, Matrix, PdfColorSpace, PdfRect},
};
use crate::pdf_lowlevel::{
    PdfDictIter, PdfFilterKind, PdfFilterSpec, PdfObjectSource, PdfParsedObject, extract_pdf_int,
    parse_exact_indirect_ref, parse_filters_for_dict, parse_filters_from_parts,
    parse_pdf_raw_string_bytes, resolve_pdf_int_from_raw, resolve_pdf_value_cow,
    split_pdf_array_elements,
};

pub(super) fn build_drawn_image(
    xobj: &PdfParsedObject,
    ctm: Matrix,
    ctx: &mut ContentExecCtx<'_, '_, '_>,
) -> Option<DrawnImage> {
    if !ctm.is_finite() {
        return None;
    }
    let dict = &xobj.dict;
    let mut width_raw: Option<&str> = None;
    let mut height_raw: Option<&str> = None;
    let mut image_mask_raw: Option<&str> = None;
    let mut filter_raw: Option<&str> = None;
    let mut decode_parms_raw: Option<&str> = None;
    let mut bpc_raw: Option<&str> = None;
    let mut color_space_raw: Option<&str> = None;
    let mut smask_raw: Option<&str> = None;
    let mut mask_raw: Option<&str> = None;
    let mut decode_raw: Option<&str> = None;

    for (k, v) in PdfDictIter::new(dict) {
        match k {
            "/Width" => width_raw = Some(v),
            "/Height" => height_raw = Some(v),
            "/ImageMask" => image_mask_raw = Some(v),
            "/Filter" => filter_raw = Some(v),
            "/DecodeParms" => decode_parms_raw = Some(v),
            "/BitsPerComponent" => bpc_raw = Some(v),
            "/ColorSpace" => color_space_raw = Some(v),
            "/SMask" => smask_raw = Some(v),
            "/Mask" => mask_raw = Some(v),
            "/Decode" => decode_raw = Some(v),
            _ => {}
        }
    }

    let width = width_raw
        .and_then(|r| resolve_pdf_int_from_raw(r, ctx.src))
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let height = height_raw
        .and_then(|r| resolve_pdf_int_from_raw(r, ctx.src))
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let is_image_mask = image_mask_raw
        .map(|v| resolve_pdf_value_cow(v, ctx.src) == "true")
        .unwrap_or(false);
    let filters = parse_filters_from_parts(filter_raw, decode_parms_raw, ctx.src);
    let is_one_bit_filter = filters.iter().any(|f| f.kind == PdfFilterKind::OneBitCodec);
    let bpc = bpc_raw
        .and_then(|r| resolve_pdf_int_from_raw(r, ctx.src))
        .and_then(|v| u8::try_from(v).ok())
        .unwrap_or(if is_image_mask || is_one_bit_filter {
            1
        } else {
            8
        });
    let color_space =
        parse_image_color_space_from_raw(color_space_raw, is_image_mask, &filters, ctx.src);
    let has_smask = smask_raw.is_some_and(|v| v != "null");
    let has_mask = mask_raw.is_some_and(|v| v != "null");
    let has_custom_decode = has_non_default_decode_from_raw(decode_raw, &color_space, bpc, ctx.src);

    let p0 = ctm.apply(0.0, 0.0);
    let p1 = ctm.apply(1.0, 0.0);
    let p2 = ctm.apply(0.0, 1.0);
    let p3 = ctm.apply(1.0, 1.0);
    let unclipped_rect = PdfRect {
        x0: p0.0.min(p1.0).min(p2.0).min(p3.0),
        y0: p0.1.min(p1.1).min(p2.1).min(p3.1),
        x1: p0.0.max(p1.0).max(p2.0).max(p3.0),
        y1: p0.1.max(p1.1).max(p2.1).max(p3.1),
    };
    let clipped_rect = unclipped_rect.clip_to(ctx.page_box);
    let page_area = ctx.page_box.area();
    let effective_area = clipped_rect.area().min(ctm.det_abs());
    let coverage = if page_area > 1.0 {
        (effective_area / page_area).clamp(0.0, 1.0)
    } else {
        0.0
    };

    Some(DrawnImage {
        width,
        height,
        bpc,
        color_space,
        filters,
        has_smask,
        has_mask,
        is_image_mask,
        has_custom_decode,
        stream_range: xobj.stream_range,
        unclipped_rect,
        clipped_rect,
        coverage,
        axis_orient: ctm.axis_orientation(),
    })
}

fn parse_image_color_space_from_raw(
    raw_opt: Option<&str>,
    is_image_mask: bool,
    filters: &[PdfFilterSpec],
    src: &mut impl PdfObjectSource,
) -> PdfColorSpace {
    if is_image_mask {
        return PdfColorSpace::DeviceGray;
    }
    let Some(raw) = raw_opt else {
        if filters
            .last()
            .is_some_and(|f| f.kind == PdfFilterKind::DctDecode)
        {
            return PdfColorSpace::DeviceRgb;
        }
        return PdfColorSpace::Other { is_color: false };
    };
    let resolved = resolve_pdf_value_cow(raw, src);
    let trimmed = resolved.trim();
    match trimmed {
        "/DeviceGray" | "/G" => PdfColorSpace::DeviceGray,
        "/DeviceRGB" | "/RGB" => PdfColorSpace::DeviceRgb,
        "/DeviceCMYK" | "/CMYK" => PdfColorSpace::DeviceCmyk,
        _ if trimmed.starts_with('[') => parse_color_space_array(trimmed, src),
        _ => PdfColorSpace::Other { is_color: false },
    }
}

fn parse_color_space_array(arr_str: &str, src: &mut impl PdfObjectSource) -> PdfColorSpace {
    let elems = split_pdf_array_elements(arr_str);
    let Some(first) = elems.first().copied() else {
        return PdfColorSpace::Other { is_color: false };
    };
    match first {
        "/DeviceGray" | "/G" => PdfColorSpace::DeviceGray,
        "/DeviceRGB" | "/RGB" => PdfColorSpace::DeviceRgb,
        "/DeviceCMYK" | "/CMYK" => PdfColorSpace::DeviceCmyk,
        "/CalGray" => PdfColorSpace::Other { is_color: false },
        "/CalRGB" | "/Lab" | "/DeviceN" | "/Separation" => PdfColorSpace::Other { is_color: true },
        "/ICCBased" => {
            let is_color = elems
                .get(1)
                .and_then(|s| parse_exact_indirect_ref(s))
                .and_then(|num| src.get_object(num))
                .and_then(|obj| extract_pdf_int(&obj.dict, "/N"))
                .map(|n| n >= 3)
                .unwrap_or(true);
            PdfColorSpace::Other { is_color }
        }
        "/Indexed" | "/I" => {
            if elems.len() < 4 {
                return PdfColorSpace::Other { is_color: false };
            }
            let base_resolved = resolve_pdf_value_cow(elems[1], src);
            let base_trimmed = base_resolved.trim();
            let base = match base_trimmed {
                "/DeviceGray" | "/G" => BaseColorSpace::Gray,
                "/DeviceRGB" | "/RGB" => BaseColorSpace::Rgb,
                "/DeviceCMYK" | "/CMYK" => BaseColorSpace::Cmyk,
                _ => {
                    let is_color = if base_trimmed.starts_with('[') {
                        parse_color_space_array(base_trimmed, src).is_color()
                    } else {
                        false
                    };
                    return PdfColorSpace::Other { is_color };
                }
            };
            let Some(hival) = resolve_pdf_value_cow(elems[2], src)
                .trim()
                .parse::<u8>()
                .ok()
            else {
                return PdfColorSpace::Other {
                    is_color: base != BaseColorSpace::Gray,
                };
            };
            let lookup_raw = elems[3].trim();
            let lookup = if let Some(obj_num) = parse_exact_indirect_ref(lookup_raw) {
                if let Some(obj) = src.get_object(obj_num) {
                    if let Some(range) = obj.stream_range {
                        IndexedPaletteSource::Stream {
                            range,
                            filters: parse_filters_for_dict(&obj.dict, src),
                        }
                    } else if let Some(bytes) = parse_pdf_raw_string_bytes(&obj.dict) {
                        IndexedPaletteSource::Inline(bytes)
                    } else {
                        return PdfColorSpace::Other {
                            is_color: base != BaseColorSpace::Gray,
                        };
                    }
                } else {
                    return PdfColorSpace::Other {
                        is_color: base != BaseColorSpace::Gray,
                    };
                }
            } else if let Some(bytes) = parse_pdf_raw_string_bytes(lookup_raw) {
                IndexedPaletteSource::Inline(bytes)
            } else {
                return PdfColorSpace::Other {
                    is_color: base != BaseColorSpace::Gray,
                };
            };
            PdfColorSpace::Indexed {
                base,
                hival,
                lookup,
            }
        }
        _ => PdfColorSpace::Other { is_color: false },
    }
}

fn has_non_default_decode_from_raw(
    raw_opt: Option<&str>,
    cs: &PdfColorSpace,
    bpc: u8,
    src: &mut impl PdfObjectSource,
) -> bool {
    let Some(raw) = raw_opt else {
        return false;
    };
    let resolved = resolve_pdf_value_cow(raw, src);
    let Some(inner) = resolved.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return true;
    };
    let (expected_buf, expected_len): ([f64; 8], usize) = match cs {
        PdfColorSpace::DeviceGray => ([0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], 2),
        PdfColorSpace::DeviceRgb => ([0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0], 6),
        PdfColorSpace::DeviceCmyk => ([0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0], 8),
        PdfColorSpace::Indexed { .. } => {
            let max_idx = if bpc >= 8 {
                255.0
            } else {
                ((1u32 << bpc) - 1) as f64
            };
            ([0.0, max_idx, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], 2)
        }
        PdfColorSpace::Other { .. } => return true,
    };
    let expected = &expected_buf[..expected_len];
    let mut count = 0usize;
    for t in inner.split_whitespace() {
        if let Ok(v) = t.parse::<f64>() {
            if count >= expected.len() || (v - expected[count]).abs() > 1e-4 {
                return true;
            }
            count += 1;
        }
    }
    count != expected.len()
}
