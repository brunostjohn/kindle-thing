//! CBZ/CBT archive inspection, ComicInfo.xml, spread splitting, PDF Print Replica, and cache busting.

use super::{copy_dir, fixtures_dir, kfx_audit::assert_kfx_spec_invariants, temp_dir};
use crate::books::{ConvertJob, convert, inspect_source};
use std::{fs, io::Write as _, path::Path};
use uuid::Uuid;

#[test]
fn cbz_inspects_comic_info_and_converts_with_auto_chapter_toc_and_spread_split() {
    use crate::ion::IonValue;
    use crate::kfx::KfxContainer;
    use image::{Rgb, RgbImage};
    use kt_core::settings::SpreadMode;
    use std::io::Cursor;

    let root = temp_dir("cbz-toc");
    let cbz_path = root.join("Test Volume 01.cbz");

    let encode_page = |w: u32, h: u32, left_rgb: [u8; 3], right_rgb: [u8; 3]| -> Vec<u8> {
        let mut img = RgbImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let c = if x < w / 2 { left_rgb } else { right_rgb };
                img.put_pixel(x, y, Rgb(c));
            }
        }
        let mut buf = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Jpeg)
            .unwrap();
        buf
    };

    // Build a CBZ with a single wrapper folder, root cover, Chapter 1 (including a wide spread),
    // Chapter 2, and ComicInfo.xml!
    {
        let file = fs::File::create(&cbz_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("Vol1/ComicInfo.xml", opts).unwrap();
        zip.write_all(b"<ComicInfo><Manga>Yes</Manga><Writer>Test Mangaka</Writer></ComicInfo>")
            .unwrap();
        zip.start_file("Vol1/000-cover.jpg", opts).unwrap();
        zip.write_all(&encode_page(200, 300, [200, 50, 50], [50, 50, 200]))
            .unwrap();
        zip.start_file("Vol1/Chapter 01/001.jpg", opts).unwrap();
        zip.write_all(&encode_page(200, 300, [240, 240, 240], [30, 30, 30]))
            .unwrap();
        // Wide spread page inside Chapter 01: left side bright red, right side bright blue
        zip.start_file("Vol1/Chapter 01/002-spread.jpg", opts)
            .unwrap();
        zip.write_all(&encode_page(400, 200, [220, 40, 40], [40, 60, 220]))
            .unwrap();
        zip.start_file("Vol1/Chapter 02/001.jpg", opts).unwrap();
        zip.write_all(&encode_page(200, 300, [240, 240, 240], [20, 20, 20]))
            .unwrap();
        zip.finish().unwrap();
    }

    // Inspect CBZ
    let info = inspect_source(&cbz_path, &root.join("inspect")).unwrap();
    assert_eq!(info.kind, "comic");
    assert_eq!(info.title, "Test Volume 01");
    assert_eq!(info.author, "Test Mangaka");
    assert_eq!(info.direction, "rtl");
    assert_eq!(info.pages, 4);
    assert!(Path::new(&info.cover).is_file());

    // Convert with SpreadMode::Keep -> 4 pages, Chapter 01 @ eid 1003, Chapter 02 @ eid 1009
    let keep_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: cbz_path.clone(),
        title: info.title.clone(),
        author: info.author.clone(),
        isbn: info.isbn.clone(),
        asin: info.asin.clone(),
        direction: "rtl".into(),
        compress: true,
        spread_mode: SpreadMode::Keep,
        crop_margins: false,
        slice_webtoons: false,
        rainbow_eraser: false,
        ..ConvertJob::default()
    };
    let keep_res = convert(&keep_job, &root.join("out-keep"), |_, _, _| {}).unwrap();
    assert_eq!(keep_res.pages, 4);
    fn unwrap_ann(v: &IonValue) -> &IonValue {
        match v {
            IonValue::Annotated(_, inner) => inner.as_ref(),
            other => other,
        }
    }
    let extract_toc = |kfx: &KfxContainer| -> Vec<(String, i128)> {
        let nav_root = kfx.root_ion(389).expect("missing $389 book_navigation");
        let mut out = Vec::new();
        if let IonValue::List(orders) = nav_root {
            for order in orders {
                if let Some(IonValue::List(containers)) = order.field(392) {
                    for cont in containers {
                        let cont = unwrap_ann(cont);
                        if cont.field(235).and_then(IonValue::as_symbol) == Some(212)
                            && let Some(IonValue::List(units)) = cont.field(247)
                        {
                            for unit in units {
                                let unit = unwrap_ann(unit);
                                let label = unit
                                    .field(241)
                                    .and_then(|r| r.field(244))
                                    .and_then(IonValue::as_str)
                                    .unwrap()
                                    .to_owned();
                                let eid = unit
                                    .field(246)
                                    .and_then(|t| t.field(155))
                                    .and_then(IonValue::as_i64)
                                    .unwrap() as i128;
                                out.push((label, eid));
                            }
                        }
                    }
                }
            }
        }
        out
    };
    let kfx_keep = KfxContainer::deserialize(&fs::read(&keep_res.output).unwrap()).unwrap();
    let toc_keep = extract_toc(&kfx_keep);
    assert_eq!(
        toc_keep,
        vec![("Chapter 01".into(), 1003), ("Chapter 02".into(), 1010)]
    );

    // Convert with SpreadMode::Split (RTL) -> 5 standalone pages, Chapter 02 shifts to eid 1012
    let split_job = ConvertJob {
        spread_mode: SpreadMode::Split,
        ..keep_job.clone()
    };
    let split_res = convert(&split_job, &root.join("out-split"), |_, _, _| {}).unwrap();
    assert_eq!(split_res.pages, 5);
    let kfx_split = KfxContainer::deserialize(&fs::read(&split_res.output).unwrap()).unwrap();
    assert_eq!(
        extract_toc(&kfx_split),
        vec![("Chapter 01".into(), 1003), ("Chapter 02".into(), 1012)]
    );

    // Verify RTL split put the right half (blue) BEFORE the left half (red)
    let raw_pages: Vec<&[u8]> = kfx_split
        .entities
        .iter()
        .filter(|e| e.ftype == 417)
        .filter_map(|e| match &e.payload {
            crate::kfx::EntityPayload::Raw(b) => Some(b.as_slice()),
            _ => None,
        })
        .collect();
    let half_1 = image::load_from_memory(raw_pages[2]).unwrap().to_rgb8();
    let half_2 = image::load_from_memory(raw_pages[3]).unwrap().to_rgb8();
    let p1 = half_1.get_pixel(100, 100).0;
    let p2 = half_2.get_pixel(100, 100).0;
    assert!(
        p1[2] > p1[0] + 100,
        "RTL split first half should be blue (right half), got {p1:?}"
    );
    assert!(
        p2[0] > p2[2] + 100,
        "RTL split second half should be red (left half), got {p2:?}"
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn converts_cbt_tar_archive_with_rich_comic_info_and_pdf_print_replica() {
    use crate::{ion::IonValue, kfx::KfxContainer};
    use image::{ImageFormat, Rgb, RgbImage};
    use std::io::Cursor;

    let root = std::env::temp_dir().join(format!("kt-cbt-pdf-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();

    // 1. Build a .cbt (TAR) comic archive with rich ComicInfo.xml + 3 pages
    let cbt_path = root.join("sample-manga.cbt");
    let make_tar_entry = |name: &str, data: &[u8], out: &mut Vec<u8>| {
        let mut hdr = [0u8; 512];
        hdr[..name.len()].copy_from_slice(name.as_bytes());
        hdr[100..107].copy_from_slice(b"0000644");
        let sz = format!("{:011o}", data.len());
        hdr[124..135].copy_from_slice(sz.as_bytes());
        hdr[156] = b'0';
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        hdr[148..156].fill(b' ');
        let cksum: u32 = hdr.iter().map(|&b| b as u32).sum();
        let cs = format!("{cksum:06o}\0 ");
        hdr[148..156].copy_from_slice(cs.as_bytes());
        out.extend_from_slice(&hdr);
        out.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        out.resize(out.len() + pad, 0);
    };
    let mut tar_bytes = Vec::new();
    let comic_xml = br#"<?xml version="1.0"?>
        <ComicInfo>
          <Series>Blade of Dawn</Series>
          <Number>03</Number>
          <Writer>Kenji Sato</Writer>
          <Penciller>Aoi Mori</Penciller>
          <Publisher>Shonen Test</Publisher>
          <Summary>Epic samurai adventure.</Summary>
          <Year>2025</Year><Month>4</Month><Day>12</Day>
          <Manga>YesAndRightToLeft</Manga>
          <LanguageISO>ja</LanguageISO>
        </ComicInfo>"#;
    make_tar_entry("ComicInfo.xml", comic_xml, &mut tar_bytes);
    for p in 1..=3u8 {
        let img = RgbImage::from_pixel(600, 900, Rgb([230, 220 - p * 20, 210]));
        let mut jpg = Vec::new();
        img.write_to(&mut Cursor::new(&mut jpg), ImageFormat::Jpeg)
            .unwrap();
        make_tar_entry(&format!("00{p}.jpg"), &jpg, &mut tar_bytes);
    }
    tar_bytes.resize(tar_bytes.len() + 1024, 0);
    fs::write(&cbt_path, &tar_bytes).unwrap();

    let info = inspect_source(&cbt_path, &root.join("insp-cbt")).unwrap();
    assert_eq!(info.kind, "comic");
    assert_eq!(info.title, "sample-manga");
    assert_eq!(info.author, "Kenji Sato");
    assert_eq!(info.direction, "rtl");
    assert_eq!(info.pages, 3);

    let cbt_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: cbt_path,
        title: info.title,
        author: info.author,
        direction: "rtl".into(),
        facing_pages: true,
        thumbnails: true,
        auto_contrast: true,
        ..Default::default()
    };
    let cbt_res = convert(&cbt_job, &root.join("out-cbt"), |_, _, _| {}).unwrap();
    assert_eq!(cbt_res.pages, 3);
    let cbt_kfx = KfxContainer::deserialize(&fs::read(&cbt_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&cbt_kfx);
    let cats = cbt_kfx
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
    let entries = title_cat.field(258).unwrap().as_list().unwrap();
    assert!(entries.iter().any(|e| {
        e.field(492).and_then(IonValue::as_str) == Some("publisher")
            && e.field(307).and_then(IonValue::as_str) == Some("Shonen Test")
    }));
    assert!(entries.iter().any(|e| {
        e.field(492).and_then(IonValue::as_str) == Some("issue_date")
            && e.field(307).and_then(IonValue::as_str) == Some("2025-04-12")
    }));

    // 2. Build a minimal PDF and convert through books::inspect_source + books::convert
    let pdf_path = root.join("manual.pdf");
    let pdf_bytes = b"%PDF-1.4\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >> endobj\n\
4 0 obj << /Title (Field Guide) /Author (Ada Lovelace) >> endobj\n\
trailer << /Root 1 0 R /Info 4 0 R >>\n%%EOF\n";
    fs::write(&pdf_path, pdf_bytes).unwrap();
    let pdf_info = inspect_source(&pdf_path, &root.join("insp-pdf")).unwrap();
    assert_eq!(pdf_info.title, "Field Guide");
    assert_eq!(pdf_info.author, "Ada Lovelace");
    assert_eq!(pdf_info.pages, 1);

    let pdf_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: pdf_path,
        title: pdf_info.title,
        author: pdf_info.author,
        ..Default::default()
    };
    let pdf_res = convert(&pdf_job, &root.join("out-pdf"), |_, _, _| {}).unwrap();
    assert_eq!(pdf_res.pages, 1);
    let pdf_kfx = KfxContainer::deserialize(&fs::read(&pdf_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&pdf_kfx);
    let pdf_feats = pdf_kfx
        .root_ion(585)
        .unwrap()
        .field(590)
        .unwrap()
        .as_list()
        .unwrap();
    assert!(
        pdf_feats
            .iter()
            .any(|f| f.field(492).and_then(IonValue::as_str) == Some("yj_pdf_support"))
    );
    assert!(
        pdf_feats
            .iter()
            .any(|f| f.field(492).and_then(IonValue::as_str) == Some("yj_textbook"))
    );
    assert!(
        !pdf_feats.iter().any(|f| {
            f.field(492).and_then(IonValue::as_str) == Some("yj_pdf_backed_fixed_layout")
        }),
        "Print Replica (yj_fixed_layout: 2) must not emit yj_pdf_backed_fixed_layout v2.0"
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn new_comic_settings_each_bust_conversion_cache() {
    use crate::kfx::KfxContainer;
    use kt_core::settings::ComicPanelMode;
    use std::collections::HashSet;

    let root = temp_dir("comic-cache-bust");
    let comic = root.join("comic");
    copy_dir(&fixtures_dir().join("comic-pages"), &comic);
    let out_dir = root.join("out");

    let base = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: comic,
        title: "Cache Bust Manga".into(),
        author: "Tester".into(),
        direction: "rtl".into(),
        compress: true,
        ..Default::default()
    };

    let first = convert(&base, &out_dir, |_, _, _| {}).unwrap();
    assert!(!first.cached);
    let repeat = convert(&base, &out_dir, |_, _, _| {}).unwrap();
    assert!(repeat.cached);
    assert_eq!(repeat.fingerprint, first.fingerprint);

    let mut seen_fps = HashSet::new();
    seen_fps.insert(first.fingerprint.clone());

    type JobMutator = fn(&mut ConvertJob);
    let variants: [(&str, JobMutator); 9] = [
        ("panel_mode=GuidedView", |j| {
            j.panel_mode = ComicPanelMode::GuidedView
        }),
        ("panel_mode=Off", |j| j.panel_mode = ComicPanelMode::Off),
        ("facing_pages=true", |j| j.facing_pages = true),
        ("webtoon_scroll=true", |j| j.webtoon_scroll = true),
        ("hdv_tiles=true", |j| j.hdv_tiles = true),
        ("thumbnails=true", |j| j.thumbnails = true),
        ("auto_contrast=true", |j| j.auto_contrast = true),
        ("clean_scans=false", |j| j.clean_scans = false),
        ("one_bit_bw=true", |j| j.one_bit_bw = true),
    ];

    for (label, mutate) in variants {
        let mut job = base.clone();
        mutate(&mut job);
        let res = convert(&job, &out_dir, |_, _, _| {}).unwrap();
        assert!(
            !res.cached,
            "changing {label} failed to bust conversion cache!"
        );
        assert!(
            seen_fps.insert(res.fingerprint.clone()),
            "changing {label} produced duplicate fingerprint!"
        );
        let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
        assert_kfx_spec_invariants(&kfx);
    }

    let _ = fs::remove_dir_all(root);
}
