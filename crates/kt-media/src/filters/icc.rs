//! Zero-dependency ICC color profile extraction (JPEG `APP2`, PNG `iCCP`, WebP `ICCP`) and
//! exact matrix-TRC RGB → sRGB color conversion (Display P3, Adobe RGB, ProPhoto, Rec.2020, etc.)
//! using precomputed TRC + OETF lookup tables.

use flate2::read::ZlibDecoder;
use image::RgbImage;
use std::{io::Read as _, sync::OnceLock};

/// Maximum ICC profile payload accepted to prevent untrusted memory bombs (4 MiB).
const MAX_ICC_BYTES: usize = 4 * 1024 * 1024;

/// Bradford-adapted D50 PCS XYZ → linear sRGB (D65) matrix (CSS Color 4 / LittleCMS exact).
const XYZ_D50_TO_LINEAR_SRGB: [[f32; 3]; 3] = [
    [3.133_856, -1.616_866_7, -0.490_614_6],
    [-0.978_768_4, 1.916_141_5, 0.033_454_0],
    [0.071_945_3, -0.228_991_4, 1.405_242_7],
];

const LIN_TO_SRGB_LEN: usize = 8192;

/// Shared 8192-entry linear `[0, 1]` → sRGB `u8` OETF table (fits in 8 KiB L1 cache).
pub(crate) fn linear_to_srgb_lut() -> &'static [u8; LIN_TO_SRGB_LEN] {
    static LUT: OnceLock<[u8; LIN_TO_SRGB_LEN]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = [0u8; LIN_TO_SRGB_LEN];
        let denom = (LIN_TO_SRGB_LEN - 1) as f64;
        for (i, slot) in table.iter_mut().enumerate() {
            let lin = i as f64 / denom;
            let srgb = if lin <= 0.003_130_8 {
                lin * 12.92
            } else {
                1.055 * lin.powf(1.0 / 2.4) - 0.055
            };
            *slot = (srgb * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        table[0] = 0;
        table[LIN_TO_SRGB_LEN - 1] = 255;
        table
    })
}

/// Shared 256-entry sRGB `u8` → linear `f32` EOTF table.
pub(crate) fn srgb_u8_to_linear_lut() -> &'static [f32; 256] {
    static LUT: OnceLock<[f32; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = [0.0f32; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            let s = i as f64 / 255.0;
            let lin = if s <= 0.040_45 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            };
            *slot = lin as f32;
        }
        table[0] = 0.0;
        table[255] = 1.0;
        table
    })
}

#[inline]
pub(crate) fn linear_to_srgb_u8(lin: f32, lut: &[u8; LIN_TO_SRGB_LEN]) -> u8 {
    let idx = (lin.clamp(0.0, 1.0) * ((LIN_TO_SRGB_LEN - 1) as f32) + 0.5) as usize;
    lut[idx.min(LIN_TO_SRGB_LEN - 1)]
}

/// Parsed RGB matrix-TRC transform from source ICC space into linear sRGB.
struct IccToSrgbTransform {
    r_trc: [f32; 256],
    g_trc: [f32; 256],
    b_trc: [f32; 256],
    matrix: [[f32; 3]; 3],
}

/// Extract raw ICC profile bytes from an encoded JPEG (`APP2`), PNG (`iCCP`), or WebP (`ICCP`) buffer.
/// Returns `None` in ~O(header) time when no ICC profile is embedded.
pub fn extract_icc_profile(encoded: &[u8]) -> Option<Vec<u8>> {
    if encoded.len() < 16 {
        return None;
    }
    if encoded[0] == 0xFF && encoded[1] == 0xD8 {
        extract_jpeg_icc(encoded)
    } else if encoded.starts_with(b"\x89PNG\r\n\x1a\n") {
        extract_png_icc(encoded)
    } else if &encoded[0..4] == b"RIFF" && &encoded[8..12] == b"WEBP" {
        extract_webp_icc(encoded)
    } else {
        None
    }
}

fn extract_jpeg_icc(bytes: &[u8]) -> Option<Vec<u8>> {
    const ICC_SIG: &[u8; 12] = b"ICC_PROFILE\0";
    let mut i = 2usize;
    let mut chunks: Vec<(u8, &[u8])> = Vec::new();
    let mut expected_total: u8 = 0;

    while i + 1 < bytes.len() {
        if bytes[i] != 0xFF {
            break;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        match marker {
            0x01 | 0xD0..=0xD8 => continue,
            0xD9 | 0xDA => break,
            _ => {
                if i + 2 > bytes.len() {
                    break;
                }
                let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
                if seg_len < 2 || i + seg_len > bytes.len() {
                    break;
                }
                if marker == 0xE2 && seg_len >= 16 {
                    let payload = &bytes[i + 2..i + seg_len];
                    if payload.len() >= 14 && &payload[..12] == ICC_SIG {
                        let seq = payload[12];
                        let total = payload[13];
                        if seq >= 1 && total >= seq {
                            expected_total = total;
                            chunks.push((seq, &payload[14..]));
                        }
                    }
                }
                i += seg_len;
            }
        }
    }

    if chunks.is_empty() || expected_total == 0 {
        return None;
    }
    if chunks.len() == 1 && expected_total == 1 {
        let data = chunks[0].1;
        return (data.len() <= MAX_ICC_BYTES).then(|| data.to_vec());
    }
    chunks.sort_by_key(|(seq, _)| *seq);
    chunks.dedup_by_key(|(seq, _)| *seq);
    if chunks.len() != expected_total as usize {
        return None;
    }
    let total_len: usize = chunks.iter().map(|(_, d)| d.len()).sum();
    if total_len == 0 || total_len > MAX_ICC_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(total_len);
    for (idx, (seq, data)) in chunks.into_iter().enumerate() {
        if seq as usize != idx + 1 {
            return None;
        }
        out.extend_from_slice(data);
    }
    Some(out)
}

fn extract_png_icc(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 8usize;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().ok()?) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start.checked_add(len)?;
        if data_end + 4 > bytes.len() {
            break;
        }
        if kind == b"iCCP" {
            let chunk = &bytes[data_start..data_end];
            let nul = chunk.iter().position(|&b| b == 0)?;
            if nul + 2 > chunk.len() || chunk[nul + 1] != 0 {
                return None;
            }
            let compressed = &chunk[nul + 2..];
            let mut dec = ZlibDecoder::new(compressed);
            let mut out = Vec::new();
            let mut limited = (&mut dec).take((MAX_ICC_BYTES + 1) as u64);
            limited.read_to_end(&mut out).ok()?;
            if out.is_empty() || out.len() > MAX_ICC_BYTES {
                return None;
            }
            return Some(out);
        }
        if kind == b"IDAT" || kind == b"IEND" {
            break;
        }
        pos = data_end + 4;
    }
    None
}

fn extract_webp_icc(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let fourcc = &bytes[pos..pos + 4];
        let chunk_len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
        let data_start = pos + 8;
        let data_end = data_start.checked_add(chunk_len)?;
        if data_end > bytes.len() {
            break;
        }
        if fourcc == b"ICCP" {
            if chunk_len == 0 || chunk_len > MAX_ICC_BYTES {
                return None;
            }
            return Some(bytes[data_start..data_end].to_vec());
        }
        pos = data_end + (chunk_len & 1);
    }
    None
}

fn read_be_u32(data: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(off..off + 4)?.try_into().ok()?))
}

fn read_be_i32(data: &[u8], off: usize) -> Option<i32> {
    Some(i32::from_be_bytes(data.get(off..off + 4)?.try_into().ok()?))
}

fn read_s15fixed16(data: &[u8], off: usize) -> Option<f32> {
    Some(read_be_i32(data, off)? as f32 / 65536.0)
}

fn parse_xyz_tag(tag_bytes: &[u8]) -> Option<[f32; 3]> {
    if tag_bytes.len() < 20 || &tag_bytes[0..4] != b"XYZ " {
        return None;
    }
    Some([
        read_s15fixed16(tag_bytes, 8)?,
        read_s15fixed16(tag_bytes, 12)?,
        read_s15fixed16(tag_bytes, 16)?,
    ])
}

fn parse_trc_tag(tag_bytes: &[u8]) -> Option<[f32; 256]> {
    if tag_bytes.len() < 12 {
        return None;
    }
    let sig = &tag_bytes[0..4];
    let mut lut = [0.0f32; 256];
    if sig == b"curv" {
        let count = read_be_u32(tag_bytes, 8)? as usize;
        if count == 0 {
            for (i, slot) in lut.iter_mut().enumerate() {
                *slot = i as f32 / 255.0;
            }
            return Some(lut);
        }
        if count == 1 {
            let raw = u16::from_be_bytes(tag_bytes.get(12..14)?.try_into().ok()?);
            let gamma = f64::from(raw) / 256.0;
            if !(0.2..=8.0).contains(&gamma) {
                return None;
            }
            for (i, slot) in lut.iter_mut().enumerate() {
                *slot = (i as f64 / 255.0).powf(gamma) as f32;
            }
            lut[0] = 0.0;
            lut[255] = 1.0;
            return Some(lut);
        }
        let table_bytes = count.checked_mul(2)?;
        if tag_bytes.len() < 12 + table_bytes {
            return None;
        }
        let last = (count - 1) as f64;
        let sample_u16 = |idx: usize| -> f32 {
            u16::from_be_bytes([tag_bytes[12 + idx * 2], tag_bytes[13 + idx * 2]]) as f32 / 65535.0
        };
        for (i, slot) in lut.iter_mut().enumerate() {
            let pos = (i as f64 / 255.0) * last;
            let idx0 = (pos.floor() as usize).min(count - 1);
            let idx1 = (idx0 + 1).min(count - 1);
            let (v0, v1) = (sample_u16(idx0), sample_u16(idx1));
            *slot = (v0 + (v1 - v0) * (pos - idx0 as f64) as f32).clamp(0.0, 1.0);
        }
        lut[0] = 0.0;
        lut[255] = 1.0;
        return Some(lut);
    }

    if sig == b"para" {
        let func_type = u16::from_be_bytes(tag_bytes.get(8..10)?.try_into().ok()?);
        if func_type > 4 {
            return None;
        }
        let g = read_s15fixed16(tag_bytes, 12)? as f64;
        if !(0.2..=8.0).contains(&g) {
            return None;
        }
        let rd = |min_ty: u16, off: usize, default: f64| -> Option<f64> {
            if func_type >= min_ty {
                Some(read_s15fixed16(tag_bytes, off)? as f64)
            } else {
                Some(default)
            }
        };
        let (a, b, c) = (rd(1, 16, 1.0)?, rd(1, 20, 0.0)?, rd(2, 24, 0.0)?);
        let (d, e, f) = (rd(3, 28, 0.0)?, rd(4, 32, 0.0)?, rd(4, 36, 0.0)?);
        for (i, slot) in lut.iter_mut().enumerate() {
            let x = i as f64 / 255.0;
            let y = match func_type {
                0 => x.powf(g),
                1 | 2 => {
                    let base = if a != 0.0 && x >= -b / a {
                        (a * x + b).max(0.0).powf(g)
                    } else {
                        0.0
                    };
                    if func_type == 2 { base + c } else { base }
                }
                3 => {
                    if x >= d {
                        (a * x + b).max(0.0).powf(g)
                    } else {
                        c * x
                    }
                }
                _ => {
                    if x >= d {
                        (a * x + b).max(0.0).powf(g) + e
                    } else {
                        c * x + f
                    }
                }
            };
            *slot = y.clamp(0.0, 1.0) as f32;
        }
        lut[0] = 0.0;
        lut[255] = 1.0;
        return Some(lut);
    }

    None
}

fn mat3_mul(a: [[f32; 3]; 3], b: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    let mut out = [[0.0f32; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    out
}

fn parse_rgb_icc_to_srgb(icc: &[u8]) -> Option<IccToSrgbTransform> {
    if icc.len() < 132 || &icc[36..40] != b"acsp" {
        return None;
    }
    // Only convert RGB color spaces (color space signature at bytes 16..20).
    if &icc[16..20] != b"RGB " {
        return None;
    }
    let tag_count = read_be_u32(icc, 128)? as usize;
    if tag_count == 0 || tag_count > 256 || icc.len() < 132 + tag_count * 12 {
        return None;
    }

    let (mut r_xyz, mut g_xyz, mut b_xyz) = (None, None, None);
    let (mut r_trc, mut g_trc, mut b_trc) = (None, None, None);

    for t in 0..tag_count {
        let base = 132 + t * 12;
        let sig = &icc[base..base + 4];
        let off = read_be_u32(icc, base + 4)? as usize;
        let sz = read_be_u32(icc, base + 8)? as usize;
        let end = off.checked_add(sz)?;
        if end > icc.len() {
            continue;
        }
        let slice = &icc[off..end];
        match sig {
            b"rXYZ" => r_xyz = parse_xyz_tag(slice),
            b"gXYZ" => g_xyz = parse_xyz_tag(slice),
            b"bXYZ" => b_xyz = parse_xyz_tag(slice),
            b"rTRC" => r_trc = parse_trc_tag(slice),
            b"gTRC" => g_trc = parse_trc_tag(slice),
            b"bTRC" => b_trc = parse_trc_tag(slice),
            _ => {}
        }
    }

    let (rx, gx, bx) = (r_xyz?, g_xyz?, b_xyz?);
    let (rt, gt, bt) = (r_trc?, g_trc?, b_trc?);

    // Sanity check primaries sum close to D50 white [0.9642, 1.0, 0.8249]
    let sum_y = rx[1] + gx[1] + bx[1];
    if !(0.85..=1.15).contains(&sum_y) {
        return None;
    }

    let src_to_d50 = [
        [rx[0], gx[0], bx[0]],
        [rx[1], gx[1], bx[1]],
        [rx[2], gx[2], bx[2]],
    ];
    let matrix = mat3_mul(XYZ_D50_TO_LINEAR_SRGB, src_to_d50);

    // Fast identity check: skip conversion cleanly if profile is already standard sRGB.
    let srgb_ref = srgb_u8_to_linear_lut();
    let mut max_mat_err = 0.0f32;
    for (r, row) in matrix.iter().enumerate() {
        for (c, &v) in row.iter().enumerate() {
            max_mat_err = max_mat_err.max((v - if r == c { 1.0 } else { 0.0 }).abs());
        }
    }
    let mut max_trc_err = 0.0f32;
    for i in (0..256).step_by(8) {
        let s = srgb_ref[i];
        max_trc_err = max_trc_err
            .max((rt[i] - s).abs())
            .max((gt[i] - s).abs())
            .max((bt[i] - s).abs());
    }
    if max_mat_err < 0.015 && max_trc_err < 0.015 {
        return None;
    }

    Some(IccToSrgbTransform {
        r_trc: rt,
        g_trc: gt,
        b_trc: bt,
        matrix,
    })
}

/// Convert `rgb` in-place from an embedded non-sRGB ICC profile (such as Display P3, Adobe RGB,
/// or ProPhoto RGB) found in `encoded_bytes` into standard sRGB.
///
/// Returns `true` if a wide-gamut / non-sRGB ICC profile was present and applied, or `false`
/// (in ~100ns) for untagged or already-sRGB images.
pub fn convert_icc_to_srgb_in_place(rgb: &mut RgbImage, encoded_bytes: &[u8]) -> bool {
    let Some(icc) = extract_icc_profile(encoded_bytes) else {
        return false;
    };
    apply_icc_profile_bytes_to_srgb(rgb, &icc)
}

/// Apply raw ICC profile bytes directly onto `rgb` in-place, converting to sRGB with
/// luminance-preserving soft gamut clipping for out-of-gamut wide-color primaries.
pub fn apply_icc_profile_bytes_to_srgb(rgb: &mut RgbImage, icc_bytes: &[u8]) -> bool {
    let Some(xform) = parse_rgb_icc_to_srgb(icc_bytes) else {
        return false;
    };
    let oetf = linear_to_srgb_lut();
    let [[m00, m01, m02], [m10, m11, m12], [m20, m21, m22]] = xform.matrix;

    for px in rgb.as_mut().as_chunks_mut::<3>().0 {
        let lr = xform.r_trc[px[0] as usize];
        let lg = xform.g_trc[px[1] as usize];
        let lb = xform.b_trc[px[2] as usize];

        let mut sr = m00 * lr + m01 * lg + m02 * lb;
        let mut sg = m10 * lr + m11 * lg + m12 * lb;
        let mut sb = m20 * lr + m21 * lg + m22 * lb;

        // Hue-preserving desaturation toward luminance when Display-P3 / AdobeRGB exceeds sRGB cube.
        let mn = sr.min(sg).min(sb);
        let mx = sr.max(sg).max(sb);
        if mn < 0.0 || mx > 1.0 {
            let y = (0.2126 * sr + 0.7152 * sg + 0.0722 * sb).clamp(0.0, 1.0);
            let mut t = 1.0f32;
            if mn < 0.0 && y > mn {
                t = t.min(y / (y - mn));
            }
            if mx > 1.0 && mx > y {
                t = t.min((1.0 - y) / (mx - y));
            }
            t = t.clamp(0.0, 1.0);
            sr = y + (sr - y) * t;
            sg = y + (sg - y) * t;
            sb = y + (sb - y) * t;
        }

        px[0] = linear_to_srgb_u8(sr, oetf);
        px[1] = linear_to_srgb_u8(sg, oetf);
        px[2] = linear_to_srgb_u8(sb, oetf);
    }
    true
}
