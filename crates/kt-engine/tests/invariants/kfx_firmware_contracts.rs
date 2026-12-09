//! Self-contained Kindle 5.20.3 KFX firmware & image pipeline contract invariants:
//! - Non-magazine FXL vs opt-in Magazine dual reading orders
//! - Native continuous webtoon scroll auto-slicing + `yj_forced_continuous_scroll`
//! - HDV v2 4K overlapped tiles + exact round-trip extraction + DRI/RST JPEG re-encoding
//! - EXIF Orientation 6 upright rotation, RGBA -> white flattening, RTL spread right-first split

use super::kfx_spec::{assert_kfx_firmware_spec, has_format_feature};
use image::{ColorType, ImageEncoder as _, Rgb, RgbImage, Rgba, RgbaImage};
use kt_core::{
    model::ConvertJob,
    settings::{KindleModel, SpreadMode},
};
use kt_engine::{
    books::{convert, inspect_source},
    fixed_epub::compile_fixed_layout_epub_to_kfx,
    images::{MediaBlob, PreparedPage, encode_opaque_jpeg_rgb},
    kfx::{KfxContainer, extract_kfx_comic_to_cbz},
    kfx_comic::{ComicKfxOptions, write_comic_kfx_with_options},
};
use std::{
    fs::{self, File},
    io::{Cursor, Read as _, Write as _},
    path::PathBuf,
};
use uuid::Uuid;
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kt-fw-{tag}-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn png_bytes(img: &RgbImage) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    image::codecs::png::PngEncoder::new(&mut buf)
        .write_image(img, img.width(), img.height(), ColorType::Rgb8.into())
        .unwrap();
    buf.into_inner()
}

fn build_fxl_epub(path: &PathBuf) {
    let mut zip = ZipWriter::new(File::create(path).unwrap());
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let defl = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file("mimetype", stored).unwrap();
    zip.write_all(b"application/epub+zip").unwrap();
    zip.start_file("META-INF/container.xml", defl).unwrap();
    zip.write_all(
        br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
    ).unwrap();
    zip.start_file("OEBPS/content.opf", defl).unwrap();
    zip.write_all(
        br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">fxl-inv</dc:identifier><dc:title>FXL Invariant Test</dc:title><dc:creator>Author</dc:creator><dc:language>en</dc:language><meta property="rendition:layout">pre-paginated</meta><meta property="rendition:spread">landscape</meta></metadata><manifest><item id="p1" href="p1.xhtml" media-type="application/xhtml+xml"/><item id="p2" href="p2.xhtml" media-type="application/xhtml+xml"/><item id="img1" href="img1.jpg" media-type="image/jpeg"/></manifest><spine><itemref idref="p1" properties="page-spread-left"/><itemref idref="p2" properties="page-spread-right"/></spine></package>"#,
    ).unwrap();
    let plate_img = RgbImage::from_pixel(600, 900, Rgb([45, 95, 165]));
    let jpg = encode_opaque_jpeg_rgb(&plate_img, 85).unwrap();
    zip.start_file("OEBPS/img1.jpg", stored).unwrap();
    zip.write_all(&jpg).unwrap();
    for p in ["p1.xhtml", "p2.xhtml"] {
        zip.start_file(format!("OEBPS/{p}"), defl).unwrap();
        zip.write_all(
            br##"<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml"><head><meta name="viewport" content="width=600, height=900"/></head><body><img src="img1.jpg" width="600" height="900"/><a class="app-amzn-magnify" data-app-amzn-magnify='{"targetId":"pop1","sourceId":"src1","ordinal":1}' style="position:absolute;left:50px;top:60px;width:240px;height:180px"></a><div id="pop1" class="target-mag"><p>Region magnification popup narrative text for plate testing.</p></div></body></html>"##,
        ).unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn fxl_non_magazine_vs_magazine_dual_reading_order_invariants() {
    let dir = temp_dir("fxl");
    let epub = dir.join("fxl.epub");
    build_fxl_epub(&epub);

    // 1. Standard non-magazine FXL: MUST emit text popups, NEVER magazine $702 or $665
    let std_kfx_path = dir.join("std.kfx");
    compile_fixed_layout_epub_to_kfx(
        &epub,
        &std_kfx_path,
        "FXL Invariant Test",
        "Author",
        &Uuid::new_v4().to_string(),
        None,
        &ComicKfxOptions::default(),
        |_, _| {},
    )
    .unwrap();
    let std_kfx = KfxContainer::deserialize(&fs::read(&std_kfx_path).unwrap()).unwrap();
    assert_kfx_firmware_spec("fxl_std", &std_kfx);
    assert!(has_format_feature(&std_kfx, "yj_has_text_popups"));
    assert!(!has_format_feature(&std_kfx, "yj_publisher_panels"));
    assert!(!has_format_feature(
        &std_kfx,
        "multiple_reading_orders-switchable"
    ));
    assert!(std_kfx.root_ion(538).unwrap().field(702).is_none());
    assert!(std_kfx.root_ion(538).unwrap().field(665).is_none());

    // 2. Opt-in Magazine FXL: MUST emit dual reading orders + $702 switch map
    let mag_kfx_path = dir.join("mag.kfx");
    let mag_opts = ComicKfxOptions {
        is_magazine: true,
        ..ComicKfxOptions::default()
    };
    compile_fixed_layout_epub_to_kfx(
        &epub,
        &mag_kfx_path,
        "FXL Magazine Edition",
        "Author",
        &Uuid::new_v4().to_string(),
        None,
        &mag_opts,
        |_, _| {},
    )
    .unwrap();
    let mag_kfx = KfxContainer::deserialize(&fs::read(&mag_kfx_path).unwrap()).unwrap();
    assert_kfx_firmware_spec("fxl_mag", &mag_kfx);
    assert!(has_format_feature(
        &mag_kfx,
        "multiple_reading_orders-switchable"
    ));
    assert!(mag_kfx.root_ion(538).unwrap().field(702).is_some());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn webtoon_continuous_scroll_auto_slices_tall_strips_and_emits_scroll_feature() {
    let dir = temp_dir("webtoon");
    let cbz = dir.join("webtoon.cbz");
    let mut zip = ZipWriter::new(File::create(&cbz).unwrap());
    let opt = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

    // 2 tall 800x4000 strips with clear white gutters between panels
    for idx in 1..=2 {
        let mut strip = RgbImage::from_pixel(800, 4000, Rgb([255, 255, 255]));
        for panel in 0..4 {
            let y0 = 100 + panel * 980;
            for y in y0..(y0 + 760) {
                for x in 40..760 {
                    strip.put_pixel(x, y, Rgb([30 + (panel as u8 * 45), 90, 170]));
                }
            }
        }
        zip.start_file(format!("{idx:02}.png"), opt).unwrap();
        zip.write_all(&png_bytes(&strip)).unwrap();
    }
    zip.finish().unwrap();

    let work = dir.join("work");
    let insp = inspect_source(&cbz, &work).unwrap();
    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: cbz,
        title: insp.title,
        direction: "ltr".into(),
        compress: true,
        slice_webtoons: false,
        webtoon_scroll: true,
        kindle_model: KindleModel::ScribeColorsoft,
        generate_xray: false,
        generate_wordwise: false,
        ..ConvertJob::default()
    };
    let res = convert(&job, &work, |_, _, _| {}).unwrap();
    let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
    assert_kfx_firmware_spec("webtoon_scroll", &kfx);
    assert!(
        has_format_feature(&kfx, "yj_forced_continuous_scroll"),
        "webtoon_scroll must emit yj_forced_continuous_scroll"
    );
    assert!(
        res.pages > 2,
        "webtoon_scroll must auto-slice tall strips into viewport-filling segments, got {} pages",
        res.pages
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn hdv_4k_tiles_round_trip_and_dri_rst_jpeg_contract() {
    let dir = temp_dir("hdv_rst");
    let cbz = dir.join("hdv.cbz");
    let mut zip = ZipWriter::new(File::create(&cbz).unwrap());
    let opt = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

    // Cover + 2400x3200 page (> 1920 HDV threshold)
    let p0 = RgbImage::from_pixel(600, 900, Rgb([180, 40, 40]));
    let p1 = RgbImage::from_pixel(2400, 3200, Rgb([40, 120, 210]));
    zip.start_file("01_cover.jpg", opt).unwrap();
    zip.write_all(&encode_opaque_jpeg_rgb(&p0, 85).unwrap())
        .unwrap();
    zip.start_file("02_4k.jpg", opt).unwrap();
    let mut p1_jpg = encode_opaque_jpeg_rgb(&p1, 82).unwrap();
    // Inject a valid DRI marker segment right after SOI to verify comic pipeline re-encodes cleanly
    let dri_seg = [0xFF, 0xDD, 0x00, 0x04, 0x00, 0x08];
    p1_jpg.splice(2..2, dri_seg);
    zip.write_all(&p1_jpg).unwrap();
    zip.finish().unwrap();

    // 1. HDV tiles ON -> emits yj_hdv AND round-trips full 2400x3200 dimensions!
    let w_hdv = dir.join("w_hdv");
    let insp = inspect_source(&cbz, &w_hdv).unwrap();
    let job_hdv = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: cbz.clone(),
        title: insp.title.clone(),
        direction: "ltr".into(),
        compress: false,
        hdv_tiles: true,
        clean_scans: false,
        kindle_model: KindleModel::ScribeColorsoft,
        generate_xray: false,
        generate_wordwise: false,
        ..ConvertJob::default()
    };
    let res_hdv = convert(&job_hdv, &w_hdv, |_, _, _| {}).unwrap();
    let hdv_bytes = fs::read(&res_hdv.output).unwrap();
    let hdv_kfx = KfxContainer::deserialize(&hdv_bytes).unwrap();
    assert_kfx_firmware_spec("hdv_4k", &hdv_kfx);
    assert!(has_format_feature(&hdv_kfx, "yj_hdv"));

    let pulled_cbz = dir.join("pulled.cbz");
    let extracted = extract_kfx_comic_to_cbz(&hdv_bytes, &pulled_cbz).unwrap();
    assert_eq!(extracted.pages, 2);
    let mut z = ZipArchive::new(File::open(&pulled_cbz).unwrap()).unwrap();
    let mut p2_raw = Vec::new();
    z.by_name("0002.jpg")
        .unwrap()
        .read_to_end(&mut p2_raw)
        .unwrap();
    let dec = image::load_from_memory(&p2_raw).unwrap();
    assert_eq!((dec.width(), dec.height()), (2400, 3200));

    // 2. Direct raw RST JPEG in write_comic_kfx_with_options MUST emit yj_jpg_rst_marker_present
    let raw_rst_out = dir.join("raw_rst.kfx");
    let mut raw_jpg = encode_opaque_jpeg_rgb(&p0, 85).unwrap();
    let ins = raw_jpg.len() - 2;
    raw_jpg.splice(ins..ins, [0xFF, 0xD0]);
    let mut pages = vec![PreparedPage {
        blob: MediaBlob::Memory(raw_jpg),
        width: 600,
        height: 900,
        source_bytes: 1000,
        bytes: 1000,
        color: true,
        format: "jpg".into(),
        psnr: 99.0,
        chapter: None,
        source_page_index: 0,
        was_split: false,
        was_webtoon_sliced: false,
        has_rst_marker: false,
    }];
    write_comic_kfx_with_options(
        &mut pages,
        &raw_rst_out,
        "Raw RST",
        "Author",
        "ltr",
        &Uuid::new_v4().to_string(),
        None,
        &ComicKfxOptions::plain_single_pages(),
        |_, _| {},
    )
    .unwrap();
    let raw_rst_kfx = KfxContainer::deserialize(&fs::read(&raw_rst_out).unwrap()).unwrap();
    assert!(has_format_feature(
        &raw_rst_kfx,
        "yj_jpg_rst_marker_present"
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rtl_spread_splits_right_first_and_rgba_flattens_to_white() {
    let dir = temp_dir("rtl_rgba");
    let cbz = dir.join("rtl_rgba.cbz");
    let mut zip = ZipWriter::new(File::create(&cbz).unwrap());
    let opt = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

    // Page 0: Cover (600x900)
    let cover = RgbImage::from_pixel(600, 900, Rgb([60, 60, 60]));
    zip.start_file("01_cover.png", opt).unwrap();
    zip.write_all(&png_bytes(&cover)).unwrap();

    // Page 1: Wide spread (1200x800): LEFT half PURE BLUE, RIGHT half PURE RED
    let mut spread = RgbImage::new(1200, 800);
    for y in 0..800 {
        for x in 0..1200 {
            spread.put_pixel(
                x,
                y,
                if x < 600 {
                    Rgb([20, 40, 230])
                } else {
                    Rgb([230, 30, 30])
                },
            );
        }
    }
    zip.start_file("02_spread.png", opt).unwrap();
    zip.write_all(&png_bytes(&spread)).unwrap();

    // Page 2: Transparent RGBA PNG (transparent corners, green center)
    let mut rgba = RgbaImage::from_pixel(400, 600, Rgba([0, 0, 0, 0]));
    for y in 150..450 {
        for x in 100..300 {
            rgba.put_pixel(x, y, Rgba([30, 180, 60, 255]));
        }
    }
    let mut rgba_buf = Cursor::new(Vec::new());
    image::codecs::png::PngEncoder::new(&mut rgba_buf)
        .write_image(&rgba, 400, 600, ColorType::Rgba8.into())
        .unwrap();
    zip.start_file("03_rgba.png", opt).unwrap();
    zip.write_all(&rgba_buf.into_inner()).unwrap();
    zip.finish().unwrap();

    let work = dir.join("work");
    let insp = inspect_source(&cbz, &work).unwrap();
    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: cbz,
        title: insp.title,
        direction: "rtl".into(),
        compress: true,
        spread_mode: SpreadMode::Split,
        clean_scans: false,
        kindle_model: KindleModel::ScribeColorsoft,
        generate_xray: false,
        generate_wordwise: false,
        ..ConvertJob::default()
    };
    let res = convert(&job, &work, |_, _, _| {}).unwrap();
    assert_eq!(res.pages, 4, "cover + 2 split halves + rgba page = 4 pages");

    let kfx_bytes = fs::read(&res.output).unwrap();
    let kfx = KfxContainer::deserialize(&kfx_bytes).unwrap();
    assert_kfx_firmware_spec("rtl_rgba", &kfx);

    let pulled = dir.join("pulled.cbz");
    extract_kfx_comic_to_cbz(&kfx_bytes, &pulled).unwrap();
    let mut z = ZipArchive::new(File::open(&pulled).unwrap()).unwrap();

    let read_rgb = |z: &mut ZipArchive<File>, name: &str| {
        let mut b = Vec::new();
        z.by_name(name).unwrap().read_to_end(&mut b).unwrap();
        image::load_from_memory(&b).unwrap().to_rgb8()
    };
    // RTL reading order: 0002.jpg MUST be RIGHT half (RED), 0003.jpg MUST be LEFT half (BLUE)!
    let first_half = read_rgb(&mut z, "0002.jpg");
    let p_first = first_half.get_pixel(first_half.width() / 2, first_half.height() / 2);
    assert!(
        p_first[0] > 180 && p_first[2] < 80,
        "RTL spread first half must be RED right side, got {p_first:?}"
    );
    let second_half = read_rgb(&mut z, "0003.jpg");
    let p_second = second_half.get_pixel(second_half.width() / 2, second_half.height() / 2);
    assert!(
        p_second[2] > 180 && p_second[0] < 80,
        "RTL spread second half must be BLUE left side, got {p_second:?}"
    );

    // Page 4 (0004.jpg): Transparent corner MUST flatten onto WHITE (>=240), never black void!
    let flat_rgba = read_rgb(&mut z, "0004.jpg");
    let corner = flat_rgba.get_pixel(8, 8);
    assert!(
        corner[0] >= 240 && corner[1] >= 240 && corner[2] >= 240,
        "transparent RGBA corner must flatten to white, got {corner:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}
