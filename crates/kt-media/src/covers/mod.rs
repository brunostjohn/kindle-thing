//! Typographic cover generation, custom cover normalization, Kindle ratio cropping, and Open Library fetch.

mod draw;
#[cfg(test)]
mod tests;

use crate::{
    filters::downsample_2x_triangle_rgb_exact,
    images::{encode_opaque_jpeg_rgb, into_flatten_to_rgb},
};
use anyhow::{Context, Result, bail};
use draw::{
    draw_centered_text, draw_diamond, draw_hline, draw_rect_outline, normalize_cover_text,
    wrap_words,
};
use image::{ImageDecoder as _, ImageReader, Rgb, RgbImage, imageops::FilterType};
use kt_core::ids::normalize_isbn;
use std::{
    fs,
    io::{Cursor, Read as _},
    path::Path,
    time::Duration,
};

pub(crate) const COVER_W: u32 = 600;
pub(crate) const COVER_H: u32 = 900;
const MAX_COVER_SOURCE_BYTES: u64 = 32 * 1024 * 1024;
const USER_AGENT: &str = concat!(
    "KindleThing/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/brunostjohn/kindle-thing)"
);

#[derive(Clone, Copy)]
struct CoverPalette {
    bg: Rgb<u8>,
    spine: Rgb<u8>,
    frame: Rgb<u8>,
    title: Rgb<u8>,
    muted: Rgb<u8>,
    accent: Rgb<u8>,
}

const PALETTES: [CoverPalette; 6] = [
    // Deep Navy & Warm Cream
    CoverPalette {
        bg: Rgb([26, 39, 64]),
        spine: Rgb([19, 29, 49]),
        frame: Rgb([194, 168, 120]),
        title: Rgb([247, 241, 227]),
        muted: Rgb([196, 204, 218]),
        accent: Rgb([210, 174, 109]),
    },
    // Forest Cloth & Ivory
    CoverPalette {
        bg: Rgb([30, 58, 49]),
        spine: Rgb([22, 44, 37]),
        frame: Rgb([188, 172, 134]),
        title: Rgb([246, 243, 232]),
        muted: Rgb([191, 209, 198]),
        accent: Rgb([206, 179, 124]),
    },
    // Burgundy & Champagne
    CoverPalette {
        bg: Rgb([88, 29, 39]),
        spine: Rgb([67, 21, 29]),
        frame: Rgb([218, 187, 140]),
        title: Rgb([250, 244, 234]),
        muted: Rgb([224, 196, 196]),
        accent: Rgb([225, 189, 132]),
    },
    // Slate Charcoal & Sand
    CoverPalette {
        bg: Rgb([38, 41, 47]),
        spine: Rgb([28, 30, 35]),
        frame: Rgb([186, 172, 148]),
        title: Rgb([244, 242, 236]),
        muted: Rgb([188, 191, 196]),
        accent: Rgb([207, 177, 132]),
    },
    // Warm Linen & Deep Ink
    CoverPalette {
        bg: Rgb([241, 234, 220]),
        spine: Rgb([226, 217, 200]),
        frame: Rgb([120, 98, 76]),
        title: Rgb([34, 30, 26]),
        muted: Rgb([92, 82, 71]),
        accent: Rgb([148, 72, 54]),
    },
    // Terracotta & Parchment
    CoverPalette {
        bg: Rgb([124, 58, 42]),
        spine: Rgb([98, 44, 31]),
        frame: Rgb([232, 206, 168]),
        title: Rgb([251, 245, 235]),
        muted: Rgb([235, 210, 198]),
        accent: Rgb([238, 204, 146]),
    },
];

/// Generate a crisp, minimalist 600×900 editorial book cover JPEG in pure Rust so coverless
/// documents (`.md`, `.txt`, `.docx`, `.rtf`, `.odt`, `.pdf`, coverless `.epub`) look like
/// published books on the Kindle Home screen and lockscreen.
pub fn generate_typographic_cover_jpeg(
    title: &str,
    author: &str,
    series_badge: Option<&str>,
) -> Result<Vec<u8>> {
    // Render at 2x supersampled resolution (1200×1800) then downsample with Triangle for crisp anti-aliasing
    let w = COVER_W * 2;
    let h = COVER_H * 2;
    let clean_title = title.trim();
    let display_title = if clean_title.is_empty() {
        "UNTITLED"
    } else {
        clean_title
    };

    let hash = display_title.bytes().fold(5381u64, |acc, b| {
        acc.wrapping_mul(33).wrapping_add(b as u64)
    });
    let pal = PALETTES[(hash as usize) % PALETTES.len()];

    let mut img = RgbImage::from_pixel(w, h, pal.bg);

    // Subtle book-spine crease band on left edge
    for y in 0..h {
        for x in 0..38 {
            img.put_pixel(x, y, pal.spine);
        }
        img.put_pixel(38, y, pal.frame);
        img.put_pixel(39, y, pal.frame);
    }

    // Double editorial hairline frame
    draw_rect_outline(&mut img, 76, 76, w - 76, h - 76, 3, pal.frame);
    draw_rect_outline(&mut img, 94, 94, w - 94, h - 94, 1, pal.frame);

    // Small diamond ornament near top center
    let cx = w / 2;
    draw_diamond(&mut img, cx, 190, 14, pal.accent);
    draw_hline(&mut img, cx - 180, cx - 36, 190, 2, pal.frame);
    draw_hline(&mut img, cx + 36, cx + 180, 190, 2, pal.frame);

    // Optional series badge at top
    if let Some(badge) = series_badge.map(str::trim).filter(|s| !s.is_empty()) {
        let upper = normalize_cover_text(badge).to_ascii_uppercase();
        let lines = wrap_words(&upper, 28, 2);
        let scale = 4u32;
        for (i, line) in lines.iter().enumerate() {
            draw_centered_text(&mut img, line, cx, 248 + i as u32 * 44, scale, pal.accent);
        }
    }

    // Prominent centered Title (auto-scales smoothly for short vs long titles)
    let title_ascii = normalize_cover_text(display_title).to_ascii_uppercase();
    let (title_scale, max_chars) = if title_ascii.len() <= 14 {
        (11u32, 13usize)
    } else if title_ascii.len() <= 32 {
        (9u32, 16usize)
    } else if title_ascii.len() <= 60 {
        (7u32, 20usize)
    } else {
        (6u32, 24usize)
    };
    let title_lines = wrap_words(&title_ascii, max_chars, 5);
    let line_step = title_scale * 10 + 18;
    let block_h = (title_lines.len() as u32).saturating_mul(line_step);
    let start_y = (h / 2).saturating_sub(block_h / 2).saturating_sub(80);
    for (i, line) in title_lines.iter().enumerate() {
        draw_centered_text(
            &mut img,
            line,
            cx,
            start_y + i as u32 * line_step,
            title_scale,
            pal.title,
        );
    }

    // Center divider rule below title
    let rule_y = (start_y + block_h + 44).min(h - 360);
    draw_hline(&mut img, cx - 140, cx + 140, rule_y, 3, pal.accent);

    // Author block near bottom
    let clean_author = author.trim();
    if !clean_author.is_empty() {
        let author_ascii = normalize_cover_text(clean_author).to_ascii_uppercase();
        let author_lines = wrap_words(&author_ascii, 24, 2);
        let a_scale = 5u32;
        let a_start_y = h - 290;
        for (i, line) in author_lines.iter().enumerate() {
            draw_centered_text(
                &mut img,
                line,
                cx,
                a_start_y + i as u32 * 56,
                a_scale,
                pal.muted,
            );
        }
    }

    let final_img = downsample_2x_triangle_rgb_exact(&img);
    encode_opaque_jpeg_rgb(&final_img, 88)
}

/// Load a user-selected custom cover image (JPEG/PNG/WebP/GIF), apply EXIF orientation,
/// flatten transparency onto white, fit within 1200×1800, and return opaque baseline JPEG bytes.
pub fn load_custom_cover_jpeg(path: &Path) -> Result<Vec<u8>> {
    let meta = fs::metadata(path)
        .with_context(|| format!("Couldn't inspect cover image {}", path.display()))?;
    if !meta.is_file() || meta.len() == 0 {
        bail!("Cover image file is empty or invalid.");
    }
    if meta.len() > MAX_COVER_SOURCE_BYTES {
        bail!("Cover image exceeds 32 MB limit.");
    }
    let raw =
        fs::read(path).with_context(|| format!("Couldn't read cover image {}", path.display()))?;
    normalize_cover_bytes_to_jpeg(&raw)
}

pub fn normalize_cover_bytes_to_jpeg(raw: &[u8]) -> Result<Vec<u8>> {
    Ok(normalize_cover_bytes_to_jpeg_with_dims(raw)?.0)
}

pub fn normalize_cover_bytes_to_jpeg_with_dims(raw: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    let reader = ImageReader::new(Cursor::new(raw))
        .with_guessed_format()
        .context("Unsupported cover image format.")?;
    let mut decoder = reader.into_decoder().context("Invalid cover image.")?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder)?;
    if orientation != image::metadata::Orientation::NoTransforms {
        img.apply_orientation(orientation);
    }
    let mut rgb = into_flatten_to_rgb(img);
    if rgb.width() == 0 || rgb.height() == 0 {
        bail!("Cover image has zero dimensions.");
    }
    if rgb.width() > 1200 || rgb.height() > 1800 {
        let sx = 1200.0 / rgb.width() as f64;
        let sy = 1800.0 / rgb.height() as f64;
        let scale = sx.min(sy);
        let nw = ((rgb.width() as f64 * scale).round() as u32).max(1);
        let nh = ((rgb.height() as f64 * scale).round() as u32).max(1);
        rgb = image::imageops::resize(&rgb, nw, nh, FilterType::Lanczos3);
    }
    let (w, h) = rgb.dimensions();
    let jpeg = encode_opaque_jpeg_rgb(&rgb, 88)?;
    Ok((jpeg, w, h))
}

/// Decode a cover image, flatten transparency onto white RGB, center-crop to the exact 2:3
/// Kindle lockscreen aspect ratio when the aspect ratio deviates by more than 3%, downscale
/// to at most `1200×1800` with Lanczos3, and encode as a crisp quality-90 baseline JPEG.
pub fn crop_cover_to_kindle_ratio(raw: &[u8]) -> Result<Vec<u8>> {
    let reader = ImageReader::new(Cursor::new(raw))
        .with_guessed_format()
        .context("Unsupported cover image format.")?;
    let mut decoder = reader.into_decoder().context("Invalid cover image.")?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder)?;
    if orientation != image::metadata::Orientation::NoTransforms {
        img.apply_orientation(orientation);
    }
    let mut rgb = into_flatten_to_rgb(img);
    let (w, h) = rgb.dimensions();
    if w == 0 || h == 0 {
        bail!("Cover image has zero dimensions.");
    }

    const TARGET_RATIO: f64 = 2.0 / 3.0;
    let current_ratio = w as f64 / h as f64;
    let rel_deviation = (current_ratio - TARGET_RATIO).abs() / TARGET_RATIO;
    if rel_deviation > 0.03 {
        let (crop_x, crop_y, crop_w, crop_h) = if current_ratio > TARGET_RATIO {
            let new_w = ((h as f64 * TARGET_RATIO).round() as u32).clamp(1, w);
            ((w - new_w) / 2, 0, new_w, h)
        } else {
            let new_h = ((w as f64 / TARGET_RATIO).round() as u32).clamp(1, h);
            (0, (h - new_h) / 2, w, new_h)
        };
        rgb = image::imageops::crop_imm(&rgb, crop_x, crop_y, crop_w, crop_h).to_image();
    }

    if rgb.width() > 1200 || rgb.height() > 1800 {
        let sx = 1200.0 / rgb.width() as f64;
        let sy = 1800.0 / rgb.height() as f64;
        let scale = sx.min(sy);
        let nw = ((rgb.width() as f64 * scale).round() as u32).max(1);
        let nh = ((rgb.height() as f64 * scale).round() as u32).max(1);
        rgb = image::imageops::resize(&rgb, nw, nh, FilterType::Lanczos3);
    }

    encode_opaque_jpeg_rgb(&rgb, 90)
}

/// Fetch high-resolution cover art from Open Library Covers API by ISBN.
/// Returns `None` cleanly on offline/404/tiny placeholder responses.
pub fn fetch_open_library_cover_jpeg(isbn: &str) -> Option<Vec<u8>> {
    let clean = normalize_isbn(isbn)?;
    let url = format!("https://covers.openlibrary.org/b/isbn/{clean}-L.jpg?default=false");
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .timeout_connect(Some(Duration::from_secs(5)))
        .user_agent(USER_AGENT)
        .build();
    let agent: ureq::Agent = config.into();
    let mut response = agent.get(&url).call().ok()?;
    let mut raw = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(8 * 1024 * 1024)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() < 1024 {
        return None;
    }
    let reader = ImageReader::new(Cursor::new(&raw))
        .with_guessed_format()
        .ok()?;
    let (w, h) = reader.into_dimensions().ok()?;
    if w < 120 || h < 160 {
        return None;
    }
    normalize_cover_bytes_to_jpeg(&raw).ok()
}
