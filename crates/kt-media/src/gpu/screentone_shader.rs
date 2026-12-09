//! Pure-WGSL GPU pre-downsample halftone screentone detector & adaptive binomial blur.
//!
//! Runs directly on [`super::mega_slot::MegaGpuSlot`] with ZERO extra VRAM allocation:
//! - Pass 1 (`pass_screentone_detect_8x8`): 1 thread per 8×8 tile computes exact sign-reversal
//!   halftone scores into `luma_filt[0..tw*th]` (~0.08 ms on 7.7 MP manga).
//! - Pass 2 (`pass_screentone_smooth_3x3`): 3×3 neighborhood coherence protecting isolated kanji
//!   and speech-bubble text into `luma_filt[tw*th..2*tw*th]` (~0.01 ms).
//! - Pass 3 (`pass_screentone_apply_gray` / `pass_screentone_apply_rgb`): 4-px/thread adaptive
//!   5×5 or 3×3 binomial blur with dark-ink & neutral-chroma protection (~0.3 ms).

use super::{
    GPU_ENHANCE_MIN_PIXELS, GpuCompute, MAX_GPU_SRC_BYTES, mega_dispatch::dispatch_1d_4px,
    mega_shader::GpuMegaUniforms,
};
use image::RgbImage;

pub(super) const SCREENTONE_WGSL: &str = r#"
struct MegaParams {
    width: u32,
    height: u32,
    pixel_count: u32,
    num_tiles: u32,       // tw = ceil(width / 8)
    amount_q12: i32,      // strong_flag (1 = 5x5 blur, 0 = 3x3 blur)
    polish_flags: u32,    // bit 0: read luma from luma_packed (RGB), else from src_buf (Gray); high 16 bits: th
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
@group(0) @binding(1) var<storage, read> src_buf: array<u32>;
@group(0) @binding(2) var<storage, read_write> luma_packed: array<u32>;
@group(0) @binding(3) var<storage, read_write> luma_filt: array<f32>;
@group(0) @binding(4) var<storage, read_write> dst_buf: array<u32>;
@group(0) @binding(5) var<storage, read> _tile_pairs: array<TilePair>;
@group(0) @binding(6) var<storage, read> _fft_out: array<u32>;

fn read_src_u8(byte_off: u32) -> u32 {
    return (src_buf[byte_off >> 2u] >> ((byte_off & 3u) * 8u)) & 0xFFu;
}

fn read_luma_u8(px_off: u32) -> u32 {
    if ((params.polish_flags & 1u) != 0u) {
        return (luma_packed[px_off >> 2u] >> ((px_off & 3u) * 8u)) & 0xFFu;
    }
    return (src_buf[px_off >> 2u] >> ((px_off & 3u) * 8u)) & 0xFFu;
}

fn read_luma_clamped(x: i32, y: i32) -> u32 {
    let cx = u32(clamp(x, 0, i32(params.width) - 1));
    let cy = u32(clamp(y, 0, i32(params.height) - 1));
    return read_luma_u8(cy * params.width + cx);
}

// --- Pass 1: 8x8 tile halftone score (1 thread per 8x8 tile) ---
@compute @workgroup_size(16, 16, 1)
fn pass_screentone_detect_8x8(@builtin(global_invocation_id) gid: vec3<u32>) {
    let tw = params.num_tiles;
    let th = params.polish_flags >> 16u;
    let tx = gid.x;
    let ty = gid.y;
    if (tx >= tw || ty >= th) {
        return;
    }
    let x0 = tx * 8u;
    let y0 = ty * 8u;
    let x1 = min(x0 + 8u, params.width);
    let y1 = min(y0 + 8u, params.height);
    let bw = x1 - x0;
    let bh = y1 - y0;
    var score = 0.0;

    if (bw >= 4u && bh >= 4u) {
        var lo = 255u;
        var hi = 0u;
        var sum = 0u;
        var h_rev = 0u;
        var edge_sum = 0u;
        for (var y = y0; y < y1; y = y + 1u) {
            let row = y * params.width;
            var prev = read_luma_u8(row + x0);
            lo = min(lo, prev);
            hi = max(hi, prev);
            sum = sum + prev;
            var prev_sign = 0;
            for (var x = x0 + 1u; x < x1; x = x + 1u) {
                let v = read_luma_u8(row + x);
                lo = min(lo, v);
                hi = max(hi, v);
                sum = sum + v;
                let d = i32(v) - i32(prev);
                let ad = u32(abs(d));
                edge_sum = edge_sum + ad;
                if (ad >= 22u) {
                    let s = select(-1, 1, d > 0);
                    if (prev_sign != 0 && s != prev_sign) {
                        h_rev = h_rev + 1u;
                    }
                    prev_sign = s;
                }
                prev = v;
            }
        }
        let count = bw * bh;
        let mean = sum / count;
        if (hi - lo >= 22u && mean >= 36u && mean <= 234u && h_rev >= 6u && (edge_sum / count) >= 16u) {
            var v_rev = 0u;
            for (var x = x0; x < x1; x = x + 1u) {
                var prev = read_luma_u8(y0 * params.width + x);
                var prev_sign = 0;
                for (var y = y0 + 1u; y < y1; y = y + 1u) {
                    let v = read_luma_u8(y * params.width + x);
                    let d = i32(v) - i32(prev);
                    let ad = u32(abs(d));
                    if (ad >= 22u) {
                        let s = select(-1, 1, d > 0);
                        if (prev_sign != 0 && s != prev_sign) {
                            v_rev = v_rev + 1u;
                        }
                        prev_sign = s;
                    }
                    prev = v;
                }
            }
            let total_rev = h_rev + v_rev;
            if (v_rev >= 6u && total_rev >= 18u) {
                score = clamp((f32(total_rev) - 14.0) / 22.0, 0.0, 1.0);
            }
        }
    }
    luma_filt[ty * tw + tx] = score;
}

// --- Pass 2: 3x3 neighborhood coherence filter ---
@compute @workgroup_size(16, 16, 1)
fn pass_screentone_smooth_3x3(@builtin(global_invocation_id) gid: vec3<u32>) {
    let tw = params.num_tiles;
    let th = params.polish_flags >> 16u;
    let tx = gid.x;
    let ty = gid.y;
    if (tx >= tw || ty >= th) {
        return;
    }
    let tile_count = tw * th;
    let center = luma_filt[ty * tw + tx];
    var out_w = 0.0;
    if (center > 0.0) {
        var nbr_sum = 0.0;
        var nbr_cnt = 0u;
        var nbr_hits = 0u;
        let y_lo = select(ty - 1u, 0u, ty == 0u);
        let y_hi = min(ty + 1u, th - 1u);
        let x_lo = select(tx - 1u, 0u, tx == 0u);
        let x_hi = min(tx + 1u, tw - 1u);
        for (var ny = y_lo; ny <= y_hi; ny = ny + 1u) {
            let nr = ny * tw;
            for (var nx = x_lo; nx <= x_hi; nx = nx + 1u) {
                let s = luma_filt[nr + nx];
                nbr_sum = nbr_sum + s;
                nbr_cnt = nbr_cnt + 1u;
                if (s > 0.2) {
                    nbr_hits = nbr_hits + 1u;
                }
            }
        }
        if (nbr_hits >= 3u) {
            out_w = min(nbr_sum / f32(nbr_cnt), center);
        }
    }
    luma_filt[tile_count + ty * tw + tx] = out_w;
}

fn filtered_luma_px(x: i32, y: i32, orig: u32, alpha: f32) -> u32 {
    if (alpha <= 0.05) {
        return orig;
    }
    var blurred: i32;
    if (params.amount_q12 != 0) {
        var sum = 0u;
        let w5 = array<u32, 5>(1u, 4u, 6u, 4u, 1u);
        for (var dy = -2; dy <= 2; dy = dy + 1) {
            let wy = w5[u32(dy + 2)];
            let rsum = read_luma_clamped(x - 2, y + dy)
                + 4u * read_luma_clamped(x - 1, y + dy)
                + 6u * read_luma_clamped(x, y + dy)
                + 4u * read_luma_clamped(x + 1, y + dy)
                + read_luma_clamped(x + 2, y + dy);
            sum = sum + wy * rsum;
        }
        blurred = i32((sum + 128u) >> 8u);
    } else {
        let r0 = read_luma_clamped(x - 1, y - 1) + 2u * read_luma_clamped(x, y - 1) + read_luma_clamped(x + 1, y - 1);
        let r1 = read_luma_clamped(x - 1, y)     + 2u * read_luma_clamped(x, y)     + read_luma_clamped(x + 1, y);
        let r2 = read_luma_clamped(x - 1, y + 1) + 2u * read_luma_clamped(x, y + 1) + read_luma_clamped(x + 1, y + 1);
        blurred = i32((r0 + 2u * r1 + r2 + 8u) >> 4u);
    }
    let base_blend = i32(clamp(alpha * 0.85, 0.0, 0.85) * 256.0 + 0.5);
    let blend = select(base_blend, (base_blend + 2) >> 2, orig <= 24u && blurred > 110);
    let o = i32(orig);
    return u32(clamp(o + (((blurred - o) * blend + 128) >> 8), 0, 255));
}

fn tile_alpha_for_px(px: u32) -> f32 {
    let tw = params.num_tiles;
    let th = params.polish_flags >> 16u;
    let x = px % params.width;
    let y = px / params.width;
    return luma_filt[tw * th + (y >> 3u) * tw + (x >> 3u)];
}

// --- Pass 3A: Apply screentone blur to Grayscale (4 px/thread) ---
@compute @workgroup_size(256, 1, 1)
fn pass_screentone_apply_gray(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base = g * 4u;
    if (base >= params.pixel_count) {
        return;
    }
    let orig_word = src_buf[g];
    let a0 = tile_alpha_for_px(base);
    let a3 = tile_alpha_for_px(min(base + 3u, params.pixel_count - 1u));
    if (a0 <= 0.05 && a3 <= 0.05) {
        dst_buf[g] = orig_word;
        return;
    }
    var out_w = 0u;
    for (var i = 0u; i < 4u; i = i + 1u) {
        let px = base + i;
        let orig = (orig_word >> (i * 8u)) & 0xFFu;
        var v = orig;
        if (px < params.pixel_count) {
            let x = i32(px % params.width);
            let y = i32(px / params.width);
            v = filtered_luma_px(x, y, orig, tile_alpha_for_px(px));
        }
        out_w = out_w | (v << (i * 8u));
    }
    dst_buf[g] = out_w;
}

fn apply_screentone_rgb_px(px: u32) -> vec3<u32> {
    if (px >= params.pixel_count) {
        return vec3<u32>(0u);
    }
    let bo = px * 3u;
    let r = read_src_u8(bo);
    let g = read_src_u8(bo + 1u);
    let b = read_src_u8(bo + 2u);
    let alpha = tile_alpha_for_px(px);
    if (alpha <= 0.05) {
        return vec3<u32>(r, g, b);
    }
    let chroma = max(r, max(g, b)) - min(r, min(g, b));
    if (chroma > 28u) {
        return vec3<u32>(r, g, b);
    }
    let old_y = read_luma_u8(px);
    let x = i32(px % params.width);
    let y = i32(px / params.width);
    let new_y = filtered_luma_px(x, y, old_y, alpha);
    let delta = i32(new_y) - i32(old_y);
    return vec3<u32>(
        u32(clamp(i32(r) + delta, 0, 255)),
        u32(clamp(i32(g) + delta, 0, 255)),
        u32(clamp(i32(b) + delta, 0, 255)),
    );
}

// --- Pass 3B: Apply screentone blur to neutral RGB pixels (4 px/thread) ---
@compute @workgroup_size(256, 1, 1)
fn pass_screentone_apply_rgb(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base = g * 4u;
    if (base >= params.pixel_count) {
        return;
    }
    let o = g * 3u;
    let a0 = tile_alpha_for_px(base);
    let a3 = tile_alpha_for_px(min(base + 3u, params.pixel_count - 1u));
    if (a0 <= 0.05 && a3 <= 0.05) {
        dst_buf[o] = src_buf[o];
        dst_buf[o + 1u] = src_buf[o + 1u];
        dst_buf[o + 2u] = src_buf[o + 2u];
        return;
    }
    let p0 = apply_screentone_rgb_px(base);
    let p1 = apply_screentone_rgb_px(base + 1u);
    let p2 = apply_screentone_rgb_px(base + 2u);
    let p3 = apply_screentone_rgb_px(base + 3u);
    dst_buf[o] = p0.x | (p0.y << 8u) | (p0.z << 16u) | (p1.x << 24u);
    dst_buf[o + 1u] = p1.y | (p1.z << 8u) | (p2.x << 16u) | (p2.y << 24u);
    dst_buf[o + 2u] = p2.z | (p3.x << 8u) | (p3.y << 16u) | (p3.z << 24u);
}
"#;

impl GpuCompute {
    fn run_screentone_prefilter_in_slot(
        &self,
        raw: &mut [u8],
        w: u32,
        h: u32,
        channels: usize,
        strong: bool,
    ) -> bool {
        let Some(px_count) = (w as usize).checked_mul(h as usize) else {
            return false;
        };
        if px_count < GPU_ENHANCE_MIN_PIXELS
            || w < 64
            || h < 64
            || raw.len() != px_count.saturating_mul(channels)
        {
            return false;
        }
        let tw = w.div_ceil(8);
        let th = h.div_ceil(8);
        if th > 0xFFFF || tw.div_ceil(16) > 65535 || th.div_ceil(16) > 65535 {
            return false;
        }
        let buf_needed = px_count.div_ceil(4) * (4 * channels);
        let Some(tiles_bytes) = (tw as usize)
            .checked_mul(th as usize)
            .and_then(|n| n.checked_mul(8))
        else {
            return false;
        };
        // `luma_packed_buf` is allocated as `luma_cap / 4`, so RGB (`channels == 3`) needs `px_count * 4`.
        let luma_needed = if channels == 3 {
            (px_count.div_ceil(4) * 16).max(tiles_bytes)
        } else {
            tiles_bytes.max(16)
        };
        if buf_needed > MAX_GPU_SRC_BYTES || luma_needed > MAX_GPU_SRC_BYTES {
            return false;
        }
        let Some(mut slot) = self.mega_slots.acquire(|| self.create_mega_slot()) else {
            return false;
        };
        if !self.ensure_mega_capacity(&mut slot, buf_needed, luma_needed) {
            return false;
        }
        if !self.upload_bytes_to_buf(&slot.in_buf, raw) {
            return false;
        }

        let mp = GpuMegaUniforms {
            width: w,
            height: h,
            pixel_count: px_count as u32,
            num_tiles: tw,
            amount_q12: i32::from(strong),
            polish_flags: u32::from(channels == 3) | (th << 16),
            ink_strength_q12: 0,
            _pad2: 0,
        };
        self.queue
            .write_buffer(&slot.mega_params_buf, 0, bytemuck::bytes_of(&mp));

        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("screentone-prefilter"),
            });
        {
            let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            cp.set_bind_group(0, &slot.mega_in_to_out, &[]);
            if channels == 3 {
                cp.set_pipeline(&self.mega_rgb_to_luma);
                dispatch_1d_4px(&mut cp, px_count);
            }
            let wg_tx = tw.div_ceil(16);
            let wg_ty = th.div_ceil(16);
            cp.set_pipeline(&self.extra.screentone_detect);
            cp.dispatch_workgroups(wg_tx, wg_ty, 1);
            cp.set_pipeline(&self.extra.screentone_smooth);
            cp.dispatch_workgroups(wg_tx, wg_ty, 1);
            cp.set_pipeline(if channels == 3 {
                &self.extra.screentone_apply_rgb
            } else {
                &self.extra.screentone_apply_gray
            });
            dispatch_1d_4px(&mut cp, px_count);
        }
        self.submit_and_readback(&slot, enc, raw)
    }
}

pub fn try_prefilter_screentones_gray_gpu(luma: &mut [u8], w: u32, h: u32, scale: f32) -> bool {
    let Some(gpu) = GpuCompute::get() else {
        return false;
    };
    gpu.run_screentone_prefilter_in_slot(luma, w, h, 1, scale < 0.65)
}

pub fn try_prefilter_screentones_rgb_gpu(rgb: &mut RgbImage, scale: f32) -> bool {
    let (w, h) = rgb.dimensions();
    let Some(gpu) = GpuCompute::get() else {
        return false;
    };
    gpu.run_screentone_prefilter_in_slot(rgb.as_mut(), w, h, 3, scale < 0.65)
}
