use super::{
    MAX_CONTENT_STREAM_BYTES, MAX_FORM_DEPTH, MAX_GSTATE_DEPTH,
    content_util::{
        count_pdf_array_text_chars, count_pdf_hex_chars, count_pdf_literal_chars, parse_pdf_matrix,
        union_rect_area,
    },
    image_meta::build_drawn_image,
    types::{ComicIndexSource, IndexedComicPage, Matrix, PageNodeEntry, PdfRect},
};
use crate::pdf_lowlevel::{
    PdfDictIter, PdfObjectSource, has_pdf_name_value, is_pdf_whitespace, is_pdf_ws_or_delim,
    parse_contents_refs_from_source, parse_exact_indirect_ref, parse_filters_for_dict,
    pdf_dict_get, resolve_pdf_value_cow, scan_pdf_dict_end, skip_pdf_inline_image,
    unescape_pdf_name,
};
use std::collections::{HashMap, HashSet};

pub(super) struct ContentExecCtx<'a, 'b, 'c> {
    pub(super) src: &'a mut ComicIndexSource<'b, 'c>,
    pub(super) page_box: PdfRect,
    pub(super) result: &'a mut IndexedComicPage,
    pub(super) active_forms: &'a mut HashSet<u32>,
}

#[derive(Clone, Copy, Debug)]
enum CsToken<'a> {
    Num(f64),
    Name(&'a [u8]),
    TextChars(usize),
}

fn resolve_xobject_map(
    resources_raw: Option<&str>,
    src: &mut impl PdfObjectSource,
) -> HashMap<String, u32> {
    let mut map = HashMap::new();
    let Some(raw) = resources_raw else {
        return map;
    };
    let res_dict = resolve_pdf_value_cow(raw, src);
    let Some(xobj_raw) = pdf_dict_get(&res_dict, "/XObject") else {
        return map;
    };
    let xobj_dict = resolve_pdf_value_cow(xobj_raw, src);
    for (name, val) in PdfDictIter::new(&xobj_dict) {
        if let Some(obj_num) = parse_exact_indirect_ref(val) {
            map.insert(unescape_pdf_name(name), obj_num);
        }
    }
    map
}

fn lookup_xobject_name(xobjects: &HashMap<String, u32>, raw_name: &[u8]) -> Option<u32> {
    if !raw_name.contains(&b'#')
        && let Ok(s) = std::str::from_utf8(raw_name)
    {
        return xobjects.get(s).copied();
    }
    let unescaped = unescape_pdf_name(&String::from_utf8_lossy(raw_name));
    xobjects.get(&unescaped).copied()
}

pub(super) fn analyze_page_node(
    node: &PageNodeEntry,
    src: &mut ComicIndexSource<'_, '_>,
) -> IndexedComicPage {
    let mut result = IndexedComicPage {
        page_box: node.page_box,
        rotation: node.rotation,
        drawn_images: Vec::new(),
        total_image_coverage: 0.0,
        visible_text_chars: 0,
        ocr_text_chars: 0,
        vector_paint_ops: 0,
        has_inline_image: false,
    };

    let Some(page_obj) = src.get_object(node.obj_num) else {
        return result;
    };
    let content_refs = parse_contents_refs_from_source(&page_obj.dict, src);
    if content_refs.is_empty() {
        return result;
    }

    let xobjects = resolve_xobject_map(node.resources_raw.as_deref(), src);
    let mut combined = Vec::new();
    for cref in content_refs {
        let Some(stream_obj) = src.get_object(cref) else {
            continue;
        };
        let Some(range) = stream_obj.stream_range else {
            continue;
        };
        let filters = parse_filters_for_dict(&stream_obj.dict, src);
        if let Ok(decoded) =
            src.decode_stream_with_filters(range, &filters, MAX_CONTENT_STREAM_BYTES)
        {
            if !combined.is_empty() {
                combined.push(b'\n');
            }
            if combined.len().saturating_add(decoded.len()) <= MAX_CONTENT_STREAM_BYTES {
                combined.extend_from_slice(&decoded);
            }
        }
    }

    if !combined.is_empty() {
        let mut active_forms = HashSet::new();
        let mut ctx = ContentExecCtx {
            src,
            page_box: node.page_box,
            result: &mut result,
            active_forms: &mut active_forms,
        };
        execute_content_stream(&combined, Matrix::IDENTITY, 0, &xobjects, 0, &mut ctx);
    }

    let rects: Vec<PdfRect> = result
        .drawn_images
        .iter()
        .map(|img| img.clipped_rect)
        .filter(|r| r.area() > 0.0)
        .collect();
    let page_area = node.page_box.area();
    if page_area > 1.0 && !rects.is_empty() {
        result.total_image_coverage = (union_rect_area(&rects) / page_area).clamp(0.0, 1.0);
    }

    result
}

fn execute_content_stream(
    stream: &[u8],
    initial_ctm: Matrix,
    initial_tr: i32,
    xobjects: &HashMap<String, u32>,
    form_depth: usize,
    ctx: &mut ContentExecCtx<'_, '_, '_>,
) {
    let mut ctm = initial_ctm;
    let mut text_render_mode = initial_tr;
    let mut gstate_stack: Vec<(Matrix, i32)> = Vec::new();
    let mut in_text = false;
    let mut operands: Vec<CsToken<'_>> = Vec::new();
    let mut text_scratch: Vec<u8> = Vec::new();

    let mut i = 0usize;
    while i < stream.len() {
        let b = stream[i];
        if is_pdf_whitespace(b) {
            i += 1;
            continue;
        }
        if b == b'%' {
            while i < stream.len() && stream[i] != b'\n' && stream[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if b == b'(' {
            let (chars, next) = count_pdf_literal_chars(stream, i, &mut text_scratch);
            operands.push(CsToken::TextChars(chars));
            i = next;
            continue;
        }
        if b == b'<' {
            if stream.get(i + 1) == Some(&b'<') {
                i = scan_pdf_dict_end(stream, i).unwrap_or(stream.len());
                continue;
            }
            let (chars, next) = count_pdf_hex_chars(stream, i, &mut text_scratch);
            operands.push(CsToken::TextChars(chars));
            i = next;
            continue;
        }
        if b == b'[' {
            let (chars, next) = count_pdf_array_text_chars(stream, i, &mut text_scratch);
            operands.push(CsToken::TextChars(chars));
            i = next;
            continue;
        }
        if b == b'/' {
            let start = i;
            i += 1;
            while i < stream.len() && !is_pdf_ws_or_delim(stream[i]) {
                i += 1;
            }
            operands.push(CsToken::Name(&stream[start..i]));
            continue;
        }
        if b == b'-' || b == b'+' || b == b'.' || b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < stream.len() && !is_pdf_ws_or_delim(stream[i]) {
                i += 1;
            }
            if let Ok(s) = std::str::from_utf8(&stream[start..i])
                && let Ok(n) = s.parse::<f64>()
                && n.is_finite()
            {
                operands.push(CsToken::Num(n));
            }
            continue;
        }
        if b.is_ascii_alphabetic() || matches!(b, b'\'' | b'"' | b'*') {
            let start = i;
            i += 1;
            while i < stream.len() && !is_pdf_ws_or_delim(stream[i]) {
                i += 1;
            }
            let op = std::str::from_utf8(&stream[start..i]).unwrap_or("");
            match op {
                "BI" => {
                    ctx.result.has_inline_image = true;
                    i = skip_pdf_inline_image(stream, i);
                    operands.clear();
                    continue;
                }
                "q" => {
                    if gstate_stack.len() < MAX_GSTATE_DEPTH {
                        gstate_stack.push((ctm, text_render_mode));
                    }
                }
                "Q" => {
                    if let Some((saved_ctm, saved_tr)) = gstate_stack.pop() {
                        ctm = saved_ctm;
                        text_render_mode = saved_tr;
                    }
                }
                "cm" => {
                    if operands.len() >= 6 {
                        let tail = &operands[operands.len() - 6..];
                        if let (
                            CsToken::Num(a),
                            CsToken::Num(b_val),
                            CsToken::Num(c),
                            CsToken::Num(d),
                            CsToken::Num(e),
                            CsToken::Num(f),
                        ) = (tail[0], tail[1], tail[2], tail[3], tail[4], tail[5])
                        {
                            let m = Matrix {
                                a,
                                b: b_val,
                                c,
                                d,
                                e,
                                f,
                            };
                            let next_ctm = m.concat(ctm);
                            if next_ctm.is_finite() {
                                ctm = next_ctm;
                            }
                        }
                    }
                }
                "BT" => {
                    in_text = true;
                }
                "ET" => {
                    in_text = false;
                }
                "Tr" => {
                    if let Some(CsToken::Num(mode)) = operands.last() {
                        text_render_mode = mode.round() as i32;
                    }
                }
                "Tj" | "TJ" | "'" | "\"" if in_text => {
                    let chars = operands
                        .iter()
                        .rev()
                        .find_map(|tok| match tok {
                            CsToken::TextChars(c) => Some(*c),
                            _ => None,
                        })
                        .unwrap_or(0);
                    if text_render_mode == 3 {
                        ctx.result.ocr_text_chars = ctx.result.ocr_text_chars.saturating_add(chars);
                    } else {
                        ctx.result.visible_text_chars =
                            ctx.result.visible_text_chars.saturating_add(chars);
                    }
                }
                "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "sh" => {
                    ctx.result.vector_paint_ops = ctx.result.vector_paint_ops.saturating_add(1);
                }
                "Do" => {
                    if let Some(CsToken::Name(raw_name)) = operands.last()
                        && let Some(obj_num) = lookup_xobject_name(xobjects, raw_name)
                        && let Some(xobj) = ctx.src.get_object(obj_num)
                    {
                        if has_pdf_name_value(&xobj.dict, "/Subtype", "/Image") {
                            if let Some(drawn) = build_drawn_image(&xobj, ctm, ctx) {
                                ctx.result.drawn_images.push(drawn);
                            }
                        } else if has_pdf_name_value(&xobj.dict, "/Subtype", "/Form")
                            && form_depth < MAX_FORM_DEPTH
                            && ctx.active_forms.insert(obj_num)
                        {
                            let form_matrix = parse_pdf_matrix(&xobj.dict, "/Matrix", ctx.src)
                                .unwrap_or(Matrix::IDENTITY);
                            let form_ctm = form_matrix.concat(ctm);
                            let form_res_raw = pdf_dict_get(&xobj.dict, "/Resources");
                            let owned_form_xobjects =
                                form_res_raw.map(|raw| resolve_xobject_map(Some(raw), ctx.src));
                            let form_xobjects = owned_form_xobjects.as_ref().unwrap_or(xobjects);
                            if let Some(range) = xobj.stream_range {
                                let filters = parse_filters_for_dict(&xobj.dict, ctx.src);
                                if let Ok(form_bytes) = ctx.src.decode_stream_with_filters(
                                    range,
                                    &filters,
                                    MAX_CONTENT_STREAM_BYTES,
                                ) {
                                    execute_content_stream(
                                        &form_bytes,
                                        form_ctm,
                                        text_render_mode,
                                        form_xobjects,
                                        form_depth + 1,
                                        ctx,
                                    );
                                }
                            }
                            ctx.active_forms.remove(&obj_num);
                        }
                    }
                }
                _ => {}
            }
            operands.clear();
            continue;
        }
        i += 1;
    }
}
