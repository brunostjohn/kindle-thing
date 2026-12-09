//! WGSL helper kernels for the fused single-submission GPU comic post-pipeline:
//! - `pass_rgb_to_luma_init`: packed RGB -> packed BT.601 luma (`fft_src`) + `luma_f32` init
//! - `pass_scatter_fft_tiles`: copies FFT tile outputs directly into `luma_f32` in VRAM
//! - `pass_apply_rainbow_rgb`: applies `filtered_y - orig_y` delta onto RGB in VRAM
//! - `pass_unsharp_rgb`: exact 3×3 `[1,2,1]×[1,2,1]/16` unsharp mask matching `tone.rs` 0-LSB

use bytemuck::{Pod, Zeroable};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct GpuMegaUniforms {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) pixel_count: u32,
    pub(super) num_tiles: u32,
    pub(super) amount_q12: i32,
    pub(super) polish_flags: u32,
    pub(super) ink_strength_q12: u32,
    pub(super) _pad2: u32,
}

pub(super) const MEGA_WGSL: &str = r#"
struct MegaParams {
    width: u32,
    height: u32,
    pixel_count: u32,
    num_tiles: u32,
    amount_q12: i32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
};

struct TilePair {
    xa: u32,
    ya: u32,
    xb: u32,
    yb: u32,
};

@group(0) @binding(0) var<uniform> params: MegaParams;
@group(0) @binding(1) var<storage, read> src_rgb: array<u32>;
@group(0) @binding(2) var<storage, read_write> luma_packed: array<u32>;
@group(0) @binding(3) var<storage, read_write> luma_filt: array<f32>;
@group(0) @binding(4) var<storage, read_write> dst_rgb: array<u32>;
@group(0) @binding(5) var<storage, read> tile_pairs: array<TilePair>;
@group(0) @binding(6) var<storage, read> fft_out: array<u32>;

fn read_rgb_u8(byte_off: u32) -> u32 {
    return (src_rgb[byte_off >> 2u] >> ((byte_off & 3u) * 8u)) & 0xFFu;
}

fn read_luma_u8(px: u32) -> u32 {
    return (luma_packed[px >> 2u] >> ((px & 3u) * 8u)) & 0xFFu;
}

fn rgb_luma_px(idx: u32) -> u32 {
    if (idx >= params.pixel_count) {
        return 0u;
    }
    let bo = idx * 3u;
    let r = read_rgb_u8(bo);
    let g = read_rgb_u8(bo + 1u);
    let b = read_rgb_u8(bo + 2u);
    return (77u * r + 150u * g + 29u * b + 128u) >> 8u;
}

// 1 thread per 4 pixels -> packs 4 luma bytes into `luma_packed[g]` AND initializes `luma_filt`
@compute @workgroup_size(256, 1, 1)
fn pass_rgb_to_luma_init(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base_px = g * 4u;
    if (base_px >= params.pixel_count) {
        return;
    }
    let y0 = rgb_luma_px(base_px);
    let y1 = rgb_luma_px(base_px + 1u);
    let y2 = rgb_luma_px(base_px + 2u);
    let y3 = rgb_luma_px(base_px + 3u);
    luma_packed[g] = y0 | (y1 << 8u) | (y2 << 16u) | (y3 << 24u);
    luma_filt[base_px] = f32(y0);
    if (base_px + 1u < params.pixel_count) { luma_filt[base_px + 1u] = f32(y1); }
    if (base_px + 2u < params.pixel_count) { luma_filt[base_px + 2u] = f32(y2); }
    if (base_px + 3u < params.pixel_count) { luma_filt[base_px + 3u] = f32(y3); }
}

// Initialize `luma_filt` directly from already-packed 8-bit grayscale in `src_rgb` (input buffer)
// and copy into `luma_packed` if needed (or read `src_rgb` directly in `fft_bg`).
@compute @workgroup_size(256, 1, 1)
fn pass_luma_init_filt(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base_px = g * 4u;
    if (base_px >= params.pixel_count) {
        return;
    }
    let word = src_rgb[g];
    luma_packed[g] = word;
    luma_filt[base_px] = f32(word & 0xFFu);
    if (base_px + 1u < params.pixel_count) { luma_filt[base_px + 1u] = f32((word >> 8u) & 0xFFu); }
    if (base_px + 2u < params.pixel_count) { luma_filt[base_px + 2u] = f32((word >> 16u) & 0xFFu); }
    if (base_px + 3u < params.pixel_count) { luma_filt[base_px + 3u] = f32((word >> 24u) & 0xFFu); }
}

// Scatter FFT tile outputs (`192x192` interiors, `48 u32` per row) into `luma_filt` in VRAM
// Dispatched as `(192, num_tiles, 1)` with `@workgroup_size(48, 1, 1)` (4 px per thread -> 192 px)
@compute @workgroup_size(48, 1, 1)
fn pass_scatter_fft_tiles(
    @builtin(workgroup_id) wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let dy = wg.x;
    let tile_idx = wg.y;
    if (tile_idx >= params.num_tiles || dy >= 192u) {
        return;
    }
    let pair = tile_pairs[tile_idx >> 1u];
    let is_b = (tile_idx & 1u) != 0u;
    let x0 = select(pair.xa, pair.xb, is_b);
    let y0 = select(pair.ya, pair.yb, is_b);
    if (x0 == 0xFFFFFFFFu) {
        return;
    }
    let py = y0 + dy;
    if (py >= params.height) {
        return;
    }
    let word = fft_out[tile_idx * 9216u + dy * 48u + lid.x];
    let base_x = x0 + lid.x * 4u;
    let row_off = py * params.width;
    if (base_x < params.width) { luma_filt[row_off + base_x] = f32(word & 0xFFu); }
    if (base_x + 1u < params.width) { luma_filt[row_off + base_x + 1u] = f32((word >> 8u) & 0xFFu); }
    if (base_x + 2u < params.width) { luma_filt[row_off + base_x + 2u] = f32((word >> 16u) & 0xFFu); }
    if (base_x + 3u < params.width) { luma_filt[row_off + base_x + 3u] = f32((word >> 24u) & 0xFFu); }
}

fn apply_delta_px(idx: u32) -> vec3<u32> {
    if (idx >= params.pixel_count) {
        return vec3<u32>(0u);
    }
    let bo = idx * 3u;
    let r = i32(read_rgb_u8(bo));
    let g = i32(read_rgb_u8(bo + 1u));
    let b = i32(read_rgb_u8(bo + 2u));
    let delta = i32(luma_filt[idx]) - i32(read_luma_u8(idx));
    return vec3<u32>(
        u32(clamp(r + delta, 0, 255)),
        u32(clamp(g + delta, 0, 255)),
        u32(clamp(b + delta, 0, 255))
    );
}

// Apply `luma_filt - luma_packed` delta directly to `src_rgb -> dst_rgb` (4 px -> 3 u32)
@compute @workgroup_size(256, 1, 1)
fn pass_apply_rainbow_rgb(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base_px = g * 4u;
    if (base_px >= params.pixel_count) {
        return;
    }
    let p0 = apply_delta_px(base_px);
    let p1 = apply_delta_px(base_px + 1u);
    let p2 = apply_delta_px(base_px + 2u);
    let p3 = apply_delta_px(base_px + 3u);
    let out_idx = g * 3u;
    dst_rgb[out_idx] = p0.x | (p0.y << 8u) | (p0.z << 16u) | (p1.x << 24u);
    dst_rgb[out_idx + 1u] = p1.y | (p1.z << 8u) | (p2.x << 16u) | (p2.y << 24u);
    dst_rgb[out_idx + 2u] = p2.z | (p3.x << 8u) | (p3.y << 16u) | (p3.z << 24u);
}

// Pack `luma_filt` (f32) into `dst_rgb` (u8 in u32) so output lands directly in `work_buf` or `out_buf`!
@compute @workgroup_size(256, 1, 1)
fn pass_pack_luma_filt(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base_px = g * 4u;
    if (base_px >= params.pixel_count) {
        return;
    }
    let y0 = u32(clamp(luma_filt[base_px], 0.0, 255.0));
    let y1 = select(0u, u32(clamp(luma_filt[base_px + 1u], 0.0, 255.0)), base_px + 1u < params.pixel_count);
    let y2 = select(0u, u32(clamp(luma_filt[base_px + 2u], 0.0, 255.0)), base_px + 2u < params.pixel_count);
    let y3 = select(0u, u32(clamp(luma_filt[base_px + 3u], 0.0, 255.0)), base_px + 3u < params.pixel_count);
    dst_rgb[g] = y0 | (y1 << 8u) | (y2 << 16u) | (y3 << 24u);
}

fn read_rgb_clamped(x: i32, y: i32) -> vec3<i32> {
    let cx = u32(clamp(x, 0, i32(params.width) - 1));
    let cy = u32(clamp(y, 0, i32(params.height) - 1));
    let bo = (cy * params.width + cx) * 3u;
    return vec3<i32>(i32(read_rgb_u8(bo)), i32(read_rgb_u8(bo + 1u)), i32(read_rgb_u8(bo + 2u)));
}

fn unsharp_px(idx: u32) -> vec3<u32> {
    if (idx >= params.pixel_count) {
        return vec3<u32>(0u);
    }
    let x = i32(idx % params.width);
    let y = i32(idx / params.width);
    let c00 = read_rgb_clamped(x - 1, y - 1);
    let c10 = read_rgb_clamped(x,     y - 1);
    let c20 = read_rgb_clamped(x + 1, y - 1);
    let c01 = read_rgb_clamped(x - 1, y);
    let c11 = read_rgb_clamped(x,     y);
    let c21 = read_rgb_clamped(x + 1, y);
    let c02 = read_rgb_clamped(x - 1, y + 1);
    let c12 = read_rgb_clamped(x,     y + 1);
    let c22 = read_rgb_clamped(x + 1, y + 1);

    let blur = (c00 + 2 * c10 + c20 + 2 * c01 + 4 * c11 + 2 * c21 + c02 + 2 * c12 + c22 + vec3<i32>(8)) >> vec3<u32>(4u);
    let diff = c11 - blur;
    let q = params.amount_q12;
    let ar = select(0, (diff.x * q + 2048) >> 12u, abs(diff.x) >= 2);
    let ag = select(0, (diff.y * q + 2048) >> 12u, abs(diff.y) >= 2);
    let ab = select(0, (diff.z * q + 2048) >> 12u, abs(diff.z) >= 2);
    return vec3<u32>(
        u32(clamp(c11.x + ar, 0, 255)),
        u32(clamp(c11.y + ag, 0, 255)),
        u32(clamp(c11.z + ab, 0, 255))
    );
}

// Exact 3x3 Gaussian unsharp mask (`src_rgb -> dst_rgb`, 4 px -> 3 u32, matching `tone.rs` 0-LSB!)
@compute @workgroup_size(256, 1, 1)
fn pass_unsharp_rgb(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base_px = g * 4u;
    if (base_px >= params.pixel_count) {
        return;
    }
    let p0 = unsharp_px(base_px);
    let p1 = unsharp_px(base_px + 1u);
    let p2 = unsharp_px(base_px + 2u);
    let p3 = unsharp_px(base_px + 3u);
    let out_idx = g * 3u;
    dst_rgb[out_idx] = p0.x | (p0.y << 8u) | (p0.z << 16u) | (p1.x << 24u);
    dst_rgb[out_idx + 1u] = p1.y | (p1.z << 8u) | (p2.x << 16u) | (p2.y << 24u);
    dst_rgb[out_idx + 2u] = p2.z | (p3.x << 8u) | (p3.y << 16u) | (p3.z << 24u);
}
"#;
