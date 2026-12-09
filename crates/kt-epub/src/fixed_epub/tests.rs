use super::*;
use image::{Rgb, RgbImage};
use kt_core::fs_util::workspace_fixtures_dir;
use kt_ion::IonValue;
use kt_kfx::{kfx::KfxContainer, kfx_comic::ComicKfxOptions};
use kt_media::images::encode_opaque_jpeg_rgb;
use rustc_hash::FxHashMap;
use std::{fs::File, io::Write};
use uuid::Uuid;

#[test]
fn compiles_fixed_layout_epub_with_region_mag_popups_spreads_and_dual_reading() {
    let dir = std::env::temp_dir().join(format!("kindle-fxl-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let epub_path = dir.join("fxl.epub");
    let out_kfx = dir.join("fxl.kfx");

    let img = RgbImage::from_pixel(600, 900, Rgb([230, 220, 200]));
    let jpg = encode_opaque_jpeg_rgb(&img, 85).unwrap();

    {
        let f = File::create(&epub_path).unwrap();
        let mut zip = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("META-INF/container.xml", opts).unwrap();
        zip.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
        zip.start_file("OEBPS/content.opf", opts).unwrap();
        zip.write_all(br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0"><metadata><dc:title>Picture Book</dc:title><dc:language>en</dc:language><meta property="rendition:layout">pre-paginated</meta></metadata><manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="p1" href="p1.xhtml" media-type="application/xhtml+xml"/><item id="p2" href="p2.xhtml" media-type="application/xhtml+xml"/><item id="i1" href="p1.jpg" media-type="image/jpeg"/></manifest><spine page-progression-direction="ltr"><itemref idref="p1"/><itemref idref="p2" properties="page-spread-left"/></spine></package>"#).unwrap();
        zip.start_file("OEBPS/nav.xhtml", opts).unwrap();
        zip.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="p1.xhtml">Plate 1: Cover</a></li><li><a href="p2.xhtml">Plate 2: Spread</a></li></ol></nav></body></html>"#).unwrap();
        zip.start_file("OEBPS/p1.xhtml", opts).unwrap();
        zip.write_all(br#"<html><body><img src="p1.jpg"/><p>Cover text</p></body></html>"#)
            .unwrap();
        zip.start_file("OEBPS/p2.xhtml", opts).unwrap();
        zip.write_all(br#"<html><body><img src="p1.jpg"/><a class="app-amzn-magnify" style="left:5%;top:5%;width:40%;height:30%;" data-app-amzn-magnify='{"targetId":"pan1","ordinal":1}'></a><div id="pan1" style="left:5%;top:5%;width:40%;height:30%;"></div><a class="app-amzn-magnify" style="left:50%;top:10%;width:40%;height:30%;" data-app-amzn-magnify='{"targetId":"pop1","ordinal":2}'></a><div id="pop1" style="left:50%;top:10%;width:40%;height:30%;">Magnified popup narration!</div></body></html>"#).unwrap();
        zip.start_file("OEBPS/p1.jpg", opts).unwrap();
        zip.write_all(&jpg).unwrap();
        zip.finish().unwrap();
    }

    let id = Uuid::new_v4().to_string();
    let summary = compile_fixed_layout_epub_to_kfx(
        &epub_path,
        &out_kfx,
        "Picture Book",
        "Illustrator",
        &id,
        None,
        &ComicKfxOptions::default(),
        |_, _| {},
    )
    .unwrap();
    assert_eq!(summary.pages, 2);

    let kfx = KfxContainer::deserialize(&std::fs::read(&out_kfx).unwrap()).unwrap();
    let feats: Vec<String> = kfx
        .root_ion(585)
        .unwrap()
        .field(590)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .filter_map(|f| f.field(492).and_then(|v| v.as_str()).map(str::to_owned))
        .collect();
    // Fixed-layout EPUBs with text popups run in Amazon `TEXT_POPUP_EXPERIENCE`
    // (`yj_has_text_popups` v1.0, `continuous_popup_progression = 1`, rasterized `e_popup_0`
    // inside a 3-level `$439 -> [$270 backdrop, $270 clip -> $271]` tree required by KRF4's
    // `OrdinalPageStateSet::parseRegion`, without conflicting `yj_publisher_panels` or `$665`).
    assert!(feats.contains(&"yj_has_text_popups".to_owned()));
    assert!(!feats.contains(&"yj_publisher_panels".to_owned()));
    assert!(
        kfx.symtab.lookup("e_popup_0").is_some(),
        "fixed-layout EPUB text popup must emit rasterized e_popup_0 card resource"
    );
    assert!(
        kfx.symtab.lookup("e_panel_0").is_some(),
        "fixed-layout EPUB image panel target must emit pre-cropped e_panel_0 card resource"
    );
    assert!(
        kfx.symtab.lookup("s_backdrop_0").is_none(),
        "TEXT_POPUP_EXPERIENCE omits s_backdrop_0 so KPPMainAppV2 does not draw an unscaled gray overlay"
    );
    // Regular PDOC/EBOK fixed-layout EPUBs must emit a single `$351` reading order containing
    // the illustrated plates (never `$701`/`$702` magazine dual reading orders).
    assert!(!feats.contains(&"multiple_reading_orders-switchable".to_owned()));
    assert!(!feats.contains(&"yj_jpg_rst_marker_present".to_owned()));
    assert!(
        kfx.symtab.lookup("s_reflow_text").is_none(),
        "s_reflow_text must not be emitted on non-magazine fixed-layout EPUBs"
    );
    let doc = kfx.root_ion(538).unwrap();
    assert!(
        doc.field(665).is_none(),
        "TEXT_POPUP_EXPERIENCE must omit $665 yj.comic_panel_view_mode"
    );
    assert!(doc.field(702).is_none());
    let reading_orders = doc.field(169).unwrap().as_list().unwrap();
    assert_eq!(reading_orders.len(), 1);
    assert_eq!(
        reading_orders[0].field(178).and_then(|v| v.as_symbol()),
        Some(351)
    );
    let ro_secs: Vec<u32> = reading_orders[0]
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
            kfx.symtab.lookup("c0").unwrap(),
            kfx.symtab.lookup("c1").unwrap(),
        ]
    );

    // Verify `$237 page_list` lives on `$351` with 2 pages and `user_visible_labeling = page_exclusive`
    let nav_orders = kfx.root_ion(389).unwrap().as_list().unwrap();
    assert_eq!(nav_orders.len(), 1);
    assert_eq!(
        nav_orders[0].field(178).and_then(|v| v.as_symbol()),
        Some(351)
    );
    let page_list_len = nav_orders[0]
        .field(392)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .map(|nc| match nc {
            IonValue::Annotated(_, b) => b.as_ref(),
            other => other,
        })
        .find(|nc| nc.field(235).and_then(|v| v.as_symbol()) == Some(237))
        .and_then(|nc| nc.field(247))
        .and_then(|v| v.as_list())
        .map(<[IonValue]>::len);
    assert_eq!(page_list_len, Some(2));
    let toc_labels: Vec<&str> = nav_orders[0]
        .field(392)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .map(|nc| match nc {
            IonValue::Annotated(_, b) => b.as_ref(),
            other => other,
        })
        .find(|nc| nc.field(235).and_then(|v| v.as_symbol()) == Some(212))
        .and_then(|nc| nc.field(247))
        .and_then(|v| v.as_list())
        .map(|units| {
            units
                .iter()
                .filter_map(|u| {
                    let ui = match u {
                        IonValue::Annotated(_, b) => b.as_ref(),
                        other => other,
                    };
                    ui.field(241)
                        .and_then(|r| r.field(244))
                        .and_then(|v| v.as_str())
                })
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(toc_labels, vec!["Plate 1: Cover", "Plate 2: Spread"]);
    let ebook_meta = kfx
        .root_ion(490)
        .unwrap()
        .field(491)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .find(|g| g.field(495).and_then(|v| v.as_str()) == Some("kindle_ebook_metadata"))
        .and_then(|g| g.field(258))
        .and_then(|v| v.as_list())
        .unwrap();
    assert!(ebook_meta.iter().any(|kv| {
        kv.field(492).and_then(|v| v.as_str()) == Some("user_visible_labeling")
            && kv.field(307).and_then(|v| v.as_str()) == Some("page_exclusive")
    }));
    assert!(
        kfx.symtab.lookup("s_gv_0").is_some(),
        "popup Guided View nodes must reference deduplicated $157 s_gv_N styles"
    );

    // Verify $550 location_map PIDs are strictly ascending (C3)
    let pid_by_eid: FxHashMap<i64, i64> = kfx
        .root_ion(265)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .filter_map(|e| Some((e.field(185)?.as_i64()?, e.field(184)?.as_i64()?)))
        .filter(|&(eid, _)| eid != 0)
        .collect();
    let loc_pids: Vec<i64> = kfx.root_ion(550).unwrap().as_list().unwrap()[0]
        .field(182)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .map(|l| {
            let eid = l.field(155).unwrap().as_i64().unwrap();
            *pid_by_eid
                .get(&eid)
                .expect("location EID must exist in $265")
        })
        .collect();
    assert_eq!(loc_pids.len(), 2);
    assert!(
        loc_pids.windows(2).all(|w| w[0] < w[1]),
        "$550 location_map PIDs must be strictly ascending, got {loc_pids:?}"
    );

    // Opt-in magazine mode (`is_magazine: true`) still emits `MAGZ` dual reading orders
    let mag_kfx = dir.join("fxl-magz.kfx");
    let mag_opts = ComicKfxOptions {
        is_magazine: true,
        ..Default::default()
    };
    compile_fixed_layout_epub_to_kfx(
        &epub_path,
        &mag_kfx,
        "Picture Magazine",
        "Illustrator",
        &Uuid::new_v4().to_string(),
        None,
        &mag_opts,
        |_, _| {},
    )
    .unwrap();
    let mag = KfxContainer::deserialize(&std::fs::read(&mag_kfx).unwrap()).unwrap();
    let mag_feats: Vec<String> = mag
        .root_ion(585)
        .unwrap()
        .field(590)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .filter_map(|f| f.field(492).and_then(|v| v.as_str()).map(str::to_owned))
        .collect();
    assert!(mag_feats.contains(&"multiple_reading_orders-switchable".to_owned()));
    assert!(mag.root_ion(538).unwrap().field(702).is_some());
    let mag_ros = mag
        .root_ion(538)
        .unwrap()
        .field(169)
        .unwrap()
        .as_list()
        .unwrap();
    assert_eq!(mag_ros.len(), 2);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn real_fixture_book33_emits_clean_text_popup_experience() {
    let fixtures = workspace_fixtures_dir();
    let root = fixtures.parent().unwrap_or(&fixtures);
    let book33 = root.join(
        "adversarial-fixtures/05-kfx-complete-features/33-fxl-dual-reading-order-popups.epub",
    );
    if !book33.exists() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("kt-book33-verify-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let out_kfx = dir.join("book33.kfx");

    let opts = ComicKfxOptions::default();
    compile_fixed_layout_epub_to_kfx(
        &book33,
        &out_kfx,
        "Atlas of Radiant Skies — FXL Dual Reading Edition",
        "Maya Lin-Sato",
        &Uuid::new_v4().to_string(),
        None,
        &opts,
        |_, _| {},
    )
    .unwrap();

    let kfx = KfxContainer::deserialize(&std::fs::read(&out_kfx).unwrap()).unwrap();
    let feats: Vec<String> = kfx
        .root_ion(585)
        .unwrap()
        .field(590)
        .unwrap()
        .as_list()
        .unwrap()
        .iter()
        .filter_map(|f| f.field(492).and_then(|v| v.as_str()).map(str::to_owned))
        .collect();
    assert!(feats.contains(&"yj_has_text_popups".to_owned()));
    assert!(!feats.contains(&"yj_publisher_panels".to_owned()));
    assert!(kfx.root_ion(538).unwrap().field(665).is_none());
    assert!(kfx.symtab.lookup("e_popup_0").is_some());
    assert!(kfx.symtab.lookup("e_panel_0").is_some());
    assert!(kfx.symtab.lookup("s_backdrop_0").is_none());

    let _ = std::fs::remove_dir_all(dir);
}
