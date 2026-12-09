//! WGSL compute shaders for hardware GPU linear-light separable image resampling
//! (`CatmullRom` and `Lanczos3`) for both packed 24-bit RGB and 8-bit Grayscale images.
//!
//! Optimizations:
//! - Core-WGSL `pack2x16float` / `unpack2x16float` half-float `mid_buf` (33–50% less VRAM traffic)
//! - Workgroup shared-memory filter weight caching (`16×` less horizontal trig/cubic math,
//!   `64×` less vertical trig/cubic math on 4-aligned widths)
//! - Matches 14-bit linear-light `pic-scale` resampling to `< 1` LSB.

use bytemuck::{Pod, Zeroable};

pub(super) const RESIZE_WG_X: u32 = 16;
pub(super) const RESIZE_WG_Y: u32 = 16;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct GpuResizeUniforms {
    pub(super) src_w: u32,
    pub(super) src_h: u32,
    pub(super) dst_w: u32,
    pub(super) dst_h: u32,
    /// `0` = CatmullRom (a=2), `1` = Lanczos3 (a=3)
    pub(super) filter_kind: u32,
    pub(super) dst_pixel_count: u32,
    /// Half-float `mid_buf` row stride in `u32` words (`dst_w * 2` for RGB, `dst_w.div_ceil(2)` for Gray).
    pub(super) mid_stride_u32: u32,
    pub(super) _pad1: u32,
}

pub(super) const RESIZE_WGSL: &str = r#"
struct ResizeParams {
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    filter_kind: u32,
    dst_pixel_count: u32,
    mid_stride_u32: u32,
    _pad1: u32,
};

@group(0) @binding(0) var<uniform> params: ResizeParams;
@group(0) @binding(1) var<storage, read> src_bytes: array<u32>;
@group(0) @binding(2) var<storage, read_write> mid_buf: array<u32>;
@group(0) @binding(3) var<storage, read_write> dst_bytes: array<u32>;
@group(0) @binding(4) var<storage, read> srgb_lut: array<u32>;

const PI_F: f32 = 3.141592653589793;
const MAX_CACHED_TAPS: u32 = 32u;

var<workgroup> wg_weights: array<f32, 512>;
var<workgroup> wg_left: array<i32, 16>;
var<workgroup> wg_taps: array<u32, 16>;
var<workgroup> wg_gray: array<f32, 256>;

fn read_src_u8(byte_off: u32) -> u32 {
    return (src_bytes[byte_off >> 2u] >> ((byte_off & 3u) * 8u)) & 0xFFu;
}

fn srgb_to_linear(v: u32) -> f32 {
    return bitcast<f32>(srgb_lut[v]);
}

fn linear_to_srgb_u32(lin_in: f32) -> u32 {
    let idx = min(u32(clamp(lin_in, 0.0, 1.0) * 8191.0 + 0.5), 8191u);
    let word = srgb_lut[256u + (idx >> 2u)];
    return (word >> ((idx & 3u) * 8u)) & 0xFFu;
}

fn kernel_weight(x_in: f32, filter_kind: u32) -> f32 {
    let x = abs(x_in);
    if (filter_kind == 0u) {
        if (x < 1.0) {
            return (1.5 * x - 2.5) * x * x + 1.0;
        }
        if (x < 2.0) {
            return ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0;
        }
        return 0.0;
    } else {
        if (x < 1e-5) {
            return 1.0;
        }
        if (x >= 3.0) {
            return 0.0;
        }
        let px = PI_F * x;
        let px3 = px * (1.0 / 3.0);
        return (sin(px) * sin(px3)) / (px * px3);
    }
}

fn kernel_radius(filter_kind: u32) -> f32 {
    return select(3.0, 2.0, filter_kind == 0u);
}

fn fill_axis_weights(slot: u32, dst_coord: u32, src_dim: u32, dst_dim: u32) {
    let dc = min(dst_coord, dst_dim - 1u);
    let scale = f32(src_dim) / f32(dst_dim);
    let support_scale = max(scale, 1.0);
    let inv_support = 1.0 / support_scale;
    let radius = kernel_radius(params.filter_kind) * support_scale;
    let center = (f32(dc) + 0.5) * scale - 0.5;
    let lo = max(i32(ceil(center - radius)), 0);
    let hi = min(i32(floor(center + radius)), i32(src_dim) - 1);
    let count = u32(max(hi - lo + 1, 0));
    wg_left[slot] = lo;
    wg_taps[slot] = count;
    if (count > 0u && count <= MAX_CACHED_TAPS) {
        var wsum = 0.0;
        let base = slot * MAX_CACHED_TAPS;
        for (var t = 0u; t < count; t = t + 1u) {
            let w = kernel_weight((f32(lo + i32(t)) - center) * inv_support, params.filter_kind);
            wg_weights[base + t] = w;
            wsum = wsum + w;
        }
        let inv_w = select(1.0, 1.0 / wsum, abs(wsum) > 1e-6);
        for (var t = 0u; t < count; t = t + 1u) {
            wg_weights[base + t] = wg_weights[base + t] * inv_w;
        }
    }
}

fn read_mid_rgb(off: u32) -> vec3<f32> {
    let rg = unpack2x16float(mid_buf[off]);
    let b0 = unpack2x16float(mid_buf[off + 1u]);
    return vec3<f32>(rg.x, rg.y, b0.x);
}

fn read_mid_gray(sy: u32, dx: u32) -> f32 {
    let p = unpack2x16float(mid_buf[sy * params.mid_stride_u32 + (dx >> 1u)]);
    return select(p.x, p.y, (dx & 1u) != 0u);
}

// --- RGB Pass 1: Horizontal linear-light resample (packed f16 mid_buf, shared weights) ---
@compute @workgroup_size(16, 16, 1)
fn resize_h_rgb(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let dx = gid.x;
    let sy = gid.y;
    if (lid.y == 0u) {
        fill_axis_weights(lid.x, dx, params.src_w, params.dst_w);
    }
    workgroupBarrier();
    if (dx >= params.dst_w || sy >= params.src_h) {
        return;
    }

    let lo = wg_left[lid.x];
    let taps = wg_taps[lid.x];
    let row_px_off = sy * params.src_w;
    var res = vec3<f32>(0.0);
    if (taps <= MAX_CACHED_TAPS) {
        let wbase = lid.x * MAX_CACHED_TAPS;
        for (var t = 0u; t < taps; t = t + 1u) {
            let w = wg_weights[wbase + t];
            let bo = (row_px_off + u32(lo + i32(t))) * 3u;
            let r = srgb_to_linear(read_src_u8(bo));
            let g = srgb_to_linear(read_src_u8(bo + 1u));
            let b = srgb_to_linear(read_src_u8(bo + 2u));
            res = res + vec3<f32>(r, g, b) * w;
        }
    } else {
        let scale = f32(params.src_w) / f32(params.dst_w);
        let inv_support = 1.0 / max(scale, 1.0);
        let center = (f32(dx) + 0.5) * scale - 0.5;
        var wsum = 0.0;
        for (var t = 0u; t < taps; t = t + 1u) {
            let sx = lo + i32(t);
            let w = kernel_weight((f32(sx) - center) * inv_support, params.filter_kind);
            let bo = (row_px_off + u32(sx)) * 3u;
            let r = srgb_to_linear(read_src_u8(bo));
            let g = srgb_to_linear(read_src_u8(bo + 1u));
            let b = srgb_to_linear(read_src_u8(bo + 2u));
            res = res + vec3<f32>(r, g, b) * w;
            wsum = wsum + w;
        }
        res = res * select(1.0, 1.0 / wsum, abs(wsum) > 1e-6);
    }

    let out_base = sy * params.mid_stride_u32 + dx * 2u;
    mid_buf[out_base] = pack2x16float(vec2<f32>(res.x, res.y));
    mid_buf[out_base + 1u] = pack2x16float(vec2<f32>(res.z, 0.0));
}

// --- RGB Pass 2A: Fast 2D Vertical resample for 4-aligned widths (`64×` weight reuse!) ---
@compute @workgroup_size(16, 16, 1)
fn resize_v_rgb_2d(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let gx = gid.x;
    let dy = gid.y;
    if (lid.x == 0u) {
        fill_axis_weights(lid.y, dy, params.src_h, params.dst_h);
    }
    workgroupBarrier();
    let dx0 = gx * 4u;
    if (dx0 >= params.dst_w || dy >= params.dst_h) {
        return;
    }

    let lo = wg_left[lid.y];
    let taps = wg_taps[lid.y];
    var l0 = vec3<f32>(0.0);
    var l1 = vec3<f32>(0.0);
    var l2 = vec3<f32>(0.0);
    var l3 = vec3<f32>(0.0);
    if (taps <= MAX_CACHED_TAPS) {
        let wbase = lid.y * MAX_CACHED_TAPS;
        for (var t = 0u; t < taps; t = t + 1u) {
            let w = wg_weights[wbase + t];
            let off = u32(lo + i32(t)) * params.mid_stride_u32 + dx0 * 2u;
            l0 = l0 + read_mid_rgb(off) * w;
            l1 = l1 + read_mid_rgb(off + 2u) * w;
            l2 = l2 + read_mid_rgb(off + 4u) * w;
            l3 = l3 + read_mid_rgb(off + 6u) * w;
        }
    } else {
        let scale = f32(params.src_h) / f32(params.dst_h);
        let inv_support = 1.0 / max(scale, 1.0);
        let center = (f32(dy) + 0.5) * scale - 0.5;
        var wsum = 0.0;
        for (var t = 0u; t < taps; t = t + 1u) {
            let sy = lo + i32(t);
            let w = kernel_weight((f32(sy) - center) * inv_support, params.filter_kind);
            let off = u32(sy) * params.mid_stride_u32 + dx0 * 2u;
            l0 = l0 + read_mid_rgb(off) * w;
            l1 = l1 + read_mid_rgb(off + 2u) * w;
            l2 = l2 + read_mid_rgb(off + 4u) * w;
            l3 = l3 + read_mid_rgb(off + 6u) * w;
            wsum = wsum + w;
        }
        let inv_w = select(1.0, 1.0 / wsum, abs(wsum) > 1e-6);
        l0 = l0 * inv_w;
        l1 = l1 * inv_w;
        l2 = l2 * inv_w;
        l3 = l3 * inv_w;
    }

    let p0 = vec3<u32>(linear_to_srgb_u32(l0.x), linear_to_srgb_u32(l0.y), linear_to_srgb_u32(l0.z));
    let p1 = vec3<u32>(linear_to_srgb_u32(l1.x), linear_to_srgb_u32(l1.y), linear_to_srgb_u32(l1.z));
    let p2 = vec3<u32>(linear_to_srgb_u32(l2.x), linear_to_srgb_u32(l2.y), linear_to_srgb_u32(l2.z));
    let p3 = vec3<u32>(linear_to_srgb_u32(l3.x), linear_to_srgb_u32(l3.y), linear_to_srgb_u32(l3.z));
    let g = (dy * params.dst_w + dx0) >> 2u;
    let out_idx = g * 3u;
    dst_bytes[out_idx] = p0.x | (p0.y << 8u) | (p0.z << 16u) | (p1.x << 24u);
    dst_bytes[out_idx + 1u] = p1.y | (p1.z << 8u) | (p2.x << 16u) | (p2.y << 24u);
    dst_bytes[out_idx + 2u] = p2.z | (p3.x << 8u) | (p3.y << 16u) | (p3.z << 24u);
}

fn sample_v_rgb(px_idx: u32) -> vec3<u32> {
    if (px_idx >= params.dst_pixel_count) {
        return vec3<u32>(0u);
    }
    let dx = px_idx % params.dst_w;
    let dy = px_idx / params.dst_w;
    let scale = f32(params.src_h) / f32(params.dst_h);
    let support_scale = max(scale, 1.0);
    let inv_support = 1.0 / support_scale;
    let radius = kernel_radius(params.filter_kind) * support_scale;
    let center = (f32(dy) + 0.5) * scale - 0.5;
    let top = max(i32(ceil(center - radius)), 0);
    let bot = min(i32(floor(center + radius)), i32(params.src_h) - 1);

    var acc = vec3<f32>(0.0);
    var wsum = 0.0;
    for (var sy = top; sy <= bot; sy = sy + 1) {
        let w = kernel_weight((f32(sy) - center) * inv_support, params.filter_kind);
        let off = u32(sy) * params.mid_stride_u32 + dx * 2u;
        acc = acc + read_mid_rgb(off) * w;
        wsum = wsum + w;
    }
    let lin = acc * select(1.0, 1.0 / wsum, abs(wsum) > 1e-6);
    return vec3<u32>(linear_to_srgb_u32(lin.x), linear_to_srgb_u32(lin.y), linear_to_srgb_u32(lin.z));
}

// --- RGB Pass 2B: Race-free 1D fallback when `dst_w % 4 != 0` ---
@compute @workgroup_size(256, 1, 1)
fn resize_v_rgb_pack(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base_px = g * 4u;
    if (base_px >= params.dst_pixel_count) {
        return;
    }
    let p0 = sample_v_rgb(base_px);
    let p1 = sample_v_rgb(base_px + 1u);
    let p2 = sample_v_rgb(base_px + 2u);
    let p3 = sample_v_rgb(base_px + 3u);
    let out_idx = g * 3u;
    dst_bytes[out_idx] = p0.x | (p0.y << 8u) | (p0.z << 16u) | (p1.x << 24u);
    dst_bytes[out_idx + 1u] = p1.y | (p1.z << 8u) | (p2.x << 16u) | (p2.y << 24u);
    dst_bytes[out_idx + 2u] = p2.z | (p3.x << 8u) | (p3.y << 16u) | (p3.z << 24u);
}

// --- Gray Pass 1: Horizontal resample packing 2 pixels/u32 (`f16`, 50% less VRAM!) ---
@compute @workgroup_size(16, 16, 1)
fn resize_h_gray(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let dx = gid.x;
    let sy = gid.y;
    if (lid.y == 0u) {
        fill_axis_weights(lid.x, dx, params.src_w, params.dst_w);
    }
    workgroupBarrier();

    var res = 0.0;
    if (dx < params.dst_w && sy < params.src_h) {
        let lo = wg_left[lid.x];
        let taps = wg_taps[lid.x];
        let row_off = sy * params.src_w;
        if (taps <= MAX_CACHED_TAPS) {
            let wbase = lid.x * MAX_CACHED_TAPS;
            for (var t = 0u; t < taps; t = t + 1u) {
                res = res + srgb_to_linear(read_src_u8(row_off + u32(lo + i32(t)))) * wg_weights[wbase + t];
            }
        } else {
            let scale = f32(params.src_w) / f32(params.dst_w);
            let inv_support = 1.0 / max(scale, 1.0);
            let center = (f32(dx) + 0.5) * scale - 0.5;
            var wsum = 0.0;
            for (var t = 0u; t < taps; t = t + 1u) {
                let sx = lo + i32(t);
                let w = kernel_weight((f32(sx) - center) * inv_support, params.filter_kind);
                res = res + srgb_to_linear(read_src_u8(row_off + u32(sx))) * w;
                wsum = wsum + w;
            }
            res = res * select(1.0, 1.0 / wsum, abs(wsum) > 1e-6);
        }
    }
    wg_gray[lid.y * 16u + lid.x] = res;
    workgroupBarrier();

    if ((lid.x & 1u) == 0u && dx < params.dst_w && sy < params.src_h) {
        let v0 = wg_gray[lid.y * 16u + lid.x];
        let v1 = wg_gray[lid.y * 16u + lid.x + 1u];
        mid_buf[sy * params.mid_stride_u32 + (dx >> 1u)] = pack2x16float(vec2<f32>(v0, v1));
    }
}

// --- Gray Pass 2A: Fast 2D Vertical resample for 4-aligned widths (`64×` weight reuse + 2-u32 load!) ---
@compute @workgroup_size(16, 16, 1)
fn resize_v_gray_2d(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let gx = gid.x;
    let dy = gid.y;
    if (lid.x == 0u) {
        fill_axis_weights(lid.y, dy, params.src_h, params.dst_h);
    }
    workgroupBarrier();
    let dx0 = gx * 4u;
    if (dx0 >= params.dst_w || dy >= params.dst_h) {
        return;
    }

    let lo = wg_left[lid.y];
    let taps = wg_taps[lid.y];
    var acc = vec4<f32>(0.0);
    if (taps <= MAX_CACHED_TAPS) {
        let wbase = lid.y * MAX_CACHED_TAPS;
        for (var t = 0u; t < taps; t = t + 1u) {
            let w = wg_weights[wbase + t];
            let off = u32(lo + i32(t)) * params.mid_stride_u32 + (dx0 >> 1u);
            let p01 = unpack2x16float(mid_buf[off]);
            let p23 = unpack2x16float(mid_buf[off + 1u]);
            acc = acc + vec4<f32>(p01.x, p01.y, p23.x, p23.y) * w;
        }
    } else {
        let scale = f32(params.src_h) / f32(params.dst_h);
        let inv_support = 1.0 / max(scale, 1.0);
        let center = (f32(dy) + 0.5) * scale - 0.5;
        var wsum = 0.0;
        for (var t = 0u; t < taps; t = t + 1u) {
            let sy = lo + i32(t);
            let w = kernel_weight((f32(sy) - center) * inv_support, params.filter_kind);
            let off = u32(sy) * params.mid_stride_u32 + (dx0 >> 1u);
            let p01 = unpack2x16float(mid_buf[off]);
            let p23 = unpack2x16float(mid_buf[off + 1u]);
            acc = acc + vec4<f32>(p01.x, p01.y, p23.x, p23.y) * w;
            wsum = wsum + w;
        }
        acc = acc * select(1.0, 1.0 / wsum, abs(wsum) > 1e-6);
    }

    let g0 = linear_to_srgb_u32(acc.x);
    let g1 = linear_to_srgb_u32(acc.y);
    let g2 = linear_to_srgb_u32(acc.z);
    let g3 = linear_to_srgb_u32(acc.w);
    let g = (dy * params.dst_w + dx0) >> 2u;
    dst_bytes[g] = g0 | (g1 << 8u) | (g2 << 16u) | (g3 << 24u);
}

fn sample_v_gray(px_idx: u32) -> u32 {
    if (px_idx >= params.dst_pixel_count) {
        return 0u;
    }
    let dx = px_idx % params.dst_w;
    let dy = px_idx / params.dst_w;
    let scale = f32(params.src_h) / f32(params.dst_h);
    let support_scale = max(scale, 1.0);
    let inv_support = 1.0 / support_scale;
    let radius = kernel_radius(params.filter_kind) * support_scale;
    let center = (f32(dy) + 0.5) * scale - 0.5;
    let top = max(i32(ceil(center - radius)), 0);
    let bot = min(i32(floor(center + radius)), i32(params.src_h) - 1);

    var acc = 0.0;
    var wsum = 0.0;
    for (var sy = top; sy <= bot; sy = sy + 1) {
        let w = kernel_weight((f32(sy) - center) * inv_support, params.filter_kind);
        acc = acc + read_mid_gray(u32(sy), dx) * w;
        wsum = wsum + w;
    }
    return linear_to_srgb_u32(acc * select(1.0, 1.0 / wsum, abs(wsum) > 1e-6));
}

// --- Gray Pass 2B: Race-free 1D fallback when `dst_w % 4 != 0` ---
@compute @workgroup_size(256, 1, 1)
fn resize_v_gray_pack(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base_px = g * 4u;
    if (base_px >= params.dst_pixel_count) {
        return;
    }
    let g0 = sample_v_gray(base_px);
    let g1 = sample_v_gray(base_px + 1u);
    let g2 = sample_v_gray(base_px + 2u);
    let g3 = sample_v_gray(base_px + 3u);
    dst_bytes[g] = g0 | (g1 << 8u) | (g2 << 16u) | (g3 << 24u);
}
"#;
