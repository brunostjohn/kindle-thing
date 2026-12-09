use super::*;
use crate::images::encode_opaque_jpeg_rgb;
use image::{ImageFormat, Rgba, RgbaImage};
use uuid::Uuid;

#[test]
fn generates_crisp_typographic_cover_jpeg_for_short_long_and_unicode_titles() {
    for (title, author, series) in [
        ("Dune", "Frank Herbert", Some("Dune Chronicles · #1")),
        (
            "A Very Long Academic Treatise on Statistical Thermodynamics and Entropy",
            "Ludwig Boltzmann & J. Willard Gibbs",
            None,
        ),
        ("Les Misérables — Café Edition", "Victor Hugo", None),
    ] {
        let jpg = generate_typographic_cover_jpeg(title, author, series).unwrap();
        assert!(jpg.starts_with(&[0xFF, 0xD8, 0xFF]));
        let img = image::load_from_memory(&jpg).unwrap();
        assert_eq!((img.width(), img.height()), (COVER_W, COVER_H));
    }
}

#[test]
fn loads_and_normalizes_transparent_custom_png_cover_to_jpeg() {
    let dir = std::env::temp_dir().join(format!("kt-cover-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let png_path = dir.join("cover.png");
    let rgba = RgbaImage::from_pixel(400, 600, Rgba([40, 120, 200, 180]));
    rgba.save_with_format(&png_path, ImageFormat::Png).unwrap();

    let jpg = load_custom_cover_jpeg(&png_path).unwrap();
    assert!(jpg.starts_with(&[0xFF, 0xD8, 0xFF]));
    let decoded = image::load_from_memory(&jpg).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (400, 600));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn crops_wide_and_tall_covers_to_exact_kindle_ratio() {
    // Wide 900x900 square with distinct center band -> center-cropped to 600x900
    let mut square = RgbImage::from_pixel(900, 900, Rgb([20, 20, 20]));
    for y in 0..900 {
        for x in 150..750 {
            square.put_pixel(x, y, Rgb([200, 120, 60]));
        }
    }
    let mut raw_square = Vec::new();
    square
        .write_to(&mut Cursor::new(&mut raw_square), ImageFormat::Png)
        .unwrap();
    let cropped_sq = crop_cover_to_kindle_ratio(&raw_square).unwrap();
    assert!(cropped_sq.starts_with(&[0xFF, 0xD8, 0xFF]));
    let dec_sq = image::load_from_memory(&cropped_sq).unwrap().to_rgb8();
    assert_eq!(dec_sq.dimensions(), (600, 900));
    let center_px = dec_sq.get_pixel(300, 450);
    assert!(center_px[0] > 180 && center_px[2] < 90);

    // Tall 600x1500 strip -> center-cropped to 600x900
    let tall = RgbImage::from_pixel(600, 1500, Rgb([50, 90, 140]));
    let mut raw_tall = Vec::new();
    tall.write_to(&mut Cursor::new(&mut raw_tall), ImageFormat::Png)
        .unwrap();
    let cropped_tall = crop_cover_to_kindle_ratio(&raw_tall).unwrap();
    let dec_tall = image::load_from_memory(&cropped_tall).unwrap();
    assert_eq!((dec_tall.width(), dec_tall.height()), (600, 900));
}

#[test]
fn preserves_near_kindle_ratio_and_downscales_oversized_covers() {
    // 610x900 deviates by ~1.67% (<= 3%), so it should stay 610x900 uncropped
    let near = RgbImage::from_pixel(610, 900, Rgb([100, 110, 120]));
    let raw_near = encode_opaque_jpeg_rgb(&near, 90).unwrap();
    let out_near = crop_cover_to_kindle_ratio(&raw_near).unwrap();
    let dec_near = image::load_from_memory(&out_near).unwrap();
    assert_eq!((dec_near.width(), dec_near.height()), (610, 900));

    // Oversized 2400x2400 -> cropped to 1600x2400 -> downscaled to 1200x1800
    let huge = RgbImage::from_pixel(2400, 2400, Rgb([80, 130, 160]));
    let raw_huge = encode_opaque_jpeg_rgb(&huge, 85).unwrap();
    let out_huge = crop_cover_to_kindle_ratio(&raw_huge).unwrap();
    let dec_huge = image::load_from_memory(&out_huge).unwrap();
    assert_eq!((dec_huge.width(), dec_huge.height()), (1200, 1800));
}

#[test]
fn crops_transparent_png_to_opaque_jpeg_and_rejects_corrupt_bytes() {
    let rgba = RgbaImage::from_pixel(800, 600, Rgba([20, 100, 220, 128]));
    let mut raw_png = Vec::new();
    rgba.write_to(&mut Cursor::new(&mut raw_png), ImageFormat::Png)
        .unwrap();
    let jpg = crop_cover_to_kindle_ratio(&raw_png).unwrap();
    assert!(jpg.starts_with(&[0xFF, 0xD8, 0xFF]));
    let dec = image::load_from_memory(&jpg).unwrap();
    assert_eq!((dec.width(), dec.height()), (400, 600));

    assert!(crop_cover_to_kindle_ratio(b"not an image").is_err());
    assert!(crop_cover_to_kindle_ratio(b"").is_err());
}
