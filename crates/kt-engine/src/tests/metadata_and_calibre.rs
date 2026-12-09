//! Offline ISBN/ASIN extraction, EBOK vs PDOC, series metadata, sidecar export, and Calibre folder flows.

use super::{kfx_audit::assert_kfx_spec_invariants, temp_dir};
use crate::{
    books::{ConvertJob, convert, export_book_bundle, inspect_source},
    calibre,
};
use std::{fs, path::Path};
use uuid::Uuid;

#[test]
fn extracts_isbn_and_asin_offline_and_emits_ebok_only_for_valid_kindle_asin() {
    use crate::kfx::KfxContainer;
    use image::{DynamicImage, Rgb, RgbImage};
    use std::io::Write;

    let root = temp_dir("isbn-asin-ebok");

    // 1. EPUB with OPF ISBN + explicit AMAZON ASIN -> inspect extracts both,
    //    conversion produces EBOK with real Kindle ASIN, and inspecting the resulting KFX reads ASIN back.
    let epub_with_ids = root.join("with-ids.epub");
    {
        let f = fs::File::create(&epub_with_ids).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let deflated = zip::write::SimpleFileOptions::default();
        z.start_file("mimetype", stored).unwrap();
        z.write_all(b"application/epub+zip").unwrap();
        z.start_file("META-INF/container.xml", deflated).unwrap();
        z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
        z.start_file("OEBPS/content.opf", deflated).unwrap();
        z.write_all(br#"<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf"><dc:identifier id="uid" opf:scheme="ISBN">urn:isbn:978-0-441-17271-9</dc:identifier><dc:identifier opf:scheme="AMAZON">mobi-asin:B00B7NPRY8</dc:identifier><dc:title>Dune</dc:title><dc:creator>Frank Herbert</dc:creator><dc:language>en</dc:language></metadata><manifest><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="ch1"/></spine></package>"#).unwrap();
        z.start_file("OEBPS/ch1.xhtml", deflated).unwrap();
        z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter 1</h1><p>Arrakis.</p></body></html>"#).unwrap();
        z.finish().unwrap();
    }

    let inspected = inspect_source(&epub_with_ids, &root.join("inspect-1")).unwrap();
    assert_eq!(inspected.isbn, "9780441172719");
    assert_eq!(inspected.asin, "B00B7NPRY8");

    let out_dir = root.join("out-epub");
    let job_id = Uuid::new_v4().to_string();
    // First convert with NO ASIN (or a print ISBN-10 in ASIN) -> must fall back to PDOC
    let pdoc_job = ConvertJob {
        id: job_id.clone(),
        source: epub_with_ids.clone(),
        title: "Dune".into(),
        author: "Frank Herbert".into(),
        isbn: "9780441172719".into(),
        asin: "0441172717".into(), // print ISBN-10 is NOT a Kindle ASIN
        direction: "ltr".into(),
        compress: true,
        ..Default::default()
    };
    let pdoc_res = convert(&pdoc_job, &out_dir, |_, _, _| {}).unwrap();
    let pdoc_kfx = KfxContainer::deserialize(&fs::read(&pdoc_res.output).unwrap()).unwrap();
    let pdoc_meta = pdoc_kfx.extract_metadata();
    assert_eq!(pdoc_meta.cde_content_type, "PDOC");
    assert_eq!(pdoc_meta.asin.len(), 32);
    // Inspecting a PDOC KFX with synthetic 32-char UUID must NOT treat UUID as Kindle ASIN
    let pdoc_inspected =
        inspect_source(Path::new(&pdoc_res.output), &root.join("inspect-pdoc-kfx")).unwrap();
    assert!(pdoc_inspected.asin.is_empty());

    // Now set real Kindle ASIN on the same job_id -> cache invalidates and produces EBOK!
    let ebok_job = ConvertJob {
        asin: "B00B7NPRY8".into(),
        ..pdoc_job.clone()
    };
    let ebok_res = convert(&ebok_job, &out_dir, |_, _, _| {}).unwrap();
    assert!(
        !ebok_res.cached,
        "adding ASIN must invalidate cached PDOC output"
    );
    let ebok_kfx = KfxContainer::deserialize(&fs::read(&ebok_res.output).unwrap()).unwrap();
    let ebok_meta = ebok_kfx.extract_metadata();
    assert_eq!(ebok_meta.cde_content_type, "EBOK");
    assert_eq!(ebok_meta.asin, "B00B7NPRY8");
    let ebok_inspected =
        inspect_source(Path::new(&ebok_res.output), &root.join("inspect-ebok-kfx")).unwrap();
    assert_eq!(ebok_inspected.asin, "B00B7NPRY8");

    // 2. EPUB without OPF ISBN falls back to scanning copyright page XHTML
    let epub_copyright = root.join("copyright-only.epub");
    {
        let f = fs::File::create(&epub_copyright).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let deflated = zip::write::SimpleFileOptions::default();
        z.start_file("mimetype", stored).unwrap();
        z.write_all(b"application/epub+zip").unwrap();
        z.start_file("META-INF/container.xml", deflated).unwrap();
        z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
        z.start_file("OEBPS/content.opf", deflated).unwrap();
        z.write_all(br#"<?xml version="1.0" encoding="utf-8"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">custom-id-123</dc:identifier><dc:title>Project Hail Mary</dc:title><dc:creator>Andy Weir</dc:creator><dc:language>en</dc:language></metadata><manifest><item id="cp" href="copyright.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="cp"/></spine></package>"#).unwrap();
        z.start_file("OEBPS/copyright.xhtml", deflated).unwrap();
        z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><p>Copyright &#169; 2021. eBook ISBN 978-0-593-13520-4.</p></body></html>"#).unwrap();
        z.finish().unwrap();
    }
    let cp_info = inspect_source(&epub_copyright, &root.join("inspect-cp")).unwrap();
    assert_eq!(cp_info.isbn, "9780593135204");
    assert!(cp_info.asin.is_empty());

    // 3. CBZ ComicInfo.xml extracts GTIN (ISBN) and Amazon Web URL (ASIN) and converts to EBOK KFX
    let cbz_path = root.join("comic-ids.cbz");
    let page_jpg = root.join("p1.jpg");
    let mut comic_img = RgbImage::new(200, 300);
    for y in 0..300 {
        for x in 0..200 {
            let c = if x < 100 {
                Rgb([200, 50, 50])
            } else {
                Rgb([50, 50, 200])
            };
            comic_img.put_pixel(x, y, c);
        }
    }
    DynamicImage::ImageRgb8(comic_img).save(&page_jpg).unwrap();
    let page_bytes = fs::read(&page_jpg).unwrap();
    {
        let f = fs::File::create(&cbz_path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        z.start_file("001.jpg", opts).unwrap();
        z.write_all(&page_bytes).unwrap();
        z.start_file("ComicInfo.xml", opts).unwrap();
        z.write_all(br#"<?xml version="1.0"?><ComicInfo><Manga>Yes</Manga><Writer>Tatsuki Fujimoto</Writer><GTIN>978-1-9747-0993-9</GTIN><Web>https://www.amazon.com/Chainsaw-Man-Vol-1-ebook/dp/B08K8X4X52/ref=sr_1_1</Web></ComicInfo>"#).unwrap();
        z.finish().unwrap();
    }
    let comic_info = inspect_source(&cbz_path, &root.join("inspect-cbz")).unwrap();
    assert_eq!(comic_info.isbn, "9781974709939");
    assert_eq!(comic_info.asin, "B08K8X4X52");
    let comic_job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: cbz_path,
        title: "Chainsaw Man Vol. 1".into(),
        author: comic_info.author,
        isbn: comic_info.isbn,
        asin: comic_info.asin,
        direction: comic_info.direction,
        compress: true,
        ..Default::default()
    };
    let comic_res = convert(&comic_job, &root.join("out-cbz"), |_, _, _| {}).unwrap();
    let (comic_kfx_meta, _) = KfxContainer::inspect_file(Path::new(&comic_res.output)).unwrap();
    assert_eq!(comic_kfx_meta.cde_content_type, "EBOK");
    assert_eq!(comic_kfx_meta.asin, "B08K8X4X52");

    // 4. MOBI EXTH 104 (ISBN) + 113 (ASIN) extraction
    let mobi_path = root.join("exth-sample.azw3");
    {
        let mut exth_recs = Vec::new();
        let push_rec = |buf: &mut Vec<u8>, rtype: u32, val: &[u8]| {
            buf.extend_from_slice(&rtype.to_be_bytes());
            buf.extend_from_slice(&((8 + val.len()) as u32).to_be_bytes());
            buf.extend_from_slice(val);
        };
        push_rec(&mut exth_recs, 100, b"Frank Herbert");
        push_rec(&mut exth_recs, 104, b"978-0-441-17271-9");
        push_rec(&mut exth_recs, 113, b"B00B7NPRY8");
        push_rec(&mut exth_recs, 503, b"Dune");

        let mobi_hdr_len = 232usize;
        let mut rec0 = vec![0u8; 16 + mobi_hdr_len];
        rec0[16..20].copy_from_slice(b"MOBI");
        rec0[20..24].copy_from_slice(&(mobi_hdr_len as u32).to_be_bytes());
        rec0[128..132].copy_from_slice(&0x40u32.to_be_bytes()); // EXTH flag

        rec0.extend_from_slice(b"EXTH");
        rec0.extend_from_slice(&((12 + exth_recs.len()) as u32).to_be_bytes());
        rec0.extend_from_slice(&4u32.to_be_bytes()); // 4 records
        rec0.extend_from_slice(&exth_recs);

        let mut pdb = vec![0u8; 78 + 8];
        pdb[0..4].copy_from_slice(b"Dune");
        pdb[76..78].copy_from_slice(&1u16.to_be_bytes()); // 1 record
        pdb[78..82].copy_from_slice(&86u32.to_be_bytes()); // rec0 offset
        pdb.extend_from_slice(&rec0);
        fs::write(&mobi_path, pdb).unwrap();
    }
    let mobi_info = inspect_source(&mobi_path, &root.join("inspect-mobi")).unwrap();
    assert_eq!(mobi_info.title, "Dune");
    assert_eq!(mobi_info.author, "Frank Herbert");
    assert_eq!(mobi_info.isbn, "9780441172719");
    assert_eq!(mobi_info.asin, "B00B7NPRY8");

    let _ = fs::remove_dir_all(root);
}

#[test]
fn emits_series_metadata_custom_cover_and_exports_kfx_sidecar_bundle() {
    use crate::{ion::IonValue, kfx::KfxContainer};
    let root = temp_dir("series-export");
    let md_path = root.join("way_of_kings.md");
    fs::write(
        &md_path,
        "# Prelude\n\nIn the storm, Kaladin Stormblessed felt melancholy yet remained tenacious. Later, Kaladin Stormblessed spoke with Dalinar Kholin about the ubiquitous storm and ephemeral silence. Even Kaladin Stormblessed saw Dalinar Kholin was magnanimous and sagacious across Roshar.\n",
    )
    .unwrap();

    let custom_cov_path = root.join("my_cover.jpg");
    let cov_img = image::RgbImage::from_pixel(300, 450, image::Rgb([180, 45, 55]));
    fs::write(
        &custom_cov_path,
        crate::images::encode_opaque_jpeg_rgb(&cov_img, 85).unwrap(),
    )
    .unwrap();

    let book_out = root.join("out-book");
    let res = convert(
        &ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: md_path,
            title: "The Way of Kings".into(),
            author: "Brandon Sanderson".into(),
            series: "The Stormlight Archive".into(),
            series_index: "1".into(),
            asin: "B09SERIEST".into(),
            custom_cover: Some(custom_cov_path.clone()),
            auto_generate_covers: true,
            ..Default::default()
        },
        &book_out,
        |_, _, _| {},
    )
    .unwrap();

    let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&kfx);

    // Verify $490 book_metadata contains standard title/author/ASIN and omits non-standard series keys
    let meta = kfx.root_ion(490).expect("$490 metadata must exist");
    let mut found_title = None;
    let mut found_series = None;
    let mut found_pos = None;
    if let Some(cats) = meta.field(491).and_then(IonValue::as_list) {
        for cat in cats {
            if let Some(entries) = cat.field(258).and_then(IonValue::as_list) {
                for entry in entries {
                    let k = entry.field(492).and_then(IonValue::as_str);
                    let v = entry.field(307).and_then(IonValue::as_str);
                    if k == Some("title") {
                        found_title = v.map(str::to_owned);
                    } else if k == Some("series_name") {
                        found_series = v.map(str::to_owned);
                    } else if k == Some("series_position") {
                        found_pos = v.map(str::to_owned);
                    }
                }
            }
        }
    }
    assert_eq!(found_title.as_deref(), Some("The Way of Kings"));
    assert_eq!(found_series, None);
    assert_eq!(found_pos, None);

    // Verify export_book_bundle exports KFX + .sdr (X-Ray + Word Wise) + lockscreen thumbnail
    let export_dir = root.join("exported");
    let exported =
        export_book_bundle(Path::new(&res.output), &export_dir, "The Way of Kings").unwrap();
    assert!(exported.is_file());
    assert!(
        export_dir
            .join("The Way of Kings.sdr/XRAY.entities.B09SERIEST.asc")
            .is_file()
    );
    assert!(
        export_dir
            .join("The Way of Kings.sdr/LanguageLayer.en.B09SERIEST.kll")
            .is_file()
    );
    assert!(
        export_dir
            .join("thumbnail_B09SERIEST_EBOK_portrait.jpg")
            .is_file()
    );

    // Verify Series metadata on Comic KFX too
    let comic_dir = root.join("sample-comic");
    fs::create_dir_all(&comic_dir).unwrap();
    let page_img = image::RgbImage::from_pixel(400, 600, image::Rgb([240, 240, 240]));
    fs::write(
        comic_dir.join("001.jpg"),
        crate::images::encode_opaque_jpeg_rgb(&page_img, 85).unwrap(),
    )
    .unwrap();
    let comic_out = root.join("out-comic");
    let comic_res = convert(
        &ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: comic_dir,
            title: "Akira Vol. 1".into(),
            author: "Katsuhiro Otomo".into(),
            series: "Akira".into(),
            series_index: "1".into(),
            direction: "rtl".into(),
            custom_cover: Some(custom_cov_path),
            ..Default::default()
        },
        &comic_out,
        |_, _, _| {},
    )
    .unwrap();
    let comic_kfx = KfxContainer::deserialize(&fs::read(&comic_res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&comic_kfx);
    let comic_meta = comic_kfx.root_ion(490).unwrap();
    let mut comic_title = None;
    let mut comic_series = None;
    if let Some(cats) = comic_meta.field(491).and_then(IonValue::as_list) {
        for cat in cats {
            if let Some(entries) = cat.field(258).and_then(IonValue::as_list) {
                for entry in entries {
                    let k = entry.field(492).and_then(IonValue::as_str);
                    let v = entry.field(307).and_then(IonValue::as_str);
                    if k == Some("title") {
                        comic_title = v.map(str::to_owned);
                    } else if k == Some("series_name") {
                        comic_series = v.map(str::to_owned);
                    }
                }
            }
        }
    }
    assert_eq!(comic_title.as_deref(), Some("Akira Vol. 1"));
    assert_eq!(comic_series, None);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn calibre_folder_and_sibling_sidecar_flow_into_kfx_and_lockscreen_cover() {
    use crate::kfx::KfxContainer;
    let root = temp_dir("calibre-e2e");
    let lib_root = root.join("Calibre Library");
    let book_dir = lib_root.join("Brandon Sanderson").join("Mistborn (42)");
    fs::create_dir_all(&book_dir).unwrap();
    fs::write(lib_root.join("metadata.db"), b"SQLite format 3\0").unwrap();

    let md_file = book_dir.join("Mistborn.md");
    fs::write(
        &md_file,
        "# Prologue\n\n\
         Ash fell from the sky over Luthadel as Kelsier watched the mists swirl around Kelsier.\n\n\
         Vin stepped out into the evening air beside Kelsier and gazed toward the Keep.\n",
    )
    .unwrap();

    let cov_img = image::RgbImage::from_pixel(300, 450, image::Rgb([40, 60, 120]));
    let cov_bytes = crate::images::encode_opaque_jpeg_rgb(&cov_img, 88).unwrap();
    fs::write(book_dir.join("cover.jpg"), &cov_bytes).unwrap();

    fs::write(
        book_dir.join("metadata.opf"),
        r##"<?xml version='1.0' encoding='utf-8'?>
<package xmlns="http://www.idpf.org/2007/opf" unique-identifier="uuid_id" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
<dc:title>The Final Empire</dc:title>
<dc:creator opf:role="aut">Brandon Sanderson</dc:creator>
<dc:identifier opf:scheme="ISBN">9780765311788</dc:identifier>
<dc:identifier opf:scheme="AMAZON">B002GYI9C4</dc:identifier>
<dc:subject>Fantasy</dc:subject>
<dc:subject>Epic</dc:subject>
<meta name="calibre:series" content="Mistborn"/>
<meta name="calibre:series_index" content="1"/>
<meta name="calibre:rating" content="10"/>
  </metadata>
</package>"##,
    )
    .unwrap();

    assert!(calibre::is_calibre_library_root(&lib_root));
    assert!(calibre::is_calibre_book_folder(&book_dir));

    let scanned = calibre::scan_calibre_library(&lib_root, |_, _| {}).unwrap();
    assert_eq!(scanned.len(), 1);
    assert_eq!(scanned[0].title, "The Final Empire");
    assert_eq!(scanned[0].rating, Some(5));
    assert_eq!(
        calibre::search_calibre_books(&scanned, "mistborn sanderson").len(),
        1
    );

    // 1. Inspecting the Calibre book folder directly yields rich OPF metadata + cover.jpg
    let folder_inspect = inspect_source(&book_dir, &root.join("insp-folder")).unwrap();
    assert_eq!(folder_inspect.kind, "book");
    assert_eq!(folder_inspect.title, "The Final Empire");
    assert_eq!(folder_inspect.author, "Brandon Sanderson");
    assert_eq!(folder_inspect.series, "Mistborn");
    assert_eq!(folder_inspect.series_index, "1");
    assert_eq!(folder_inspect.isbn, "9780765311788");
    assert_eq!(folder_inspect.asin, "B002GYI9C4");
    assert!(folder_inspect.custom_cover.is_some());

    // 2. Inspecting the single .md file inside the Calibre folder enriches from sibling OPF
    let file_inspect = inspect_source(&md_file, &root.join("insp-file")).unwrap();
    assert_eq!(file_inspect.author, "Brandon Sanderson");
    assert_eq!(file_inspect.series, "Mistborn");
    assert_eq!(file_inspect.asin, "B002GYI9C4");
    assert!(file_inspect.custom_cover.is_some());

    // 3. Converting the Calibre book folder directly produces valid KFX + lockscreen cover sidecar
    let conv_dir = root.join("out-calibre");
    let res = convert(
        &ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: book_dir,
            title: folder_inspect.title,
            author: folder_inspect.author,
            series: folder_inspect.series,
            series_index: folder_inspect.series_index,
            isbn: folder_inspect.isbn,
            asin: folder_inspect.asin,
            custom_cover: folder_inspect.custom_cover,
            direction: "ltr".into(),
            ..Default::default()
        },
        &conv_dir,
        |_, _, _| {},
    )
    .unwrap();
    let kfx = KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap();
    assert_kfx_spec_invariants(&kfx);
    assert!(
        conv_dir
            .join("sidecars/thumbnail_B002GYI9C4_EBOK_portrait.jpg")
            .is_file()
    );

    let _ = fs::remove_dir_all(root);
}
