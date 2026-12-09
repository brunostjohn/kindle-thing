//! CPU reference & parameters for the fused B&W comic/manga polish pass (Conditional 3×3
//! Despeckle + Semantic 3-Layer Ink/Text Weight + E-Ink Carta Reflectance Curve + Screentone-Safe
//! Sharpen + Pre-Compression Dead-Zone Conditioning). Exact 0–1 LSB match to `LUMA_POLISH_WGSL`.

use super::oklab::smoothstep;
use kt_core::settings::InkWeight;

#[derive(Clone, Copy, Debug, Default)]
pub struct LumaPolishParams {
    pub despeckle: bool,
    pub carta_curve: bool,
    pub ink_weight: InkWeight,
    pub sharpen_amount: f32,
    pub deadzone_snap: bool,
}

impl LumaPolishParams {
    pub fn is_noop(self) -> bool {
        !self.despeckle
            && !self.carta_curve
            && self.ink_weight == InkWeight::Off
            && (!self.sharpen_amount.is_finite() || self.sharpen_amount <= 0.001)
            && !self.deadzone_snap
    }
}

/// Fast sampled check: returns `true` if a B&W page has substantial white paper (`>= 22%` pixels
/// `>= 235`) and dark ink (`>= 1%` pixels `<= 40`), so dark/noir/flashback pages are NEVER
/// darkened by the Carta reflectance curve.
pub fn is_light_paper_bw_page(luma: &[u8]) -> bool {
    if luma.len() < 1024 {
        return false;
    }
    let step = (luma.len() / 16_384).max(1);
    let (mut bright, mut dark, mut total) = (0usize, 0usize, 0usize);
    for &v in luma.iter().step_by(step) {
        total += 1;
        if v >= 235 {
            bright += 1;
        } else if v <= 40 {
            dark += 1;
        }
    }
    total > 0 && bright * 100 >= total * 22 && dark * 100 >= total
}

/// Ultra-fast (~0.05 ms) strided check for periodic 2D halftone dot / screentone activity on B&W
/// manga & Ben-Day Western comic pages. Returns `true` when >= 1.2% of sampled interior pixels
/// show simultaneous horizontal and vertical 2D dot oscillation, gating the GPU 2D-FFT screentone
/// peak notcher so clean line-art pages pay zero FFT overhead.
pub fn has_screentone_activity(luma: &[u8], w: u32, h: u32) -> bool {
    let (wu, hu) = (w as usize, h as usize);
    if wu < 64 || hu < 64 || luma.len() != wu.saturating_mul(hu) {
        return false;
    }
    let step_y = (hu / 96).max(2);
    let step_x = (wu / 96).max(2);
    let mut dots = 0usize;
    let mut total = 0usize;
    let mut y = 2;
    while y + 2 < hu {
        let up = &luma[(y - 1) * wu..y * wu];
        let mid = &luma[y * wu..(y + 1) * wu];
        let dn = &luma[(y + 1) * wu..(y + 2) * wu];
        let mut x = 2;
        while x + 2 < wu {
            total += 1;
            let p = i32::from(mid[x]);
            let l = i32::from(mid[x - 1]);
            let r = i32::from(mid[x + 1]);
            let u = i32::from(up[x]);
            let d = i32::from(dn[x]);
            if (p - l) * (p - r) > 0
                && (l - r).abs() < 32
                && (p - u) * (p - d) > 0
                && (u - d).abs() < 32
            {
                let lo = p.min(l).min(r).min(u).min(d);
                let hi = p.max(l).max(r).max(u).max(d);
                if hi - lo >= 36 {
                    dots += 1;
                }
            }
            x += step_x;
        }
        y += step_y;
    }
    total > 0 && dots * 1000 >= total * 12
}

/// Exact CPU fallback for `LUMA_POLISH_WGSL` (matches GPU shader within <= 1 LSB).
pub fn polish_luma_cpu(luma: &mut [u8], w: u32, h: u32, params: LumaPolishParams) {
    let (wu, hu) = (w as usize, h as usize);
    if params.is_noop() || wu < 3 || hu < 3 || luma.len() != wu.saturating_mul(hu) {
        return;
    }
    // 3-row L1-resident ring buffer (~4–6 KB instead of a 2–8 MB `luma.to_vec()` clone!).
    let mut ring = vec![0u8; 3 * wu];
    ring[..wu].copy_from_slice(&luma[..wu]);
    ring[wu..2 * wu].copy_from_slice(&luma[wu..2 * wu]);
    let ink_q = (params.ink_weight.strength() * 4096.0).round() as i32;
    let sharp_q = if params.sharpen_amount.is_finite() && params.sharpen_amount > 0.001 {
        (params.sharpen_amount.clamp(0.0, 64.0) * 4096.0).round() as i32
    } else {
        0
    };

    for y in 0..hu {
        if y + 1 < hu && y >= 1 {
            let slot = ((y + 1) % 3) * wu;
            ring[slot..slot + wu].copy_from_slice(&luma[(y + 1) * wu..(y + 2) * wu]);
        }
        let ym = y.saturating_sub(1);
        let yp = (y + 1).min(hu - 1);
        let ou = (ym % 3) * wu;
        let om = (y % 3) * wu;
        let od = (yp % 3) * wu;
        let r_up = &ring[ou..ou + wu];
        let r_mid = &ring[om..om + wu];
        let r_dn = &ring[od..od + wu];
        let dst_row = &mut luma[y * wu..(y + 1) * wu];

        for x in 0..wu {
            let xm = x.saturating_sub(1);
            let xp = (x + 1).min(wu - 1);
            let p00 = i32::from(r_up[xm]);
            let p10 = i32::from(r_up[x]);
            let p20 = i32::from(r_up[xp]);
            let p01 = i32::from(r_mid[xm]);
            let mut p = i32::from(r_mid[x]);
            let p21 = i32::from(r_mid[xp]);
            let p02 = i32::from(r_dn[xm]);
            let p12 = i32::from(r_dn[x]);
            let p22 = i32::from(r_dn[xp]);

            let min_c = p10.min(p12).min(p01.min(p21));
            let max_c = p10.max(p12).max(p01.max(p21));
            let min_d = p00.min(p20).min(p02.min(p22));
            let max_d = p00.max(p20).max(p02.max(p22));
            let min8 = min_c.min(min_d);
            let max8 = max_c.max(max_d);

            if params.despeckle && (p + 60 < min8 || p > max8 + 60) {
                let avg8 = (p00 + p10 + p20 + p01 + p21 + p02 + p12 + p22 + 4) >> 3;
                p = avg8.clamp(min8, max8);
            }

            if ink_q > 0 && p > 8 && p < 236 {
                let min9 = p.min(min8);
                let max9 = p.max(max8);
                let rng = max9 - min9;
                let osc_x = (p - p01) * (p - p21) > 0 && (p01 - p21).abs() < 28;
                let osc_y = (p - p10) * (p - p12) > 0 && (p10 - p12).abs() < 28;
                let is_halftone = osc_x && osc_y && rng >= 40;
                if !is_halftone && max9 >= 180 && min9 <= 110 && rng >= 65 {
                    let drop = (p - min_c).max(0);
                    let delta = (drop * ink_q + 2048) >> 12;
                    p = (p - delta).clamp(min9, p);
                }
            }

            if params.carta_curve && p > 0 && p < 245 {
                let yn = p as f32 * (1.0 / 255.0);
                let bell = smoothstep(0.03, 0.22, yn) * (1.0 - smoothstep(0.58, 0.92, yn));
                let curved = (yn - 0.048 * bell).clamp(0.0, 1.0);
                p = (curved * 255.0 + 0.5) as i32;
            }

            if sharp_q > 0 && p > 4 && p < 251 {
                let blur =
                    (p00 + 2 * p10 + p20 + 2 * p01 + 4 * p + 2 * p21 + p02 + 2 * p12 + p22 + 8)
                        >> 4;
                let diff = p - blur;
                if diff.abs() >= 2 {
                    let osc_x = (p - p01) * (p - p21) > 0 && (p01 - p21).abs() < 28;
                    let osc_y = (p - p10) * (p - p12) > 0 && (p10 - p12).abs() < 28;
                    if !(osc_x && osc_y) {
                        let adj = (diff * sharp_q + 2048) >> 12;
                        p = (p + adj).clamp(0, 255);
                    }
                }
            }

            if params.deadzone_snap {
                if p >= 246 && min_c >= 238 {
                    p = 255;
                } else if p <= 10 && max_c <= 18 {
                    p = 0;
                }
            }

            dst_row[x] = p.clamp(0, 255) as u8;
        }
    }
}
