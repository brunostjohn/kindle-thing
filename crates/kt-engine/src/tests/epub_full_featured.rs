//! End-to-end test verifying all reflowable EPUB KFX extensions, styles, and sidecars.

use super::{
    epub_full_featured_fixture::build_kitchen_sink_epub,
    kfx_audit::{
        assert_kfx_spec_invariants, ion_contains_string, ion_has_field, ion_has_field_sym,
    },
};
use crate::{
    books::{ConvertJob, convert},
    ion::IonValue,
    kfx::{EntityPayload, KfxContainer},
};
use std::fs;
use uuid::Uuid;

#[test]
fn full_featured_reflowable_epub_emits_all_kfx_extensions_and_sidecars() {
    let root = std::env::temp_dir().join(format!("kt-rich-epub-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let epub_path = build_kitchen_sink_epub(&root);

    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: epub_path,
        title: "The Grand KFX Atlas".into(),
        author: "Elena Vance".into(),
        asin: "B09TEST123".into(),
        ..Default::default()
    };
    let out_dir = root.join("out");
    let res = convert(&job, &out_dir, |_, _, _| {}).unwrap();
    let data = fs::read(&res.output).unwrap();
    let kfx = KfxContainer::deserialize(&data).unwrap();

    // Verify $262 embedded font + $418 raw font
    assert!(kfx.entities.iter().any(|e| e.ftype == 262));
    assert!(kfx.entities.iter().any(|e| e.ftype == 418));
    // Verify $692 path_bundle (for inline SVG KVG + MathML)
    assert!(kfx.entities.iter().any(|e| e.ftype == 692));
    // Verify $756 ruby_content
    assert!(kfx.entities.iter().any(|e| e.ftype == 756));
    // Verify $585 features: yj_ruby, yj_mathml, yj_table, yj.illustrated_layout
    let feats_ion = kfx
        .root_ion(585)
        .unwrap()
        .field(590)
        .unwrap()
        .as_list()
        .unwrap();
    let feat_names: Vec<&str> = feats_ion
        .iter()
        .filter_map(|f| f.field(492).and_then(IonValue::as_str))
        .collect();
    assert!(feat_names.contains(&"yj_ruby"));
    assert!(feat_names.contains(&"yj_mathml"));
    assert!(feat_names.contains(&"yj_table"));
    assert!(feat_names.contains(&"yj.illustrated_layout"));
    // Verify $490 rich metadata & book_navigation.pages
    let cats = kfx
        .root_ion(490)
        .unwrap()
        .field(491)
        .unwrap()
        .as_list()
        .unwrap();
    let title_cat = cats
        .iter()
        .find(|c| c.field(495).and_then(IonValue::as_str) == Some("kindle_title_metadata"))
        .unwrap();
    let title_entries = title_cat.field(258).unwrap().as_list().unwrap();
    let meta_val = |key: &str| {
        title_entries
            .iter()
            .find(|e| e.field(492).and_then(IonValue::as_str) == Some(key))
            .and_then(|e| e.field(307).and_then(IonValue::as_str))
    };
    assert_eq!(meta_val("publisher"), Some("Kindle Thing Press"));
    assert_eq!(meta_val("illustrator"), Some("Sora Takahashi"));
    assert_eq!(meta_val("issue_date"), Some("2026-05-01"));
    assert_eq!(
        meta_val("title_pronunciation"),
        Some("Grand KFX Atlas, The")
    );
    assert_eq!(meta_val("author_pronunciation"), Some("Vance, Elena"));
    assert_eq!(meta_val("cde_content_type"), Some("EBOK"));
    assert!(
        !cats
            .iter()
            .any(|c| c.field(495).and_then(IonValue::as_str) == Some("book_navigation")),
        "$490 must not emit synthetic book_navigation category"
    );
    // Verify $389 nav containers include page_list ($237) and landmarks ($236 with $400 loi & $401 lot)
    let nav_orders = kfx.root_ion(389).unwrap().as_list().unwrap();
    let nav_list = nav_orders[0].field(392).unwrap().as_list().unwrap();
    let nav_types: Vec<u32> = nav_list
        .iter()
        .filter_map(|nc| {
            let inner = match nc {
                IonValue::Annotated(_, b) => b.as_ref(),
                o => o,
            };
            inner.field(235).and_then(IonValue::as_symbol)
        })
        .collect();
    assert!(nav_types.contains(&237), "missing $237 page_list");
    assert!(nav_types.contains(&236), "missing $236 landmarks");
    let landmarks_nc = nav_list
        .iter()
        .map(|nc| match nc {
            IonValue::Annotated(_, b) => b.as_ref(),
            o => o,
        })
        .find(|nc| nc.field(235).and_then(IonValue::as_symbol) == Some(236))
        .unwrap();
    let lm_kinds: Vec<u32> = landmarks_nc
        .field(247)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .filter_map(|u| {
            let inner = match u {
                IonValue::Annotated(_, b) => b.as_ref(),
                o => o,
            };
            inner.field(238).and_then(IonValue::as_symbol)
        })
        .collect();
    assert!(lm_kinds.contains(&400), "missing $400 loi landmark");
    assert!(lm_kinds.contains(&401), "missing $401 lot landmark");
    assert!(
        !lm_kinds.contains(&408),
        "invalid $408 End-of-Book landmark must not be emitted"
    );
    // Verify $538 accessibility semantic_groups ($855/$856)
    assert!(kfx.root_ion(538).unwrap().field(855).is_some());

    // Deep Ion audit of storylines ($259), styles ($157), sections ($260), and full KFX spec invariants
    assert_kfx_spec_invariants(&kfx);
    let stories: Vec<&IonValue> = kfx
        .entities
        .iter()
        .filter(|e| e.ftype == 259)
        .filter_map(|e| match &e.payload {
            EntityPayload::Ion(v) => Some(v),
            _ => None,
        })
        .collect();
    let styles: Vec<&IonValue> = kfx
        .entities
        .iter()
        .filter(|e| e.ftype == 157)
        .filter_map(|e| match &e.payload {
            EntityPayload::Ion(v) => Some(v),
            _ => None,
        })
        .collect();
    let sections: Vec<&IonValue> = kfx
        .entities
        .iter()
        .filter(|e| e.ftype == 260)
        .filter_map(|e| match &e.payload {
            EntityPayload::Ion(v) => Some(v),
            _ => None,
        })
        .collect();

    assert!(
        stories.iter().any(|s| ion_has_field_sym(s, 616, 617)),
        "missing $616:$617 footnote popup ref"
    );
    assert!(
        stories
            .iter()
            .any(|s| ion_has_field_sym(s, 615, 281) && ion_has_field_sym(s, 183, 455)),
        "missing $615:$281 + $183:$455 footnote target"
    );
    assert!(
        stories.iter().any(|s| ion_has_field_sym(s, 615, 280)),
        "missing $615:$280 sidebar"
    );
    assert!(
        stories.iter().any(|s| ion_has_field_sym(s, 615, 453)),
        "missing $615:$453 caption"
    );
    assert!(
        stories
            .iter()
            .any(|s| ion_has_field(s, 757) && ion_has_field(s, 758)),
        "missing $757/$758 ruby reference in storyline"
    );
    let ruby_entity = kfx
        .entities
        .iter()
        .find(|e| e.ftype == 756)
        .and_then(|e| match &e.payload {
            EntityPayload::Ion(v) => Some(v),
            _ => None,
        })
        .unwrap();
    assert!(
        ion_contains_string(ruby_entity, "かんじ"),
        "ruby_content $756 missing furigana text かんじ"
    );
    assert!(
        stories.iter().any(|s| ion_has_field_sym(s, 159, 272)),
        "missing $159:$272 KVG vector graphic in storyline"
    );
    assert!(
        stories
            .iter()
            .any(|s| ion_has_field_sym(s, 615, 688) && ion_has_field_sym(s, 615, 689)),
        "missing $615:$688/$689 MathML in storyline"
    );
    assert!(
        stories.iter().any(|s| ion_has_field_sym(s, 684, 441)),
        "missing $684:$441 pan_zoom_viewer"
    );
    assert!(
        stories.iter().any(|s| ion_has_field_sym(s, 100, 345)),
        "missing $100:$345 upper-roman list style"
    );
    assert!(
        stories.iter().any(|s| ion_has_field(s, 821)),
        "missing $821 table_metadata"
    );

    assert!(
        styles
            .iter()
            .any(|s| ion_has_field(s, 125) && ion_has_field(s, 126)),
        "missing $125/$126 drop cap style"
    );
    assert!(
        styles
            .iter()
            .any(|s| ion_has_field(s, 622) && ion_has_field(s, 623)),
        "missing $622/$623 first-line small caps style"
    );
    assert!(
        styles.iter().any(|s| {
            ion_has_field(s, 479)
                && ion_has_field(s, 482)
                && ion_has_field(s, 483)
                && ion_has_field_sym(s, 484, 487)
        }),
        "missing $479/$482/$483/$484:$487 rasterized gradient background_image style"
    );
    assert!(
        styles.iter().any(|s| ion_has_field(s, 71)),
        "expected native $71 fill_gradient on $157 style for linear/radial CSS gradient"
    );
    assert!(
        kfx.entities.iter().any(|e| e.ftype == 263),
        "expected top-level $263 gradient entity"
    );
    assert!(
        styles
            .iter()
            .any(|s| (459..=462).all(|sid| ion_has_field(s, sid))),
        "missing $459-$462 border-radius styles"
    );
    assert!(
        styles.iter().any(|s| ion_has_field(s, 496)),
        "missing $496 box-shadow style"
    );
    assert!(
        styles
            .iter()
            .any(|s| s.field(148).and_then(IonValue::as_i64) == Some(2)),
        "missing $148 colspan=2 style"
    );
    assert!(
        styles.iter().any(|s| ion_has_field_sym(s, 140, 59)),
        "missing $140:$59 float-left style"
    );
    assert!(
        styles.iter().any(|s| ion_has_field_sym(s, 554, 328)),
        "missing $554 overline style"
    );
    assert!(
        styles
            .iter()
            .any(|s| matches!(s.field(45), Some(IonValue::Bool(true)))),
        "missing $45:true white-space nowrap (no_break) style"
    );
    assert!(
        !styles.iter().any(|s| ion_has_field(s, 716)),
        "invalid $716:$715 must not be emitted on $157 styles"
    );
    assert!(
        styles.iter().any(|s| ion_has_field_sym(s, 569, 570)),
        "missing $569:$570 word-break break-all style"
    );
    assert!(
        styles.iter().any(|s| ion_has_field_sym(s, 674, 676)),
        "missing $674:$676 bidi isolate style"
    );
    assert!(
        sections
            .iter()
            .any(|s| ion_has_field(s, 645) && ion_has_field(s, 56) && ion_has_field(s, 57)),
        "missing Amazon full-bleed Illustrated Layout page template in $260 section"
    );
    assert!(
        styles
            .iter()
            .any(|s| s.field(639) == Some(&IonValue::dec_int(100)) && ion_has_field(s, 52)),
        "missing s_il_body $157 style with +100% user margins and top clearance"
    );

    // Verify generated sidecars (lockscreen cover thumbnail + X-Ray .asc + Word Wise .kll)
    let sidecars_dir = out_dir.join("sidecars");
    assert!(
        sidecars_dir
            .join("thumbnail_B09TEST123_EBOK_portrait.jpg")
            .is_file()
    );
    assert!(sidecars_dir.join("XRAY.entities.B09TEST123.asc").is_file());
    assert!(
        sidecars_dir
            .join("LanguageLayer.en.B09TEST123.kll")
            .is_file()
    );

    let _ = fs::remove_dir_all(root);
}
