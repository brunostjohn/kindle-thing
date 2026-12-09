//! WGSL compute kernels for Kaleido 3 optical pre- & post-processing fused directly into the
//! single-submission GPU mega-pipeline (shares `mega_bgl` — zero extra buffers or readbacks):
//!
//! - `pass_chroma_denoise_rgb`: 3×3 luma-guided edge-stopping cross-bilateral filter on `Cb, Cr`
//!   ONLY (run *before* Oklab Vivid) matching [`crate::filters::cross_bilateral_chroma_rgb_cpu`].
//! - `pass_equiluminant_pop_rgb`: 4-connected equiluminant chroma-edge luminance micro-separation
//!   (run *after* Oklab Vivid) matching [`crate::filters::equiluminant_luma_pop_rgb_cpu`].

use super::enhance_shader::GpuEnhanceUniforms;
use crate::filters::{clarity::RgbEnhanceParams, oklab::KaleidoColorParams};
use kt_core::settings::PreviewSoftProof;

const CLARITY_HALF_RADIUS: u32 = 6;

pub(super) fn build_enhance_uniforms(
    w: u32,
    h: u32,
    px_count: usize,
    enhance: RgbEnhanceParams,
) -> GpuEnhanceUniforms {
    let kaleido =
        KaleidoColorParams::for_profile_scaled(enhance.color_profile, enhance.adaptive_vibrance);
    let gamma_exp = enhance.gamma_exponent();
    let has_clarity = enhance.needs_clarity_blur();
    let has_kaleido = kaleido.is_some();
    let has_gamma = (gamma_exp - 1.0).abs() > 1e-4;
    let has_paper = enhance.paper_cast.strength > 0.001
        && (enhance.paper_cast.paper_a.abs() > 1e-4 || enhance.paper_cast.paper_b.abs() > 1e-4);
    let flags = u32::from(has_clarity)
        | (u32::from(has_kaleido) << 1)
        | (u32::from(has_gamma) << 2)
        | (u32::from(has_paper) << 3);
    let kp = kaleido.unwrap_or(KaleidoColorParams {
        vibrance_boost: 0.0,
        shadow_lift: 0.0,
        midtone_contrast: 0.0,
    });
    GpuEnhanceUniforms {
        width: w,
        height: h,
        pixel_count: px_count as u32,
        blur_radius: CLARITY_HALF_RADIUS,
        vibrance_boost: kp.vibrance_boost,
        shadow_lift: kp.shadow_lift,
        midtone_contrast: kp.midtone_contrast,
        clarity_strength: enhance.clarity_strength,
        gamma_exp,
        paper_a: enhance.paper_cast.paper_a,
        paper_b: enhance.paper_cast.paper_b,
        paper_strength: enhance.paper_cast.strength,
        soft_proof_mode: match enhance.soft_proof {
            PreviewSoftProof::Off => 0,
            PreviewSoftProof::Kaleido3 => 1,
            PreviewSoftProof::Carta16 => 2,
        },
        flags,
        sharpen_amount: 0.0,
        _pad1: 0,
    }
}

pub(super) fn build_luma_clarity_uniforms(
    w: u32,
    h: u32,
    px_count: usize,
    strength: f32,
) -> GpuEnhanceUniforms {
    GpuEnhanceUniforms {
        width: w,
        height: h,
        pixel_count: px_count as u32,
        blur_radius: CLARITY_HALF_RADIUS,
        vibrance_boost: 0.0,
        shadow_lift: 0.0,
        midtone_contrast: 0.0,
        clarity_strength: strength,
        gamma_exp: 1.0,
        paper_a: 0.0,
        paper_b: 0.0,
        paper_strength: 0.0,
        soft_proof_mode: 0,
        flags: 1,
        sharpen_amount: 0.0,
        _pad1: 0,
    }
}

pub(super) const KALEIDO_OPT_WGSL: &str = r#"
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

@group(0) @binding(0) var<uniform> params: MegaParams;
@group(0) @binding(1) var<storage, read> src_rgb: array<u32>;
@group(0) @binding(2) var<storage, read_write> _luma_packed: array<u32>;
@group(0) @binding(3) var<storage, read_write> _luma_filt: array<f32>;
@group(0) @binding(4) var<storage, read_write> dst_rgb: array<u32>;

fn read_rgb_u8(byte_off: u32) -> u32 {
    return (src_rgb[byte_off >> 2u] >> ((byte_off & 3u) * 8u)) & 0xFFu;
}

fn read_px_clamped(x: i32, y: i32) -> vec3<u32> {
    let cx = u32(clamp(x, 0, i32(params.width) - 1));
    let cy = u32(clamp(y, 0, i32(params.height) - 1));
    let bo = (cy * params.width + cx) * 3u;
    return vec3<u32>(read_rgb_u8(bo), read_rgb_u8(bo + 1u), read_rgb_u8(bo + 2u));
}

fn rgb_to_ycbcr(p: vec3<u32>) -> vec3<f32> {
    let r = f32(p.x);
    let g = f32(p.y);
    let b = f32(p.z);
    return vec3<f32>(
        0.299 * r + 0.587 * g + 0.114 * b,
        -0.168736 * r - 0.331264 * g + 0.5 * b,
        0.5 * r - 0.418688 * g - 0.081312 * b
    );
}

fn ycbcr_to_rgb_u32(y: f32, cb: f32, cr: f32) -> vec3<u32> {
    let r = u32(clamp(floor(y + 1.402 * cr + 0.5), 0.0, 255.0));
    let g = u32(clamp(floor(y - 0.344136 * cb - 0.714136 * cr + 0.5), 0.0, 255.0));
    let b = u32(clamp(floor(y + 1.772 * cb + 0.5), 0.0, 255.0));
    return vec3<u32>(r, g, b);
}

fn smoothstep_f(e0: f32, e1: f32, x: f32) -> f32 {
    let t = clamp((x - e0) / (e1 - e0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn denoise_chroma_px(idx: u32) -> vec3<u32> {
    if (idx >= params.pixel_count) {
        return vec3<u32>(0u);
    }
    let x = i32(idx % params.width);
    let y = i32(idx / params.width);
    let c = read_px_clamped(x, y);
    if (c.x == c.y && c.y == c.z) {
        return c;
    }
    let ycc = rgb_to_ycbcr(c);
    var w_sum = 4.0;
    var cb_sum = ycc.y * 4.0;
    var cr_sum = ycc.z * 4.0;

    for (var dy = -1; dy <= 1; dy = dy + 1) {
        for (var dx = -1; dx <= 1; dx = dx + 1) {
            if (dx == 0 && dy == 0) {
                continue;
            }
            let sw = select(1.0, 2.0, dx == 0 || dy == 0);
            let n_ycc = rgb_to_ycbcr(read_px_clamped(x + dx, y + dy));
            let d_y = abs(n_ycc.x - ycc.x);
            if (d_y >= 18.0) {
                continue;
            }
            let d_c = abs(n_ycc.y - ycc.y) + abs(n_ycc.z - ycc.z);
            if (d_c >= 36.0) {
                continue;
            }
            let wt = sw * ((18.0 - d_y) * (1.0 / 18.0)) * ((36.0 - d_c) * (1.0 / 36.0));
            w_sum = w_sum + wt;
            cb_sum = cb_sum + n_ycc.y * wt;
            cr_sum = cr_sum + n_ycc.z * wt;
        }
    }

    let c_in = max(abs(ycc.y), abs(ycc.z));
    let filt_blend = smoothstep_f(0.5, 2.5, c_in);
    let cb_out = ycc.y + (cb_sum / w_sum - ycc.y) * filt_blend;
    let cr_out = ycc.z + (cr_sum / w_sum - ycc.z) * filt_blend;
    let c_mag = max(abs(cb_out), abs(cr_out));
    let near_end = min(smoothstep_f(240.0, 248.0, ycc.x) + (1.0 - smoothstep_f(10.0, 18.0, ycc.x)), 1.0);
    let keep_c = 1.0 - near_end * (1.0 - smoothstep_f(1.2, 2.8, c_mag));
    let cb_final = cb_out * keep_c;
    let cr_final = cr_out * keep_c;
    var y_anchor = ycc.x;
    if (keep_c < 0.01) {
        y_anchor = ycc.x + (255.0 - ycc.x) * smoothstep_f(250.0, 253.0, ycc.x)
            - ycc.x * (1.0 - smoothstep_f(2.0, 5.0, ycc.x));
    }
    return ycbcr_to_rgb_u32(y_anchor, cb_final, cr_final);
}

@compute @workgroup_size(256, 1, 1)
fn pass_chroma_denoise_rgb(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base_px = g * 4u;
    if (base_px >= params.pixel_count) {
        return;
    }
    let p0 = denoise_chroma_px(base_px);
    let p1 = denoise_chroma_px(base_px + 1u);
    let p2 = denoise_chroma_px(base_px + 2u);
    let p3 = denoise_chroma_px(base_px + 3u);
    let out_idx = g * 3u;
    dst_rgb[out_idx] = p0.x | (p0.y << 8u) | (p0.z << 16u) | (p1.x << 24u);
    dst_rgb[out_idx + 1u] = p1.y | (p1.z << 8u) | (p2.x << 16u) | (p2.y << 24u);
    dst_rgb[out_idx + 2u] = p2.z | (p3.x << 8u) | (p3.y << 16u) | (p3.z << 24u);
}

fn equiluminant_pop_px(idx: u32) -> vec3<u32> {
    if (idx >= params.pixel_count) {
        return vec3<u32>(0u);
    }
    let x = i32(idx % params.width);
    let y = i32(idx / params.width);
    let c = read_px_clamped(x, y);
    if ((c.x == 0u && c.y == 0u && c.z == 0u) || (c.x == 255u && c.y == 255u && c.z == 255u)) {
        return c;
    }
    let ycc = rgb_to_ycbcr(c);
    let yu = rgb_to_ycbcr(read_px_clamped(x, y - 1));
    let yd = rgb_to_ycbcr(read_px_clamped(x, y + 1));
    let yl = rgb_to_ycbcr(read_px_clamped(x - 1, y));
    let yr = rgb_to_ycbcr(read_px_clamped(x + 1, y));

    let y_avg = 0.25 * (yu.x + yd.x + yl.x + yr.x);
    let cb_avg = 0.25 * (yu.y + yd.y + yl.y + yr.y);
    let cr_avg = 0.25 * (yu.z + yd.z + yl.z + yr.z);

    let chroma_edge = abs(ycc.y - cb_avg) + abs(ycc.z - cr_avg);
    if (chroma_edge <= 14.0) {
        return c;
    }
    let dy = ycc.x - y_avg;
    let abs_dy = abs(dy);
    if (abs_dy >= 26.0) {
        return c;
    }

    let w_chroma = smoothstep_f(14.0, 42.0, chroma_edge);
    let w_equiluma = 1.0 - smoothstep_f(12.0, 26.0, abs_dy);
    let y_norm = ycc.x * (1.0 / 255.0);
    let mid_guard = clamp(4.0 * y_norm * (1.0 - y_norm), 0.0, 1.0);
    let weight = w_chroma * w_equiluma * mid_guard;
    if (weight <= 1e-4) {
        return c;
    }

    let t_dy = smoothstep_f(0.75, 2.5, abs_dy);
    let dy_term = select(-7.5, 7.5, dy >= 0.0);
    var hk_term = 0.0;
    if (t_dy < 0.999) {
        let cc = sqrt(ycc.y * ycc.y + ycc.z * ycc.z);
        let c_avg = 0.25 * (
            sqrt(yu.y * yu.y + yu.z * yu.z)
            + sqrt(yd.y * yd.y + yd.z * yd.z)
            + sqrt(yl.y * yl.y + yl.z * yl.z)
            + sqrt(yr.y * yr.y + yr.z * yr.z)
        );
        hk_term = clamp((cc - c_avg) * (1.0 / 16.0), -1.0, 1.0) * 6.0;
    }
    let delta_y = (hk_term * (1.0 - t_dy) + dy_term * t_dy) * weight;
    let d = clamp(delta_y, -8.0, 8.0);
    return vec3<u32>(
        u32(clamp(floor(f32(c.x) + d + 0.5), 0.0, 255.0)),
        u32(clamp(floor(f32(c.y) + d + 0.5), 0.0, 255.0)),
        u32(clamp(floor(f32(c.z) + d + 0.5), 0.0, 255.0))
    );
}

@compute @workgroup_size(256, 1, 1)
fn pass_equiluminant_pop_rgb(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base_px = g * 4u;
    if (base_px >= params.pixel_count) {
        return;
    }
    let p0 = equiluminant_pop_px(base_px);
    let p1 = equiluminant_pop_px(base_px + 1u);
    let p2 = equiluminant_pop_px(base_px + 2u);
    let p3 = equiluminant_pop_px(base_px + 3u);
    let out_idx = g * 3u;
    dst_rgb[out_idx] = p0.x | (p0.y << 8u) | (p0.z << 16u) | (p1.x << 24u);
    dst_rgb[out_idx + 1u] = p1.y | (p1.z << 8u) | (p2.x << 16u) | (p2.y << 24u);
    dst_rgb[out_idx + 2u] = p2.z | (p3.x << 8u) | (p3.y << 16u) | (p3.z << 24u);
}
"#;
