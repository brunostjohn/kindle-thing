//! Pure-WGSL GPU kernels for fast low-resolution comic & manga upscaling (`ComicUpscale::Fast`):
//! 1. **Adaptive 8×8 JPEG DCT Deblocking** (`pass_deblock_8x8_rgb`, `pass_deblock_8x8_gray`):
//!    smooths modest block-boundary discontinuities (`x % 8 == 0` / `y % 8 == 0`) while keeping
//!    real ink strokes, lettering (Latin/CJK/furigana), and halftone dots 100% sharp.
//! 2. **Structure-Tensor Gradient-Guided Stroke Tightening** (`pass_edi_tighten_rgb`,
//!    `pass_edi_tighten_gray`): Anime4K-inspired anti-ringing edge tightening applied right after
//!    GPU linear-light Lanczos3 upscaling so blurry 800 px web rips print crisp at 300 PPI.
//!
//! Shares `mega_bgl` & `MegaGpuSlot` with zero extra VRAM allocation!

pub(super) const UPSCALE_WGSL: &str = r#"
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
@group(0) @binding(1) var<storage, read> src_buf: array<u32>;
@group(0) @binding(2) var<storage, read_write> _luma_packed: array<u32>;
@group(0) @binding(3) var<storage, read_write> _luma_filt: array<f32>;
@group(0) @binding(4) var<storage, read_write> dst_buf: array<u32>;
@group(0) @binding(5) var<storage, read> _tile_pairs: array<TilePair>;
@group(0) @binding(6) var<storage, read> _fft_out: array<u32>;

fn read_u8(byte_off: u32) -> f32 {
    return f32((src_buf[byte_off >> 2u] >> ((byte_off & 3u) * 8u)) & 0xFFu);
}

fn read_gray(x: i32, y: i32) -> f32 {
    let cx = u32(clamp(x, 0, i32(params.width) - 1));
    let cy = u32(clamp(y, 0, i32(params.height) - 1));
    return read_u8(cy * params.width + cx);
}

fn read_rgb(x: i32, y: i32) -> vec3<f32> {
    let cx = u32(clamp(x, 0, i32(params.width) - 1));
    let cy = u32(clamp(y, 0, i32(params.height) - 1));
    let bo = (cy * params.width + cx) * 3u;
    return vec3<f32>(read_u8(bo), read_u8(bo + 1u), read_u8(bo + 2u));
}

fn luma_of(c: vec3<f32>) -> f32 {
    return 0.299 * c.x + 0.587 * c.y + 0.114 * c.z;
}

// --- 1A. Adaptive 8x8 JPEG block-boundary deblocker (Grayscale) ---
fn deblock_gray_px(idx: u32) -> u32 {
    if (idx >= params.pixel_count) {
        return 0u;
    }
    let x = i32(idx % params.width);
    let y = i32(idx / params.width);
    var v = read_gray(x, y);

    let mx = x & 7;
    if (mx == 0 && x > 1 && x + 1 < i32(params.width)) {
        let l1 = read_gray(x - 1, y);
        let l2 = read_gray(x - 2, y);
        let r1 = read_gray(x + 1, y);
        let jump = abs(v - l1);
        let flat = abs(l1 - l2) < 12.0 && abs(v - r1) < 12.0;
        if (flat && jump >= 4.0 && jump <= 34.0) {
            v = v * 0.72 + l1 * 0.28;
        }
    } else if (mx == 7 && x > 1 && x + 2 < i32(params.width)) {
        let r1 = read_gray(x + 1, y);
        let r2 = read_gray(x + 2, y);
        let l1 = read_gray(x - 1, y);
        let jump = abs(r1 - v);
        let flat = abs(r1 - r2) < 12.0 && abs(v - l1) < 12.0;
        if (flat && jump >= 4.0 && jump <= 34.0) {
            v = v * 0.72 + r1 * 0.28;
        }
    }

    let my = y & 7;
    if (my == 0 && y > 1 && y + 1 < i32(params.height)) {
        let u1 = read_gray(x, y - 1);
        let u2 = read_gray(x, y - 2);
        let d1 = read_gray(x, y + 1);
        let jump = abs(v - u1);
        let flat = abs(u1 - u2) < 12.0 && abs(v - d1) < 12.0;
        if (flat && jump >= 4.0 && jump <= 34.0) {
            v = v * 0.72 + u1 * 0.28;
        }
    } else if (my == 7 && y > 1 && y + 2 < i32(params.height)) {
        let d1 = read_gray(x, y + 1);
        let d2 = read_gray(x, y + 2);
        let u1 = read_gray(x, y - 1);
        let jump = abs(d1 - v);
        let flat = abs(d1 - d2) < 12.0 && abs(v - u1) < 12.0;
        if (flat && jump >= 4.0 && jump <= 34.0) {
            v = v * 0.72 + d1 * 0.28;
        }
    }
    return u32(clamp(v + 0.5, 0.0, 255.0));
}

@compute @workgroup_size(256, 1, 1)
fn pass_deblock_8x8_gray(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base_px = g * 4u;
    if (base_px >= params.pixel_count) { return; }
    let y0 = deblock_gray_px(base_px);
    let y1 = deblock_gray_px(base_px + 1u);
    let y2 = deblock_gray_px(base_px + 2u);
    let y3 = deblock_gray_px(base_px + 3u);
    dst_buf[g] = y0 | (y1 << 8u) | (y2 << 16u) | (y3 << 24u);
}

// --- 1B. Adaptive 8x8 JPEG block-boundary deblocker (RGB) ---
fn deblock_rgb_px(idx: u32) -> vec3<u32> {
    if (idx >= params.pixel_count) {
        return vec3<u32>(0u);
    }
    let x = i32(idx % params.width);
    let y = i32(idx / params.width);
    var c = read_rgb(x, y);

    let mx = x & 7;
    if (mx == 0 && x > 1 && x + 1 < i32(params.width)) {
        let l1 = read_rgb(x - 1, y);
        let l2 = read_rgb(x - 2, y);
        let r1 = read_rgb(x + 1, y);
        let jump = abs(luma_of(c) - luma_of(l1));
        let flat = abs(luma_of(l1) - luma_of(l2)) < 12.0 && abs(luma_of(c) - luma_of(r1)) < 12.0;
        if (flat && jump >= 4.0 && jump <= 34.0) {
            c = c * 0.72 + l1 * 0.28;
        }
    } else if (mx == 7 && x > 1 && x + 2 < i32(params.width)) {
        let r1 = read_rgb(x + 1, y);
        let r2 = read_rgb(x + 2, y);
        let l1 = read_rgb(x - 1, y);
        let jump = abs(luma_of(r1) - luma_of(c));
        let flat = abs(luma_of(r1) - luma_of(r2)) < 12.0 && abs(luma_of(c) - luma_of(l1)) < 12.0;
        if (flat && jump >= 4.0 && jump <= 34.0) {
            c = c * 0.72 + r1 * 0.28;
        }
    }

    let my = y & 7;
    if (my == 0 && y > 1 && y + 1 < i32(params.height)) {
        let u1 = read_rgb(x, y - 1);
        let u2 = read_rgb(x, y - 2);
        let d1 = read_rgb(x, y + 1);
        let jump = abs(luma_of(c) - luma_of(u1));
        let flat = abs(luma_of(u1) - luma_of(u2)) < 12.0 && abs(luma_of(c) - luma_of(d1)) < 12.0;
        if (flat && jump >= 4.0 && jump <= 34.0) {
            c = c * 0.72 + u1 * 0.28;
        }
    } else if (my == 7 && y > 1 && y + 2 < i32(params.height)) {
        let d1 = read_rgb(x, y + 1);
        let d2 = read_rgb(x, y + 2);
        let u1 = read_rgb(x, y - 1);
        let jump = abs(luma_of(d1) - luma_of(c));
        let flat = abs(luma_of(d1) - luma_of(d2)) < 12.0 && abs(luma_of(c) - luma_of(u1)) < 12.0;
        if (flat && jump >= 4.0 && jump <= 34.0) {
            c = c * 0.72 + d1 * 0.28;
        }
    }
    return vec3<u32>(
        u32(clamp(c.x + 0.5, 0.0, 255.0)),
        u32(clamp(c.y + 0.5, 0.0, 255.0)),
        u32(clamp(c.z + 0.5, 0.0, 255.0))
    );
}

@compute @workgroup_size(256, 1, 1)
fn pass_deblock_8x8_rgb(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base_px = g * 4u;
    if (base_px >= params.pixel_count) { return; }
    let p0 = deblock_rgb_px(base_px);
    let p1 = deblock_rgb_px(base_px + 1u);
    let p2 = deblock_rgb_px(base_px + 2u);
    let p3 = deblock_rgb_px(base_px + 3u);
    let o = g * 3u;
    dst_buf[o] = p0.x | (p0.y << 8u) | (p0.z << 16u) | (p1.x << 24u);
    dst_buf[o + 1u] = p1.y | (p1.z << 8u) | (p2.x << 16u) | (p2.y << 24u);
    dst_buf[o + 2u] = p2.z | (p3.x << 8u) | (p3.y << 16u) | (p3.z << 24u);
}

// --- 2A. Anti-ringing Sobel gradient-guided stroke tightening (Grayscale) ---
fn edi_tighten_gray_px(idx: u32) -> u32 {
    if (idx >= params.pixel_count) { return 0u; }
    let x = i32(idx % params.width);
    let y = i32(idx / params.width);
    let tl = read_gray(x - 1, y - 1);
    let tc = read_gray(x,     y - 1);
    let tr = read_gray(x + 1, y - 1);
    let ml = read_gray(x - 1, y);
    let mc = read_gray(x,     y);
    let mr = read_gray(x + 1, y);
    let bl = read_gray(x - 1, y + 1);
    let bc = read_gray(x,     y + 1);
    let br = read_gray(x + 1, y + 1);

    let lo = min(min(min(tl, tc), min(tr, ml)), min(min(mc, mr), min(bl, min(bc, br))));
    let hi = max(max(max(tl, tc), max(tr, ml)), max(max(mc, mr), max(bl, max(bc, br))));
    let rng = hi - lo;
    if (rng < 24.0) {
        return u32(clamp(mc + 0.5, 0.0, 255.0));
    }
    // Skip oscillating 2D halftone dots
    let osc_x = (mc - ml) * (mc - mr) > 0.0 && abs(ml - mr) < 28.0;
    let osc_y = (mc - tc) * (mc - bc) > 0.0 && abs(tc - bc) < 28.0;
    if (osc_x && osc_y) {
        return u32(clamp(mc + 0.5, 0.0, 255.0));
    }
    let gx = (tr + 2.0 * mr + br) - (tl + 2.0 * ml + bl);
    let gy = (bl + 2.0 * bc + br) - (tl + 2.0 * tc + tr);
    let gmag = sqrt(gx * gx + gy * gy);
    if (gmag < 40.0) {
        return u32(clamp(mc + 0.5, 0.0, 255.0));
    }
    // Pull soft upscaled edge shoulder toward the closer extreme (dark core or bright background),
    // strictly bounded by [lo, hi] so zero overshoot halos can form!
    let mid = 0.5 * (lo + hi);
    let strength = clamp(f32(params.amount_q12) * (1.0 / 4096.0), 0.0, 0.65);
    let aim = select(lo, hi, mc >= mid);
    let out_v = clamp(mix(mc, aim, strength * clamp(gmag / 320.0, 0.0, 1.0)), lo, hi);
    return u32(clamp(out_v + 0.5, 0.0, 255.0));
}

@compute @workgroup_size(256, 1, 1)
fn pass_edi_tighten_gray(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base_px = g * 4u;
    if (base_px >= params.pixel_count) { return; }
    let y0 = edi_tighten_gray_px(base_px);
    let y1 = edi_tighten_gray_px(base_px + 1u);
    let y2 = edi_tighten_gray_px(base_px + 2u);
    let y3 = edi_tighten_gray_px(base_px + 3u);
    dst_buf[g] = y0 | (y1 << 8u) | (y2 << 16u) | (y3 << 24u);
}

// --- 2B. Anti-ringing Sobel gradient-guided stroke tightening (RGB) ---
fn edi_tighten_rgb_px(idx: u32) -> vec3<u32> {
    if (idx >= params.pixel_count) { return vec3<u32>(0u); }
    let x = i32(idx % params.width);
    let y = i32(idx / params.width);
    let tl = read_rgb(x - 1, y - 1);
    let tc = read_rgb(x,     y - 1);
    let tr = read_rgb(x + 1, y - 1);
    let ml = read_rgb(x - 1, y);
    let mc = read_rgb(x,     y);
    let mr = read_rgb(x + 1, y);
    let bl = read_rgb(x - 1, y + 1);
    let bc = read_rgb(x,     y + 1);
    let br = read_rgb(x + 1, y + 1);

    let lo = min(min(min(tl, tc), min(tr, ml)), min(min(mc, mr), min(bl, min(bc, br))));
    let hi = max(max(max(tl, tc), max(tr, ml)), max(max(mc, mr), max(bl, max(bc, br))));
    let ltl = luma_of(tl); let ltc = luma_of(tc); let ltr = luma_of(tr);
    let lml = luma_of(ml); let lmc = luma_of(mc); let lmr = luma_of(mr);
    let lbl = luma_of(bl); let lbc = luma_of(bc); let lbr = luma_of(br);
    let l_lo = min(min(min(ltl, ltc), min(ltr, lml)), min(min(lmc, lmr), min(lbl, min(lbc, lbr))));
    let l_hi = max(max(max(ltl, ltc), max(ltr, lml)), max(max(lmc, lmr), max(lbl, max(lbc, lbr))));
    if (l_hi - l_lo < 24.0) {
        return vec3<u32>(u32(mc.x + 0.5), u32(mc.y + 0.5), u32(mc.z + 0.5));
    }
    let gx = (ltr + 2.0 * lmr + lbr) - (ltl + 2.0 * lml + lbl);
    let gy = (lbl + 2.0 * lbc + lbr) - (ltl + 2.0 * ltc + ltr);
    let gmag = sqrt(gx * gx + gy * gy);
    if (gmag < 40.0) {
        return vec3<u32>(u32(mc.x + 0.5), u32(mc.y + 0.5), u32(mc.z + 0.5));
    }
    let strength = clamp(f32(params.amount_q12) * (1.0 / 4096.0), 0.0, 0.55);
    let w_edge = strength * clamp(gmag / 320.0, 0.0, 1.0);
    let mid_l = 0.5 * (l_lo + l_hi);
    let aim = select(lo, hi, lmc >= mid_l);
    let out_c = clamp(mix(mc, aim, w_edge), lo, hi);
    return vec3<u32>(
        u32(clamp(out_c.x + 0.5, 0.0, 255.0)),
        u32(clamp(out_c.y + 0.5, 0.0, 255.0)),
        u32(clamp(out_c.z + 0.5, 0.0, 255.0))
    );
}

@compute @workgroup_size(256, 1, 1)
fn pass_edi_tighten_rgb(
    @builtin(workgroup_id) wg_id: vec3<u32>,
    @builtin(num_workgroups) num_wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let g = (wg_id.y * num_wg.x + wg_id.x) * 256u + lid.x;
    let base_px = g * 4u;
    if (base_px >= params.pixel_count) { return; }
    let p0 = edi_tighten_rgb_px(base_px);
    let p1 = edi_tighten_rgb_px(base_px + 1u);
    let p2 = edi_tighten_rgb_px(base_px + 2u);
    let p3 = edi_tighten_rgb_px(base_px + 3u);
    let o = g * 3u;
    dst_buf[o] = p0.x | (p0.y << 8u) | (p0.z << 16u) | (p1.x << 24u);
    dst_buf[o + 1u] = p1.y | (p1.z << 8u) | (p2.x << 16u) | (p2.y << 24u);
    dst_buf[o + 2u] = p2.z | (p3.x << 8u) | (p3.y << 16u) | (p3.z << 24u);
}
"#;
