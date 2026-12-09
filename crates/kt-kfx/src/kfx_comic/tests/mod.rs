mod cover_pagelist_webtoon;
mod dedup;
mod features_and_gv;
mod hdv_and_monolithic;

use super::SID_ENTITY_MAP;
use crate::kfx::{EntityPayload, KfxContainer};
use image::{Rgb, RgbImage};
use kt_ion::IonValue;
use kt_media::images::{MediaBlob, PreparedPage, encode_opaque_jpeg_rgb};
use rustc_hash::FxHashMap;
use std::collections::HashSet;

pub(super) fn make_page(w: u32, h: u32, draw_panels: bool, chapter: Option<&str>) -> PreparedPage {
    let mut img = RgbImage::from_pixel(w, h, Rgb([250, 250, 250]));
    if draw_panels {
        let rects = [
            (w / 16, h / 20, w * 7 / 16, h * 4 / 10),
            (w * 9 / 16, h / 20, w * 6 / 16, h * 4 / 10),
            (w / 16, h / 2, w * 14 / 16, h * 4 / 10),
        ];
        for (x0, y0, pw, ph) in rects {
            for y in y0..(y0 + ph).min(h) {
                for x in x0..(x0 + pw).min(w) {
                    let edge = x < x0 + 4 || x + 4 >= x0 + pw || y < y0 + 4 || y + 4 >= y0 + ph;
                    img.put_pixel(
                        x,
                        y,
                        if edge {
                            Rgb([15, 15, 15])
                        } else {
                            Rgb([110, 125, 145])
                        },
                    );
                }
            }
        }
    }
    let jpeg = encode_opaque_jpeg_rgb(&img, 85).unwrap();
    let len = jpeg.len() as u64;
    PreparedPage {
        blob: MediaBlob::Memory(jpeg),
        width: w,
        height: h,
        source_bytes: len,
        bytes: len,
        color: true,
        format: "jpg".into(),
        psnr: 45.0,
        chapter: chapter.map(str::to_owned),
        source_page_index: 0,
        was_split: false,
        was_webtoon_sliced: false,
        has_rst_marker: false,
    }
}

pub(super) fn feature_names(container: &KfxContainer) -> Vec<String> {
    container
        .root_ion(585)
        .and_then(|f| f.field(590))
        .and_then(IonValue::as_list)
        .map(|list| {
            list.iter()
                .filter_map(|e| e.field(492).and_then(IonValue::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn meta_entries(c: &KfxContainer, cat: &str) -> Vec<(String, IonValue)> {
    c.root_ion(490)
        .unwrap()
        .field(491)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .find(|g| g.field(495).and_then(IonValue::as_str) == Some(cat))
        .and_then(|g| g.field(258))
        .and_then(IonValue::as_list)
        .unwrap()
        .iter()
        .filter_map(|kv| Some((kv.field(492)?.as_str()?.to_owned(), kv.field(307)?.clone())))
        .collect()
}

pub(super) fn unwrap_ann(v: &IonValue) -> &IonValue {
    match v {
        IonValue::Annotated(_, b) => b.as_ref(),
        other => other,
    }
}

pub(super) fn sym_name(c: &KfxContainer, sid: u32) -> Option<&str> {
    sid.checked_sub(c.symtab.local_start())
        .and_then(|idx| c.symtab.local_symbols.get(idx as usize))
        .map(AsRef::as_ref)
}

pub(super) fn collect_tree_eids(nodes: &[IonValue], out: &mut Vec<i64>) {
    for node in nodes {
        if let Some(eid) = node.field(155).and_then(IonValue::as_i64) {
            out.push(eid);
        }
        if let Some(children) = node.field(146).and_then(IonValue::as_list) {
            collect_tree_eids(children, out);
        }
    }
}

fn collect_style_refs(val: &IonValue, out: &mut HashSet<u32>) {
    match val {
        IonValue::Struct(fields) => {
            for (k, v) in fields {
                if *k == 157 || *k == 429 {
                    let inner = unwrap_ann(v);
                    if let Some(s) = inner.as_symbol() {
                        out.insert(s);
                    }
                }
                collect_style_refs(v, out);
            }
        }
        IonValue::List(items) | IonValue::SExp(items) => {
            for item in items {
                collect_style_refs(item, out);
            }
        }
        IonValue::Annotated(_, inner) => collect_style_refs(inner, out),
        _ => {}
    }
}

pub(super) fn assert_ascending_eid_pid_maps(c: &KfxContainer) {
    let pos_map_eids: Vec<i64> = c
        .root_ion(264)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .flat_map(|s| s.field(181).unwrap().as_list().unwrap().iter())
        .map(|v| v.as_i64().unwrap())
        .collect();
    assert!(
        pos_map_eids.windows(2).all(|w| w[0] < w[1]),
        "$264 EIDs must be strictly ascending: {pos_map_eids:?}"
    );
    let pid_map = c.root_ion(265).unwrap().as_list().unwrap();
    let mut pid_by_eid: FxHashMap<i64, i64> = FxHashMap::default();
    let mut prev_pid = -1i64;
    let mut prev_eid = -1i64;
    for entry in &pid_map[..pid_map.len() - 1] {
        let pid = entry.field(184).unwrap().as_i64().unwrap();
        let eid = entry.field(185).unwrap().as_i64().unwrap();
        assert!(pid > prev_pid, "$265 PIDs must be strictly ascending");
        assert!(eid > prev_eid, "$265 EIDs must be strictly ascending");
        prev_pid = pid;
        prev_eid = eid;
        pid_by_eid.insert(eid, pid);
    }
    let loc_pids: Vec<i64> = c.root_ion(550).unwrap().as_list().unwrap()[0]
        .field(182)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .map(|l| {
            *pid_by_eid
                .get(&l.field(155).unwrap().as_i64().unwrap())
                .unwrap()
        })
        .collect();
    assert!(
        loc_pids.windows(2).all(|w| w[0] < w[1]),
        "$550 location_map PIDs must be strictly ascending across dual reading orders: {loc_pids:?}"
    );
}

fn is_px_dim(val: Option<&IonValue>) -> bool {
    val.is_some_and(|v| {
        v.field(306).and_then(IonValue::as_symbol) == Some(319) && v.field(307).is_some()
    })
}

pub(super) fn assert_no_inline_gv_style_props(node: &IonValue, label: &str) {
    for field_id in [183u32, 58, 59, 56, 57, 476, 70, 72] {
        assert!(
            node.field(field_id).is_none(),
            "{label} must put ${field_id} into its $157 s_gv_N style fragment, not inline"
        );
    }
}

pub(super) fn lookup_gv_style<'a>(
    c: &'a KfxContainer,
    node: &IonValue,
    label: &str,
) -> (u32, &'a IonValue) {
    let sid = node
        .field(157)
        .and_then(IonValue::as_symbol)
        .unwrap_or_else(|| panic!("{label} missing $157 style reference"));
    let name = sym_name(c, sid).unwrap_or("");
    assert!(
        name.starts_with("s_gv_"),
        "{label} $157 style must be s_gv_N, got '{name}'"
    );
    let st = c
        .entity_ion(157, sid)
        .unwrap_or_else(|| panic!("missing $157 entity for {name}"));
    assert_eq!(st.field(173).and_then(IonValue::as_symbol), Some(sid));
    assert_eq!(st.field(183).and_then(IonValue::as_symbol), Some(324));
    assert!(is_px_dim(st.field(58)));
    assert!(is_px_dim(st.field(59)));
    assert!(is_px_dim(st.field(56)));
    assert!(is_px_dim(st.field(57)));
    (sid, st)
}

pub(super) fn assert_all_styles_referenced(c: &KfxContainer) {
    let cem_contains: HashSet<u32> = c
        .root_ion(SID_ENTITY_MAP)
        .unwrap()
        .field(252)
        .unwrap()
        .as_list()
        .unwrap()[0]
        .field(181)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .filter_map(IonValue::as_symbol)
        .collect();
    let mut referenced_styles = HashSet::new();
    for ent in c.entities.iter().filter(|e| e.ftype == 259) {
        if let EntityPayload::Ion(ref v) = ent.payload {
            collect_style_refs(v, &mut referenced_styles);
        }
    }
    let emitted_styles: Vec<u32> = c
        .entities
        .iter()
        .filter(|e| e.ftype == 157)
        .map(|e| e.fid.expect("$157 style must have fid"))
        .collect();
    assert!(!emitted_styles.is_empty());
    for style_sid in emitted_styles {
        assert!(
            cem_contains.contains(&style_sid),
            "$157 style {:?} missing from $419 container_entity_map",
            sym_name(c, style_sid)
        );
        assert!(
            referenced_styles.contains(&style_sid),
            "unreferenced $157 style fragment {:?}",
            sym_name(c, style_sid)
        );
    }
}

pub(super) fn assert_thumb_scrubber_nav_icons(c: &KfxContainer) {
    let nav_orders = c.root_ion(389).unwrap().as_list().unwrap();
    let mut saw_thumb_icon = false;
    let mut saw_scrubber_icon = false;
    for order in nav_orders {
        for container in order.field(392).unwrap().as_list().unwrap() {
            let inner = unwrap_ann(container);
            let nav_type = inner.field(235).and_then(IonValue::as_symbol);
            if matches!(nav_type, Some(213) | Some(214)) {
                for unit in inner.field(247).unwrap().as_list().unwrap() {
                    let u = unwrap_ann(unit);
                    assert!(
                        u.field(175).is_none(),
                        "$393 nav_unit must not emit top-level $175"
                    );
                    let rep = u.field(241).unwrap();
                    assert!(
                        rep.field(245).and_then(IonValue::as_symbol).is_some(),
                        "$393 $241 must contain $245 icon"
                    );
                    if nav_type == Some(214) {
                        saw_thumb_icon = true;
                    } else {
                        saw_scrubber_icon = true;
                    }
                }
            }
        }
    }
    assert!(saw_thumb_icon && saw_scrubber_icon);
}

pub(super) fn extract_page_list(
    container: &KfxContainer,
    order_sid: u32,
) -> Vec<(String, i64, i64)> {
    let nav_orders = container.root_ion(389).unwrap().as_list().unwrap();
    let order = nav_orders
        .iter()
        .find(|o| o.field(178).and_then(IonValue::as_symbol) == Some(order_sid))
        .expect("expected reading order in $389");
    let containers = order.field(392).unwrap().as_list().unwrap();
    let pl = containers
        .iter()
        .map(unwrap_ann)
        .find(|c| c.field(235).and_then(IonValue::as_symbol) == Some(237))
        .expect("expected $237 page_list container");
    assert_eq!(
        pl.field(239).and_then(IonValue::as_symbol),
        container.symtab.lookup("nav_page_list"),
        "$237 container must use interned nav_page_list symbol"
    );
    pl.field(247)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .map(|unit| {
            let u = unwrap_ann(unit);
            let label = u
                .field(241)
                .unwrap()
                .field(244)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned();
            let pos = u.field(246).unwrap();
            let eid = pos.field(155).unwrap().as_i64().unwrap();
            let off = pos.field(143).unwrap().as_i64().unwrap();
            (label, eid, off)
        })
        .collect()
}

pub(super) fn assert_page_exclusive_and_valid_eids(
    container: &KfxContainer,
    order_sid: u32,
    expected_count: usize,
) -> Vec<i64> {
    let ebook_meta = meta_entries(container, "kindle_ebook_metadata");
    assert!(
        ebook_meta
            .iter()
            .any(|(k, v)| k == "user_visible_labeling" && v.as_str() == Some("page_exclusive")),
        "$490 kindle_ebook_metadata must contain user_visible_labeling = page_exclusive"
    );

    let pos_map_eids: HashSet<i64> = container
        .root_ion(264)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .flat_map(|s| s.field(181).unwrap().as_list().unwrap().iter())
        .map(|v| v.as_i64().unwrap())
        .collect();
    let pid_map_eids: HashSet<i64> = container
        .root_ion(265)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .filter_map(|e| e.field(185).and_then(IonValue::as_i64))
        .filter(|&eid| eid != 0)
        .collect();

    let entries = extract_page_list(container, order_sid);
    assert_eq!(entries.len(), expected_count);
    let mut eids = Vec::with_capacity(entries.len());
    for (idx, (label, eid, off)) in entries.into_iter().enumerate() {
        assert_eq!(label, (idx + 1).to_string());
        assert_eq!(off, 0);
        assert!(
            pos_map_eids.contains(&eid),
            "$237 target EID {eid} missing from $264 position_map"
        );
        assert!(
            pid_map_eids.contains(&eid),
            "$237 target EID {eid} missing from $265 position_id_map"
        );
        eids.push(eid);
    }
    assert!(
        eids.windows(2).all(|w| w[0] < w[1]),
        "$237 target EIDs must be strictly ascending: {eids:?}"
    );
    eids
}
