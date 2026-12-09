//! Kaleido 3 / Colorsoft "Rainbow Eraser" tile scheduler, GPU dispatch, and SoA CPU fallback.

use super::rainbow_fft::{
    FFT_HALO, FFT_STRIDE, FFT_TILE, RAINBOW_FFT_SCRATCH, RAINBOW_LUMA_BUFS, RainbowFftScratch,
    digit_reverse_base4_table, fft256_radix4_x8, radix4_twiddle_tables, rainbow_mask_scaled,
};
use image::RgbImage;

#[inline]
fn mirror_coord(mut v: isize, len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let last = (len - 1) as isize;
    while v < 0 || v > last {
        if v < 0 {
            v = -v;
        }
        if v > last {
            v = 2 * last - v;
        }
    }
    v as usize
}

/// Exact inclusive `[lo, hi]` source coordinate span touched by a haloed 256px tile at `origin`.
#[inline]
fn mirrored_tile_span(origin: usize, len: usize) -> (usize, usize) {
    if origin >= FFT_HALO && origin - FFT_HALO + FFT_TILE <= len {
        return (origin - FFT_HALO, origin - FFT_HALO + FFT_TILE - 1);
    }
    if len <= 1 {
        return (0, 0);
    }
    let lo = origin as isize - FFT_HALO as isize;
    let hi = lo + (FFT_TILE as isize) - 1;
    if lo < 0 && hi >= 0 && (-lo) < len as isize && hi < len as isize {
        return (0, hi.max(-lo) as usize);
    }
    let mut min_c = len - 1;
    let mut max_c = 0usize;
    for t in 0..FFT_TILE {
        let c = mirror_coord(lo + t as isize, len);
        min_c = min_c.min(c);
        max_c = max_c.max(c);
    }
    (min_c, max_c)
}

/// Collect all `(x0, y0)` tiles whose 256×256 haloed region is NOT completely constant.
/// Constant tiles are an exact mathematical no-op because `mask[0] == 1.0 / N^2` (DC gain = 1).
pub(super) fn collect_active_rainbow_tiles(src: &[u8], w: usize, h: usize) -> Vec<(usize, usize)> {
    let cols = w.div_ceil(FFT_STRIDE);
    let rows = h.div_ceil(FFT_STRIDE);
    let mut active = Vec::with_capacity(cols * rows);
    let mut y0 = 0usize;
    while y0 < h {
        let (y_lo, y_hi) = mirrored_tile_span(y0, h);
        let y_mid = (y_lo + y_hi) >> 1;
        let mut x0 = 0usize;
        while x0 < w {
            let (x_lo, x_hi) = mirrored_tile_span(x0, w);
            let first = src[y_lo * w + x_lo];
            let x_mid = (x_lo + x_hi) >> 1;
            // Fast 5-point probe catches >95% of active tiles in ~2ns before scanning rows.
            if src[y_mid * w + x_mid] != first
                || src[y_lo * w + x_hi] != first
                || src[y_hi * w + x_lo] != first
                || src[y_hi * w + x_hi] != first
            {
                active.push((x0, y0));
                x0 += FFT_STRIDE;
                continue;
            }
            let splat = u64::from_ne_bytes([first; 8]);
            let mut constant = true;
            'rows: for sy in y_lo..=y_hi {
                let row = &src[sy * w + x_lo..=sy * w + x_hi];
                let (chunks, rem) = row.as_chunks::<8>();
                for c in chunks {
                    if u64::from_ne_bytes(*c) != splat {
                        constant = false;
                        break 'rows;
                    }
                }
                if rem.iter().any(|&b| b != first) {
                    constant = false;
                    break 'rows;
                }
            }
            if !constant {
                active.push((x0, y0));
            }
            x0 += FFT_STRIDE;
        }
        y0 += FFT_STRIDE;
    }
    active
}

/// SIMD-friendly CPU fallback: dual-tile complex packing (`Z = A + iB`) + Split SoA +
/// batched 8-row Radix-4 (`256 = 4^4`) FFT with fused panel transposes and thread-local scratch.
pub(super) fn erase_rainbow_luma_cpu(
    src: &[u8],
    dst: &mut [u8],
    w: usize,
    h: usize,
    active_tiles: &[(usize, usize)],
) {
    if active_tiles.is_empty() {
        return;
    }
    let mask = rainbow_mask_scaled();
    let tw = radix4_twiddle_tables();
    let rev4 = digit_reverse_base4_table();

    RAINBOW_FFT_SCRATCH.with(|cell| {
        let mut guard = cell.borrow_mut();
        let scratch = guard.get_or_insert_with(RainbowFftScratch::new_boxed);
        let RainbowFftScratch {
            trans_re,
            trans_im,
            mid_re,
            mid_im,
            panel_re,
            panel_im,
        } = &mut **scratch;

        let mut sx_a = [0usize; FFT_TILE];
        let mut sx_b = [0usize; FFT_TILE];

        for pair in active_tiles.chunks(2) {
            let (xa, ya) = pair[0];
            let bw_a = (w - xa).min(FFT_STRIDE);
            let bh_a = (h - ya).min(FFT_STRIDE);
            let x_int_a = xa >= FFT_HALO && xa - FFT_HALO + FFT_TILE <= w;
            if !x_int_a {
                for (tx, slot) in sx_a.iter_mut().enumerate() {
                    *slot = mirror_coord(xa as isize + tx as isize - FFT_HALO as isize, w);
                }
            }

            let tile_b = pair.get(1).map(|&(xb, yb)| {
                let bw_b = (w - xb).min(FFT_STRIDE);
                let bh_b = (h - yb).min(FFT_STRIDE);
                let x_int_b = xb >= FFT_HALO && xb - FFT_HALO + FFT_TILE <= w;
                if !x_int_b {
                    for (tx, slot) in sx_b.iter_mut().enumerate() {
                        *slot = mirror_coord(xb as isize + tx as isize - FFT_HALO as isize, w);
                    }
                }
                (xb, yb, bw_b, bh_b, x_int_b)
            });

            let bh_max = tile_b.map_or(bh_a, |(_, _, _, bh_b, _)| bh_a.max(bh_b));

            // Pass 1: Load 8 rows of (tile_a, tile_b) in base-4 digit-reversed order ->
            // forward row FFT -> fused contiguous transpose into `trans_re` / `trans_im`.
            #[allow(clippy::needless_range_loop)]
            for y_blk in (0..FFT_TILE).step_by(8) {
                for r in 0..8 {
                    let sy_a =
                        mirror_coord(ya as isize + (y_blk + r) as isize - FFT_HALO as isize, h);
                    let row_a = &src[sy_a * w..(sy_a + 1) * w];
                    if x_int_a {
                        let start = xa - FFT_HALO;
                        let slice_a = &row_a[start..start + FFT_TILE];
                        for (x, &dk) in rev4.iter().enumerate() {
                            panel_re[dk as usize][r] = slice_a[x] as f32;
                        }
                    } else {
                        for (x, &dk) in rev4.iter().enumerate() {
                            panel_re[dk as usize][r] = row_a[sx_a[x]] as f32;
                        }
                    }
                }

                if let Some((xb, yb, _, _, x_int_b)) = tile_b {
                    for r in 0..8 {
                        let sy_b =
                            mirror_coord(yb as isize + (y_blk + r) as isize - FFT_HALO as isize, h);
                        let row_b = &src[sy_b * w..(sy_b + 1) * w];
                        if x_int_b {
                            let start = xb - FFT_HALO;
                            let slice_b = &row_b[start..start + FFT_TILE];
                            for (x, &dk) in rev4.iter().enumerate() {
                                panel_im[dk as usize][r] = slice_b[x] as f32;
                            }
                        } else {
                            for (x, &dk) in rev4.iter().enumerate() {
                                panel_im[dk as usize][r] = row_b[sx_b[x]] as f32;
                            }
                        }
                    }
                } else {
                    panel_im.fill([0.0; 8]);
                }

                fft256_radix4_x8::<false>(panel_re, panel_im, tw);

                for kx in 0..FFT_TILE {
                    let dst_off = kx * FFT_TILE + y_blk;
                    trans_re[dst_off..dst_off + 8].copy_from_slice(&panel_re[kx]);
                    trans_im[dst_off..dst_off + 8].copy_from_slice(&panel_im[kx]);
                }
            }

            // Pass 2: Forward column FFT -> symmetric diagonal mask (pre-scaled by 1/N^2) ->
            // inverse column FFT -> fused contiguous transpose of only the `bh_max` valid rows
            // into `mid_re` / `mid_im`.
            for kx_blk in (0..FFT_TILE).step_by(8) {
                for r in 0..8 {
                    let row_off = (kx_blk + r) * FFT_TILE;
                    let src_re = &trans_re[row_off..row_off + FFT_TILE];
                    let src_im = &trans_im[row_off..row_off + FFT_TILE];
                    for (y, &dk) in rev4.iter().enumerate() {
                        let dku = dk as usize;
                        panel_re[dku][r] = src_re[y];
                        panel_im[dku][r] = src_im[y];
                    }
                }

                fft256_radix4_x8::<false>(panel_re, panel_im, tw);

                for ky in 0..FFT_TILE {
                    let m = &mask[ky * FFT_TILE + kx_blk..ky * FFT_TILE + kx_blk + 8];
                    for r in 0..8 {
                        panel_re[ky][r] *= m[r];
                        panel_im[ky][r] *= m[r];
                    }
                }

                for (i, &j_u8) in rev4.iter().enumerate() {
                    let j = j_u8 as usize;
                    if i < j {
                        panel_re.swap(i, j);
                        panel_im.swap(i, j);
                    }
                }

                fft256_radix4_x8::<true>(panel_re, panel_im, tw);

                for dy in 0..bh_max {
                    let y = FFT_HALO + dy;
                    let dst_off = dy * FFT_TILE + kx_blk;
                    mid_re[dst_off..dst_off + 8].copy_from_slice(&panel_re[y]);
                    mid_im[dst_off..dst_off + 8].copy_from_slice(&panel_im[y]);
                }
            }

            // Pass 3: Inverse row FFT on the `bh_max` valid interior rows only + write directly to `dst`.
            for dy_blk in (0..bh_max).step_by(8) {
                let rows = (bh_max - dy_blk).min(8);
                for r in 0..rows {
                    let row_off = (dy_blk + r) * FFT_TILE;
                    let src_re = &mid_re[row_off..row_off + FFT_TILE];
                    let src_im = &mid_im[row_off..row_off + FFT_TILE];
                    for (kx, &dk) in rev4.iter().enumerate() {
                        let dku = dk as usize;
                        panel_re[dku][r] = src_re[kx];
                        panel_im[dku][r] = src_im[kx];
                    }
                }

                fft256_radix4_x8::<true>(panel_re, panel_im, tw);

                for r in 0..rows {
                    let dy = dy_blk + r;
                    if dy < bh_a {
                        let dst_row = &mut dst[(ya + dy) * w + xa..(ya + dy) * w + xa + bw_a];
                        for (dx, out) in dst_row.iter_mut().enumerate() {
                            *out = (panel_re[FFT_HALO + dx][r].clamp(0.0, 255.0) + 0.5) as u8;
                        }
                    }
                    if let Some((xb, yb, bw_b, bh_b, _)) = tile_b
                        && dy < bh_b
                    {
                        let dst_row = &mut dst[(yb + dy) * w + xb..(yb + dy) * w + xb + bw_b];
                        for (dx, out) in dst_row.iter_mut().enumerate() {
                            *out = (panel_im[FFT_HALO + dx][r].clamp(0.0, 255.0) + 0.5) as u8;
                        }
                    }
                }
            }
        }
    });
}

fn erase_rainbow_luma_active(
    src: &[u8],
    dst: &mut [u8],
    w: usize,
    h: usize,
    active_tiles: &[(usize, usize)],
) {
    if active_tiles.is_empty() {
        return;
    }
    if crate::gpu::try_erase_rainbow_luma_gpu(src, dst, w, h, active_tiles) {
        return;
    }
    erase_rainbow_luma_cpu(src, dst, w, h, active_tiles);
}

/// Suppress Kaleido 3 / Colorsoft rainbow moiré artifacts on an 8-bit grayscale page.
pub fn erase_rainbow_luma(luma: &mut [u8], width: u32, height: u32) {
    let (w, h) = (width as usize, height as usize);
    if w < 8 || h < 8 || luma.len() != w * h {
        return;
    }
    let active_tiles = collect_active_rainbow_tiles(luma, w, h);
    if active_tiles.is_empty() {
        return;
    }
    RAINBOW_LUMA_BUFS.with(|cell| {
        let mut bufs = cell.borrow_mut();
        let src = &mut bufs.0;
        src.clear();
        src.extend_from_slice(luma);
        erase_rainbow_luma_active(src, luma, w, h, &active_tiles);
    });
}

/// Suppress Kaleido 3 / Colorsoft rainbow moiré artifacts on a color RGB page by
/// filtering only the BT.601 luminance channel (leaving chroma U/V untouched).
pub fn erase_rainbow_rgb(rgb: &mut RgbImage) {
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    if w < 8 || h < 8 {
        return;
    }
    let raw: &mut [u8] = rgb.as_mut();
    RAINBOW_LUMA_BUFS.with(|cell| {
        let mut bufs = cell.borrow_mut();
        let (orig_y, filtered_y) = &mut *bufs;
        let len = w * h;
        orig_y.resize(len, 0);
        for (dst, px) in orig_y.iter_mut().zip(raw.as_chunks::<3>().0.iter()) {
            *dst =
                ((77u16 * px[0] as u16 + 150 * px[1] as u16 + 29 * px[2] as u16 + 128) >> 8) as u8;
        }
        let active_tiles = collect_active_rainbow_tiles(orig_y, w, h);
        if active_tiles.is_empty() {
            return;
        }
        // `erase_rainbow_luma_active` writes every pixel inside `active_tiles` without reading
        // `filtered_y`, and the tile interiors are pairwise disjoint — skip cloning `orig_y` and
        // update only active tiles with branchless `i16` SIMD arithmetic.
        filtered_y.resize(len, 0);
        erase_rainbow_luma_active(orig_y, filtered_y, w, h, &active_tiles);

        for &(x0, y0) in &active_tiles {
            let bw = (w - x0).min(FFT_STRIDE);
            let bh = (h - y0).min(FFT_STRIDE);
            for dy in 0..bh {
                let row_off = (y0 + dy) * w + x0;
                let oy_row = &orig_y[row_off..row_off + bw];
                let fy_row = &filtered_y[row_off..row_off + bw];
                let rgb_row = &mut raw[row_off * 3..(row_off + bw) * 3];
                for ((px, &oy), &fy) in rgb_row
                    .as_chunks_mut::<3>()
                    .0
                    .iter_mut()
                    .zip(oy_row.iter())
                    .zip(fy_row.iter())
                {
                    let delta = i16::from(fy) - i16::from(oy);
                    px[0] = (i16::from(px[0]) + delta).clamp(0, 255) as u8;
                    px[1] = (i16::from(px[1]) + delta).clamp(0, 255) as u8;
                    px[2] = (i16::from(px[2]) + delta).clamp(0, 255) as u8;
                }
            }
        }
    });
}
