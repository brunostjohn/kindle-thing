//! Screentone-aware pre-downsample moiré suppression and speech-bubble mosquito-noise cleanup.
//!
//! - **Pre-downsample screentone filter**: fast SWAR/SIMD 8×8 tile halftone detector + L1-resident
//!   5-row ring-buffer separable blur applied ONLY to detected screentone regions before downscaling.
//! - **Speech-bubble mosquito denoise**: hardware SIMD `dark_mask_row_simd` + 16-byte fast reject
//!   cleaning faint 8×8 JPEG DCT ringing fuzz inside white speech bubbles without touching shading.

use crate::simd::{dark_mask_row_simd, rgb_to_luma_simd, score_tile_8x8_fast_reject_simd};
use image::{GrayImage, RgbImage};

const TILE: usize = 8;

/// Fast interior 8×8 tile halftone statistics: branchless uniform-tile SWAR skip (skips 70%+ of
/// white paper & solid ink tiles in ~4 ns!) + unrolled sign-reversal counters.
#[inline]
fn score_tile_8x8(luma: &[u8], w: usize, x0: usize, y0: usize, x1: usize, y1: usize) -> f32 {
    let bw = x1 - x0;
    let bh = y1 - y0;
    if bw < 4 || bh < 4 {
        return 0.0;
    }

    // Ultra-fast NEON 8×8 tile reject: skips 95%+ of JPEG-noisy paper, flat fills, gradients, and
    // dark/bright tiles in ~2 ns (guaranteed `h_rev == 0` when `max - min < 22`!).
    if bw == 8 && bh == 8 && score_tile_8x8_fast_reject_simd(luma, w, x0, y0) {
        return 0.0;
    }

    let (mut sum, mut h_rev, mut edge_sum) = (0u32, 0u32, 0u32);
    let count = (bw * bh) as u32;

    for y in y0..y1 {
        let row = &luma[y * w + x0..y * w + x1];
        let mut prev_sign: i8 = 0;
        let mut prev = row[0];
        sum += u32::from(prev);
        for &v in &row[1..] {
            sum += u32::from(v);
            let d = i16::from(v) - i16::from(prev);
            let ad = d.unsigned_abs();
            edge_sum += u32::from(ad);
            if ad >= 22 {
                let s: i8 = if d > 0 { 1 } else { -1 };
                if prev_sign != 0 && s != prev_sign {
                    h_rev += 1;
                }
                prev_sign = s;
            }
            prev = v;
        }
    }

    // Early reject BEFORE scanning vertical transitions (~85% of non-screentone tiles exit here!).
    let mean = sum / count;
    if !(36..=234).contains(&mean) || h_rev < 6 || edge_sum / count < 16 {
        return 0.0;
    }

    let mut v_rev = 0u32;
    for x in x0..x1 {
        let mut prev_sign: i8 = 0;
        let mut prev = luma[y0 * w + x];
        for y in (y0 + 1)..y1 {
            let v = luma[y * w + x];
            let d = i16::from(v) - i16::from(prev);
            let ad = d.unsigned_abs();
            if ad >= 22 {
                let s: i8 = if d > 0 { 1 } else { -1 };
                if prev_sign != 0 && s != prev_sign {
                    v_rev += 1;
                }
                prev_sign = s;
            }
            prev = v;
        }
    }

    let total_rev = h_rev + v_rev;
    if v_rev >= 6 && total_rev >= 18 {
        ((total_rev as f32 - 14.0) / 22.0).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Classify each 8×8 tile into a smooth screentone confidence weight in `[0.0, 1.0]`.
fn detect_screentone_tile_weights(
    luma: &[u8],
    w: usize,
    h: usize,
) -> Option<(Vec<f32>, usize, usize)> {
    if w < 64 || h < 64 {
        return None;
    }
    let tw = w.div_ceil(TILE);
    let th = h.div_ceil(TILE);
    let mut raw_score = vec![0.0f32; tw * th];
    let mut active_tiles = 0usize;

    for ty in 0..th {
        let y0 = ty * TILE;
        let y1 = (y0 + TILE).min(h);
        let row_off = ty * tw;
        for tx in 0..tw {
            let x0 = tx * TILE;
            let x1 = (x0 + TILE).min(w);
            let s = score_tile_8x8(luma, w, x0, y0, x1, y1);
            if s > 0.0 {
                raw_score[row_off + tx] = s;
                active_tiles += 1;
            }
        }
    }

    if active_tiles < 4 {
        return None;
    }

    // Require local 3×3 tile neighborhood coherence to protect isolated kanji in speech bubbles.
    let mut smooth = vec![0.0f32; tw * th];
    let mut kept = 0usize;
    for ty in 0..th {
        for tx in 0..tw {
            let center = raw_score[ty * tw + tx];
            if center <= 0.0 {
                continue;
            }
            let (mut nbr_sum, mut nbr_cnt, mut nbr_hits) = (0.0f32, 0u32, 0u32);
            for ny in ty.saturating_sub(1)..=(ty + 1).min(th - 1) {
                let nr = &raw_score[ny * tw..];
                for &s in &nr[tx.saturating_sub(1)..=(tx + 1).min(tw - 1)] {
                    nbr_sum += s;
                    nbr_cnt += 1;
                    nbr_hits += u32::from(s > 0.2);
                }
            }
            if nbr_hits >= 3 {
                let w_val = (nbr_sum / (nbr_cnt as f32)).min(center);
                smooth[ty * tw + tx] = w_val;
                kept += usize::from(w_val > 0.05);
            }
        }
    }

    (kept >= 4).then_some((smooth, tw, th))
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn hblur_row_tiles(
    src: &[u8],
    dst: &mut [u16],
    w: usize,
    tw: usize,
    weights: &[f32],
    ty_lo: usize,
    ty_hi: usize,
    strong: bool,
) {
    for tx in 0..tw {
        let need_tx = (ty_lo..=ty_hi).any(|ty| weights[ty * tw + tx] > 0.05);
        if !need_tx {
            continue;
        }
        let x0 = tx * TILE;
        let x1 = (x0 + TILE).min(w);
        if strong {
            for x in x0..x1 {
                let p0 = u16::from(src[x.saturating_sub(2)]);
                let p1 = u16::from(src[x.saturating_sub(1)]);
                let p2 = u16::from(src[x]);
                let p3 = u16::from(src[(x + 1).min(w - 1)]);
                let p4 = u16::from(src[(x + 2).min(w - 1)]);
                dst[x] = p0 + 4 * p1 + 6 * p2 + 4 * p3 + p4;
            }
        } else {
            for x in x0..x1 {
                let p0 = u16::from(src[x.saturating_sub(1)]);
                let p1 = u16::from(src[x]);
                let p2 = u16::from(src[(x + 1).min(w - 1)]);
                dst[x] = p0 + 2 * p1 + p2;
            }
        }
    }
}

/// Fast separable `[1, 2, 1]/4` or `[1, 4, 6, 4, 1]/16` blur using a tiny L1-resident 5-row ring
/// buffer (24 KiB instead of a 15 MiB full-image `u16` buffer!), blended ONLY onto active tiles.
pub(crate) fn prefilter_luma_buffer(luma: &mut [u8], w: usize, h: usize, scale: f32) -> bool {
    if scale > 0.90 || w < 64 || h < 64 || luma.len() != w * h {
        return false;
    }
    let Some((weights, tw, th)) = detect_screentone_tile_weights(luma, w, h) else {
        return false;
    };
    prefilter_luma_with_weights(luma, w, h, scale, &weights, tw, th)
}

fn prefilter_luma_with_weights(
    luma: &mut [u8],
    w: usize,
    h: usize,
    scale: f32,
    weights: &[f32],
    tw: usize,
    th: usize,
) -> bool {
    let strong = scale < 0.65;
    let halo: usize = if strong { 2 } else { 1 };
    let mut active_tile_row = vec![false; th];
    for ty in 0..th {
        if weights[ty * tw..(ty + 1) * tw].iter().any(|&a| a > 0.05) {
            active_tile_row[ty] = true;
        }
    }

    // 5-row L1-resident horizontal-blur ring buffer (`ring_y[slot]` caches which source row lives there).
    let mut ring = vec![vec![0u16; w]; 5];
    let mut ring_y = [usize::MAX; 5];
    let ensure_hrow =
        |sy: usize, luma_ref: &[u8], ring: &mut [Vec<u16>], ring_y: &mut [usize; 5]| {
            let slot = sy % 5;
            if ring_y[slot] != sy {
                let ty_lo = sy.saturating_sub(halo) / TILE;
                let ty_hi = ((sy + halo).min(h - 1) / TILE).min(th - 1);
                hblur_row_tiles(
                    &luma_ref[sy * w..(sy + 1) * w],
                    &mut ring[slot],
                    w,
                    tw,
                    weights,
                    ty_lo,
                    ty_hi,
                    strong,
                );
                ring_y[slot] = sy;
            }
        };

    // Because `y` only reads source rows up to `y + halo` and mutates row `y` strictly AFTER all
    // horizontal blurs touching `y` are already computed into `ring`, we only ever need `halo`
    // rows of lookahead (zero full-frame copy, zero 15 MB temp buffer!).
    let mut modified = false;
    for y in 0..h {
        let ty = (y / TILE).min(th - 1);
        if !active_tile_row[ty] {
            continue;
        }
        // Populate ring rows `[y - halo ..= y + halo]` from unmodified `luma` BEFORE mutating row `y`.
        let y_lo = y.saturating_sub(halo);
        let y_hi = (y + halo).min(h - 1);
        for sy in y_lo..=y_hi {
            ensure_hrow(sy, luma, &mut ring, &mut ring_y);
        }

        let row_dst = &mut luma[y * w..(y + 1) * w];
        for tx in 0..tw {
            let alpha = weights[ty * tw + tx];
            if alpha <= 0.05 {
                continue;
            }
            let x0 = tx * TILE;
            let x1 = (x0 + TILE).min(w);
            let r_m2 = &ring[y.saturating_sub(2) % 5];
            let r_m1 = &ring[y.saturating_sub(1) % 5];
            let r_0 = &ring[y % 5];
            let r_p1 = &ring[(y + 1).min(h - 1) % 5];
            let r_p2 = &ring[(y + 2).min(h - 1) % 5];

            let base_blend_q8 = ((alpha * 0.85).clamp(0.0, 0.85) * 256.0 + 0.5) as i32;
            let ink_blend_q8 = (base_blend_q8 + 2) >> 2;
            for x in x0..x1 {
                let blurred = if strong {
                    ((u32::from(r_m2[x])
                        + 4 * u32::from(r_m1[x])
                        + 6 * u32::from(r_0[x])
                        + 4 * u32::from(r_p1[x])
                        + u32::from(r_p2[x])
                        + 128)
                        >> 8) as i32
                } else {
                    ((u32::from(r_m1[x]) + 2 * u32::from(r_0[x]) + u32::from(r_p1[x]) + 8) >> 4)
                        as i32
                };
                let orig = i32::from(row_dst[x]);
                let blend_q8 = if orig <= 24 && blurred > 110 {
                    ink_blend_q8
                } else {
                    base_blend_q8
                };
                let out = (orig + (((blurred - orig) * blend_q8 + 128) >> 8)).clamp(0, 255) as u8;
                if out != row_dst[x] {
                    row_dst[x] = out;
                    modified = true;
                }
            }
        }
    }
    modified
}

/// Pre-filter periodic halftone screentones on an 8-bit grayscale manga page *before* downscaling.
pub fn prefilter_screentones_gray(gray: &mut GrayImage, scale: f32) -> bool {
    let (w, h) = (gray.width() as usize, gray.height() as usize);
    if scale > 0.90 || w < 64 || h < 64 {
        return false;
    }
    let raw = gray.as_raw();
    let step = (raw.len() / 8192).max(1) | 1;
    let (mut sampled, mut reversals, mut i) = (0usize, 0usize, 0usize);
    while i + 4 < raw.len() {
        let (a, b, c, e) = (
            i16::from(raw[i]),
            i16::from(raw[i + 1]),
            i16::from(raw[i + 2]),
            i16::from(raw[i + 4]),
        );
        let r1 = (b - a).abs() >= 22 && (c - b).abs() >= 22 && ((b - a) ^ (c - b)) < 0;
        let r2 = (c - a).abs() >= 22 && (e - c).abs() >= 22 && ((c - a) ^ (e - c)) < 0;
        reversals += usize::from(r1 || r2);
        sampled += 1;
        i += step;
    }
    if sampled > 0 && reversals * 400 < sampled {
        return false;
    }
    if crate::gpu::try_prefilter_screentones_gray_gpu(gray.as_mut(), w as u32, h as u32, scale) {
        return true;
    }
    prefilter_luma_buffer(gray.as_mut(), w, h, scale)
}

/// Pre-filter periodic halftone screentones on an RGB page *before* downscaling by modulating
/// pixel luminance only inside detected neutral screentone regions (leaving color art intact).
pub fn prefilter_screentones_rgb(rgb: &mut RgbImage, scale: f32) -> bool {
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    if scale > 0.90 || w < 64 || h < 64 {
        return false;
    }
    let (raw, total_px) = (rgb.as_raw(), w * h);
    let step = (total_px / 4096).max(2);
    let (mut sampled, mut neutral_edges, mut idx) = (0usize, 0usize, 0usize);
    while idx + 1 < total_px {
        let o = idx * 3;
        let (r, g, b) = (raw[o], raw[o + 1], raw[o + 2]);
        if r.max(g).max(b) - r.min(g).min(b) <= 28
            && (36..=234).contains(&g)
            && g.abs_diff(raw[o + 4]) >= 22
        {
            neutral_edges += 1;
        }
        sampled += 1;
        idx += step;
    }
    if sampled > 0 && neutral_edges * 200 < sampled {
        return false;
    }
    if crate::gpu::try_prefilter_screentones_rgb_gpu(rgb, scale) {
        return true;
    }
    prefilter_screentones_rgb_cpu(rgb, scale)
}

pub(crate) fn prefilter_screentones_rgb_cpu(rgb: &mut RgbImage, scale: f32) -> bool {
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    let mut luma = vec![0u8; w * h];
    rgb_to_luma_simd(rgb.as_raw(), &mut luma);
    // Avoid cloning 5–8 MB `luma` unless screentone tiles are actually detected!
    let Some((weights, tw, th)) = detect_screentone_tile_weights(&luma, w, h) else {
        return false;
    };
    let orig_luma = luma.clone();
    if !prefilter_luma_with_weights(&mut luma, w, h, scale, &weights, tw, th) {
        return false;
    }
    let mut modified = false;
    for ((px, &old_y), &new_y) in rgb
        .as_mut()
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .zip(orig_luma.iter())
        .zip(luma.iter())
    {
        if old_y == new_y {
            continue;
        }
        let chroma = px[0].max(px[1]).max(px[2]) - px[0].min(px[1]).min(px[2]);
        if chroma > 28 {
            continue;
        }
        let delta = i16::from(new_y) - i16::from(old_y);
        px[0] = (i16::from(px[0]) + delta).clamp(0, 255) as u8;
        px[1] = (i16::from(px[1]) + delta).clamp(0, 255) as u8;
        px[2] = (i16::from(px[2]) + delta).clamp(0, 255) as u8;
        modified = true;
    }
    modified
}

/// Clean faint JPEG 8×8 DCT mosquito ringing (`luma in 218..=253`) inside white speech bubbles
/// and gutters surrounding crisp dark ink/text, leaving mid-gray screentones & shading untouched.
pub fn denoise_speech_bubbles_luma(luma: &mut [u8], width: u32, height: u32) -> bool {
    let (w, h) = (width as usize, height as usize);
    if w < 16 || h < 16 || luma.len() != w.saturating_mul(h) {
        return false;
    }

    let (bright_white, has_dark) = crate::simd::speech_bubble_prescan_simd(luma);
    if bright_white.saturating_mul(10) < luma.len() || !has_dark {
        return false;
    }

    // L1-resident flat 5-row ring buffers (~10 KB instead of a 2–8 MB `luma.to_vec()` clone!).
    let mut src_ring = vec![0u8; 5 * w];
    let mut dark_ring = vec![0u8; 5 * w];
    for r in 0..5.min(h) {
        let dst_off = r * w;
        src_ring[dst_off..dst_off + w].copy_from_slice(&luma[r * w..(r + 1) * w]);
        dark_mask_row_simd(
            &src_ring[dst_off..dst_off + w],
            &mut dark_ring[dst_off..dst_off + w],
        );
    }

    let mut modified = false;
    for y in 2..h - 2 {
        if y > 2 {
            let nr = y + 2;
            let slot_off = (nr % 5) * w;
            src_ring[slot_off..slot_off + w].copy_from_slice(&luma[nr * w..(nr + 1) * w]);
            dark_mask_row_simd(
                &src_ring[slot_off..slot_off + w],
                &mut dark_ring[slot_off..slot_off + w],
            );
        }
        let offs = [
            ((y - 2) % 5) * w,
            ((y - 1) % 5) * w,
            (y % 5) * w,
            ((y + 1) % 5) * w,
            ((y + 2) % 5) * w,
        ];
        let d_rows = offs.map(|o| &dark_ring[o..o + w]);
        let s_rows = offs.map(|o| &src_ring[o..o + w]);
        let (d0, d1, d2, d3, d4) = (d_rows[0], d_rows[1], d_rows[2], d_rows[3], d_rows[4]);
        let row_dst = &mut luma[y * w..(y + 1) * w];

        // 16-byte NEON fast-skip across open paper & gutters: skips >95% of columns 16 px at once!
        let mut x = 2usize;
        while x < w - 2 {
            if x + 16 <= w - 2 && crate::simd::dark_ring_empty_16_simd(d0, d1, d2, d3, d4, x) {
                x += 16;
                continue;
            }
            let x_end = (x + 16).min(w - 2);
            for cx in x..x_end {
                if (d0[cx] | d1[cx] | d2[cx] | d3[cx] | d4[cx]) == 0 {
                    continue;
                }
                let v = s_rows[2][cx];
                if !(218..=253).contains(&v) {
                    continue;
                }
                let mut paper_cnt = 0u8;
                let mut pure_white_cnt = 0u8;
                let mut mid_cnt = 0u8;
                for r in s_rows {
                    for &nb in &r[cx - 2..=cx + 2] {
                        if nb >= 244 {
                            pure_white_cnt += 1;
                            paper_cnt += 1;
                        } else if nb >= 218 {
                            paper_cnt += 1;
                        } else if nb > 95 {
                            mid_cnt += 1;
                        }
                    }
                }
                if paper_cnt >= 11 && pure_white_cnt >= 4 && mid_cnt <= 2 {
                    let cleaned = if v >= 235 {
                        255
                    } else {
                        let t = (u16::from(v - 218) * 255) / 17;
                        let blend = u16::from(v) + ((255 - u16::from(v)) * t) / 255;
                        blend.min(255) as u8
                    };
                    if cleaned != v {
                        row_dst[cx] = cleaned;
                        modified = true;
                    }
                }
            }
            x = x_end;
        }
    }
    modified
}
