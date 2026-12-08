//! Cross-platform `wgpu` + WGSL GPU compute accelerator (Metal on macOS, DX12/Vulkan on Windows,
//! Vulkan on Linux) with automatic, silent CPU fallback when no GPU adapter is available or when
//! all GPU command slots are currently saturated by other worker threads.
//!
//! Runs the Kaleido 3 / Colorsoft 2D Radix-4 FFT rainbow eraser (`try_erase_rainbow_luma_gpu`)
//! with 0-LSB IEEE-754 bit-exact agreement with CPU `erase_rainbow_luma_cpu` (using the exact
//! same `f64`-derived twiddle tables and FMA-free complex multiplications).

use bytemuck::{Pod, Zeroable};
use sha2::{Digest, Sha256};
use std::f32::consts::PI;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, Ordering as AtomicOrdering},
};

const PIPELINE_CACHE_MAGIC: &[u8; 8] = b"KTGPU001";
const MAX_PIPELINE_CACHE_BYTES: usize = 64 * 1024 * 1024;

const FFT_TILE: usize = 256;
const FFT_HALO: usize = 32;
const FFT_STRIDE: usize = FFT_TILE - 2 * FFT_HALO; // 192
const MAX_BATCH_PAIRS: usize = 32; // 64 real 256x256 tiles per dispatch (covers full 1066x1600 manga page in 1 dispatch)
const TILE_OUT_U32_STRIDE: usize = FFT_STRIDE / 4; // 48 u32s = 192 bytes per tile row
const TILE_OUT_U32S: usize = FFT_STRIDE * TILE_OUT_U32_STRIDE; // 9,216 u32s = 36 KiB per tile
const MAX_GPU_SLOTS: usize = 8;
/// Minimum pixel count before GPU dispatch overhead pays off over SIMD CPU for 2D FFT.
const GPU_MIN_PIXELS: usize = 512 * 512;
/// Maximum packed luma page size allowed on GPU (128 MiB = 134M pixels) to prevent VRAM exhaustion.
const MAX_GPU_SRC_BYTES: usize = 128 * 1024 * 1024;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct FftParams {
    width: u32,
    height: u32,
    num_pairs: u32,
    _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct TilePair {
    xa: u32,
    ya: u32,
    xb: u32, // 0xFFFF_FFFF indicates unpaired (tile B is zero)
    yb: u32,
}

/// Packed Radix-4 twiddle entry matching `filters::Radix4Twiddle` (`3 * vec2<f32>` padded to 32B).
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuRadix4Twiddle {
    w1_re: f32,
    w1_im: f32,
    w2_re: f32,
    w2_im: f32,
    w3_re: f32,
    w3_im: f32,
    _pad0: f32,
    _pad1: f32,
}

const RAINBOW_FFT_WGSL: &str = r#"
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

struct GpuSlot {
    params_buf: wgpu::Buffer,
    pairs_buf: wgpu::Buffer,
    src_buf: wgpu::Buffer,
    src_cap_bytes: usize,
    buf_a: wgpu::Buffer,
    buf_b: wgpu::Buffer,
    out_buf: wgpu::Buffer,
    staging_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

struct GpuCompute {
    device: wgpu::Device,
    queue: wgpu::Queue,
    bgl: wgpu::BindGroupLayout,
    mask_buf: wgpu::Buffer,
    twiddle_buf: wgpu::Buffer,
    pass1: wgpu::ComputePipeline,
    pass2: wgpu::ComputePipeline,
    pass3: wgpu::ComputePipeline,
    max_src_bytes: usize,
    slots: Vec<Mutex<Option<GpuSlot>>>,
}

fn build_rainbow_mask_bytes() -> Vec<f32> {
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
fn build_radix4_twiddle_bytes() -> Vec<GpuRadix4Twiddle> {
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

/// Upload `src` into a 4-byte-aligned GPU buffer without any heap scratch allocation or full copy.
fn write_packed_u8_buffer(queue: &wgpu::Queue, buf: &wgpu::Buffer, src: &[u8]) {
    let aligned_len = src.len() & !3;
    if aligned_len > 0 {
        queue.write_buffer(buf, 0, &src[..aligned_len]);
    }
    let rem = src.len() - aligned_len;
    if rem > 0 {
        let mut tail = [0u8; 4];
        tail[..rem].copy_from_slice(&src[aligned_len..]);
        queue.write_buffer(buf, aligned_len as u64, &tail);
    }
}

fn shader_source_digest() -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(RAINBOW_FFT_WGSL.as_bytes());
    hasher.finalize().into()
}

fn pipeline_cache_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("KINDLE_THING_SHADER_CACHE_DIR")
        && !dir.is_empty()
    {
        return Some(PathBuf::from(dir));
    }
    directories::ProjectDirs::from("com", "kindlething", "KindleThing")
        .map(|dirs| dirs.cache_dir().join("shader-cache"))
}

fn pipeline_cache_filename(cache_key: &str, shader_digest: &[u8; 32]) -> String {
    let safe_key: String = cache_key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let short_hash = hex::encode(&shader_digest[..8]);
    format!("{safe_key}_{short_hash}.bin")
}

fn encode_pipeline_cache_envelope(shader_digest: &[u8; 32], payload: &[u8]) -> Vec<u8> {
    let payload_digest: [u8; 32] = Sha256::digest(payload).into();
    let mut out = Vec::with_capacity(8 + 32 + 32 + payload.len());
    out.extend_from_slice(PIPELINE_CACHE_MAGIC);
    out.extend_from_slice(shader_digest);
    out.extend_from_slice(&payload_digest);
    out.extend_from_slice(payload);
    out
}

fn decode_pipeline_cache_envelope(
    raw: &[u8],
    expected_shader_digest: &[u8; 32],
) -> Option<Vec<u8>> {
    const HEADER_LEN: usize = 8 + 32 + 32;
    if raw.len() <= HEADER_LEN || raw.len() - HEADER_LEN > MAX_PIPELINE_CACHE_BYTES {
        return None;
    }
    if &raw[..8] != PIPELINE_CACHE_MAGIC {
        return None;
    }
    if &raw[8..40] != expected_shader_digest {
        return None;
    }
    let payload = &raw[HEADER_LEN..];
    let actual_digest: [u8; 32] = Sha256::digest(payload).into();
    if actual_digest.as_slice() != &raw[40..72] {
        return None;
    }
    Some(payload.to_vec())
}

fn load_pipeline_cache_bytes(cache_path: &Path, shader_digest: &[u8; 32]) -> Option<Vec<u8>> {
    let meta = fs::metadata(cache_path).ok()?;
    if !meta.is_file() || meta.len() > (MAX_PIPELINE_CACHE_BYTES as u64 + 72) {
        return None;
    }
    let raw = fs::read(cache_path).ok()?;
    decode_pipeline_cache_envelope(&raw, shader_digest)
}

fn save_pipeline_cache_bytes(
    cache_dir: &Path,
    cache_key: &str,
    cache_path: &Path,
    shader_digest: &[u8; 32],
    payload: &[u8],
) {
    if payload.is_empty() || payload.len() > MAX_PIPELINE_CACHE_BYTES {
        return;
    }
    if fs::create_dir_all(cache_dir).is_err() {
        return;
    }
    let encoded = encode_pipeline_cache_envelope(shader_digest, payload);
    let tmp_path = cache_path.with_extension(format!("tmp.{}", std::process::id()));
    if fs::write(&tmp_path, &encoded).is_ok() {
        if crate::platform::replace_file(&tmp_path, cache_path).is_err() {
            let _ = fs::remove_file(&tmp_path);
        } else {
            // Prune stale cache files for this adapter key from older WGSL shader revisions.
            let prefix = format!(
                "{}_",
                cache_key
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect::<String>()
            );
            let keep_name = cache_path.file_name();
            if let Ok(entries) = fs::read_dir(cache_dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if Some(name.as_os_str()) == keep_name {
                        continue;
                    }
                    let s = name.to_string_lossy();
                    if s.starts_with(&prefix) && s.ends_with(".bin") {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
        }
    }
}

static GPU_INSTANCE: OnceLock<Option<GpuCompute>> = OnceLock::new();

impl GpuCompute {
    fn get() -> Option<&'static Self> {
        GPU_INSTANCE.get_or_init(Self::try_init).as_ref()
    }

    fn try_init() -> Option<Self> {
        if std::env::var_os("KINDLE_THING_DISABLE_GPU").is_some() {
            return None;
        }
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = smol::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))
        .ok()?;

        // Skip slow CPU software rasterizers — our SIMD CPU path is much faster than SwiftShader/WARP.
        let adapter_info = adapter.get_info();
        if adapter_info.device_type == wgpu::DeviceType::Cpu {
            return None;
        }

        let adapter_limits = adapter.limits();
        let min_buf_bytes = (MAX_BATCH_PAIRS * FFT_TILE * FFT_TILE * 8) as u64; // 16 MiB
        if adapter_limits.max_compute_workgroup_size_x < 256
            || adapter_limits.max_compute_invocations_per_workgroup < 256
            || adapter_limits.max_compute_workgroups_per_dimension < 256
            || adapter_limits.max_compute_workgroup_storage_size < 8192
            || adapter_limits.max_storage_buffers_per_shader_stage < 7
            || adapter_limits.max_storage_buffer_binding_size < min_buf_bytes
            || adapter_limits.max_buffer_size < min_buf_bytes
        {
            return None;
        }

        let max_src_bytes = (MAX_GPU_SRC_BYTES as u64)
            .min(adapter_limits.max_storage_buffer_binding_size)
            .min(adapter_limits.max_buffer_size) as usize;
        let mut required_limits =
            wgpu::Limits::downlevel_defaults().using_resolution(adapter_limits);
        required_limits.max_storage_buffers_per_shader_stage =
            required_limits.max_storage_buffers_per_shader_stage.max(7);
        required_limits.max_storage_buffer_binding_size = max_src_bytes as u64;
        required_limits.max_buffer_size = max_src_bytes as u64;
        required_limits.max_compute_workgroup_size_x =
            required_limits.max_compute_workgroup_size_x.max(256);
        required_limits.max_compute_invocations_per_workgroup = required_limits
            .max_compute_invocations_per_workgroup
            .max(256);
        required_limits.max_compute_workgroups_per_dimension = required_limits
            .max_compute_workgroups_per_dimension
            .max(256);
        required_limits.max_compute_workgroup_storage_size =
            required_limits.max_compute_workgroup_storage_size.max(8192);

        let supports_pipeline_cache = adapter.features().contains(wgpu::Features::PIPELINE_CACHE);
        let required_features = if supports_pipeline_cache {
            wgpu::Features::PIPELINE_CACHE
        } else {
            wgpu::Features::empty()
        };

        let (device, queue) = smol::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("kindle-thing-compute"),
            required_features,
            required_limits,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            trace: wgpu::Trace::Off,
        }))
        .ok()?;

        // Persistent on-disk compiled pipeline cache (active on Vulkan; Metal/DX12 also persist
        // compiled shaders natively via OS driver caches, and will light up automatically here
        // once wgpu enables `Features::PIPELINE_CACHE` on those backends).
        let shader_digest = shader_source_digest();
        let disk_cache_target = supports_pipeline_cache
            .then(|| {
                let key = wgpu::util::pipeline_cache_key(&adapter_info)?;
                let dir = pipeline_cache_dir()?;
                let path = dir.join(pipeline_cache_filename(&key, &shader_digest));
                Some((dir, key, path))
            })
            .flatten();
        let loaded_cache_bytes = disk_cache_target
            .as_ref()
            .and_then(|(_, _, path)| load_pipeline_cache_bytes(path, &shader_digest));
        let pipeline_cache = supports_pipeline_cache.then(|| {
            // SAFETY: `loaded_cache_bytes`, when `Some`, was produced by a prior call to
            // `PipelineCache::get_data` for this exact `(adapter_key, shader_digest)` and passed
            // our magic header + SHA-256 integrity verification (`decode_pipeline_cache_envelope`).
            // `fallback: true` guarantees graceful rebuild if the GPU driver version changed.
            unsafe {
                device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
                    label: Some("kindle-thing-pipeline-cache"),
                    data: loaded_cache_bytes.as_deref(),
                    fallback: true,
                })
            }
        });

        // --- Pipeline 1: Rainbow 2D Radix-4 FFT ---
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("rainbow-fft-wgsl"),
            source: wgpu::ShaderSource::Wgsl(RAINBOW_FFT_WGSL.into()),
        });

        let ro_storage = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let rw_storage = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: false },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let uniform = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rainbow-fft-bgl"),
            entries: &[
                uniform(0),
                ro_storage(1),
                ro_storage(2),
                ro_storage(3),
                rw_storage(4),
                rw_storage(5),
                rw_storage(6),
                ro_storage(7),
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rainbow-fft-layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });

        let cache_ref = pipeline_cache.as_ref();
        let make_pipeline = |entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipeline_layout),
                module: &shader,
                entry_point: Some(entry),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: cache_ref,
            })
        };

        // Compile all 3 FFT compute pipelines concurrently across CPU cores so cold init is fast.
        let (pass1, pass2, pass3) = std::thread::scope(|s| {
            let h1 = s.spawn(|| make_pipeline("pass1_row_fft"));
            let h2 = s.spawn(|| make_pipeline("pass2_col_fft_mask_ifft"));
            let p3 = make_pipeline("pass3_row_ifft_pack");
            (h1.join().ok(), h2.join().ok(), p3)
        });
        let (pass1, pass2) = (pass1?, pass2?);

        if let (Some(cache), Some((cache_dir, cache_key, cache_path))) =
            (pipeline_cache.as_ref(), disk_cache_target.as_ref())
            && let Some(new_data) = cache.get_data()
            && loaded_cache_bytes.as_deref() != Some(new_data.as_slice())
        {
            save_pipeline_cache_bytes(cache_dir, cache_key, cache_path, &shader_digest, &new_data);
        }

        let mask = build_rainbow_mask_bytes();
        let mask_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rainbow-mask"),
            size: (mask.len() * std::mem::size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&mask_buf, 0, bytemuck::cast_slice(&mask));

        let twiddles = build_radix4_twiddle_bytes();
        let twiddle_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rainbow-twiddles"),
            size: (twiddles.len() * std::mem::size_of::<GpuRadix4Twiddle>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&twiddle_buf, 0, bytemuck::cast_slice(&twiddles));

        let mut slots = Vec::with_capacity(MAX_GPU_SLOTS);
        for _ in 0..MAX_GPU_SLOTS {
            slots.push(Mutex::new(None));
        }

        Some(Self {
            device,
            queue,
            bgl,
            mask_buf,
            twiddle_buf,
            pass1,
            pass2,
            pass3,
            max_src_bytes,
            slots,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn create_bind_group(
        device: &wgpu::Device,
        bgl: &wgpu::BindGroupLayout,
        params_buf: &wgpu::Buffer,
        pairs_buf: &wgpu::Buffer,
        src_buf: &wgpu::Buffer,
        mask_buf: &wgpu::Buffer,
        buf_a: &wgpu::Buffer,
        buf_b: &wgpu::Buffer,
        out_buf: &wgpu::Buffer,
        twiddle_buf: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rainbow-fft-bg"),
            layout: bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: pairs_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: src_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: mask_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: buf_a.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: buf_b.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: out_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: twiddle_buf.as_entire_binding(),
                },
            ],
        })
    }

    fn create_slot(
        device: &wgpu::Device,
        bgl: &wgpu::BindGroupLayout,
        mask_buf: &wgpu::Buffer,
        twiddle_buf: &wgpu::Buffer,
    ) -> GpuSlot {
        let params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fft-params"),
            size: std::mem::size_of::<FftParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let pairs_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fft-pairs"),
            size: (MAX_BATCH_PAIRS * std::mem::size_of::<TilePair>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let initial_src_cap = 4 * 1024 * 1024; // 4 MiB covers up to ~2048x2048 without realloc
        let src_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fft-src"),
            size: initial_src_cap as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let complex_tile_bytes = (MAX_BATCH_PAIRS * FFT_TILE * FFT_TILE * 8) as u64; // 16 MiB
        let buf_a = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fft-buf-a"),
            size: complex_tile_bytes,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        // `buf_b` only stores the 192 valid interior rows per pair (12 MiB, 25% less VRAM)
        let buf_b_bytes = (MAX_BATCH_PAIRS * FFT_STRIDE * FFT_TILE * 8) as u64;
        let buf_b = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fft-buf-b"),
            size: buf_b_bytes,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let out_bytes = (MAX_BATCH_PAIRS * 2 * TILE_OUT_U32S * 4) as u64; // 2.25 MiB
        let out_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fft-out"),
            size: out_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let staging_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fft-staging"),
            size: out_bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = Self::create_bind_group(
            device,
            bgl,
            &params_buf,
            &pairs_buf,
            &src_buf,
            mask_buf,
            &buf_a,
            &buf_b,
            &out_buf,
            twiddle_buf,
        );
        GpuSlot {
            params_buf,
            pairs_buf,
            src_buf,
            src_cap_bytes: initial_src_cap,
            buf_a,
            buf_b,
            out_buf,
            staging_buf,
            bind_group,
        }
    }

    fn run_luma_in_slot(
        &self,
        slot: &mut GpuSlot,
        src: &[u8],
        dst: &mut [u8],
        width: usize,
        height: usize,
        active_tiles: &[(usize, usize)],
    ) -> bool {
        let padded_len = (src.len() + 3) & !3;
        if padded_len == 0 || padded_len > self.max_src_bytes {
            return false;
        }
        if padded_len > slot.src_cap_bytes {
            let new_cap = padded_len.next_power_of_two().min(self.max_src_bytes);
            slot.src_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("fft-src"),
                size: new_cap as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            slot.src_cap_bytes = new_cap;
            slot.bind_group = Self::create_bind_group(
                &self.device,
                &self.bgl,
                &slot.params_buf,
                &slot.pairs_buf,
                &slot.src_buf,
                &self.mask_buf,
                &slot.buf_a,
                &slot.buf_b,
                &slot.out_buf,
                &self.twiddle_buf,
            );
        }

        write_packed_u8_buffer(&self.queue, &slot.src_buf, src);

        let mut pair_buf = [TilePair::zeroed(); MAX_BATCH_PAIRS];
        let tile_out_bytes = TILE_OUT_U32S * 4; // 36,864 bytes

        for chunk in active_tiles.chunks(MAX_BATCH_PAIRS * 2) {
            let num_pairs = chunk.len().div_ceil(2);
            for (pi, pair_slice) in chunk.chunks(2).enumerate() {
                let (xa, ya) = pair_slice[0];
                let (xb, yb) = if pair_slice.len() == 2 {
                    (pair_slice[1].0 as u32, pair_slice[1].1 as u32)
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

            let params = FftParams {
                width: width as u32,
                height: height as u32,
                num_pairs: num_pairs as u32,
                _pad: 0,
            };
            self.queue
                .write_buffer(&slot.params_buf, 0, bytemuck::bytes_of(&params));
            self.queue.write_buffer(
                &slot.pairs_buf,
                0,
                bytemuck::cast_slice(&pair_buf[..num_pairs]),
            );

            let copy_bytes = (chunk.len() * tile_out_bytes) as u64;
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("rainbow-fft-enc"),
                });
            {
                let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("rainbow-fft-pass"),
                    timestamp_writes: None,
                });
                cpass.set_bind_group(0, &slot.bind_group, &[]);
                cpass.set_pipeline(&self.pass1);
                cpass.dispatch_workgroups(FFT_TILE as u32, num_pairs as u32, 1);
                cpass.set_pipeline(&self.pass2);
                cpass.dispatch_workgroups(FFT_TILE as u32, num_pairs as u32, 1);
                cpass.set_pipeline(&self.pass3);
                cpass.dispatch_workgroups(FFT_STRIDE as u32, num_pairs as u32, 1);
            }
            encoder.copy_buffer_to_buffer(&slot.out_buf, 0, &slot.staging_buf, 0, copy_bytes);
            let submission = self.queue.submit(Some(encoder.finish()));

            let slice = slot.staging_buf.slice(..copy_bytes);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |res| {
                let _ = tx.send(res);
            });
            if self
                .device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission),
                    timeout: Some(std::time::Duration::from_secs(30)),
                })
                .is_err()
            {
                slot.staging_buf.unmap();
                return false;
            }
            if !matches!(rx.recv(), Ok(Ok(()))) {
                return false;
            }

            {
                let mapped = slice.get_mapped_range();
                for (ti, &(x0, y0)) in chunk.iter().enumerate() {
                    let bw = (width - x0).min(FFT_STRIDE);
                    let bh = (height - y0).min(FFT_STRIDE);
                    let tile_slice = &mapped[ti * tile_out_bytes..(ti + 1) * tile_out_bytes];
                    for dy in 0..bh {
                        let src_row = &tile_slice[dy * FFT_STRIDE..dy * FFT_STRIDE + bw];
                        let dst_off = (y0 + dy) * width + x0;
                        dst[dst_off..dst_off + bw].copy_from_slice(src_row);
                    }
                }
            }
            slot.staging_buf.unmap();
        }
        true
    }
}

/// Attempt to run the Kaleido 3 / Colorsoft 2D FFT rainbow-eraser filter on the GPU using
/// cross-platform `wgpu` compute shaders (exact 4-stage Radix-4 matching CPU `erase_rainbow_luma_cpu`).
///
/// Uses non-blocking `try_lock()` across the GPU slot pool so multi-core CPU workers never stall
/// waiting on the GPU; returns `true` if the GPU processed all `active_tiles`, or `false` if the
/// caller should run the SIMD CPU fallback.
pub(crate) fn try_erase_rainbow_luma_gpu(
    src: &[u8],
    dst: &mut [u8],
    width: usize,
    height: usize,
    active_tiles: &[(usize, usize)],
) -> bool {
    if active_tiles.is_empty()
        || width < FFT_HALO
        || height < FFT_HALO
        || width.saturating_mul(height) < GPU_MIN_PIXELS
        || src.len() != width.saturating_mul(height)
        || dst.len() != src.len()
        || src.len() + 3 > MAX_GPU_SRC_BYTES
    {
        return false;
    }
    let Some(gpu) = GpuCompute::get() else {
        return false;
    };
    for slot_mutex in &gpu.slots {
        if let Ok(mut guard) = slot_mutex.try_lock() {
            let slot = guard.get_or_insert_with(|| {
                GpuCompute::create_slot(&gpu.device, &gpu.bgl, &gpu.mask_buf, &gpu.twiddle_buf)
            });
            return gpu.run_luma_in_slot(slot, src, dst, width, height, active_tiles);
        }
    }
    false
}

/// Release all idle per-slot GPU compute buffers (up to ~36 MiB per slot) once conversions
/// finish so unified memory / VRAM is returned to the OS while the app is idle.
#[cfg_attr(any(test, feature = "fake-ui"), allow(dead_code))]
pub(crate) fn release_idle_buffers() {
    let Some(Some(gpu)) = GPU_INSTANCE.get() else {
        return;
    };
    let mut freed = false;
    for slot_mutex in &gpu.slots {
        if let Ok(mut guard) = slot_mutex.try_lock()
            && guard.take().is_some()
        {
            freed = true;
        }
    }
    if freed {
        let _ = gpu.device.poll(wgpu::PollType::Poll);
    }
}

/// Warm up the GPU device and compiled shader pipelines asynchronously. Left opt-in (called
/// lazily on first rainbow-erased conversion) so startup idle RSS stays low.
#[allow(dead_code)]
pub(crate) fn prewarm_async() {
    if std::env::var_os("KINDLE_THING_DISABLE_GPU").is_some() {
        return;
    }
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, AtomicOrdering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("kindle-thing-gpu-warm".into())
        .spawn(|| {
            let _ = GpuCompute::get();
        });
}

/// Returns `true` if a hardware `wgpu` compute adapter is available on this machine.
#[cfg(test)]
pub(crate) fn is_gpu_compute_available() -> bool {
    GpuCompute::get().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipeline_cache_envelope_validates_integrity_and_prunes_stale_entries() {
        let digest_a = shader_source_digest();
        let mut digest_b = digest_a;
        digest_b[0] ^= 0xFF;

        let payload = b"vulkan-pipeline-cache-binary-blob-v1";
        let encoded = encode_pipeline_cache_envelope(&digest_a, payload);
        assert_eq!(
            decode_pipeline_cache_envelope(&encoded, &digest_a).as_deref(),
            Some(payload.as_slice())
        );

        // Reject shader source mismatch
        assert!(decode_pipeline_cache_envelope(&encoded, &digest_b).is_none());

        // Reject corrupted payload byte
        let mut corrupted = encoded.clone();
        *corrupted.last_mut().unwrap() ^= 0x01;
        assert!(decode_pipeline_cache_envelope(&corrupted, &digest_a).is_none());

        // Reject bad magic & truncated file
        let mut bad_magic = encoded.clone();
        bad_magic[0] = b'X';
        assert!(decode_pipeline_cache_envelope(&bad_magic, &digest_a).is_none());
        assert!(decode_pipeline_cache_envelope(&encoded[..40], &digest_a).is_none());

        // Disk save + load + stale-revision pruning
        let dir =
            std::env::temp_dir().join(format!("kt-shader-cache-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let key = "wgpu_pipeline_cache_vulkan_4318_9999";
        let old_path = dir.join(pipeline_cache_filename(key, &digest_b));
        let new_path = dir.join(pipeline_cache_filename(key, &digest_a));
        fs::write(&old_path, b"stale").unwrap();

        save_pipeline_cache_bytes(&dir, key, &new_path, &digest_a, payload);
        assert!(!old_path.exists(), "stale cache file should be pruned");
        assert_eq!(
            load_pipeline_cache_bytes(&new_path, &digest_a).as_deref(),
            Some(payload.as_slice())
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
