//! Per-page optimal custom B&W `PLTE` palette quantizer (2-bit 4-shade & 4-bit 16-shade) using
//! fast 1D Lloyd-Max histogram clustering (< 0.03 ms per page).
//!
//! Allows pages with non-linear dominant screentone/AA grays (e.g. `[0, 140, 210, 255]`) to drop
//! cleanly from 4-bit to 2-bit `PLTE` PNG (instant ~40–50% size cut!) and lets noir / low-key
//! 4-bit pages match their exact tonal histogram without wasting unused gray steps.

use super::{
    four_bit::{blue_noise_32x32, encode_2bit_eink_png, encode_4bit_eink_png},
    one_bit::encode_1bit_atkinson_png,
    png_enc::encode_packed_png,
    smart_bw::BwSmartTier,
};
use anyhow::Result;
use kt_core::settings::SmartCompressionProfile;

#[derive(Clone, Copy, Debug)]
pub(super) struct Optimal2BitBw {
    pub(super) shades: [u8; 4],
    pub(super) thresholds: [u8; 3],
    pub(super) psnr_db: f64,
    pub(super) uncovered_permille: u32,
    pub(super) use_linear_gray: bool,
}

/// Fast 256-bin grayscale histogram (subsampled 2× on pages > 2 MP for < 0.04 ms speed).
pub(super) fn luma_histogram(luma: &[u8]) -> ([u32; 256], u64) {
    let mut hist = [0u32; 256];
    let step = if luma.len() > 2_000_000 { 2 } else { 1 };
    let mut total = 0u64;
    if step == 1 {
        for &v in luma {
            hist[v as usize] += 1;
        }
        total = luma.len() as u64;
    } else {
        for &v in luma.iter().step_by(2) {
            hist[v as usize] += 1;
            total += 1;
        }
    }
    (hist, total)
}

#[inline]
fn psnr_from_sq(sq: u64, total: u64) -> f64 {
    if sq == 0 || total == 0 {
        return 99.0;
    }
    let mse = sq as f64 / total as f64;
    10.0 * (255.0 * 255.0 / mse).log10()
}

/// Find the optimal 4-shade (2-bit) B&W palette for a page via 1D Lloyd-Max on its 256-bin
/// histogram (~5 µs!). Anchors black (`0`) and white (`255`) when present so ink & paper never
/// shift off pure black/white.
pub(super) fn find_optimal_2bit_bw_palette(hist: &[u32; 256], total: u64) -> Optimal2BitBw {
    let has_black = hist[0..=16].iter().any(|&c| c > 0);
    let has_white = hist[239..=255].iter().any(|&c| c > 0);
    let min_v = hist.iter().position(|&c| c > 0).unwrap_or(0) as u8;
    let max_v = hist.iter().rposition(|&c| c > 0).unwrap_or(255) as u8;

    let p0 = if has_black { 0 } else { min_v };
    let p3 = if has_white { 255 } else { max_v };
    let span = u16::from(p3.saturating_sub(p0));

    // Seed interior centroids `(c[1], c[2])` from the 25% & 75% CDF quantiles of the interior
    // histogram (`p0 + 16 ..= p3 - 16`) to avoid empty-cluster traps on skewed/bimodal manga tones.
    let lo_int = usize::from(p0.saturating_add(16));
    let hi_int = usize::from(p3.saturating_sub(16));
    let int_total: u64 = if lo_int <= hi_int {
        hist[lo_int..=hi_int].iter().map(|&n| u64::from(n)).sum()
    } else {
        0
    };
    let (init1, init2) = if int_total > 0 {
        let mut cdf = 0u64;
        let t25 = (int_total / 4).max(1);
        let t75 = ((int_total * 3) / 4).max(1);
        let (mut q1, mut q2) = (lo_int, hi_int);
        let mut got1 = false;
        for (v, &cnt) in hist.iter().enumerate().take(hi_int + 1).skip(lo_int) {
            cdf += u64::from(cnt);
            if !got1 && cdf >= t25 {
                q1 = v;
                got1 = true;
            }
            if cdf >= t75 {
                q2 = v;
                break;
            }
        }
        (q1 as f64, q2.max(q1) as f64)
    } else {
        (
            f64::from(p0) + f64::from(span) / 3.0,
            f64::from(p0) + 2.0 * f64::from(span) / 3.0,
        )
    };
    let mut c = [f64::from(p0), init1, init2, f64::from(p3)];

    for _ in 0..8 {
        let t0 = ((c[0] + c[1]) * 0.5).round().clamp(0.0, 255.0) as usize;
        let t1 = ((c[1] + c[2]) * 0.5).round().clamp(0.0, 255.0) as usize;
        let t2 = ((c[2] + c[3]) * 0.5).round().clamp(0.0, 255.0) as usize;
        let bounds = [0usize, t0, t1, t2, 256usize];
        for k in 1..=2 {
            let lo = bounds[k];
            let hi = bounds[k + 1].max(lo);
            let mut sum_v = 0u64;
            let mut sum_w = 0u64;
            for (v, &cnt) in hist[lo..hi].iter().enumerate() {
                let w = u64::from(cnt);
                sum_w += w;
                sum_v += w * (lo + v) as u64;
            }
            if sum_w > 0 {
                c[k] = sum_v as f64 / sum_w as f64;
            }
        }
    }

    let s1 = (c[1].round() as u8).clamp(p0, p3);
    let s2 = (c[2].round() as u8).clamp(s1, p3);
    let shades = [p0, s1, s2, p3];
    let thresholds = [
        (u16::from(shades[0]) + u16::from(shades[1])).div_ceil(2) as u8,
        (u16::from(shades[1]) + u16::from(shades[2])).div_ceil(2) as u8,
        (u16::from(shades[2]) + u16::from(shades[3])).div_ceil(2) as u8,
    ];

    let mut sq = 0u64;
    let mut uncovered = 0u64;
    for (v, &cnt) in hist.iter().enumerate() {
        if cnt == 0 {
            continue;
        }
        let vb = v as u8;
        let idx = usize::from(vb >= thresholds[0])
            + usize::from(vb >= thresholds[1])
            + usize::from(vb >= thresholds[2]);
        let d = u64::from(vb.abs_diff(shades[idx]));
        let w = u64::from(cnt);
        sq += w * d * d;
        if d > 16 {
            uncovered += w;
        }
    }

    let linear = [0u8, 85, 170, 255];
    let use_linear_gray = shades
        .iter()
        .zip(linear.iter())
        .all(|(&a, &b)| a.abs_diff(b) <= 5);

    Optimal2BitBw {
        shades,
        thresholds,
        psnr_db: psnr_from_sq(sq, total),
        uncovered_permille: ((uncovered * 1000) / total.max(1)) as u32,
        use_linear_gray,
    }
}

/// Encode 8-bit grayscale `luma` using an optimal 2-bit palette (either `color_type=0` linear
/// grayscale when close to `[0, 85, 170, 255]`, or `color_type=3` 4-entry `PLTE` PNG).
pub(super) fn encode_optimal_2bit_bw_png(
    luma: &[u8],
    width: u32,
    height: u32,
    opt: Optimal2BitBw,
) -> Result<Vec<u8>> {
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w.div_ceil(4);
    let mut packed = vec![0u8; row_bytes * h];
    let thresholds = if opt.use_linear_gray {
        [43, 128, 213]
    } else {
        opt.thresholds
    };
    for y in 0..h {
        let row = &luma[y * w..(y + 1) * w];
        let dst = &mut packed[y * row_bytes..(y + 1) * row_bytes];
        crate::simd::quantize_2bit_thresh_row_simd(row, thresholds, dst);
    }
    if opt.use_linear_gray {
        encode_packed_png(width, height, 2, None, &packed, row_bytes)
    } else {
        let pal = [
            [opt.shades[0]; 3],
            [opt.shades[1]; 3],
            [opt.shades[2]; 3],
            [opt.shades[3]; 3],
        ];
        encode_packed_png(width, height, 2, Some(&pal), &packed, row_bytes)
    }
}

/// Evaluate whether a custom 16-shade 4-bit `PLTE` beats fixed linear Carta (`0, 17, ..., 255`)
/// by at least `1.5 dB` PSNR (e.g. dark noir / pale scan); returns `Some(shades)` if so.
pub(super) fn find_optimal_4bit_bw_palette(hist: &[u32; 256], total: u64) -> Option<[u8; 16]> {
    if total == 0 {
        return None;
    }
    // Baseline linear 4-bit Carta PSNR
    let mut lin_sq = 0u64;
    for (v, &cnt) in hist.iter().enumerate() {
        if cnt == 0 {
            continue;
        }
        let q = ((v as u16 * 15 + 127) / 255) as u8;
        let d = u64::from((v as u8).abs_diff(q * 17));
        lin_sq += u64::from(cnt) * d * d;
    }
    let lin_psnr = psnr_from_sq(lin_sq, total);
    if lin_psnr >= 46.0 {
        return None;
    }

    // Initialize 16 centroids via histogram quantiles (CDF) anchored at 0 and 255 when present.
    let has_black = hist[0..=12].iter().any(|&c| c > 0);
    let has_white = hist[243..=255].iter().any(|&c| c > 0);
    let mut c = [0.0f64; 16];
    let mut cdf = 0u64;
    let mut v_idx = 0usize;
    for (k, slot) in c.iter_mut().enumerate() {
        let target = (total * k as u64) / 15;
        while v_idx < 255 && cdf + u64::from(hist[v_idx]) < target {
            cdf += u64::from(hist[v_idx]);
            v_idx += 1;
        }
        *slot = v_idx as f64;
    }
    if has_black {
        c[0] = 0.0;
    }
    if has_white {
        c[15] = 255.0;
    }

    // 8 Lloyd-Max iterations over 256 bins (~15 µs)
    for _ in 0..8 {
        let mut bounds = [0usize; 17];
        bounds[16] = 256;
        for k in 1..16 {
            bounds[k] = ((c[k - 1] + c[k]) * 0.5).round().clamp(0.0, 255.0) as usize;
        }
        let lo_k = usize::from(has_black);
        let hi_k = if has_white { 15 } else { 16 };
        for k in lo_k..hi_k {
            let lo = bounds[k];
            let hi = bounds[k + 1].max(lo);
            let mut sv = 0u64;
            let mut sw = 0u64;
            for (off, &cnt) in hist[lo..hi].iter().enumerate() {
                let w = u64::from(cnt);
                sw += w;
                sv += w * (lo + off) as u64;
            }
            if sw > 0 {
                c[k] = sv as f64 / sw as f64;
            }
        }
    }

    let mut shades = [0u8; 16];
    for (k, slot) in shades.iter_mut().enumerate() {
        *slot = c[k].round().clamp(0.0, 255.0) as u8;
    }
    shades.sort_unstable();
    if has_black {
        shades[0] = 0;
    }
    if has_white {
        shades[15] = 255;
    }

    let mut opt_sq = 0u64;
    for (v, &cnt) in hist.iter().enumerate() {
        if cnt == 0 {
            continue;
        }
        let vb = v as u8;
        let mut best_d = u8::MAX;
        for &s in &shades {
            let d = vb.abs_diff(s);
            if d < best_d {
                best_d = d;
            }
        }
        opt_sq += u64::from(cnt) * u64::from(best_d) * u64::from(best_d);
    }
    let opt_psnr = psnr_from_sq(opt_sq, total);
    if opt_psnr >= lin_psnr + 1.5 {
        Some(shades)
    } else {
        None
    }
}

/// Encode 8-bit grayscale `luma` into a custom 16-shade 4-bit `PLTE` PNG (`color_type=3,
/// bit_depth=4`) with gradient-smart blue-noise dithering on smooth shading ramps.
pub(super) fn encode_custom_4bit_bw_plte_png(
    luma: &[u8],
    width: u32,
    height: u32,
    shades: [u8; 16],
) -> Result<Vec<u8>> {
    let mut lut = [0u8; 256];
    for (v, slot) in lut.iter_mut().enumerate() {
        let vb = v as u8;
        let mut best_i = 0u8;
        let mut best_d = u8::MAX;
        for (i, &s) in shades.iter().enumerate() {
            let d = vb.abs_diff(s);
            if d < best_d {
                best_d = d;
                best_i = i as u8;
            }
        }
        *slot = best_i;
    }

    let w = width as usize;
    let h = height as usize;
    let row_bytes = w.div_ceil(2);
    let mut packed = vec![0u8; row_bytes * h];
    let bn = blue_noise_32x32();
    let avg_step = ((i16::from(shades[15]) - i16::from(shades[0])).max(15)) / 15;

    for y in 0..h {
        let row = &luma[y * w..(y + 1) * w];
        let row_up = &luma[y.saturating_sub(1) * w..(y.saturating_sub(1) + 1) * w];
        let row_dn = &luma[(y + 1).min(h - 1) * w..((y + 1).min(h - 1) + 1) * w];
        let row_up4 = &luma[y.saturating_sub(4) * w..(y.saturating_sub(4) + 1) * w];
        let row_dn4 = &luma[(y + 4).min(h - 1) * w..((y + 4).min(h - 1) + 1) * w];
        let dst = &mut packed[y * row_bytes..(y + 1) * row_bytes];
        let bn_off = (y & 31) * 32;
        for x in 0..w {
            let v = row[x];
            let lo_snap = (shades[1] / 2).min(10);
            let hi_snap = (255 - (255 - shades[14]) / 2).max(245);
            let q = if v <= lo_snap && shades[0] == 0 {
                0
            } else if v >= hi_snap && shades[15] == 255 {
                15
            } else {
                let grad1 = v
                    .abs_diff(row[x.saturating_sub(1)])
                    .max(v.abs_diff(row[(x + 1).min(w - 1)]))
                    .max(v.abs_diff(row_up[x]))
                    .max(v.abs_diff(row_dn[x]));
                let wide = row[x.saturating_sub(4)]
                    .abs_diff(row[(x + 4).min(w - 1)])
                    .max(row_up4[x].abs_diff(row_dn4[x]));
                if grad1 > 24 || wide < 3 {
                    lut[v as usize]
                } else {
                    let n = i16::from(bn[bn_off + (x & 31)]) - 128;
                    let adj = (i16::from(v) + ((n * avg_step) >> 8)).clamp(0, 255) as usize;
                    lut[adj]
                }
            };
            if (x & 1) == 0 {
                dst[x >> 1] = q << 4;
            } else {
                dst[x >> 1] |= q;
            }
        }
    }
    let mut pal = [[0u8; 3]; 16];
    for (dst, &s) in pal.iter_mut().zip(shades.iter()) {
        *dst = [s, s, s];
    }
    encode_packed_png(width, height, 4, Some(&pal), &packed, row_bytes)
}

/// Encode the optimal B&W PNG candidate for `tier`, automatically upgrading pages with non-linear
/// dominant screentone/AA grays from 4-bit to 2-bit custom `PLTE` PNG (or custom 4-bit `PLTE`
/// when it beats linear Carta by >= 1.5 dB).
pub(super) fn encode_smart_bw_png_candidate(
    luma: &[u8],
    width: u32,
    height: u32,
    tier: BwSmartTier,
    profile: SmartCompressionProfile,
) -> Result<(Vec<u8>, BwSmartTier)> {
    match tier {
        BwSmartTier::OneBit => Ok((encode_1bit_atkinson_png(luma, width, height)?, tier)),
        BwSmartTier::TwoBitAa => Ok((encode_2bit_eink_png(luma, width, height)?, tier)),
        BwSmartTier::FourBitVsJpeg => {
            let (hist, total_px) = luma_histogram(luma);
            let opt2 = find_optimal_2bit_bw_palette(&hist, total_px);
            let (min_psnr, max_uncov) = match profile {
                SmartCompressionProfile::Default => (33.2, 35),
                SmartCompressionProfile::Crisp => (35.8, 18),
                SmartCompressionProfile::Compact => (30.5, 65),
            };
            if opt2.psnr_db >= min_psnr && opt2.uncovered_permille <= max_uncov {
                Ok((
                    encode_optimal_2bit_bw_png(luma, width, height, opt2)?,
                    BwSmartTier::TwoBitAa,
                ))
            } else if let Some(shades4) = find_optimal_4bit_bw_palette(&hist, total_px) {
                Ok((
                    encode_custom_4bit_bw_plte_png(luma, width, height, shades4)?,
                    BwSmartTier::FourBitVsJpeg,
                ))
            } else {
                Ok((
                    encode_4bit_eink_png(luma, width, height)?,
                    BwSmartTier::FourBitVsJpeg,
                ))
            }
        }
    }
}
