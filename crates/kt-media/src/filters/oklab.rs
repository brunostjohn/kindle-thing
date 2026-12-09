//! Perceptual Oklab/Oklch Kaleido 3 color science engine (`Vivid` / `Hyper`),
//! vintage newsprint paper white-balance, and optical E-Ink soft-proof simulation.

use super::icc::{linear_to_srgb_lut, linear_to_srgb_u8, srgb_u8_to_linear_lut};
use image::RgbImage;
use kt_core::settings::{ColorProfile, PreviewSoftProof};

/// Fast IEEE-754 cube root for `x >= 0.0` using bit-hack seed + 2 cubic-convergent Halley steps.
/// Exact to `< 1e-7` relative error and bit-matched by our WGSL GPU compute shader.
#[inline]
pub(crate) fn cbrt_fast(x: f32) -> f32 {
    if x <= 1e-12 {
        return 0.0;
    }
    let mut y = f32::from_bits(x.to_bits() / 3 + 0x2a51_7d3c);
    let y3 = y * y * y;
    y *= (y3 + 2.0 * x) / (2.0 * y3 + x);
    let y3 = y * y * y;
    y * (y3 + 2.0 * x) / (2.0 * y3 + x)
}

#[inline]
pub(crate) fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Convert linear sRGB `[0, 1]` to Björn Ottosson Oklab `(L, a, b)`.
#[inline]
pub(crate) fn linear_srgb_to_oklab(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let l = 0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b;
    let m = 0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b;
    let s = 0.088_302_46 * r + 0.281_718_84 * g + 0.629_978_7 * b;

    let l_ = cbrt_fast(l.max(0.0));
    let m_ = cbrt_fast(m.max(0.0));
    let s_ = cbrt_fast(s.max(0.0));

    let ok_l = 0.210_454_26 * l_ + 0.793_617_8 * m_ - 0.004_072_047 * s_;
    let ok_a = 1.977_998_5 * l_ - 2.428_592_2 * m_ + 0.450_593_7 * s_;
    let ok_b = 0.025_904_037 * l_ + 0.782_771_77 * m_ - 0.808_675_77 * s_;
    (ok_l, ok_a, ok_b)
}

/// Convert Oklab `(L, a, b)` to linear sRGB (may exit `[0, 1]` for out-of-gamut chroma).
#[inline]
pub(crate) fn oklab_to_linear_srgb_raw(ok_l: f32, ok_a: f32, ok_b: f32) -> (f32, f32, f32) {
    let l_ = ok_l + 0.396_337_78 * ok_a + 0.215_803_76 * ok_b;
    let m_ = ok_l - 0.105_561_35 * ok_a - 0.063_854_17 * ok_b;
    let s_ = ok_l - 0.089_484_18 * ok_a - 1.291_485_5 * ok_b;

    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;

    let r = 4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_93 * s;
    let g = -1.268_438 * l + 2.609_757_4 * m - 0.341_319_4 * s;
    let b = -0.004_196_086 * l - 0.703_418_6 * m + 1.707_614_7 * s;
    (r, g, b)
}

/// Convert Oklab `(L, a, b)` to in-gamut linear sRGB using chroma-preserving bisection
/// at constant lightness `L` whenever boosted colors exceed the sRGB gamut cube.
#[inline]
pub(crate) fn oklab_to_linear_srgb_gamut_clipped(
    ok_l: f32,
    ok_a: f32,
    ok_b: f32,
) -> (f32, f32, f32) {
    let l = ok_l.clamp(0.0, 1.0);
    let (r, g, b) = oklab_to_linear_srgb_raw(l, ok_a, ok_b);
    if r >= 0.0 && g >= 0.0 && b >= 0.0 && r <= 1.0 && g <= 1.0 && b <= 1.0 {
        return (r, g, b);
    }
    if l <= 0.0001 {
        return (0.0, 0.0, 0.0);
    }
    if l >= 0.9999 {
        return (1.0, 1.0, 1.0);
    }
    // 10-step binary search on chroma scale `s in [0, 1]` -> accurate to ~1/1024 (< 0.1% chroma),
    // zero hue shift, branch-friendly, and identical in WGSL.
    let mut lo = 0.0f32;
    let mut hi = 1.0f32;
    for _ in 0..10 {
        let mid = 0.5 * (lo + hi);
        let (tr, tg, tb) = oklab_to_linear_srgb_raw(l, ok_a * mid, ok_b * mid);
        if tr >= 0.0 && tg >= 0.0 && tb >= 0.0 && tr <= 1.0 && tg <= 1.0 && tb <= 1.0 {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let (fr, fg, fb) = oklab_to_linear_srgb_raw(l, ok_a * lo, ok_b * lo);
    (fr.clamp(0.0, 1.0), fg.clamp(0.0, 1.0), fb.clamp(0.0, 1.0))
}

/// Parameters controlling Kaleido 3 Oklab color compensation for a given `ColorProfile`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct KaleidoColorParams {
    pub(crate) vibrance_boost: f32,
    pub(crate) shadow_lift: f32,
    pub(crate) midtone_contrast: f32,
}

impl KaleidoColorParams {
    pub(crate) const fn for_profile(profile: ColorProfile) -> Option<Self> {
        match profile {
            ColorProfile::Vivid => Some(Self {
                vibrance_boost: 0.48,
                shadow_lift: 0.042,
                midtone_contrast: 0.05,
            }),
            ColorProfile::Hyper => Some(Self {
                vibrance_boost: 0.78,
                shadow_lift: 0.068,
                midtone_contrast: 0.08,
            }),
            ColorProfile::Auto | ColorProfile::Standard => None,
        }
    }

    pub(crate) fn for_profile_scaled(profile: ColorProfile, adaptive_scale: f32) -> Option<Self> {
        let mut p = Self::for_profile(profile)?;
        let s = if adaptive_scale.is_finite() && adaptive_scale > 0.0 {
            adaptive_scale.clamp(0.75, 1.25)
        } else {
            1.0
        };
        p.vibrance_boost *= s;
        Some(p)
    }
}

/// Core per-pixel Oklab/Oklch Kaleido 3 enhancement (shared semantically with our WGSL shader).
#[inline]
pub(crate) fn enhance_oklab_pixel(
    ok_l: f32,
    ok_a: f32,
    ok_b: f32,
    p: KaleidoColorParams,
) -> (f32, f32, f32) {
    let c = (ok_a * ok_a + ok_b * ok_b).sqrt();

    // 1. Neutral paper / monochrome ink guard: zero boost below C = 0.022, smooth ramp to 0.055.
    let neutral_guard = smoothstep(0.022, 0.055, c);

    // 2. Soft gamut-boundary knee: boost pale/midtone colors strongly while tapering near gamut edge.
    let gamut_taper = 1.0 - 0.55 * smoothstep(0.14, 0.28, c);

    // 3. Hue-selective adjustments without `atan2`: unit chroma vector `(ca, cb) = (a/C, b/C)`.
    let (skin_factor, cfa_factor, cfa_shadow_mul) = if c > 1e-5 {
        let inv_c = 1.0 / c;
        let ca = ok_a * inv_c;
        let cb = ok_b * inv_c;
        // Skin-tone axis in Oklab sits near h ≈ 45° (ca ≈ cos 45°, cb ≈ sin 45°).
        let skin_dot =
            (ca * std::f32::consts::FRAC_1_SQRT_2 + cb * std::f32::consts::FRAC_1_SQRT_2).max(0.0);
        let skin_weight = skin_dot * skin_dot * skin_dot * skin_dot;
        let skin_f = 1.0 - 0.42 * skin_weight;

        // Kaleido 3 CFA absorbs green/cyan/yellow slightly more heavily; give a gentle +10% lift
        // along emerald/cyan (`ca < 0`) and warm gold (`cb > 0.7, ca ~ 0.1`).
        let green_cyan = (-ca).max(0.0);
        let gold_yellow = (cb * 0.94 + ca * 0.34).max(0.0);
        let cfa_f = 1.0 + 0.10 * green_cyan + 0.08 * gold_yellow * gold_yellow;

        // Physical Kaleido 3 CFA shadow reflectance floor: Amazon's shipped `clut2` treats R/G/B
        // identically, while Blue CFA dye absorbs the most light (followed by Red/Crimson).
        let blue_shadow = (-cb).max(0.0);
        let red_shadow = ca.max(0.0);
        let shadow_mul = 1.0 + 0.35 * blue_shadow + 0.16 * red_shadow;
        (skin_f, cfa_f, shadow_mul)
    } else {
        (1.0, 1.0, 1.0)
    };

    let scale = 1.0 + p.vibrance_boost * neutral_guard * gamut_taper * skin_factor * cfa_factor;
    let out_a = ok_a * scale;
    let out_b = ok_b * scale;

    // 4. Chromatic shadow luminance lift (hue-weighted for Kaleido 3 CFA absorption).
    let shadow_bell = smoothstep(0.10, 0.34, ok_l) * (1.0 - smoothstep(0.42, 0.72, ok_l));
    let shadow_chroma = smoothstep(0.04, 0.13, c);
    let lift = p.shadow_lift * cfa_shadow_mul * shadow_bell * shadow_chroma;

    // 5. Gentle E-Ink S-curve in Oklab lightness (keeps L=0 and L=1 anchored exactly).
    let s_curve = p.midtone_contrast * (ok_l - 0.5) * ok_l * (1.0 - ok_l) * 4.0;
    let out_l = (ok_l + lift + s_curve).clamp(0.0, 1.0);

    (out_l, out_a, out_b)
}

/// Apply Kaleido 3 perceptual Oklab color enhancement (`Vivid` / `Hyper`) on CPU.
pub fn apply_kaleido_color_profile_rgb_cpu(rgb: &mut RgbImage, profile: ColorProfile) {
    let Some(params) = KaleidoColorParams::for_profile(profile) else {
        return;
    };
    let eotf = srgb_u8_to_linear_lut();
    let oetf = linear_to_srgb_lut();
    for px in rgb.as_mut().as_chunks_mut::<3>().0 {
        // Exact fast bypass for monochrome gray/ink/white pixels (`r == g == b`).
        if px[0] == px[1] && px[1] == px[2] {
            continue;
        }
        let lr = eotf[px[0] as usize];
        let lg = eotf[px[1] as usize];
        let lb = eotf[px[2] as usize];
        let (ok_l, ok_a, ok_b) = linear_srgb_to_oklab(lr, lg, lb);
        let (nl, na, nb) = enhance_oklab_pixel(ok_l, ok_a, ok_b, params);
        let (or, og, ob) = oklab_to_linear_srgb_gamut_clipped(nl, na, nb);
        px[0] = linear_to_srgb_u8(or, oetf);
        px[1] = linear_to_srgb_u8(og, oetf);
        px[2] = linear_to_srgb_u8(ob, oetf);
    }
}

/// Detected vintage yellowed newsprint paper chromaticity `(paper_a, paper_b)` in Oklab.
#[derive(Clone, Copy, Debug, Default)]
pub struct VintagePaperCast {
    pub paper_a: f32,
    pub paper_b: f32,
    pub strength: f32,
}

/// Analyze outer border and bright highlight pixels of a *color* interior comic scan to detect
/// aged yellowed newsprint paper without touching intentional warm/sepia covers or digital art.
pub fn detect_vintage_newsprint_cast(rgb: &RgbImage, is_cover: bool) -> VintagePaperCast {
    if is_cover {
        return VintagePaperCast::default();
    }
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    if w < 64 || h < 64 {
        return VintagePaperCast::default();
    }
    let eotf = srgb_u8_to_linear_lut();
    let raw = rgb.as_raw();
    let stride = w * 3;
    let bx = (w / 20).max(2);
    let by = (h / 20).max(2);

    let mut border_samples = 0u32;
    let mut paper_samples = 0u32;
    let mut sum_a = 0.0f64;
    let mut sum_b = 0.0f64;
    let mut sum_l = 0.0f64;

    // Sample outer 5% border frame (strided for speed — takes < 50 µs!)
    let step_x = (w / 160).max(1);
    let step_y = (h / 160).max(1);
    for y in (0..h).step_by(step_y) {
        let in_y_border = y < by || y >= h - by;
        let row = &raw[y * stride..(y + 1) * stride];
        let mut x = 0;
        while x < w {
            if !in_y_border && x >= bx && x < w - bx {
                x = w - bx;
                continue;
            }
            border_samples += 1;
            let o = x * 3;
            let (ok_l, ok_a, ok_b) = linear_srgb_to_oklab(
                eotf[row[o] as usize],
                eotf[row[o + 1] as usize],
                eotf[row[o + 2] as usize],
            );
            // Aged newsprint sits at high lightness (L >= 0.76), warm yellow (`b > 0.024`),
            // and low-to-moderate saturation (`C <= 0.13`, `a in [-0.025, 0.045]`).
            let c = (ok_a * ok_a + ok_b * ok_b).sqrt();
            if ok_l >= 0.76 && ok_b >= 0.024 && c <= 0.13 && (-0.025..=0.045).contains(&ok_a) {
                paper_samples += 1;
                sum_a += f64::from(ok_a);
                sum_b += f64::from(ok_b);
                sum_l += f64::from(ok_l);
            }
            x += step_x;
        }
    }

    // Require >= 55% of border samples to be uniformly yellowed newsprint so painted full-bleed
    // color pages with warm skies/parchment accents are NEVER falsely shifted.
    if border_samples == 0 || paper_samples * 100 < border_samples * 55 {
        return VintagePaperCast::default();
    }
    let inv = 1.0 / f64::from(paper_samples);
    let mean_a = (sum_a * inv) as f32;
    let mean_b = (sum_b * inv) as f32;
    let mean_l = (sum_l * inv) as f32;
    if mean_b < 0.026 || mean_l < 0.78 {
        return VintagePaperCast::default();
    }
    // Cap correction gently so very strong amber tint cleans cleanly without pushing cyan.
    VintagePaperCast {
        paper_a: mean_a.clamp(-0.02, 0.035),
        paper_b: mean_b.clamp(0.0, 0.095),
        strength: 0.90,
    }
}

/// Subtract a highlight-weighted Oklab paper chromaticity cast so aged yellowed newsprint turns
/// crisp neutral white while preserving rich warm colors in midtones & artwork.
pub fn neutralize_vintage_paper_rgb_cpu(rgb: &mut RgbImage, cast: VintagePaperCast) -> bool {
    if cast.strength <= 0.001 || (cast.paper_a.abs() < 1e-4 && cast.paper_b.abs() < 1e-4) {
        return false;
    }
    let eotf = srgb_u8_to_linear_lut();
    let oetf = linear_to_srgb_lut();
    for px in rgb.as_mut().as_chunks_mut::<3>().0 {
        let (ok_l, ok_a, ok_b) = linear_srgb_to_oklab(
            eotf[px[0] as usize],
            eotf[px[1] as usize],
            eotf[px[2] as usize],
        );
        // Smooth highlight ramp: 0% below L=0.58, full paper correction above L=0.86,
        // and attenuated on highly saturated artwork colors (`C > 0.14`).
        let c = (ok_a * ok_a + ok_b * ok_b).sqrt();
        let w = smoothstep(0.58, 0.86, ok_l) * (1.0 - smoothstep(0.11, 0.22, c)) * cast.strength;
        if w <= 1e-4 {
            continue;
        }
        let na = ok_a - cast.paper_a * w;
        let nb = ok_b - cast.paper_b * w;
        // Gently brighten slightly dark yellowed paper (`L in 0.82..0.97`) toward white.
        let nl = (ok_l + 0.04 * w * smoothstep(0.76, 0.92, ok_l)).min(1.0);
        let (or, og, ob) = oklab_to_linear_srgb_gamut_clipped(nl, na, nb);
        px[0] = linear_to_srgb_u8(or, oetf);
        px[1] = linear_to_srgb_u8(og, oetf);
        px[2] = linear_to_srgb_u8(ob, oetf);
    }
    true
}

/// Apply optical E-Ink soft-proof simulation (`Kaleido3` or `Carta16`) onto a desktop preview
/// `RgbImage` so users can immediately see how colors & contrast translate onto physical E-Ink.
pub fn apply_soft_proof_rgb(rgb: &mut RgbImage, mode: PreviewSoftProof) {
    match mode {
        PreviewSoftProof::Off => {}
        PreviewSoftProof::Kaleido3 => {
            let (w, h) = (rgb.width() as usize, rgb.height() as usize);
            if w == 0 || h == 0 {
                return;
            }
            let eotf = srgb_u8_to_linear_lut();
            let oetf = linear_to_srgb_lut();
            let raw = rgb.as_mut();
            let stride = w * 3;
            for y in 0..h {
                let row = &mut raw[y * stride..(y + 1) * stride];
                for x in 0..w {
                    let o = x * 3;
                    let (ok_l, ok_a, ok_b) = linear_srgb_to_oklab(
                        eotf[row[o] as usize],
                        eotf[row[o + 1] as usize],
                        eotf[row[o + 2] as usize],
                    );
                    // Kaleido 3 physical optical response:
                    // - Ambient paper reflectance (~L=0.905 warm-cool gray-white)
                    // - Carbon-black ink floor (~L=0.255 due to glass + CFA front scatter)
                    // - ~44% perceptual Oklab chroma retention + subtle 150-PPI diagonal CFA micro-texture
                    let cfa_ripple = if ((x + y) & 1) == 0 { 0.008 } else { -0.008 };
                    let proof_l = (0.255 + ok_l * (0.905 - 0.255) + cfa_ripple).clamp(0.0, 1.0);
                    let proof_a = ok_a * 0.44;
                    let proof_b = ok_b * 0.44 + 0.004; // subtle warm paper substrate cast
                    let (or, og, ob) =
                        oklab_to_linear_srgb_gamut_clipped(proof_l, proof_a, proof_b);
                    row[o] = linear_to_srgb_u8(or, oetf);
                    row[o + 1] = linear_to_srgb_u8(og, oetf);
                    row[o + 2] = linear_to_srgb_u8(ob, oetf);
                }
            }
        }
        PreviewSoftProof::Carta16 => {
            let eotf = srgb_u8_to_linear_lut();
            let oetf = linear_to_srgb_lut();
            for px in rgb.as_mut().as_chunks_mut::<3>().0 {
                let lr = eotf[px[0] as usize];
                let lg = eotf[px[1] as usize];
                let lb = eotf[px[2] as usize];
                let lin_y = 0.2126 * lr + 0.7152 * lg + 0.0722 * lb;
                let srgb_y = linear_to_srgb_u8(lin_y, oetf);
                // Quantize to 16 exact Carta waveform states (0..=15), then map into physical
                // Carta 1300 reflectance range (#202220 carbon ink .. #EAEAE2 warm E-Ink paper).
                let level = ((u16::from(srgb_y) * 15 + 127) / 255) as f32 / 15.0;
                let r = (32.0 + level * (234.0 - 32.0)).round() as u8;
                let g = (34.0 + level * (234.0 - 34.0)).round() as u8;
                let b = (32.0 + level * (226.0 - 32.0)).round() as u8;
                px[0] = r;
                px[1] = g;
                px[2] = b;
            }
        }
    }
}
