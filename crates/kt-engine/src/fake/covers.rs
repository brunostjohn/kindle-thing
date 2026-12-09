//! Synthetic cover generation, filename/slug sanitizers, and fake-source helpers.

use crate::{
    books::ConvertJob,
    images::{encode_opaque_jpeg_rgb, save_cover_thumbnail_from_bytes},
};
use image::{Rgb, RgbImage};
use std::path::{Path, PathBuf};

pub(super) const FAKE_DEVICE_NAME: &str = "Kindle (Fake)";

const PALETTES: &[([u8; 3], [u8; 3], [u8; 3])] = &[
    ([220, 38, 38], [245, 158, 11], [24, 24, 27]), // crimson -> gold
    ([14, 165, 233], [99, 102, 241], [250, 204, 21]), // sky -> indigo
    ([16, 185, 129], [6, 182, 212], [244, 63, 94]), // emerald -> cyan
    ([168, 85, 247], [236, 72, 153], [253, 224, 71]), // violet -> pink
    ([249, 115, 22], [234, 88, 12], [15, 23, 42]), // sunset orange
    ([20, 184, 166], [37, 99, 235], [251, 146, 60]), // teal -> cobalt
];

fn build_fake_cover_rgb(palette_idx: usize) -> RgbImage {
    let (top, bot, accent) = PALETTES[palette_idx % PALETTES.len()];
    let (w, h) = (220u32, 330u32);
    let mut img = RgbImage::new(w, h);
    for y in 0..h {
        let fy = y as f32 / (h - 1) as f32;
        for x in 0..w {
            let fx = x as f32 / (w - 1) as f32;
            let t = (0.7 * fy + 0.3 * fx).clamp(0.0, 1.0);
            let r = (top[0] as f32 * (1.0 - t) + bot[0] as f32 * t) as u8;
            let g = (top[1] as f32 * (1.0 - t) + bot[1] as f32 * t) as u8;
            let b = (top[2] as f32 * (1.0 - t) + bot[2] as f32 * t) as u8;
            img.put_pixel(x, y, Rgb([r, g, b]));
        }
    }
    // Crisp accent stripe & centerpiece diamond
    for y in 36..70 {
        for x in 20..(w - 20) {
            img.put_pixel(x, y, Rgb(accent));
        }
    }
    let (cx, cy) = (w as i32 / 2, 180i32);
    for y in 115..245 {
        for x in 45..(w - 45) {
            let d = (x as i32 - cx).abs() + (y as i32 - cy).abs();
            if d < 36 {
                img.put_pixel(x, y, Rgb([255, 255, 255]));
            } else if d < 54 {
                img.put_pixel(x, y, Rgb(accent));
            }
        }
    }
    for y in 274..294 {
        for x in 20..(w - 20) {
            img.put_pixel(x, y, Rgb([255, 255, 255]));
        }
    }
    img
}

pub(super) fn generate_fake_cover_jpeg(palette_idx: usize) -> Option<Vec<u8>> {
    encode_opaque_jpeg_rgb(&build_fake_cover_rgb(palette_idx), 88).ok()
}

pub(super) fn generate_fake_cover(dest: &Path, palette_idx: usize) -> Option<PathBuf> {
    let jpeg = generate_fake_cover_jpeg(palette_idx)?;
    save_cover_thumbnail_from_bytes(&jpeg, dest).ok()?;
    Some(dest.to_path_buf())
}

pub(super) fn fake_meta_key(job: &ConvertJob) -> String {
    serde_json::to_string(job).unwrap_or_default()
}

pub(super) fn sanitize_url_slug(raw: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = true;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_end_matches('-');
    if trimmed.is_empty() {
        "sample-book".into()
    } else {
        trimmed.chars().take(40).collect()
    }
}

pub(super) fn sanitize_fake_filename_stem(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(|c| c == ' ' || c == '.');
    let limited: String = trimmed.chars().take(96).collect();
    let final_stem = limited.trim_matches(|c| c == ' ' || c == '.');
    if final_stem.is_empty() {
        "Book".into()
    } else {
        final_stem.to_owned()
    }
}

pub(super) fn fake_hash_prefix(id: &str, title: &str) -> String {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x9e37_79b9_7f4a_7c15;
    for b in id.bytes().chain(title.bytes()) {
        h1 = (h1 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        h2 = h2.rotate_left(7) ^ u64::from(b).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    format!("{:08x}{:08x}", h1 as u32, h2 as u32)
}

pub(super) fn is_fake_source(root: &Path, source: &Path) -> bool {
    for dir_name in ["fake-sources", "fake-calibre"] {
        let fake_dir = root.join(dir_name);
        if source.starts_with(&fake_dir) {
            return true;
        }
        if let (Ok(f), Ok(s)) = (fake_dir.canonicalize(), source.canonicalize())
            && s.starts_with(f)
        {
            return true;
        }
    }
    false
}
