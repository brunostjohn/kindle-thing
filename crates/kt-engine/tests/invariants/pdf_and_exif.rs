//! Self-contained invariants for EXIF orientation normalization, PDF comic autodetection
//! negative/positive controls, Japanese vertical/mixed writing, CSS gradients/illustrated
//! layout, and KFX Dictionary compilation.

use super::kfx_spec::{assert_kfx_firmware_spec, has_format_feature};
use image::{Rgb, RgbImage};
use kt_core::{model::ConvertJob, settings::KindleModel};
use kt_engine::{
    books::{convert, inspect_source},
    images::encode_opaque_jpeg_rgb,
    kfx::{KfxContainer, extract_kfx_comic_to_cbz},
};
use std::{
    fs::{self, File},
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
};
use uuid::Uuid;
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kt-inv-pe-{tag}-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Inject an APP1 EXIF segment with Orientation tag (0x0112) = `orientation` (e.g. 6 = 90° CW)
/// immediately after the JPEG SOI marker (`FF D8`).
fn inject_exif_orientation(jpeg: &[u8], orientation: u16) -> Vec<u8> {
    assert!(jpeg.len() > 2 && jpeg[0] == 0xFF && jpeg[1] == 0xD8);
    // Little-endian TIFF header + 1 IFD entry (tag 0x0112, type SHORT=3, count=1, value=orientation)
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"Exif\0\0");
    tiff.extend_from_slice(b"II"); // little-endian
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes()); // offset to IFD0
    tiff.extend_from_slice(&1u16.to_le_bytes()); // 1 entry
    tiff.extend_from_slice(&0x0112u16.to_le_bytes()); // Orientation
    tiff.extend_from_slice(&3u16.to_le_bytes()); // SHORT
    tiff.extend_from_slice(&1u32.to_le_bytes()); // count = 1
    tiff.extend_from_slice(&orientation.to_le_bytes());
    tiff.extend_from_slice(&0u16.to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD = 0

    let seg_len = (tiff.len() + 2) as u16;
    let mut out = Vec::with_capacity(jpeg.len() + tiff.len() + 4);
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&seg_len.to_be_bytes());
    out.extend_from_slice(&tiff);
    out.extend_from_slice(&jpeg[2..]);
    out
}

#[test]
fn exif_orientation_6_jpeg_renders_upright_portrait() {
    let dir = temp_dir("exif6");
    let cbz = dir.join("exif6.cbz");
    let mut zip = ZipWriter::new(File::create(&cbz).unwrap());
    let opt = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

    // Source pixel buffer is landscape 600x400 with EXIF Orientation 6 (90° CW -> portrait 400x600!)
    // Paint left column (x < 100) bright RED so after 90° CW rotation it becomes the TOP band (y < 100)!
    let mut raw_img = RgbImage::from_pixel(600, 400, Rgb([230, 230, 230]));
    for y in 0..400 {
        for x in 0..100 {
            raw_img.put_pixel(x, y, Rgb([230, 20, 20]));
        }
    }
    let jpg_exif6 = inject_exif_orientation(&encode_opaque_jpeg_rgb(&raw_img, 90).unwrap(), 6);
    zip.start_file("01_cover.jpg", opt).unwrap();
    zip.write_all(&jpg_exif6).unwrap();
    zip.finish().unwrap();

    let work = dir.join("work");
    let insp = inspect_source(&cbz, &work).unwrap();
    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: cbz,
        title: insp.title,
        direction: "ltr".into(),
        compress: false,
        clean_scans: false,
        kindle_model: KindleModel::ScribeColorsoft,
        generate_xray: false,
        generate_wordwise: false,
        ..ConvertJob::default()
    };
    let res = convert(&job, &work, |_, _, _| {}).unwrap();
    let kfx_bytes = fs::read(&res.output).unwrap();
    let kfx = KfxContainer::deserialize(&kfx_bytes).unwrap();
    assert_kfx_firmware_spec("exif6", &kfx);

    let pulled = dir.join("pulled.cbz");
    extract_kfx_comic_to_cbz(&kfx_bytes, &pulled).unwrap();
    let mut z = ZipArchive::new(File::open(&pulled).unwrap()).unwrap();
    let mut p0_bytes = Vec::new();
    z.by_name("0001.jpg")
        .unwrap()
        .read_to_end(&mut p0_bytes)
        .unwrap();
    let img = image::load_from_memory(&p0_bytes).unwrap().to_rgb8();
    assert!(
        img.height() > img.width(),
        "EXIF Orientation 6 must rotate 600x400 into upright portrait, got {}x{}",
        img.width(),
        img.height()
    );
    let top_px = img.get_pixel(img.width() / 2, 20);
    assert!(
        top_px[0] > 180 && top_px[1] < 80,
        "rotated top band must be RED (UP), got {top_px:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn japanese_vertical_mixed_writing_and_kfx_dictionary_hold_firmware_spec() {
    let dir = temp_dir("jp_dict");

    // 1. Japanese vertical-rl + horizontal-tb + ruby + tate-chu-yoko + bouten EPUB
    let jp_epub = dir.join("jp_vertical.epub");
    let mut zip = ZipWriter::new(File::create(&jp_epub).unwrap());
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
        r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">jp-vert</dc:identifier><dc:title>縦書きテスト</dc:title><dc:creator>著者</dc:creator><dc:language>ja-JP</dc:language></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/><item id="c2" href="ch2.xhtml" media-type="application/xhtml+xml"/></manifest><spine page-progression-direction="rtl"><itemref idref="c1"/><itemref idref="c2"/></spine></package>"#.as_bytes(),
    ).unwrap();
    zip.start_file("OEBPS/ch1.xhtml", defl).unwrap();
    zip.write_all(
        r#"<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml"><head><style>body { writing-mode: vertical-rl; } .tcy { text-combine-upright: all; } .em { text-emphasis-style: filled sesame; text-emphasis-color: #b01010; }</style></head><body><h1>第一章</h1><p><ruby>死神<rt>しにがみ</rt></ruby>の<span class="tcy">2026</span>年<span class="em">強調</span>テスト。</p></body></html>"#.as_bytes(),
    ).unwrap();
    zip.start_file("OEBPS/ch2.xhtml", defl).unwrap();
    zip.write_all(
        r#"<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml"><head><style>body { writing-mode: horizontal-tb; }</style></head><body><h1>Appendix</h1><p>Horizontal appendix text.</p></body></html>"#.as_bytes(),
    ).unwrap();
    zip.finish().unwrap();

    let w_jp = dir.join("w_jp");
    let insp_jp = inspect_source(&jp_epub, &w_jp).unwrap();
    assert_eq!(insp_jp.direction, "rtl");
    let job_jp = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: jp_epub,
        title: insp_jp.title,
        author: insp_jp.author,
        language: "ja-JP".into(),
        direction: "rtl".into(),
        kindle_model: KindleModel::ScribeColorsoft,
        generate_xray: false,
        generate_wordwise: false,
        ..ConvertJob::default()
    };
    let res_jp = convert(&job_jp, &w_jp, |_, _, _| {}).unwrap();
    let kfx_jp = KfxContainer::deserialize(&fs::read(&res_jp.output).unwrap()).unwrap();
    assert_kfx_firmware_spec("jp_vertical", &kfx_jp);
    assert!(
        has_format_feature(&kfx_jp, "yj_mixed_writing_mode")
            || has_format_feature(&kfx_jp, "jpvertical-reflow-language"),
        "Japanese vertical/mixed EPUB must declare vertical/mixed writing feature"
    );

    // 2. Native KFX Dictionary EPUB (<idx:entry> / <idx:orth> / <idx:iform>)
    let dict_epub = dir.join("mini_dict.epub");
    let mut z2 = ZipWriter::new(File::create(&dict_epub).unwrap());
    z2.start_file("mimetype", stored).unwrap();
    z2.write_all(b"application/epub+zip").unwrap();
    z2.start_file("META-INF/container.xml", defl).unwrap();
    z2.write_all(
        br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
    ).unwrap();
    z2.start_file("OEBPS/content.opf", defl).unwrap();
    z2.write_all(
        br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">dict-1</dc:identifier><dc:title>Mini Dictionary</dc:title><dc:creator>Lexicon</dc:creator><dc:language>en</dc:language><x-metadata><DictionaryInLanguage>en</DictionaryInLanguage><DictionaryOutLanguage>en</DictionaryOutLanguage></x-metadata></metadata><manifest><item id="e1" href="entries.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="e1"/></spine></package>"#,
    ).unwrap();
    z2.start_file("OEBPS/entries.xhtml", defl).unwrap();
    z2.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml" xmlns:idx="https://kindlegen.s3.amazonaws.com/AmazonKindlePublishingGuidelines.pdf"><body><idx:entry><idx:orth value="halftone">halftone<idx:infl><idx:iform value="halftones"/></idx:infl></idx:orth><p>A reprographic pattern of dots simulating continuous tone.</p></idx:entry><idx:entry><idx:orth value="ligature">ligature<idx:infl><idx:iform value="ligatures"/></idx:infl></idx:orth><p>Two or more graphemes joined as a single glyph.</p></idx:entry></body></html>"#,
    ).unwrap();
    z2.finish().unwrap();

    let w_dict = dir.join("w_dict");
    let insp_d = inspect_source(&dict_epub, &w_dict).unwrap();
    let job_d = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: dict_epub,
        title: insp_d.title,
        author: insp_d.author,
        language: "en".into(),
        kindle_model: KindleModel::ScribeColorsoft,
        generate_xray: false,
        generate_wordwise: false,
        ..ConvertJob::default()
    };
    let res_d = convert(&job_d, &w_dict, |_, _, _| {}).unwrap();
    let kfx_d = KfxContainer::deserialize(&fs::read(&res_d.output).unwrap()).unwrap();
    assert_kfx_firmware_spec("kfx_dictionary", &kfx_d);
    let rules_sid = kfx_d
        .symtab
        .lookup("dictionary_rules")
        .expect("dictionary KFX must intern dictionary_rules");
    assert!(kfx_d.entity_ion(597, rules_sid).is_some());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pdf_academic_text_never_misclassifies_as_comic() {
    let dir = temp_dir("pdf_neg");
    let pdf_path = dir.join("monograph.pdf");
    write_minimal_text_pdf(&pdf_path);
    let insp = inspect_source(&pdf_path, &dir.join("work")).unwrap();
    assert!(
        !insp.pdf_detected_comic,
        "text-heavy academic PDF must NEVER auto-detect as comic"
    );
    let _ = fs::remove_dir_all(&dir);
}

fn write_minimal_text_pdf(path: &Path) {
    let mut pdf = Vec::<u8>::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets = vec![0usize];
    let push_obj = |pdf: &mut Vec<u8>, offsets: &mut Vec<usize>, id: usize, body: &[u8]| {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    };
    push_obj(
        &mut pdf,
        &mut offsets,
        1,
        b"<< /Type /Catalog /Pages 2 0 R >>",
    );
    push_obj(
        &mut pdf,
        &mut offsets,
        2,
        b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>",
    );
    let stream = b"BT /F1 12 Tf 72 720 Td (Subpixel Rendering on Digital E-Ink Displays: An Academic Study of Typography and Layout Trees.) Tj 0 -18 Td (Dense scholarly prose paragraph with continuous running sentences across multiple lines.) Tj ET";
    let p_body = |c_id: usize| {
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 7 0 R >> >> /Contents {c_id} 0 R >>"
        )
    };
    push_obj(&mut pdf, &mut offsets, 3, p_body(5).as_bytes());
    push_obj(&mut pdf, &mut offsets, 4, p_body(6).as_bytes());
    let s_obj = format!(
        "<< /Length {} >>\nstream\n{}\nendstream",
        stream.len(),
        String::from_utf8_lossy(stream)
    );
    push_obj(&mut pdf, &mut offsets, 5, s_obj.as_bytes());
    push_obj(&mut pdf, &mut offsets, 6, s_obj.as_bytes());
    push_obj(
        &mut pdf,
        &mut offsets,
        7,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    );
    let xref_pos = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
    for off in &offsets[1..] {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );
    fs::write(path, pdf).unwrap();
}
