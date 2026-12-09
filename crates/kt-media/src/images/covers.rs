use super::cover_enhance::encode_cover_thumbnail_enhanced_from_rgb;
use super::jpeg_inspect::into_flatten_to_rgb;
use crate::filters::convert_icc_to_srgb_in_place;
use anyhow::{Context, Result};
use image::{DynamicImage, ImageDecoder, ImageReader, RgbImage, metadata::Orientation};
use kt_core::{fs_util::replace_file, settings::ColorProfile};
use std::{fs, io::Cursor, path::Path};
use zune_jpeg::{
    JpegDecoder,
    zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
};

/// Lightweight O(header) JPEG marker peek returning `(width, height, components)` ONLY for
/// straightforward 8-bit 1-component (L8) or 3-component (RGB8) JPEGs with NO `APP1` (EXIF
/// orientation) and NO `APP14` (Adobe CMYK/YCCK/RGB transform). Any other image returns `None`
/// and uses the full `image::ImageReader` path.
pub fn peek_simple_jpeg_no_exif(bytes: &[u8]) -> Option<(u32, u32, u8)> {
    if bytes.len() < 16 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    let mut sof_info: Option<(u32, u32, u8)> = None;
    while i + 1 < bytes.len() {
        if bytes[i] != 0xFF {
            return None;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let marker = bytes[i];
        i += 1;
        match marker {
            // Standalone markers with no length payload
            0x01 | 0xD0..=0xD8 => continue,
            0xD9 | 0xDA => return sof_info,
            // APP1 (may carry EXIF orientation) or APP14 (Adobe color transform) -> full decoder
            0xE1 | 0xEE => return None,
            // Baseline (SOF0) or Progressive (SOF2) DCT frame
            0xC0 | 0xC2 => {
                if i + 2 > bytes.len() {
                    return None;
                }
                let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
                if seg_len < 8 || i + seg_len > bytes.len() {
                    return None;
                }
                let precision = bytes[i + 2];
                let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
                let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                let comps = bytes[i + 7];
                if precision != 8 || w == 0 || h == 0 || (comps != 1 && comps != 3) {
                    return None;
                }
                sof_info = Some((w, h, comps));
                i += seg_len;
            }
            // Non-standard SOF markers -> fall back
            0xC1 | 0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return None,
            _ => {
                if i + 2 > bytes.len() {
                    return None;
                }
                let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
                if seg_len < 2 || i + seg_len > bytes.len() {
                    return None;
                }
                i += seg_len;
            }
        }
    }
    None
}

/// Fast direct `zune-jpeg` RGB decode for straightforward 1-ch/3-ch JPEGs without EXIF/APP14.
pub fn try_decode_simple_jpeg_rgb(raw: &[u8]) -> Option<RgbImage> {
    let (w, h, _comps) = peek_simple_jpeg_no_exif(raw)?;
    let opts = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGB)
        .set_max_width(u16::MAX as usize)
        .set_max_height(u16::MAX as usize);
    let mut zdec = JpegDecoder::new_with_options(ZCursor::new(raw), opts);
    let pixels = zdec.decode().ok()?;
    let expected = (w as usize).checked_mul(h as usize)?.checked_mul(3)?;
    if pixels.len() != expected {
        return None;
    }
    RgbImage::from_raw(w, h, pixels)
}

/// Decode cover bytes once into an orientation-corrected, ICC-to-sRGB-normalized opaque `RgbImage`.
pub fn decode_cover_to_rgb(raw: &[u8]) -> Result<RgbImage> {
    if let Some(mut rgb) = try_decode_simple_jpeg_rgb(raw) {
        convert_icc_to_srgb_in_place(&mut rgb, raw);
        return Ok(rgb);
    }
    let reader = ImageReader::new(Cursor::new(raw))
        .with_guessed_format()
        .context("Couldn't identify cover image format")?;
    let mut decoder = reader
        .into_decoder()
        .context("Couldn't decode cover image")?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut decoded = DynamicImage::from_decoder(decoder).context("Couldn't load cover pixels")?;
    if orientation != Orientation::NoTransforms {
        decoded.apply_orientation(orientation);
    }
    let mut rgb = into_flatten_to_rgb(decoded);
    convert_icc_to_srgb_in_place(&mut rgb, raw);
    Ok(rgb)
}

/// Resize an already-decoded cover `RgbImage` to fit within `(max_w, max_h)` using linear-light
/// SIMD `Lanczos3` + subtle post-resize unsharp crispness and encode as a `4:4:4` baseline JPEG.
pub fn encode_cover_thumbnail_from_rgb(
    rgb: &RgbImage,
    max_w: u32,
    max_h: u32,
    quality: u8,
) -> Result<Vec<u8>> {
    encode_cover_thumbnail_enhanced_from_rgb(
        rgb,
        max_w,
        max_h,
        quality,
        ColorProfile::Standard,
        false,
    )
}

/// Write a lightweight RGB JPEG thumbnail (max 280×400 px) directly from an already-decoded
/// `RgbImage` (avoiding a throwaway intermediate JPEG encode → decode roundtrip).
pub fn save_cover_thumbnail_from_rgb(rgb: &RgbImage, dest: &Path) -> Result<()> {
    let jpeg = encode_cover_thumbnail_from_rgb(rgb, 280, 400, 82)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = dest.with_extension("thumb.tmp");
    fs::write(&tmp, &jpeg)?;
    replace_file(&tmp, dest)?;
    Ok(())
}

/// Write a lightweight RGB JPEG thumbnail (max 280×400 px) for the desktop UI so queueing
/// dozens of comics/books with multi-megapixel covers never bloats GPU texture memory.
pub fn save_cover_thumbnail_from_bytes(raw: &[u8], dest: &Path) -> Result<()> {
    let rgb = decode_cover_to_rgb(raw)?;
    save_cover_thumbnail_from_rgb(&rgb, dest)
}

pub fn save_cover_thumbnail_from_file(src: &Path, dest: &Path) -> Result<()> {
    let raw = fs::read(src).with_context(|| format!("Couldn't read cover {}", src.display()))?;
    save_cover_thumbnail_from_bytes(&raw, dest)
}
