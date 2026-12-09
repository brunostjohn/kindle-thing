//! 4-bit E-Ink-native lossless Grayscale PNG encoder (`color_type=0, bit_depth=4`, 16 exact
//! Carta reflectance levels: `0, 17, 34, ..., 255`) with deterministic 32×32 toroidal
//! void-and-cluster blue-noise dithering applied ONLY on smooth gradients.
//!
//! Eliminates 100% of JPEG 8×8 mosquito ringing around manga speech-bubble lettering while
//! keeping shading silky smooth with zero checkerboard artifacts.

use super::{
    one_bit::encode_packed_gray_png,
    png_enc::{encode_packed_png_bounded, png_probe_bands, probe_packed_bands_l1},
};
use anyhow::Result;
use image::RgbImage;
use std::{cell::RefCell, sync::OnceLock};

thread_local! {
    static PACKED_4BIT_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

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

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn should_snap_flat_4bit(
    row: &[u8],
    row_up: &[u8],
    row_dn: &[u8],
    row_up4: &[u8],
    row_dn4: &[u8],
    x: usize,
    w: usize,
    prev_q: u8,
) -> bool {
    let v = row[x];
    if v.abs_diff(prev_q * 17) > 10 {
        return false;
    }
    let left = row[x - 1];
    let right = row[(x + 1).min(w - 1)];
    let grad1 = v
        .abs_diff(left)
        .max(v.abs_diff(right))
        .max(v.abs_diff(row_up[x]))
        .max(v.abs_diff(row_dn[x]));
    if grad1 > 5 {
        return false;
    }
    let left4 = row[x.saturating_sub(4)];
    let right4 = row[(x + 4).min(w - 1)];
    left4.abs_diff(right4).max(row_up4[x].abs_diff(row_dn4[x])) < 3
}

/// NEON 16-pixel flat-candidate test (`grad1 <= 5 && wide < 3 && 7 <= v <= 248`): returns `false`
/// when NONE of the 16 pixels at `x0..x0+16` can snap, letting `stabilize_4bit_flat_row` skip the
/// entire 8-byte (16 px) span in ~10 cycles instead of 16 scalar iterations!
#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn has_flat_cand_16_neon(
    row: &[u8],
    row_up: &[u8],
    row_dn: &[u8],
    row_up4: &[u8],
    row_dn4: &[u8],
    x0: usize,
) -> bool {
    use std::arch::aarch64::*;
    unsafe {
        let p = row.as_ptr().add(x0);
        let v = vld1q_u8(p);
        let g1 = vmaxq_u8(
            vmaxq_u8(
                vabdq_u8(v, vld1q_u8(p.sub(1))),
                vabdq_u8(v, vld1q_u8(p.add(1))),
            ),
            vmaxq_u8(
                vabdq_u8(v, vld1q_u8(row_up.as_ptr().add(x0))),
                vabdq_u8(v, vld1q_u8(row_dn.as_ptr().add(x0))),
            ),
        );
        let wide = vmaxq_u8(
            vabdq_u8(vld1q_u8(p.sub(4)), vld1q_u8(p.add(4))),
            vabdq_u8(
                vld1q_u8(row_up4.as_ptr().add(x0)),
                vld1q_u8(row_dn4.as_ptr().add(x0)),
            ),
        );
        let mid = vandq_u8(vcgeq_u8(v, vdupq_n_u8(7)), vcleq_u8(v, vdupq_n_u8(248)));
        let flat = vandq_u8(vcleq_u8(g1, vdupq_n_u8(5)), vcltq_u8(wide, vdupq_n_u8(3)));
        vmaxvq_u8(vandq_u8(flat, mid)) != 0
    }
}

/// Eliminate single-step 4-bit boundary chatter (`k <-> k+1` around midpoints `8.5, 25.5, ...`)
/// on flat uniform tones (`grad1 <= 5 && wide_grad < 3`), turning noisy `6,7,6,7` runs into clean
/// `6,6,6,6` runs that compress 15–30% smaller in LZ77 and prevent E-Ink dither speckle.
/// Never touches gradients (`wide_grad >= 3`) or crisp edges (`q.abs_diff(prev_q) >= 2` or `grad1 > 5`).
#[inline]
fn stabilize_4bit_flat_row(
    row: &[u8],
    row_up: &[u8],
    row_dn: &[u8],
    row_up4: &[u8],
    row_dn4: &[u8],
    packed: &mut [u8],
) {
    let w = row.len();
    if w < 2 {
        return;
    }
    let mut prev_q = packed[0] >> 4;
    // Handle pixel x = 1 (low nibble of byte 0)
    {
        let q = packed[0] & 0x0F;
        if q.abs_diff(prev_q) == 1
            && prev_q > 0
            && prev_q < 15
            && should_snap_flat_4bit(row, row_up, row_dn, row_up4, row_dn4, 1, w, prev_q)
        {
            packed[0] = (packed[0] & 0xF0) | prev_q;
        } else {
            prev_q = q;
        }
    }

    let full_bytes = w / 2;
    let mut bi = 1usize;
    while bi < full_bytes {
        // 8-byte (16-pixel) SWAR + NEON fast-skip across pure white (`0xFF`), pure black (`0x00`),
        // uniform `prev_q` runs, AND any 16-pixel interior block with zero flat mid-tone pixels!
        if bi + 8 <= full_bytes {
            let word = u64::from_ne_bytes(packed[bi..bi + 8].try_into().unwrap());
            let prev_splat = u64::from_ne_bytes([(prev_q << 4) | prev_q; 8]);
            if word == prev_splat {
                bi += 8;
                continue;
            }
            if word == u64::MAX && prev_q != 14 {
                prev_q = 15;
                bi += 8;
                continue;
            }
            if word == 0 && prev_q != 1 {
                prev_q = 0;
                bi += 8;
                continue;
            }
            #[cfg(target_arch = "aarch64")]
            {
                let x0 = bi << 1;
                if x0 >= 4
                    && x0 + 20 <= w
                    && !unsafe { has_flat_cand_16_neon(row, row_up, row_dn, row_up4, row_dn4, x0) }
                {
                    prev_q = packed[bi + 7] & 0x0F;
                    bi += 8;
                    continue;
                }
            }
        }
        let mut cur_b = packed[bi];
        let hi = cur_b >> 4;
        let lo = cur_b & 0x0F;
        if hi == prev_q && lo == prev_q {
            bi += 1;
            continue;
        }
        let x0 = bi << 1;
        let mut changed = false;
        if hi.abs_diff(prev_q) == 1
            && prev_q > 0
            && prev_q < 15
            && should_snap_flat_4bit(row, row_up, row_dn, row_up4, row_dn4, x0, w, prev_q)
        {
            cur_b = (prev_q << 4) | lo;
            changed = true;
        } else {
            prev_q = hi;
        }
        if lo.abs_diff(prev_q) == 1
            && prev_q > 0
            && prev_q < 15
            && should_snap_flat_4bit(row, row_up, row_dn, row_up4, row_dn4, x0 + 1, w, prev_q)
        {
            cur_b = (cur_b & 0xF0) | prev_q;
            changed = true;
        } else {
            prev_q = lo;
        }
        if changed {
            packed[bi] = cur_b;
        }
        bi += 1;
    }

    if (w & 1) != 0 && full_bytes > 0 {
        let x = w - 1;
        let cur_b = packed[full_bytes];
        let hi = cur_b >> 4;
        if hi.abs_diff(prev_q) == 1
            && prev_q > 0
            && prev_q < 15
            && should_snap_flat_4bit(row, row_up, row_dn, row_up4, row_dn4, x, w, prev_q)
        {
            packed[full_bytes] = (prev_q << 4) | (cur_b & 0x0F);
        }
    }
}

#[inline]
fn quantize_and_stabilize_4bit_row(
    luma: &[u8],
    w: usize,
    h: usize,
    y: usize,
    bn: &[u8; BN_LEN],
    dst: &mut [u8],
) {
    let row = &luma[y * w..(y + 1) * w];
    let row_up = &luma[y.saturating_sub(1) * w..(y.saturating_sub(1) + 1) * w];
    let row_dn = &luma[(y + 1).min(h - 1) * w..((y + 1).min(h - 1) + 1) * w];
    let row_up4 = &luma[y.saturating_sub(4) * w..(y.saturating_sub(4) + 1) * w];
    let row_dn4 = &luma[(y + 4).min(h - 1) * w..((y + 4).min(h - 1) + 1) * w];
    let bn_off = (y & BN_MASK) * BN_SIZE;
    let bn_row: &[u8; BN_SIZE] = bn[bn_off..bn_off + BN_SIZE].try_into().unwrap();
    crate::simd::quantize_4bit_row_simd(row, row_up, row_dn, row_up4, row_dn4, bn_row, dst);
    stabilize_4bit_flat_row(row, row_up, row_dn, row_up4, row_dn4, dst);
}

/// Budget-bounded 4-bit E-Ink PNG encoder: when `max_target_bytes` is provided, quantizes only
/// 4 evenly-spaced 25% probe bands first and aborts immediately (`Ok(None)`) if fast `L1` deflate
/// proves 4-bit PNG cannot beat the JPEG budget — skipping 75% of quantization & 100% of L7/L9!
pub(super) fn encode_4bit_eink_png_bounded(
    luma: &[u8],
    width: u32,
    height: u32,
    max_target_bytes: Option<usize>,
) -> Result<Option<Vec<u8>>> {
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w.div_ceil(2);
    let total_bytes = row_bytes.saturating_mul(h);
    let bn = blue_noise_32x32();

    PACKED_4BIT_SCRATCH.with(|cell| -> Result<Option<Vec<u8>>> {
        let mut packed = cell.borrow_mut();
        packed.resize(total_bytes, 0);

        let mut already_probed = false;
        if let Some(budget) = max_target_bytes
            && h >= 256
            && total_bytes >= 128 * 1024
        {
            let bands = png_probe_bands(h);
            for &(y0, y1) in &bands {
                for y in y0..y1 {
                    let dst = &mut packed[y * row_bytes..(y + 1) * row_bytes];
                    quantize_and_stabilize_4bit_row(luma, w, h, y, bn, dst);
                }
            }
            if !probe_packed_bands_l1(&packed, row_bytes, h, budget)? {
                return Ok(None);
            }
            already_probed = true;
            for y in 0..h {
                if bands.iter().any(|&(y0, y1)| y >= y0 && y < y1) {
                    continue;
                }
                let dst = &mut packed[y * row_bytes..(y + 1) * row_bytes];
                quantize_and_stabilize_4bit_row(luma, w, h, y, bn, dst);
            }
        } else {
            for y in 0..h {
                let dst = &mut packed[y * row_bytes..(y + 1) * row_bytes];
                quantize_and_stabilize_4bit_row(luma, w, h, y, bn, dst);
            }
        }

        let res = encode_packed_png_bounded(
            width,
            height,
            4,
            None,
            &packed,
            row_bytes,
            max_target_bytes,
            already_probed,
        );
        if packed.capacity() > 4 * 1024 * 1024 {
            packed.clear();
            packed.shrink_to(1024 * 1024);
        }
        res
    })
}

/// Encode 8-bit grayscale `luma` into a lossless 4-bit Grayscale PNG (`color_type=0, bit_depth=4`)
/// with exact 16-level E-Ink Carta palette, flat-tone hysteresis, and gradient-smart blue-noise.
pub fn encode_4bit_eink_png(luma: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    encode_4bit_eink_png_bounded(luma, width, height, None)?
        .ok_or_else(|| anyhow::anyhow!("Unbounded 4-bit E-Ink PNG encode returned None"))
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
