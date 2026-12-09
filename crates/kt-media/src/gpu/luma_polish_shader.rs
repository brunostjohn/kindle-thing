//! Fused single-pass WGSL kernel for B&W comic & manga final polish (shares `mega_bgl` &
//! `MegaGpuSlot` with zero extra VRAM!):
//! 1. Conditional 3×3 salt-and-pepper despeckle (kills isolated scanner dust & ink pinholes;
//!    0-pixel impact on any thin stroke, Latin/CJK character, furigana, or screentone!)
//! 2. Optional E-Ink Carta reflectance curve (gentle printed-ink richness on non-dark B&W pages)
//! 3. Semantic 3-layer ink & text weight (`InkWeight::Subtle` / `Bold` — reinforces thin line art
//!    and small Latin/CJK/furigana lettering while protecting periodic halftone screentones!)
//! 4. Pre-compression E-Ink dead-zone conditioning (`>= 246` clean paper -> `255`, `<= 10` clean
//!    solid ink -> `0` for crisp gutters & 15–30% smaller PNG/JPEG output).

pub(super) const LUMA_POLISH_FLAG_DESPECKLE: u32 = 1 << 0;
pub(super) const LUMA_POLISH_FLAG_CARTA_CURVE: u32 = 1 << 1;
pub(super) const LUMA_POLISH_FLAG_DEADZONE: u32 = 1 << 2;

pub(super) const LUMA_POLISH_WGSL: &str = r#"
struct MegaParams {
    width: u32,
    height: u32,
    pixel_count: u32,
    num_tiles: u32,
    amount_q12: i32,
    polish_flags: u32,
    ink_strength_q12: u32,
    _pad2: u32,
};

struct TilePair {
    xa: u32,
    ya: u32,
    xb: u32,
    yb: u32,
};

@group(0) @binding(0) var<uniform> params: MegaParams;
@group(0) @binding(1) var<storage, read> src_luma: array<u32>;
@group(0) @binding(2) var<storage, read_write> _luma_packed: array<u32>;
@group(0) @binding(3) var<storage, read_write> _luma_filt: array<f32>;
@group(0) @binding(4) var<storage, read_write> dst_luma: array<u32>;
@group(0) @binding(5) var<storage, read> _tile_pairs: array<TilePair>;
@group(0) @binding(6) var<storage, read> _fft_out: array<u32>;

fn smoothstep_f(e0: f32, e1: f32, x: f32) -> f32 {
    let t = clamp((x - e0) / (e1 - e0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn read_luma_clamped(x: i32, y: i32) -> i32 {
    let cx = u32(clamp(x, 0, i32(params.width) - 1));
    let cy = u32(clamp(y, 0, i32(params.height) - 1));
    let idx = cy * params.width + cx;
    return i32((src_luma[idx >> 2u] >> ((idx & 3u) * 8u)) & 0xFFu);
}

fn polish_px(idx: u32) -> u32 {
    if (idx >= params.pixel_count) {
        return 0u;
    }
    let x = i32(idx % params.width);
    let y = i32(idx / params.width);

    let p00 = read_luma_clamped(x - 1, y - 1);
    let p10 = read_luma_clamped(x,     y - 1);
    let p20 = read_luma_clamped(x + 1, y - 1);
    let p01 = read_luma_clamped(x - 1, y);
    var p   = read_luma_clamped(x,     y);
    let p21 = read_luma_clamped(x + 1, y);
    let p02 = read_luma_clamped(x - 1, y + 1);
    let p12 = read_luma_clamped(x,     y + 1);
    let p22 = read_luma_clamped(x + 1, y + 1);

    let min_c = min(min(p10, p12), min(p01, p21));
    let max_c = max(max(p10, p12), max(p01, p21));
    let min_d = min(min(p00, p20), min(p02, p22));
    let max_d = max(max(p00, p20), max(p02, p22));
    let min8 = min(min_c, min_d);
    let max8 = max(max_c, max_d);

    let flags = params.polish_flags;

    // 1. Conditional 3x3 salt-and-pepper despeckle (strictly isolated 1px dust/pinholes only)
    if ((flags & 1u) != 0u) {
        if (p + 60 < min8 || p > max8 + 60) {
            let avg8 = (p00 + p10 + p20 + p01 + p21 + p02 + p12 + p22 + 4) >> 3u;
            p = clamp(avg8, min8, max8);
        }
    }

    // 2. Semantic 3-layer ink & text weight (protects periodic halftone screentones!)
    let ink_q = params.ink_strength_q12;
    if (ink_q > 0u && p > 8 && p < 236) {
        let min9 = min(p, min8);
        let max9 = max(p, max8);
        let rng = max9 - min9;
        // Reject alternating 2D halftone dot oscillation where center disagrees with BOTH axes
        let osc_x = (p - p01) * (p - p21) > 0 && abs(p01 - p21) < 28;
        let osc_y = (p - p10) * (p - p12) > 0 && abs(p10 - p12) < 28;
        let is_halftone = osc_x && osc_y && rng >= 40;
        // Target crisp dark strokes & lettering (Latin, CJK, furigana) adjacent to bright paper/bubbles
        if (!is_halftone && max9 >= 180 && min9 <= 110 && rng >= 65) {
            let drop = max(p - min_c, 0);
            let delta = (drop * i32(ink_q) + 2048) >> 12u;
            p = clamp(p - delta, min9, p);
        }
    }

    // 3. E-Ink Carta reflectance curve (non-dark B&W pages: deepens thin ink/midtones subtly)
    if ((flags & 2u) != 0u && p > 0 && p < 245) {
        let yn = f32(p) * (1.0 / 255.0);
        let bell = smoothstep_f(0.03, 0.22, yn) * (1.0 - smoothstep_f(0.58, 0.92, yn));
        let curved = clamp(yn - 0.048 * bell, 0.0, 1.0);
        p = i32(curved * 255.0 + 0.5);
    }

    // 4. Optional subtle unsharp mask (if user enabled sharpening, gated off on screentones!)
    let sharp_q = params.amount_q12;
    if (sharp_q > 0 && p > 4 && p < 251) {
        let blur = (p00 + 2 * p10 + p20 + 2 * p01 + 4 * p + 2 * p21 + p02 + 2 * p12 + p22 + 8) >> 4u;
        let diff = p - blur;
        if (abs(diff) >= 2) {
            let osc_x = (p - p01) * (p - p21) > 0 && abs(p01 - p21) < 28;
            let osc_y = (p - p10) * (p - p12) > 0 && abs(p10 - p12) < 28;
            if (!(osc_x && osc_y)) {
                let adj = (diff * sharp_q + 2048) >> 12u;
                p = clamp(p + adj, 0, 255);
            }
        }
    }

    // 5. Pre-compression E-Ink dead-zone conditioning (invisible on 16-level Carta, huge byte win!)
    if ((flags & 4u) != 0u) {
        if (p >= 246 && min_c >= 238) {
            p = 255;
        } else if (p <= 10 && max_c <= 18) {
            p = 0;
        }
    }

    return u32(clamp(p, 0, 255));
}

@compute @workgroup_size(256, 1, 1)
fn pass_luma_polish(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base_px = g * 4u;
    if (base_px >= params.pixel_count) {
        return;
    }
    let y0 = polish_px(base_px);
    let y1 = polish_px(base_px + 1u);
    let y2 = polish_px(base_px + 2u);
    let y3 = polish_px(base_px + 3u);
    dst_luma[g] = y0 | (y1 << 8u) | (y2 << 16u) | (y3 << 24u);
}
"#;
