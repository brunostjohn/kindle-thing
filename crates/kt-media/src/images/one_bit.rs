use anyhow::Result;
use image::RgbImage;

// ============================================================================
// Compact 1-Bit B&W / 4-Bit Grayscale PNG Encoders (for Pure B&W Manga Pages)
// ============================================================================

pub(super) fn encode_packed_gray_png(
    width: u32,
    height: u32,
    bit_depth: u8,
    packed_rows: &[u8],
    row_bytes: usize,
) -> Result<Vec<u8>> {
    super::png_enc::encode_packed_png(width, height, bit_depth, None, packed_rows, row_bytes)
}

/// Encode 8-bit grayscale `luma` into a 1-bit Grayscale PNG (`color_type=0, bit_depth=1`)
/// using Atkinson error diffusion (crisp manga line art & natural screentone shading with
/// solid black/white ink-and-paper snapping; empirically ~60–72% smaller than grayscale JPEG
/// and natively decoded by Kindle `libYJR`/`libpng` even above 1920px).
pub fn encode_1bit_atkinson_png(luma: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w.div_ceil(8);
    let mut packed = vec![0u8; row_bytes * h];
    let mut err_cur = vec![0i16; w + 4];
    let mut err_next1 = vec![0i16; w + 4];
    let mut err_next2 = vec![0i16; w + 4];

    for y in 0..h {
        let src = &luma[y * w..(y + 1) * w];
        let dst = &mut packed[y * row_bytes..(y + 1) * row_bytes];
        for x in 0..w {
            let orig = i16::from(src[x]);
            let val = (orig + err_cur[x + 1]).clamp(0, 255);
            // Snap pure ink/paper to prevent stray speckle in clean white gutters.
            let is_white = if orig <= 16 {
                false
            } else if orig >= 239 {
                true
            } else {
                val >= 128
            };
            if is_white {
                dst[x >> 3] |= 1u8 << (7 - (x & 7));
            }
            let quant = if is_white { 255i16 } else { 0i16 };
            let err = (val - quant) / 8; // Atkinson diffuses 6/8 of the error (crisp blacks/whites)
            if err != 0 {
                err_cur[x + 2] += err;
                err_cur[x + 3] += err;
                err_next1[x] += err;
                err_next1[x + 1] += err;
                err_next1[x + 2] += err;
                err_next2[x + 1] += err;
            }
        }
        std::mem::swap(&mut err_cur, &mut err_next1);
        std::mem::swap(&mut err_next1, &mut err_next2);
        err_next2.fill(0);
    }
    encode_packed_gray_png(width, height, 1, &packed, row_bytes)
}

/// Apply the exact same 1-bit Atkinson error diffusion in-place onto an already-grayscale
/// `RgbImage` (used by Comic Preview so users see the exact Kindle 1-bit output live).
pub fn dither_1bit_atkinson_rgb_in_place(rgb: &mut RgbImage) {
    let w = rgb.width() as usize;
    let h = rgb.height() as usize;
    if w == 0 || h == 0 {
        return;
    }
    let raw: &mut [u8] = rgb.as_mut();
    let mut err_cur = vec![0i16; w + 4];
    let mut err_next1 = vec![0i16; w + 4];
    let mut err_next2 = vec![0i16; w + 4];
    for y in 0..h {
        let row = &mut raw[y * w * 3..(y + 1) * w * 3];
        for x in 0..w {
            let orig = i16::from(row[x * 3]);
            let val = (orig + err_cur[x + 1]).clamp(0, 255);
            let is_white = if orig <= 16 {
                false
            } else if orig >= 239 {
                true
            } else {
                val >= 128
            };
            let out = if is_white { 255u8 } else { 0u8 };
            row[x * 3] = out;
            row[x * 3 + 1] = out;
            row[x * 3 + 2] = out;
            let err = (val - i16::from(out)) / 8;
            if err != 0 {
                err_cur[x + 2] += err;
                err_cur[x + 3] += err;
                err_next1[x] += err;
                err_next1[x + 1] += err;
                err_next1[x + 2] += err;
                err_next2[x + 1] += err;
            }
        }
        std::mem::swap(&mut err_cur, &mut err_next1);
        std::mem::swap(&mut err_next1, &mut err_next2);
        err_next2.fill(0);
    }
}

/// Returns `true` when an already-grayscale page has enough crisp ink/paper pixels
/// (`near_bw >= 30%`) to benefit cleanly from 1-bit Atkinson manga compression, while
/// skipping continuous-tone B&W photographs or soft charcoal-wash art.
pub fn is_suitable_for_1bit_bw(luma: &[u8]) -> bool {
    if luma.is_empty() {
        return false;
    }
    let near_bw = luma.iter().filter(|&&v| v <= 32 || v >= 224).count();
    near_bw.saturating_mul(100) >= luma.len().saturating_mul(30)
}

/// Same suitability guard for an already-neutralized grayscale `RgbImage` (for Comic Preview).
pub fn is_suitable_for_1bit_bw_rgb(rgb: &RgbImage) -> bool {
    let px = rgb.as_raw().as_chunks::<3>().0;
    if px.is_empty() {
        return false;
    }
    let near_bw = px.iter().filter(|p| p[0] <= 32 || p[0] >= 224).count();
    near_bw.saturating_mul(100) >= px.len().saturating_mul(30)
}
