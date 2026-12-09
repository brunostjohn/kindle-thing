//! Reusable KFX structural spec auditor for integration & invariant tests.
//!
//! Enforces Amazon KFX / Kindle 5.20.3 firmware contracts across reflowable EPUB,
//! fixed-layout EPUB, comics/manga, Print Replica PDF, and dictionaries.

use kt_engine::{
    ion::IonValue,
    kfx::{EntityPayload, KfxContainer},
};
use std::collections::{BTreeSet, HashSet};

pub const M7_FORBIDDEN_TITLE_KEYS: &[&str] = &[
    "series_name",
    "series_position",
    "title_sort",
    "author_sort",
    "subject",
];

fn collect_field_symbols(val: &IonValue, sid: u32, out: &mut BTreeSet<u32>) {
    match val {
        IonValue::Struct(fields) => {
            for (k, v) in fields {
                if *k == sid
                    && let Some(sym) = v.as_symbol()
                {
                    out.insert(sym);
                }
                collect_field_symbols(v, sid, out);
            }
        }
        IonValue::List(items) | IonValue::SExp(items) => {
            for item in items {
                collect_field_symbols(item, sid, out);
            }
        }
        IonValue::Annotated(_, inner) => collect_field_symbols(inner, sid, out),
        _ => {}
    }
}

pub fn title_metadata_val<'a>(kfx: &'a KfxContainer, name: &str) -> Option<&'a str> {
    let md = kfx.root_ion(490)?;
    let cats = md.field(491)?.as_list()?;
    let cat = cats
        .iter()
        .find(|c| c.field(495).and_then(IonValue::as_str) == Some("kindle_title_metadata"))?;
    for entry in cat.field(258)?.as_list()? {
        if entry.field(492).and_then(IonValue::as_str) == Some(name) {
            return entry.field(307).and_then(IonValue::as_str);
        }
    }
    None
}

pub fn has_format_feature(kfx: &KfxContainer, name: &str) -> bool {
    kfx.root_ion(585)
        .and_then(|fc| fc.field(590))
        .and_then(IonValue::as_list)
        .is_some_and(|list| {
            list.iter()
                .any(|f| f.field(492).and_then(IonValue::as_str) == Some(name))
        })
}

pub fn assert_kfx_firmware_spec(label: &str, kfx: &KfxContainer) {
    // 1. Required root fragments for every CONT .kfx container
    for req_ftype in [585u32, 490, 258, 538, 389, 264, 265, 419] {
        assert!(
            kfx.root_ion(req_ftype).is_some(),
            "[{label}] KFX missing required root entity ${req_ftype}"
        );
    }

    // 2. $585 features and $550 location_map parity
    let feats_list = kfx
        .root_ion(585)
        .unwrap()
        .field(590)
        .and_then(IonValue::as_list)
        .unwrap_or_else(|| panic!("[{label}] $585 missing $590 features list"));
    let is_pdf_replica = feats_list
        .iter()
        .any(|f| f.field(492).and_then(IonValue::as_str) == Some("yj_pdf_support"));
    let is_magazine = feats_list.iter().any(|f| {
        f.field(492).and_then(IonValue::as_str) == Some("multiple_reading_orders-switchable")
    });
    assert!(
        !feats_list.iter().any(|f| {
            f.field(492).and_then(IonValue::as_str) == Some("yj_pdf_backed_fixed_layout")
        }),
        "[{label}] $585 must never emit unsupported yj_pdf_backed_fixed_layout"
    );
    assert_eq!(
        kfx.root_ion(550).is_some(),
        !is_pdf_replica && !is_magazine,
        "[{label}] $550 location_map presence mismatch (is_pdf_replica={is_pdf_replica}, is_magazine={is_magazine})"
    );

    // 3. M7 metadata contract: no synthetic book_navigation category or forbidden title keys
    let cats = kfx
        .root_ion(490)
        .and_then(|m| m.field(491))
        .and_then(IonValue::as_list)
        .unwrap_or_else(|| panic!("[{label}] $490 missing $491 categories"));
    for cat in cats {
        let cat_name = cat.field(495).and_then(IonValue::as_str).unwrap_or("");
        assert_ne!(
            cat_name, "book_navigation",
            "[{label}] $490 must not emit synthetic book_navigation category"
        );
        if cat_name == "kindle_title_metadata" {
            for entry in cat.field(258).and_then(IonValue::as_list).unwrap_or(&[]) {
                let key = entry.field(492).and_then(IonValue::as_str).unwrap_or("");
                assert!(
                    !M7_FORBIDDEN_TITLE_KEYS.contains(&key),
                    "[{label}] M7 violation: forbidden kindle_title_metadata key '{key}'"
                );
            }
        }
    }

    // 4. $593 format_capabilities kfxgen.textBlock parity with $145 content entities
    let has_content_145 = kfx.entities.iter().any(|e| e.ftype == 145);
    let has_textblock_cap = kfx.format_capabilities.as_list().is_some_and(|caps| {
        caps.iter().any(|c| {
            c.field(492).and_then(IonValue::as_str) == Some("kfxgen.textBlock")
                && c.field(5).and_then(IonValue::as_i64) == Some(1)
        })
    });
    assert_eq!(
        has_textblock_cap, has_content_145,
        "[{label}] kfxgen.textBlock ({has_textblock_cap}) must match $145 presence ({has_content_145})"
    );

    // 5. Index sections, storylines, resources, raw media, raw fonts
    let mut storylines = HashSet::new();
    let mut resources = HashSet::new();
    let mut raw_media = HashSet::new();
    let mut raw_fonts = HashSet::new();
    for ent in &kfx.entities {
        match ent.ftype {
            259 => {
                if let Some(fid) = ent.fid {
                    storylines.insert(fid);
                }
            }
            164 => {
                if let Some(fid) = ent.fid {
                    resources.insert(fid);
                }
            }
            417 => {
                if let Some(fid) = ent.fid {
                    let non_empty = match &ent.payload {
                        EntityPayload::Raw(b) => !b.is_empty(),
                        EntityPayload::RawBlob(b) => !b.is_empty(),
                        EntityPayload::Ion(_) | EntityPayload::EncodedIon(_) => false,
                    };
                    assert!(non_empty, "[{label}] empty $417 raw media fid={fid}");
                    raw_media.insert(fid);
                }
            }
            418 => {
                if let Some(fid) = ent.fid {
                    let non_empty = match &ent.payload {
                        EntityPayload::Raw(b) => !b.is_empty(),
                        EntityPayload::RawBlob(b) => !b.is_empty(),
                        EntityPayload::Ion(_) | EntityPayload::EncodedIon(_) => false,
                    };
                    assert!(non_empty, "[{label}] empty $418 raw font fid={fid}");
                    raw_fonts.insert(fid);
                }
            }
            _ => {}
        }
    }

    // 6. Section -> single storyline + facing_page ($438) / connected DPS ($656) invariants
    for ent in kfx.entities.iter().filter(|e| e.ftype == 260) {
        let EntityPayload::Ion(val) = &ent.payload else {
            panic!("[{label}] $260 section must be Ion");
        };
        let templates = val
            .field(141)
            .and_then(IonValue::as_list)
            .unwrap_or_else(|| panic!("[{label}] $260 missing $141 page_templates"));
        assert!(!templates.is_empty(), "[{label}] $260 empty $141");
        let mut refs = BTreeSet::new();
        for tpl in templates {
            collect_field_symbols(tpl, 176, &mut refs);
        }
        assert!(
            refs.len() <= 1,
            "[{label}] $260 section references multiple storylines: {refs:?}"
        );
        for sid in refs {
            assert!(
                storylines.contains(&sid),
                "[{label}] $260 references missing $259 sid={sid}"
            );
        }
        for tpl in templates {
            let layout = tpl.field(156).and_then(IonValue::as_symbol);
            if layout == Some(438) {
                assert!(
                    tpl.field(66).is_none() && tpl.field(67).is_none() && tpl.field(140).is_none(),
                    "[{label}] $438 facing_page PT must not carry $66/$67/$140"
                );
                let story = kfx
                    .entity_ion(259, tpl.field(176).and_then(IonValue::as_symbol).unwrap())
                    .unwrap();
                let children = story.field(146).and_then(IonValue::as_list).unwrap();
                assert_eq!(
                    children.len(),
                    2,
                    "[{label}] $438 facing_page needs 2 children"
                );
            } else if tpl.field(656) == Some(&IonValue::Bool(true)) {
                assert_eq!(
                    layout,
                    Some(323),
                    "[{label}] $656 DPS must use $323 vertical"
                );
                let story = kfx
                    .entity_ion(259, tpl.field(176).and_then(IonValue::as_symbol).unwrap())
                    .unwrap();
                let children = story.field(146).and_then(IonValue::as_list).unwrap();
                assert_eq!(children.len(), 1, "[{label}] $656 DPS needs 1 child");
            }
        }
    }

    // 7. Resource ($164) & Font ($262) integrity
    for ent in kfx.entities.iter().filter(|e| e.ftype == 164) {
        let EntityPayload::Ion(val) = &ent.payload else {
            panic!("[{label}] $164 must be Ion");
        };
        if let Some(loc) = val.field(165).and_then(IonValue::as_str) {
            let sid = kfx
                .symtab
                .lookup(loc)
                .unwrap_or_else(|| panic!("[{label}] $164 location '{loc}' missing in symtab"));
            assert!(
                raw_media.contains(&sid),
                "[{label}] $164 '{loc}' missing $417 raw media"
            );
        }
        if let Some(rows) = val.field(636).and_then(IonValue::as_list) {
            assert!(!rows.is_empty(), "[{label}] empty $636 yj.tiles");
            for row in rows {
                for cell in row.as_list().expect("$636 row list") {
                    let loc = cell.as_str().expect("$636 cell str");
                    let sid = kfx
                        .symtab
                        .lookup(loc)
                        .unwrap_or_else(|| panic!("[{label}] tile '{loc}' missing in symtab"));
                    assert!(
                        raw_media.contains(&sid),
                        "[{label}] tile '{loc}' missing $417"
                    );
                }
            }
        }
        if let Some(variants) = val.field(635).and_then(IonValue::as_list) {
            assert!(
                val.field(165).is_some(),
                "[{label}] $164 with $635 variants must keep SD $165 fallback"
            );
            for v in variants {
                let vsid = v.as_symbol().expect("$635 variant symbol");
                assert!(
                    resources.contains(&vsid),
                    "[{label}] missing $635 variant {vsid}"
                );
            }
        }
    }
    for ent in kfx.entities.iter().filter(|e| e.ftype == 262) {
        assert!(ent.fid.is_none(), "[{label}] $262 font must be root entity");
        let EntityPayload::Ion(val) = &ent.payload else {
            panic!("[{label}] $262 must be Ion");
        };
        let loc = val
            .field(165)
            .and_then(IonValue::as_str)
            .unwrap_or_else(|| panic!("[{label}] $262 missing $165"));
        let sid = kfx
            .symtab
            .lookup(loc)
            .unwrap_or_else(|| panic!("[{label}] font '{loc}' missing in symtab"));
        assert!(
            raw_fonts.contains(&sid),
            "[{label}] font '{loc}' missing $418"
        );
    }
}
