use super::{feature_names, make_page};
use crate::{
    kfx::{EntityPayload, KfxContainer},
    kfx_comic::{
        ComicKfxOptions, PrecomputedPageAssets, SID_ENTITY_MAP, SID_RAW_MEDIA,
        generate_hdv_tiles_from_luma, generate_page_thumbnail_from_luma,
        generate_page_thumbnail_from_rgb, write_comic_kfx_with_options,
        write_comic_kfx_with_options_cancellable,
    },
};
use image::{Rgb, RgbImage};
use kt_core::settings::{ComicPanelMode, Settings};
use kt_ion::IonValue;
use kt_media::{
    images::{CANCELLED_ERROR_MARKER, MediaBlob, MediaSpool, PreparedPage, encode_opaque_jpeg_rgb},
    panels::detect_panels_from_luma,
};
use std::{
    fs,
    sync::{Mutex, atomic::AtomicBool},
};
use uuid::Uuid;

#[test]
fn hdv_tiles_reconstruct_exact_pixels_and_odd_facing_emits_blank_spacer() {
    let dir = std::env::temp_dir().join(format!("kindle-comic-hdv-stitch-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let out = dir.join("hdv.kfx");

    // Create a 2200x1400 four-quadrant color image so every tile has distinct RGB
    let (orig_w, orig_h) = (2200u32, 1400u32);
    let mut img = RgbImage::new(orig_w, orig_h);
    for y in 0..orig_h {
        for x in 0..orig_w {
            let px = match (x >= orig_w / 2, y >= orig_h / 2) {
                (false, false) => Rgb([210, 40, 40]), // top-left red
                (true, false) => Rgb([40, 200, 50]),  // top-right green
                (false, true) => Rgb([40, 60, 215]),  // bottom-left blue
                (true, true) => Rgb([220, 200, 40]),  // bottom-right yellow
            };
            img.put_pixel(x, y, px);
        }
    }
    let jpg = encode_opaque_jpeg_rgb(&img, 95).unwrap();
    let bytes_len = jpg.len() as u64;
    let mut pages = vec![
        make_page(600, 900, false, Some("Cover")),
        PreparedPage {
            blob: MediaBlob::Memory(jpg),
            format: "jpg".into(),
            width: orig_w,
            height: orig_h,
            bytes: bytes_len,
            source_bytes: bytes_len,
            color: true,
            psnr: 0.0,
            chapter: None,
            source_page_index: 1,
            was_split: false,
            was_webtoon_sliced: false,
            has_rst_marker: false,
        },
        make_page(600, 900, false, None),
    ];

    let opts = ComicKfxOptions {
        panel_mode: ComicPanelMode::VirtualPanels,
        facing_pages: true,
        hdv_tiles: true,
        hdv_tile_threshold: 1920,
        hdv_tile_size: 512,
        hdv_tile_padding: 6,
        thumbnails: false,
        ..Default::default()
    };
    write_comic_kfx_with_options(
        &mut pages,
        &out,
        "HDV Stitch Test",
        "Tester",
        "rtl",
        &Uuid::new_v4().to_string(),
        None,
        &opts,
        |_, _| {},
    )
    .unwrap();

    let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
    let has_blank_spacer = c.entities.iter().any(|e| {
        e.ftype == 260
            && matches!(&e.payload, EntityPayload::Ion(v) if v
                .field(141)
                .and_then(IonValue::as_list)
                .is_some_and(|tpls| tpls.iter().any(|t| t.field(156).and_then(IonValue::as_symbol) == Some(432))))
    });
    assert!(
        !has_blank_spacer,
        "odd trailing page must stay a clean standalone section, not a storyline-less $432 spacer"
    );

    let e1_sid = c.symtab.lookup("e1").unwrap();
    let e1 = c.entity_ion(164, e1_sid).unwrap();
    assert!(e1.field(165).is_some(), "primary e1 must have SD fallback");
    let e1_hd_sid = c.symtab.lookup("e1-hd").unwrap();
    let e1_hd = c.entity_ion(164, e1_hd_sid).unwrap();
    let pad = e1_hd.field(797).and_then(IonValue::as_i64).unwrap() as u32;
    assert_eq!(pad, 6);
    let tile_rows = e1_hd.field(636).and_then(IonValue::as_list).unwrap();
    let mut stitched = RgbImage::new(orig_w, orig_h);
    let mut dst_y = 0u32;
    for (row_idx, row_val) in tile_rows.iter().enumerate() {
        let cols = row_val.as_list().unwrap();
        let mut dst_x = 0u32;
        let mut row_adv_h = 0u32;
        for (col_idx, loc_val) in cols.iter().enumerate() {
            let loc = loc_val.as_str().unwrap();
            let raw_sid = c.symtab.lookup(loc).unwrap();
            let raw = c.entity_raw(SID_RAW_MEDIA, raw_sid).unwrap();
            let tile = image::load_from_memory(raw).unwrap().to_rgb8();
            let (tw, th) = tile.dimensions();
            let crop_l = if col_idx == 0 { 0 } else { pad };
            let crop_t = if row_idx == 0 { 0 } else { pad };
            let crop_r = if col_idx + 1 == cols.len() { 0 } else { pad };
            let crop_b = if row_idx + 1 == tile_rows.len() {
                0
            } else {
                pad
            };
            let use_w = tw - crop_l - crop_r;
            let use_h = th - crop_t - crop_b;
            for ty in 0..use_h {
                for tx in 0..use_w {
                    stitched.put_pixel(
                        dst_x + tx,
                        dst_y + ty,
                        *tile.get_pixel(crop_l + tx, crop_t + ty),
                    );
                }
            }
            dst_x += use_w;
            row_adv_h = use_h;
        }
        assert_eq!(dst_x, orig_w, "stitched row {row_idx} width mismatch");
        dst_y += row_adv_h;
    }
    assert_eq!(dst_y, orig_h, "stitched total height mismatch");

    let near = |a: Rgb<u8>, b: Rgb<u8>| {
        (a[0] as i32 - b[0] as i32).abs() <= 15
            && (a[1] as i32 - b[1] as i32).abs() <= 15
            && (a[2] as i32 - b[2] as i32).abs() <= 15
    };
    assert!(near(*stitched.get_pixel(100, 100), Rgb([210, 40, 40])));
    assert!(near(*stitched.get_pixel(2050, 100), Rgb([40, 200, 50])));
    assert!(near(*stitched.get_pixel(100, 1300), Rgb([40, 60, 215])));
    assert!(near(*stitched.get_pixel(2050, 1300), Rgb([220, 200, 40])));

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn high_res_western_comic_monolithic_mode_keeps_valid_entity_dependencies_and_symbols() {
    let dir = std::env::temp_dir().join(format!("kindle-comic-scribe-cs-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let out = dir.join("western.kfx");

    let mut settings = Settings::default();
    assert!(settings.hdv_tiles);
    assert!(settings.webtoon_scroll);
    assert!(settings.auto_contrast);
    settings.hdv_tiles = false;
    settings.webtoon_scroll = false;
    let opts = ComicKfxOptions::from_settings(&settings, settings.panel_mode);

    let mut pages = vec![
        make_page(1988, 3056, false, Some("Cover")),
        make_page(1988, 3056, false, Some("Issue 1")),
        make_page(1988, 3056, false, None),
        make_page(1988, 3056, false, None),
        make_page(3976, 3056, false, None),
    ];
    write_comic_kfx_with_options(
        &mut pages,
        &out,
        "Western Comic",
        "Author B",
        "ltr",
        &Uuid::new_v4().to_string(),
        None,
        &opts,
        |_, _| {},
    )
    .unwrap();

    let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
    let feats = feature_names(&c);
    assert!(feats.contains(&"yj_non_pdf_fixed_layout".to_owned()));
    assert!(!feats.contains(&"yj_hdv".to_owned()));
    assert!(!feats.contains(&"yj.conditional_structure".to_owned()));
    assert!(!feats.contains(&"yj_forced_continuous_scroll".to_owned()));
    let has_cap_scroll = c
        .root_ion(490)
        .unwrap()
        .field(491)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .find(|g| g.field(495).and_then(IonValue::as_str) == Some("kindle_capability_metadata"))
        .and_then(|g| g.field(258))
        .and_then(IonValue::as_list)
        .unwrap()
        .iter()
        .any(|kv| kv.field(492).and_then(IonValue::as_str) == Some("yj_forced_continuous_scroll"));
    assert!(!has_cap_scroll);

    let e1_sid = c.symtab.lookup("e1").unwrap();
    let e1 = c.entity_ion(164, e1_sid).unwrap();
    assert!(e1.field(165).is_some(), "page 1 must use monolithic $165");
    assert!(
        e1.field(636).is_none(),
        "page 1 must not use $636 tiles by default"
    );

    let e1_thumb_sid = c.symtab.lookup("e1_thumb").unwrap();
    let c1_sid = c.symtab.lookup("c1").unwrap();
    let rsrc1_sid = c.symtab.lookup("resource/rsrc1").unwrap();
    let entity_map = c.root_ion(SID_ENTITY_MAP).unwrap();
    let deps = entity_map.field(253).and_then(IonValue::as_list).unwrap();
    let deps_for = |target_sid: u32| -> Vec<u32> {
        deps.iter()
            .find(|d| d.field(155).and_then(IonValue::as_symbol) == Some(target_sid))
            .and_then(|d| d.field(254))
            .and_then(IonValue::as_list)
            .map(|list| list.iter().filter_map(IonValue::as_symbol).collect())
            .unwrap_or_default()
    };
    assert_eq!(deps_for(e1_sid), vec![rsrc1_sid]);
    let c1_deps = deps_for(c1_sid);
    assert!(c1_deps.contains(&e1_sid));
    assert!(c1_deps.contains(&e1_thumb_sid));

    fn has_forbidden_symbol(v: &IonValue) -> bool {
        const FORBIDDEN: [u32; 4] = [172, 435, 440, 830];
        match v {
            IonValue::Symbol(s) => FORBIDDEN.contains(s),
            IonValue::Struct(fields) => fields
                .iter()
                .any(|(k, fv)| FORBIDDEN.contains(k) || has_forbidden_symbol(fv)),
            IonValue::List(items) | IonValue::SExp(items) => items.iter().any(has_forbidden_symbol),
            IonValue::Annotated(ann, inner) => {
                ann.iter().any(|s| FORBIDDEN.contains(s)) || has_forbidden_symbol(inner)
            }
            _ => false,
        }
    }
    for ent in &c.entities {
        if let EntityPayload::Ion(ref val) = ent.payload {
            assert!(
                !has_forbidden_symbol(val),
                "found forbidden YJ symbol in entity ftype={}",
                ent.ftype
            );
        }
    }

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn jpeg_restart_marker_emits_yj_jpg_rst_marker_present_feature() {
    let dir = std::env::temp_dir().join(format!("kindle-comic-rst-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let out = dir.join("rst.kfx");

    let mut p0 = make_page(400, 600, false, None);
    if let MediaBlob::Memory(ref mut bytes) = p0.blob {
        let insert_at = bytes.len().saturating_sub(2);
        bytes.splice(insert_at..insert_at, [0xFF, 0xD0]);
    }
    let mut pages = vec![p0];
    write_comic_kfx_with_options(
        &mut pages,
        &out,
        "RST Comic",
        "Author",
        "ltr",
        &Uuid::new_v4().to_string(),
        None,
        &ComicKfxOptions::plain_single_pages(),
        |_, _| {},
    )
    .unwrap();
    let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
    assert!(feature_names(&c).contains(&"yj_jpg_rst_marker_present".to_owned()));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn fused_precomputed_assets_skip_stage2_and_respect_cancellation() {
    let dir = std::env::temp_dir().join(format!("kindle-comic-fused-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let out = dir.join("fused.kfx");

    let cover_img = RgbImage::from_pixel(600, 900, Rgb([190, 80, 50]));
    let cover_bytes = encode_opaque_jpeg_rgb(&cover_img, 85).unwrap();
    let big_luma = vec![220u8; 2100 * 2100];

    let shared_spool = Mutex::new(MediaSpool::with_threshold(dir.join("shared.spool"), 0));
    let pre0 = PrecomputedPageAssets {
        thumbnail_jpeg: generate_page_thumbnail_from_rgb(&cover_img, Some(&shared_spool)),
        panels: Some(detect_panels_from_luma(
            &vec![128u8; 600 * 900],
            600,
            900,
            true,
        )),
        hdv_tiles: None,
    };
    let pre1_tiles =
        generate_hdv_tiles_from_luma(&big_luma, 2100, 2100, 512, 512, 4, Some(&shared_spool))
            .expect("2100x2100 must produce HDV tiles");
    let pre1_bytes = pre1_tiles.total_bytes();
    let pre1 = PrecomputedPageAssets {
        thumbnail_jpeg: generate_page_thumbnail_from_luma(
            &big_luma,
            2100,
            2100,
            Some(&shared_spool),
        ),
        panels: Some(detect_panels_from_luma(&big_luma, 2100, 2100, true)),
        hdv_tiles: Some(pre1_tiles),
    };

    let mut pages = vec![
        PreparedPage {
            blob: MediaBlob::Memory(cover_bytes.clone()),
            width: 600,
            height: 900,
            source_bytes: cover_bytes.len() as u64,
            bytes: cover_bytes.len() as u64,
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
            blob: MediaBlob::Memory(Vec::new()),
            width: 2100,
            height: 2100,
            source_bytes: pre1_bytes,
            bytes: pre1_bytes,
            color: false,
            format: "jpg".into(),
            psnr: 99.0,
            chapter: None,
            source_page_index: 1,
            was_split: false,
            was_webtoon_sliced: false,
            has_rst_marker: false,
        },
    ];
    let mut precomputed = vec![pre0, pre1];
    let opts = ComicKfxOptions {
        panel_mode: ComicPanelMode::GuidedView,
        hdv_tiles: true,
        hdv_tile_threshold: 1920,
        hdv_tile_size: 512,
        hdv_tile_padding: 4,
        thumbnails: true,
        ..Default::default()
    };

    let cancelled = AtomicBool::new(true);
    let cancel_err = write_comic_kfx_with_options_cancellable(
        &mut pages,
        &out,
        "Fused Comic",
        "Author",
        "rtl",
        &Uuid::new_v4().to_string(),
        None,
        &opts,
        Some(&mut precomputed),
        Some(&shared_spool),
        Some(&cancelled),
        |_, _| {},
    )
    .unwrap_err()
    .to_string();
    assert!(cancel_err.contains(CANCELLED_ERROR_MARKER), "{cancel_err}");

    let summary = write_comic_kfx_with_options_cancellable(
        &mut pages,
        &out,
        "Fused Comic",
        "Author",
        "rtl",
        &Uuid::new_v4().to_string(),
        None,
        &opts,
        Some(&mut precomputed),
        Some(&shared_spool),
        None,
        |_, _| {},
    )
    .unwrap();
    assert_eq!(summary.pages, 2);
    let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
    let e1_sid = c.symtab.lookup("e1").unwrap();
    let e1_ion = c.entity_ion(164, e1_sid).unwrap();
    assert!(e1_ion.field(165).is_some());
    assert!(e1_ion.field(635).is_some());
    assert!(e1_ion.field(214).is_some());
    let e1_hd_sid = c.symtab.lookup("e1-hd").unwrap();
    let e1_hd_ion = c.entity_ion(164, e1_hd_sid).unwrap();
    assert!(e1_hd_ion.field(636).is_some());

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn duplicate_interior_pages_deduplicate_raw_media_and_validate() {
    let dir = std::env::temp_dir().join(format!("kt-kfx-dedup-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let out = dir.join("dedup.kfx");

    let settings = Settings {
        hdv_tiles: false,
        thumbnails: false,
        ..Default::default()
    };
    let opts = ComicKfxOptions::from_settings(&settings, settings.panel_mode);

    let p_cover = make_page(600, 900, false, Some("Cover"));
    let p_blank = make_page(600, 900, false, None);
    let expected_pages = vec![
        p_cover.clone(),
        p_blank.clone(),
        p_blank.clone(),
        p_blank.clone(),
    ];
    let mut build_pages = expected_pages.clone();
    write_comic_kfx_with_options(
        &mut build_pages,
        &out,
        "Dedup Test",
        "Tester",
        "rtl",
        &Uuid::new_v4().to_string(),
        None,
        &opts,
        |_, _| {},
    )
    .unwrap();

    let summary = crate::kfx::validate_comic(&out, &expected_pages, "Dedup Test", "rtl").unwrap();
    assert_eq!(summary.pages, 4);

    let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
    let raw_media_count = c.entities.iter().filter(|e| e.ftype == 417).count();
    assert_eq!(
        raw_media_count, 2,
        "3 identical interior pages must share a single $417 raw media blob (cover + 1 shared interior = 2)"
    );
    let _ = fs::remove_dir_all(dir);
}
