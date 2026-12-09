use super::{
    DEFAULT_PAGE_H_PT, DEFAULT_PAGE_W_PT, MAX_PDF_OUTLINES, MAX_PDF_PAGES, PdfOutlineItem,
    PdfPageBox, PdfPageNodeInfo,
    dict::{
        PdfDictIter, apply_rotation_dims, effective_page_rect, find_ref_after,
        parse_first_indirect_ref, pdf_dict_get,
    },
    index::PdfObjectSource,
    strings::{
        extract_pdf_rect_from_raw, extract_pdf_string_from_raw, find_catalog_obj_num_from_source,
        parse_kids_refs_from_raw, resolve_pdf_value_cow,
    },
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

struct InheritedPageState {
    media: [f64; 4],
    crop: Option<[f64; 4]>,
    rotation: i32,
    resources_raw: Option<Arc<str>>,
}

/// Walk `/Catalog -> /Pages -> /Kids` (falling back to object-number scan of `/Type /Page`)
/// returning `(pages, page_nodes, page_obj_to_idx, catalog_num)`.
pub(crate) fn collect_pages_and_nodes_from_source(
    src: &mut impl PdfObjectSource,
) -> (
    Vec<PdfPageBox>,
    Vec<PdfPageNodeInfo>,
    HashMap<u32, usize>,
    Option<u32>,
) {
    let mut pages = Vec::new();
    let mut page_nodes = Vec::new();
    let mut page_obj_to_idx = HashMap::new();
    let catalog_num = find_catalog_obj_num_from_source(src);

    if let Some(cat_num) = catalog_num
        && let Some(cat_obj) = src.get_object(cat_num)
        && let Some(pages_root) = find_ref_after(&cat_obj.dict, "/Pages")
    {
        let mut visited = HashSet::new();
        let inherited = InheritedPageState {
            media: [0.0, 0.0, DEFAULT_PAGE_W_PT, DEFAULT_PAGE_H_PT],
            crop: None,
            rotation: 0,
            resources_raw: None,
        };
        walk_pdf_pages_tree_from_source(
            pages_root,
            src,
            &inherited,
            &mut visited,
            &mut pages,
            &mut page_nodes,
            &mut page_obj_to_idx,
        );
    }

    if pages.is_empty() {
        let mut obj_nums = src.all_object_nums();
        obj_nums.sort_unstable();
        for num in obj_nums {
            if pages.len() >= MAX_PDF_PAGES {
                break;
            }
            let Some(obj) = src.get_object(num) else {
                continue;
            };
            let body = &obj.dict;
            let mut node_type: Option<&str> = None;
            let mut media_raw: Option<&str> = None;
            let mut crop_raw: Option<&str> = None;
            let mut rot_raw: Option<&str> = None;
            let mut res_raw: Option<&str> = None;
            for (k, v) in PdfDictIter::new(body) {
                match k {
                    "/Type" => node_type = Some(v),
                    "/MediaBox" => media_raw = Some(v),
                    "/CropBox" => crop_raw = Some(v),
                    "/Rotate" => rot_raw = Some(v),
                    "/Resources" => res_raw = Some(v),
                    _ => {}
                }
            }
            if node_type != Some("/Page") {
                continue;
            }
            let media = media_raw
                .and_then(|r| extract_pdf_rect_from_raw(r, src))
                .unwrap_or([0.0, 0.0, DEFAULT_PAGE_W_PT, DEFAULT_PAGE_H_PT]);
            let crop = crop_raw.and_then(|r| extract_pdf_rect_from_raw(r, src));
            let rect = effective_page_rect(media, crop);
            let (w, h) = ((rect[2] - rect[0]).abs(), (rect[3] - rect[1]).abs());
            let rot = rot_raw
                .and_then(|r| r.trim().parse::<i64>().ok())
                .unwrap_or(0) as i32;
            let (ew, eh) = apply_rotation_dims(w, h, rot);
            page_obj_to_idx.insert(num, pages.len());
            pages.push(PdfPageBox {
                width_pt: ew,
                height_pt: eh,
                rotation: rot,
            });
            page_nodes.push(PdfPageNodeInfo {
                obj_num: num,
                page_box: rect,
                rotation: rot,
                resources_raw: res_raw.map(Arc::<str>::from),
            });
        }
    }

    (pages, page_nodes, page_obj_to_idx, catalog_num)
}

/// Collect ordered [`PdfPageNodeInfo`] entries for a PDF source (deduplicated page tree walk).
pub(crate) fn collect_page_nodes_from_source(
    src: &mut impl PdfObjectSource,
) -> Vec<PdfPageNodeInfo> {
    collect_pages_and_nodes_from_source(src).1
}

fn walk_pdf_pages_tree_from_source(
    node_num: u32,
    src: &mut impl PdfObjectSource,
    inherited: &InheritedPageState,
    visited: &mut HashSet<u32>,
    pages: &mut Vec<PdfPageBox>,
    page_nodes: &mut Vec<PdfPageNodeInfo>,
    page_obj_to_idx: &mut HashMap<u32, usize>,
) {
    if pages.len() >= MAX_PDF_PAGES || !visited.insert(node_num) {
        return;
    }
    let Some(obj) = src.get_object(node_num) else {
        return;
    };
    let body = &obj.dict;
    let mut node_type: Option<&str> = None;
    let mut media_raw: Option<&str> = None;
    let mut crop_raw: Option<&str> = None;
    let mut rot_raw: Option<&str> = None;
    let mut res_raw: Option<&str> = None;
    let mut kids_raw: Option<&str> = None;
    for (k, v) in PdfDictIter::new(body) {
        match k {
            "/Type" => node_type = Some(v),
            "/MediaBox" => media_raw = Some(v),
            "/CropBox" => crop_raw = Some(v),
            "/Rotate" => rot_raw = Some(v),
            "/Resources" => res_raw = Some(v),
            "/Kids" => kids_raw = Some(v),
            _ => {}
        }
    }

    let cur_media = media_raw
        .and_then(|r| extract_pdf_rect_from_raw(r, src))
        .unwrap_or(inherited.media);
    let cur_crop = crop_raw
        .and_then(|r| extract_pdf_rect_from_raw(r, src))
        .or(inherited.crop);
    let cur_rot = rot_raw
        .and_then(|r| r.trim().parse::<i64>().ok())
        .map(|v| v as i32)
        .unwrap_or(inherited.rotation);
    let cur_res: Option<Arc<str>> = res_raw
        .map(Arc::<str>::from)
        .or_else(|| inherited.resources_raw.clone());

    if node_type == Some("/Pages") {
        let next_state = InheritedPageState {
            media: cur_media,
            crop: cur_crop,
            rotation: cur_rot,
            resources_raw: cur_res,
        };
        let kids = kids_raw
            .map(|r| parse_kids_refs_from_raw(r, src))
            .unwrap_or_default();
        for kid in kids {
            if pages.len() >= MAX_PDF_PAGES {
                break;
            }
            walk_pdf_pages_tree_from_source(
                kid,
                src,
                &next_state,
                visited,
                pages,
                page_nodes,
                page_obj_to_idx,
            );
        }
    } else if node_type == Some("/Page") {
        let rect = effective_page_rect(cur_media, cur_crop);
        let (w, h) = ((rect[2] - rect[0]).abs(), (rect[3] - rect[1]).abs());
        let (ew, eh) = apply_rotation_dims(w, h, cur_rot);
        page_obj_to_idx.insert(node_num, pages.len());
        pages.push(PdfPageBox {
            width_pt: ew,
            height_pt: eh,
            rotation: cur_rot,
        });
        page_nodes.push(PdfPageNodeInfo {
            obj_num: node_num,
            page_box: rect,
            rotation: cur_rot,
            resources_raw: cur_res,
        });
    }
}

/// Descend ONLY the leftmost branch of `/Pages` in `O(depth)` to fetch page 0's node info
/// (for standalone cover extraction without walking thousands of interior pages).
pub(crate) fn collect_first_page_node_from_source(
    src: &mut impl PdfObjectSource,
) -> Option<PdfPageNodeInfo> {
    let catalog_num = find_catalog_obj_num_from_source(src)?;
    let catalog_obj = src.get_object(catalog_num)?;
    let mut node_num = find_ref_after(&catalog_obj.dict, "/Pages")?;
    let mut cur_media = [0.0, 0.0, DEFAULT_PAGE_W_PT, DEFAULT_PAGE_H_PT];
    let mut cur_crop: Option<[f64; 4]> = None;
    let mut cur_rot: i32 = 0;
    let mut cur_res: Option<Arc<str>> = None;
    let mut visited = HashSet::new();

    for _ in 0..128 {
        if !visited.insert(node_num) {
            return None;
        }
        let obj = src.get_object(node_num)?;
        let body = &obj.dict;
        let mut node_type: Option<&str> = None;
        let mut media_raw: Option<&str> = None;
        let mut crop_raw: Option<&str> = None;
        let mut rot_raw: Option<&str> = None;
        let mut res_raw: Option<&str> = None;
        let mut kids_raw: Option<&str> = None;
        for (k, v) in PdfDictIter::new(body) {
            match k {
                "/Type" => node_type = Some(v),
                "/MediaBox" => media_raw = Some(v),
                "/CropBox" => crop_raw = Some(v),
                "/Rotate" => rot_raw = Some(v),
                "/Resources" => res_raw = Some(v),
                "/Kids" => kids_raw = Some(v),
                _ => {}
            }
        }
        if let Some(r) = media_raw.and_then(|r| extract_pdf_rect_from_raw(r, src)) {
            cur_media = r;
        }
        if let Some(r) = crop_raw.and_then(|r| extract_pdf_rect_from_raw(r, src)) {
            cur_crop = Some(r);
        }
        if let Some(r) = rot_raw.and_then(|r| r.trim().parse::<i64>().ok()) {
            cur_rot = r as i32;
        }
        if let Some(r) = res_raw {
            cur_res = Some(Arc::<str>::from(r));
        }

        if node_type == Some("/Page") {
            return Some(PdfPageNodeInfo {
                obj_num: node_num,
                page_box: effective_page_rect(cur_media, cur_crop),
                rotation: cur_rot,
                resources_raw: cur_res,
            });
        } else if node_type == Some("/Pages") {
            let kids = kids_raw
                .map(|r| parse_kids_refs_from_raw(r, src))
                .unwrap_or_default();
            node_num = *kids.first()?;
        } else {
            return None;
        }
    }
    None
}

pub(crate) fn extract_pdf_outlines_from_source(
    src: &mut impl PdfObjectSource,
    catalog_num: Option<u32>,
    page_obj_to_idx: &HashMap<u32, usize>,
) -> Vec<PdfOutlineItem> {
    let mut outlines = Vec::new();
    if let Some(cat_num) = catalog_num
        && let Some(cat_obj) = src.get_object(cat_num)
        && let Some(outlines_raw) = pdf_dict_get(&cat_obj.dict, "/Outlines")
    {
        let root_dict = resolve_pdf_value_cow(outlines_raw, src);
        if let Some(first) = find_ref_after(&root_dict, "/First") {
            let mut seen = HashSet::new();
            walk_pdf_outlines_from_source(first, src, page_obj_to_idx, &mut seen, &mut outlines);
        }
    }
    outlines
}

fn walk_pdf_outlines_from_source(
    start_num: u32,
    src: &mut impl PdfObjectSource,
    page_obj_to_idx: &HashMap<u32, usize>,
    seen: &mut HashSet<u32>,
    out: &mut Vec<PdfOutlineItem>,
) {
    let mut cur = Some(start_num);
    while let Some(num) = cur {
        if out.len() >= MAX_PDF_OUTLINES || !seen.insert(num) {
            break;
        }
        let Some(obj) = src.get_object(num) else {
            break;
        };
        let body = &obj.dict;
        let mut title_raw: Option<&str> = None;
        let mut dest_raw: Option<&str> = None;
        let mut d_raw: Option<&str> = None;
        let mut a_raw: Option<&str> = None;
        let mut first_raw: Option<&str> = None;
        let mut next_raw: Option<&str> = None;
        for (k, v) in PdfDictIter::new(body) {
            match k {
                "/Title" => title_raw = Some(v),
                "/Dest" => dest_raw = Some(v),
                "/D" => d_raw = Some(v),
                "/A" => a_raw = Some(v),
                "/First" => first_raw = Some(v),
                "/Next" => next_raw = Some(v),
                _ => {}
            }
        }
        if let Some(t_raw) = title_raw
            && let Some(title) = extract_pdf_string_from_raw(t_raw, src)
        {
            let dest_page = extract_dest_page_obj_from_parts(dest_raw, d_raw, a_raw, src, 0)
                .and_then(|obj_id| page_obj_to_idx.get(&obj_id).copied());
            if let Some(page_index) = dest_page {
                out.push(PdfOutlineItem { title, page_index });
            }
        }
        if let Some(first_child) = first_raw.and_then(parse_first_indirect_ref) {
            walk_pdf_outlines_from_source(first_child, src, page_obj_to_idx, seen, out);
        }
        cur = next_raw.and_then(parse_first_indirect_ref);
    }
}

fn extract_dest_page_obj_from_parts(
    dest_raw: Option<&str>,
    d_raw: Option<&str>,
    a_raw: Option<&str>,
    src: &mut impl PdfObjectSource,
    depth: usize,
) -> Option<u32> {
    if depth >= 6 {
        return None;
    }
    if let Some(raw) = dest_raw {
        let dest = resolve_pdf_value_cow(raw, src);
        if let Some(inner) = dest.strip_prefix('[')
            && let Some(r) = parse_first_indirect_ref(inner.trim_start())
        {
            return Some(r);
        }
    }
    if let Some(raw) = d_raw {
        let d = resolve_pdf_value_cow(raw, src);
        if let Some(inner) = d.strip_prefix('[')
            && let Some(r) = parse_first_indirect_ref(inner.trim_start())
        {
            return Some(r);
        }
    }
    if let Some(raw) = a_raw {
        let action = resolve_pdf_value_cow(raw, src);
        if action.starts_with("<<") {
            let mut sub_dest = None;
            let mut sub_d = None;
            let mut sub_a = None;
            for (k, v) in PdfDictIter::new(&action) {
                match k {
                    "/Dest" => sub_dest = Some(v),
                    "/D" => sub_d = Some(v),
                    "/A" => sub_a = Some(v),
                    _ => {}
                }
            }
            return extract_dest_page_obj_from_parts(sub_dest, sub_d, sub_a, src, depth + 1);
        }
    }
    None
}
