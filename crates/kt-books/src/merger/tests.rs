use super::{
    merge_comic_chapters_to_cbz, merge_documents_to_epub, xhtml::rewrite_xhtml_attributes,
};
use image::{Rgb, RgbImage};
use kt_media::images::{cbz_image_entries, encode_opaque_jpeg_rgb};
use rustc_hash::FxHashMap;
use std::{
    fs::{self, File},
    io::{Read as _, Write as _},
};
use uuid::Uuid;

#[test]
fn merges_multiple_comic_folders_and_cbz_into_chaptered_cbz() {
    let dir = std::env::temp_dir().join(format!("kt-merge-comic-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();

    let p1 =
        encode_opaque_jpeg_rgb(&RgbImage::from_pixel(400, 600, Rgb([230, 50, 50])), 85).unwrap();
    let p2 =
        encode_opaque_jpeg_rgb(&RgbImage::from_pixel(400, 600, Rgb([50, 200, 50])), 85).unwrap();

    // Chapter 1: folder
    let ch1_dir = dir.join("Chapter 1 - Dawn");
    fs::create_dir_all(&ch1_dir).unwrap();
    fs::write(ch1_dir.join("001.jpg"), &p1).unwrap();
    fs::write(ch1_dir.join("002.jpg"), &p2).unwrap();

    // Chapter 2: CBZ (Stored + Deflated)
    let ch2_cbz = dir.join("Chapter 2 - Dusk.cbz");
    {
        let mut z = zip::ZipWriter::new(File::create(&ch2_cbz).unwrap());
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let deflated = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        z.start_file("001.jpg", stored).unwrap();
        z.write_all(&p2).unwrap();
        z.start_file("002.jpg", deflated).unwrap();
        z.write_all(&p1).unwrap();
        z.finish().unwrap();
    }

    let merged_cbz = dir.join("Volume 1.cbz");
    let total = merge_comic_chapters_to_cbz(
        &[ch1_dir, ch2_cbz],
        &merged_cbz,
        "Epic Manga Vol. 1",
        "Mangaka",
        Some("Epic Manga"),
        Some("1"),
        "rtl",
        |_, _| {},
    )
    .unwrap();
    assert_eq!(total, 4);

    let entries = cbz_image_entries(&merged_cbz).unwrap();
    assert_eq!(entries.len(), 4);
    assert!(entries[0].starts_with("001 - Chapter 1 - Dawn/"));
    assert!(entries[2].starts_with("002 - Chapter 2 - Dusk/"));
    // Verify no leftover `.pending.cbz` files
    let pending_files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".pending."))
        .collect();
    assert!(pending_files.is_empty());

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn single_pass_attribute_rewriter_avoids_fn1_fn10_prefix_collision() {
    let mut img_map = FxHashMap::default();
    img_map.insert("images/img1.jpg", "images/d0_0.jpg");
    img_map.insert("images/img10.jpg", "images/d0_1.jpg");

    let mut fn_map = FxHashMap::default();
    fn_map.insert("fn1", "d0_fn1");
    // Deliberately leave `fn10` unmapped in first assertion, and also test when both are mapped

    let input = r##"<p>Prose mentioning notes.xhtml#fn1 and #fn1 stays untouched.<a epub:type="noteref" href="notes.xhtml#fn1">1</a><a epub:type="noteref" href="notes.xhtml#fn10">10</a><a href="#fn1">a</a><a href="#fn10">b</a><span id="fn1">x</span><span id="fn10">y</span><img alt="1 > 0" src="images/img1.jpg"/><img src='images/img10.jpg'/></p>"##;

    let out_only_fn1 = rewrite_xhtml_attributes(input, &img_map, &fn_map);
    assert!(out_only_fn1.contains(r#"href="notes.xhtml#d0_fn1""#));
    assert!(out_only_fn1.contains(r#"href="notes.xhtml#fn10""#));
    assert!(!out_only_fn1.contains("d0_fn10"));
    assert!(out_only_fn1.contains(r##"href="#d0_fn1""##));
    assert!(out_only_fn1.contains(r##"href="#fn10""##));
    assert!(out_only_fn1.contains(r#"id="d0_fn1""#));
    assert!(out_only_fn1.contains(r#"id="fn10""#));
    assert!(out_only_fn1.contains(r#"src="images/d0_0.jpg""#));
    assert!(out_only_fn1.contains(r#"src='images/d0_1.jpg'"#));
    assert!(out_only_fn1.contains("Prose mentioning notes.xhtml#fn1 and #fn1 stays untouched."));

    // Now map both `fn1` and `fn10` and verify neither corrupts the other
    fn_map.insert("fn10", "d0_fn10");
    let out_both = rewrite_xhtml_attributes(input, &img_map, &fn_map);
    assert!(out_both.contains(r#"href="notes.xhtml#d0_fn1""#));
    assert!(out_both.contains(r#"href="notes.xhtml#d0_fn10""#));
    assert!(out_both.contains(r##"href="#d0_fn1""##));
    assert!(out_both.contains(r##"href="#d0_fn10""##));
    assert!(out_both.contains(r#"id="d0_fn1""#));
    assert!(out_both.contains(r#"id="d0_fn10""#));
}

#[test]
fn streams_merged_documents_to_valid_epub_with_rewritten_footnotes_and_images() {
    let dir = std::env::temp_dir().join(format!("kt-merge-epub-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();

    let img_bytes =
        encode_opaque_jpeg_rgb(&RgbImage::from_pixel(64, 64, Rgb([40, 120, 220])), 85).unwrap();
    fs::write(dir.join("pic.jpg"), &img_bytes).unwrap();

    let doc1 = dir.join("part1.md");
    fs::write(
        &doc1,
        "# First Part\n\nOpening[^1] two[^2] three[^3] four[^4] five[^5] six[^6] seven[^7] eight[^8] nine[^9] tenth[^10].\n\n![Pic](pic.jpg)\n\n[^1]: Note one.\n[^2]: Note two.\n[^3]: Note three.\n[^4]: Note four.\n[^5]: Note five.\n[^6]: Note six.\n[^7]: Note seven.\n[^8]: Note eight.\n[^9]: Note nine.\n[^10]: Note ten.\n",
    )
    .unwrap();

    let doc2 = dir.join("part2.md");
    fs::write(
        &doc2,
        "# Second Part\n\nSecond paragraph[^1].\n\n[^1]: Second doc note one.\n",
    )
    .unwrap();

    let out_epub = dir.join("anthology.epub");
    let chapters = merge_documents_to_epub(
        &[doc1, doc2],
        &out_epub,
        "Test Anthology",
        "Alice; Bob",
        |_, _| {},
    )
    .unwrap();
    assert_eq!(chapters, 2);
    assert!(out_epub.is_file());

    let mut z = zip::ZipArchive::new(File::open(&out_epub).unwrap()).unwrap();
    // `mimetype` must be first and Stored
    let first_entry = z.by_index_data(0).unwrap();
    assert_eq!(first_entry.name().unwrap(), "mimetype");
    assert_eq!(first_entry.compression(), zip::CompressionMethod::Stored);

    let mut ch0 = String::new();
    z.by_name("OEBPS/ch0.xhtml")
        .unwrap()
        .read_to_string(&mut ch0)
        .unwrap();
    assert!(ch0.contains("images/d0_0.jpg"), "{ch0}");
    assert!(ch0.contains("notes.xhtml#d0_md_fn_1\""), "{ch0}");
    assert!(ch0.contains("notes.xhtml#d0_md_fn_10\""), "{ch0}");

    let mut ch1 = String::new();
    z.by_name("OEBPS/ch1.xhtml")
        .unwrap()
        .read_to_string(&mut ch1)
        .unwrap();
    assert!(ch1.contains("notes.xhtml#d1_md_fn_1\""), "{ch1}");

    let mut notes = String::new();
    z.by_name("OEBPS/notes.xhtml")
        .unwrap()
        .read_to_string(&mut notes)
        .unwrap();
    assert!(notes.contains(r#"id="d0_md_fn_1""#), "{notes}");
    assert!(notes.contains(r#"id="d0_md_fn_10""#), "{notes}");
    assert!(notes.contains(r#"id="d1_md_fn_1""#), "{notes}");

    let mut opf = String::new();
    z.by_name("OEBPS/content.opf")
        .unwrap()
        .read_to_string(&mut opf)
        .unwrap();
    assert!(opf.contains("<dc:title>Test Anthology</dc:title>"), "{opf}");
    assert!(opf.contains("<dc:creator>Alice</dc:creator>"), "{opf}");
    assert!(opf.contains("<dc:creator>Bob</dc:creator>"), "{opf}");
    assert!(opf.contains("images/d0_0.jpg"), "{opf}");
    assert!(opf.contains("notes.xhtml"), "{opf}");

    let pending_files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".pending."))
        .collect();
    assert!(pending_files.is_empty());

    let _ = fs::remove_dir_all(dir);
}
