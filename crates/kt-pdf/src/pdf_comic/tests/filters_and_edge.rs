use super::{
    build_valid_pdf_with_xref, make_solid_jpeg, make_stream_obj, temp_pdf_path, zlib_compress,
};
use crate::pdf_comic::{
    analyze_pdf_bytes_is_comic, analyze_pdf_is_comic, extract_pdf_cover_jpeg_if_raster,
};
use std::{fs, path::Path};

#[test]
fn rejects_academic_text_pdf_with_small_figure() {
    let (dir, path) = temp_pdf_path("academic", "linear_algebra_paper.pdf");
    let small_fig = make_solid_jpeg(200, 150, [90, 120, 160]);
    let prose = "The singular value decomposition factorizes every real matrix into orthogonal bases and nonnegative singular values. ".repeat(12);
    let text_stream =
        format!("BT /F1 11 Tf 72 720 Td ({prose}) Tj ET q 180 0 0 120 72 100 cm /Im0 Do Q");
    let mut objs: Vec<(u32, Vec<u8>)> = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (
            2,
            b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R] /Count 6 /MediaBox [0 0 612 792] >>"
                .to_vec(),
        ),
        (20, make_stream_obj("", text_stream.as_bytes())),
        (
            30,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 200 /Height 150 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                &small_fig,
            ),
        ),
    ];
    for i in 0..6u32 {
        objs.push((
            10 + i,
            b"<< /Type /Page /Parent 2 0 R /Contents 20 0 R /Resources << /XObject << /Im0 30 0 R >> >> >>"
                .to_vec(),
        ));
    }

    let pdf = build_valid_pdf_with_xref(&objs, 1, None);
    fs::write(&path, &pdf).unwrap();

    let analysis = analyze_pdf_is_comic(&path).unwrap();
    assert!(
        !analysis.is_comic,
        "academic text PDF must not be comic: {analysis:?}"
    );
    assert!(analysis.median_text_chars >= 500);

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn rejects_scanned_book_with_invisible_3tr_ocr_layer() {
    let (dir, path) = temp_pdf_path("ocr", "scanned_history_book.pdf");
    let scan_jpg = make_solid_jpeg(600, 900, [242, 240, 232]);
    let ocr_text =
        "Chapter text recognized by optical character recognition engine on a scanned book page. "
            .repeat(10);
    let cs = format!("q 600 0 0 900 0 0 cm /Im0 Do Q BT /F1 10 Tf 3 Tr ({ocr_text}) Tj ET");
    let mut objs: Vec<(u32, Vec<u8>)> = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (
            2,
            b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R] /Count 6 /MediaBox [0 0 600 900] >>"
                .to_vec(),
        ),
        (20, make_stream_obj("", cs.as_bytes())),
        (
            30,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 600 /Height 900 /BitsPerComponent 8 /ColorSpace /DeviceGray /Filter /DCTDecode",
                &scan_jpg,
            ),
        ),
    ];
    for i in 0..6u32 {
        objs.push((
            10 + i,
            b"<< /Type /Page /Parent 2 0 R /Contents 20 0 R /Resources << /XObject << /Im0 30 0 R >> >> >>"
                .to_vec(),
        ));
    }

    let pdf = build_valid_pdf_with_xref(&objs, 1, None);
    fs::write(&path, &pdf).unwrap();

    let analysis = analyze_pdf_is_comic(&path).unwrap();
    assert!(
        !analysis.is_comic,
        "OCR scanned text book must be rejected: {analysis:?}"
    );
    assert!(analysis.median_text_chars >= 400);

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn rejects_one_bit_bw_document_scans_unless_comic_hint_present() {
    let one_bit_raw = zlib_compress(&vec![0xFFu8; (800 / 8) * 1000]);
    let cs = b"q 600 0 0 800 0 0 cm /Im0 Do Q";
    let mut objs: Vec<(u32, Vec<u8>)> = vec![
        (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
        (
            2,
            b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R] /Count 6 /MediaBox [0 0 600 800] >>"
                .to_vec(),
        ),
        (20, make_stream_obj("", cs)),
        (
            30,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 800 /Height 1000 /BitsPerComponent 1 /ColorSpace /DeviceGray /Filter /FlateDecode",
                &one_bit_raw,
            ),
        ),
    ];
    for i in 0..6u32 {
        objs.push((
            10 + i,
            b"<< /Type /Page /Parent 2 0 R /Contents 20 0 R /Resources << /XObject << /Im0 30 0 R >> >> >>"
                .to_vec(),
        ));
    }
    let pdf = build_valid_pdf_with_xref(&objs, 1, None);

    // Without comic hint -> rejected as 1-bit document scan
    let scan_analysis =
        analyze_pdf_bytes_is_comic(&pdf, Some(Path::new("tax_return_2025.pdf"))).unwrap();
    assert!(
        !scan_analysis.is_comic,
        "1-bit scan must not be comic: {scan_analysis:?}"
    );
    assert!(scan_analysis.all_one_bit_scans);

    // Word-boundary false-positive check ("evolution" contains "vol")
    let evo_analysis =
        analyze_pdf_bytes_is_comic(&pdf, Some(Path::new("evolution_of_species.pdf"))).unwrap();
    assert!(!evo_analysis.is_comic);

    // With explicit manga hint -> accepted!
    let manga_analysis =
        analyze_pdf_bytes_is_comic(&pdf, Some(Path::new("Blame_Manga_Vol01.pdf"))).unwrap();
    assert!(
        manga_analysis.is_comic,
        "hinted 1-bit manga should be comic: {manga_analysis:?}"
    );
}

#[test]
fn rejects_single_page_pdfs_and_pure_text_cover_returns_none() {
    let (dir, text_path) = temp_pdf_path("onepage", "manual.pdf");
    let text_pdf = build_valid_pdf_with_xref(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (
                2,
                b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_vec(),
            ),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec(),
            ),
            (
                4,
                make_stream_obj("", b"BT /F1 12 Tf 72 720 Td (Pure text manual.) Tj ET"),
            ),
        ],
        1,
        None,
    );
    fs::write(&text_path, &text_pdf).unwrap();

    let analysis = analyze_pdf_is_comic(&text_path).unwrap();
    assert!(!analysis.is_comic);
    assert_eq!(analysis.page_count, 1);
    assert!(extract_pdf_cover_jpeg_if_raster(&text_path, &text_pdf).is_none());

    // Even a 1-page full-bleed JPEG PDF must stay is_comic == false (page_count < 3)
    let img_path = dir.join("poster.pdf");
    let jpg = make_solid_jpeg(600, 900, [180, 60, 60]);
    let img_pdf = build_valid_pdf_with_xref(
        &[
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (
                2,
                b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 600 900] >>".to_vec(),
            ),
            (
                3,
                b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /XObject << /Im0 5 0 R >> >> >>"
                    .to_vec(),
            ),
            (4, make_stream_obj("", b"q 600 0 0 900 0 0 cm /Im0 Do Q")),
            (
                5,
                make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 600 /Height 900 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                    &jpg,
                ),
            ),
        ],
        1,
        None,
    );
    fs::write(&img_path, &img_pdf).unwrap();

    let img_analysis = analyze_pdf_is_comic(&img_path).unwrap();
    assert!(!img_analysis.is_comic);
    assert_eq!(img_analysis.page_count, 1);
    assert!(extract_pdf_cover_jpeg_if_raster(&img_path, &img_pdf).is_some());

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn malformed_objstm_never_panics() {
    let bad_pdf = concat!(
        "%PDF-1.5\n",
        "1 0 obj << /Type /ObjStm /N 999999999 /First 50000 /Filter /FlateDecode /Length 6 >>\n",
        "stream\n",
        "notzlb\n",
        "endstream\n",
        "endobj\n",
        "2 0 obj << /Type /Catalog /Pages 3 0 R >> endobj\n",
        "3 0 obj << /Type /Pages /Kids [4 0 R] /Count 1 /MediaBox [0 0 612 792] >> endobj\n",
        "4 0 obj << /Type /Page /Parent 3 0 R >> endobj\n",
        "trailer << /Root 2 0 R >>\n%%EOF\n"
    );
    let analysis = analyze_pdf_bytes_is_comic(bad_pdf.as_bytes(), None).unwrap();
    assert!(!analysis.is_comic);
    assert_eq!(analysis.page_count, 1);
}
