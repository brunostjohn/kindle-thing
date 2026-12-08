use crate::engine::{
    images::{encode_opaque_jpeg_rgb, into_flatten_to_rgb},
    metadata::normalize_isbn,
};
use anyhow::{Context, Result, bail};
use image::{ImageDecoder as _, ImageReader, Rgb, RgbImage, imageops::FilterType};
use std::{
    fs,
    io::{Cursor, Read as _},
    path::Path,
    time::Duration,
};

const COVER_W: u32 = 600;
const COVER_H: u32 = 900;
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

    let final_img = crate::engine::filters::downsample_2x_triangle_rgb_exact(&img);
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

pub(crate) fn normalize_cover_bytes_to_jpeg(raw: &[u8]) -> Result<Vec<u8>> {
    Ok(normalize_cover_bytes_to_jpeg_with_dims(raw)?.0)
}

pub(crate) fn normalize_cover_bytes_to_jpeg_with_dims(raw: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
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

fn normalize_cover_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        let mapped = match ch {
            'À'..='Å' | 'à'..='å' => 'A',
            'Ç' | 'ç' => 'C',
            'È'..='Ë' | 'è'..='ë' => 'E',
            'Ì'..='Ï' | 'ì'..='ï' => 'I',
            'Ñ' | 'ñ' => 'N',
            'Ò'..='Ö' | 'Ø' | 'ò'..='ö' | 'ø' => 'O',
            'Ù'..='Ü' | 'ù'..='ü' => 'U',
            'Ý' | 'ý' | 'ÿ' => 'Y',
            '—' | '–' | '−' => '-',
            '‘' | '’' => '\'',
            '“' | '”' => '"',
            '·' | '•' => '-',
            c if c.is_ascii() && !c.is_control() => c,
            _ => ' ',
        };
        out.push(mapped);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn wrap_words(text: &str, max_chars: usize, max_lines: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if current.is_empty() {
            if word.len() > max_chars {
                current.push_str(&word[..max_chars]);
            } else {
                current.push_str(word);
            }
        } else if current.len() + 1 + word.len() <= max_chars {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(std::mem::take(&mut current));
            if lines.len() >= max_lines {
                return lines;
            }
            if word.len() > max_chars {
                current.push_str(&word[..max_chars]);
            } else {
                current.push_str(word);
            }
        }
    }
    if !current.is_empty() && lines.len() < max_lines {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push("BOOK".into());
    }
    lines
}

fn draw_rect_outline(img: &mut RgbImage, x0: u32, y0: u32, x1: u32, y1: u32, t: u32, c: Rgb<u8>) {
    for k in 0..t {
        draw_hline(img, x0, x1, y0 + k, 1, c);
        draw_hline(img, x0, x1, y1.saturating_sub(k), 1, c);
        for y in y0..=y1 {
            if x0 + k < img.width() && y < img.height() {
                img.put_pixel(x0 + k, y, c);
            }
            if x1.saturating_sub(k) < img.width() && y < img.height() {
                img.put_pixel(x1.saturating_sub(k), y, c);
            }
        }
    }
}

fn draw_hline(img: &mut RgbImage, x0: u32, x1: u32, y: u32, thick: u32, c: Rgb<u8>) {
    for dy in 0..thick {
        if y + dy >= img.height() {
            break;
        }
        for x in x0..=x1.min(img.width().saturating_sub(1)) {
            img.put_pixel(x, y + dy, c);
        }
    }
}

fn draw_diamond(img: &mut RgbImage, cx: u32, cy: u32, r: u32, c: Rgb<u8>) {
    for dy in 0..=r {
        let span = r - dy;
        for dx in 0..=span {
            for (px, py) in [
                (cx + dx, cy + dy),
                (cx.saturating_sub(dx), cy + dy),
                (cx + dx, cy.saturating_sub(dy)),
                (cx.saturating_sub(dx), cy.saturating_sub(dy)),
            ] {
                if px < img.width() && py < img.height() {
                    img.put_pixel(px, py, c);
                }
            }
        }
    }
}

fn draw_centered_text(img: &mut RgbImage, text: &str, cx: u32, y: u32, scale: u32, color: Rgb<u8>) {
    let char_step = 7 * scale;
    let total_w = (text.chars().count() as u32)
        .saturating_mul(char_step)
        .saturating_sub(2 * scale);
    let mut x = cx.saturating_sub(total_w / 2);
    for ch in text.chars() {
        let glyph = glyph_5x7(ch);
        for (row, &bits) in glyph.iter().enumerate() {
            for col in 0..5u32 {
                if (bits >> (4 - col)) & 1 != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = x + col * scale + sx;
                            let py = y + row as u32 * scale + sy;
                            if px < img.width() && py < img.height() {
                                img.put_pixel(px, py, color);
                            }
                        }
                    }
                }
            }
        }
        x = x.saturating_add(char_step);
    }
}

/// Clean 5×7 uppercase + digit + punctuation bitmap glyphs for pure-Rust editorial covers.
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x0E, 0x10, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x01, 0x0E],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x04, 0x04, 0x08],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' => [0x0E, 0x11, 0x01, 0x06, 0x04, 0x00, 0x04],
        '\'' => [0x04, 0x04, 0x08, 0x00, 0x00, 0x00, 0x00],
        '"' => [0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00],
        '&' => [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D],
        '#' => [0x0A, 0x0A, 0x1F, 0x0A, 0x1F, 0x0A, 0x0A],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        _ => [0x00; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
