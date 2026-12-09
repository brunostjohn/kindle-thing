use super::{
    build_valid_pdf_with_xref, make_solid_jpeg, make_stream_obj, temp_pdf_path, zlib_compress,
};
use crate::pdf_comic::PdfComicDocument;
use kt_media::images::{
    ComicPageInputs, CustomPageSource, ImageOptions, RenderedPageSource, prepare_comic_into_spool,
};
use std::fs;

#[test]
fn pdf_comic_document_works_via_custom_page_source_trait() {
    let (dir, path) = temp_pdf_path("custom-src", "trait_check.pdf");
    let jpg = make_solid_jpeg(400, 600, [210, 80, 60]);
    let mut raw_rgb = Vec::with_capacity(400 * 600 * 3);
    for _ in 0..(400 * 600) {
        raw_rgb.extend_from_slice(&[50, 140, 220]);
    }
    let flate_rgb = zlib_compress(&raw_rgb);

    let objs: Vec<(u32, Vec<u8>)> = vec![
        (
            1,
            b"<< /Type /Catalog /Pages 2 0 R /Outlines 3 0 R >>".to_vec(),
        ),
        (
            2,
            b"<< /Type /Pages /Kids [10 0 R 11 0 R] /Count 2 /MediaBox [0 0 400 600] >>".to_vec(),
        ),
        (3, b"<< /Type /Outlines /First 4 0 R >>".to_vec()),
        (
            4,
            b"<< /Title (Act One) /Dest [10 0 R /Fit] /Next 5 0 R >>".to_vec(),
        ),
        (5, b"<< /Title (Act Two) /Dest [11 0 R /Fit] >>".to_vec()),
        (
            10,
            b"<< /Type /Page /Parent 2 0 R /Contents 20 0 R /Resources << /XObject << /Im0 30 0 R >> >> >>"
                .to_vec(),
        ),
        (20, make_stream_obj("", b"q 400 0 0 600 0 0 cm /Im0 Do Q")),
        (
            30,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 400 /Height 600 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                &jpg,
            ),
        ),
        (
            11,
            b"<< /Type /Page /Parent 2 0 R /Contents 21 0 R /Resources << /XObject << /Im0 31 0 R >> >> >>"
                .to_vec(),
        ),
        (21, make_stream_obj("", b"q 400 0 0 600 0 0 cm /Im0 Do Q")),
        (
            31,
            make_stream_obj(
                "/Type /XObject /Subtype /Image /Width 400 /Height 600 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /FlateDecode",
                &flate_rgb,
            ),
        ),
    ];
    let pdf = build_valid_pdf_with_xref(&objs, 1, None);
    fs::write(&path, &pdf).unwrap();

    let doc = PdfComicDocument::open_lazy(&path).unwrap();
    let src: &dyn CustomPageSource = &doc;
    assert_eq!(src.page_count(), 2);
    assert_eq!(src.chapter_for_page(0).as_deref(), Some("Act One"));
    assert_eq!(src.chapter_for_page(1).as_deref(), Some("Act Two"));
    assert_eq!(src.page_label(0), "page-0001.jpg");

    let mut session = src.create_worker_session();
    assert!(matches!(
        session.extract_page(0, 1200).unwrap(),
        RenderedPageSource::RawJpeg(_)
    ));
    assert!(matches!(
        session.extract_page(1, 1200).unwrap(),
        RenderedPageSource::Rgb(_)
    ));

    let prepared = prepare_comic_into_spool(
        ComicPageInputs::Custom {
            source: src,
            target_max_dim: 1200,
        },
        &ImageOptions::default(),
        None,
        |_| {},
    )
    .unwrap();
    assert_eq!(prepared.len(), 2);
    assert_eq!((prepared[0].width, prepared[0].height), (400, 600));
    assert_eq!(prepared[0].chapter.as_deref(), Some("Act One"));
    assert_eq!(prepared[1].chapter.as_deref(), Some("Act Two"));

    let _ = fs::remove_dir_all(dir);
}
