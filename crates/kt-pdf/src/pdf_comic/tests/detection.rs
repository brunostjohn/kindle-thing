use super::{
    build_valid_pdf_with_xref, make_solid_jpeg, make_stream_obj, temp_pdf_path, zlib_compress,
};
use crate::{
    pdf_comic::{
        PdfComicDocument, analyze_pdf_bytes_is_comic, analyze_pdf_is_comic,
        extract_pdf_page_image_bytes,
    },
    pdf_kfx::{inspect_pdf_with_cover, parse_pdf_bytes},
};
use std::fs;

#[test]
fn pdf_comic_document_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PdfComicDocument>();
}

#[test]
fn detects_and_extracts_six_page_jpeg_comic_with_outlines() {
    let (dir, path) = temp_pdf_path("jpeg6", "saga_issue.pdf");
    let palette = [
        [210, 40, 40],
        [40, 190, 60],
        [40, 80, 215],
        [220, 180, 40],
        [180, 60, 200],
        [40, 185, 195],
    ];
    // 1: Catalog, 2: Pages, 3: Outlines, 4: Ch1, 5: Ch2, 6: Info
    let mut objs: Vec<(u32, Vec<u8>)> = vec![
        (
            1,
            b"<< /Type /Catalog /Pages 2 0 R /Outlines 3 0 R >>".to_vec(),
        ),
        (
            2,
            b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R] /Count 6 /MediaBox [0 0 600 900] >>"
                .to_vec(),
        ),
        (3, b"<< /Type /Outlines /First 4 0 R >>".to_vec()),
        (
            4,
            b"<< /Title (Issue 1: Opening) /Dest [10 0 R /Fit] /Next 5 0 R >>".to_vec(),
        ),
        (
            5,
            b"<< /Title (Issue 2: Climax) /Dest [13 0 R /Fit] >>".to_vec(),
        ),
        (
            6,
            b"<< /Title (Space Adventure) /Author (Artist) >>".to_vec(),
        ),
    ];

    for (i, &rgb) in palette.iter().enumerate() {
        let page_obj = 10 + i as u32;
        let content_obj = 20 + i as u32;
        let img_obj = 30 + i as u32;
        let jpg = make_solid_jpeg(600, 900, rgb);
        objs.push((
            page_obj,
            format!(
                "<< /Type /Page /Parent 2 0 R /Contents {content_obj} 0 R /Resources << /XObject << /Im0 {img_obj} 0 R >> >> >>"
            )
            .into_bytes(),
        ));
        let cs = b"q 600 0 0 900 0 0 cm /Im0 Do Q";
        objs.push((content_obj, make_stream_obj("", cs)));
        objs.push((
            img_obj,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 600 /Height 900 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                &jpg,
            ),
        ));
    }

    let pdf = build_valid_pdf_with_xref(&objs, 1, Some(6));
    fs::write(&path, &pdf).unwrap();

    let analysis = analyze_pdf_is_comic(&path).unwrap();
    assert!(analysis.is_comic, "expected comic: {analysis:?}");
    assert_eq!(analysis.page_count, 6);
    assert_eq!(analysis.sampled_pages, 4); // interior pages 1..=4
    assert_eq!(analysis.image_dominant_pages, 4);
    assert_eq!(analysis.median_text_chars, 0);
    assert!(analysis.has_color_images);
    assert!(!analysis.all_one_bit_scans);

    let doc = PdfComicDocument::open(&path).unwrap();
    assert_eq!(doc.page_count(), 6);
    assert_eq!(
        doc.chapter_map().get(&0).map(String::as_str),
        Some("Issue 1: Opening")
    );
    assert_eq!(
        doc.chapter_map().get(&3).map(String::as_str),
        Some("Issue 2: Climax")
    );
    for p in 0..6 {
        let bytes = doc.extract_page_image_bytes(p, 2200).unwrap();
        let decoded = image::load_from_memory(&bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (600, 900));
    }

    let (_meta, cover) = inspect_pdf_with_cover(&path, "Fallback").unwrap();
    assert!(cover.is_some(), "comic PDF should extract page-0 cover");

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn parses_pdf15_objstm_five_page_comic_and_extracts_all_pages() {
    let (dir, path) = temp_pdf_path("objstm5", "humble_objstm.pdf");

    // Pack Catalog (1), Pages (2), Info (3), and all 5 Page objects (10..=14) inside /ObjStm (50)!
    let embedded_objs: Vec<(u32, String)> = vec![
        (1, "<< /Type /Catalog /Pages 2 0 R >>".into()),
        (
            2,
            "<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R] /Count 5 /MediaBox [0 0 500 750] >>".into(),
        ),
        (
            3,
            "<< /Title (Compressed ObjStm Comic) /Author (Jane Doe) >>".into(),
        ),
        (
            10,
            "<< /Type /Page /Parent 2 0 R /Contents 20 0 R /Resources << /XObject << /Im0 30 0 R >> >> >>".into(),
        ),
        (
            11,
            "<< /Type /Page /Parent 2 0 R /Contents 21 0 R /Resources << /XObject << /Im0 31 0 R >> >> >>".into(),
        ),
        (
            12,
            "<< /Type /Page /Parent 2 0 R /Contents 22 0 R /Resources << /XObject << /Im0 32 0 R >> >> >>".into(),
        ),
        (
            13,
            "<< /Type /Page /Parent 2 0 R /Contents 23 0 R /Resources << /XObject << /Im0 33 0 R >> >> >>".into(),
        ),
        (
            14,
            "<< /Type /Page /Parent 2 0 R /Contents 24 0 R /Resources << /XObject << /Im0 34 0 R >> >> >>".into(),
        ),
    ];

    let mut header = String::new();
    let mut body = Vec::new();
    for (obj_num, text) in &embedded_objs {
        let rel_off = body.len();
        header.push_str(&format!("{obj_num} {rel_off} "));
        body.extend_from_slice(text.as_bytes());
        body.push(b'\n');
    }
    let first = header.len();
    let mut objstm_plain = header.into_bytes();
    objstm_plain.extend_from_slice(&body);
    let objstm_compressed = zlib_compress(&objstm_plain);

    let mut top_objs: Vec<(u32, Vec<u8>)> = Vec::new();
    top_objs.push((
        50,
        make_stream_obj(
            &format!(
                "/Type /ObjStm /N {} /First {first} /Filter /FlateDecode",
                embedded_objs.len()
            ),
            &objstm_compressed,
        ),
    ));
    for i in 0..5u32 {
        let jpg = make_solid_jpeg(500, 750, [60 + (i * 35) as u8, 120, 200]);
        let cs = zlib_compress(b"q 500 0 0 750 0 0 cm /Im0 Do Q");
        top_objs.push((20 + i, make_stream_obj("/Filter /FlateDecode", &cs)));
        top_objs.push((
            30 + i,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 500 /Height 750 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                &jpg,
            ),
        ));
    }

    let pdf = build_valid_pdf_with_xref(&top_objs, 1, Some(3));
    fs::write(&path, &pdf).unwrap();

    let meta = parse_pdf_bytes(&pdf, "Fallback").unwrap();
    assert_eq!(meta.title, "Compressed ObjStm Comic");
    assert_eq!(meta.page_count, 5);

    let analysis = analyze_pdf_bytes_is_comic(&pdf, Some(&path)).unwrap();
    assert!(
        analysis.is_comic,
        "ObjStm comic should be detected: {analysis:?}"
    );
    assert_eq!(analysis.page_count, 5);

    let doc = PdfComicDocument::open(&path).unwrap();
    assert_eq!(doc.page_count(), 5);
    for p in 0..5 {
        let bytes = doc.extract_page_image_bytes(p, 2200).unwrap();
        let img = image::load_from_memory(&bytes).unwrap();
        assert_eq!((img.width(), img.height()), (500, 750));
    }

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn stitches_four_page_multi_strip_flate_png_sub_predictor_comic() {
    let (dir, path) = temp_pdf_path("multistrip", "tiled_strips.pdf");

    fn encode_png_sub_rgb(w: usize, h: usize, color: [u8; 3]) -> Vec<u8> {
        let row_bytes = w * 3;
        let mut filtered = Vec::with_capacity((row_bytes + 1) * h);
        for _ in 0..h {
            filtered.push(1u8); // PNG Sub filter
            let mut raw = Vec::with_capacity(row_bytes);
            for _ in 0..w {
                raw.extend_from_slice(&color);
            }
            for x in 0..row_bytes {
                let left = if x >= 3 { raw[x - 3] } else { 0 };
                filtered.push(raw[x].wrapping_sub(left));
            }
        }
        zlib_compress(&filtered)
    }

    let top_strip = encode_png_sub_rgb(400, 200, [220, 40, 40]);
    let mid_strip = encode_png_sub_rgb(400, 200, [40, 200, 60]);
    let bot_strip = encode_png_sub_rgb(400, 200, [40, 80, 220]);

    let mut objs: Vec<(u32, Vec<u8>)> = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (
            2,
            b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R] /Count 4 /MediaBox [0 0 400 600] >>"
                .to_vec(),
        ),
        (
            30,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 400 /Height 200 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /FlateDecode /DecodeParms << /Predictor 11 /Colors 3 /BitsPerComponent 8 /Columns 400 >>",
                &top_strip,
            ),
        ),
        (
            31,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 400 /Height 200 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /FlateDecode /DecodeParms << /Predictor 11 /Colors 3 /BitsPerComponent 8 /Columns 400 >>",
                &mid_strip,
            ),
        ),
        (
            32,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 400 /Height 200 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /FlateDecode /DecodeParms << /Predictor 11 /Colors 3 /BitsPerComponent 8 /Columns 400 >>",
                &bot_strip,
            ),
        ),
        (
            20,
            make_stream_obj(
                "",
                b"q 400 0 0 200 0 400 cm /Im0 Do Q q 400 0 0 200 0 200 cm /Im1 Do Q q 400 0 0 200 0 0 cm /Im2 Do Q",
            ),
        ),
    ];

    for i in 0..4u32 {
        objs.push((
            10 + i,
            b"<< /Type /Page /Parent 2 0 R /Contents 20 0 R /Resources << /XObject << /Im0 30 0 R /Im1 31 0 R /Im2 32 0 R >> >> >>"
                .to_vec(),
        ));
    }

    let pdf = build_valid_pdf_with_xref(&objs, 1, None);
    fs::write(&path, &pdf).unwrap();

    let analysis = analyze_pdf_bytes_is_comic(&pdf, Some(&path)).unwrap();
    assert!(
        analysis.is_comic,
        "multi-strip comic should be detected: {analysis:?}"
    );

    let (bytes, total) = extract_pdf_page_image_bytes(&path, 0, 2200).unwrap();
    assert_eq!(total, 4);
    let stitched = image::load_from_memory(&bytes).unwrap().to_rgb8();
    assert_eq!((stitched.width(), stitched.height()), (400, 600));

    let top_px = stitched.get_pixel(200, 100).0;
    let mid_px = stitched.get_pixel(200, 300).0;
    let bot_px = stitched.get_pixel(200, 500).0;
    assert!(
        top_px[0] > 180 && top_px[1] < 80 && top_px[2] < 80,
        "top={top_px:?}"
    );
    assert!(
        mid_px[1] > 160 && mid_px[0] < 80 && mid_px[2] < 100,
        "mid={mid_px:?}"
    );
    assert!(
        bot_px[2] > 180 && bot_px[0] < 80 && bot_px[1] < 110,
        "bot={bot_px:?}"
    );

    let _ = fs::remove_dir_all(dir);
}
