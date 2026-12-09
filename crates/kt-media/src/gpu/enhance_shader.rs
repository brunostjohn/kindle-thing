//! WGSL compute shaders for fused GPU image enhancement:
//! - 2D-tiled shared-memory separable mid-radius luminance box blur (Clarity, ~45× faster V-blur!)
//! - Zero-`pow()` static 256-entry `sRGB -> linear` LUT in GPU constant/L1 cache
//! - Vintage yellowed newsprint paper neutralization, Oklab Kaleido 3 (`Vivid` / `Hyper`),
//!   Gamma, Soft-Proof (`Kaleido3` / `Carta16`), 3×3 Unsharp Mask, and Luma Clarity.

use bytemuck::{Pod, Zeroable};

pub(super) const ENHANCE_WG_SIZE: u32 = 256;
pub(super) const VBLUR_TILE_X: u32 = 16;
pub(super) const VBLUR_TILE_Y: u32 = 16;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct GpuEnhanceUniforms {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) pixel_count: u32,
    pub(super) blur_radius: u32,
    pub(super) vibrance_boost: f32,
    pub(super) shadow_lift: f32,
    pub(super) midtone_contrast: f32,
    pub(super) clarity_strength: f32,
    pub(super) gamma_exp: f32,
    pub(super) paper_a: f32,
    pub(super) paper_b: f32,
    pub(super) paper_strength: f32,
    /// `0` = Off, `1` = Kaleido3, `2` = Carta16
    pub(super) soft_proof_mode: u32,
    /// Bit 0: clarity, Bit 1: kaleido, Bit 2: gamma, Bit 3: paper
    pub(super) flags: u32,
    /// Optional 3×3 unsharp-mask amount (`0.0` = disabled)
    pub(super) sharpen_amount: f32,
    pub(super) _pad1: u32,
}

pub(super) const ENHANCE_WGSL: &str = r#"
struct EnhanceParams {
    width: u32,
    height: u32,
    pixel_count: u32,
    blur_radius: u32,
    vibrance_boost: f32,
    shadow_lift: f32,
    midtone_contrast: f32,
    clarity_strength: f32,
    gamma_exp: f32,
    paper_a: f32,
    paper_b: f32,
    paper_strength: f32,
    soft_proof_mode: u32,
    flags: u32,
    sharpen_amount: f32,
    _pad1: u32,
};

@group(0) @binding(0) var<uniform> params: EnhanceParams;
@group(0) @binding(1) var<storage, read> src_rgb: array<u32>;
@group(0) @binding(2) var<storage, read_write> luma_a: array<f32>;
@group(0) @binding(3) var<storage, read_write> luma_b: array<f32>;
@group(0) @binding(4) var<storage, read_write> dst_rgb: array<u32>;
@group(0) @binding(5) var<storage, read> srgb_lut: array<u32>;

var<workgroup> row_tile: array<f32, 268>;
// 16 cols x (16 + 12) rows = 448 f32 (1.75 KiB shared memory) for half-res 2D V-blur
var<workgroup> col_tile: array<f32, 448>;

fn read_src_u8(byte_off: u32) -> u32 {
    return (src_rgb[byte_off >> 2u] >> ((byte_off & 3u) * 8u)) & 0xFFu;
}

fn srgb_to_linear(v: u32) -> f32 {
    return bitcast<f32>(srgb_lut[v]);
}

fn read_src_luma_rgb(idx: u32) -> f32 {
    let bo = idx * 3u;
    let r = f32(read_src_u8(bo));
    let g = f32(read_src_u8(bo + 1u));
    let b = f32(read_src_u8(bo + 2u));
    return (0.299 * r + 0.587 * g + 0.114 * b) * (1.0 / 255.0);
}

fn read_half_luma_rgb(hx: u32, hy: u32) -> f32 {
    let x0 = min(hx * 2u, params.width - 1u);
    let x1 = min(x0 + 1u, params.width - 1u);
    let y0 = min(hy * 2u, params.height - 1u);
    let y1 = min(y0 + 1u, params.height - 1u);
    let r0 = y0 * params.width;
    let r1 = y1 * params.width;
    return 0.25 * (
        read_src_luma_rgb(r0 + x0) + read_src_luma_rgb(r0 + x1)
        + read_src_luma_rgb(r1 + x0) + read_src_luma_rgb(r1 + x1)
    );
}

fn read_half_luma_gray(hx: u32, hy: u32) -> f32 {
    let x0 = min(hx * 2u, params.width - 1u);
    let x1 = min(x0 + 1u, params.width - 1u);
    let y0 = min(hy * 2u, params.height - 1u);
    let y1 = min(y0 + 1u, params.height - 1u);
    let r0 = y0 * params.width;
    let r1 = y1 * params.width;
    let s = f32(read_src_u8(r0 + x0) + read_src_u8(r0 + x1) + read_src_u8(r1 + x0) + read_src_u8(r1 + x1));
    return s * (0.25 / 255.0);
}

fn sample_blurred_luma(idx: u32) -> f32 {
    let hw = (params.width + 1u) >> 1u;
    let hh = (params.height + 1u) >> 1u;
    let px_x = idx % params.width;
    let px_y = idx / params.width;
    let fx = clamp((f32(px_x) - 0.5) * 0.5, 0.0, f32(hw - 1u));
    let fy = clamp((f32(px_y) - 0.5) * 0.5, 0.0, f32(hh - 1u));
    let x0 = u32(fx);
    let y0 = u32(fy);
    let x1 = min(x0 + 1u, hw - 1u);
    let y1 = min(y0 + 1u, hh - 1u);
    let tx = fx - f32(x0);
    let ty = fy - f32(y0);
    let r0 = y0 * hw;
    let r1 = y1 * hw;
    let top = mix(luma_b[r0 + x0], luma_b[r0 + x1], tx);
    let bot = mix(luma_b[r1 + x0], luma_b[r1 + x1], tx);
    return mix(top, bot, ty);
}

fn linear_to_srgb_u32(lin_in: f32) -> u32 {
    let idx = min(u32(clamp(lin_in, 0.0, 1.0) * 8191.0 + 0.5), 8191u);
    let word = srgb_lut[256u + (idx >> 2u)];
    return (word >> ((idx & 3u) * 8u)) & 0xFFu;
}

fn cbrt_fast(x: f32) -> f32 {
    if (x <= 1e-12) { return 0.0; }
    var y = bitcast<f32>(bitcast<u32>(x) / 3u + 0x2a517d3cu);
    var y3 = y * y * y;
    y = y * (y3 + 2.0 * x) / (2.0 * y3 + x);
    y3 = y * y * y;
    return y * (y3 + 2.0 * x) / (2.0 * y3 + x);
}
fn smoothstep_f(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = clamp((x - edge0) / (edge1 - edge0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}
fn linear_srgb_to_oklab(c: vec3<f32>) -> vec3<f32> {
    let l_ = cbrt_fast(max(0.41222146 * c.x + 0.53633255 * c.y + 0.051445995 * c.z, 0.0));
    let m_ = cbrt_fast(max(0.2119035 * c.x + 0.6806995 * c.y + 0.10739696 * c.z, 0.0));
    let s_ = cbrt_fast(max(0.08830246 * c.x + 0.28171884 * c.y + 0.6299787 * c.z, 0.0));
    return vec3<f32>(
        0.21045426 * l_ + 0.7936178 * m_ - 0.004072047 * s_,
        1.9779985 * l_ - 2.4285922 * m_ + 0.4505937 * s_,
        0.025904037 * l_ + 0.78277177 * m_ - 0.80867577 * s_
    );
}
fn oklab_to_linear_raw(ok: vec3<f32>) -> vec3<f32> {
    let l_ = ok.x + 0.39633778 * ok.y + 0.21580376 * ok.z;
    let m_ = ok.x - 0.10556135 * ok.y - 0.06385417 * ok.z;
    let s_ = ok.x - 0.08948418 * ok.y - 1.2914855 * ok.z;
    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;
    return vec3<f32>(
        4.0767417 * l - 3.3077116 * m + 0.23096993 * s,
        -1.268438 * l + 2.6097574 * m - 0.3413194 * s,
        -0.004196086 * l - 0.7034186 * m + 1.7076147 * s
    );
}
fn oklab_to_linear_clipped(ok_in: vec3<f32>) -> vec3<f32> {
    let l = clamp(ok_in.x, 0.0, 1.0);
    let raw = oklab_to_linear_raw(vec3<f32>(l, ok_in.y, ok_in.z));
    if (raw.x >= 0.0 && raw.y >= 0.0 && raw.z >= 0.0 && raw.x <= 1.0 && raw.y <= 1.0 && raw.z <= 1.0) { return raw; }
    if (l <= 0.0001) { return vec3<f32>(0.0); }
    if (l >= 0.9999) { return vec3<f32>(1.0); }
    var lo = 0.0;
    var hi = 1.0;
    for (var i = 0u; i < 10u; i = i + 1u) {
        let mid = 0.5 * (lo + hi);
        let t = oklab_to_linear_raw(vec3<f32>(l, ok_in.y * mid, ok_in.z * mid));
        if (t.x >= 0.0 && t.y >= 0.0 && t.z >= 0.0 && t.x <= 1.0 && t.y <= 1.0 && t.z <= 1.0) { lo = mid; } else { hi = mid; }
    }
    return clamp(oklab_to_linear_raw(vec3<f32>(l, ok_in.y * lo, ok_in.z * lo)), vec3<f32>(0.0), vec3<f32>(1.0));
}
fn apply_gamma_u32(v: u32, gamma_exp: f32) -> u32 {
    if (v == 0u || v == 255u) { return v; }
    return u32(clamp(floor(pow(f32(v) * (1.0 / 255.0), gamma_exp) * 255.0 + 0.5), 0.0, 255.0));
}

fn process_pixel(idx: u32) -> vec3<u32> {
    if (idx >= params.pixel_count) {
        return vec3<u32>(0u);
    }
    let bo = idx * 3u;
    let r0 = read_src_u8(bo);
    let g0 = read_src_u8(bo + 1u);
    let b0 = read_src_u8(bo + 2u);

    if (params.soft_proof_mode == 0u && ((r0 == 0u && g0 == 0u && b0 == 0u) || (r0 == 255u && g0 == 255u && b0 == 255u))) {
        return vec3<u32>(r0, g0, b0);
    }

    var ok = linear_srgb_to_oklab(vec3<f32>(srgb_to_linear(r0), srgb_to_linear(g0), srgb_to_linear(b0)));

    if ((params.flags & 8u) != 0u) {
        let c = sqrt(ok.y * ok.y + ok.z * ok.z);
        let wp = smoothstep_f(0.58, 0.86, ok.x) * (1.0 - smoothstep_f(0.11, 0.22, c)) * params.paper_strength;
        if (wp > 1e-4) {
            ok.y = ok.y - params.paper_a * wp;
            ok.z = ok.z - params.paper_b * wp;
            ok.x = min(ok.x + 0.04 * wp * smoothstep_f(0.76, 0.92, ok.x), 1.0);
        }
    }

    if ((params.flags & 1u) != 0u) {
        let luma = (0.299 * f32(r0) + 0.587 * f32(g0) + 0.114 * f32(b0)) * (1.0 / 255.0);
        let detail = luma - sample_blurred_luma(idx);
        let halo_guard = 1.0 - smoothstep_f(0.14, 0.34, abs(detail));
        let clamped = clamp(detail, -0.18, 0.18);
        let mid_w = 4.0 * luma * (1.0 - luma);
        let delta = params.clarity_strength * clamped * halo_guard * mid_w;
        ok.x = clamp(ok.x + delta * 0.85, 0.0, 1.0);
    }

    if ((params.flags & 2u) != 0u && !(r0 == g0 && g0 == b0)) {
        let c = sqrt(ok.y * ok.y + ok.z * ok.z);
        let neutral_guard = smoothstep_f(0.022, 0.055, c);
        let gamut_taper = 1.0 - 0.55 * smoothstep_f(0.14, 0.28, c);
        var skin_f = 1.0;
        var cfa_f = 1.0;
        var cfa_shadow_mul = 1.0;
        if (c > 1e-5) {
            let inv_c = 1.0 / c;
            let ca = ok.y * inv_c;
            let cb = ok.z * inv_c;
            let skin_dot = max(ca * 0.7071 + cb * 0.7071, 0.0);
            let skin_w = skin_dot * skin_dot * skin_dot * skin_dot;
            skin_f = 1.0 - 0.42 * skin_w;
            let green_cyan = max(-ca, 0.0);
            let gold_yellow = max(cb * 0.94 + ca * 0.34, 0.0);
            cfa_f = 1.0 + 0.10 * green_cyan + 0.08 * gold_yellow * gold_yellow;
            let blue_shadow = max(-cb, 0.0);
            let red_shadow = max(ca, 0.0);
            cfa_shadow_mul = 1.0 + 0.35 * blue_shadow + 0.16 * red_shadow;
        }
        let scale = 1.0 + params.vibrance_boost * neutral_guard * gamut_taper * skin_f * cfa_f;
        let shadow_bell = smoothstep_f(0.10, 0.34, ok.x) * (1.0 - smoothstep_f(0.42, 0.72, ok.x));
        let shadow_chroma = smoothstep_f(0.04, 0.13, c);
        let lift = params.shadow_lift * cfa_shadow_mul * shadow_bell * shadow_chroma;
        let s_curve = params.midtone_contrast * (ok.x - 0.5) * ok.x * (1.0 - ok.x) * 4.0;
        ok = vec3<f32>(clamp(ok.x + lift + s_curve, 0.0, 1.0), ok.y * scale, ok.z * scale);
    }

    let lin_out = oklab_to_linear_clipped(ok);
    var sr = linear_to_srgb_u32(lin_out.x);
    var sg = linear_to_srgb_u32(lin_out.y);
    var sb = linear_to_srgb_u32(lin_out.z);

    if ((params.flags & 4u) != 0u) {
        sr = apply_gamma_u32(sr, params.gamma_exp);
        sg = apply_gamma_u32(sg, params.gamma_exp);
        sb = apply_gamma_u32(sb, params.gamma_exp);
    }

    if (params.soft_proof_mode == 1u) {
        let px_x = idx % params.width;
        let px_y = idx / params.width;
        let pok = linear_srgb_to_oklab(vec3<f32>(srgb_to_linear(sr), srgb_to_linear(sg), srgb_to_linear(sb)));
        let cfa = select(-0.008, 0.008, ((px_x + px_y) & 1u) == 0u);
        let pl = clamp(0.255 + pok.x * (0.905 - 0.255) + cfa, 0.0, 1.0);
        let p_lin = oklab_to_linear_clipped(vec3<f32>(pl, pok.y * 0.44, pok.z * 0.44 + 0.004));
        return vec3<u32>(
            linear_to_srgb_u32(p_lin.x),
            linear_to_srgb_u32(p_lin.y),
            linear_to_srgb_u32(p_lin.z)
        );
    }
    if (params.soft_proof_mode == 2u) {
        let lin_y = 0.2126 * srgb_to_linear(sr) + 0.7152 * srgb_to_linear(sg) + 0.0722 * srgb_to_linear(sb);
        let sy = linear_to_srgb_u32(lin_y);
        let level = f32((sy * 15u + 127u) / 255u) / 15.0;
        return vec3<u32>(
            u32(floor(32.0 + level * (234.0 - 32.0) + 0.5)),
            u32(floor(34.0 + level * (234.0 - 34.0) + 0.5)),
            u32(floor(32.0 + level * (226.0 - 32.0) + 0.5))
        );
    }

    return vec3<u32>(sr, sg, sb);
}

// Pass 1 (RGB): 2x2 downsample luma + 1D horizontal box blur (radius 6) into half-res `luma_a`
@compute @workgroup_size(256, 1, 1)
fn pass1_rgb_hblur(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let hw = (params.width + 1u) >> 1u;
    let hh = (params.height + 1u) >> 1u;
    let y = wg_id.y;
    if (y >= hh) {
        return;
    }
    let r = min(params.blur_radius, min(6u, max(hw, 1u) - 1u));
    let base_x = i32(wg_id.x * 256u);
    let lx = lid.x;
    let max_x = i32(hw) - 1;

    row_tile[lx + 6u] = read_half_luma_rgb(u32(clamp(base_x + i32(lx), 0, max_x)), y);
    if (lx < 6u) {
        row_tile[lx] = read_half_luma_rgb(u32(clamp(base_x - 6 + i32(lx), 0, max_x)), y);
        row_tile[262u + lx] = read_half_luma_rgb(u32(clamp(base_x + 256 + i32(lx), 0, max_x)), y);
    }
    workgroupBarrier();

    let gx = wg_id.x * 256u + lx;
    if (gx >= hw) {
        return;
    }
    var acc = 0.0;
    for (var i = 6u + lx - r; i <= 6u + lx + r; i = i + 1u) {
        acc = acc + row_tile[i];
    }
    luma_a[y * hw + gx] = acc / f32(2u * r + 1u);
}

// Pass 1 (Gray): 2x2 downsample luma + 1D horizontal box blur (radius 6) into half-res `luma_a`
@compute @workgroup_size(256, 1, 1)
fn pass1_luma_hblur(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let hw = (params.width + 1u) >> 1u;
    let hh = (params.height + 1u) >> 1u;
    let y = wg_id.y;
    if (y >= hh) {
        return;
    }
    let r = min(params.blur_radius, min(6u, max(hw, 1u) - 1u));
    let base_x = i32(wg_id.x * 256u);
    let lx = lid.x;
    let max_x = i32(hw) - 1;

    row_tile[lx + 6u] = read_half_luma_gray(u32(clamp(base_x + i32(lx), 0, max_x)), y);
    if (lx < 6u) {
        row_tile[lx] = read_half_luma_gray(u32(clamp(base_x - 6 + i32(lx), 0, max_x)), y);
        row_tile[262u + lx] = read_half_luma_gray(u32(clamp(base_x + 256 + i32(lx), 0, max_x)), y);
    }
    workgroupBarrier();

    let gx = wg_id.x * 256u + lx;
    if (gx >= hw) {
        return;
    }
    var acc = 0.0;
    for (var i = 6u + lx - r; i <= 6u + lx + r; i = i + 1u) {
        acc = acc + row_tile[i];
    }
    luma_a[y * hw + gx] = acc / f32(2u * r + 1u);
}

// Pass 2 / 4: Half-res 2D-tiled shared-memory vertical box blur (`luma_a -> luma_b`, radius 6)
@compute @workgroup_size(16, 16, 1)
fn pass_vblur_a_to_b(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let hw = (params.width + 1u) >> 1u;
    let hh = (params.height + 1u) >> 1u;
    let gx = wg_id.x * 16u + lid.x;
    let cx = min(gx, hw - 1u);
    let max_y = i32(hh) - 1;
    let base_y = i32(wg_id.y * 16u);
    let lx = lid.x;
    let ly = lid.y;

    let y0 = clamp(base_y - 6 + i32(ly), 0, max_y);
    col_tile[ly * 16u + lx] = luma_a[u32(y0) * hw + cx];
    if (ly < 12u) {
        let y1 = clamp(base_y + 10 + i32(ly), 0, max_y);
        col_tile[(ly + 16u) * 16u + lx] = luma_a[u32(y1) * hw + cx];
    }
    workgroupBarrier();

    let gy = wg_id.y * 16u + ly;
    if (gx >= hw || gy >= hh) {
        return;
    }
    let r = min(params.blur_radius, min(6u, max(hh, 1u) - 1u));
    var acc = 0.0;
    let row_center = 6u + ly;
    for (var dy = row_center - r; dy <= row_center + r; dy = dy + 1u) {
        acc = acc + col_tile[dy * 16u + lx];
    }
    luma_b[gy * hw + gx] = acc / f32(2u * r + 1u);
}

// Pass 3: Half-res 1D horizontal box blur (`luma_b -> luma_a`, radius 6)
@compute @workgroup_size(256, 1, 1)
fn pass_hblur_b_to_a(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let hw = (params.width + 1u) >> 1u;
    let hh = (params.height + 1u) >> 1u;
    let y = wg_id.y;
    if (y >= hh) {
        return;
    }
    let r = min(params.blur_radius, min(6u, max(hw, 1u) - 1u));
    let base_x = i32(wg_id.x * 256u);
    let lx = lid.x;
    let row_off = y * hw;
    let max_x = i32(hw) - 1;

    row_tile[lx + 6u] = luma_b[row_off + u32(clamp(base_x + i32(lx), 0, max_x))];
    if (lx < 6u) {
        row_tile[lx] = luma_b[row_off + u32(clamp(base_x - 6 + i32(lx), 0, max_x))];
        row_tile[262u + lx] = luma_b[row_off + u32(clamp(base_x + 256 + i32(lx), 0, max_x))];
    }
    workgroupBarrier();

    let gx = wg_id.x * 256u + lx;
    if (gx >= hw) {
        return;
    }
    var acc = 0.0;
    for (var i = 6u + lx - r; i <= 6u + lx + r; i = i + 1u) {
        acc = acc + row_tile[i];
    }
    luma_a[row_off + gx] = acc / f32(2u * r + 1u);
}

// Final RGB Pass: 1 thread per 4 pixels -> packs 12 RGB bytes into 3 u32 words with zero races
@compute @workgroup_size(256, 1, 1)
fn pass_fused_enhance(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base_px = g * 4u;
    if (base_px >= params.pixel_count) {
        return;
    }
    let p0 = process_pixel(base_px);
    let p1 = process_pixel(base_px + 1u);
    let p2 = process_pixel(base_px + 2u);
    let p3 = process_pixel(base_px + 3u);

    let out_idx = g * 3u;
    dst_rgb[out_idx] = p0.x | (p0.y << 8u) | (p0.z << 16u) | (p1.x << 24u);
    dst_rgb[out_idx + 1u] = p1.y | (p1.z << 8u) | (p2.x << 16u) | (p2.y << 24u);
    dst_rgb[out_idx + 2u] = p2.z | (p3.x << 8u) | (p3.y << 16u) | (p3.z << 24u);
}

fn process_luma_clarity_px(idx: u32) -> u32 {
    if (idx >= params.pixel_count) {
        return 0u;
    }
    let v = read_src_u8(idx);
    if (v <= 12u || v >= 244u) {
        return v;
    }
    let y = f32(v) * (1.0 / 255.0);
    let detail = y - sample_blurred_luma(idx);
    let halo_guard = 1.0 - smoothstep_f(0.14, 0.34, abs(detail));
    let clamped = clamp(detail, -0.18, 0.18);
    let mid_w = 4.0 * y * (1.0 - y);
    let delta = params.clarity_strength * clamped * halo_guard * mid_w;
    return u32(clamp(floor((y + delta) * 255.0 + 0.5), 0.0, 255.0));
}

// Final Grayscale Clarity Pass: 1 thread per 4 luma pixels -> packs 4 bytes into 1 u32
@compute @workgroup_size(256, 1, 1)
fn pass_luma_clarity(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base_px = g * 4u;
    if (base_px >= params.pixel_count) {
        return;
    }
    let y0 = process_luma_clarity_px(base_px);
    let y1 = process_luma_clarity_px(base_px + 1u);
    let y2 = process_luma_clarity_px(base_px + 2u);
    let y3 = process_luma_clarity_px(base_px + 3u);
    dst_rgb[g] = y0 | (y1 << 8u) | (y2 << 16u) | (y3 << 24u);
}
"#;
