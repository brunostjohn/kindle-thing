//! Self-contained hostile fuzz, security, path-traversal, and clean-rejection invariants (H01-H10).

use super::kfx_spec::assert_kfx_firmware_spec;
use image::{ColorType, ImageEncoder as _, Rgb, RgbImage, Rgba, RgbaImage};
use kt_core::{
    model::ConvertJob,
    settings::{ComicPanelMode, KindleModel},
};
use kt_engine::{
    books::{convert, inspect_source},
    ion::IonValue,
    kfx::{EntityPayload, KfxContainer},
};
use std::{
    fs::{self, File},
    io::{Cursor, Write as _},
    path::{Path, PathBuf},
};
use uuid::Uuid;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kt-inv-{tag}-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn png_rgb_bytes(w: u32, h: u32, px: [u8; 3]) -> Vec<u8> {
    let img = RgbImage::from_pixel(w, h, Rgb(px));
    let mut buf = Cursor::new(Vec::new());
    image::codecs::png::PngEncoder::new(&mut buf)
        .write_image(&img, w, h, ColorType::Rgb8.into())
        .unwrap();
    buf.into_inner()
}

fn png_rgba_transparent_border(w: u32, h: u32) -> Vec<u8> {
    let mut img = RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 0]));
    for y in (h / 4)..(3 * h / 4) {
        for x in (w / 4)..(3 * w / 4) {
            img.put_pixel(x, y, Rgba([20, 140, 220, 255]));
        }
    }
    let mut buf = Cursor::new(Vec::new());
    image::codecs::png::PngEncoder::new(&mut buf)
        .write_image(&img, w, h, ColorType::Rgba8.into())
        .unwrap();
    buf.into_inner()
}

fn write_tar_entry(out: &mut Vec<u8>, name: &str, data: &[u8]) {
    let mut hdr = [0u8; 512];
    let nb = name.as_bytes();
    hdr[..nb.len().min(100)].copy_from_slice(&nb[..nb.len().min(100)]);
    hdr[100..108].copy_from_slice(b"0000644\0");
    hdr[108..116].copy_from_slice(b"0000000\0");
    hdr[116..124].copy_from_slice(b"0000000\0");
    let sz = format!("{:011o}\0", data.len());
    hdr[124..136].copy_from_slice(sz.as_bytes());
    hdr[136..148].copy_from_slice(b"00000000000\0");
    hdr[148..156].copy_from_slice(b"        ");
    hdr[156] = b'0';
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    let sum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
    let chk = format!("{sum:06o}\0 ");
    hdr[148..156].copy_from_slice(chk.as_bytes());
    out.extend_from_slice(&hdr);
    out.extend_from_slice(data);
    let pad = (512 - (data.len() % 512)) % 512;
    out.resize(out.len() + pad, 0);
}

fn run_job(source: &Path, work: &Path, customize: impl FnOnce(&mut ConvertJob)) -> KfxContainer {
    let insp = inspect_source(source, work).expect("inspect_source");
    let mut job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: source.to_path_buf(),
        title: insp.title,
        author: insp.author,
        direction: insp.direction,
        compress: true,
        kindle_model: KindleModel::ScribeColorsoft,
        pdf_comic: insp.pdf_detected_comic,
        generate_xray: false,
        generate_wordwise: false,
        ..ConvertJob::default()
    };
    customize(&mut job);
    let res = convert(&job, work, |_, _, _| {}).expect("convert");
    assert!(res.validated);
    KfxContainer::deserialize(&fs::read(&res.output).unwrap()).unwrap()
}

#[test]
fn h01_hostile_dom_css_svg_math_xss_and_zero_byte_image_survive_cleanly() {
    let dir = temp_dir("h01");
    let epub = dir.join("hostile.epub");
    let mut zip = ZipWriter::new(File::create(&epub).unwrap());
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
        br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">h01</dc:identifier><dc:title>Hostile Fuzzer</dc:title><dc:creator>Sec Test</dc:creator><dc:language>en</dc:language></metadata><manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/><item id="css" href="style.css" media-type="text/css"/><item id="img0" href="zero.jpg" media-type="image/jpeg"/><item id="img1" href="ok.png" media-type="image/png"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
    ).unwrap();

    // 60-deep nested @media + CSS XSS vectors + valid rule
    let mut css = String::new();
    for _ in 0..60 {
        css.push_str("@media all { ");
    }
    css.push_str("p { color: #112233; scroll-behavior: smooth; behavior/*x*/: url(evil.htc); background: url(/*x*/ //evil.invalid/x.png); width: expression/*x*/(alert(1)); -moz-binding: url(//evil.invalid/xbl); }");
    for _ in 0..60 {
        css.push_str(" }");
    }
    css.push_str("\n@IMPORT url(//evil.invalid/steal.css);\n</st</style>yle><scr<script>ipt>alert(1)</script>");
    zip.start_file("OEBPS/style.css", defl).unwrap();
    zip.write_all(css.as_bytes()).unwrap();

    // 300-deep nested <div> + non-ASCII SVG hex color + empty MathML + ragged table + 0-byte image
    let mut xhtml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml"><head><link rel="stylesheet" href="style.css"/></head><body>"#,
    );
    for _ in 0..300 {
        xhtml.push_str("<div>");
    }
    xhtml.push_str("<p>Deep surviving prose.</p>");
    for _ in 0..300 {
        xhtml.push_str("</div>");
    }
    xhtml.push_str(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="80"><circle cx="40" cy="40" r="30" fill="#—"/><rect x="5" y="5" width="20" height="20" fill="#あ"/></svg>
        <math xmlns="http://www.w3.org/1998/Math/MathML"></math>
        <table><tr><td colspan="99" rowspan="50">Ragged Cell</td></tr></table>
        <img src="zero.jpg" alt="zero"/><img src="missing.jpg" alt="missing"/><img src="ok.png" alt="ok"/>
        <p><a href="javascript:alert(1)">Bad Link</a></p></body></html>"##,
    );
    zip.start_file("OEBPS/ch1.xhtml", defl).unwrap();
    zip.write_all(xhtml.as_bytes()).unwrap();
    zip.start_file("OEBPS/zero.jpg", defl).unwrap();
    zip.write_all(&[]).unwrap();
    zip.start_file("OEBPS/ok.png", defl).unwrap();
    zip.write_all(&png_rgb_bytes(64, 64, [20, 180, 60]))
        .unwrap();
    zip.finish().unwrap();

    let work = dir.join("work");
    let kfx = run_job(&epub, &work, |_| {});
    assert_kfx_firmware_spec("h01", &kfx);
    let out_kfx = fs::read_dir(&work)
        .unwrap()
        .flatten()
        .find(|e| e.path().extension().and_then(|s| s.to_str()) == Some("kfx"))
        .unwrap()
        .path();
    let raw = fs::read(out_kfx).unwrap();
    assert!(!raw.windows(8).any(|w| w.eq_ignore_ascii_case(b"<script>")));
    assert!(
        !raw.windows(11)
            .any(|w| w.eq_ignore_ascii_case(b"javascript:"))
    );
    assert!(
        !raw.windows(12)
            .any(|w| w.eq_ignore_ascii_case(b"evil.invalid"))
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn h02_degenerate_pngs_extreme_dimensions_rgba_and_malformed_comic_info_survive() {
    let dir = temp_dir("h02");
    let cbz = dir.join("torture.cbz");
    let mut zip = ZipWriter::new(File::create(&cbz).unwrap());
    let opt = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

    // Malformed ComicInfo.xml with invalid UTF-8 and unclosed tags
    zip.start_file("ComicInfo.xml", opt).unwrap();
    zip.write_all(b"\xFF\xFE\x80<ComicInfo><Title>Broken Unclosed")
        .unwrap();

    let pages: &[(&str, Vec<u8>)] = &[
        ("01_solid_black.png", png_rgb_bytes(120, 180, [0, 0, 0])),
        (
            "02_solid_white.png",
            png_rgb_bytes(120, 180, [255, 255, 255]),
        ),
        ("03_flat_gray.png", png_rgb_bytes(120, 180, [128, 128, 128])),
        ("04_tiny_icon.png", png_rgb_bytes(16, 16, [220, 40, 40])),
        (
            "05_ultra_wide.png",
            png_rgb_bytes(1600, 180, [40, 120, 220]),
        ),
        ("06_ultra_tall.png", png_rgb_bytes(180, 1200, [40, 180, 90])),
        ("07_rgba_alpha.png", png_rgba_transparent_border(200, 260)),
    ];
    for (name, data) in pages {
        zip.start_file(*name, opt).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap();

    let work = dir.join("work");
    let kfx = run_job(&cbz, &work, |_| {});
    assert_kfx_firmware_spec("h02", &kfx);
    let section_count = kfx.entities.iter().filter(|e| e.ftype == 260).count();
    assert_eq!(
        section_count, 7,
        "all 7 exotic pages must survive conversion"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn h03_borderless_and_dark_gutter_guided_view_panels_never_degenerate() {
    let dir = temp_dir("h03");
    let cbz = dir.join("dark_gv.cbz");
    let mut zip = ZipWriter::new(File::create(&cbz).unwrap());
    let opt = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

    // Page 0: Cover, Page 1: Dark noir black-gutter 2x2 panels, Page 2: Full-bleed splash
    let mut noir = RgbImage::from_pixel(600, 900, Rgb([4, 4, 6]));
    for (x0, y0, x1, y1, col) in [
        (30, 30, 285, 430, [210, 210, 220]),
        (315, 30, 570, 430, [195, 200, 215]),
        (30, 470, 285, 870, [180, 190, 200]),
        (315, 470, 570, 870, [225, 220, 210]),
    ] {
        for y in y0..y1 {
            for x in x0..x1 {
                noir.put_pixel(x, y, Rgb(col));
            }
        }
    }
    let mut noir_png = Cursor::new(Vec::new());
    image::codecs::png::PngEncoder::new(&mut noir_png)
        .write_image(&noir, 600, 900, ColorType::Rgb8.into())
        .unwrap();

    zip.start_file("01_cover.png", opt).unwrap();
    zip.write_all(&png_rgb_bytes(600, 900, [40, 70, 140]))
        .unwrap();
    zip.start_file("02_noir.png", opt).unwrap();
    zip.write_all(&noir_png.into_inner()).unwrap();
    zip.start_file("03_splash.png", opt).unwrap();
    zip.write_all(&png_rgb_bytes(600, 900, [180, 90, 60]))
        .unwrap();
    zip.finish().unwrap();

    let work = dir.join("work");
    let kfx = run_job(&cbz, &work, |job| {
        job.direction = "rtl".into();
        job.panel_mode = ComicPanelMode::GuidedView;
    });
    assert_kfx_firmware_spec("h03", &kfx);

    // Every $439 zoom_target MUST follow KRF4's 3-level tree ($439 -> [$270 backdrop, $270 clip -> $271])
    // with ZERO inline style geometry (dimensions live in its referenced $157 style entity).
    fn check_zoom_targets(kfx: &KfxContainer, node: &IonValue, found: &mut usize) {
        if node.field(159).and_then(IonValue::as_symbol) == Some(439) {
            *found += 1;
            assert!(
                node.field(56).is_none() && node.field(57).is_none(),
                "$439 zoom_target must not carry inline width/height (KRF4 requires $157 style)"
            );
            let style_sid = node
                .field(157)
                .and_then(IonValue::as_symbol)
                .expect("$439 zoom_target missing $157 style symbol");
            assert!(
                kfx.entity_ion(157, style_sid).is_some(),
                "$439 zoom_target style entity missing"
            );
            let children = node
                .field(146)
                .and_then(IonValue::as_list)
                .expect("$439 zoom_target missing children");
            assert_eq!(
                children.len(),
                2,
                "$439 zoom_target must have 2 children (backdrop + clip box)"
            );
        }
        if let Some(children) = node.field(146).and_then(IonValue::as_list) {
            for c in children {
                check_zoom_targets(kfx, c, found);
            }
        }
    }
    let mut targets = 0usize;
    for ent in kfx.entities.iter().filter(|e| e.ftype == 259) {
        if let EntityPayload::Ion(val) = &ent.payload {
            check_zoom_targets(&kfx, val, &mut targets);
        }
    }
    assert!(
        targets > 0,
        "Guided View must emit valid $439 zoom_target panels"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn h04_h05_zip_and_tar_path_traversal_skipped_and_self_closing_comic_info_safe() {
    let dir = temp_dir("h04_h05");
    let safe_png = png_rgb_bytes(200, 300, [60, 140, 200]);

    // H04: ZIP path traversal CBZ
    let cbz = dir.join("traversal.cbz");
    let mut zip = ZipWriter::new(File::create(&cbz).unwrap());
    let opt = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for bad in [
        "../../etc/evil.jpg",
        "/absolute/evil.jpg",
        "sub/../../../escape.png",
        r"C:\windows\evil.jpg",
    ] {
        zip.start_file(bad, opt).unwrap();
        zip.write_all(b"NOT_AN_IMAGE_POISON").unwrap();
    }
    zip.start_file("ComicInfo.xml", opt).unwrap();
    zip.write_all(b"<ComicInfo/>").unwrap();
    for i in 1..=4 {
        zip.start_file(format!("{i:02}.png"), opt).unwrap();
        zip.write_all(&safe_png).unwrap();
    }
    zip.finish().unwrap();

    let kfx_zip = run_job(&cbz, &dir.join("work_zip"), |_| {});
    assert_kfx_firmware_spec("h04_zip", &kfx_zip);
    assert_eq!(
        kfx_zip.entities.iter().filter(|e| e.ftype == 260).count(),
        4
    );

    // H05: TAR path traversal CBT + self-closing <ComicInfo/>
    let mut tar_bytes = Vec::new();
    for bad in [
        "../../etc/evil.jpg",
        "/absolute/evil.jpg",
        "sub/../../../escape.png",
    ] {
        write_tar_entry(&mut tar_bytes, bad, b"NOT_AN_IMAGE_POISON");
    }
    write_tar_entry(&mut tar_bytes, "ComicInfo.xml", b"<ComicInfo/>");
    for i in 1..=4 {
        write_tar_entry(&mut tar_bytes, &format!("{i:02}.png"), &safe_png);
    }
    tar_bytes.resize(tar_bytes.len() + 1024, 0);
    let cbt = dir.join("traversal.cbt");
    fs::write(&cbt, tar_bytes).unwrap();

    let kfx_tar = run_job(&cbt, &dir.join("work_tar"), |_| {});
    assert_kfx_firmware_spec("h05_tar", &kfx_tar);
    assert_eq!(
        kfx_tar.entities.iter().filter(|e| e.ftype == 260).count(),
        4
    );

    let _ = fs::remove_dir_all(&dir);
}

fn try_inspect_and_convert(source: &Path, work: &Path) -> anyhow::Result<()> {
    let insp = inspect_source(source, work)?;
    let job = ConvertJob {
        id: Uuid::new_v4().to_string(),
        source: source.to_path_buf(),
        title: insp.title,
        ..ConvertJob::default()
    };
    convert(&job, work, |_, _, _| {}).map(|_| ())
}

#[test]
fn h06_through_h10_hostile_inputs_reject_cleanly_without_panicking() {
    let dir = temp_dir("h06_h10");

    // H06: Encrypted PDF (/Encrypt dictionary)
    let enc_pdf = dir.join("encrypted.pdf");
    fs::write(
        &enc_pdf,
        b"%PDF-1.7\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Kids [] /Count 0 >> endobj\n3 0 obj << /Filter /Standard /V 4 /R 4 >> endobj\ntrailer << /Root 1 0 R /Encrypt 3 0 R >>\n%%EOF\n",
    ).unwrap();
    let err6 = try_inspect_and_convert(&enc_pdf, &dir.join("w6"))
        .expect_err("H06 encrypted PDF must fail");
    assert!(!format!("{err6:#}").is_empty());

    // H07: Adobe ADEPT DRM EPUB
    let drm_epub = dir.join("drm.epub");
    let mut zip = ZipWriter::new(File::create(&drm_epub).unwrap());
    let opt = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    zip.start_file("mimetype", opt).unwrap();
    zip.write_all(b"application/epub+zip").unwrap();
    zip.start_file("META-INF/encryption.xml", opt).unwrap();
    zip.write_all(
        br#"<encryption xmlns="urn:oasis:names:tc:opendocument:xmlns:container" xmlns:enc="http://www.w3.org/2001/04/xmlenc#"><enc:EncryptedData><enc:EncryptionMethod Algorithm="http://www.w3.org/2001/04/xmlenc#aes128-cbc"/><enc:CipherData><enc:CipherReference URI="OEBPS/ch1.xhtml"/></enc:CipherData></enc:EncryptedData></encryption>"#,
    ).unwrap();
    zip.finish().unwrap();
    let err7 =
        try_inspect_and_convert(&drm_epub, &dir.join("w7")).expect_err("H07 DRM EPUB must fail");
    assert!(
        format!("{err7:#}").to_ascii_lowercase().contains("drm")
            || format!("{err7:#}").to_ascii_lowercase().contains("encrypt"),
        "H07 error should mention DRM/encryption: {err7:#}"
    );

    // H08: Truncated corrupt JPEG inside CBZ
    let bad_cbz = dir.join("corrupt.cbz");
    let mut z2 = ZipWriter::new(File::create(&bad_cbz).unwrap());
    z2.start_file("01.png", opt).unwrap();
    z2.write_all(&png_rgb_bytes(100, 150, [100, 100, 100]))
        .unwrap();
    z2.start_file("02_bad.jpg", opt).unwrap();
    z2.write_all(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46])
        .unwrap();
    z2.finish().unwrap();
    assert!(
        try_inspect_and_convert(&bad_cbz, &dir.join("w8")).is_err(),
        "H08 truncated JPEG CBZ must fail cleanly"
    );

    // H09: Hostile malformed PDF 1.5 /ObjStm (/N 999999999)
    let bad_pdf = dir.join("malformed_objstm.pdf");
    fs::write(
        &bad_pdf,
        b"%PDF-1.5\n1 0 obj << /Type /ObjStm /N 999999999 /First 50000 /Length 999999999 >>\nstream\nGARBAGE\nendstream\nendobj\n%%EOF\n",
    ).unwrap();
    assert!(
        try_inspect_and_convert(&bad_pdf, &dir.join("w9")).is_err(),
        "H09 malformed ObjStm PDF must fail without OOM or panic"
    );

    // H10: Literal 0-byte .epub
    let zero_epub = dir.join("zero.epub");
    fs::write(&zero_epub, []).unwrap();
    assert!(
        inspect_source(&zero_epub, &dir.join("w10")).is_err(),
        "H10 zero-byte EPUB must reject cleanly"
    );

    let _ = fs::remove_dir_all(&dir);
}
