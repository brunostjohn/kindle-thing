use super::make_page;
use crate::{
    kfx::KfxContainer,
    kfx_comic::{ComicKfxOptions, SID_ENTITY_MAP, SID_RAW_MEDIA, write_comic_kfx_with_options},
};
use image::{Rgb, RgbImage};
use kt_core::settings::ComicPanelMode;
use kt_ion::IonValue;
use kt_media::images::{MediaBlob, PreparedPage, encode_opaque_jpeg_rgb};
use std::{collections::HashSet, fs};
use uuid::Uuid;

#[test]
fn hdv_tiles_and_sd_fallbacks_deduplicate_across_and_within_pages() {
    let dir = std::env::temp_dir().join(format!("kt-kfx-hdv-tile-dedup-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let out = dir.join("hdv_dedup.kfx");

    // 2048x2048 white page with one colored box in the center -> 12 outer 512x512 tiles are solid white!
    let mut img = RgbImage::from_pixel(2048, 2048, Rgb([255, 255, 255]));
    for y in 600..1400 {
        for x in 600..1400 {
            img.put_pixel(x, y, Rgb([40, 120, 210]));
        }
    }
    let jpg = encode_opaque_jpeg_rgb(&img, 90).unwrap();
    let len = jpg.len() as u64;
    let mk_hdv = |idx: usize| PreparedPage {
        blob: MediaBlob::Memory(jpg.clone()),
        format: "jpg".into(),
        width: 2048,
        height: 2048,
        bytes: len,
        source_bytes: len,
        color: true,
        psnr: 45.0,
        chapter: None,
        source_page_index: idx,
        was_split: false,
        was_webtoon_sliced: false,
        has_rst_marker: false,
    };

    let mut pages = vec![
        make_page(600, 900, false, Some("Cover")),
        mk_hdv(1),
        mk_hdv(2),
    ];
    let opts = ComicKfxOptions {
        panel_mode: ComicPanelMode::Off,
        facing_pages: false,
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
        "HDV Tile Dedup",
        "Tester",
        "ltr",
        &Uuid::new_v4().to_string(),
        None,
        &opts,
        |_, _| {},
    )
    .unwrap();

    let c = KfxContainer::deserialize(&fs::read(&out).unwrap()).unwrap();
    let raw_count = c
        .entities
        .iter()
        .filter(|e| e.ftype == SID_RAW_MEDIA)
        .count();
    // Without dedup: cover(2) + 2*(sd(1) + thumb(1) + 16 tiles) = 38 `$417` entities!
    // With intra-page + cross-page HDV tile, SD fallback, and thumbnail dedup: far fewer!
    assert!(
        raw_count <= 14,
        "expected aggressive HDV tile + SD + thumb deduplication (<= 14 $417 entities), got {raw_count}"
    );

    // Verify every `$636` tile reference on both pages resolves to a decodable `$417` blob and
    // `$254` dependency lists contain zero duplicate symbols.
    let entity_map = c.root_ion(SID_ENTITY_MAP).unwrap();
    let deps = entity_map.field(253).and_then(IonValue::as_list).unwrap();
    for hd_name in ["e1-hd", "e2-hd"] {
        let hd_sid = c.symtab.lookup(hd_name).unwrap();
        let hd_ion = c.entity_ion(164, hd_sid).unwrap();
        let rows = hd_ion.field(636).and_then(IonValue::as_list).unwrap();
        let mut referenced_sids = HashSet::new();
        for row in rows {
            for loc_val in row.as_list().unwrap() {
                let sid = c.symtab.lookup(loc_val.as_str().unwrap()).unwrap();
                let raw = c.entity_raw(SID_RAW_MEDIA, sid).unwrap();
                assert!(!raw.is_empty());
                referenced_sids.insert(sid);
            }
        }
        let dep_list: Vec<u32> = deps
            .iter()
            .find(|d| d.field(155).and_then(IonValue::as_symbol) == Some(hd_sid))
            .and_then(|d| d.field(254))
            .and_then(IonValue::as_list)
            .unwrap()
            .iter()
            .filter_map(IonValue::as_symbol)
            .collect();
        let unique_deps: HashSet<u32> = dep_list.iter().copied().collect();
        assert_eq!(
            dep_list.len(),
            unique_deps.len(),
            "{hd_name} has duplicate $254 deps"
        );
        assert_eq!(
            unique_deps, referenced_sids,
            "{hd_name} deps must match unique tile refs"
        );
    }

    let _ = fs::remove_dir_all(dir);
}
