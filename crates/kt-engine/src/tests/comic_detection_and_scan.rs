//! Comic reading-direction detection, scan cleanup, ComicInfo.xml folder handling, and webtoon defaults.

use super::{fixtures_dir, temp_dir};
use crate::{
    books::{self, ConvertJob, convert, inspect_source},
    images,
};
use std::{fs, path::Path};
use uuid::Uuid;

#[test]
fn autodetects_manga_rtl_vs_western_comic_and_manhwa_ltr() {
    use image::{Rgb, RgbImage};

    let root = temp_dir("direction");
    let write_page = |path: &Path, w: u32, h: u32, color: bool| {
        let mut img = RgbImage::from_pixel(w, h, Rgb([248, 248, 248]));
        for y in 20..h.saturating_sub(20) {
            for x in 20..w.saturating_sub(20) {
                if color {
                    img.put_pixel(x, y, Rgb([220, 60, 40]));
                } else if (x + y) % 4 == 0 {
                    img.put_pixel(x, y, Rgb([18, 18, 18]));
                }
            }
        }
        img.save(path).unwrap();
    };

    // 1. Unnamed folder with color cover + B&W interior -> auto-detected as Manga (RTL)
    let bw_manga = root.join("vol01");
    fs::create_dir_all(&bw_manga).unwrap();
    write_page(&bw_manga.join("001.jpg"), 200, 300, true);
    for i in 2..=6 {
        write_page(&bw_manga.join(format!("{i:03}.jpg")), 200, 300, false);
    }
    let info = inspect_source(&bw_manga, &root.join("out-1")).unwrap();
    assert_eq!(info.direction, "rtl");

    // 2. Unnamed folder with full-color interior -> Western comic (LTR)
    let color_comic = root.join("book01");
    fs::create_dir_all(&color_comic).unwrap();
    for i in 1..=6 {
        write_page(&color_comic.join(format!("{i:03}.jpg")), 200, 300, true);
    }
    let info = inspect_source(&color_comic, &root.join("out-2")).unwrap();
    assert_eq!(info.direction, "ltr");

    // 3. ComicInfo.xml <Manga>Yes</Manga> overrides full-color interior & reads <Writer>
    let colored_manga = root.join("colored-with-meta");
    fs::create_dir_all(&colored_manga).unwrap();
    for i in 1..=4 {
        write_page(&colored_manga.join(format!("{i:03}.jpg")), 200, 300, true);
    }
    fs::write(
        colored_manga.join("ComicInfo.xml"),
        "<ComicInfo><Manga>Yes</Manga><Writer>Eiichiro Oda</Writer></ComicInfo>",
    )
    .unwrap();
    let info = inspect_source(&colored_manga, &root.join("out-3")).unwrap();
    assert_eq!(info.direction, "rtl");
    assert_eq!(info.author, "Eiichiro Oda");

    // 4. ComicInfo.xml <Manga>No</Manga> overrides B&W interior
    let bw_western = root.join("bw-indie");
    fs::create_dir_all(&bw_western).unwrap();
    for i in 1..=4 {
        write_page(&bw_western.join(format!("{i:03}.jpg")), 200, 300, false);
    }
    fs::write(
        bw_western.join("ComicInfo.xml"),
        "<ComicInfo><Manga>No</Manga></ComicInfo>",
    )
    .unwrap();
    let info = inspect_source(&bw_western, &root.join("out-4")).unwrap();
    assert_eq!(info.direction, "ltr");

    // 5. Japanese Kana title with full-color pages -> Manga (RTL)
    let jp_manga = root.join("ワンピース 第1巻");
    fs::create_dir_all(&jp_manga).unwrap();
    for i in 1..=4 {
        write_page(&jp_manga.join(format!("{i:03}.jpg")), 200, 300, true);
    }
    let info = inspect_source(&jp_manga, &root.join("out-5")).unwrap();
    assert_eq!(info.direction, "rtl");

    // 6. Tall vertical webtoon strip (even B&W) -> Manhwa/Webtoon (LTR)
    let webtoon = root.join("strip-episode");
    fs::create_dir_all(&webtoon).unwrap();
    for i in 1..=4 {
        write_page(&webtoon.join(format!("{i:03}.jpg")), 120, 400, false);
    }
    let info = inspect_source(&webtoon, &root.join("out-6")).unwrap();
    assert_eq!(info.direction, "ltr");

    // 7. Western B&W single-issue inside Comics/ folder -> LTR
    let bw_issue = root.join("Comics").join("The Walking Dead #001");
    fs::create_dir_all(&bw_issue).unwrap();
    for i in 1..=4 {
        write_page(&bw_issue.join(format!("{i:03}.jpg")), 200, 300, false);
    }
    let info = inspect_source(&bw_issue, &root.join("out-7")).unwrap();
    assert_eq!(info.direction, "ltr");

    // 8. Full-color volume inside a Manga/ parent folder -> RTL
    let parent_manga = root.join("Manga").join("Colored Volume 1");
    fs::create_dir_all(&parent_manga).unwrap();
    for i in 1..=4 {
        write_page(&parent_manga.join(format!("{i:03}.jpg")), 200, 300, true);
    }
    let info = inspect_source(&parent_manga, &root.join("out-8")).unwrap();
    assert_eq!(info.direction, "rtl");

    // 9. Ordinary English EPUB -> LTR
    let epub_info = inspect_source(
        &fixtures_dir().join("ordinary-book.epub"),
        &root.join("out-9"),
    )
    .unwrap();
    assert_eq!(epub_info.direction, "ltr");

    let _ = fs::remove_dir_all(root);
}

#[test]
fn scan_cleanup_fixes_death_note_style_blacks_and_off_white_paper_on_colorsoft() {
    use crate::images::{
        ComicPageInputs, ImageOptions, encode_opaque_jpeg_rgb, prepare_comic_into_spool,
    };
    use image::{ColorType, Rgb, RgbImage};
    use kt_core::settings::KindleModel;

    let root = temp_dir("scan-cleanup-colorsoft");
    let comic = root.join("Death Note Synthetic");
    fs::create_dir_all(&comic).unwrap();

    // Page 0 (Cover): Full-color beige parchment illustration (Death Note Vol 7 cover style)
    let cover = RgbImage::from_fn(256, 384, |x, y| {
        if !(24..232).contains(&x) || !(24..360).contains(&y) {
            Rgb([201, 194, 183])
        } else if x < 128 && y < 192 {
            Rgb([205, 50, 45])
        } else if x >= 128 && y < 192 {
            Rgb([40, 95, 190])
        } else if x < 128 {
            Rgb([220, 175, 55])
        } else {
            Rgb([35, 95, 55])
        }
    });
    let p0 = comic.join("01-cover.jpg");
    fs::write(&p0, encode_opaque_jpeg_rgb(&cover, 95).unwrap()).unwrap();

    // Page 1: Washed-out CMYK RGB(50, 55, 55) blacks + midtone screentone + RGB(254, 255, 254) paper
    let washed = RgbImage::from_fn(256, 384, |_, y| {
        if y < 76 {
            Rgb([50, 55, 55])
        } else if y < 152 {
            Rgb([150, 150, 150])
        } else {
            Rgb([254, 255, 254])
        }
    });
    let p1 = comic.join("02-cmyk-washed.jpg");
    fs::write(&p1, encode_opaque_jpeg_rgb(&washed, 95).unwrap()).unwrap();

    // Page 2: Off-white gray RGB(226, 226, 226) paper + dark ink
    let gray_paper = RgbImage::from_fn(256, 384, |_, y| {
        if y < 76 {
            Rgb([4, 4, 4])
        } else if y < 136 {
            Rgb([128, 128, 128])
        } else {
            Rgb([226, 226, 226])
        }
    });
    let p2 = comic.join("03-gray-paper.jpg");
    fs::write(&p2, encode_opaque_jpeg_rgb(&gray_paper, 95).unwrap()).unwrap();

    // Page 3: Yellowed paper RGB(238, 226, 200) + washed-out ink RGB(45, 42, 38)
    let yellowed = RgbImage::from_fn(256, 384, |_, y| {
        if y < 76 {
            Rgb([45, 42, 38])
        } else if y < 136 {
            Rgb([140, 132, 118])
        } else {
            Rgb([238, 226, 200])
        }
    });
    let p3 = comic.join("04-yellowed.jpg");
    fs::write(&p3, encode_opaque_jpeg_rgb(&yellowed, 95).unwrap()).unwrap();

    let paths = vec![p0, p1, p2, p3];
    let opts = ImageOptions {
        compress: true,
        kindle_model: KindleModel::ScribeColorsoft,
        clean_scans: true,
        ..Default::default()
    };
    let pages = prepare_comic_into_spool(
        ComicPageInputs::Folder {
            root: &comic,
            paths: &paths,
        },
        &opts,
        None,
        |_| {},
    )
    .unwrap();
    assert_eq!(pages.len(), 4);

    // Cover stays full-color RGB and beige parchment border is NOT bleached to white
    assert!(pages[0].color);
    let cov_dec = image::load_from_memory(&pages[0].blob.read_bytes().unwrap()).unwrap();
    assert_eq!(cov_dec.color(), ColorType::Rgb8);
    let [cr, cg, cb] = cov_dec.to_rgb8().get_pixel(8, 8).0;
    assert!(
        (185..=218).contains(&cr)
            && (178..=210).contains(&cg)
            && (168..=198).contains(&cb)
            && cr > cb,
        "cover parchment was bleached or distorted: [{cr}, {cg}, {cb}]"
    );

    // Pages 1, 2, 3 all neutralize & clean to grayscale L8 on Scribe Colorsoft with true black/white
    for (idx, label) in [(1, "cmyk-washed"), (2, "gray-paper"), (3, "yellowed")] {
        assert!(
            !pages[idx].color,
            "page {idx} ({label}) should become grayscale L8 after scan cleanup"
        );
        let dec = image::load_from_memory(&pages[idx].blob.read_bytes().unwrap()).unwrap();
        assert_eq!(
            dec.color(),
            ColorType::L8,
            "page {idx} ({label}) must encode as L8 grayscale JPEG"
        );
        let luma = dec.to_luma8();
        let ink = luma.get_pixel(128, 30).0[0];
        let paper = luma.get_pixel(128, 300).0[0];
        assert!(
            ink <= 3,
            "page {idx} ({label}) ink not pulled to true black: {ink}"
        );
        assert!(
            paper >= 252,
            "page {idx} ({label}) paper not pulled to true white: {paper}"
        );
    }

    // Midtone screentone on Page 1 must be preserved (not crushed or blown out)
    let p1_luma = image::load_from_memory(&pages[1].blob.read_bytes().unwrap())
        .unwrap()
        .to_luma8();
    let mid = p1_luma.get_pixel(128, 110).0[0];
    assert!(
        (95..=165).contains(&mid),
        "page 1 screentone midtone distorted: {mid}"
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn comic_folder_with_comic_info_xml_converts_cleanly_and_busts_cache() {
    let root = temp_dir("comic-folder-xml");
    let comic_dir = root.join("manga-folder");
    fs::create_dir_all(&comic_dir).unwrap();
    for i in 1..=3u8 {
        let img = image::RgbImage::from_pixel(256, 384, image::Rgb([i * 60, 200, 180]));
        let bytes = images::encode_opaque_jpeg_rgb(&img, 90).unwrap();
        fs::write(comic_dir.join(format!("{i:03}.jpg")), bytes).unwrap();
    }
    let ci_path = comic_dir.join("ComicInfo.xml");
    fs::write(
        &ci_path,
        "<ComicInfo><Title>Folder Test</Title><Manga>Yes</Manga></ComicInfo>",
    )
    .unwrap();

    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: comic_dir.clone(),
        title: "Folder Test".into(),
        author: "Author".into(),
        direction: "rtl".into(),
        ..Default::default()
    };
    let first = books::convert(&job, &root, |_, _, _| {}).unwrap();
    assert_eq!(first.pages, 3);
    assert!(Path::new(&first.output).is_file());

    // Modifying ComicInfo.xml must bust the conversion cache without attempting to decode it as an image
    fs::write(
        &ci_path,
        "<ComicInfo><Title>Folder Test Revised</Title><Manga>Yes</Manga></ComicInfo>",
    )
    .unwrap();
    let second = books::convert(&job, &root, |_, _, _| {}).unwrap();
    assert_eq!(second.pages, 3);
    assert_ne!(second.fingerprint, first.fingerprint);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn webtoon_scroll_default_applies_only_to_tall_webtoon_strips() {
    use crate::{ion::IonValue, kfx::KfxContainer};
    use image::{ImageFormat, Rgb, RgbImage};
    use std::io::Cursor;

    let root = temp_dir("webtoon-scroll-default-scope");
    let manga_dir = root.join("normal-manga");
    let webtoon_dir = root.join("tall-webtoon");
    fs::create_dir_all(&manga_dir).unwrap();
    fs::create_dir_all(&webtoon_dir).unwrap();

    let write_jpg = |path: &Path, w: u32, h: u32, rgb: [u8; 3]| {
        let img = RgbImage::from_pixel(w, h, Rgb(rgb));
        let mut buf = Vec::new();
        img.write_to(&mut Cursor::new(&mut buf), ImageFormat::Jpeg)
            .unwrap();
        fs::write(path, buf).unwrap();
    };
    write_jpg(&manga_dir.join("01.jpg"), 800, 1200, [240, 240, 240]);
    write_jpg(&manga_dir.join("02.jpg"), 800, 1200, [235, 235, 235]);
    write_jpg(&webtoon_dir.join("01.jpg"), 800, 2400, [240, 220, 200]);
    write_jpg(&webtoon_dir.join("02.jpg"), 800, 2400, [200, 220, 240]);

    let settings = kt_core::settings::Settings::default();
    assert!(settings.webtoon_scroll);
    assert!(settings.hdv_tiles);
    assert!(settings.auto_contrast);

    let has_scroll_feature = |kfx_path: &Path| -> bool {
        let c = KfxContainer::deserialize(&fs::read(kfx_path).unwrap()).unwrap();
        c.root_ion(585)
            .and_then(|v| v.field(590))
            .and_then(IonValue::as_list)
            .is_some_and(|list| {
                list.iter().any(|entry| {
                    entry.field(492).and_then(IonValue::as_str)
                        == Some("yj_forced_continuous_scroll")
                })
            })
    };

    let mut manga_book = kt_core::model::Book::new(manga_dir);
    manga_book.kind = "comic".into();
    manga_book.title = "Normal Manga".into();
    let manga_job = manga_book.to_convert_job_for_model(&settings, None);
    let manga_res = convert(&manga_job, &root.join("manga-out"), |_, _, _| {}).unwrap();
    assert!(
        !has_scroll_feature(Path::new(&manga_res.output)),
        "normal 2:3 comic must not be forced into vertical continuous scroll"
    );

    let mut webtoon_book = kt_core::model::Book::new(webtoon_dir);
    webtoon_book.kind = "comic".into();
    webtoon_book.title = "Tall Webtoon".into();
    webtoon_book.direction = "ltr".into();
    let webtoon_job = webtoon_book.to_convert_job_for_model(&settings, None);
    let webtoon_res = convert(&webtoon_job, &root.join("webtoon-out"), |_, _, _| {}).unwrap();
    assert!(
        has_scroll_feature(Path::new(&webtoon_res.output)),
        "tall vertical webtoon strip must automatically enable native vertical scroll"
    );

    let _ = fs::remove_dir_all(root);
}
