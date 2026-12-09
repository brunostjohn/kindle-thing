use gpui_kit::RenderImage;
use std::{path::Path, sync::Arc};

/// Convert an `RgbImage` directly into a GPUI `RenderImage` (BGRA byte order) so `img(...)`
/// renders synchronously on the exact same frame with zero async-load flicker.
pub fn rgb_to_render_image(rgb: &image::RgbImage) -> Arc<RenderImage> {
    let (w, h) = rgb.dimensions();
    let mut bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in rgb.pixels() {
        bgra.push(px[2]);
        bgra.push(px[1]);
        bgra.push(px[0]);
        bgra.push(255);
    }
    let buf = image::RgbaImage::from_raw(w, h, bgra).expect("valid BGRA dimensions");
    Arc::new(RenderImage::new(vec![image::Frame::new(buf)]))
}

fn ui_image_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    limits
}

/// Decode an image file on disk into a pre-decoded GPUI `RenderImage` (BGRA byte order)
/// so swapping images never causes a blank async-decode frame.
pub fn decode_render_image_from_path(path: &Path) -> Option<Arc<RenderImage>> {
    let mut reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    reader.limits(ui_image_limits());
    let mut rgba = reader.decode().ok()?.into_rgba8();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}

/// Decode in-memory image bytes into a pre-decoded GPUI `RenderImage` (BGRA byte order).
pub fn decode_render_image_from_bytes(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(ui_image_limits());
    let mut rgba = reader.decode().ok()?.into_rgba8();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}

fn dynamic_image_to_downscaled_render_image(
    decoded: image::DynamicImage,
    max_w: u32,
    max_h: u32,
) -> Arc<RenderImage> {
    let resized = if decoded.width() > max_w || decoded.height() > max_h {
        decoded.resize(max_w, max_h, image::imageops::FilterType::Triangle)
    } else {
        decoded
    };
    let mut rgba = resized.into_rgba8();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(rgba)]))
}

/// Decode and downscale an image file on disk into a bounded-resolution BGRA `RenderImage`
/// so covers never upload multi-megapixel textures for small UI frames.
/// Uses the SIMD `zune-jpeg` + `pic-scale` fast path for standard JPEGs.
pub fn decode_downscaled_render_image(
    path: &Path,
    max_w: u32,
    max_h: u32,
) -> Option<Arc<RenderImage>> {
    if let Ok(meta) = std::fs::metadata(path)
        && meta.len() > 0
        && meta.len() <= 24 * 1024 * 1024
        && let Ok(bytes) = std::fs::read(path)
    {
        return decode_downscaled_render_image_bytes(&bytes, max_w, max_h);
    }
    let mut reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    reader.limits(ui_image_limits());
    let decoded = reader.decode().ok()?;
    Some(dynamic_image_to_downscaled_render_image(
        decoded, max_w, max_h,
    ))
}

/// Decode and downscale in-memory image bytes into a bounded-resolution BGRA `RenderImage`
/// so embedded or remote covers never upload oversized textures for small UI frames.
/// Uses the SIMD `zune-jpeg` + `pic-scale` fast path for JPEGs.
pub fn decode_downscaled_render_image_bytes(
    bytes: &[u8],
    max_w: u32,
    max_h: u32,
) -> Option<Arc<RenderImage>> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        && let Some(rgb) = kt_media::images::try_decode_simple_jpeg_rgb(bytes)
    {
        let (w, h) = rgb.dimensions();
        if w > max_w || h > max_h {
            let (tw, th) = kt_media::images::fit_dimensions(w, h, max_w, max_h);
            let resized = kt_media::filters::resize_rgb_fast(
                &rgb,
                tw,
                th,
                pic_scale::ResamplingFunction::Bilinear,
            );
            return Some(rgb_to_render_image(&resized));
        }
        return Some(rgb_to_render_image(&rgb));
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(ui_image_limits());
    let decoded = reader.decode().ok()?;
    Some(dynamic_image_to_downscaled_render_image(
        decoded, max_w, max_h,
    ))
}

/// Decode and downscale remote cover bytes into a BGRA `RenderImage` AND a compact baseline JPEG
/// suitable for persistent on-disk thumbnail caching (single SIMD decode + resize pass).
pub fn decode_and_encode_thumb_jpeg(
    bytes: &[u8],
    max_w: u32,
    max_h: u32,
) -> Option<(Arc<RenderImage>, Option<Vec<u8>>)> {
    let rgb = if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        if let Some(fast) = kt_media::images::try_decode_simple_jpeg_rgb(bytes) {
            fast
        } else {
            let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
                .with_guessed_format()
                .ok()?;
            reader.limits(ui_image_limits());
            kt_media::images::into_flatten_to_rgb(reader.decode().ok()?)
        }
    } else {
        let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .ok()?;
        reader.limits(ui_image_limits());
        kt_media::images::into_flatten_to_rgb(reader.decode().ok()?)
    };

    let (w, h) = rgb.dimensions();
    let final_rgb = if w > max_w || h > max_h {
        let (tw, th) = kt_media::images::fit_dimensions(w, h, max_w, max_h);
        kt_media::filters::resize_rgb_fast(&rgb, tw, th, pic_scale::ResamplingFunction::Bilinear)
    } else {
        rgb
    };
    let render_img = rgb_to_render_image(&final_rgb);
    let cached_jpeg = kt_media::images::encode_opaque_jpeg_rgb(&final_rgb, 82).ok();
    Some((render_img, cached_jpeg))
}
