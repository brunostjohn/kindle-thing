use super::{
    assert_page_exclusive_and_valid_eids, feature_names, make_page, meta_entries, unwrap_ann,
};
use crate::{
    kfx::KfxContainer,
    kfx_comic::{
        ComicKfxOptions, ComicPageAnnotations, SID_ENTITY_MAP, SID_RAW_MEDIA,
        write_comic_kfx_with_options,
    },
};
use image::RgbImage;
use kt_core::settings::ComicPanelMode;
use kt_ion::IonValue;
use kt_media::images::{MediaBlob, PreparedPage, encode_opaque_jpeg_rgb};
use std::fs;
use uuid::Uuid;

#[test]
fn cover_page_supports_hdv_tiling_with_sd_fallback_and_optional_dep() {
    let dir = std::env::temp_dir().join(format!("kindle-comic-hdv-cover-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let out = dir.join("hdv-cover.kfx");

    let mut pages = vec![
        make_page(2200, 1600, false, Some("Cover")),
        make_page(600, 900, false, None),
    ];
    let opts = ComicKfxOptions {
        panel_mode: ComicPanelMode::VirtualPanels,
        hdv_tiles: true,
        hdv_tile_threshold: 1920,
        hdv_tile_size: 512,
        hdv_tile_padding: 4,
        thumbnails: true,
        ..Default::default()
    };
    write_comic_kfx_with_options(
        &mut pages,
        &out,
        "HDV Cover Comic",
        "Author",
        "ltr",
        &Uuid::new_v4().to_string(),
        None,
        &opts,
        |_, _| {},
    )
    .unwrap();

    let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
    assert!(feature_names(&c).contains(&"yj_hdv".to_owned()));

    // Primary cover `e0` keeps monolithic SD `<= 1920px` `$165` JPEG AND links `$635: [e0-hd]`
    let e0_sid = c.symtab.lookup("e0").unwrap();
    let e0 = c.entity_ion(164, e0_sid).unwrap();
    let sd_loc = e0.field(165).and_then(IonValue::as_str).unwrap();
    assert_eq!(sd_loc, "resource/rsrc0");
    assert!(e0.field(422).and_then(IonValue::as_i64).unwrap() <= 1920);
    assert!(e0.field(423).and_then(IonValue::as_i64).unwrap() <= 1920);
    let sd_raw_sid = c.symtab.lookup(sd_loc).unwrap();
    let sd_raw = c.entity_raw(SID_RAW_MEDIA, sd_raw_sid).unwrap();
    let sd_img = image::load_from_memory(sd_raw).unwrap();
    assert!(sd_img.width() <= 1920 && sd_img.height() <= 1920);

    let e0_hd_sid = c.symtab.lookup("e0-hd").unwrap();
    assert_eq!(
        e0.field(635).and_then(IonValue::as_list).unwrap(),
        &[IonValue::Symbol(e0_hd_sid)]
    );
    let e0_hd = c.entity_ion(164, e0_hd_sid).unwrap();
    assert!(e0_hd.field(636).is_some());
    assert_eq!(e0_hd.field(422).and_then(IonValue::as_i64), Some(2200));
    assert_eq!(e0_hd.field(423).and_then(IonValue::as_i64), Some(1600));

    // Cover section `c0` lists `e0-hd` in `$255` optional_dependencies in `$419`
    let c0_sid = c.symtab.lookup("c0").unwrap();
    let deps = c
        .root_ion(SID_ENTITY_MAP)
        .unwrap()
        .field(253)
        .unwrap()
        .as_list()
        .unwrap();
    let c0_opt_deps: Vec<u32> = deps
        .iter()
        .filter(|d| d.field(155).and_then(IonValue::as_symbol) == Some(c0_sid))
        .filter_map(|d| d.field(255).and_then(IonValue::as_list))
        .flat_map(|list| list.iter().filter_map(IonValue::as_symbol))
        .collect();
    assert_eq!(c0_opt_deps, vec![e0_hd_sid]);

    // `$490 cover_image` stays `"e0"`
    let title_meta = meta_entries(&c, "kindle_title_metadata");
    let cover_img_val = title_meta
        .iter()
        .find(|(k, _)| k == "cover_image")
        .and_then(|(_, v)| v.as_str());
    assert_eq!(cover_img_val, Some("e0"));

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn emits_spec_compliant_page_list_and_page_exclusive_labeling_for_single_facing_and_dual() {
    let dir = std::env::temp_dir().join(format!("kindle-comic-pagelist-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();

    // 1. Single-page comic (facing_pages = false): 3 pages -> "1", "2", "3" on $351
    {
        let out = dir.join("single.kfx");
        let mut pages = vec![
            make_page(600, 900, false, Some("Cover")),
            make_page(600, 900, false, Some("Page 2")),
            make_page(600, 900, false, None),
        ];
        write_comic_kfx_with_options(
            &mut pages,
            &out,
            "Single Page Comic",
            "Author",
            "ltr",
            &Uuid::new_v4().to_string(),
            None,
            &ComicKfxOptions::plain_single_pages(),
            |_, _| {},
        )
        .unwrap();
        let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
        let pl_eids = assert_page_exclusive_and_valid_eids(&c, 351, 3);
        let loc_eids: Vec<i64> = c.root_ion(550).unwrap().as_list().unwrap()[0]
            .field(182)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .map(|l| l.field(155).unwrap().as_i64().unwrap())
            .collect();
        assert_eq!(pl_eids, loc_eids);
    }

    // 2. Facing-page spread + Connected DPS + trailing single page
    {
        let out = dir.join("facing.kfx");
        let mut pages = vec![
            make_page(600, 900, false, Some("Cover")),
            make_page(600, 900, false, Some("Ch 1")),
            make_page(600, 900, false, None),
            make_page(1200, 900, false, None), // wide DPS
            make_page(600, 900, false, None),  // unpaired trailing single
        ];
        let opts = ComicKfxOptions {
            panel_mode: ComicPanelMode::VirtualPanels,
            facing_pages: true,
            thumbnails: true,
            ..Default::default()
        };
        write_comic_kfx_with_options(
            &mut pages,
            &out,
            "Facing Comic",
            "Author",
            "rtl",
            &Uuid::new_v4().to_string(),
            None,
            &opts,
            |_, _| {},
        )
        .unwrap();
        let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
        let pl_eids = assert_page_exclusive_and_valid_eids(&c, 351, 5);
        let l1_sid = c.symtab.lookup("l1").unwrap();
        let l1_children = c
            .entity_ion(259, l1_sid)
            .unwrap()
            .field(146)
            .unwrap()
            .as_list()
            .unwrap();
        assert_eq!(l1_children.len(), 2);
        assert_eq!(
            pl_eids[1],
            l1_children[0].field(155).unwrap().as_i64().unwrap()
        );
        assert_eq!(
            pl_eids[2],
            l1_children[1].field(155).unwrap().as_i64().unwrap()
        );
        let loc_eids: Vec<i64> = c.root_ion(550).unwrap().as_list().unwrap()[0]
            .field(182)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .map(|l| l.field(155).unwrap().as_i64().unwrap())
            .collect();
        assert_eq!(pl_eids, loc_eids);
    }

    // 3. Opt-in Kindle Magazine (`is_magazine: true`) dual reading order ($351 reflow + $701 fixed)
    {
        let out = dir.join("dual-magz.kfx");
        let mut pages = vec![
            make_page(600, 900, false, None),
            make_page(600, 900, false, None),
            make_page(600, 900, false, None),
        ];
        let opts = ComicKfxOptions {
            panel_mode: ComicPanelMode::Off,
            facing_pages: true,
            thumbnails: false,
            is_magazine: true,
            page_annotations: vec![
                ComicPageAnnotations {
                    reflow_text: Some("Cover text".into()),
                    ..Default::default()
                },
                ComicPageAnnotations {
                    reflow_text: Some("Page 2 text".into()),
                    ..Default::default()
                },
                ComicPageAnnotations {
                    reflow_text: Some("Page 3 text".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        write_comic_kfx_with_options(
            &mut pages,
            &out,
            "Dual Magazine",
            "Author",
            "ltr",
            &Uuid::new_v4().to_string(),
            None,
            &opts,
            |_, _| {},
        )
        .unwrap();
        let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
        assert!(feature_names(&c).contains(&"multiple_reading_orders-switchable".to_owned()));
        assert!(c.root_ion(538).unwrap().field(702).is_some());
        let _ = assert_page_exclusive_and_valid_eids(&c, 701, 3);
        let reflow_order = c
            .root_ion(389)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .find(|o| o.field(178).and_then(IonValue::as_symbol) == Some(351))
            .unwrap();
        let reflow_has_pl = reflow_order
            .field(392)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .map(unwrap_ann)
            .any(|nc| nc.field(235).and_then(IonValue::as_symbol) == Some(237));
        assert!(
            !reflow_has_pl,
            "$351 reflow nav must not duplicate fixed $237 page_list"
        );
    }

    // 4. Default PDOC/EBOK book (`is_magazine: false`) with Guided View panels + `reflow_text`
    {
        let out = dir.join("pdoc-single-order.kfx");
        let mut pages = vec![
            make_page(600, 900, false, Some("Cover")),
            make_page(600, 900, true, Some("Chapter 1")),
            make_page(600, 900, true, None),
        ];
        let opts = ComicKfxOptions {
            panel_mode: ComicPanelMode::GuidedView,
            facing_pages: true,
            thumbnails: true,
            page_annotations: vec![
                ComicPageAnnotations {
                    reflow_text: Some("Cover text".into()),
                    ..Default::default()
                },
                ComicPageAnnotations {
                    reflow_text: Some("Page 2 text".into()),
                    ..Default::default()
                },
                ComicPageAnnotations {
                    reflow_text: Some("Page 3 text".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        write_comic_kfx_with_options(
            &mut pages,
            &out,
            "Regular FXL Guided View Comic",
            "Author",
            "ltr",
            &Uuid::new_v4().to_string(),
            None,
            &opts,
            |_, _| {},
        )
        .unwrap();
        let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
        assert!(!feature_names(&c).contains(&"multiple_reading_orders-switchable".to_owned()));
        assert!(feature_names(&c).contains(&"yj_publisher_panels".to_owned()));
        assert!(c.root_ion(538).unwrap().field(702).is_none());
        assert_eq!(
            c.root_ion(538)
                .unwrap()
                .field(169)
                .unwrap()
                .as_list()
                .unwrap()
                .len(),
            1
        );
        assert!(c.symtab.lookup("s_reflow_text").is_none());
        assert!(c.symtab.lookup("s_gv_0").is_some());
        let _ = assert_page_exclusive_and_valid_eids(&c, 351, 3);
    }

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn webtoon_scroll_emits_int_capability_without_fixed_layout_preemption() {
    let dir = std::env::temp_dir().join(format!("kindle-wt-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let out = dir.join("webtoon.kfx");
    let jpg = encode_opaque_jpeg_rgb(&RgbImage::new(800, 1200), 80).unwrap();
    let mut pages = vec![
        PreparedPage {
            blob: MediaBlob::Memory(jpg.clone()),
            width: 800,
            height: 1200,
            source_bytes: jpg.len() as u64,
            bytes: jpg.len() as u64,
            color: true,
            format: "jpg".into(),
            psnr: 99.0,
            chapter: None,
            source_page_index: 0,
            was_split: false,
            was_webtoon_sliced: false,
            has_rst_marker: false,
        },
        PreparedPage {
            blob: MediaBlob::Memory(jpg.clone()),
            width: 800,
            height: 1200,
            source_bytes: jpg.len() as u64,
            bytes: jpg.len() as u64,
            color: true,
            format: "jpg".into(),
            psnr: 99.0,
            chapter: None,
            source_page_index: 1,
            was_split: false,
            was_webtoon_sliced: false,
            has_rst_marker: false,
        },
    ];
    let opts = ComicKfxOptions {
        webtoon_scroll: true,
        panel_mode: ComicPanelMode::GuidedView,
        ..Default::default()
    };
    write_comic_kfx_with_options(
        &mut pages,
        &out,
        "Webtoon Strip",
        "Author",
        "ltr",
        &Uuid::new_v4().to_string(),
        None,
        &opts,
        |_, _| {},
    )
    .unwrap();
    let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
    let cap_entries = meta_entries(&c, "kindle_capability_metadata");
    assert!(
        cap_entries
            .iter()
            .any(|(k, v)| k == "yj_forced_continuous_scroll" && v.as_i64() == Some(1)),
        "WebtoonsReadingViewController requires integer capability yj_forced_continuous_scroll=1"
    );
    assert!(
        !cap_entries.iter().any(|(k, _)| k == "yj_fixed_layout"),
        "yj_fixed_layout must be omitted so GenericFixedFormatViewController does not preempt WebtoonsReadingViewController"
    );
    assert!(
        !cap_entries.iter().any(|(k, _)| k == "yj_publisher_panels"),
        "yj_publisher_panels must be omitted so GuidedViewController does not preempt WebtoonsReadingViewController"
    );
    let _ = fs::remove_dir_all(dir);
}
