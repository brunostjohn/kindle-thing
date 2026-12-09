use image::{DynamicImage, RgbImage};

fn blend_rgba8_to_rgb(rgba_raw: &[u8], w: u32, h: u32) -> RgbImage {
    let mut out = RgbImage::new(w, h);
    let dst_raw: &mut [u8] = out.as_mut();
    for (dst, src) in dst_raw
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .zip(rgba_raw.as_chunks::<4>().0.iter())
    {
        let [r, g, b, a] = *src;
        if a == 255 {
            dst[0] = r;
            dst[1] = g;
            dst[2] = b;
        } else if a == 0 {
            dst[0] = 255;
            dst[1] = 255;
            dst[2] = 255;
        } else {
            let a32 = a as u32;
            let inv = 255 - a32;
            let tr = r as u32 * a32 + 255 * inv + 128;
            let tg = g as u32 * a32 + 255 * inv + 128;
            let tb = b as u32 * a32 + 255 * inv + 128;
            dst[0] = ((tr + (tr >> 8)) >> 8) as u8;
            dst[1] = ((tg + (tg >> 8)) >> 8) as u8;
            dst[2] = ((tb + (tb >> 8)) >> 8) as u8;
        }
    }
    out
}

/// Compact RGBA8 -> opaque RGB8 over white **in place** inside `rgba`'s existing allocation.
fn blend_rgba8_in_place_to_rgb(rgba: image::RgbaImage) -> RgbImage {
    let (w, h) = rgba.dimensions();
    let mut buf = rgba.into_raw();
    let pixels = (w as usize) * (h as usize);
    let mut dst_i = 0usize;
    let mut src_i = 0usize;
    for _ in 0..pixels {
        let r = buf[src_i];
        let g = buf[src_i + 1];
        let b = buf[src_i + 2];
        let a = buf[src_i + 3];
        if a == 255 {
            buf[dst_i] = r;
            buf[dst_i + 1] = g;
            buf[dst_i + 2] = b;
        } else if a == 0 {
            buf[dst_i] = 255;
            buf[dst_i + 1] = 255;
            buf[dst_i + 2] = 255;
        } else {
            let a32 = a as u32;
            let inv = 255 - a32;
            let tr = r as u32 * a32 + 255 * inv + 128;
            let tg = g as u32 * a32 + 255 * inv + 128;
            let tb = b as u32 * a32 + 255 * inv + 128;
            buf[dst_i] = ((tr + (tr >> 8)) >> 8) as u8;
            buf[dst_i + 1] = ((tg + (tg >> 8)) >> 8) as u8;
            buf[dst_i + 2] = ((tb + (tb >> 8)) >> 8) as u8;
        }
        src_i += 4;
        dst_i += 3;
    }
    buf.truncate(pixels * 3);
    RgbImage::from_raw(w, h, buf).expect("compacted RGBA->RGB buffer size matches dimensions")
}

/// Consume a `DynamicImage` into an opaque `RgbImage` without cloning when it is already `Rgb8`,
/// and compacting `Rgba8` in place with zero extra multi-megabyte allocations.
pub fn into_flatten_to_rgb(img: DynamicImage) -> RgbImage {
    match img {
        DynamicImage::ImageRgb8(rgb) => rgb,
        DynamicImage::ImageRgba8(rgba) => blend_rgba8_in_place_to_rgb(rgba),
        other if other.color().has_alpha() => blend_rgba8_in_place_to_rgb(other.into_rgba8()),
        other => other.into_rgb8(),
    }
}

pub fn flatten_to_rgb(img: &DynamicImage) -> RgbImage {
    if let Some(rgba) = img.as_rgba8() {
        let (w, h) = rgba.dimensions();
        blend_rgba8_to_rgb(rgba.as_raw(), w, h)
    } else if img.color().has_alpha() {
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        blend_rgba8_to_rgb(rgba.as_raw(), w, h)
    } else {
        img.to_rgb8()
    }
}

/// 8-byte SWAR search for `0xFF` in a JPEG bitstream (8 bytes per iteration, zero `unsafe`).
#[inline]
fn find_0xff(haystack: &[u8]) -> Option<usize> {
    let (chunks, rem) = haystack.as_chunks::<8>();
    for (ci, chunk) in chunks.iter().enumerate() {
        let word = u64::from_ne_bytes(*chunk);
        let inv = !word;
        // High bit of each byte is set iff that byte in `inv` was `0x00` (i.e. `word` byte == `0xFF`).
        let mask = inv.wrapping_sub(0x0101_0101_0101_0101) & !inv & 0x8080_8080_8080_8080;
        if mask != 0 {
            #[cfg(target_endian = "little")]
            let lane = (mask.trailing_zeros() >> 3) as usize;
            #[cfg(target_endian = "big")]
            let lane = (mask.leading_zeros() >> 3) as usize;
            return Some(ci * 8 + lane);
        }
    }
    let base = chunks.len() * 8;
    rem.iter().position(|&b| b == 0xFF).map(|i| base + i)
}

/// Returns `true` only if `data` is a complete, Kindle-safe 8-bit 1- or 3-component SOF0
/// baseline DCT JPEG with valid `SOS` and `EOI` markers and no restart markers (`DRI`/`RST0..7`),
/// progressive scans, CMYK channels, or 12-bit depth.
pub fn is_baseline_jpeg(data: &[u8]) -> bool {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return false;
    }
    let mut saw_sof0 = false;
    let mut saw_sos = false;
    let mut saw_eoi = false;
    let mut i = 2usize;
    while i < data.len() {
        if data[i] != 0xFF {
            return false;
        }
        while i < data.len() && data[i] == 0xFF {
            i += 1;
        }
        if i >= data.len() {
            return false;
        }
        let marker = data[i];
        i += 1;
        if marker == 0xD9 {
            saw_eoi = true;
            break;
        }
        if matches!(marker, 0xD0..=0xD7) {
            return false;
        }
        if marker == 0xD8 || marker == 0x01 {
            continue;
        }
        if marker == 0xC0 {
            // SOF0 header: [len_hi, len_lo, precision, height_hi, height_lo, width_hi, width_lo, num_components, ...]
            if i + 8 > data.len() {
                return false;
            }
            let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
            let precision = data[i + 2];
            let components = data[i + 7];
            if seg_len < 8
                || i + seg_len > data.len()
                || precision != 8
                || !matches!(components, 1 | 3)
            {
                return false;
            }
            saw_sof0 = true;
            i += seg_len;
            continue;
        }
        if matches!(marker, 0xC1..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            return false; // Progressive / arithmetic / lossless
        }
        if marker == 0xDD {
            // Define Restart Interval (DRI) => restart markers present in scan; re-encode cleanly
            return false;
        }
        if i + 2 > data.len() {
            return false;
        }
        let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > data.len() {
            return false;
        }
        i += seg_len;

        if marker == 0xDA {
            // Start of Scan: skip entropy-coded data using fast SWAR search.
            saw_sos = true;
            let mut found_next_marker = false;
            while i < data.len() {
                let Some(rel) = find_0xff(&data[i..]) else {
                    return false;
                };
                let marker_ff = i + rel;
                i = marker_ff;
                while i < data.len() && data[i] == 0xFF {
                    i += 1;
                }
                if i >= data.len() {
                    return false;
                }
                let b = data[i];
                if b == 0x00 {
                    // Byte-stuffed 0xFF inside entropy stream
                    i += 1;
                    continue;
                }
                if (0xD0..=0xD7).contains(&b) {
                    // Restart marker inside entropy-coded scan
                    return false;
                }
                // Rewind to the marker prefix so the outer loop handles EOI / next marker
                i = marker_ff;
                found_next_marker = true;
                break;
            }
            if !found_next_marker {
                return false;
            }
        }
    }
    saw_sof0 && saw_sos && saw_eoi
}

/// Returns `true` if a JPEG stream contains a `DRI` marker or restart markers (`RST0..7`)
/// inside its entropy-coded scan data (ignoring APP/EXIF/ICC metadata segments).
pub fn jpeg_scan_has_restart_marker(data: &[u8]) -> bool {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return false;
    }
    let mut i = 2usize;
    while i < data.len() {
        let Some(rel) = data[i..].iter().position(|&b| b == 0xFF) else {
            break;
        };
        i += rel;
        while i < data.len() && data[i] == 0xFF {
            i += 1;
        }
        if i >= data.len() {
            break;
        }
        let marker = data[i];
        i += 1;
        if marker == 0xD9 {
            break;
        }
        if marker == 0xDD || (0xD0..=0xD7).contains(&marker) {
            return true;
        }
        if marker == 0xD8 || marker == 0x01 {
            continue;
        }
        if i + 2 > data.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > data.len() {
            break;
        }
        i += seg_len;
        if marker == 0xDA {
            while i < data.len() {
                let Some(rel) = find_0xff(&data[i..]) else {
                    return false;
                };
                let marker_ff = i + rel;
                i = marker_ff;
                while i < data.len() && data[i] == 0xFF {
                    i += 1;
                }
                if i >= data.len() {
                    return false;
                }
                let b = data[i];
                if b == 0x00 {
                    i += 1;
                    continue;
                }
                if (0xD0..=0xD7).contains(&b) {
                    return true;
                }
                i = marker_ff;
                break;
            }
        }
    }
    false
}
