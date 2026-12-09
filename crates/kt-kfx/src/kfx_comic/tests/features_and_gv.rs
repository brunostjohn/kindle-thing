use super::{
    assert_all_styles_referenced, assert_ascending_eid_pid_maps, assert_no_inline_gv_style_props,
    assert_thumb_scrubber_nav_icons, collect_tree_eids, feature_names, lookup_gv_style, make_page,
    meta_entries,
};
use crate::{
    kfx::KfxContainer,
    kfx_comic::{
        ComicExtraMetadata, ComicKfxOptions, ComicPageAnnotations, ComicTextPopup,
        write_comic_kfx_with_options,
    },
};
use kt_core::settings::ComicPanelMode;
use kt_ion::{IonValue, SID_VERSION};
use kt_media::panels::PanelRect;
use std::fs;
use uuid::Uuid;

#[test]
fn emits_virtual_panels_facing_spreads_thumbnails_autocrop_and_conditional_orientation() {
    let dir = std::env::temp_dir().join(format!("kindle-comic-vp-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let out = dir.join("manga.kfx");

    let mut pages = vec![
        make_page(600, 900, false, Some("Cover")),
        make_page(600, 900, false, Some("Chapter 1")),
        make_page(600, 900, false, None),
        make_page(1200, 900, false, None), // wide DPS
    ];
    let opts = ComicKfxOptions {
        panel_mode: ComicPanelMode::VirtualPanels,
        facing_pages: true,
        thumbnails: true,
        auto_crop: true,
        auto_contrast: true,
        extra_metadata: ComicExtraMetadata {
            publisher: Some("Shueisha".into()),
            description: Some("A manga test.".into()),
            ..Default::default()
        },
        ..Default::default()
    };

    let id = Uuid::new_v4().to_string();
    write_comic_kfx_with_options(
        &mut pages,
        &out,
        "Test Manga",
        "Author A",
        "rtl",
        &id,
        Some("B08TEST001"),
        &opts,
        |_, _| {},
    )
    .unwrap();

    let data = fs::read(&out).unwrap();
    let c = KfxContainer::deserialize(&data).unwrap();
    let feats = feature_names(&c);
    assert!(feats.contains(&"yj_non_pdf_fixed_layout".to_owned()));
    assert!(feats.contains(&"yj_facing_page".to_owned()));
    assert!(feats.contains(&"yj_double_page_spread".to_owned()));
    assert!(feats.contains(&"yj_thumbnails_present".to_owned()));
    assert!(!feats.contains(&"yj.conditional_structure".to_owned()));
    assert!(feats.contains(&"yj_direction_rtl".to_owned()));
    assert!(!feats.contains(&"yj_publisher_panels".to_owned()));

    // Cover (c0), paired facing spread p1+p2 (c1), wide connected DPS p3 (c2) => 3 sections
    let secs = c
        .root_ion(258)
        .and_then(|m| m.field(169))
        .and_then(IonValue::as_list)
        .unwrap()[0]
        .field(170)
        .and_then(IonValue::as_list)
        .unwrap();
    assert_eq!(secs.len(), 3);

    // Verify c1 is a real Amazon 2-child `$438 facing_page` section
    let c1_sid = secs[1].as_symbol().unwrap();
    let c1 = c.entity_ion(260, c1_sid).unwrap();
    let tpls1 = c1.field(141).and_then(IonValue::as_list).unwrap();
    assert_eq!(tpls1.len(), 1);
    assert_eq!(tpls1[0].field(434).and_then(IonValue::as_symbol), Some(441));
    assert_eq!(tpls1[0].field(156).and_then(IonValue::as_symbol), Some(438));
    assert!(tpls1[0].field(66).is_none());
    assert!(tpls1[0].field(67).is_none());
    assert!(tpls1[0].field(140).is_none());
    assert!(tpls1[0].field(435).is_none());
    assert!(tpls1[0].field(645).is_none());
    assert_eq!(tpls1[0].field(668).and_then(IonValue::as_symbol), Some(441));
    let l1_sid = tpls1[0].field(176).and_then(IonValue::as_symbol).unwrap();
    let l1 = c.entity_ion(259, l1_sid).unwrap();
    let l1_children = l1.field(146).and_then(IonValue::as_list).unwrap();
    assert_eq!(l1_children.len(), 2);
    for child in l1_children {
        assert_eq!(child.field(156).and_then(IonValue::as_symbol), Some(326));
        assert_eq!(child.field(140).and_then(IonValue::as_symbol), Some(320));
        assert_eq!(child.field(66).and_then(IonValue::as_i64), Some(600));
        assert_eq!(child.field(67).and_then(IonValue::as_i64), Some(900));
    }

    // Verify Amazon Connected Page Spread (`$156: $323`, `$656: true`, `$655: 2`) on c2 with 1 scale_fit child
    let c2_sid = secs[2].as_symbol().unwrap();
    let c2 = c.entity_ion(260, c2_sid).unwrap();
    let dps_tpl = &c2.field(141).and_then(IonValue::as_list).unwrap()[0];
    assert_eq!(dps_tpl.field(156).and_then(IonValue::as_symbol), Some(323));
    assert_eq!(dps_tpl.field(656), Some(&IonValue::Bool(true)));
    assert_eq!(dps_tpl.field(655).and_then(IonValue::as_i64), Some(2));
    assert!(dps_tpl.field(66).is_none());
    assert!(dps_tpl.field(67).is_none());
    assert!(dps_tpl.field(140).is_none());
    let l2_sid = dps_tpl.field(176).and_then(IonValue::as_symbol).unwrap();
    let l2 = c.entity_ion(259, l2_sid).unwrap();
    let l2_children = l2.field(146).and_then(IonValue::as_list).unwrap();
    assert_eq!(l2_children.len(), 1);
    assert_eq!(
        l2_children[0].field(156).and_then(IonValue::as_symbol),
        Some(326)
    );
    assert!(c.root_ion(538).unwrap().field(645).is_none());

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn emits_guided_view_panels_hdv_tiles_text_popups_webtoon_scroll_and_dual_reading() {
    let dir = std::env::temp_dir().join(format!("kindle-comic-gv-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let out = dir.join("comic.kfx");

    let mut pages = vec![
        make_page(600, 900, false, None),
        make_page(2100, 1400, true, None), // triggers HDV tiling (>1920) + Guided View panels!
    ];
    let opts = ComicKfxOptions {
        panel_mode: ComicPanelMode::GuidedView,
        facing_pages: false,
        webtoon_scroll: true,
        hdv_tiles: true,
        hdv_tile_threshold: 1920,
        hdv_tile_size: 512,
        hdv_tile_padding: 4,
        thumbnails: true,
        page_annotations: vec![
            ComicPageAnnotations {
                reflow_text: Some("Cover page text".into()),
                ..Default::default()
            },
            ComicPageAnnotations {
                popups: vec![ComicTextPopup {
                    ordinal: 1,
                    source_rect: PanelRect {
                        x: 100,
                        y: 100,
                        width: 300,
                        height: 200,
                    },
                    popup_rect: PanelRect {
                        x: 80,
                        y: 80,
                        width: 420,
                        height: 260,
                    },
                    text: "Hello Kindle popup!".into(),
                    font_size_pt: 14,
                    bg_argb: 0x00FF_FFFF,
                    fg_argb: 0x0011_2233,
                }],
                reflow_text: Some("Page 2 speech bubble dialogue.".into()),
                ..Default::default()
            },
        ],
        extra_metadata: ComicExtraMetadata {
            publisher: Some("Test Publisher".into()),
            illustrator: Some("Test Illustrator".into()),
            series_name: Some("Ignored Series".into()),
            series_position: Some("1".into()),
            sort_title: Some("Guided Comic Sort".into()),
            author_sort: Some("Artist, Test".into()),
            tags: vec!["Action".into(), "Sci-Fi".into()],
            ..Default::default()
        },
        ..Default::default()
    };

    let id = Uuid::new_v4().to_string();
    write_comic_kfx_with_options(
        &mut pages,
        &out,
        "Guided Comic",
        "Artist",
        "ltr",
        &id,
        None,
        &opts,
        |_, _| {},
    )
    .unwrap();

    let data = fs::read(&out).unwrap();
    let c = KfxContainer::deserialize(&data).unwrap();
    let feats = feature_names(&c);
    assert!(feats.contains(&"yj_has_text_popups".to_owned()));
    assert!(!feats.contains(&"yj_publisher_panels".to_owned()));
    assert!(feats.contains(&"yj_hdv".to_owned()));
    assert!(feats.contains(&"yj_forced_continuous_scroll".to_owned()));
    assert!(!feats.contains(&"multiple_reading_orders-switchable".to_owned()));
    assert!(
        c.symtab.lookup("s_reflow_text").is_none(),
        "s_reflow_text must not be emitted when dual reading order is inactive"
    );

    let feat_version = |name: &str| -> Option<(i64, i64)> {
        c.root_ion(585)?
            .field(590)?
            .as_list()?
            .iter()
            .find(|e| e.field(492).and_then(IonValue::as_str) == Some(name))
            .and_then(|e| e.field(589))
            .and_then(|v| v.field(SID_VERSION))
            .and_then(|v| Some((v.field(587)?.as_i64()?, v.field(588)?.as_i64()?)))
    };
    assert_eq!(feat_version("yj_has_text_popups"), Some((1, 0)));
    assert_eq!(feat_version("yj_forced_continuous_scroll"), Some((1, 0)));

    let cap_meta = meta_entries(&c, "kindle_capability_metadata");
    assert!(
        cap_meta
            .iter()
            .any(|(k, v)| k == "yj_forced_continuous_scroll" && v.as_i64() == Some(1))
    );
    assert!(
        cap_meta
            .iter()
            .any(|(k, v)| k == "yj_has_text_popups" && v.as_i64() == Some(1))
    );
    assert!(
        cap_meta
            .iter()
            .any(|(k, v)| k == "continuous_popup_progression" && v.as_i64() == Some(1))
    );
    assert!(!cap_meta.iter().any(|(k, _)| k == "yj_publisher_panels"));
    let title_meta = meta_entries(&c, "kindle_title_metadata");
    for forbidden_key in [
        "series_name",
        "series_position",
        "title_sort",
        "author_sort",
        "subject",
        "periodicals_generation_V2",
    ] {
        assert!(
            !title_meta.iter().any(|(k, _)| k == forbidden_key),
            "non-standard metadata key `{forbidden_key}` must not be emitted in $490"
        );
    }
    assert!(
        title_meta
            .iter()
            .any(|(k, v)| k == "title_pronunciation" && v.as_str() == Some("Guided Comic Sort"))
    );
    assert!(
        title_meta
            .iter()
            .any(|(k, v)| k == "author_pronunciation" && v.as_str() == Some("Artist, Test"))
    );
    assert!(
        title_meta
            .iter()
            .any(|(k, v)| k == "publisher" && v.as_str() == Some("Test Publisher"))
    );
    assert!(
        title_meta
            .iter()
            .any(|(k, v)| k == "illustrator" && v.as_str() == Some("Test Illustrator"))
    );

    let doc = c.root_ion(538).unwrap();
    assert!(doc.field(665).is_none());
    assert!(doc.field(830).is_none());
    assert!(doc.field(702).is_none());
    let ro_list = doc.field(169).unwrap().as_list().unwrap();
    assert_eq!(ro_list.len(), 1);
    assert_eq!(
        ro_list[0].field(178).and_then(IonValue::as_symbol),
        Some(351)
    );
    let ro_secs: Vec<u32> = ro_list[0]
        .field(170)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .map(|s| s.as_symbol().unwrap())
        .collect();
    assert_eq!(
        ro_secs,
        vec![
            c.symtab.lookup("c0").unwrap(),
            c.symtab.lookup("c1").unwrap(),
        ]
    );

    assert_ascending_eid_pid_maps(&c);

    let l1_sid = c.symtab.lookup("l1").unwrap();
    let l1_root_items = c
        .entity_ion(259, l1_sid)
        .unwrap()
        .field(146)
        .unwrap()
        .as_list()
        .unwrap();
    let l1_items = if l1_root_items.len() == 1
        && l1_root_items[0].field(156).and_then(IonValue::as_symbol) == Some(326)
    {
        l1_root_items[0].field(146).unwrap().as_list().unwrap()
    } else {
        l1_root_items
    };
    let mut tree_eids = Vec::new();
    collect_tree_eids(l1_root_items, &mut tree_eids);
    assert!(
        tree_eids.windows(2).all(|w| w[0] < w[1]),
        "storyline `$146` EIDs must be strictly ascending in tree traversal order: {tree_eids:?}"
    );

    let popup_res_sid = c
        .symtab
        .lookup("e_popup_0")
        .expect("rasterized popup card resource e_popup_0");
    let popup_res = c
        .entity_ion(164, popup_res_sid)
        .expect("missing $164 for e_popup_0");
    assert_eq!(
        popup_res.field(161).and_then(IonValue::as_symbol),
        Some(285)
    );
    assert!(popup_res.field(422).is_some());
    assert!(popup_res.field(423).is_some());

    let mut seen_ordinals: Vec<i64> = Vec::new();
    let mut act_targets: Vec<i64> = Vec::new();
    let mut target_eids: Vec<i64> = Vec::new();
    let mut saw_popup_target = false;
    let mut saw_panel_target = false;
    for node in l1_items {
        if let Some(ord) = node.field(427).and_then(IonValue::as_i64) {
            assert_eq!(node.field(159).and_then(IonValue::as_symbol), Some(270));
            assert_no_inline_gv_style_props(node, "activation box");
            let (_, act_st) = lookup_gv_style(&c, node, "activation box");
            assert!(act_st.field(476).is_none());
            assert!(act_st.field(70).is_none());
            assert!(act_st.field(72).is_none());
            let act_list = node.field(426).unwrap().as_list().unwrap();
            act_targets.push(act_list[0].field(163).unwrap().as_i64().unwrap());
            seen_ordinals.push(ord);
        }
        if node.field(159).and_then(IonValue::as_symbol) == Some(439) {
            target_eids.push(node.field(155).unwrap().as_i64().unwrap());
            assert!(node.field(427).is_none());
            assert_no_inline_gv_style_props(node, "$439 zoom_target");
            let (_, tgt_st) = lookup_gv_style(&c, node, "$439 zoom_target");
            assert!(tgt_st.field(476).is_none());
            let children = node.field(146).unwrap().as_list().unwrap();
            assert_eq!(children.len(), 2);
            assert_eq!(
                children[0].field(159).and_then(IonValue::as_symbol),
                Some(270)
            );
            assert!(children[0].field(429).is_none());
            let (_, ph_st) = lookup_gv_style(&c, &children[0], "$439 zero-sized placeholder");
            assert_eq!(
                ph_st.field(56).and_then(|v| v.field(307)),
                Some(&IonValue::dec_int(0))
            );
            assert_eq!(
                ph_st.field(57).and_then(|v| v.field(307)),
                Some(&IonValue::dec_int(0))
            );
            let clip_box = &children[1];
            assert_eq!(clip_box.field(159).and_then(IonValue::as_symbol), Some(270));
            assert_no_inline_gv_style_props(clip_box, "$439 clip box");
            let (_, clip_st) = lookup_gv_style(&c, clip_box, "$439 clip box");
            assert_eq!(clip_st.field(476), Some(&IonValue::Bool(true)));
            let gc = clip_box.field(146).unwrap().as_list().unwrap();
            assert_eq!(gc.len(), 1);
            let img = &gc[0];
            assert_eq!(img.field(159).and_then(IonValue::as_symbol), Some(271));
            assert_no_inline_gv_style_props(img, "$439 inner image");
            let (_, img_st) = lookup_gv_style(&c, img, "$439 inner image");
            assert!(img_st.field(476).is_none());
            let res_sid = img.field(175).and_then(IonValue::as_symbol).unwrap();
            if res_sid == popup_res_sid {
                saw_popup_target = true;
            } else {
                saw_panel_target = true;
            }
        }
    }

    assert_all_styles_referenced(&c);
    let expected_ords: Vec<i64> = (1..=(seen_ordinals.len() as i64)).collect();
    assert_eq!(seen_ordinals, expected_ords);
    assert_eq!(act_targets, target_eids);
    assert!(saw_panel_target && saw_popup_target);
    assert_thumb_scrubber_nav_icons(&c);

    let e1_sid = c.symtab.lookup("e1").unwrap();
    let e1 = c.entity_ion(164, e1_sid).unwrap();
    assert!(e1.field(165).is_some(), "primary e1 must keep SD $165");
    assert!(e1.field(422).and_then(IonValue::as_i64).unwrap() <= 1920);
    let variants = e1.field(635).and_then(IonValue::as_list).unwrap();
    let e1_hd_sid = c.symtab.lookup("e1-hd").unwrap();
    assert_eq!(variants, &[IonValue::Symbol(e1_hd_sid)]);
    let e1_hd = c.entity_ion(164, e1_hd_sid).unwrap();
    assert!(e1_hd.field(636).is_some());
    assert_eq!(e1_hd.field(637).and_then(IonValue::as_i64), Some(512));
    assert_eq!(e1_hd.field(638).and_then(IonValue::as_i64), Some(512));
    assert_eq!(e1_hd.field(797).and_then(IonValue::as_i64), Some(4));

    assert!(!cap_meta.iter().any(|(k, _)| k == "yj_fixed_layout"));
    assert!(c.symtab.lookup("s_backdrop_0").is_none());
    assert!(c.symtab.lookup("e_panel_0").is_some());

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn pure_comic_guided_view_emits_publisher_panels_and_backdrop() {
    let dir = std::env::temp_dir().join(format!("kindle-comic-gv-only-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let out = dir.join("gv_only.kfx");

    let mut pages = vec![make_page(1000, 1400, true, Some("Ch 1"))];
    let opts = ComicKfxOptions {
        panel_mode: ComicPanelMode::GuidedView,
        ..Default::default()
    };
    let id = Uuid::new_v4().to_string();
    write_comic_kfx_with_options(
        &mut pages,
        &out,
        "Pure Guided Comic",
        "Artist",
        "ltr",
        &id,
        None,
        &opts,
        |_, _| {},
    )
    .unwrap();

    let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
    let feats = feature_names(&c);
    assert!(feats.contains(&"yj_publisher_panels".to_owned()));
    assert!(!feats.contains(&"yj_has_text_popups".to_owned()));
    let doc = c.root_ion(538).unwrap();
    assert_eq!(doc.field(665).and_then(IonValue::as_symbol), Some(666));
    let backdrop_sid = c.symtab.lookup("s_backdrop_0").expect("s_backdrop_0");
    let backdrop_ion = c.entity_ion(157, backdrop_sid).unwrap();
    assert!(backdrop_ion.field(70).and_then(IonValue::as_i64).unwrap() >= 0xFF00_0000);
    assert!(backdrop_ion.field(19).is_none());

    let _ = fs::remove_dir_all(dir);
}
