use super::helpers::{SweepContext, has_format_feature};
use kt_core::settings::{ComicPanelMode, SpreadMode};
use kt_engine::{
    books::inspect_source,
    merger::merge_comic_chapters_to_cbz,
    splitter::{SplitMode, split_comic_into_cbz_volumes},
};
use std::fs;

pub fn run_group_01_pdf_comics(ctx: &mut SweepContext) {
    // 01: Western color comic PDF (LTR), Guided View panels, wide spread, /Outlines TOC
    let f01 = ctx.fixture("01-pdf-comics/01-humble-bundle-western-comic.pdf");
    let (insp, res, _kfx) = ctx.convert_fixture("01_western_comic_pdf", &f01, |insp, job| {
        assert!(insp.pdf_detected_comic, "01 must auto-detect as comic");
        assert_eq!(insp.direction, "ltr", "01 must be LTR");
        job.panel_mode = ComicPanelMode::GuidedView;
        job.facing_pages = true;
    });
    assert!(insp.pages >= 5 && res.pages >= 5, "01 expected >=5 pages");

    // 02: PDF 1.5 ObjStm + XRef manga with bad scans (RTL)
    let f02 = ctx.fixture("01-pdf-comics/02-manga-pdf15-objstm-bad-scans.pdf");
    let (_, res, _) = ctx.convert_fixture("02_manga_pdf15_objstm", &f02, |insp, job| {
        assert!(insp.pdf_detected_comic, "02 must auto-detect as comic");
        assert_eq!(insp.direction, "rtl", "02 must auto-detect RTL");
        job.clean_scans = true;
    });
    assert_eq!(res.pages, 8, "02 expected 8 manga pages");

    // 03: Multi-strip Flate PNG Sub Predictor 11 + /Rotate 90 & 180
    let f03 = ctx.fixture("01-pdf-comics/03-pdf-comic-multistrip-flate-rotated.pdf");
    let (insp, res, _) = ctx.convert_fixture("03_pdf_multistrip_rot", &f03, |insp, _| {
        assert!(insp.pdf_detected_comic, "03 must auto-detect as comic");
    });
    assert_eq!(
        res.pages, insp.pages,
        "03 converted pages must match source"
    );
    assert!(res.pages >= 5, "03 expected >=5 pages, got {}", res.pages);

    // 04: Tier-2 hayro vector lettering + speech bubbles + /Rotate 90
    let f04 = ctx.fixture("01-pdf-comics/04-pdf-comic-vector-lettering-hayro.pdf");
    let (insp, res, _) = ctx.convert_fixture("04_pdf_hayro_vector", &f04, |insp, _| {
        assert!(insp.pdf_detected_comic, "04 must auto-detect as comic");
    });
    assert_eq!(
        res.pages, insp.pages,
        "04 converted pages must match source"
    );
    assert!(res.pages >= 4, "04 expected >=4 pages, got {}", res.pages);

    // 05: Negative control — dense academic paper MUST NOT detect as comic!
    // Convert BOTH Print Replica (05a) and Reflowable PDF (05b).
    let f05 = ctx.fixture("01-pdf-comics/05-pdf-academic-paper-NOT-comic.pdf");
    ctx.convert_fixture("05a_pdf_academic_replica", &f05, |insp, job| {
        assert!(
            !insp.pdf_detected_comic,
            "05 academic paper must NOT auto-detect as comic"
        );
        job.pdf_comic = false;
        job.pdf_reflow = false;
    });
    ctx.convert_fixture("05b_pdf_academic_reflow", &f05, |insp, job| {
        assert!(!insp.pdf_detected_comic);
        job.pdf_comic = false;
        job.pdf_reflow = true;
    });

    // 06: Negative control — scanned OCR book MUST NOT detect as comic!
    let f06 = ctx.fixture("01-pdf-comics/06-pdf-scanned-ocr-book-NOT-comic.pdf");
    ctx.convert_fixture("06_pdf_ocr_book", &f06, |insp, job| {
        assert!(
            !insp.pdf_detected_comic,
            "06 scanned OCR book must NOT auto-detect as comic"
        );
        job.pdf_comic = false;
        job.pdf_reflow = false;
    });

    // 07: PDF comic with sibling .ComicInfo.xml sidecar
    let f07 = ctx.fixture("01-pdf-comics/07-pdf-comic-with-sidecar.pdf");
    let (insp, _, _) = ctx.convert_fixture("07_pdf_comic_sidecar", &f07, |insp, _| {
        assert!(insp.pdf_detected_comic, "07 must auto-detect as comic");
        assert_eq!(insp.direction, "rtl", "07 sidecar must set RTL");
        assert!(
            insp.title.contains("Ink Blade"),
            "07 title from ComicInfo.xml: got '{}'",
            insp.title
        );
        assert_eq!(insp.series_index, "4", "07 volume from ComicInfo.xml");
    });
    assert!(!insp.publisher.is_empty(), "07 publisher from sidecar");
    assert!(!insp.tags.is_empty(), "07 tags from sidecar");
}

pub fn run_group_02_comics_and_manga(ctx: &mut SweepContext) {
    // 08: Manga bad scans torture CBZ (clean_scans + rainbow_eraser + crop_margins + split spread)
    let f08 = ctx.fixture("02-comics-and-manga/08-manga-bad-scans-torture.cbz");
    let (_, res, _) = ctx.convert_fixture("08_manga_bad_scans_cbz", &f08, |insp, job| {
        assert_eq!(insp.direction, "rtl", "08 must be RTL");
        job.clean_scans = true;
        job.rainbow_eraser = true;
        job.crop_margins = true;
        job.spread_mode = SpreadMode::Split;
    });
    // 13 source pages with 1 double-page spread split into 2 halves = 14 pages!
    assert_eq!(res.pages, 14, "08 expected 14 pages after splitting spread");

    // 09: Webtoon vertical scroll CBZ — test BOTH sliced (09a) and native continuous scroll (09b)
    let f09 = ctx.fixture("02-comics-and-manga/09-webtoon-vertical-scroll.cbz");
    let (_, res_sliced, _) = ctx.convert_fixture("09a_webtoon_sliced", &f09, |_, job| {
        job.slice_webtoons = true;
        job.webtoon_scroll = false;
    });
    assert!(
        res_sliced.pages > 4,
        "09a sliced webtoon must split 4 tall strips into >4 pages, got {}",
        res_sliced.pages
    );
    let (_, res_scroll, kfx_scroll) = ctx.convert_fixture("09b_webtoon_scroll", &f09, |_, job| {
        job.slice_webtoons = false;
        job.webtoon_scroll = true;
    });
    assert!(res_scroll.pages >= 4, "09b scroll pages >= 4");
    assert!(
        has_format_feature(&kfx_scroll, "yj_fixed_layout") || kfx_scroll.root_ion(258).is_some(),
        "09b continuous scroll KFX must have valid structure"
    );

    // 10: Dark-gutter comic GNU LongLink TAR (.cbt) + Guided View
    let f10 = ctx.fixture("02-comics-and-manga/10-dark-gutter-comic-longnames.cbt");
    ctx.convert_fixture("10_dark_gutter_cbt", &f10, |_, job| {
        job.panel_mode = ComicPanelMode::GuidedView;
    });

    // 11: Color comic 7-Zip (.cb7)
    let f11 = ctx.fixture("02-comics-and-manga/11-color-comic-7zip.cb7");
    let (_, res, _) = ctx.convert_fixture("11_color_comic_cb7", &f11, |_, _| {});
    assert_eq!(res.pages, 8, "11 .cb7 expected 8 pages");

    // 11b: Solid RAR5 comic (.cbr)
    let f11b = ctx.fixture("02-comics-and-manga/11b-solid-comic-rar5.cbr");
    let (_, res, _) = ctx.convert_fixture("11b_solid_rar5_cbr", &f11b, |_, _| {});
    assert_eq!(res.pages, 6, "11b solid RAR5 expected 6 pages");

    // 12: Unarchived comic folder with trim leading=2, trailing=2 (14 -> 10 pages)
    let f12 = ctx.fixture("02-comics-and-manga/12-comic-folder-trim-and-split");
    let (_, res, _) = ctx.convert_fixture("12_folder_trim", &f12, |_, job| {
        job.trim_leading_pages = 2;
        job.trim_trailing_pages = 2;
    });
    assert_eq!(res.pages, 10, "12 trimmed 14-page folder -> 10 pages");

    // 13: Cross-format bulk merge (Issue 01.cbz + Issue 02.pdf + Issue 03.cbz -> 12-page omnibus)
    let merge_dir = ctx.fixture("02-comics-and-manga/13-bulk-merge-suite");
    let inputs = vec![
        merge_dir.join("Issue 01 - Opening.cbz"),
        merge_dir.join("Issue 02 - The Twist.pdf"),
        merge_dir.join("Issue 03 - Finale.cbz"),
    ];
    let merged_cbz = ctx.work_root.join("13_merged_omnibus.cbz");
    let merged_pages = merge_comic_chapters_to_cbz(
        &inputs,
        &merged_cbz,
        "Bulk Merge Omnibus",
        "Test Author",
        Some("Merge Saga"),
        Some("1"),
        "ltr",
        |_, _| {},
    )
    .expect("13 cross-format merge failed");
    assert_eq!(merged_pages, 12, "13 merged omnibus expected 12 pages");
    let (_, res, _) = ctx.convert_fixture("13_merged_omnibus", &merged_cbz, |_, _| {});
    assert_eq!(res.pages, 12, "13 converted omnibus expected 12 pages");

    // 14: 40-page volume splitter (MaxPages(15) -> 15 + 15 + 10 = 40 pages)
    let f14 = ctx.fixture("02-comics-and-manga/14-giant-40-page-splitter-test.cbz");
    let split_dir = ctx.work_root.join("14_split_out");
    fs::create_dir_all(&split_dir).unwrap();
    let split = split_comic_into_cbz_volumes(
        &f14,
        &split_dir,
        "GiantSplit",
        SplitMode::MaxPages(15),
        0,
        0,
        None,
        |_, _| {},
    )
    .expect("14 split_comic_into_cbz_volumes failed");
    assert_eq!(split.part_page_counts, vec![15, 15, 10]);
    assert_eq!(split.output_paths.len(), 3);
    let (_, res, _) = ctx.convert_fixture("14_split_vol1", &split.output_paths[0], |_, _| {});
    assert_eq!(res.pages, 15, "14 split vol 1 expected 15 pages");
}

pub fn run_group_05_comic_and_pdf_features(ctx: &mut SweepContext) {
    // 34a: 4K HDV v2 overlapped tiles
    let f34 = ctx.fixture("05-kfx-complete-features/34-hdv-4k-tiles-and-rst-markers.cbz");
    let (_, res_hdv, kfx_hdv) = ctx.convert_fixture("34a_hdv_4k_tiles", &f34, |_, job| {
        job.hdv_tiles = true;
        job.compress = true;
        job.clean_scans = false;
    });
    assert_eq!(res_hdv.pages, 4);
    assert!(
        has_format_feature(&kfx_hdv, "yj_hdv"),
        "34a must emit yj_hdv format feature for 2600x3600 4K pages"
    );

    // 34b: Keep Original Quality (compress=false, hdv_tiles=false) -> DRI/RST JPEGs are
    // intentionally re-encoded into clean restart-free baseline JPEGs (never falsely flagged).
    let (_, res_rst, kfx_rst) = ctx.convert_fixture("34b_rst_original_quality", &f34, |_, job| {
        job.hdv_tiles = false;
        job.compress = false;
        job.clean_scans = false;
    });
    assert_eq!(res_rst.pages, 4);
    assert!(
        !has_format_feature(&kfx_rst, "yj_hdv"),
        "34b with hdv_tiles=false must not emit yj_hdv"
    );
    assert!(
        !has_format_feature(&kfx_rst, "yj_jpg_rst_marker_present"),
        "34b comic pipeline re-encodes DRI/RST JPEGs cleanly into restart-free baseline JPEGs"
    );

    // 35: Print-proof PDF (CropBox clipping, CMYK, Indexed, SMask, Vector, /Rotate 90)
    let f35 = ctx.fixture("05-kfx-complete-features/35-pdf-print-proof-cmyk-smask-cropbox.pdf");
    let (_, res, _) = ctx.convert_fixture("35_pdf_cmyk_smask_cropbox", &f35, |insp, _| {
        assert!(insp.pdf_detected_comic, "35 must auto-detect as comic");
    });
    assert_eq!(res.pages, 6, "35 expected 6 pages");

    // 36: 1-bit monochrome scanned book negative control — MUST detect as Book!
    let f36 = ctx.fixture("05-kfx-complete-features/36-pdf-1bit-scanned-book.pdf");
    let insp36 = inspect_source(&f36, &ctx.job_dir("36_inspect")).expect("inspect 36");
    assert!(
        !insp36.pdf_detected_comic,
        "36 1-bit scanned book must NOT auto-detect as comic"
    );
    ctx.convert_fixture("36_pdf_1bit_book_control", &f36, |_, job| {
        job.pdf_comic = false;
        job.pdf_reflow = false;
    });

    // 37: 1-bit monochrome manga positive control — MUST detect as Comic!
    let f37 = ctx.fixture("05-kfx-complete-features/37-pdf-1bit-Manga-Vol01.pdf");
    let (_, res, _) = ctx.convert_fixture("37_pdf_1bit_manga_control", &f37, |insp, _| {
        assert!(
            insp.pdf_detected_comic,
            "37 1-bit manga with Manga/Vol01 hints MUST auto-detect as comic"
        );
    });
    assert_eq!(res.pages, 6, "37 expected 6 pages");
}
