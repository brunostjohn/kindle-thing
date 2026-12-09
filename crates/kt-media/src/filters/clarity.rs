//! Mid-radius local contrast ("Clarity"), E-Ink ink shadow darkening curve, and unified
//! fused GPU/CPU RGB enhancement pipeline (combining Vintage Newsprint WB, Clarity,
//! Oklab Kaleido 3 Color Profile, Gamma, and Preview Soft-Proof in one pass).

use super::{
    icc::{linear_to_srgb_lut, linear_to_srgb_u8, srgb_u8_to_linear_lut},
    kaleido_opt::{cross_bilateral_chroma_rgb_cpu, equiluminant_luma_pop_rgb_cpu},
    oklab::{
        KaleidoColorParams, VintagePaperCast, enhance_oklab_pixel, linear_srgb_to_oklab,
        oklab_to_linear_srgb_gamut_clipped, smoothstep,
    },
};
use image::RgbImage;
use kt_core::settings::{ColorProfile, MAX_COMIC_GAMMA_PCT, MIN_COMIC_GAMMA_PCT, PreviewSoftProof};
use std::sync::OnceLock;

/// Half-resolution 2-pass box blur radius (`6` px at `w/2 x h/2` -> equivalent to `12` px at
/// full-res, Gaussian sigma ≈ 10.4 px) matching our GPU shader to `< 1` LSB at 8× higher speed.
const CLARITY_HALF_RADIUS: usize = 6;

/// Unified parameters for the fused GPU/CPU RGB page enhancement pass.
#[derive(Clone, Copy, Debug)]
pub struct RgbEnhanceParams {
    pub color_profile: ColorProfile,
    /// Mid-radius local contrast strength (`0.0` = disabled, `0.38` = crisp cover/color clarity).
    pub clarity_strength: f32,
    /// Gamma percentage (`100` = neutral, `<100` darker, `>100` brighter).
    pub gamma_pct: u16,
    /// Optional vintage yellowed newsprint paper cast to neutralize in Oklab highlights.
    pub paper_cast: VintagePaperCast,
    /// Optional desktop optical soft-proof mode (`Off` in production KFX conversion).
    pub soft_proof: PreviewSoftProof,
    /// Per-page adaptive Kaleido 3 vibrance multiplier (`1.0` = neutral, `0.78..=1.18` adaptive).
    pub adaptive_vibrance: f32,
    /// Run 3×3 luma-guided cross-bilateral chroma denoise before Oklab Vivid (Kaleido 3 interior).
    pub chroma_denoise: bool,
    /// Run 4-connected equiluminant chroma-edge luma injection after Oklab (300 PPI Carta pop).
    pub equiluminant_pop: bool,
}

impl Default for RgbEnhanceParams {
    fn default() -> Self {
        Self {
            color_profile: ColorProfile::Standard,
            clarity_strength: 0.0,
            gamma_pct: 100,
            paper_cast: VintagePaperCast::default(),
            soft_proof: PreviewSoftProof::Off,
            adaptive_vibrance: 1.0,
            chroma_denoise: false,
            equiluminant_pop: false,
        }
    }
}

impl RgbEnhanceParams {
    pub fn has_core_enhance(self) -> bool {
        self.color_profile.is_boosted()
            || self.clarity_strength > 0.001
            || (self.gamma_pct != 0 && self.gamma_pct != 100)
            || self.paper_cast.strength > 0.001
            || self.soft_proof != PreviewSoftProof::Off
    }

    pub fn is_noop(self) -> bool {
        !self.has_core_enhance() && !self.chroma_denoise && !self.equiluminant_pop
    }

    pub fn needs_clarity_blur(self) -> bool {
        self.clarity_strength > 0.001
    }

    pub fn gamma_exponent(self) -> f32 {
        if self.gamma_pct == 0 || self.gamma_pct == 100 {
            1.0
        } else {
            100.0
                / f32::from(
                    self.gamma_pct
                        .clamp(MIN_COMIC_GAMMA_PCT, MAX_COMIC_GAMMA_PCT),
                )
        }
    }
}

/// O(1)-per-pixel 1D horizontal clamped-edge box blur over a single-channel `f32` plane.
pub(crate) fn box_blur_h_f32(src: &[f32], dst: &mut [f32], w: usize, h: usize, radius: usize) {
    let r = radius.min(w.saturating_sub(1));
    if r == 0 {
        dst.copy_from_slice(src);
        return;
    }
    let inv_win = 1.0 / ((2 * r + 1) as f32);
    for y in 0..h {
        let srow = &src[y * w..(y + 1) * w];
        let drow = &mut dst[y * w..(y + 1) * w];
        let mut acc = srow[0] * ((r + 1) as f32);
        for x in 1..=r {
            acc += srow[x.min(w - 1)];
        }
        drow[0] = acc * inv_win;
        for (x, slot) in drow.iter_mut().enumerate().skip(1) {
            let add_idx = (x + r).min(w - 1);
            let sub_idx = x.saturating_sub(r + 1);
            acc += srow[add_idx] - srow[sub_idx];
            *slot = acc * inv_win;
        }
    }
}

/// O(1)-per-pixel 1D vertical clamped-edge box blur over a single-channel `f32` plane
/// (row-major traversal so every memory read/write is strictly sequential and SIMD-vectorizable!).
pub(crate) fn box_blur_v_f32(src: &[f32], dst: &mut [f32], w: usize, h: usize, radius: usize) {
    let r = radius.min(h.saturating_sub(1));
    if r == 0 {
        dst.copy_from_slice(src);
        return;
    }
    let inv_win = 1.0 / ((2 * r + 1) as f32);
    let mut acc = vec![0.0f32; w];
    let first_row = &src[..w];
    let r_plus_1 = (r + 1) as f32;
    for x in 0..w {
        acc[x] = first_row[x] * r_plus_1;
    }
    for y in 1..=r {
        let row = &src[y.min(h - 1) * w..(y.min(h - 1) + 1) * w];
        for x in 0..w {
            acc[x] += row[x];
        }
    }
    for x in 0..w {
        dst[x] = acc[x] * inv_win;
    }
    for y in 1..h {
        let add_y = (y + r).min(h - 1);
        let sub_y = y.saturating_sub(r + 1);
        let add_row = &src[add_y * w..(add_y + 1) * w];
        let sub_row = &src[sub_y * w..(sub_y + 1) * w];
        let drow = &mut dst[y * w..(y + 1) * w];
        crate::simd::box_blur_v_step_simd(&mut acc, add_row, sub_row, drow, inv_win);
    }
}

/// Compute half-resolution 2-pass Gaussian-like mid-radius blurred perceptual luminance (`[0.0, 1.0]`)
/// matching the GPU WGSL half-res Clarity blur to `< 1` LSB while cutting blur work 8×.
fn compute_blurred_luma_half_rgb(rgb: &RgbImage) -> (Vec<f32>, usize, usize) {
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    let hw = w.div_ceil(2);
    let hh = h.div_ceil(2);
    let raw = rgb.as_raw();
    let stride = w * 3;
    let mut buf_a = vec![0.0f32; hw * hh];
    let scale = 0.25 / 255.0;
    for hy in 0..hh {
        let y0 = (hy * 2).min(h - 1);
        let y1 = (y0 + 1).min(h - 1);
        let row0 = &raw[y0 * stride..(y0 + 1) * stride];
        let row1 = &raw[y1 * stride..(y1 + 1) * stride];
        let dst = &mut buf_a[hy * hw..(hy + 1) * hw];
        for (hx, slot) in dst.iter_mut().enumerate() {
            let x0 = (hx * 2).min(w - 1) * 3;
            let x1 = ((hx * 2 + 1).min(w - 1)) * 3;
            let l00 = 0.299 * f32::from(row0[x0])
                + 0.587 * f32::from(row0[x0 + 1])
                + 0.114 * f32::from(row0[x0 + 2]);
            let l10 = 0.299 * f32::from(row0[x1])
                + 0.587 * f32::from(row0[x1 + 1])
                + 0.114 * f32::from(row0[x1 + 2]);
            let l01 = 0.299 * f32::from(row1[x0])
                + 0.587 * f32::from(row1[x0 + 1])
                + 0.114 * f32::from(row1[x0 + 2]);
            let l11 = 0.299 * f32::from(row1[x1])
                + 0.587 * f32::from(row1[x1 + 1])
                + 0.114 * f32::from(row1[x1 + 2]);
            *slot = (l00 + l10 + l01 + l11) * scale;
        }
    }
    let mut buf_b = vec![0.0f32; hw * hh];
    box_blur_h_f32(&buf_a, &mut buf_b, hw, hh, CLARITY_HALF_RADIUS);
    box_blur_v_f32(&buf_b, &mut buf_a, hw, hh, CLARITY_HALF_RADIUS);
    box_blur_h_f32(&buf_a, &mut buf_b, hw, hh, CLARITY_HALF_RADIUS);
    box_blur_v_f32(&buf_b, &mut buf_a, hw, hh, CLARITY_HALF_RADIUS);
    (buf_a, hw, hh)
}

fn upsample_blurred_row(half: &[f32], hw: usize, hh: usize, y_idx: usize, out: &mut [f32]) {
    let fy = ((y_idx as f32 - 0.5) * 0.5).clamp(0.0, (hh - 1) as f32);
    let y0 = fy as usize;
    let y1 = (y0 + 1).min(hh - 1);
    let ty = fy - y0 as f32;
    let r0 = &half[y0 * hw..(y0 + 1) * hw];
    let r1 = &half[y1 * hw..(y1 + 1) * hw];
    let max_fx = (hw - 1) as f32;
    for (x, slot) in out.iter_mut().enumerate() {
        let fx = ((x as f32 - 0.5) * 0.5).clamp(0.0, max_fx);
        let x0 = fx as usize;
        let x1 = (x0 + 1).min(hw - 1);
        let tx = fx - x0 as f32;
        let top = r0[x0] + (r0[x1] - r0[x0]) * tx;
        let bot = r1[x0] + (r1[x1] - r1[x0]) * tx;
        *slot = top + (bot - top) * ty;
    }
}

/// Halo-suppressed mid-radius local contrast delta in Oklab lightness space (`[-0.12, +0.12]`).
/// Peaks in midtones, vanishes at pure black (`0`) and pure white (`1`), and suppresses high-contrast
/// step edges (panel borders / speech-bubble outlines) to prevent E-Ink haloing.
#[inline]
pub(crate) fn clarity_lightness_delta(y: f32, yb: f32, strength: f32) -> f32 {
    let detail = y - yb;
    let abs_d = detail.abs();
    let halo_guard = 1.0 - smoothstep(0.14, 0.34, abs_d);
    let clamped = detail.clamp(-0.18, 0.18);
    let mid_weight = 4.0 * y * (1.0 - y);
    strength * clamped * halo_guard * mid_weight
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn enhance_pixel_oklab_scalar(
    r0: u8,
    g0: u8,
    b0: u8,
    blur_val: Option<f32>,
    params: RgbEnhanceParams,
    kaleido: Option<KaleidoColorParams>,
    has_paper: bool,
    eotf: &[f32; 256],
) -> (f32, f32, f32) {
    let (mut ok_l, mut ok_a, mut ok_b) =
        linear_srgb_to_oklab(eotf[r0 as usize], eotf[g0 as usize], eotf[b0 as usize]);
    if has_paper {
        let c = (ok_a * ok_a + ok_b * ok_b).sqrt();
        let w_p = smoothstep(0.58, 0.86, ok_l)
            * (1.0 - smoothstep(0.11, 0.22, c))
            * params.paper_cast.strength;
        if w_p > 1e-4 {
            ok_a -= params.paper_cast.paper_a * w_p;
            ok_b -= params.paper_cast.paper_b * w_p;
            ok_l = (ok_l + 0.04 * w_p * smoothstep(0.76, 0.92, ok_l)).min(1.0);
        }
    }
    if let Some(yb) = blur_val {
        let luma =
            (0.299 * f32::from(r0) + 0.587 * f32::from(g0) + 0.114 * f32::from(b0)) * (1.0 / 255.0);
        let delta = clarity_lightness_delta(luma, yb, params.clarity_strength);
        ok_l = (ok_l + delta * 0.85).clamp(0.0, 1.0);
    }
    if let Some(kp) = kaleido
        && !(r0 == g0 && g0 == b0)
    {
        return enhance_oklab_pixel(ok_l, ok_a, ok_b, kp);
    }
    (ok_l, ok_a, ok_b)
}

/// Run the fused RGB enhancement pipeline on CPU (exact reference matching our WGSL GPU shader).
pub fn enhance_rgb_cpu(rgb: &mut RgbImage, params: RgbEnhanceParams) {
    if params.is_noop() {
        return;
    }
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    if w == 0 || h == 0 {
        return;
    }
    if params.chroma_denoise {
        cross_bilateral_chroma_rgb_cpu(rgb);
    }
    if !params.has_core_enhance() {
        if params.equiluminant_pop {
            equiluminant_luma_pop_rgb_cpu(rgb);
        }
        return;
    }

    let blurred_half = params
        .needs_clarity_blur()
        .then(|| compute_blurred_luma_half_rgb(rgb));
    let mut blur_row_buf = if blurred_half.is_some() {
        vec![0.0f32; w]
    } else {
        Vec::new()
    };
    let kaleido =
        KaleidoColorParams::for_profile_scaled(params.color_profile, params.adaptive_vibrance);
    let gamma_exp = params.gamma_exponent();
    let has_gamma = (gamma_exp - 1.0).abs() > 1e-4;
    let has_paper = params.paper_cast.strength > 0.001
        && (params.paper_cast.paper_a.abs() > 1e-4 || params.paper_cast.paper_b.abs() > 1e-4);

    let eotf = srgb_u8_to_linear_lut();
    let oetf = linear_to_srgb_lut();
    let mut gamma_lut = [0u8; 256];
    if has_gamma {
        for (i, slot) in gamma_lut.iter_mut().enumerate() {
            let norm = i as f32 / 255.0;
            *slot = (norm.powf(gamma_exp) * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        gamma_lut[0] = 0;
        gamma_lut[255] = 255;
    }

    let raw = rgb.as_mut();
    let stride = w * 3;
    let gamma_lut_opt = has_gamma.then_some(&gamma_lut);
    for y_idx in 0..h {
        let row = &mut raw[y_idx * stride..(y_idx + 1) * stride];
        let blur_row = if let Some((ref half, hw, hh)) = blurred_half {
            upsample_blurred_row(half, hw, hh, y_idx, &mut blur_row_buf);
            Some(blur_row_buf.as_slice())
        } else {
            None
        };
        if params.soft_proof == PreviewSoftProof::Off
            && crate::simd::enhance_rgb_row_simd(
                row,
                blur_row,
                params,
                kaleido,
                has_paper,
                gamma_lut_opt,
            )
        {
            continue;
        }
        for x_idx in 0..w {
            let o = x_idx * 3;
            let (r0, g0, b0) = (row[o], row[o + 1], row[o + 2]);
            if params.soft_proof == PreviewSoftProof::Off
                && ((r0 == 0 && g0 == 0 && b0 == 0) || (r0 == 255 && g0 == 255 && b0 == 255))
            {
                continue;
            }
            let (ok_l, ok_a, ok_b) = enhance_pixel_oklab_scalar(
                r0,
                g0,
                b0,
                blur_row.map(|b| b[x_idx]),
                params,
                kaleido,
                has_paper,
                eotf,
            );
            let (or, og, ob) = oklab_to_linear_srgb_gamut_clipped(ok_l, ok_a, ok_b);
            let mut sr = linear_to_srgb_u8(or, oetf);
            let mut sg = linear_to_srgb_u8(og, oetf);
            let mut sb = linear_to_srgb_u8(ob, oetf);
            if let Some(glut) = gamma_lut_opt {
                sr = glut[sr as usize];
                sg = glut[sg as usize];
                sb = glut[sb as usize];
            }
            match params.soft_proof {
                PreviewSoftProof::Off => {
                    row[o] = sr;
                    row[o + 1] = sg;
                    row[o + 2] = sb;
                }
                PreviewSoftProof::Kaleido3 => {
                    let (gr, gg, gb) = linear_srgb_to_oklab(
                        eotf[sr as usize],
                        eotf[sg as usize],
                        eotf[sb as usize],
                    );
                    let cfa = if ((x_idx + y_idx) & 1) == 0 {
                        0.008
                    } else {
                        -0.008
                    };
                    let pl = (0.255 + gr * (0.905 - 0.255) + cfa).clamp(0.0, 1.0);
                    let (kr, kg, kb) =
                        oklab_to_linear_srgb_gamut_clipped(pl, gg * 0.44, gb * 0.44 + 0.004);
                    row[o] = linear_to_srgb_u8(kr, oetf);
                    row[o + 1] = linear_to_srgb_u8(kg, oetf);
                    row[o + 2] = linear_to_srgb_u8(kb, oetf);
                }
                PreviewSoftProof::Carta16 => {
                    let lin_y = 0.2126 * eotf[sr as usize]
                        + 0.7152 * eotf[sg as usize]
                        + 0.0722 * eotf[sb as usize];
                    let sy = linear_to_srgb_u8(lin_y, oetf);
                    let level = ((u16::from(sy) * 15 + 127) / 255) as f32 / 15.0;
                    row[o] = (32.0 + level * (234.0 - 32.0)).round() as u8;
                    row[o + 1] = (34.0 + level * (234.0 - 34.0)).round() as u8;
                    row[o + 2] = (32.0 + level * (226.0 - 32.0)).round() as u8;
                }
            }
        }
    }
    if params.equiluminant_pop {
        equiluminant_luma_pop_rgb_cpu(rgb);
    }
}

/// Unified GPU-accelerated (with automatic silent SIMD CPU fallback) fused RGB enhancement pass.
pub fn enhance_rgb_fast(rgb: &mut RgbImage, params: RgbEnhanceParams) {
    if params.is_noop() {
        return;
    }
    if crate::gpu::try_enhance_rgb_gpu(rgb, params) {
        return;
    }
    enhance_rgb_cpu(rgb, params);
}

/// Apply mid-radius local contrast (Clarity) to an 8-bit grayscale continuous-tone manga/comic
/// page while leaving crisp black ink and clean white paper strictly untouched.
pub fn apply_clarity_luma(luma: &mut [u8], width: u32, height: u32, strength: f32) {
    let (w, h) = (width as usize, height as usize);
    if strength <= 0.001 || w < 32 || h < 32 || luma.len() != w.saturating_mul(h) {
        return;
    }
    if crate::gpu::try_clarity_luma_gpu(luma, width, height, strength) {
        return;
    }
    apply_clarity_luma_cpu(luma, width, height, strength);
}

/// CPU reference implementation for grayscale Clarity (matches GPU WGSL pass within <= 1 LSB).
pub fn apply_clarity_luma_cpu(luma: &mut [u8], width: u32, height: u32, strength: f32) {
    let (w, h) = (width as usize, height as usize);
    if strength <= 0.001 || w < 32 || h < 32 || luma.len() != w.saturating_mul(h) {
        return;
    }
    let hw = w.div_ceil(2);
    let hh = h.div_ceil(2);
    let mut buf_a = vec![0.0f32; hw * hh];
    let scale = 0.25 / 255.0;
    for hy in 0..hh {
        let y0 = (hy * 2).min(h - 1);
        let y1 = (y0 + 1).min(h - 1);
        let row0 = &luma[y0 * w..(y0 + 1) * w];
        let row1 = &luma[y1 * w..(y1 + 1) * w];
        let dst = &mut buf_a[hy * hw..(hy + 1) * hw];
        for (hx, slot) in dst.iter_mut().enumerate() {
            let x0 = (hx * 2).min(w - 1);
            let x1 = (x0 + 1).min(w - 1);
            let s = u32::from(row0[x0])
                + u32::from(row0[x1])
                + u32::from(row1[x0])
                + u32::from(row1[x1]);
            *slot = (s as f32) * scale;
        }
    }
    let mut buf_b = vec![0.0f32; hw * hh];
    box_blur_h_f32(&buf_a, &mut buf_b, hw, hh, CLARITY_HALF_RADIUS);
    box_blur_v_f32(&buf_b, &mut buf_a, hw, hh, CLARITY_HALF_RADIUS);
    box_blur_h_f32(&buf_a, &mut buf_b, hw, hh, CLARITY_HALF_RADIUS);
    box_blur_v_f32(&buf_b, &mut buf_a, hw, hh, CLARITY_HALF_RADIUS);

    let mut blur_row = vec![0.0f32; w];
    for y_idx in 0..h {
        upsample_blurred_row(&buf_a, hw, hh, y_idx, &mut blur_row);
        let row = &mut luma[y_idx * w..(y_idx + 1) * w];
        for (px, &yb) in row.iter_mut().zip(blur_row.iter()) {
            let v = *px;
            if v <= 12 || v >= 244 {
                continue;
            }
            let y = f32::from(v) * (1.0 / 255.0);
            let delta = clarity_lightness_delta(y, yb, strength);
            *px = ((y + delta) * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
}

/// E-Ink-calibrated non-linear ink darkening LUT: subtly deepens soft anti-aliased ink shadows
/// (`8..76`) toward crisp E-Ink carbon black while keeping midtone screentones (`96..220`) and
/// white paper (`240..255`) virtually unchanged.
fn eink_ink_curve_lut() -> &'static [u8; 256] {
    static LUT: OnceLock<[u8; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = [0u8; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let x = i as f32 / 255.0;
            // Smooth shadow bell peaking around x = 0.16 (luma ~40), zero at x=0 and x >= 0.38 (~96).
            let shadow_bell = smoothstep(0.0, 0.14, x) * (1.0 - smoothstep(0.18, 0.40, x));
            let darkened = (x - 0.055 * shadow_bell).clamp(0.0, 1.0);
            *slot = (darkened * 255.0).round() as u8;
        }
        t[0] = 0;
        t[255] = 255;
        t
    })
}

/// Apply the E-Ink-calibrated ink darkening curve to an 8-bit grayscale manga/line-art page
/// in one LUT pass. Automatically skips continuous-tone B&W photographs/washes that lack both
/// bright white paper (`>= 240`) and crisp dark ink (`<= 28`).
pub fn apply_eink_ink_curve_luma(luma: &mut [u8]) -> bool {
    crate::simd::apply_eink_ink_curve_simd(luma, eink_ink_curve_lut())
}
