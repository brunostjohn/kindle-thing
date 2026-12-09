use super::{
    build_valid_pdf_with_xref, make_solid_jpeg, make_stream_obj, temp_pdf_path, zlib_compress,
};
use crate::{
    pdf_comic::{PdfComicDocument, PdfPageOutput, analyze_pdf_is_comic},
    pdf_kfx::inspect_pdf_full,
};
use image::ImageFormat;
use std::{collections::HashMap, fs};

#[test]
fn renders_rotated_vector_and_text_page_via_hayro_tier2() {
    let (dir, path) = temp_pdf_path("hayro-tier2", "vector_rotated.pdf");
    // Page is 400x600 pt with /Rotate 90 -> effective 600x400 landscape.
    // Vector red fill + visible Helvetica text guarantees Tier 1 skips and Tier 2 `hayro` runs.
    let cs = b"0.88 0.12 0.12 rg 40 40 320 520 re f BT /F1 36 Tf 1 1 1 rg 80 300 Td (HELLO) Tj ET";
    let pdf = build_valid_pdf_with_xref(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (
                2,
                b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 400 600] >>".to_vec(),
            ),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /Rotate 90 /Contents 4 0 R /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >>"
                    .to_vec(),
            ),
            (4, make_stream_obj("", cs)),
        ],
        1,
        None,
    );
    fs::write(&path, &pdf).unwrap();

    let doc = PdfComicDocument::open(&path).unwrap();
    assert_eq!(doc.page_count(), 1);
    let jpeg = doc.extract_page_image_bytes(0, 1200).unwrap();
    let img = image::load_from_memory_with_format(&jpeg, ImageFormat::Jpeg)
        .unwrap()
        .to_rgb8();

    // /Rotate 90 flips 400x600 -> landscape 600x400, upscaled cleanly past 600pt!
    assert!(
        img.width() > img.height(),
        "expected landscape rotated render, got {}x{}",
        img.width(),
        img.height()
    );
    assert!(
        img.width() >= 1100,
        "expected hayro upscaling past 600pt, got {}x{}",
        img.width(),
        img.height()
    );

    // Outer margin should be crisp opaque white background
    let corner = img.get_pixel(4, 4).0;
    assert!(
        corner[0] > 240 && corner[1] > 240 && corner[2] > 240,
        "expected white border, got {corner:?}"
    );

    // Interior should contain strong red pixels from the vector rectangle
    let mut saw_red = false;
    let cy = img.height() / 2;
    for x in (img.width() / 4)..(img.width() * 3 / 4) {
        let p = img.get_pixel(x, cy).0;
        if p[0] > 180 && p[1] < 80 && p[2] < 80 {
            saw_red = true;
            break;
        }
    }
    assert!(saw_red, "expected rendered red vector fill on page");

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn inspect_pdf_full_and_worker_session_extract_raw_jpeg_and_rgb_outputs() {
    let (dir, path) = temp_pdf_path("worker-session", "mixed_comic_issue1.pdf");

    let jpg_p0 = make_solid_jpeg(500, 750, [215, 45, 45]);
    let jpg_p1 = make_solid_jpeg(500, 750, [45, 200, 70]);
    // Page 2: raw 8-bpc DeviceRGB FlateDecode (exercises zero-copy RgbImage::from_raw path)
    let mut raw_rgb_p2 = Vec::with_capacity(400 * 600 * 3);
    for _ in 0..(400 * 600) {
        raw_rgb_p2.extend_from_slice(&[30, 90, 225]);
    }
    let flate_p2 = zlib_compress(&raw_rgb_p2);
    // Page 3: Indexed CMYK palette (entry 0 = pure Cyan, entry 1 = Yellow -> RGB [255, 255, 0])
    let indexed_pixels_p3 = zlib_compress(&vec![1u8; 400 * 600]);
    // Page 4 & 5: image + visible vector/text -> hits Tier-2 hayro reusing session.render_cache!
    let jpg_p4 = make_solid_jpeg(500, 750, [190, 90, 210]);
    let jpg_p5 = make_solid_jpeg(500, 750, [230, 170, 40]);

    let objs: Vec<(u32, Vec<u8>)> = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (
            2,
            b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R] /Count 6 /MediaBox [0 0 500 750] >>"
                .to_vec(),
        ),
        (
            3,
            b"<< /Title (Worker Session Comic) /Author (Test Artist) >>".to_vec(),
        ),
        // Page 0: unrotated /DCTDecode -> PdfPageOutput::RawJpeg
        (
            10,
            b"<< /Type /Page /Parent 2 0 R /Contents 20 0 R /Resources << /XObject << /Im0 30 0 R >> >> >>"
                .to_vec(),
        ),
        (20, make_stream_obj("", b"q 500 0 0 750 0 0 cm /Im0 Do Q")),
        (
            30,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 500 /Height 750 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                &jpg_p0,
            ),
        ),
        // Page 1: /Rotate 90 /DCTDecode -> PdfPageOutput::Rgb with swapped 750x500 dims
        (
            11,
            b"<< /Type /Page /Parent 2 0 R /Rotate 90 /Contents 21 0 R /Resources << /XObject << /Im0 31 0 R >> >> >>"
                .to_vec(),
        ),
        (21, make_stream_obj("", b"q 500 0 0 750 0 0 cm /Im0 Do Q")),
        (
            31,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 500 /Height 750 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                &jpg_p1,
            ),
        ),
        // Page 2: FlateDecode DeviceRGB -> PdfPageOutput::Rgb
        (
            12,
            b"<< /Type /Page /Parent 2 0 R /Contents 22 0 R /Resources << /XObject << /Im0 32 0 R >> >> >>"
                .to_vec(),
        ),
        (22, make_stream_obj("", b"q 500 0 0 750 0 0 cm /Im0 Do Q")),
        (
            32,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 400 /Height 600 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /FlateDecode",
                &flate_p2,
            ),
        ),
        // Page 3: Indexed CMYK palette -> PdfPageOutput::Rgb (pure yellow [255, 255, 0])
        (
            13,
            b"<< /Type /Page /Parent 2 0 R /Contents 23 0 R /Resources << /XObject << /Im0 33 0 R >> >> >>"
                .to_vec(),
        ),
        (23, make_stream_obj("", b"q 500 0 0 750 0 0 cm /Im0 Do Q")),
        (
            33,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 400 /Height 600 /BitsPerComponent 8 /ColorSpace [/Indexed /DeviceCMYK 1 <FF000000 0000FF00>] /Filter /FlateDecode",
                &indexed_pixels_p3,
            ),
        ),
        // Page 4: full-bleed image + vector speech bubble -> Tier 2 hayro
        (
            14,
            b"<< /Type /Page /Parent 2 0 R /Contents 24 0 R /Resources << /XObject << /Im0 34 0 R >> /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >>"
                .to_vec(),
        ),
        (
            24,
            make_stream_obj(
                "",
                b"q 500 0 0 750 0 0 cm /Im0 Do Q BT /F1 18 Tf 40 680 Td (POW!) Tj ET",
            ),
        ),
        (
            34,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 500 /Height 750 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                &jpg_p4,
            ),
        ),
        // Page 5: second Tier-2 hayro page (verifies warm RenderCache reuse!)
        (
            15,
            b"<< /Type /Page /Parent 2 0 R /Contents 25 0 R /Resources << /XObject << /Im0 35 0 R >> /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >>"
                .to_vec(),
        ),
        (
            25,
            make_stream_obj(
                "",
                b"q 500 0 0 750 0 0 cm /Im0 Do Q BT /F1 18 Tf 40 680 Td (ZAP!) Tj ET",
            ),
        ),
        (
            35,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 500 /Height 750 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                &jpg_p5,
            ),
        ),
    ];

    let pdf = build_valid_pdf_with_xref(&objs, 1, Some(3));
    fs::write(&path, &pdf).unwrap();

    // Single-pass `inspect_pdf_full`
    let full = inspect_pdf_full(&path).unwrap();
    assert_eq!(full.info.title, "Worker Session Comic");
    assert_eq!(full.info.page_count, 6);
    assert!(full.is_comic, "expected comic classification");
    assert!(full.cover_jpeg.is_some(), "expected page-0 cover JPEG");

    // Lazy open + single reusable PdfWorkerSession
    let doc = PdfComicDocument::open_lazy(&path).unwrap();
    assert_eq!(doc.page_count(), 6);
    let mut session = doc.new_worker_session().unwrap();

    // Page 0: untouched RawJpeg passthrough!
    match doc.extract_page_output(0, 1200, &mut session).unwrap() {
        PdfPageOutput::RawJpeg(bytes) => assert_eq!(bytes, jpg_p0),
        PdfPageOutput::Rgb(_) => panic!("expected RawJpeg passthrough on page 0"),
    }

    // Prewarm remaining pages before extracting
    doc.prewarm_all_pages();

    // Page 1: rotated DCTDecode returns Rgb directly with swapped 750x500 dims
    match doc.extract_page_output(1, 1200, &mut session).unwrap() {
        PdfPageOutput::Rgb(rgb) => assert_eq!((rgb.width(), rgb.height()), (750, 500)),
        PdfPageOutput::RawJpeg(_) => panic!("expected Rgb for rotated page 1"),
    }

    // Page 2: FlateDecode DeviceRGB returns exact Rgb directly
    match doc.extract_page_output(2, 1200, &mut session).unwrap() {
        PdfPageOutput::Rgb(rgb) => {
            assert_eq!((rgb.width(), rgb.height()), (400, 600));
            assert_eq!(rgb.get_pixel(10, 10).0, [30, 90, 225]);
        }
        PdfPageOutput::RawJpeg(_) => panic!("expected Rgb for FlateDecode page 2"),
    }

    // Page 3: Indexed CMYK palette returns exact yellow [255, 255, 0]
    match doc.extract_page_output(3, 1200, &mut session).unwrap() {
        PdfPageOutput::Rgb(rgb) => {
            assert_eq!((rgb.width(), rgb.height()), (400, 600));
            assert_eq!(rgb.get_pixel(10, 10).0, [255, 255, 0]);
        }
        PdfPageOutput::RawJpeg(_) => panic!("expected Rgb for Indexed page 3"),
    }

    // Pages 4 & 5: Tier 2 hayro reusing the SAME session.render_cache
    for p in [4usize, 5usize] {
        match doc.extract_page_output(p, 900, &mut session).unwrap() {
            PdfPageOutput::Rgb(rgb) => {
                assert!(
                    rgb.width() >= 500 && rgb.height() >= 800,
                    "page {p} dims {}x{}",
                    rgb.width(),
                    rgb.height()
                );
            }
            PdfPageOutput::RawJpeg(_) => panic!("expected Rgb from hayro on page {p}"),
        }
    }

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn parallel_prewarm_sixteen_page_pdf15_xref_stream_comic() {
    let (dir, path) = temp_pdf_path("prewarm16", "manga_vol01_xref15.pdf");

    let total_pages = 16u32;
    let mut embedded: Vec<(u32, String)> = Vec::new();
    embedded.push((1, "<< /Type /Catalog /Pages 2 0 R >>".into()));
    let kids: String = (0..total_pages)
        .map(|i| format!("{} 0 R", 10 + i))
        .collect::<Vec<_>>()
        .join(" ");
    embedded.push((
        2,
        format!("<< /Type /Pages /Kids [{kids}] /Count {total_pages} /MediaBox [0 0 500 750] >>"),
    ));
    for i in 0..total_pages {
        embedded.push((
            10 + i,
            format!(
                "<< /Type /Page /Parent 2 0 R /Contents {} 0 R /Resources << /XObject << /Im0 {} 0 R >> >> >>",
                100 + i,
                200 + i
            ),
        ));
    }

    let mut hdr = String::new();
    let mut body = Vec::new();
    for (num, txt) in &embedded {
        let rel = body.len();
        hdr.push_str(&format!("{num} {rel} "));
        body.extend_from_slice(txt.as_bytes());
        body.push(b'\n');
    }
    let first = hdr.len();
    let mut objstm_plain = hdr.into_bytes();
    objstm_plain.extend_from_slice(&body);
    let objstm_comp = zlib_compress(&objstm_plain);

    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets: HashMap<u32, u32> = HashMap::new();

    let mut write_obj = |pdf: &mut Vec<u8>, num: u32, payload: &[u8]| {
        offsets.insert(num, pdf.len() as u32);
        pdf.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
        pdf.extend_from_slice(payload);
        pdf.extend_from_slice(b"\nendobj\n");
    };

    write_obj(
        &mut pdf,
        50,
        &make_stream_obj(
            &format!(
                "/Type /ObjStm /N {} /First {first} /Filter /FlateDecode",
                embedded.len()
            ),
            &objstm_comp,
        ),
    );

    let cs = zlib_compress(b"q 500 0 0 750 0 0 cm /Im0 Do Q");
    for i in 0..total_pages {
        let jpg = make_solid_jpeg(500, 750, [(40 + i * 12) as u8, 120, 180]);
        write_obj(
            &mut pdf,
            100 + i,
            &make_stream_obj("/Filter /FlateDecode", &cs),
        );
        write_obj(
            &mut pdf,
            200 + i,
            &make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 500 /Height 750 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                &jpg,
            ),
        );
    }

    // Spec-compliant PDF 1.5 /Type /XRef stream indexing compressed objects in ObjStm 50
    let xref_obj_num = 300u32;
    let xref_off = pdf.len() as u32;
    let mut xref_raw = Vec::new();
    let push_entry = |buf: &mut Vec<u8>, t: u8, f1: u32, f2: u8| {
        let b = f1.to_be_bytes();
        buf.extend_from_slice(&[t, b[1], b[2], b[3], f2]);
    };
    push_entry(&mut xref_raw, 2, 50, 0);
    push_entry(&mut xref_raw, 2, 50, 1);
    for i in 0..total_pages {
        push_entry(&mut xref_raw, 2, 50, (2 + i) as u8);
    }
    push_entry(&mut xref_raw, 1, offsets[&50], 0);
    for i in 0..total_pages {
        push_entry(&mut xref_raw, 1, offsets[&(100 + i)], 0);
    }
    for i in 0..total_pages {
        push_entry(&mut xref_raw, 1, offsets[&(200 + i)], 0);
    }
    push_entry(&mut xref_raw, 1, xref_off, 0);
    let xref_comp = zlib_compress(&xref_raw);
    let xref_stream = make_stream_obj(
        "/Type /XRef /Size 301 /W [1 3 1] /Index [1 2 10 16 50 1 100 16 200 16 300 1] /Root 1 0 R /Filter /FlateDecode",
        &xref_comp,
    );
    pdf.extend_from_slice(format!("{xref_obj_num} 0 obj\n").as_bytes());
    pdf.extend_from_slice(&xref_stream);
    pdf.extend_from_slice(format!("\nendobj\nstartxref\n{xref_off}\n%%EOF\n").as_bytes());

    fs::write(&path, &pdf).unwrap();

    let analysis = analyze_pdf_is_comic(&path).unwrap();
    assert!(analysis.is_comic);
    assert_eq!(analysis.page_count, 16);

    let doc = PdfComicDocument::open_lazy(&path).unwrap();
    assert_eq!(doc.page_count(), 16);
    doc.prewarm_all_pages();

    let mut session = doc.new_worker_session().unwrap();
    for p in 0..16 {
        match doc.extract_page_output(p, 2200, &mut session).unwrap() {
            PdfPageOutput::RawJpeg(bytes) => {
                let img = image::load_from_memory(&bytes).unwrap();
                assert_eq!((img.width(), img.height()), (500, 750));
            }
            PdfPageOutput::Rgb(_) => panic!("expected RawJpeg on page {p}"),
        }
    }

    let _ = fs::remove_dir_all(dir);
}
