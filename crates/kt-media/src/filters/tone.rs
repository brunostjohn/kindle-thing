//! Unsharp-mask sharpening and gamma / black-level adjustment for comic pages.

use image::{GrayImage, RgbImage};
use kt_core::settings::{MAX_COMIC_GAMMA_PCT, MIN_COMIC_GAMMA_PCT};

fn build_gamma_lut(gamma_pct: u16) -> [u8; 256] {
    let clamped = gamma_pct.clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT);
    let exp = 100.0f32 / (clamped as f32);
    let mut lut = [0u8; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let norm = (i as f32) / 255.0;
        *slot = (norm.powf(exp) * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    lut[0] = 0;
    lut[255] = 255;
    lut
}

/// Apply gamma / black-level adjustment to an RGB comic page via a 256-entry LUT.
/// Values below `100` deepen blacks and midtones (`pow(100 / gamma_pct)`); values above `100`
/// brighten midtones. `100` is an exact no-op.
pub fn apply_gamma_rgb(rgb: &mut RgbImage, gamma_pct: u16) {
    if gamma_pct == 100 {
        return;
    }
    let lut = build_gamma_lut(gamma_pct);
    for byte in rgb.as_flat_samples_mut().samples {
        *byte = lut[*byte as usize];
    }
}

/// Apply gamma / black-level adjustment to an 8-bit grayscale comic page via a 256-entry LUT.
/// `100` is an exact no-op.
pub fn apply_gamma_luma(luma: &mut GrayImage, gamma_pct: u16) {
    if gamma_pct == 100 {
        return;
    }
    let lut = build_gamma_lut(gamma_pct);
    for byte in luma.as_flat_samples_mut().samples {
        *byte = lut[*byte as usize];
    }
}

/// Horizontal 3-tap `[1, 2, 1]` sum across `CH` interleaved channels (stored unscaled in `u16`
/// so the subsequent vertical pass performs a single `/ 16` rounding with zero double-quantization).
#[inline]
fn blur_horiz_row<const CH: usize>(src: &[u8], dst: &mut [u16]) {
    let len = src.len();
    debug_assert_eq!(len, dst.len());
    debug_assert!(len >= CH * 3);

    for ((d, &s0), &s1) in dst[..CH].iter_mut().zip(&src[..CH]).zip(&src[CH..2 * CH]) {
        *d = (s0 as u16) * 3 + s1 as u16;
    }

    let left = &src[..len - 2 * CH];
    let mid = &src[CH..len - CH];
    let right = &src[2 * CH..len];
    let out = &mut dst[CH..len - CH];
    for (((d, &l), &m), &r) in out
        .iter_mut()
        .zip(left.iter())
        .zip(mid.iter())
        .zip(right.iter())
    {
        *d = l as u16 + (m as u16) * 2 + r as u16;
    }

    let base = len - CH;
    for ((d, &s0), &s1) in dst[base..]
        .iter_mut()
        .zip(&src[base - CH..base])
        .zip(&src[base..])
    {
        *d = s0 as u16 + (s1 as u16) * 3;
    }
}

fn sharpen_raw<const CH: usize>(raw: &mut [u8], w: usize, h: usize, amount: f32) {
    if !amount.is_finite() || amount <= 0.001 || w < 3 || h < 3 {
        return;
    }
    let Some(stride) = w.checked_mul(CH) else {
        return;
    };
    if stride.checked_mul(h) != Some(raw.len()) {
        return;
    }

    let amount_q12 = (amount.clamp(0.0, 64.0) * 4096.0).round() as i32;

    let mut r_prev = vec![0u16; stride];
    let mut r_curr = vec![0u16; stride];
    let mut r_next = vec![0u16; stride];

    blur_horiz_row::<CH>(&raw[..stride], &mut r_curr);
    r_prev.copy_from_slice(&r_curr);
    blur_horiz_row::<CH>(&raw[stride..stride * 2], &mut r_next);

    for y in 0..h {
        let row = &mut raw[y * stride..(y + 1) * stride];
        for (((dst, &up), &mid), &dn) in row
            .iter_mut()
            .zip(r_prev.iter())
            .zip(r_curr.iter())
            .zip(r_next.iter())
        {
            let blur = ((up as u32 + (mid as u32) * 2 + dn as u32 + 8) >> 4) as i32;
            let orig = *dst as i32;
            let diff = orig - blur;
            let mask = -i32::from(diff.abs() >= 2);
            let adj = ((diff * amount_q12 + 2048) >> 12) & mask;
            *dst = (orig + adj).clamp(0, 255) as u8;
        }
        if y + 1 < h {
            std::mem::swap(&mut r_prev, &mut r_curr);
            std::mem::swap(&mut r_curr, &mut r_next);
            if y + 2 < h {
                let next_src = &raw[(y + 2) * stride..(y + 3) * stride];
                blur_horiz_row::<CH>(next_src, &mut r_next);
            } else {
                r_next.copy_from_slice(&r_curr);
            }
        }
    }
}

/// Fast separable 3-tap Gaussian unsharp-mask sharpening for RGB comic pages.
/// Uses a `|orig - blur| >= 2` edge threshold so flat screentones do not accumulate noise.
pub fn sharpen_rgb(rgb: &mut RgbImage, amount: f32) {
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    sharpen_raw::<3>(rgb.as_mut(), w, h, amount);
}

/// Fast separable 3-tap Gaussian unsharp-mask sharpening for 8-bit grayscale comic pages.
/// Uses a `|orig - blur| >= 2` edge threshold so flat screentones do not accumulate noise.
pub fn sharpen_luma(luma: &mut GrayImage, amount: f32) {
    let (w, h) = (luma.width() as usize, luma.height() as usize);
    sharpen_raw::<1>(luma.as_mut(), w, h, amount);
}
