mod covers_and_storage;
mod kfx_operations;
mod session_and_transfer;

use kt_media::images::{MediaBlob, PreparedPage, encode_opaque_jpeg_rgb};
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};

pub(super) fn make_mock_kindle_vol(label: &str, version_txt: &str) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("kt-device-test-{label}-{}", uuid::Uuid::new_v4()));
    let vol = root.join("Kindle");
    fs::create_dir_all(vol.join("documents")).unwrap();
    fs::create_dir_all(vol.join("system/thumbnails")).unwrap();
    fs::write(vol.join("system/version.txt"), version_txt).unwrap();
    vol
}

pub(super) fn write_minimal_epub(path: &Path, title: &str, author: &str, asin: &str) {
    let file = File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("META-INF/container.xml", stored).unwrap();
    zip.write_all(
        br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
    )
    .unwrap();
    zip.start_file("OEBPS/content.opf", stored).unwrap();
    let opf = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
    <dc:title>{title}</dc:title>
    <dc:creator>{author}</dc:creator>
    <dc:identifier opf:scheme="AMAZON">{asin}</dc:identifier>
  </metadata>
  <manifest/>
</package>"#
    );
    zip.write_all(opf.as_bytes()).unwrap();
    zip.finish().unwrap();
}

pub(super) fn make_test_page(w: u32, h: u32, rgb: [u8; 3], idx: usize) -> PreparedPage {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb(rgb));
    let jpg = encode_opaque_jpeg_rgb(&img, 88).unwrap();
    let len = jpg.len() as u64;
    PreparedPage {
        blob: MediaBlob::Memory(jpg),
        width: w,
        height: h,
        source_bytes: len,
        bytes: len,
        color: true,
        format: "jpg".into(),
        psnr: 99.0,
        chapter: None,
        source_page_index: idx,
        was_split: false,
        was_webtoon_sliced: false,
        has_rst_marker: false,
    }
}
