//! Series grouping plugboard ordering across formats, cache busting, and M7 compliance tests.

use super::{kfx_audit::assert_kfx_spec_invariants, temp_dir};
use crate::books::{ConvertJob, convert};
use std::{fs, path::Path};
use uuid::Uuid;

#[test]
fn series_grouping_plugboard_orders_series_across_formats_and_respects_cache_and_m7() {
    use crate::{
        books::inspect_source,
        ion::IonValue,
        kfx::KfxContainer,
        metadata::{SidecarMetadata, write_metadata_sidecar},
    };
    use kt_core::settings::SeriesTitleFormat;
    use std::io::Write as _;

    let root = temp_dir("series-grouping-e2e");

    let read_kfx_title_meta = |kfx_path: &Path| -> (Option<String>, Option<String>, Vec<String>) {
        let kfx = KfxContainer::deserialize(&fs::read(kfx_path).unwrap()).unwrap();
        assert_kfx_spec_invariants(&kfx);
        let meta = kfx.root_ion(490).expect("$490 metadata");
        let mut title = None;
        let mut title_pron = None;
        let mut keys = Vec::new();
        if let Some(cats) = meta.field(491).and_then(IonValue::as_list) {
            for cat in cats {
                if cat.field(495).and_then(IonValue::as_str) == Some("kindle_title_metadata")
                    && let Some(entries) = cat.field(258).and_then(IonValue::as_list)
                {
                    for entry in entries {
                        let k = entry.field(492).and_then(IonValue::as_str).unwrap_or("");
                        let v = entry.field(307).and_then(IonValue::as_str);
                        keys.push(k.to_owned());
                        if k == "title" {
                            title = v.map(str::to_owned);
                        } else if k == "title_pronunciation" {
                            title_pron = v.map(str::to_owned);
                        }
                    }
                }
            }
        }
        (title, title_pron, keys)
    };

    // 1. EPUB with embedded opf:file-as AND two EPUB 3 collections (`set` before `series`)
    let epub_path = root.join("way_of_kings.epub");
    {
        let f = fs::File::create(&epub_path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let defl = zip::write::SimpleFileOptions::default();
        z.start_file("mimetype", stored).unwrap();
        z.write_all(b"application/epub+zip").unwrap();
        z.start_file("META-INF/container.xml", defl).unwrap();
        z.write_all(
            br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        )
        .unwrap();
        z.start_file("OEBPS/content.opf", defl).unwrap();
        z.write_all(
            br##"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf" version="3.0">
  <metadata>
<dc:title opf:file-as="Way of Kings, The">The Way of Kings</dc:title>
<dc:creator>Brandon Sanderson</dc:creator>
<dc:language>en</dc:language>
<meta property="belongs-to-collection" id="set1">Tor Fantasy Box</meta>
<meta refines="#set1" property="collection-type">set</meta>
<meta refines="#set1" property="group-position">99</meta>
<meta property="belongs-to-collection" id="ser1">The Stormlight Archive</meta>
<meta refines="#ser1" property="collection-type">series</meta>
<meta refines="#ser1" property="group-position">01.0</meta>
  </metadata>
  <manifest>
<item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine><itemref idref="ch1"/></spine>
</package>"##,
        )
        .unwrap();
        z.start_file("OEBPS/ch1.xhtml", defl).unwrap();
        z.write_all(
            br#"<?xml version="1.0" encoding="utf-8"?><html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Prelude</h1><p>Life before death, strength before weakness, journey before destination.</p></body></html>"#,
        )
        .unwrap();
        z.finish().unwrap();
    }

    let inspected = inspect_source(&epub_path, &root.join("inspect-epub")).unwrap();
    assert_eq!(inspected.title, "The Way of Kings");
    assert_eq!(inspected.series, "The Stormlight Archive");
    assert_eq!(inspected.series_index, "1");
    assert_eq!(inspected.sort_title, "Way of Kings, The");

    let job_id = Uuid::new_v4().to_string();
    let out_dir = root.join("epub-out");
    let make_job = |fmt: SeriesTitleFormat, custom_sort: Option<&str>| ConvertJob {
        id: job_id.clone(),
        source: epub_path.clone(),
        title: inspected.title.clone(),
        author: inspected.author.clone(),
        series: inspected.series.clone(),
        series_index: inspected.series_index.clone(),
        series_title_format: fmt,
        sort_title: custom_sort
            .map(str::to_owned)
            .unwrap_or_else(|| inspected.sort_title.clone()),
        ..Default::default()
    };

    // SortOnly (default): clean title + series-aware title_pronunciation (overrides embedded opf:file-as!)
    let r_sort = convert(
        &make_job(SeriesTitleFormat::SortOnly, None),
        &out_dir,
        |_, _, _| {},
    )
    .unwrap();
    assert!(!r_sort.cached);
    let (t, tp, keys) = read_kfx_title_meta(Path::new(&r_sort.output));
    assert_eq!(t.as_deref(), Some("The Way of Kings"));
    assert_eq!(
        tp.as_deref(),
        Some("Stormlight Archive, The 0001.00 - Way of Kings, The")
    );
    assert!(
        !keys
            .iter()
            .any(|k| k == "series_name" || k == "series_position")
    );

    // Changing series_title_format to PrefixSeries must invalidate cache and update title
    let r_pre = convert(
        &make_job(SeriesTitleFormat::PrefixSeries, None),
        &out_dir,
        |_, _, _| {},
    )
    .unwrap();
    assert!(
        !r_pre.cached,
        "changing series_title_format must invalidate KFX cache fingerprint"
    );
    let (t, tp, _) = read_kfx_title_meta(Path::new(&r_pre.output));
    assert_eq!(
        t.as_deref(),
        Some("The Stormlight Archive 01 - The Way of Kings")
    );
    assert_eq!(
        tp.as_deref(),
        Some("Stormlight Archive, The 0001.00 - Way of Kings, The")
    );
    assert_eq!(r_pre.title, "The Stormlight Archive 01 - The Way of Kings");

    // SuffixSeries
    let r_suf = convert(
        &make_job(SeriesTitleFormat::SuffixSeries, None),
        &out_dir,
        |_, _, _| {},
    )
    .unwrap();
    assert!(!r_suf.cached);
    let (t, tp, _) = read_kfx_title_meta(Path::new(&r_suf.output));
    assert_eq!(
        t.as_deref(),
        Some("The Way of Kings (The Stormlight Archive #1)")
    );
    assert_eq!(
        tp.as_deref(),
        Some("Stormlight Archive, The 0001.00 - Way of Kings, The")
    );

    // Off
    let r_off = convert(
        &make_job(SeriesTitleFormat::Off, None),
        &out_dir,
        |_, _, _| {},
    )
    .unwrap();
    assert!(!r_off.cached);
    let (t, tp, _) = read_kfx_title_meta(Path::new(&r_off.output));
    assert_eq!(t.as_deref(), Some("The Way of Kings"));
    assert_eq!(tp.as_deref(), Some("Way of Kings, The"));

    // Manual sort_title override is preserved
    let r_manual = convert(
        &make_job(SeriesTitleFormat::PrefixSeries, Some("Cosmere 001")),
        &out_dir,
        |_, _, _| {},
    )
    .unwrap();
    let (t, tp, _) = read_kfx_title_meta(Path::new(&r_manual.output));
    assert_eq!(
        t.as_deref(),
        Some("The Stormlight Archive 01 - The Way of Kings")
    );
    assert_eq!(tp.as_deref(), Some("Cosmere 001"));

    // 2. Verify multi-volume series ordering across #1, #2, #2.5, #10
    let md_path = root.join("chapter.md");
    fs::write(
        &md_path,
        "# Chapter 1\n\nStormlight shines across Roshar.\n",
    )
    .unwrap();
    let mut sort_entries: Vec<(String, &str)> = Vec::new();
    for (title, idx) in [
        ("Book Ten", "10"),
        ("Words of Radiance", "2"),
        ("Edgedancer", "2.5"),
        ("The Way of Kings", "1"),
    ] {
        let res = convert(
            &ConvertJob {
                id: Uuid::new_v4().to_string(),
                source: md_path.clone(),
                title: title.into(),
                author: "Brandon Sanderson".into(),
                series: "The Stormlight Archive".into(),
                series_index: idx.into(),
                series_title_format: SeriesTitleFormat::SortOnly,
                ..Default::default()
            },
            &root.join(format!("order-{idx}")),
            |_, _, _| {},
        )
        .unwrap();
        let (_, tp, _) = read_kfx_title_meta(Path::new(&res.output));
        sort_entries.push((tp.expect("title_pronunciation"), idx));
    }
    sort_entries.sort_by(|a, b| a.0.cmp(&b.0));
    let ordered_indices: Vec<&str> = sort_entries.iter().map(|(_, idx)| *idx).collect();
    assert_eq!(ordered_indices, vec!["1", "2", "2.5", "10"]);

    // 3. Comic CBZ: <Number> wins over <Volume> even when <Volume> appears first,
    //    sibling {stem}.ComicInfo.xml merges cleanly, and PrefixSeries avoids duplication
    let cbz_path = root.join("Akira Vol. 2.cbz");
    {
        let f = fs::File::create(&cbz_path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default();
        let img = image::RgbImage::from_pixel(400, 600, image::Rgb([230, 230, 230]));
        let jpg = crate::images::encode_opaque_jpeg_rgb(&img, 85).unwrap();
        z.start_file("001.jpg", opt).unwrap();
        z.write_all(&jpg).unwrap();
        z.start_file("ComicInfo.xml", opt).unwrap();
        z.write_all(
            br#"<?xml version="1.0"?><ComicInfo><Title>Akira Vol. 2</Title><Series>Akira</Series><Volume>1985</Volume><Number>02</Number><Manga>YesAndRightToLeft</Manga></ComicInfo>"#,
        )
        .unwrap();
        z.finish().unwrap();
    }
    let ci_inspected = inspect_source(&cbz_path, &root.join("inspect-cbz")).unwrap();
    assert_eq!(ci_inspected.series, "Akira");
    assert_eq!(
        ci_inspected.series_index, "2",
        "<Number> must beat <Volume> regardless of XML order"
    );

    // Write a sibling {stem}.ComicInfo.xml overriding series_index to 10 (even though embedded ComicInfo exists)
    fs::write(
        root.join("Akira Vol. 2.ComicInfo.xml"),
        r#"<?xml version="1.0"?><ComicInfo><Series>Akira</Series><Number>10</Number></ComicInfo>"#,
    )
    .unwrap();
    let ci_sibling = inspect_source(&cbz_path, &root.join("inspect-cbz-sib")).unwrap();
    assert_eq!(ci_sibling.series, "Akira");
    assert_eq!(ci_sibling.series_index, "10");
    assert_eq!(ci_sibling.direction, "rtl"); // preserved from embedded ComicInfo.xml!

    let comic_res = convert(
        &ConvertJob {
            id: Uuid::new_v4().to_string(),
            source: cbz_path,
            title: "Akira Vol. 2".into(),
            author: "Katsuhiro Otomo".into(),
            series: "Akira".into(),
            series_index: "2".into(),
            series_title_format: SeriesTitleFormat::PrefixSeries,
            direction: "rtl".into(),
            ..Default::default()
        },
        &root.join("cbz-out"),
        |_, _, _| {},
    )
    .unwrap();
    let (ct, ctp, ckeys) = read_kfx_title_meta(Path::new(&comic_res.output));
    assert_eq!(ct.as_deref(), Some("Akira Vol. 2"));
    assert_eq!(ctp.as_deref(), Some("Akira 0002.00 - Akira Vol. 2"));
    assert!(
        !ckeys
            .iter()
            .any(|k| k == "series_name" || k == "series_position")
    );

    // 4. Standalone EPUB with sibling {stem}.opf sidecar written by write_metadata_sidecar
    let sidecar_epub = root.join("standalone_book.epub");
    fs::copy(&epub_path, &sidecar_epub).unwrap();
    write_metadata_sidecar(
        &sidecar_epub,
        false,
        &SidecarMetadata {
            title: "Oathbringer".into(),
            author: "Brandon Sanderson".into(),
            series: "The Stormlight Archive".into(),
            series_index: "3".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let reloaded = inspect_source(&sidecar_epub, &root.join("inspect-sidecar")).unwrap();
    assert_eq!(reloaded.title, "Oathbringer");
    assert_eq!(reloaded.series, "The Stormlight Archive");
    assert_eq!(reloaded.series_index, "3");

    let _ = fs::remove_dir_all(root);
}
