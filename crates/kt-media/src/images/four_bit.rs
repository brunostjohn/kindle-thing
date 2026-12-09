//! 4-bit E-Ink-native lossless Grayscale PNG encoder (`color_type=0, bit_depth=4`, 16 exact
//! Carta reflectance levels: `0, 17, 34, ..., 255`) with deterministic 32×32 toroidal
//! void-and-cluster blue-noise dithering applied ONLY on smooth gradients.
//!
//! Eliminates 100% of JPEG 8×8 mosquito ringing around manga speech-bubble lettering while
//! keeping shading silky smooth with zero checkerboard artifacts.

use super::one_bit::encode_packed_gray_png;
use anyhow::Result;
use image::RgbImage;
use std::sync::OnceLock;

const BN_SIZE: usize = 32;
const BN_MASK: usize = BN_SIZE - 1;
const BN_LEN: usize = BN_SIZE * BN_SIZE;

/// Generate a deterministic 32×32 toroidal void-and-cluster blue-noise threshold matrix once
/// (< 1 ms startup cost, cached forever). Returns values uniformly spanning `0..=255`.
pub(super) fn blue_noise_32x32() -> &'static [u8; BN_LEN] {
    static MATRIX: OnceLock<[u8; BN_LEN]> = OnceLock::new();
    MATRIX.get_or_init(|| {
        // Precompute toroidal Gaussian energy kernel (sigma = 1.5 px).
        let mut kernel = [0.0f32; BN_LEN];
        let inv_2s2 = -1.0 / (2.0 * 1.5 * 1.5);
        for dy in 0..BN_SIZE {
            let wy = dy.min(BN_SIZE - dy) as f32;
            for dx in 0..BN_SIZE {
                let wx = dx.min(BN_SIZE - dx) as f32;
                kernel[dy * BN_SIZE + dx] = ((wx * wx + wy * wy) * inv_2s2).exp();
            }
        }

        let mut used = [false; BN_LEN];
        let mut energy = [0.0f32; BN_LEN];
        let mut ranks = [0u16; BN_LEN];

        let mut place =
            |idx: usize, rank: u16, used: &mut [bool; BN_LEN], energy: &mut [f32; BN_LEN]| {
                used[idx] = true;
                ranks[idx] = rank;
                let py = idx / BN_SIZE;
                let px = idx % BN_SIZE;
                for y in 0..BN_SIZE {
                    let dy = (y + BN_SIZE - py) & BN_MASK;
                    let krow = &kernel[dy * BN_SIZE..(dy + 1) * BN_SIZE];
                    let erow = &mut energy[y * BN_SIZE..(y + 1) * BN_SIZE];
                    for (x, slot) in erow.iter_mut().enumerate() {
                        let dx = (x + BN_SIZE - px) & BN_MASK;
                        *slot += krow[dx];
                    }
                }
            };

        // Deterministic initial seed
        place(0, 0, &mut used, &mut energy);

        // Iteratively fill the largest void (minimum energy) with deterministic tie-breaking.
        for rank in 1..BN_LEN as u16 {
            let mut best_idx = 0usize;
            let mut best_e = f32::INFINITY;
            let mut best_tie = u32::MAX;
            for idx in 0..BN_LEN {
                if used[idx] {
                    continue;
                }
                let e = energy[idx];
                // Deterministic spatial hash tie-breaker prevents directional streaks on early ranks.
                let tie = ((idx as u32).wrapping_mul(0x9E37_79B1))
                    ^ (u32::from(rank).wrapping_mul(0x85EB_CA6B));
                if e < best_e - 1e-6 || ((e - best_e).abs() <= 1e-6 && tie < best_tie) {
                    best_e = e;
                    best_idx = idx;
                    best_tie = tie;
                }
            }
            place(best_idx, rank, &mut used, &mut energy);
        }

        let mut out = [0u8; BN_LEN];
        for (dst, &r) in out.iter_mut().zip(ranks.iter()) {
            *dst = ((u32::from(r) * 255 + ((BN_LEN as u32 - 1) / 2)) / (BN_LEN as u32 - 1)) as u8;
        }
        out
    })
}

/// Quantize a single pixel at `(x, y)` to a 4-bit E-Ink Carta level (`0..=15`), applying
/// blue-noise dithering ONLY on true multi-pixel shading ramps (`grad1 <= 24 && wide_grad >= 3`)
/// so pure ink, pure paper, sharp lettering, AND flat uniform gray fills stay artifact-free &
/// compress at maximum LZ77 density.
#[inline]
fn quantize_4bit_pixel(
    v: u8,
    n1: [u8; 4],
    n4: [u8; 4],
    x: usize,
    y: usize,
    bn: &[u8; BN_LEN],
) -> u8 {
    crate::simd::scalar::quantize_4bit_px_scalar(
        v,
        n1[0],
        n1[1],
        n1[2],
        n1[3],
        n4[0],
        n4[1],
        n4[2],
        n4[3],
        bn[(y & BN_MASK) * BN_SIZE + (x & BN_MASK)],
    )
}

/// Encode 8-bit grayscale `luma` into a lossless 4-bit Grayscale PNG (`color_type=0, bit_depth=4`)
/// with exact 16-level E-Ink Carta palette and gradient-smart blue-noise dithering.
pub fn encode_4bit_eink_png(luma: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w.div_ceil(2);
    let mut packed = vec![0u8; row_bytes * h];
    let bn = blue_noise_32x32();

    for y in 0..h {
        let row = &luma[y * w..(y + 1) * w];
        let row_up = &luma[y.saturating_sub(1) * w..(y.saturating_sub(1) + 1) * w];
        let row_dn = &luma[(y + 1).min(h - 1) * w..((y + 1).min(h - 1) + 1) * w];
        let y_u4 = y.saturating_sub(4);
        let y_d4 = (y + 4).min(h - 1);
        let row_up4 = &luma[y_u4 * w..(y_u4 + 1) * w];
        let row_dn4 = &luma[y_d4 * w..(y_d4 + 1) * w];
        let dst = &mut packed[y * row_bytes..(y + 1) * row_bytes];
        let bn_off = (y & BN_MASK) * BN_SIZE;
        let bn_row: &[u8; BN_SIZE] = bn[bn_off..bn_off + BN_SIZE].try_into().unwrap();
        crate::simd::quantize_4bit_row_simd(row, row_up, row_dn, row_up4, row_dn4, bn_row, dst);
    }
    encode_packed_gray_png(width, height, 4, &packed, row_bytes)
}

/// Encode 8-bit grayscale `luma` into a crisp 2-bit anti-aliased Grayscale PNG
/// (`color_type=0, bit_depth=2`, 4 exact Carta levels `0, 85, 170, 255`, 4 pixels/byte).
/// Ideal for clean line art, title pages, and dialogue-heavy pages (keeps anti-aliased Latin,
/// kanji, and furigana razor-sharp at ~50% the size of 4-bit PNG and zero JPEG ringing!).
pub fn encode_2bit_eink_png(luma: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w.div_ceil(4);
    let mut packed = vec![0u8; row_bytes * h];
    for y in 0..h {
        let row = &luma[y * w..(y + 1) * w];
        let dst = &mut packed[y * row_bytes..(y + 1) * row_bytes];
        crate::simd::quantize_2bit_row_simd(row, dst);
    }
    encode_packed_gray_png(width, height, 2, &packed, row_bytes)
}

/// Apply the exact same 4-bit E-Ink Carta quantization + gradient-smart blue-noise dithering
/// in-place onto an already-grayscale `RgbImage` (used by Comic Preview).
pub fn dither_4bit_eink_rgb_in_place(rgb: &mut RgbImage) {
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    if w == 0 || h == 0 {
        return;
    }
    let bn = blue_noise_32x32();
    let src: Vec<u8> = rgb
        .as_raw()
        .as_chunks::<3>()
        .0
        .iter()
        .map(|p| p[0])
        .collect();
    let raw = rgb.as_mut();
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        let row_up = &src[y.saturating_sub(1) * w..(y.saturating_sub(1) + 1) * w];
        let row_dn = &src[(y + 1).min(h - 1) * w..((y + 1).min(h - 1) + 1) * w];
        let row_up4 = &src[y.saturating_sub(4) * w..(y.saturating_sub(4) + 1) * w];
        let row_dn4 = &src[(y + 4).min(h - 1) * w..((y + 4).min(h - 1) + 1) * w];
        let dst_row = &mut raw[y * w * 3..(y + 1) * w * 3];
        for x in 0..w {
            let v = row[x];
            let n1 = [
                row[x.saturating_sub(1)],
                row[(x + 1).min(w - 1)],
                row_up[x],
                row_dn[x],
            ];
            let n4 = [
                row[x.saturating_sub(4)],
                row[(x + 4).min(w - 1)],
                row_up4[x],
                row_dn4[x],
            ];
            let q = quantize_4bit_pixel(v, n1, n4, x, y, bn);
            let out = q * 17;
            dst_row[x * 3] = out;
            dst_row[x * 3 + 1] = out;
            dst_row[x * 3 + 2] = out;
        }
    }
}
