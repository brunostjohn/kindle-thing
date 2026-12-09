//! SoA 8-row batched 256-point Radix-4 (`4^4`) FFT kernel, twiddle tables, diagonal mask,
//! and thread-local scratch buffers for the Kaleido 3 / Colorsoft rainbow eraser.

use std::{cell::RefCell, f32::consts::PI, sync::OnceLock};

pub(super) const FFT_TILE: usize = 256;
pub(super) const FFT_HALO: usize = 32;
pub(super) const FFT_STRIDE: usize = FFT_TILE - 2 * FFT_HALO; // 192px valid interior per tile

/// Base-4 digit-reversal lookup table for 256 = 4^4 (self-inverse involution).
pub(super) fn digit_reverse_base4_table() -> &'static [u8; FFT_TILE] {
    static TABLE: OnceLock<[u8; FFT_TILE]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u8; FFT_TILE];
        for (i, slot) in t.iter_mut().enumerate() {
            let d0 = i & 3;
            let d1 = (i >> 2) & 3;
            let d2 = (i >> 4) & 3;
            let d3 = (i >> 6) & 3;
            *slot = ((d0 << 6) | (d1 << 4) | (d2 << 2) | d3) as u8;
        }
        t
    })
}

/// Precomputed smooth diagonal frequency attenuation mask matching KCC's Kaleido 3
/// rainbow-artifact suppressor: attenuates high-frequency components (`r >= 0.30`
/// cycles/pixel) near the 45° / 135° / 225° / 315° color-filter-array diagonals by 90%,
/// while keeping horizontal/vertical lines, text, and low frequencies untouched.
///
/// Pre-scaled by `1 / (FFT_TILE * FFT_TILE)` so the inverse 2D FFT needs zero post-scaling passes.
pub(super) fn rainbow_mask_scaled() -> &'static [f32; FFT_TILE * FFT_TILE] {
    static MASK: OnceLock<Box<[f32; FFT_TILE * FFT_TILE]>> = OnceLock::new();
    MASK.get_or_init(|| {
        let inv_n2 = 1.0f32 / ((FFT_TILE * FFT_TILE) as f32);
        let mut mask = vec![inv_n2; FFT_TILE * FFT_TILE].into_boxed_slice();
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
        mask.try_into().unwrap()
    })
}

#[derive(Clone, Copy, Default)]
pub(super) struct Radix4Twiddle {
    w1_re: f32,
    w1_im: f32,
    w2_re: f32,
    w2_im: f32,
    w3_re: f32,
    w3_im: f32,
}

pub(super) struct Radix4TwiddleTables {
    fwd_s1: [Radix4Twiddle; 4],
    fwd_s2: [Radix4Twiddle; 16],
    fwd_s3: [Radix4Twiddle; 64],
    inv_s1: [Radix4Twiddle; 4],
    inv_s2: [Radix4Twiddle; 16],
    inv_s3: [Radix4Twiddle; 64],
}

fn fill_radix4_stage_twiddles<const M: usize>(
    fwd: &mut [Radix4Twiddle; M],
    inv: &mut [Radix4Twiddle; M],
) {
    let len = (M * 4) as f64;
    let step = (2.0 * std::f64::consts::PI) / len;
    for j in 0..M {
        let a = step * (j as f64);
        let (s1, c1) = a.sin_cos();
        let (s2, c2) = (2.0 * a).sin_cos();
        let (s3, c3) = (3.0 * a).sin_cos();
        fwd[j] = Radix4Twiddle {
            w1_re: c1 as f32,
            w1_im: (-s1) as f32,
            w2_re: c2 as f32,
            w2_im: (-s2) as f32,
            w3_re: c3 as f32,
            w3_im: (-s3) as f32,
        };
        inv[j] = Radix4Twiddle {
            w1_re: c1 as f32,
            w1_im: s1 as f32,
            w2_re: c2 as f32,
            w2_im: s2 as f32,
            w3_re: c3 as f32,
            w3_im: s3 as f32,
        };
    }
}

pub(super) fn radix4_twiddle_tables() -> &'static Radix4TwiddleTables {
    static TABLES: OnceLock<Radix4TwiddleTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut tables = Radix4TwiddleTables {
            fwd_s1: [Radix4Twiddle::default(); 4],
            fwd_s2: [Radix4Twiddle::default(); 16],
            fwd_s3: [Radix4Twiddle::default(); 64],
            inv_s1: [Radix4Twiddle::default(); 4],
            inv_s2: [Radix4Twiddle::default(); 16],
            inv_s3: [Radix4Twiddle::default(); 64],
        };
        fill_radix4_stage_twiddles(&mut tables.fwd_s1, &mut tables.inv_s1);
        fill_radix4_stage_twiddles(&mut tables.fwd_s2, &mut tables.inv_s2);
        fill_radix4_stage_twiddles(&mut tables.fwd_s3, &mut tables.inv_s3);
        tables
    })
}

#[inline]
fn radix4_butterfly_no_twiddle_x8<const INVERSE: bool>(
    re: &mut [[f32; 8]; FFT_TILE],
    im: &mut [[f32; 8]; FFT_TILE],
    i0: usize,
    i1: usize,
    i2: usize,
    i3: usize,
) {
    let a0r = re[i0];
    let a0i = im[i0];
    let a1r = re[i1];
    let a1i = im[i1];
    let a2r = re[i2];
    let a2i = im[i2];
    let a3r = re[i3];
    let a3i = im[i3];

    let mut y0r = [0.0f32; 8];
    let mut y0i = [0.0f32; 8];
    let mut y1r = [0.0f32; 8];
    let mut y1i = [0.0f32; 8];
    let mut y2r = [0.0f32; 8];
    let mut y2i = [0.0f32; 8];
    let mut y3r = [0.0f32; 8];
    let mut y3i = [0.0f32; 8];

    for l in 0..8 {
        let u0r = a0r[l] + a2r[l];
        let u0i = a0i[l] + a2i[l];
        let u1r = a0r[l] - a2r[l];
        let u1i = a0i[l] - a2i[l];
        let v0r = a1r[l] + a3r[l];
        let v0i = a1i[l] + a3i[l];
        let v1r = a1r[l] - a3r[l];
        let v1i = a1i[l] - a3i[l];

        y0r[l] = u0r + v0r;
        y0i[l] = u0i + v0i;
        y2r[l] = u0r - v0r;
        y2i[l] = u0i - v0i;
        if INVERSE {
            y1r[l] = u1r - v1i;
            y1i[l] = u1i + v1r;
            y3r[l] = u1r + v1i;
            y3i[l] = u1i - v1r;
        } else {
            y1r[l] = u1r + v1i;
            y1i[l] = u1i - v1r;
            y3r[l] = u1r - v1i;
            y3i[l] = u1i + v1r;
        }
    }

    re[i0] = y0r;
    im[i0] = y0i;
    re[i1] = y1r;
    im[i1] = y1i;
    re[i2] = y2r;
    im[i2] = y2i;
    re[i3] = y3r;
    im[i3] = y3i;
}

#[inline]
fn radix4_stage_x8<const INVERSE: bool, const M: usize>(
    re: &mut [[f32; 8]; FFT_TILE],
    im: &mut [[f32; 8]; FFT_TILE],
    twiddles: &[Radix4Twiddle],
) {
    let len = M * 4;
    for start in (0..FFT_TILE).step_by(len) {
        // j = 0: all twiddles are 1 + 0i (skip 3 complex multiplies).
        radix4_butterfly_no_twiddle_x8::<INVERSE>(
            re,
            im,
            start,
            start + M,
            start + 2 * M,
            start + 3 * M,
        );

        for (j, tw) in twiddles.iter().enumerate().take(M).skip(1) {
            let i0 = start + j;
            let i1 = i0 + M;
            let i2 = i0 + 2 * M;
            let i3 = i0 + 3 * M;

            let a0r = re[i0];
            let a0i = im[i0];
            let a1r = re[i1];
            let a1i = im[i1];
            let a2r = re[i2];
            let a2i = im[i2];
            let a3r = re[i3];
            let a3i = im[i3];

            let mut y0r = [0.0f32; 8];
            let mut y0i = [0.0f32; 8];
            let mut y1r = [0.0f32; 8];
            let mut y1i = [0.0f32; 8];
            let mut y2r = [0.0f32; 8];
            let mut y2i = [0.0f32; 8];
            let mut y3r = [0.0f32; 8];
            let mut y3i = [0.0f32; 8];

            for l in 0..8 {
                let t1r = a1r[l] * tw.w1_re - a1i[l] * tw.w1_im;
                let t1i = a1r[l] * tw.w1_im + a1i[l] * tw.w1_re;
                let t2r = a2r[l] * tw.w2_re - a2i[l] * tw.w2_im;
                let t2i = a2r[l] * tw.w2_im + a2i[l] * tw.w2_re;
                let t3r = a3r[l] * tw.w3_re - a3i[l] * tw.w3_im;
                let t3i = a3r[l] * tw.w3_im + a3i[l] * tw.w3_re;

                let u0r = a0r[l] + t2r;
                let u0i = a0i[l] + t2i;
                let u1r = a0r[l] - t2r;
                let u1i = a0i[l] - t2i;
                let v0r = t1r + t3r;
                let v0i = t1i + t3i;
                let v1r = t1r - t3r;
                let v1i = t1i - t3i;

                y0r[l] = u0r + v0r;
                y0i[l] = u0i + v0i;
                y2r[l] = u0r - v0r;
                y2i[l] = u0i - v0i;
                if INVERSE {
                    y1r[l] = u1r - v1i;
                    y1i[l] = u1i + v1r;
                    y3r[l] = u1r + v1i;
                    y3i[l] = u1i - v1r;
                } else {
                    y1r[l] = u1r + v1i;
                    y1i[l] = u1i - v1r;
                    y3r[l] = u1r - v1i;
                    y3i[l] = u1i + v1r;
                }
            }

            re[i0] = y0r;
            im[i0] = y0i;
            re[i1] = y1r;
            im[i1] = y1i;
            re[i2] = y2r;
            im[i2] = y2i;
            re[i3] = y3r;
            im[i3] = y3i;
        }
    }
}

/// Batched 8-row SoA 256-point Radix-4 (`4^4`) FFT operating on L1-resident `[f32; 8]` lanes
/// (expecting base-4 digit-reversed inputs).
#[inline]
pub(super) fn fft256_radix4_x8<const INVERSE: bool>(
    re: &mut [[f32; 8]; FFT_TILE],
    im: &mut [[f32; 8]; FFT_TILE],
    tw: &Radix4TwiddleTables,
) {
    // Stage 0: m = 1, len = 4 (all twiddles are 1 + 0i).
    for start in (0..FFT_TILE).step_by(4) {
        radix4_butterfly_no_twiddle_x8::<INVERSE>(re, im, start, start + 1, start + 2, start + 3);
    }

    // Stages 1..3: m = 4, 16, 64.
    let (s1, s2, s3) = if INVERSE {
        (&tw.inv_s1[..], &tw.inv_s2[..], &tw.inv_s3[..])
    } else {
        (&tw.fwd_s1[..], &tw.fwd_s2[..], &tw.fwd_s3[..])
    };
    radix4_stage_x8::<INVERSE, 4>(re, im, s1);
    radix4_stage_x8::<INVERSE, 16>(re, im, s2);
    radix4_stage_x8::<INVERSE, 64>(re, im, s3);
}

pub(super) struct RainbowFftScratch {
    // Transposed row-FFT result: layout [kx * 256 + y]
    pub(super) trans_re: Box<[f32; FFT_TILE * FFT_TILE]>,
    pub(super) trans_im: Box<[f32; FFT_TILE * FFT_TILE]>,
    // Column-IFFT result for the 192 valid interior rows: layout [dy * 256 + kx]
    pub(super) mid_re: Box<[f32; FFT_STRIDE * FFT_TILE]>,
    pub(super) mid_im: Box<[f32; FFT_STRIDE * FFT_TILE]>,
    // L1-resident 8-row SIMD panel (16 KiB total)
    pub(super) panel_re: [[f32; 8]; FFT_TILE],
    pub(super) panel_im: [[f32; 8]; FFT_TILE],
}

impl RainbowFftScratch {
    pub(super) fn new_boxed() -> Box<Self> {
        let trans_re: Box<[f32; FFT_TILE * FFT_TILE]> = vec![0.0f32; FFT_TILE * FFT_TILE]
            .into_boxed_slice()
            .try_into()
            .unwrap();
        let trans_im: Box<[f32; FFT_TILE * FFT_TILE]> = vec![0.0f32; FFT_TILE * FFT_TILE]
            .into_boxed_slice()
            .try_into()
            .unwrap();
        let mid_re: Box<[f32; FFT_STRIDE * FFT_TILE]> = vec![0.0f32; FFT_STRIDE * FFT_TILE]
            .into_boxed_slice()
            .try_into()
            .unwrap();
        let mid_im: Box<[f32; FFT_STRIDE * FFT_TILE]> = vec![0.0f32; FFT_STRIDE * FFT_TILE]
            .into_boxed_slice()
            .try_into()
            .unwrap();
        Box::new(Self {
            trans_re,
            trans_im,
            mid_re,
            mid_im,
            panel_re: [[0.0; 8]; FFT_TILE],
            panel_im: [[0.0; 8]; FFT_TILE],
        })
    }
}

thread_local! {
    pub(super) static RAINBOW_FFT_SCRATCH: RefCell<Option<Box<RainbowFftScratch>>> = const { RefCell::new(None) };
    pub(super) static RAINBOW_LUMA_BUFS: RefCell<(Vec<u8>, Vec<u8>)> = const { RefCell::new((Vec::new(), Vec::new())) };
}
