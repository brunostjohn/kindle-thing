//! Pure-WGSL GPU kernel for exact 256-color perceptual palette mapping + parallel RGB MSE
//! accumulation (`try_palette_map_rgb_gpu`).
//!
//! Shares `mega_bgl` & `MegaGpuSlot` with zero extra VRAM allocation:
//! - Uploads RGB into `slot.in_buf` (`binding(1)`)
//! - Uploads up to 256 palette RGB entries (packed `0x00BBGGRR`) into `slot.pairs_buf` (`binding(5)`)
//! - Loads the entire palette into `var<workgroup>` shared memory once per workgroup (1 KB),
//!   evaluates exact perceptual nearest-color (`2*dr² + 4*dg² + 3*db²`) across 4 coalesced RGB
//!   pixels per thread, writes packed 8-bit indices to `slot.out_buf[0..groups]`, and writes each
//!   workgroup's exact unweighted RGB squared-error sum to `slot.out_buf[err_off + wg_linear]`.

use super::{
    GPU_ENHANCE_MIN_PIXELS, GpuCompute, MAX_GPU_SRC_BYTES, enhance_shader::ENHANCE_WG_SIZE,
    mega_shader::GpuMegaUniforms,
};

pub(super) const PALETTE_MAP_WGSL: &str = r#"
struct MegaParams {
    width: u32,
    height: u32,
    pixel_count: u32,
    palette_len: u32,
    err_u32_offset: i32,
    total_wg: u32,
    _pad1: u32,
    _pad2: u32,
};

@group(0) @binding(0) var<uniform> params: MegaParams;
@group(0) @binding(1) var<storage, read> src_buf: array<u32>;
@group(0) @binding(2) var<storage, read_write> _luma_packed: array<u32>;
@group(0) @binding(3) var<storage, read_write> _luma_filt: array<f32>;
@group(0) @binding(4) var<storage, read_write> dst_buf: array<u32>;
@group(0) @binding(5) var<storage, read> pal_buf: array<u32>;
@group(0) @binding(6) var<storage, read> _fft_out: array<u32>;

var<workgroup> pal_r: array<i32, 256>;
var<workgroup> pal_g: array<i32, 256>;
var<workgroup> pal_b: array<i32, 256>;
var<workgroup> wg_err: array<u32, 256>;

fn read_u8(byte_off: u32) -> i32 {
    return i32((src_buf[byte_off >> 2u] >> ((byte_off & 3u) * 8u)) & 0xFFu);
}

fn find_nearest(r: i32, g: i32, b: i32, pal_n: u32) -> vec2<u32> {
    var best_idx: u32 = 0u;
    var best_pdist: i32 = 0x7FFFFFFF;
    var best_sq: u32 = 0u;
    for (var k: u32 = 0u; k < pal_n; k = k + 1u) {
        let dr = r - pal_r[k];
        let dg = g - pal_g[k];
        let db = b - pal_b[k];
        let dr2 = dr * dr;
        let dg2 = dg * dg;
        let db2 = db * db;
        let pd = (dr2 << 1u) + (dg2 << 2u) + db2 + (db2 << 1u);
        if (pd < best_pdist) {
            best_pdist = pd;
            best_idx = k;
            best_sq = u32(dr2 + dg2 + db2);
            if (pd == 0) {
                break;
            }
        }
    }
    return vec2<u32>(best_idx, best_sq);
}

@compute @workgroup_size(256, 1, 1)
fn pass_palette_map_rgb(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let pal_n = min(params.palette_len, 256u);
    if (lid.x < pal_n) {
        let entry = pal_buf[lid.x];
        pal_r[lid.x] = i32(entry & 0xFFu);
        pal_g[lid.x] = i32((entry >> 8u) & 0xFFu);
        pal_b[lid.x] = i32((entry >> 16u) & 0xFFu);
    }
    workgroupBarrier();

    let wg_linear = wg_id.y * num_wg.x + wg_id.x;
    let g = wg_linear * 256u + lid.x;
    let base_px = g * 4u;
    var local_sq: u32 = 0u;

    if (base_px + 4u <= params.pixel_count) {
        let w0 = src_buf[g * 3u];
        let w1 = src_buf[g * 3u + 1u];
        let w2 = src_buf[g * 3u + 2u];
        let m0 = find_nearest(
            i32(w0 & 0xFFu),
            i32((w0 >> 8u) & 0xFFu),
            i32((w0 >> 16u) & 0xFFu),
            pal_n,
        );
        let m1 = find_nearest(
            i32((w0 >> 24u) & 0xFFu),
            i32(w1 & 0xFFu),
            i32((w1 >> 8u) & 0xFFu),
            pal_n,
        );
        let m2 = find_nearest(
            i32((w1 >> 16u) & 0xFFu),
            i32((w1 >> 24u) & 0xFFu),
            i32(w2 & 0xFFu),
            pal_n,
        );
        let m3 = find_nearest(
            i32((w2 >> 8u) & 0xFFu),
            i32((w2 >> 16u) & 0xFFu),
            i32((w2 >> 24u) & 0xFFu),
            pal_n,
        );
        dst_buf[g] = m0.x | (m1.x << 8u) | (m2.x << 16u) | (m3.x << 24u);
        local_sq = m0.y + m1.y + m2.y + m3.y;
    } else if (base_px < params.pixel_count) {
        var packed: u32 = 0u;
        for (var j: u32 = 0u; j < 4u; j = j + 1u) {
            let px = base_px + j;
            if (px < params.pixel_count) {
                let bo = px * 3u;
                let m = find_nearest(read_u8(bo), read_u8(bo + 1u), read_u8(bo + 2u), pal_n);
                packed = packed | (m.x << (j * 8u));
                local_sq = local_sq + m.y;
            }
        }
        dst_buf[g] = packed;
    }

    wg_err[lid.x] = local_sq;
    workgroupBarrier();

    var stride: u32 = 128u;
    loop {
        if (stride == 0u) {
            break;
        }
        if (lid.x < stride) {
            wg_err[lid.x] = wg_err[lid.x] + wg_err[lid.x + stride];
        }
        workgroupBarrier();
        stride = stride >> 1u;
    }
    if (lid.x == 0u && wg_linear < params.total_wg) {
        dst_buf[u32(params.err_u32_offset) + wg_linear] = wg_err[0];
    }
}
"#;

/// Exact GPU perceptual nearest-palette mapping for up to 256 RGB colors.
/// Returns `Some((indices_len_px, exact_rgb_sq_err))` or `None` when GPU is unavailable / image
/// is below GPU threshold (caller uses fast CPU LUT fallback).
pub fn try_palette_map_rgb_gpu(
    rgb: &[u8],
    width: u32,
    height: u32,
    palette: &[[u8; 3]],
) -> Option<(Vec<u8>, u64)> {
    let px_count = (width as usize).checked_mul(height as usize)?;
    let pal_len = palette.len();
    if pal_len == 0
        || pal_len > 256
        || px_count < GPU_ENHANCE_MIN_PIXELS
        || rgb.len() != px_count.checked_mul(3)?
    {
        return None;
    }
    let groups = px_count.div_ceil(4);
    let total_wg = (groups as u32).div_ceil(ENHANCE_WG_SIZE);
    let wg_x = total_wg.clamp(1, 65535);
    let wg_y = total_wg.div_ceil(wg_x).max(1);
    let err_u32_offset = groups;
    let out_bytes_needed = (err_u32_offset + total_wg as usize).checked_mul(4)?;
    let rgb_needed = rgb.len().max(out_bytes_needed).div_ceil(4) * 4;
    if rgb_needed > MAX_GPU_SRC_BYTES {
        return None;
    }

    let gpu = GpuCompute::get()?;
    let mut slot = gpu.mega_slots.acquire(|| gpu.create_mega_slot())?;
    if !gpu.ensure_mega_capacity(&mut slot, rgb_needed, 16) {
        return None;
    }
    if !gpu.upload_bytes_to_buf(&slot.in_buf, rgb) {
        return None;
    }

    let mut pal_packed = [0u32; 256];
    for (slot_u32, &[r, g, b]) in pal_packed.iter_mut().zip(palette.iter()) {
        *slot_u32 = u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16);
    }
    gpu.queue
        .write_buffer(&slot.pairs_buf, 0, bytemuck::cast_slice(&pal_packed));

    let mp = GpuMegaUniforms {
        width,
        height,
        pixel_count: px_count as u32,
        num_tiles: pal_len as u32,
        amount_q12: err_u32_offset as i32,
        polish_flags: total_wg,
        ink_strength_q12: 0,
        _pad2: 0,
    };
    gpu.queue
        .write_buffer(&slot.mega_params_buf, 0, bytemuck::bytes_of(&mp));

    let mut enc = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("palette-map-rgb"),
        });
    {
        let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
        cp.set_bind_group(0, &slot.mega_in_to_out, &[]);
        cp.set_pipeline(&gpu.extra.palette_map_rgb);
        cp.dispatch_workgroups(wg_x, wg_y, 1);
    }

    let mut out_buf = vec![0u8; out_bytes_needed];
    if !gpu.submit_and_readback(&slot, enc, &mut out_buf) {
        return None;
    }

    let err_byte_off = err_u32_offset * 4;
    let mut sq_sum: u64 = 0;
    for chunk in out_buf[err_byte_off..].chunks_exact(4) {
        sq_sum += u64::from(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    out_buf.truncate(px_count);
    Some((out_buf, sq_sum))
}
