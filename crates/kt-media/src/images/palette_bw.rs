//! Per-page optimal custom B&W `PLTE` palette quantizer (2-bit 4-shade & 4-bit 16-shade) using
//! fast 1D Lloyd-Max histogram clustering (< 0.03 ms per page).
//!
//! Allows pages with non-linear dominant screentone/AA grays (e.g. `[0, 140, 210, 255]`) to drop
//! cleanly from 4-bit to 2-bit `PLTE` PNG (instant ~40–50% size cut!) and lets noir / low-key
//! 4-bit pages match their exact tonal histogram without wasting unused gray steps.

use super::{
    four_bit::{blue_noise_32x32, encode_4bit_eink_png_bounded},
    png_enc::{
        encode_packed_png, encode_packed_png_bounded, png_probe_bands, probe_packed_bands_l1,
    },
};
use anyhow::Result;
use kt_core::settings::SmartCompressionProfile;
use std::cell::RefCell;

thread_local! {
    static CUSTOM_4BIT_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Optimal2BitBw {
    pub(super) shades: [u8; 4],
    pub(super) thresholds: [u8; 3],
    pub(super) psnr_db: f64,
    pub(super) uncovered_permille: u32,
    pub(super) use_linear_gray: bool,
}

/// Fast 4-way unrolled 256-bin grayscale histogram (eliminates store-to-load forwarding stalls on
/// white/black manga runs; subsamples 2× on pages > 2 MP). Shared by both tonal profiling and
/// Lloyd-Max palette analysis so `luma` is scanned only ONCE.
pub(super) fn luma_histogram(luma: &[u8]) -> ([u32; 256], u64) {
    let mut h0 = [0u32; 256];
    let mut h1 = [0u32; 256];
    let mut h2 = [0u32; 256];
    let mut h3 = [0u32; 256];
    let total: u64 = if luma.len() > 2_000_000 {
        let (octs, tail) = luma.as_chunks::<8>();
        for &c in octs {
            h0[c[0] as usize] += 1;
            h1[c[2] as usize] += 1;
            h2[c[4] as usize] += 1;
            h3[c[6] as usize] += 1;
        }
        let mut t_cnt = octs.len() as u64 * 4;
        for &v in tail.iter().step_by(2) {
            h0[v as usize] += 1;
            t_cnt += 1;
        }
        t_cnt
    } else {
        let (quads, tail) = luma.as_chunks::<4>();
        for &[a, b, c, d] in quads {
            h0[a as usize] += 1;
            h1[b as usize] += 1;
            h2[c as usize] += 1;
            h3[d as usize] += 1;
        }
        for &v in tail {
            h0[v as usize] += 1;
        }
        luma.len() as u64
    };
    let mut hist = [0u32; 256];
    for i in 0..256 {
        hist[i] = h0[i] + h1[i] + h2[i] + h3[i];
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

    let (mut sq, mut uncovered) = (0u64, 0u64);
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
        uncovered += u64::from(d > 16) * w;
    }
    let use_linear_gray = shades
        .iter()
        .zip([0u8, 85, 170, 255].iter())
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
    let (w, h) = (width as usize, height as usize);
    let row_bytes = w.div_ceil(4);
    let mut packed = vec![0u8; row_bytes * h];
    let thresholds = if opt.use_linear_gray {
        [43, 128, 213]
    } else {
        opt.thresholds
    };
    for y in 0..h {
        crate::simd::quantize_2bit_thresh_row_simd(
            &luma[y * w..(y + 1) * w],
            thresholds,
            &mut packed[y * row_bytes..(y + 1) * row_bytes],
        );
    }
    let pal = opt.shades.map(|s| [s; 3]);
    let pal_ref = (!opt.use_linear_gray).then_some(pal.as_slice());
    encode_packed_png(width, height, 2, pal_ref, &packed, row_bytes)
}

/// Evaluate whether a custom 16-shade 4-bit `PLTE` beats fixed linear Carta (`0, 17, ..., 255`)
/// by at least `1.5 dB` PSNR (e.g. dark noir / pale scan); returns `Some(shades)` if so.
pub(super) fn find_optimal_4bit_bw_palette(hist: &[u32; 256], total: u64) -> Option<[u8; 16]> {
    if total == 0 {
        return None;
    }
    let mut lin_sq = 0u64;
    for (v, &cnt) in hist.iter().enumerate() {
        if cnt != 0 {
            let q = ((v as u16 * 15 + 127) / 255) as u8;
            let d = u64::from((v as u8).abs_diff(q * 17));
            lin_sq += u64::from(cnt) * d * d;
        }
    }
    let lin_psnr = psnr_from_sq(lin_sq, total);
    if lin_psnr >= 46.0 {
        return None;
    }

    let has_black = hist[0..=12].iter().any(|&c| c > 0);
    let has_white = hist[243..=255].iter().any(|&c| c > 0);
    let (mut c, mut cdf, mut v_idx) = ([0.0f64; 16], 0u64, 0usize);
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

    for _ in 0..8 {
        let mut bounds = [0usize; 17];
        bounds[16] = 256;
        for k in 1..16 {
            bounds[k] = ((c[k - 1] + c[k]) * 0.5).round().clamp(0.0, 255.0) as usize;
        }
        for k in usize::from(has_black)..(if has_white { 15 } else { 16 }) {
            let (lo, hi) = (bounds[k], bounds[k + 1].max(bounds[k]));
            let (mut sv, mut sw) = (0u64, 0u64);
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

    let mut shades = c.map(|v| v.round().clamp(0.0, 255.0) as u8);
    shades.sort_unstable();
    if has_black {
        shades[0] = 0;
    }
    if has_white {
        shades[15] = 255;
    }

    let mut opt_sq = 0u64;
    for (v, &cnt) in hist.iter().enumerate() {
        if cnt != 0 {
            let vb = v as u8;
            let best_d = shades.iter().map(|&s| vb.abs_diff(s)).min().unwrap_or(0);
            opt_sq += u64::from(cnt) * u64::from(best_d) * u64::from(best_d);
        }
    }
    (psnr_from_sq(opt_sq, total) >= lin_psnr + 1.5).then_some(shades)
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn quantize_custom_4bit_row(
    luma: &[u8],
    w: usize,
    h: usize,
    y: usize,
    shades: &[u8; 16],
    lut: &[u8; 256],
    bn: &[u8; 1024],
    avg_step: i16,
    dst: &mut [u8],
) {
    let row = &luma[y * w..(y + 1) * w];
    let row_up = &luma[y.saturating_sub(1) * w..(y.saturating_sub(1) + 1) * w];
    let row_dn = &luma[(y + 1).min(h - 1) * w..((y + 1).min(h - 1) + 1) * w];
    let row_up4 = &luma[y.saturating_sub(4) * w..(y.saturating_sub(4) + 1) * w];
    let row_dn4 = &luma[(y + 4).min(h - 1) * w..((y + 4).min(h - 1) + 1) * w];
    let bn_off = (y & 31) * 32;
    let lo_snap = (shades[1] / 2).min(10);
    let hi_snap = (255 - (255 - shades[14]) / 2).max(245);
    for x in 0..w {
        let v = row[x];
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

/// Budget-bounded custom 16-shade 4-bit `PLTE` PNG encoder with 25% 4-band L1 pre-probe.
pub(super) fn encode_custom_4bit_bw_plte_png_bounded(
    luma: &[u8],
    width: u32,
    height: u32,
    shades: [u8; 16],
    max_target_bytes: Option<usize>,
) -> Result<Option<Vec<u8>>> {
    let mut lut = [0u8; 256];
    for (v, slot) in lut.iter_mut().enumerate() {
        let vb = v as u8;
        let (mut best_i, mut best_d) = (0u8, u8::MAX);
        for (i, &s) in shades.iter().enumerate() {
            let d = vb.abs_diff(s);
            if d < best_d {
                (best_d, best_i) = (d, i as u8);
            }
        }
        *slot = best_i;
    }

    let (w, h) = (width as usize, height as usize);
    let row_bytes = w.div_ceil(2);
    let total_bytes = row_bytes.saturating_mul(h);
    let bn = blue_noise_32x32();
    let avg_step = ((i16::from(shades[15]) - i16::from(shades[0])).max(15)) / 15;
    let pal: [[u8; 3]; 16] = std::array::from_fn(|i| [shades[i]; 3]);

    CUSTOM_4BIT_SCRATCH.with(|cell| -> Result<Option<Vec<u8>>> {
        let mut packed = cell.borrow_mut();
        packed.resize(total_bytes, 0);
        let mut already_probed = false;
        let run_row = |y: usize, buf: &mut [u8]| {
            let dst = &mut buf[y * row_bytes..(y + 1) * row_bytes];
            quantize_custom_4bit_row(luma, w, h, y, &shades, &lut, bn, avg_step, dst);
        };
        if let Some(budget) = max_target_bytes
            && h >= 256
            && total_bytes >= 128 * 1024
        {
            let bands = png_probe_bands(h);
            for &(y0, y1) in &bands {
                for y in y0..y1 {
                    run_row(y, &mut packed);
                }
            }
            if !probe_packed_bands_l1(&packed, row_bytes, h, budget)? {
                return Ok(None);
            }
            already_probed = true;
            for y in 0..h {
                if !bands.iter().any(|&(y0, y1)| y >= y0 && y < y1) {
                    run_row(y, &mut packed);
                }
            }
        } else {
            for y in 0..h {
                run_row(y, &mut packed);
            }
        }
        let res = encode_packed_png_bounded(
            width,
            height,
            4,
            Some(&pal),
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

#[cfg(test)]
pub(super) fn encode_custom_4bit_bw_plte_png(
    luma: &[u8],
    width: u32,
    height: u32,
    shades: [u8; 16],
) -> Result<Vec<u8>> {
    encode_custom_4bit_bw_plte_png_bounded(luma, width, height, shades, None)?
        .ok_or_else(|| anyhow::anyhow!("Unbounded custom 4-bit PLTE PNG returned None"))
}

/// Check whether a `FourBitVsJpeg` page qualifies for the fast 2-bit optimal `PLTE` upgrade
/// directly from its already-computed 256-bin histogram (~5 µs).
pub(super) fn qualifies_optimal_2bit_upgrade(
    hist: &[u32; 256],
    total_px: u64,
    profile: SmartCompressionProfile,
) -> Option<Optimal2BitBw> {
    let opt2 = find_optimal_2bit_bw_palette(hist, total_px);
    let (min_psnr, max_uncov) = match profile {
        SmartCompressionProfile::Default => (33.2, 35),
        SmartCompressionProfile::Crisp => (35.8, 18),
        SmartCompressionProfile::Compact => (30.5, 65),
    };
    (opt2.psnr_db >= min_psnr && opt2.uncovered_permille <= max_uncov).then_some(opt2)
}

/// Budget-bounded 4-bit B&W PNG encoder (custom 16-shade `PLTE` if `>= +1.5 dB`, else Carta 4-bit).
pub(super) fn encode_4bit_bw_candidate_bounded(
    luma: &[u8],
    width: u32,
    height: u32,
    hist: &[u32; 256],
    total_px: u64,
    max_target_bytes: Option<usize>,
) -> Result<Option<Vec<u8>>> {
    if let Some(shades4) = find_optimal_4bit_bw_palette(hist, total_px) {
        encode_custom_4bit_bw_plte_png_bounded(luma, width, height, shades4, max_target_bytes)
    } else {
        encode_4bit_eink_png_bounded(luma, width, height, max_target_bytes)
    }
}
