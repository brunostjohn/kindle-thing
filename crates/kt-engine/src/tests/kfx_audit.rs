//! Pure-Rust Ion query helpers and top-level KFX structural spec self-auditor (part 1).

use super::kfx_audit_checks::{assert_kfx_positions_and_nav, assert_kfx_resources_and_fonts};
use crate::{
    ion::IonValue,
    kfx::{EntityPayload, KfxContainer},
};
use std::collections::{BTreeSet, HashSet};

pub(super) fn ion_has_field(val: &IonValue, sid: u32) -> bool {
    match val {
        IonValue::Struct(fields) => fields
            .iter()
            .any(|(k, v)| *k == sid || ion_has_field(v, sid)),
        IonValue::List(items) | IonValue::SExp(items) => {
            items.iter().any(|v| ion_has_field(v, sid))
        }
        IonValue::Annotated(_, inner) => ion_has_field(inner, sid),
        _ => false,
    }
}

pub(super) fn ion_has_field_sym(val: &IonValue, sid: u32, target_sym: u32) -> bool {
    match val {
        IonValue::Struct(fields) => fields.iter().any(|(k, v)| {
            (*k == sid && v.as_symbol() == Some(target_sym))
                || ion_has_field_sym(v, sid, target_sym)
        }),
        IonValue::List(items) | IonValue::SExp(items) => {
            items.iter().any(|v| ion_has_field_sym(v, sid, target_sym))
        }
        IonValue::Annotated(_, inner) => ion_has_field_sym(inner, sid, target_sym),
        _ => false,
    }
}

pub(super) fn ion_contains_string(val: &IonValue, needle: &str) -> bool {
    match val {
        IonValue::String(s) => s.contains(needle),
        IonValue::Struct(fields) => fields.iter().any(|(_, v)| ion_contains_string(v, needle)),
        IonValue::List(items) | IonValue::SExp(items) => {
            items.iter().any(|v| ion_contains_string(v, needle))
        }
        IonValue::Annotated(_, inner) => ion_contains_string(inner, needle),
        _ => false,
    }
}

pub(super) fn collect_field_symbols(val: &IonValue, sid: u32, out: &mut BTreeSet<u32>) {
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

pub(super) fn assert_kfx_spec_invariants(kfx: &KfxContainer) {
    // 1. Required root fragments must be present for every CONT .kfx container
    for req_ftype in [585u32, 490, 258, 538, 389, 264, 265, 419] {
        assert!(
            kfx.root_ion(req_ftype).is_some(),
            "KFX container missing required root entity ${req_ftype}"
        );
    }

    // 2. Feature flags and $550 location_map rules
    let feats_list = kfx
        .root_ion(585)
        .unwrap()
        .field(590)
        .and_then(IonValue::as_list)
        .expect("$585 missing $590 features list");
    let is_pdf_replica = feats_list
        .iter()
        .any(|f| f.field(492).and_then(IonValue::as_str) == Some("yj_pdf_support"));
    assert!(
        !feats_list.iter().any(|f| {
            f.field(492).and_then(IonValue::as_str) == Some("yj_pdf_backed_fixed_layout")
        }),
        "$585 must never emit unsupported yj_pdf_backed_fixed_layout"
    );
    assert_eq!(
        kfx.root_ion(550).is_some(),
        !is_pdf_replica,
        "$550 location_map presence mismatch (is_pdf_replica={is_pdf_replica})"
    );

    // 2b. $490 must not emit synthetic book_navigation category or non-standard title keys
    if let Some(cats) = kfx
        .root_ion(490)
        .and_then(|m| m.field(491))
        .and_then(IonValue::as_list)
    {
        for cat in cats {
            let cat_name = cat.field(495).and_then(IonValue::as_str).unwrap_or("");
            assert_ne!(
                cat_name, "book_navigation",
                "$490 must not emit synthetic book_navigation category"
            );
            if cat_name == "kindle_title_metadata"
                && let Some(entries) = cat.field(258).and_then(IonValue::as_list)
            {
                for entry in entries {
                    if let Some(key) = entry.field(492).and_then(IonValue::as_str) {
                        assert!(
                            !matches!(
                                key,
                                "title_sort"
                                    | "author_sort"
                                    | "series_name"
                                    | "series_position"
                                    | "subject"
                            ),
                            "non-standard $490 kindle_title_metadata key: {key}"
                        );
                    }
                }
            }
        }
    }

    // 3. $593 format_capabilities must declare kfxgen.textBlock v1 iff any $145 content entity exists
    let has_content_145 = kfx.entities.iter().any(|e| e.ftype == 145);
    let has_textblock_cap = kfx.format_capabilities.as_list().is_some_and(|caps| {
        caps.iter().any(|c| {
            c.field(492).and_then(IonValue::as_str) == Some("kfxgen.textBlock")
                && c.field(5).and_then(IonValue::as_i64) == Some(1)
        })
    });
    assert_eq!(
        has_textblock_cap, has_content_145,
        "kfxgen.textBlock capability ({has_textblock_cap}) must match presence of $145 content entities ({has_content_145})"
    );

    // 4. Index sections, storylines, resources, fonts, raw media, raw fonts
    let mut sections_set = HashSet::new();
    let mut storylines_set = HashSet::new();
    let mut resources_set = HashSet::new();
    let mut raw_media_set = HashSet::new();
    let mut raw_fonts_set = HashSet::new();

    for ent in &kfx.entities {
        match ent.ftype {
            260 => {
                if let Some(fid) = ent.fid {
                    sections_set.insert(fid);
                }
            }
            259 => {
                if let Some(fid) = ent.fid {
                    storylines_set.insert(fid);
                }
            }
            164 => {
                if let Some(fid) = ent.fid {
                    resources_set.insert(fid);
                }
            }
            417 => {
                if let Some(fid) = ent.fid {
                    let non_empty = match &ent.payload {
                        EntityPayload::Raw(b) => !b.is_empty(),
                        EntityPayload::RawBlob(b) => !b.is_empty(),
                        EntityPayload::Ion(_) | EntityPayload::EncodedIon(_) => false,
                    };
                    assert!(non_empty, "empty $417 raw media entity fid={fid}");
                    raw_media_set.insert(fid);
                }
            }
            418 => {
                if let Some(fid) = ent.fid {
                    let non_empty = match &ent.payload {
                        EntityPayload::Raw(b) => !b.is_empty(),
                        EntityPayload::RawBlob(b) => !b.is_empty(),
                        EntityPayload::Ion(_) | EntityPayload::EncodedIon(_) => false,
                    };
                    assert!(non_empty, "empty $418 raw font entity fid={fid}");
                    raw_fonts_set.insert(fid);
                }
            }
            _ => {}
        }
    }

    // 5. Every $260 section references at most 1 distinct $259 storyline across its $141 templates
    for ent in kfx.entities.iter().filter(|e| e.ftype == 260) {
        let EntityPayload::Ion(val) = &ent.payload else {
            panic!("$260 section must be Ion");
        };
        let templates = val
            .field(141)
            .and_then(IonValue::as_list)
            .expect("$260 section missing $141 page_templates");
        assert!(!templates.is_empty(), "$260 section has empty $141");
        let mut story_refs = BTreeSet::new();
        for tpl in templates {
            collect_field_symbols(tpl, 176, &mut story_refs);
        }
        assert!(
            story_refs.len() <= 1,
            "$260 section {:?} references multiple storylines: {story_refs:?}",
            ent.fid
        );
        for story_sid in story_refs {
            assert!(
                storylines_set.contains(&story_sid),
                "$260 section references missing $259 storyline sid={story_sid}"
            );
        }
        // Amazon KFX layout invariants:
        // - `$156: $438` (`facing_page`) MUST have no `$66`/`$67`/`$140` on PT and EXACTLY 2 `scale_fit` children in `$259`.
        // - `$656: true` (`yj.enable_connected_dps`) MUST use `$156: $323` and EXACTLY 1 `scale_fit` child in `$259`.
        for tpl in templates {
            let layout = tpl.field(156).and_then(IonValue::as_symbol);
            if layout == Some(438) {
                assert!(
                    tpl.field(66).is_none() && tpl.field(67).is_none() && tpl.field(140).is_none(),
                    "$438 facing_page PT must not carry $66/$67/$140"
                );
                let story_sid = tpl.field(176).and_then(IonValue::as_symbol).unwrap();
                let story = kfx.entity_ion(259, story_sid).unwrap();
                let children = story.field(146).and_then(IonValue::as_list).unwrap();
                assert_eq!(
                    children.len(),
                    2,
                    "$438 facing_page storyline must have exactly 2 children"
                );
                for child in children {
                    assert_eq!(
                        child.field(156).and_then(IonValue::as_symbol),
                        Some(326),
                        "$438 child must use $326 scale_fit"
                    );
                }
            } else if tpl.field(656) == Some(&IonValue::Bool(true)) {
                assert_eq!(
                    layout,
                    Some(323),
                    "Connected Page Spread ($656) PT must use $323 vertical"
                );
                let story_sid = tpl.field(176).and_then(IonValue::as_symbol).unwrap();
                let story = kfx.entity_ion(259, story_sid).unwrap();
                let children = story.field(146).and_then(IonValue::as_list).unwrap();
                assert_eq!(
                    children.len(),
                    1,
                    "Connected Page Spread storyline must have exactly 1 child"
                );
            }
        }
    }

    assert_kfx_resources_and_fonts(kfx, &resources_set, &raw_media_set, &raw_fonts_set);
    assert_kfx_positions_and_nav(kfx, &sections_set);
}
