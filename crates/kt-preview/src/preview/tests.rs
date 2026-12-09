use super::{
    ComicPreviewRequest, extract_comic_page_as_cover_jpeg, overlay::apply_preview_auto_contrast,
    render_comic_page_preview,
};
use image::{ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};
use kt_core::settings::{ComicPanelMode, ComicSharpen};
use kt_media::images::encode_opaque_jpeg_rgb;
use std::{
    fs::{self, File},
    io::Write as _,
};
use uuid::Uuid;

#[test]
fn renders_guided_view_panel_overlay_preview_jpeg() {
    let dir = std::env::temp_dir().join(format!("kt-preview-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();

    // Draw a crisp 4-panel comic page on white canvas
    let mut page = RgbImage::from_pixel(800, 1200, Rgb([255, 255, 255]));
    for (px, py, pw, ph, col) in [
        (40u32, 40u32, 340u32, 540u32, Rgb([120, 120, 120])),
        (420, 40, 340, 540, Rgb([90, 90, 90])),
        (40, 620, 340, 540, Rgb([100, 100, 100])),
        (420, 620, 340, 540, Rgb([80, 80, 80])),
    ] {
        for y in py..py + ph {
            for x in px..px + pw {
                let border = x < px + 5 || x >= px + pw - 5 || y < py + 5 || y >= py + ph - 5;
                page.put_pixel(x, y, if border { Rgb([10, 10, 10]) } else { col });
            }
        }
    }
    let jpg = encode_opaque_jpeg_rgb(&page, 90).unwrap();
    fs::write(dir.join("001.jpg"), &jpg).unwrap();

    let out = render_comic_page_preview(
        &dir,
        &ComicPreviewRequest {
            page_index: 0,
            rtl: true,
            panel_mode: ComicPanelMode::GuidedView,
            crop_margins: false,
            rainbow_eraser: false,
            auto_contrast: true,
            apply_filters: true,
            show_panel_boxes: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(out.total_pages, 1);
    assert_eq!(out.panel_count, 4);
    assert!(out.preview_jpeg.starts_with(&[0xFF, 0xD8, 0xFF]));

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn preview_applies_gamma_and_sharpen_only_when_filters_enabled() {
    let dir = std::env::temp_dir().join(format!("kt-preview-filt-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();

    let page = RgbImage::from_fn(200, 200, |x, _| {
        if x < 100 {
            Rgb([90, 90, 90])
        } else {
            Rgb([190, 190, 190])
        }
    });
    fs::write(
        dir.join("001.jpg"),
        encode_opaque_jpeg_rgb(&page, 92).unwrap(),
    )
    .unwrap();

    let base = render_comic_page_preview(
        &dir,
        &ComicPreviewRequest {
            panel_mode: ComicPanelMode::Off,
            apply_filters: true,
            ..Default::default()
        },
    )
    .unwrap();
    let darkened = render_comic_page_preview(
        &dir,
        &ComicPreviewRequest {
            panel_mode: ComicPanelMode::Off,
            comic_gamma_pct: 70,
            apply_filters: true,
            ..Default::default()
        },
    )
    .unwrap();
    let unfiltered = render_comic_page_preview(
        &dir,
        &ComicPreviewRequest {
            panel_mode: ComicPanelMode::Off,
            comic_gamma_pct: 70,
            comic_sharpen: ComicSharpen::Crisp,
            apply_filters: false,
            ..Default::default()
        },
    )
    .unwrap();
    let sharpened = render_comic_page_preview(
        &dir,
        &ComicPreviewRequest {
            panel_mode: ComicPanelMode::Off,
            comic_sharpen: ComicSharpen::Crisp,
            apply_filters: true,
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(base.preview_jpeg, unfiltered.preview_jpeg);
    assert_ne!(base.preview_jpeg, darkened.preview_jpeg);
    assert_ne!(base.preview_jpeg, sharpened.preview_jpeg);

    let base_img = image::load_from_memory(&base.preview_jpeg)
        .unwrap()
        .into_rgb8();
    let dark_img = image::load_from_memory(&darkened.preview_jpeg)
        .unwrap()
        .into_rgb8();
    assert!(dark_img.get_pixel(20, 100).0[0] < base_img.get_pixel(20, 100).0[0]);

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn extracts_comic_page_as_cover_jpeg_from_folder_and_cbz() {
    let dir = std::env::temp_dir().join(format!("kt-cover-pick-{}", Uuid::new_v4()));
    let folder = dir.join("comic-folder");
    fs::create_dir_all(&folder).unwrap();

    // Page 0: oversized 1600×2400 JPEG -> must downscale to 1200×1800
    let big = RgbImage::from_pixel(1600, 2400, Rgb([210, 60, 40]));
    let big_jpg = encode_opaque_jpeg_rgb(&big, 85).unwrap();
    fs::write(folder.join("001.jpg"), &big_jpg).unwrap();

    // Page 1: transparent 400×600 PNG -> must flatten to opaque RGB JPEG at 400×600
    let small_png = RgbaImage::from_pixel(400, 600, Rgba([40, 160, 220, 128]));
    small_png
        .save_with_format(folder.join("002.png"), ImageFormat::Png)
        .unwrap();

    let cover0 = extract_comic_page_as_cover_jpeg(&folder, 0).unwrap();
    assert!(cover0.starts_with(&[0xFF, 0xD8, 0xFF]));
    let img0 = image::load_from_memory(&cover0).unwrap();
    assert_eq!((img0.width(), img0.height()), (1200, 1800));

    let cover1 = extract_comic_page_as_cover_jpeg(&folder, 1).unwrap();
    assert!(cover1.starts_with(&[0xFF, 0xD8, 0xFF]));
    let img1 = image::load_from_memory(&cover1).unwrap().into_rgb8();
    assert_eq!((img1.width(), img1.height()), (400, 600));
    // Semi-transparent blue blended over white background
    assert!(img1.get_pixel(200, 300).0[0] > 100);

    // Also verify picking page 1 from a CBZ archive
    let cbz = dir.join("sample.cbz");
    {
        let f = File::create(&cbz).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("001.jpg", opts).unwrap();
        z.write_all(&big_jpg).unwrap();
        z.start_file("002.jpg", opts).unwrap();
        let p2 = encode_opaque_jpeg_rgb(&RgbImage::from_pixel(500, 750, Rgb([30, 190, 80])), 90)
            .unwrap();
        z.write_all(&p2).unwrap();
        z.finish().unwrap();
    }
    let cbz_cov = extract_comic_page_as_cover_jpeg(&cbz, 1).unwrap();
    let cbz_img = image::load_from_memory(&cbz_cov).unwrap().into_rgb8();
    assert_eq!((cbz_img.width(), cbz_img.height()), (500, 750));
    assert!(cbz_img.get_pixel(250, 375).0[1] > 150);

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn preview_cache_handles_slider_tweaks_page_flips_and_lut_auto_contrast() {
    // Verify 256-byte LUT auto-contrast matches exact percentile stretch
    let mut contrast_img = RgbImage::from_fn(100, 100, |x, _| {
        if x < 50 {
            Rgb([60, 60, 60])
        } else {
            Rgb([180, 180, 180])
        }
    });
    apply_preview_auto_contrast(&mut contrast_img);
    assert_eq!(contrast_img.get_pixel(10, 10).0, [0, 0, 0]);
    assert_eq!(contrast_img.get_pixel(90, 10).0, [255, 255, 255]);

    let dir = std::env::temp_dir().join(format!("kt-preview-cache-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let cbz = dir.join("cached.cbz");
    let p0 =
        encode_opaque_jpeg_rgb(&RgbImage::from_pixel(300, 400, Rgb([200, 60, 60])), 90).unwrap();
    let p1 =
        encode_opaque_jpeg_rgb(&RgbImage::from_pixel(300, 400, Rgb([60, 180, 90])), 90).unwrap();
    {
        let mut z = zip::ZipWriter::new(File::create(&cbz).unwrap());
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("001.jpg", opts).unwrap();
        z.write_all(&p0).unwrap();
        z.start_file("002.jpg", opts).unwrap();
        z.write_all(&p1).unwrap();
        z.finish().unwrap();
    }

    let r0_a = render_comic_page_preview(
        &cbz,
        &ComicPreviewRequest {
            page_index: 0,
            panel_mode: ComicPanelMode::Off,
            comic_gamma_pct: 100,
            ..Default::default()
        },
    )
    .unwrap();
    let r0_b = render_comic_page_preview(
        &cbz,
        &ComicPreviewRequest {
            page_index: 0,
            panel_mode: ComicPanelMode::Off,
            comic_gamma_pct: 75,
            ..Default::default()
        },
    )
    .unwrap();
    let r1 = render_comic_page_preview(
        &cbz,
        &ComicPreviewRequest {
            page_index: 1,
            panel_mode: ComicPanelMode::Off,
            comic_gamma_pct: 100,
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(r0_a.total_pages, 2);
    assert_eq!(r0_a.page_index, 0);
    assert_eq!(r1.page_index, 1);
    assert_ne!(r0_a.preview_jpeg, r0_b.preview_jpeg);
    assert_ne!(r0_a.preview_jpeg, r1.preview_jpeg);

    let _ = fs::remove_dir_all(dir);
}
