use super::super::{
    CANCELLED_ERROR_MARKER, ComicPageInputs, CustomPageSession, CustomPageSource, ImageOptions,
    RenderedPageSource, encode_opaque_jpeg_rgb, is_bw_page_for_model, prepare_comic_into_spool,
    prepare_comic_into_spool_cancellable,
};
use super::make_temp_dir;
use anyhow::Result;
use image::{Rgb, RgbImage};
use kt_core::settings::{ComicSharpen, KindleModel};
use std::{
    fs,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering},
};

#[test]
fn kindle_model_profile_controls_downscale_box_and_preserves_spreads() {
    let dir = make_temp_dir("models");
    let portrait = RgbImage::from_pixel(2000, 2800, Rgb([210, 210, 210]));
    let spread = RgbImage::from_pixel(2400, 1600, Rgb([210, 210, 210]));
    let p1 = dir.join("001.jpg");
    let p2 = dir.join("002.jpg");
    fs::write(&p1, encode_opaque_jpeg_rgb(&portrait, 85).unwrap()).unwrap();
    fs::write(&p2, encode_opaque_jpeg_rgb(&spread, 85).unwrap()).unwrap();
    let paths = vec![p1, p2];

    let basic_opts = ImageOptions {
        compress: true,
        kindle_model: KindleModel::Basic,
        ..Default::default()
    };
    let basic_pages = prepare_comic_into_spool(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &paths,
        },
        &basic_opts,
        None,
        |_| {},
    )
    .unwrap();
    assert!(basic_pages[0].width <= 1072 && basic_pages[0].height <= 1448);
    assert!(basic_pages[1].width <= 2144 && basic_pages[1].height <= 1448);

    let scribe_opts = ImageOptions {
        compress: true,
        kindle_model: KindleModel::Scribe,
        ..Default::default()
    };
    let scribe_pages = prepare_comic_into_spool(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &paths,
        },
        &scribe_opts,
        None,
        |_| {},
    )
    .unwrap();
    assert!(scribe_pages[0].width <= 1860 && scribe_pages[0].height == 2480);
    assert!(scribe_pages[0].height > basic_pages[0].height);
    assert_eq!(
        (scribe_pages[1].width, scribe_pages[1].height),
        (2400, 1600)
    );

    let pw12_opts = ImageOptions {
        compress: true,
        kindle_model: KindleModel::Paperwhite12,
        ..Default::default()
    };
    let pw12_pages = prepare_comic_into_spool(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &paths,
        },
        &pw12_opts,
        None,
        |_| {},
    )
    .unwrap();
    assert!(pw12_pages[0].width <= 1264 && pw12_pages[0].height == 1680);
    assert_eq!((pw12_pages[1].width, pw12_pages[1].height), (2400, 1600));

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn colorsoft_profile_preserves_subtle_color_pages() {
    let sepia = RgbImage::from_pixel(200, 200, Rgb([240, 232, 220]));
    assert!(is_bw_page_for_model(&sepia, false));
    assert!(!is_bw_page_for_model(&sepia, true));

    let pure_gray = RgbImage::from_pixel(200, 200, Rgb([180, 180, 180]));
    assert!(is_bw_page_for_model(&pure_gray, true));

    let dir = make_temp_dir("colorsoft");
    let cover = RgbImage::from_pixel(200, 300, Rgb([50, 100, 200]));
    let p1 = dir.join("001.jpg");
    let p2 = dir.join("002.jpg");
    fs::write(&p1, encode_opaque_jpeg_rgb(&cover, 90).unwrap()).unwrap();
    fs::write(&p2, encode_opaque_jpeg_rgb(&sepia, 90).unwrap()).unwrap();
    let paths = vec![p1, p2];

    let bw_pages = prepare_comic_into_spool(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &paths,
        },
        &ImageOptions {
            compress: true,
            kindle_model: KindleModel::Paperwhite12,
            ..Default::default()
        },
        None,
        |_| {},
    )
    .unwrap();
    assert!(!bw_pages[1].color);

    let colorsoft_pages = prepare_comic_into_spool(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &paths,
        },
        &ImageOptions {
            compress: true,
            kindle_model: KindleModel::Colorsoft,
            ..Default::default()
        },
        None,
        |_| {},
    )
    .unwrap();
    assert!(colorsoft_pages[1].color);

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn sharpen_and_gamma_bypass_zero_decode_passthrough() {
    let dir = make_temp_dir("enhance");
    let edge = RgbImage::from_fn(120, 120, |x, _| {
        if x < 60 {
            Rgb([90, 90, 90])
        } else {
            Rgb([190, 190, 190])
        }
    });
    let raw = encode_opaque_jpeg_rgb(&edge, 90).unwrap();
    let p1 = dir.join("001.jpg");
    let p2 = dir.join("002.jpg");
    fs::write(&p1, &raw).unwrap();
    fs::write(&p2, &raw).unwrap();
    let single = vec![p1.clone()];

    // Default (compress=false, sharpen=Off, gamma=100) stays byte-exact
    let exact = prepare_comic_into_spool(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &single,
        },
        &ImageOptions::default(),
        None,
        |_| {},
    )
    .unwrap();
    assert_eq!(exact[0].blob.read_bytes().unwrap(), raw);

    // Gamma != 100 bypasses passthrough and darkens midtones
    let gamma_pages = prepare_comic_into_spool(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &single,
        },
        &ImageOptions {
            comic_gamma_pct: 75,
            ..Default::default()
        },
        None,
        |_| {},
    )
    .unwrap();
    let gamma_bytes = gamma_pages[0].blob.read_bytes().unwrap();
    assert_ne!(gamma_bytes, raw);
    let decoded = image::load_from_memory(&gamma_bytes).unwrap().into_rgb8();
    assert!(decoded.get_pixel(10, 60).0[0] < 80);

    // Sharpen != Off bypasses passthrough
    let sharp_pages = prepare_comic_into_spool(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &single,
        },
        &ImageOptions {
            comic_sharpen: ComicSharpen::Crisp,
            ..Default::default()
        },
        None,
        |_| {},
    )
    .unwrap();
    assert_ne!(sharp_pages[0].blob.read_bytes().unwrap(), raw);

    // Compressed B&W interior page also applies gamma + sharpen cleanly
    let both = vec![p1, p2];
    let bw_enhanced = prepare_comic_into_spool(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &both,
        },
        &ImageOptions {
            compress: true,
            comic_gamma_pct: 80,
            comic_sharpen: ComicSharpen::Medium,
            ..Default::default()
        },
        None,
        |_| {},
    )
    .unwrap();
    assert!(!bw_enhanced[1].color);
    let bw_img = image::load_from_memory(&bw_enhanced[1].blob.read_bytes().unwrap())
        .unwrap()
        .into_luma8();
    assert!(bw_img.get_pixel(10, 60).0[0] < 85);

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn trim_leading_and_trailing_pages_and_all_excluded_error() {
    let dir = make_temp_dir("trim");
    let mut paths = Vec::new();
    for (i, w) in [100u32, 120, 140, 160, 180].into_iter().enumerate() {
        let img = RgbImage::from_pixel(w, 200, Rgb([150, 150, 150]));
        let p = dir.join(format!("{:03}.jpg", i + 1));
        fs::write(&p, encode_opaque_jpeg_rgb(&img, 85).unwrap()).unwrap();
        paths.push(p);
    }

    let trimmed = prepare_comic_into_spool(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &paths,
        },
        &ImageOptions {
            trim_leading_pages: 1,
            trim_trailing_pages: 2,
            ..Default::default()
        },
        None,
        |_| {},
    )
    .unwrap();
    let widths: Vec<u32> = trimmed.iter().map(|p| p.width).collect();
    assert_eq!(widths, vec![120, 140]);

    let err = prepare_comic_into_spool(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &paths,
        },
        &ImageOptions {
            trim_leading_pages: 2,
            trim_trailing_pages: 3,
            ..Default::default()
        },
        None,
        |_| {},
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("Trim settings exclude all pages"), "{err}");

    let overflow_err = prepare_comic_into_spool(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &paths,
        },
        &ImageOptions {
            trim_leading_pages: usize::MAX,
            trim_trailing_pages: 1,
            ..Default::default()
        },
        None,
        |_| {},
    )
    .unwrap_err()
    .to_string();
    assert!(
        overflow_err.contains("Trim settings exclude all pages"),
        "{overflow_err}"
    );

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn cancellable_prepare_aborts_when_cancelled() {
    let dir = make_temp_dir("cancel");
    let img = RgbImage::from_fn(256, 256, |x, y| {
        let v = ((x ^ y) & 0xFF) as u8;
        Rgb([v, v, v])
    });
    let jpg = encode_opaque_jpeg_rgb(&img, 90).unwrap();
    let mut paths = Vec::new();
    for i in 0..32 {
        let p = dir.join(format!("{:03}.jpg", i + 1));
        fs::write(&p, &jpg).unwrap();
        paths.push(p);
    }

    // Pre-cancelled flag stops before reading any page
    let pre = AtomicBool::new(true);
    let err = prepare_comic_into_spool_cancellable(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &paths,
        },
        &ImageOptions::simple(true),
        None,
        Some(&pre),
        |_| {},
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains(CANCELLED_ERROR_MARKER), "{err}");

    // Mid-flight cancellation inside progress callback aborts cleanly
    let mid = AtomicBool::new(false);
    let mid_ref = &mid;
    let err2 = prepare_comic_into_spool_cancellable(
        ComicPageInputs::Folder {
            root: &dir,
            paths: &paths,
        },
        &ImageOptions {
            compress: true,
            rainbow_eraser: true,
            ..Default::default()
        },
        None,
        Some(mid_ref),
        move |_| {
            mid_ref.store(true, AtomicOrdering::Relaxed);
        },
    )
    .unwrap_err()
    .to_string();
    assert!(err2.contains(CANCELLED_ERROR_MARKER), "{err2}");

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn custom_page_source_extracts_raw_jpeg_and_rgb_pages_with_trim_and_chapters() {
    struct MockSource {
        prewarmed: AtomicUsize,
        jpeg: Vec<u8>,
    }

    struct MockSession<'a>(&'a MockSource);

    impl CustomPageSession for MockSession<'_> {
        fn extract_page(
            &mut self,
            index: usize,
            _target_max_dim: u32,
        ) -> Result<RenderedPageSource> {
            if index.is_multiple_of(2) {
                Ok(RenderedPageSource::RawJpeg(self.0.jpeg.clone()))
            } else {
                Ok(RenderedPageSource::Rgb(RgbImage::from_pixel(
                    120 + (index as u32) * 10,
                    200,
                    Rgb([180, 90, 60]),
                )))
            }
        }
    }

    impl CustomPageSource for MockSource {
        fn page_count(&self) -> usize {
            4
        }

        fn prewarm_all_pages(&self) {
            self.prewarmed.fetch_add(1, AtomicOrdering::Relaxed);
        }

        fn chapter_for_page(&self, index: usize) -> Option<String> {
            (index == 1).then(|| "Chapter 1".to_string())
        }

        fn create_worker_session(&self) -> Box<dyn CustomPageSession + '_> {
            Box::new(MockSession(self))
        }
    }

    let raw_img = RgbImage::from_pixel(110, 200, Rgb([200, 200, 200]));
    let src = MockSource {
        prewarmed: AtomicUsize::new(0),
        jpeg: encode_opaque_jpeg_rgb(&raw_img, 88).unwrap(),
    };
    let pages = prepare_comic_into_spool(
        ComicPageInputs::Custom {
            source: &src,
            target_max_dim: 1680,
        },
        &ImageOptions {
            trim_leading_pages: 1,
            trim_trailing_pages: 1,
            ..Default::default()
        },
        None,
        |_| {},
    )
    .unwrap();
    assert_eq!(src.prewarmed.load(AtomicOrdering::Relaxed), 1);
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].width, 130);
    assert_eq!(pages[0].chapter.as_deref(), Some("Chapter 1"));
    assert_eq!(pages[0].source_page_index, 1);
    assert_eq!(pages[1].width, 110);
    assert_eq!(pages[1].source_page_index, 2);
}
