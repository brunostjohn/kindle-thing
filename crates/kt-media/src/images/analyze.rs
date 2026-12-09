use image::RgbImage;

/// Paper-tint-aware B&W detector:
/// - Forgives uniform subtle paper warmth/coolness (up to ±18 channel offset) and JPEG chroma noise
/// - Preserves any page with real color artwork, colored panels, or even small (~0.03%) colored SFX accents.
pub fn is_bw_page(rgb: &RgbImage) -> bool {
    is_bw_page_for_model(rgb, false)
}

/// Model-aware B&W detector. On color Kindle screens (`color_device = true`, e.g. Colorsoft),
/// uses tighter chroma and paper-tint thresholds so subtle sepia/pastel/watercolor pages remain RGB.
pub fn is_bw_page_for_model(rgb: &RgbImage, color_device: bool) -> bool {
    let total = (rgb.width() as u64) * (rgb.height() as u64);
    if total == 0 {
        return true;
    }

    let pixels = rgb.as_raw().as_chunks::<3>().0;

    // Pass 1: chunked `u32` channel sums (SIMD-vectorizable) + global max raw chroma.
    let mut sum_r: u64 = 0;
    let mut sum_g: u64 = 0;
    let mut sum_b: u64 = 0;
    let mut max_raw_chroma: u8 = 0;
    for chunk in pixels.chunks(16_384) {
        let mut cr: u32 = 0;
        let mut cg: u32 = 0;
        let mut cb: u32 = 0;
        let mut cmax: u8 = 0;
        for &[r, g, b] in chunk {
            cr += r as u32;
            cg += g as u32;
            cb += b as u32;
            let hi = r.max(g).max(b);
            let lo = r.min(g).min(b);
            cmax = cmax.max(hi - lo);
        }
        sum_r += cr as u64;
        sum_g += cg as u64;
        sum_b += cb as u64;
        max_raw_chroma = max_raw_chroma.max(cmax);
    }
    let avg_rg = ((sum_r as i64 - sum_g as i64) / total as i64) as i32;
    let avg_bg = ((sum_b as i64 - sum_g as i64) / total as i64) as i32;
    let avg_rb = avg_rg - avg_bg;

    let (tint_limit, tint_rb_limit, mild_chroma, mild_ppm, accent_res, accent_raw, accent_ppm) =
        if color_device {
            (8i32, 12i32, 10i32, 8u64, 14i32, 20i32, 1u64)
        } else {
            (18i32, 24i32, 16i32, 20u64, 22i32, 34i32, 3u64)
        };

    // If the whole page has a strong color cast (e.g., heavily tinted color scene), keep it color!
    if avg_rg.abs() > tint_limit || avg_bg.abs() > tint_limit || avg_rb.abs() > tint_rb_limit {
        return false;
    }

    // By triangle inequality, every pixel's residual chroma is bounded above by
    // `max_raw_chroma + max(|avg_rg|, |avg_bg|, |avg_rb|)`. When that bound is <= `mild_chroma`,
    // Pass 2 can never increment either counter — skip Pass 2 completely!
    let max_avg_tint = avg_rg.abs().max(avg_bg.abs()).max(avg_rb.abs());
    if (max_raw_chroma as i32) + max_avg_tint <= mild_chroma {
        return true;
    }

    // Pass 2: check per-pixel residual chroma relative to the subtle paper tint AND raw strong chroma,
    // early-exiting immediately once either budget is exceeded (makes color pages orders of magnitude faster).
    let max_mild = (total * mild_ppm) / 10_000;
    let max_accent = (total * accent_ppm) / 10_000;
    let mut residual_mild: u64 = 0;
    let mut strong_accent: u64 = 0;
    for &[r, g, b] in pixels {
        let ri = r as i32;
        let gi = g as i32;
        let bi = b as i32;
        let drg = (ri - gi - avg_rg).abs();
        let dbg = (bi - gi - avg_bg).abs();
        let drb = (ri - bi - avg_rb).abs();
        let res_chroma = drg.max(dbg).max(drb);
        if res_chroma > mild_chroma {
            residual_mild += 1;
            if residual_mild > max_mild {
                return false;
            }
            if res_chroma > accent_res {
                let raw_chroma = (r.max(g).max(b) - r.min(g).min(b)) as i32;
                if raw_chroma > accent_raw {
                    strong_accent += 1;
                    if strong_accent > max_accent {
                        return false;
                    }
                }
            }
        }
    }

    true
}

pub(super) fn rgb_to_luma(rgb: &RgbImage) -> Vec<u8> {
    let pixels = rgb.as_raw().as_chunks::<3>().0;
    let mut luma = vec![0u8; pixels.len()];
    for (dst, &[r, g, b]) in luma.iter_mut().zip(pixels.iter()) {
        // 77 + 150 + 29 == 256 so neutral gray (r == g == b) maps identically without branching.
        *dst = ((77u16 * r as u16 + 150u16 * g as u16 + 29u16 * b as u16 + 128) >> 8) as u8;
    }
    luma
}

/// Guard against lifting low-key dark/moody night scenes that contain no white paper or bright
/// highlights at all (e.g., all pixels below luma 170). Early-exits in microseconds on any
/// standard comic or manga page.
pub fn has_highlights_for_scan_cleanup(rgb: &RgbImage) -> bool {
    let total = (rgb.width() as u64).saturating_mul(rgb.height() as u64);
    if total == 0 {
        return false;
    }
    let needed = (total / 200).max(1);
    let mut bright = 0u64;
    for &[r, g, b] in rgb.as_raw().as_chunks::<3>().0 {
        let luma = ((77u32 * r as u32 + 150u32 * g as u32 + 29u32 * b as u32 + 128) >> 8) as u8;
        if luma >= 170 {
            bright += 1;
            if bright >= needed {
                return true;
            }
        }
    }
    false
}

pub(super) fn has_highlights_for_scan_cleanup_luma(luma: &[u8]) -> bool {
    let total = luma.len() as u64;
    if total == 0 {
        return false;
    }
    let needed = (total / 200).max(1);
    let mut bright = 0u64;
    for &y in luma {
        if y >= 170 {
            bright += 1;
            if bright >= needed {
                return true;
            }
        }
    }
    false
}

/// Gentle true-black / pure-white auto-leveling for B&W comic pages.
///
/// Snaps washed-out dark-gray ink (up to level 36) to true `#000000` and dingy
/// off-white paper (down to level 230) to pure `#FFFFFF` while smoothly rescaling
/// midtones/screentones. Skips low-contrast or dark-mood scenes so art isn't distorted.
/// Returns `true` if pixel values were adjusted.
pub fn auto_level_bw(luma: &mut [u8]) -> bool {
    if luma.is_empty() {
        return false;
    }
    let mut hist = [0u64; 256];
    for &v in luma.iter() {
        hist[v as usize] += 1;
    }
    let total = luma.len() as u64;
    let percentile = |num: u64, den: u64| -> u8 {
        let target = (total * num) / den;
        let mut acc = 0u64;
        for (val, &count) in hist.iter().enumerate() {
            acc += count;
            if acc >= target {
                return val as u8;
            }
        }
        255
    };

    let p01 = percentile(1, 100);
    let p02 = percentile(2, 100);
    let p98 = percentile(98, 100);

    // Guard: only level pages that clearly have dark ink and light paper
    if p02 > 64 || p98 < 210 {
        return false;
    }

    let black_point: u8 = if p01 > 0 {
        p01.min(36)
    } else {
        let dark_noise: u64 = hist[1..=8].iter().sum();
        if dark_noise > 0 && hist[0] > 0 { 6 } else { 0 }
    };
    let white_point: u8 = p98.max(230);

    if black_point == 0 && white_point == 255 {
        return false;
    }
    if white_point.saturating_sub(black_point) < 160 {
        return false;
    }

    let mut lut = [0u8; 256];
    let span = (white_point - black_point) as u32;
    for v in 0..=255u32 {
        lut[v as usize] = if v <= black_point as u32 {
            0
        } else if v >= white_point as u32 {
            255
        } else {
            (((v - black_point as u32) * 255 + span / 2) / span) as u8
        };
    }

    let mut changed = false;
    for px in luma.iter_mut() {
        let mapped = lut[*px as usize];
        if mapped != *px {
            *px = mapped;
            changed = true;
        }
    }
    changed
}
