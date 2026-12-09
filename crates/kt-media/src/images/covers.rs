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

/// Return `true` iff a TIFF/EXIF payload has no rotation/flip transform (missing Orientation tag
/// `0x0112` or `Orientation == 1`, including empty Photoshop `IFD0` headers). Returns `false` on
/// any rotated/flipped orientation (`2..=8`) or malformed header so the full `ImageReader` handles it.
fn exif_orientation_is_normal(tiff: &[u8]) -> bool {
    if tiff.len() < 8 {
        return false;
    }
    let le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return false,
    };
    let rd16 = |off: usize| -> u16 {
        let b = [tiff[off], tiff[off + 1]];
        if le {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        }
    };
    let rd32 = |off: usize| -> u32 {
        let b = [tiff[off], tiff[off + 1], tiff[off + 2], tiff[off + 3]];
        if le {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        }
    };
    if rd16(2) != 42 {
        return false;
    }
    let ifd0 = rd32(4) as usize;
    if ifd0.checked_add(2).is_none_or(|end| end > tiff.len()) {
        return false;
    }
    let count = rd16(ifd0) as usize;
    if count == 0 {
        return true;
    }
    if count > 512 {
        return false;
    }
    let Some(entries_end) = ifd0.checked_add(2).and_then(|s| s.checked_add(count * 12)) else {
        return false;
    };
    if entries_end > tiff.len() {
        return false;
    }
    for e in 0..count {
        let off = ifd0 + 2 + e * 12;
        if rd16(off) == 0x0112 {
            // Orientation tag: must be SHORT (type=3), count=1, value=1 (normal upright).
            return rd16(off + 2) == 3 && rd32(off + 4) == 1 && rd16(off + 8) == 1;
        }
    }
    true
}

/// Lightweight O(header) JPEG marker peek returning `(width, height, components)` for
/// straightforward 8-bit 1-component (L8) or 3-component (RGB8) JPEGs with NO non-trivial EXIF
/// orientation (accepts XMP, empty EXIF, or `Orientation == 1`) and NO non-YCbCr Adobe `APP14`
/// color transform (accepts `Adobe transform == 1` standard YCbCr). Any other image returns `None`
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
            // APP1: accept non-EXIF payloads (e.g. Adobe XMP) and upright EXIF (`Orientation == 1`
            // or absent); fall back on rotated/flipped EXIF or malformed headers.
            0xE1 => {
                if i + 2 > bytes.len() {
                    return None;
                }
                let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
                if seg_len < 2 || i + seg_len > bytes.len() {
                    return None;
                }
                let payload = &bytes[i + 2..i + seg_len];
                if payload.starts_with(b"Exif\0\0") && !exif_orientation_is_normal(&payload[6..]) {
                    return None;
                }
                i += seg_len;
            }
            // APP14: accept standard Adobe YCbCr (`transform == 1`, decoded identically by zune-jpeg);
            // fall back on Adobe RGB (`0`), YCCK/CMYK (`2`), or unknown transforms.
            0xEE => {
                if i + 2 > bytes.len() {
                    return None;
                }
                let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
                if seg_len < 14 || i + seg_len > bytes.len() {
                    return None;
                }
                let payload = &bytes[i + 2..i + seg_len];
                if !payload.starts_with(b"Adobe") || payload[11] != 1 {
                    return None;
                }
                i += seg_len;
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_jpeg(extra_segments: &[&[u8]]) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        for seg in extra_segments {
            out.extend_from_slice(seg);
        }
        // Minimal SOF0: 8-bit, h=1500, w=1903, 3 components
        out.extend_from_slice(&[
            0xFF, 0xC0, 0x00, 0x11, 0x08, 0x05, 0xDC, 0x07, 0x6F, 0x03, 1, 0x22, 0, 2, 0x11, 1, 3,
            0x11, 1,
        ]);
        out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02, 0xFF, 0xD9]);
        out
    }

    fn app_seg(marker: u8, payload: &[u8]) -> Vec<u8> {
        let len = (payload.len() + 2) as u16;
        let mut s = vec![0xFF, marker];
        s.extend_from_slice(&len.to_be_bytes());
        s.extend_from_slice(payload);
        s
    }

    #[test]
    fn peek_accepts_photoshop_empty_exif_xmp_and_adobe_ycbcr() {
        let empty_exif = app_seg(
            0xE1,
            b"Exif\0\0II*\x00\x08\x00\x00\x00\x00\x00\x00\x00\x00\x00",
        );
        let xmp = app_seg(0xE1, b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta/>");
        let adobe_ycbcr = app_seg(0xEE, b"Adobe\x00d\x00\x00\x00\x00\x01");
        let jpg = synthetic_jpeg(&[&empty_exif, &xmp, &adobe_ycbcr]);
        assert_eq!(peek_simple_jpeg_no_exif(&jpg), Some((1903, 1500, 3)));
    }

    #[test]
    fn peek_respects_exif_orientation_and_rejects_rotated_or_adobe_rgb() {
        // Orientation == 1 (LE) -> accepted
        let mut exif_ok = b"Exif\0\0II*\x00\x08\x00\x00\x00\x01\x00".to_vec();
        exif_ok.extend_from_slice(&[0x12, 0x01, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 1, 0, 0, 0]);
        assert_eq!(
            peek_simple_jpeg_no_exif(&synthetic_jpeg(&[&app_seg(0xE1, &exif_ok)])),
            Some((1903, 1500, 3))
        );
        // Orientation == 6 (90° CW, BE) -> rejected (must use ImageReader rotation)
        let mut exif_rot = b"Exif\0\0MM\x00*\x00\x00\x00\x08\x00\x01".to_vec();
        exif_rot.extend_from_slice(&[0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0, 6, 0, 0]);
        assert_eq!(
            peek_simple_jpeg_no_exif(&synthetic_jpeg(&[&app_seg(0xE1, &exif_rot)])),
            None
        );
        // Adobe transform == 0 (RGB) -> rejected
        let adobe_rgb = app_seg(0xEE, b"Adobe\x00d\x00\x00\x00\x00\x00");
        assert_eq!(
            peek_simple_jpeg_no_exif(&synthetic_jpeg(&[&adobe_rgb])),
            None
        );
    }
}
