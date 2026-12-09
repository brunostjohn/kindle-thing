//! WGSL compute passes for **Adaptive 2D-FFT Periodic Screentone Peak Notching** (reuses the
//! exact same `bgl`, `fft_buf_a`, `fft_buf_b`, and `pass1_row_fft` / `pass3_row_ifft_pack` as
//! `RAINBOW_FFT_WGSL` with zero extra VRAM!).
//!
//! Periodic halftone screentones (Japanese IC/Deleter dot screens, Western Ben-Day dots) concentrate
//! energy into discrete narrowband off-DC impulse spikes in the 2D DFT, whereas broadband ink lines,
//! Latin lettering, kanji, and furigana spread smoothly along continuous ridges. Notching ONLY
//! isolated sharp spikes (`mag > 4.5 * local_3x3_ring_avg`) eliminates halftone interference moiré
//! on BOTH B&W Kindles (Scribe / Paperwhite) and Colorsoft while keeping overlapping text crisp.

pub(super) const FFT_SCREENTONE_WGSL: &str = r#"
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

fn cmul_fast(a: vec2<f32>, w: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(a.x * w.x - a.y * w.y, a.x * w.y + a.y * w.x);
}

fn fft256_radix4(tid: u32, inverse: bool) {
    let inv_base: u32 = select(0u, 84u, inverse);
    {
        let i0: u32 = tid * 4u;
        let a0 = sh[i0];
        let a1 = sh[i0 + 1u];
        let a2 = sh[i0 + 2u];
        let a3 = sh[i0 + 3u];
        let u0 = a0 + a2;
        let u1 = a0 - a2;
        let v0 = a1 + a3;
        let v1 = a1 - a3;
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
    var m: u32 = 4u;
    var tw_off: u32 = inv_base;
    for (var stage: u32 = 1u; stage < 4u; stage = stage + 1u) {
        let blk = tid / m;
        let j = tid - blk * m;
        let i0 = blk * (m * 4u) + j;
        let i1 = i0 + m;
        let i2 = i0 + 2u * m;
        let i3 = i0 + 3u * m;
        let a0 = sh[i0];
        var t1 = sh[i1];
        var t2 = sh[i2];
        var t3 = sh[i3];
        if (j != 0u) {
            let tw = twiddles[tw_off + j];
            t1 = cmul_fast(t1, tw.w1);
            t2 = cmul_fast(t2, tw.w2);
            t3 = cmul_fast(t3, tw.w3);
        }
        let u0 = a0 + t2;
        let u1 = a0 - t2;
        let v0 = t1 + t3;
        let v1 = t1 - t3;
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

// Pass 2A: Column forward FFT in-place back into `buf_a` (`[pair][col][ky]`), zero extra VRAM!
@compute @workgroup_size(64, 1, 1)
fn pass2a_col_fft_store(
    @builtin(workgroup_id) wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let col = wg.x;
    let pair_idx = wg.y;
    let tid = lid.x;
    let tile_base = pair_idx * 65536u;
    for (var k: u32 = 0u; k < 4u; k = k + 1u) {
        let idx = tid + k * 64u;
        sh[idx] = buf_a[tile_base + col * 256u + rev4_u8(idx)];
    }
    workgroupBarrier();
    fft256_radix4(tid, false);
    for (var k: u32 = 0u; k < 4u; k = k + 1u) {
        let idx = tid + k * 64u;
        buf_a[tile_base + col * 256u + idx] = sh[idx];
    }
}

fn unpack_ab(tile_base: u32, kx: u32, ky: u32) -> vec4<f32> {
    let z = buf_a[tile_base + kx * 256u + ky];
    let nkx = (256u - kx) & 255u;
    let nky = (256u - ky) & 255u;
    let zs = buf_a[tile_base + nkx * 256u + nky];
    let a = vec2<f32>(0.5 * (z.x + zs.x), 0.5 * (z.y - zs.y));
    let b = vec2<f32>(0.5 * (z.y + zs.y), 0.5 * (zs.x - z.x));
    return vec4<f32>(a.x, a.y, b.x, b.y);
}

fn notch_bin(tile_base: u32, kx: u32, ky: u32, apply_rainbow: bool) -> vec2<f32> {
    let ab = unpack_ab(tile_base, kx, ky);
    var a = ab.xy;
    var b = ab.zw;

    let sx = select(i32(kx) - 256, i32(kx), kx <= 128u);
    let sy = select(i32(ky) - 256, i32(ky), ky <= 128u);
    let r2 = f32(sx * sx + sy * sy);
    // Halftone dot period 2.3..16 px -> radius in [16, 112] (`r2` in [256, 12544]).
    // Skip pure horizontal/vertical axes (`|sx| <= 2 || |sy| <= 2`) to protect panel borders & text stems!
    if (r2 >= 256.0 && r2 <= 12544.0 && abs(sx) > 2 && abs(sy) > 2) {
        let ma = length(a);
        let mb = length(b);
        var ring_a = 0.0;
        var ring_b = 0.0;
        for (var dx: i32 = -2; dx <= 2; dx = dx + 2) {
            for (var dy: i32 = -2; dy <= 2; dy = dy + 2) {
                if (dx == 0 && dy == 0) {
                    continue;
                }
                let nkx = u32((i32(kx) + dx) & 255);
                let nky = u32((i32(ky) + dy) & 255);
                let nab = unpack_ab(tile_base, nkx, nky);
                ring_a = ring_a + length(nab.xy);
                ring_b = ring_b + length(nab.zw);
            }
        }
        let avg_a = ring_a * 0.125;
        let avg_b = ring_b * 0.125;
        if (ma > 16000.0 && ma > avg_a * 4.5) {
            let atten = clamp(avg_a / ma, 0.14, 0.35);
            a = a * atten;
        }
        if (mb > 16000.0 && mb > avg_b * 4.5) {
            let atten = clamp(avg_b / mb, 0.14, 0.35);
            b = b * atten;
        }
    }

    let gain = select(1.0 / 65536.0, mask_buf[ky * 256u + kx], apply_rainbow);
    a = a * gain;
    b = b * gain;
    // Re-pack `A + i * B`
    return vec2<f32>(a.x - b.y, a.y + b.x);
}

fn finish_col_ifft(col: u32, pair_idx: u32, tid: u32, apply_rainbow: bool) {
    let tile_base = pair_idx * 65536u;
    let r0 = rev4_u8(tid);
    let r1 = rev4_u8(tid + 64u);
    let r2 = rev4_u8(tid + 128u);
    let r3 = rev4_u8(tid + 192u);
    sh[tid] = notch_bin(tile_base, col, r0, apply_rainbow);
    sh[tid + 64u] = notch_bin(tile_base, col, r1, apply_rainbow);
    sh[tid + 128u] = notch_bin(tile_base, col, r2, apply_rainbow);
    sh[tid + 192u] = notch_bin(tile_base, col, r3, apply_rainbow);
    workgroupBarrier();
    fft256_radix4(tid, true);

    let tile_base_192 = pair_idx * 49152u;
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
fn pass2b_screentone_notch_ifft(
    @builtin(workgroup_id) wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    finish_col_ifft(wg.x, wg.y, lid.x, false);
}

@compute @workgroup_size(64, 1, 1)
fn pass2b_screentone_rainbow_ifft(
    @builtin(workgroup_id) wg: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    finish_col_ifft(wg.x, wg.y, lid.x, true);
}
"#;
