//! WGSL shader source, shared constants, uniforms, and twiddle/mask builders for the GPU 2D FFT.

use bytemuck::{Pod, Zeroable};
use std::f32::consts::PI;

pub(super) const FFT_TILE: usize = 256;
pub(super) const FFT_HALO: usize = 32;
pub(super) const FFT_STRIDE: usize = FFT_TILE - 2 * FFT_HALO; // 192
pub(super) const MAX_BATCH_PAIRS: usize = 32; // 64 real 256x256 tiles per dispatch (covers full 1066x1600 manga page in 1 dispatch)
pub(super) const TILE_OUT_U32_STRIDE: usize = FFT_STRIDE / 4; // 48 u32s = 192 bytes per tile row
pub(super) const TILE_OUT_U32S: usize = FFT_STRIDE * TILE_OUT_U32_STRIDE; // 9,216 u32s = 36 KiB per tile

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct FftParams {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) num_pairs: u32,
    pub(super) _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct TilePair {
    pub(super) xa: u32,
    pub(super) ya: u32,
    pub(super) xb: u32, // 0xFFFF_FFFF indicates unpaired (tile B is zero)
    pub(super) yb: u32,
}

/// Packed Radix-4 twiddle entry matching `filters::Radix4Twiddle` (`3 * vec2<f32>` padded to 32B).
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct GpuRadix4Twiddle {
    pub(super) w1_re: f32,
    pub(super) w1_im: f32,
    pub(super) w2_re: f32,
    pub(super) w2_im: f32,
    pub(super) w3_re: f32,
    pub(super) w3_im: f32,
    pub(super) _pad0: f32,
    pub(super) _pad1: f32,
}

pub(super) const RAINBOW_FFT_WGSL: &str = r#"
struct Params {
    width: u32,
    height: u32,
    num_pairs: u32,
    _pad: u32,
};

struct TilePair {
    xa: u32,
    ya: u32,
    xb: u32,
    yb: u32,
};

struct Radix4Tw {
    w1: vec2<f32>,
    w2: vec2<f32>,
    w3: vec2<f32>,
    _pad: vec2<f32>,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> tile_pairs: array<TilePair>;
@group(0) @binding(2) var<storage, read> src_packed: array<u32>;
@group(0) @binding(3) var<storage, read> mask_buf: array<f32>;
@group(0) @binding(4) var<storage, read_write> buf_a: array<vec2<f32>>;
@group(0) @binding(5) var<storage, read_write> buf_b: array<vec2<f32>>;
@group(0) @binding(6) var<storage, read_write> out_packed: array<u32>;
@group(0) @binding(7) var<storage, read> twiddles: array<Radix4Tw>;

var<workgroup> sh: array<vec2<f32>, 256>;

fn rev4_u8(x: u32) -> u32 {
    return ((x & 3u) << 6u) | ((x & 12u) << 2u) | ((x & 48u) >> 2u) | ((x & 192u) >> 6u);
}

fn mirror_coord(v_in: i32, len_i: i32) -> u32 {
    if (len_i <= 1) {
        return 0u;
    }
    var v: i32 = v_in;
    let last: i32 = len_i - 1;
    for (var iter: u32 = 0u; iter < 8u; iter = iter + 1u) {
        if (v < 0) {
            v = -v;
        } else if (v > last) {
            v = 2 * last - v;
        } else {
            break;
        }
    }
    return u32(clamp(v, 0, last));
}

fn read_luma_u8(x: u32, y: u32) -> f32 {
    let idx: u32 = y * params.width + x;
    let word: u32 = src_packed[idx >> 2u];
    let shift: u32 = (idx & 3u) << 3u;
    return f32((word >> shift) & 0xFFu);
}

fn no_fma_mul(a: f32, b: f32) -> f32 {
    // Prevent Metal/DX12/Vulkan shader compilers from contracting `a * b ± c * d` into FMA,
    // guaranteeing 0-LSB IEEE-754 bit-exact agreement with CPU `erase_rainbow_luma_cpu`.
    return bitcast<f32>(bitcast<u32>(a * b) ^ params._pad);
}

fn cmul_strict(a: vec2<f32>, w: vec2<f32>) -> vec2<f32> {
    let re: f32 = no_fma_mul(a.x, w.x) - no_fma_mul(a.y, w.y);
    let im: f32 = no_fma_mul(a.x, w.y) + no_fma_mul(a.y, w.x);
    return vec2<f32>(re, im);
}

// Exact 4-stage Radix-4 (4^4 = 256) in-place FFT matching CPU `fft256_radix4_x8`
// (`twiddles` layout: [0..4] fwd s1, [4..20] fwd s2, [20..84] fwd s3, [84..168] inv).
fn fft256_radix4(tid: u32, inverse: bool) {
    let inv_base: u32 = select(0u, 84u, inverse);

    // Stage 0: m = 1, len = 4 (all twiddles = 1 + 0i)
    {
        let i0: u32 = tid * 4u;
        let a0: vec2<f32> = sh[i0];
        let a1: vec2<f32> = sh[i0 + 1u];
        let a2: vec2<f32> = sh[i0 + 2u];
        let a3: vec2<f32> = sh[i0 + 3u];

        let u0: vec2<f32> = a0 + a2;
        let u1: vec2<f32> = a0 - a2;
        let v0: vec2<f32> = a1 + a3;
        let v1: vec2<f32> = a1 - a3;

        sh[i0] = u0 + v0;
        sh[i0 + 2u] = u0 - v0;
        if (inverse) {
            sh[i0 + 1u] = vec2<f32>(u1.x - v1.y, u1.y + v1.x);
            sh[i0 + 3u] = vec2<f32>(u1.x + v1.y, u1.y - v1.x);
        } else {
            sh[i0 + 1u] = vec2<f32>(u1.x + v1.y, u1.y - v1.x);
            sh[i0 + 3u] = vec2<f32>(u1.x - v1.y, u1.y + v1.x);
        }
        workgroupBarrier();
    }

    // Stages 1..3: m = 4, 16, 64
    var m: u32 = 4u;
    var tw_off: u32 = inv_base;
    for (var stage: u32 = 1u; stage < 4u; stage = stage + 1u) {
        let blk: u32 = tid / m;
        let j: u32 = tid - blk * m;
        let i0: u32 = blk * (m * 4u) + j;
        let i1: u32 = i0 + m;
        let i2: u32 = i0 + 2u * m;
        let i3: u32 = i0 + 3u * m;

        let a0: vec2<f32> = sh[i0];
        let a1: vec2<f32> = sh[i1];
        let a2: vec2<f32> = sh[i2];
        let a3: vec2<f32> = sh[i3];

        var t1: vec2<f32> = a1;
        var t2: vec2<f32> = a2;
        var t3: vec2<f32> = a3;
        if (j != 0u) {
            let tw: Radix4Tw = twiddles[tw_off + j];
            t1 = cmul_strict(a1, tw.w1);
            t2 = cmul_strict(a2, tw.w2);
            t3 = cmul_strict(a3, tw.w3);
        }

        let u0: vec2<f32> = a0 + t2;
        let u1: vec2<f32> = a0 - t2;
        let v0: vec2<f32> = t1 + t3;
        let v1: vec2<f32> = t1 - t3;

        sh[i0] = u0 + v0;
        sh[i2] = u0 - v0;
        if (inverse) {
            sh[i1] = vec2<f32>(u1.x - v1.y, u1.y + v1.x);
            sh[i3] = vec2<f32>(u1.x + v1.y, u1.y - v1.x);
        } else {
            sh[i1] = vec2<f32>(u1.x + v1.y, u1.y - v1.x);
            sh[i3] = vec2<f32>(u1.x - v1.y, u1.y + v1.x);
        }
        workgroupBarrier();
        tw_off = tw_off + m;
        m = m * 4u;
    }
}

@compute @workgroup_size(64, 1, 1)
fn pass1_row_fft(
    @builtin(workgroup_id) wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let row: u32 = wg.x;
    let pair_idx: u32 = wg.y;
    let tid: u32 = lid.x;
    let tp: TilePair = tile_pairs[pair_idx];
    let w_i: i32 = i32(params.width);
    let h_i: i32 = i32(params.height);
    let sya: u32 = mirror_coord(i32(tp.ya) + i32(row) - 32, h_i);
    let has_b: bool = tp.xb != 0xFFFFFFFFu;
    let syb: u32 = select(0u, mirror_coord(i32(tp.yb) + i32(row) - 32, h_i), has_b);

    for (var k: u32 = 0u; k < 4u; k = k + 1u) {
        let idx: u32 = tid + k * 64u;
        let src_x: u32 = rev4_u8(idx);
        let sxa: u32 = mirror_coord(i32(tp.xa) + i32(src_x) - 32, w_i);
        let va: f32 = read_luma_u8(sxa, sya);
        var vb: f32 = 0.0;
        if (has_b) {
            let sxb: u32 = mirror_coord(i32(tp.xb) + i32(src_x) - 32, w_i);
            vb = read_luma_u8(sxb, syb);
        }
        sh[idx] = vec2<f32>(va, vb);
    }
    workgroupBarrier();
    fft256_radix4(tid, false);

    let tile_base: u32 = pair_idx * 65536u;
    for (var k: u32 = 0u; k < 4u; k = k + 1u) {
        let idx: u32 = tid + k * 64u;
        // Transpose-write `[pair][kx][row]` so pass2 reads one contiguous 256-elem line per workgroup.
        buf_a[tile_base + idx * 256u + row] = sh[idx];
    }
}

@compute @workgroup_size(64, 1, 1)
fn pass2_col_fft_mask_ifft(
    @builtin(workgroup_id) wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let col: u32 = wg.x;
    let pair_idx: u32 = wg.y;
    let tid: u32 = lid.x;
    let tile_base: u32 = pair_idx * 65536u;

    for (var k: u32 = 0u; k < 4u; k = k + 1u) {
        let idx: u32 = tid + k * 64u;
        let rev: u32 = rev4_u8(idx);
        sh[idx] = buf_a[tile_base + col * 256u + rev];
    }
    workgroupBarrier();
    fft256_radix4(tid, false);

    // Apply pre-scaled (1 / 65536) symmetric diagonal mask & base-4 digit-reverse in shared mem
    // (exact `[ky * 256 + kx]` indexing matching CPU `rainbow_mask_scaled()`).
    let r0: u32 = rev4_u8(tid);
    let r1: u32 = rev4_u8(tid + 64u);
    let r2: u32 = rev4_u8(tid + 128u);
    let r3: u32 = rev4_u8(tid + 192u);
    var masked0: vec2<f32> = sh[r0] * mask_buf[r0 * 256u + col];
    var masked1: vec2<f32> = sh[r1] * mask_buf[r1 * 256u + col];
    var masked2: vec2<f32> = sh[r2] * mask_buf[r2 * 256u + col];
    var masked3: vec2<f32> = sh[r3] * mask_buf[r3 * 256u + col];
    workgroupBarrier();
    sh[tid] = masked0;
    sh[tid + 64u] = masked1;
    sh[tid + 128u] = masked2;
    sh[tid + 192u] = masked3;
    workgroupBarrier();

    fft256_radix4(tid, true);

    // Transpose-write ONLY the 192 valid interior rows [32..224] as `[pair][dy][col]`
    // so pass3 reads one contiguous 256-elem line per workgroup (`dy * 256 + rev`).
    let tile_base_192: u32 = pair_idx * 49152u;
    if (tid >= 32u) {
        buf_b[tile_base_192 + (tid - 32u) * 256u + col] = sh[tid];
    }
    buf_b[tile_base_192 + (tid + 32u) * 256u + col] = sh[tid + 64u];
    buf_b[tile_base_192 + (tid + 96u) * 256u + col] = sh[tid + 128u];
    if (tid < 32u) {
        buf_b[tile_base_192 + (tid + 160u) * 256u + col] = sh[tid + 192u];
    }
}

@compute @workgroup_size(64, 1, 1)
fn pass3_row_ifft_pack(
    @builtin(workgroup_id) wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    // Dispatched for ONLY the 192 valid interior rows (`dy = 0..192`) — 25% less work than 256!
    let dy: u32 = wg.x;
    let pair_idx: u32 = wg.y;
    let tid: u32 = lid.x;
    let tile_base_192: u32 = pair_idx * 49152u;

    for (var k: u32 = 0u; k < 4u; k = k + 1u) {
        let idx: u32 = tid + k * 64u;
        let rev: u32 = rev4_u8(idx);
        sh[idx] = buf_b[tile_base_192 + dy * 256u + rev];
    }
    workgroupBarrier();
    fft256_radix4(tid, true);

    // Pack valid 192-pixel interior [32..224] (48 u32s per row, zero races)
    if (tid < 48u) {
        let bx: u32 = 32u + tid * 4u;
        let a0: u32 = u32(clamp(sh[bx].x, 0.0, 255.0) + 0.5);
        let a1: u32 = u32(clamp(sh[bx + 1u].x, 0.0, 255.0) + 0.5);
        let a2: u32 = u32(clamp(sh[bx + 2u].x, 0.0, 255.0) + 0.5);
        let a3: u32 = u32(clamp(sh[bx + 3u].x, 0.0, 255.0) + 0.5);
        let word_a: u32 = a0 | (a1 << 8u) | (a2 << 16u) | (a3 << 24u);
        let out_a_base: u32 = (pair_idx * 2u) * 9216u;
        out_packed[out_a_base + dy * 48u + tid] = word_a;

        let tp: TilePair = tile_pairs[pair_idx];
        if (tp.xb != 0xFFFFFFFFu) {
            let b0: u32 = u32(clamp(sh[bx].y, 0.0, 255.0) + 0.5);
            let b1: u32 = u32(clamp(sh[bx + 1u].y, 0.0, 255.0) + 0.5);
            let b2: u32 = u32(clamp(sh[bx + 2u].y, 0.0, 255.0) + 0.5);
            let b3: u32 = u32(clamp(sh[bx + 3u].y, 0.0, 255.0) + 0.5);
            let word_b: u32 = b0 | (b1 << 8u) | (b2 << 16u) | (b3 << 24u);
            let out_b_base: u32 = (pair_idx * 2u + 1u) * 9216u;
            out_packed[out_b_base + dy * 48u + tid] = word_b;
        }
    }
}
"#;

pub(super) fn build_rainbow_mask_bytes() -> Vec<f32> {
    let inv_n2 = 1.0f32 / ((FFT_TILE * FFT_TILE) as f32);
    let mut mask = vec![inv_n2; FFT_TILE * FFT_TILE];
    let n = FFT_TILE as f32;
    for ky in 0..FFT_TILE {
        let fy = if ky <= FFT_TILE / 2 {
            ky as f32 / n
        } else {
            (ky as i32 - FFT_TILE as i32) as f32 / n
        };
        for kx in 0..FFT_TILE {
            let fx = if kx <= FFT_TILE / 2 {
                kx as f32 / n
            } else {
                (kx as i32 - FFT_TILE as i32) as f32 / n
            };
            let r = (fx * fx + fy * fy).sqrt();
            if r <= 0.27 {
                continue;
            }
            let deg = fy.atan2(fx).to_degrees().rem_euclid(360.0);
            let rem = (deg - 45.0).rem_euclid(90.0);
            let angle_dist = rem.min(90.0 - rem);
            if angle_dist >= 13.0 {
                continue;
            }
            let rw = if r >= 0.30 {
                1.0
            } else {
                0.5 * (1.0 - (PI * (r - 0.27) / 0.03).cos())
            };
            let aw = if angle_dist <= 10.0 {
                1.0
            } else {
                0.5 * (1.0 + (PI * (angle_dist - 10.0) / 3.0).cos())
            };
            mask[ky * FFT_TILE + kx] = (1.0 - 0.90 * (rw * aw)) * inv_n2;
        }
    }
    mask
}

/// Build the exact same `f64`-derived Radix-4 twiddle tables as `filters::radix4_twiddle_tables()`.
/// Layout: fwd s1 (4) + fwd s2 (16) + fwd s3 (64) + inv s1 (4) + inv s2 (16) + inv s3 (64) = 168.
pub(super) fn build_radix4_twiddle_bytes() -> Vec<GpuRadix4Twiddle> {
    let mut out = Vec::with_capacity(168);
    for &inverse in &[false, true] {
        for &m in &[4usize, 16, 64] {
            let len = (m * 4) as f64;
            let step = (2.0 * std::f64::consts::PI) / len;
            for j in 0..m {
                let a = step * (j as f64);
                let (s1, c1) = a.sin_cos();
                let (s2, c2) = (2.0 * a).sin_cos();
                let (s3, c3) = (3.0 * a).sin_cos();
                let sign = if inverse { 1.0 } else { -1.0 };
                out.push(GpuRadix4Twiddle {
                    w1_re: c1 as f32,
                    w1_im: (sign * s1) as f32,
                    w2_re: c2 as f32,
                    w2_im: (sign * s2) as f32,
                    w3_re: c3 as f32,
                    w3_im: (sign * s3) as f32,
                    _pad0: 0.0,
                    _pad1: 0.0,
                });
            }
        }
    }
    out
}

pub(super) fn fill_tile_pairs(
    chunk: &[(usize, usize)],
    pair_buf: &mut [TilePair; MAX_BATCH_PAIRS],
) -> usize {
    let num_pairs = chunk.len().div_ceil(2);
    for (pi, ps) in chunk.chunks(2).enumerate() {
        let (xa, ya) = ps[0];
        let (xb, yb) = if ps.len() == 2 {
            (ps[1].0 as u32, ps[1].1 as u32)
        } else {
            (u32::MAX, 0)
        };
        pair_buf[pi] = TilePair {
            xa: xa as u32,
            ya: ya as u32,
            xb,
            yb,
        };
    }
    num_pairs
}
