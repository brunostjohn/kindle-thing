//! Pure-Rust KFX structural spec self-auditor (part 2: resources, fonts, positions, navigation).

use crate::{
    ion::IonValue,
    kfx::{EntityPayload, KfxContainer},
};
use std::collections::{HashMap, HashSet};

pub(super) fn assert_kfx_resources_and_fonts(
    kfx: &KfxContainer,
    resources_set: &HashSet<u32>,
    raw_media_set: &HashSet<u32>,
    raw_fonts_set: &HashSet<u32>,
) {
    // 6. Every $164 external_resource ($165, $636 tiles, $214 thumb) and $262 font resolves cleanly
    for ent in kfx.entities.iter().filter(|e| e.ftype == 164) {
        let EntityPayload::Ion(val) = &ent.payload else {
            panic!("$164 resource must be Ion");
        };
        if let Some(loc) = val.field(165).and_then(IonValue::as_str) {
            let raw_sid = kfx
                .symtab
                .lookup(loc)
                .unwrap_or_else(|| panic!("$164 location '{loc}' missing from symtab"));
            assert!(
                raw_media_set.contains(&raw_sid),
                "$164 location '{loc}' missing $417 raw media entity"
            );
        }
        if let Some(rows) = val.field(636).and_then(IonValue::as_list) {
            assert!(!rows.is_empty(), "$164 $636 yj.tiles must not be empty");
            for row in rows {
                let cols = row.as_list().expect("$636 row must be list");
                for cell in cols {
                    let loc = cell.as_str().expect("$636 tile ref must be string");
                    let raw_sid = kfx
                        .symtab
                        .lookup(loc)
                        .unwrap_or_else(|| panic!("$636 tile '{loc}' missing from symtab"));
                    assert!(
                        raw_media_set.contains(&raw_sid),
                        "$636 tile '{loc}' missing $417 raw media entity"
                    );
                }
            }
        }
        if let Some(variants) = val.field(635).and_then(IonValue::as_list) {
            assert!(
                val.field(165).is_some(),
                "$164 with $635 yj.variants must also keep an SD $165 fallback"
            );
            for v in variants {
                let v_sid = v
                    .as_symbol()
                    .expect("$635 yj.variants entry must be a symbol");
                assert!(
                    resources_set.contains(&v_sid),
                    "$635 variant sid={v_sid} missing $164 resource"
                );
            }
        }
        if let Some(thumb) = val.field(214) {
            let inner = match thumb {
                IonValue::Annotated(_, b) => b.as_ref(),
                o => o,
            };
            let t_sid = inner
                .as_symbol()
                .expect("$214 thumbnail reference must be a symbol");
            assert!(
                resources_set.contains(&t_sid),
                "$214 thumbnail sid={t_sid} missing $164 resource"
            );
        }
    }
    for ent in kfx.entities.iter().filter(|e| e.ftype == 262) {
        assert!(
            ent.fid.is_none(),
            "$262 font must be a root fragment (fid: None)"
        );
        let EntityPayload::Ion(val) = &ent.payload else {
            panic!("$262 font must be Ion");
        };
        assert!(
            val.field(160).is_none() && val.field(161).is_none(),
            "$262 font must omit non-standard $160 and bogus $161 fields"
        );
        let loc = val
            .field(165)
            .and_then(IonValue::as_str)
            .expect("$262 font missing $165 location");
        assert!(
            loc.starts_with("resource/font"),
            "$262 font $165 location must use resource/fontN.ext, got '{loc}'"
        );
        let raw_sid = kfx
            .symtab
            .lookup(loc)
            .unwrap_or_else(|| panic!("$262 font location '{loc}' missing from symtab"));
        assert!(
            raw_fonts_set.contains(&raw_sid),
            "$262 font location '{loc}' missing $418 raw font entity"
        );
    }
}

pub(super) fn assert_kfx_positions_and_nav(kfx: &KfxContainer, sections_set: &HashSet<u32>) {
    // 7. Reading orders ($538.$169) <-> position maps ($264/$265/$550 or $611/$609) <-> $389 book_navigation
    let reading_orders = kfx
        .root_ion(538)
        .unwrap()
        .field(169)
        .and_then(IonValue::as_list)
        .expect("$538 missing $169 reading_orders");
    assert!(!reading_orders.is_empty(), "$169 reading_orders is empty");

    let mut expected_sec_order: Vec<u32> = Vec::new();
    let mut expected_order_names: Vec<u32> = Vec::new();
    for ro in reading_orders {
        let ro_name = ro
            .field(178)
            .and_then(IonValue::as_symbol)
            .expect("reading order missing $178 name");
        expected_order_names.push(ro_name);
        let secs = ro
            .field(170)
            .and_then(IonValue::as_list)
            .expect("reading order missing $170 sections");
        assert!(!secs.is_empty(), "reading order {ro_name} has 0 sections");
        for s in secs {
            let sec_sid = s.as_symbol().expect("section entry must be symbol");
            assert!(
                sections_set.contains(&sec_sid),
                "$169 references missing $260 section sid={sec_sid}"
            );
            expected_sec_order.push(sec_sid);
        }
    }

    let pos_map = kfx
        .root_ion(264)
        .unwrap()
        .as_list()
        .expect("$264 position_map must be list");
    let pos_map_secs: Vec<u32> = pos_map
        .iter()
        .map(|e| {
            e.field(174)
                .and_then(IonValue::as_symbol)
                .expect("$264 entry missing $174 section_name")
        })
        .collect();
    assert_eq!(
        pos_map_secs, expected_sec_order,
        "$264 position_map section sequence must match $169 reading_orders exactly"
    );

    let mut all_pos_eids = HashSet::new();
    for entry in pos_map {
        let eids = entry
            .field(181)
            .and_then(IonValue::as_list)
            .expect("$264 entry missing $181 contains list");
        for item in eids {
            let eid = item
                .as_i64()
                .or_else(|| item.field(155).and_then(IonValue::as_i64))
                .expect("$264 $181 element must have EID");
            assert!(
                all_pos_eids.insert(eid),
                "duplicate EID {eid} in $264 position_map"
            );
        }
    }

    let pid_map = kfx
        .root_ion(265)
        .unwrap()
        .as_list()
        .expect("$265 position_id_map must be list");
    assert!(
        pid_map.len() >= 2,
        "$265 position_id_map must have at least 1 entry + sentinel"
    );
    let mut prev_pid: Option<i64> = None;
    let mut eid_to_pid: HashMap<i64, i64> = HashMap::new();
    for (idx, row) in pid_map.iter().enumerate() {
        let pid = row
            .field(184)
            .and_then(IonValue::as_i64)
            .expect("$265 missing $184 pid");
        let eid = row
            .field(185)
            .and_then(IonValue::as_i64)
            .expect("$265 missing $185 eid");
        if let Some(prev) = prev_pid {
            assert!(
                pid >= prev,
                "$265 PIDs must be non-decreasing ({prev} -> {pid})"
            );
        } else {
            assert_eq!(pid, 0, "$265 must start at PID 0");
        }
        prev_pid = Some(pid);
        if idx + 1 == pid_map.len() {
            assert_eq!(eid, 0, "$265 final sentinel must have EID 0");
        } else {
            assert!(
                all_pos_eids.contains(&eid),
                "$265 references EID {eid} missing from $264 position_map"
            );
            eid_to_pid.entry(eid).or_insert(pid);
        }
    }

    // C3 invariant: $550 location_map must never jump backward in PID order
    if let Some(loc_map) = kfx.root_ion(550).and_then(IonValue::as_list) {
        for ro_loc in loc_map {
            if let Some(locs) = ro_loc.field(182).and_then(IonValue::as_list) {
                let mut prev_loc_pid: Option<i64> = None;
                for loc in locs {
                    if let Some(eid) = loc.field(155).and_then(IonValue::as_i64)
                        && let Some(&base_pid) = eid_to_pid.get(&eid)
                    {
                        let off = loc.field(143).and_then(IonValue::as_i64).unwrap_or(0);
                        let abs_pid = base_pid + off;
                        if let Some(prev) = prev_loc_pid {
                            assert!(
                                abs_pid >= prev,
                                "$550 location_map jumped backward in PID ({prev} -> {abs_pid})"
                            );
                        }
                        prev_loc_pid = Some(abs_pid);
                    }
                }
            }
        }
    }

    // 8. $389 book_navigation covers every reading order and uses only valid nav_type symbols
    let nav_orders = kfx
        .root_ion(389)
        .unwrap()
        .as_list()
        .expect("$389 book_navigation must be list");
    let nav_order_names: Vec<u32> = nav_orders
        .iter()
        .filter_map(|o| o.field(178).and_then(IonValue::as_symbol))
        .collect();
    for ro_name in expected_order_names {
        assert!(
            nav_order_names.contains(&ro_name),
            "$389 book_navigation missing reading order ${ro_name}"
        );
    }
    const VALID_NAV_TYPES: &[u32] = &[212, 236, 237, 213, 214, 798];
    for nav_order in nav_orders {
        if let Some(containers) = nav_order.field(392).and_then(IonValue::as_list) {
            for nc in containers {
                let inner = match nc {
                    IonValue::Annotated(_, b) => b.as_ref(),
                    o => o,
                };
                let ntype = inner
                    .field(235)
                    .and_then(IonValue::as_symbol)
                    .expect("nav container missing $235 nav_type");
                assert!(
                    VALID_NAV_TYPES.contains(&ntype),
                    "invalid top-level $235 nav_type: ${ntype}"
                );
            }
        }
    }
}
