//! Uneven scanner/gutter illumination flattening and hue-preserving RGB levels adjustment.

use super::scan_hist::rgb_luma;
use image::RgbImage;

pub(super) fn flatten_uneven_paper_luma(
    luma: &mut [u8],
    w: usize,
    h: usize,
    hist: &[u64; 256],
    total: u64,
) -> bool {
    const GRID_X: usize = 12;
    const GRID_Y: usize = 16;
    const GRID_N: usize = GRID_X * GRID_Y;

    if w < 128 || h < 128 || total == 0 || w.checked_mul(h) != Some(luma.len()) {
        return false;
    }

    // Digital white pages (>= 25% pure white) do not have scanner spine shadow; skipping
    // protects intentional gray art panels from being lifted.
    let already_white: u64 = hist[250..=255].iter().sum();
    if already_white.saturating_mul(4) >= total {
        return false;
    }

    let mut grid = [0.0f32; GRID_N];
    let mut is_paper = [false; GRID_N];
    let mut paper_vals = Vec::with_capacity(GRID_N);

    let mut x_bounds = [(0usize, 0usize); GRID_X];
    for (tx, slot) in x_bounds.iter_mut().enumerate() {
        *slot = ((tx * w) / GRID_X, ((tx + 1) * w) / GRID_X);
    }
    let mut band_hists = [[0u32; 256]; GRID_X];

    for ty in 0..GRID_Y {
        let y0 = (ty * h) / GRID_Y;
        let y1 = ((ty + 1) * h) / GRID_Y;
        let band_rows = y1 - y0;
        for th in &mut band_hists {
            th.fill(0);
        }
        // Single sequential sweep over this row-band populates all `GRID_X = 12` tile histograms.
        for y in y0..y1 {
            let row = &luma[y * w..(y + 1) * w];
            for (tx, &(x0, x1)) in x_bounds.iter().enumerate() {
                let th = &mut band_hists[tx];
                for &v in &row[x0..x1] {
                    th[v as usize] += 1;
                }
            }
        }
        for (tx, &(x0, x1)) in x_bounds.iter().enumerate() {
            let tile_count = (band_rows * (x1 - x0)) as u64;
            if tile_count == 0 {
                continue;
            }
            let p90_target = tile_count.saturating_mul(90).div_ceil(100).max(1);
            let mut acc = 0u64;
            let mut p90 = 255u8;
            for (val, &c) in band_hists[tx].iter().enumerate() {
                acc += c as u64;
                if acc >= p90_target {
                    p90 = val as u8;
                    break;
                }
            }
            if p90 >= 180 {
                let idx = ty * GRID_X + tx;
                is_paper[idx] = true;
                grid[idx] = p90 as f32;
                paper_vals.push(p90);
            }
        }
    }

    if paper_vals.len() * 2 < GRID_N {
        return false;
    }
    paper_vals.sort_unstable();
    let min_paper = paper_vals[0];
    let max_paper = paper_vals[paper_vals.len() - 1];
    if max_paper.saturating_sub(min_paper) < 18 {
        return false;
    }
    let target = paper_vals[((paper_vals.len() - 1) * 3) / 4] as f32;

    // Diffuse paper illumination from paper tiles into art tiles via 8-connected harmonic fill.
    let mut known = is_paper;
    for _ in 0..(GRID_X + GRID_Y) {
        let mut any_unknown = false;
        let mut next_grid = grid;
        let mut next_known = known;
        for ty in 0..GRID_Y {
            for tx in 0..GRID_X {
                let idx = ty * GRID_X + tx;
                if known[idx] {
                    continue;
                }
                let mut sum = 0.0f32;
                let mut wsum = 0.0f32;
                for dy in -1isize..=1 {
                    let ny = ty as isize + dy;
                    if !(0..GRID_Y as isize).contains(&ny) {
                        continue;
                    }
                    for dx in -1isize..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = tx as isize + dx;
                        if !(0..GRID_X as isize).contains(&nx) {
                            continue;
                        }
                        let nidx = (ny as usize) * GRID_X + (nx as usize);
                        if known[nidx] {
                            let wt = if dx == 0 || dy == 0 { 2.0 } else { 1.0 };
                            sum += grid[nidx] * wt;
                            wsum += wt;
                        }
                    }
                }
                if wsum > 0.0 {
                    next_grid[idx] = sum / wsum;
                    next_known[idx] = true;
                } else {
                    any_unknown = true;
                }
            }
        }
        grid = next_grid;
        known = next_known;
        if !any_unknown {
            break;
        }
    }
    for (g, &k) in grid.iter_mut().zip(known.iter()) {
        if !k {
            *g = target;
        }
    }

    // Harmonic relaxation inside non-paper (art) tiles while keeping paper tiles pinned.
    for _ in 0..4 {
        let mut next = grid;
        for ty in 0..GRID_Y {
            for tx in 0..GRID_X {
                let idx = ty * GRID_X + tx;
                if is_paper[idx] {
                    continue;
                }
                let mut sum = 0.0f32;
                let mut wsum = 0.0f32;
                for dy in -1isize..=1 {
                    let ny = (ty as isize + dy).clamp(0, (GRID_Y - 1) as isize) as usize;
                    for dx in -1isize..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = (tx as isize + dx).clamp(0, (GRID_X - 1) as isize) as usize;
                        let wt = if dx == 0 || dy == 0 { 2.0 } else { 1.0 };
                        sum += grid[ny * GRID_X + nx] * wt;
                        wsum += wt;
                    }
                }
                next[idx] = sum / wsum;
            }
        }
        grid = next;
    }

    // 3x3 Gaussian smooth across the illumination field to avoid tile boundaries.
    let mut smoothed = [0.0f32; GRID_N];
    for ty in 0..GRID_Y {
        let ym = ty.saturating_sub(1);
        let yp = (ty + 1).min(GRID_Y - 1);
        for tx in 0..GRID_X {
            let xm = tx.saturating_sub(1);
            let xp = (tx + 1).min(GRID_X - 1);
            let s = grid[ym * GRID_X + xm]
                + 2.0 * grid[ym * GRID_X + tx]
                + grid[ym * GRID_X + xp]
                + 2.0 * grid[ty * GRID_X + xm]
                + 4.0 * grid[ty * GRID_X + tx]
                + 2.0 * grid[ty * GRID_X + xp]
                + grid[yp * GRID_X + xm]
                + 2.0 * grid[yp * GRID_X + tx]
                + grid[yp * GRID_X + xp];
            smoothed[ty * GRID_X + tx] = s * (1.0 / 16.0);
        }
    }

    let min_bg = smoothed.iter().copied().fold(255.0f32, f32::min);
    if target - min_bg < 4.0 {
        return false;
    }

    // Smooth bright-pixel lift weight LUT: 0 at <= 110, smoothstep ramp to 1 at >= 175.
    let mut weight_lut = [0.0f32; 256];
    for (v, slot) in weight_lut.iter_mut().enumerate() {
        let t = ((v as f32 - 110.0) / 65.0).clamp(0.0, 1.0);
        *slot = t * t * (3.0 - 2.0 * t);
    }

    let x_interp: Vec<(usize, usize, f32)> = (0..w)
        .map(|x| {
            let fx = ((x as f32 + 0.5) * (GRID_X as f32) / (w as f32) - 0.5)
                .clamp(0.0, (GRID_X - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(GRID_X - 1);
            (x0, x1, fx - x0 as f32)
        })
        .collect();

    let mut changed = false;
    let mut row_bg = [0.0f32; GRID_X];
    let mut row_bg_diff = [0.0f32; GRID_X];
    for y in 0..h {
        let fy =
            ((y as f32 + 0.5) * (GRID_Y as f32) / (h as f32) - 0.5).clamp(0.0, (GRID_Y - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(GRID_Y - 1);
        let ty = fy - y0 as f32;
        for (col, slot) in row_bg.iter_mut().enumerate() {
            let g0 = smoothed[y0 * GRID_X + col];
            let g1 = smoothed[y1 * GRID_X + col];
            *slot = g0 + (g1 - g0) * ty;
        }
        for col in 0..GRID_X - 1 {
            row_bg_diff[col] = row_bg[col + 1] - row_bg[col];
        }
        row_bg_diff[GRID_X - 1] = 0.0;
        let row = &mut luma[y * w..(y + 1) * w];
        for (px, &(x0, _x1, tx)) in row.iter_mut().zip(x_interp.iter()) {
            let v = *px;
            if v <= 110 {
                continue;
            }
            let local_bg = row_bg[x0] + row_bg_diff[x0] * tx;
            if local_bg >= target {
                continue;
            }
            let scale = (target / local_bg.max(120.0)).min(1.40);
            let eff_scale = 1.0 + weight_lut[v as usize] * (scale - 1.0);
            let out = (((v as f32) * eff_scale).clamp(0.0, 255.0) + 0.5) as u8;
            if out != v {
                *px = out;
                changed = true;
            }
        }
    }

    changed
}

pub(super) fn apply_levels_color_rgb(rgb: &mut RgbImage, black_point: u8, white_point: u8) -> bool {
    const INV_25: f32 = 1.0 / 25.0;
    const INV_6: f32 = 1.0 / 6.0;
    const INV_35: f32 = 1.0 / 35.0;

    if black_point >= white_point || (black_point == 0 && white_point == 255) {
        return false;
    }
    let bp = black_point as f32;
    let wp = white_point as f32;
    let inv_span = 255.0 / (wp - bp);
    let lifting_white = white_point < 255;

    // Precompute exact 256-entry neutral LUT for gray/paper/ink pixels (`r == g == b`)
    // reproducing the exact float math below bit-for-bit.
    let mut neutral_lut = [0u8; 256];
    for (v, slot) in neutral_lut.iter_mut().enumerate() {
        let vf = v as f32;
        let mapped = if vf <= bp {
            0.0
        } else if vf >= wp {
            255.0
        } else {
            (vf - bp) * inv_span
        };
        let mut nr = if vf <= 0.5 || mapped <= 0.0 {
            0.0
        } else {
            (vf * (mapped / vf)).clamp(0.0, 255.0)
        };
        if lifting_white && mapped > 220.0 {
            let hi_w = ((mapped - 220.0) * INV_35).clamp(0.0, 1.0);
            nr += (mapped - nr) * hi_w;
        }
        *slot = (nr.clamp(0.0, 255.0) + 0.5) as u8;
    }

    let mut changed = false;
    let raw: &mut [u8] = rgb.as_mut();
    for px in raw.as_chunks_mut::<3>().0 {
        let [r0, g0, b0] = *px;
        if r0 == g0 && g0 == b0 {
            let v1 = neutral_lut[r0 as usize];
            if v1 != r0 {
                px[0] = v1;
                px[1] = v1;
                px[2] = v1;
                changed = true;
            }
            continue;
        }
        let rf = r0 as f32;
        let gf = g0 as f32;
        let bf = b0 as f32;

        // Use the exact same BT.601 luma quantization as the histograms so neutral anchors
        // map cleanly to 0 / 255, while saturated pixels smoothly transition to HSV Value
        // max(r, g, b) so vivid red/blue accents are never crushed to black.
        let luma = rgb_luma(r0, g0, b0) as f32;
        let v_max = rf.max(gf).max(bf);
        let v_min = rf.min(gf).min(bf);
        let chroma = v_max - v_min;

        let sat_w = ((chroma - 20.0) * INV_25).clamp(0.0, 1.0);
        let driver = luma + sat_w * (v_max - luma);

        let mapped = if driver <= bp {
            0.0
        } else if driver >= wp {
            255.0
        } else {
            (driver - bp) * inv_span
        };

        let (mut nr, mut ng, mut nb) = if driver <= 0.5 || mapped <= 0.0 {
            (0.0, 0.0, 0.0)
        } else {
            let scale = mapped / driver;
            (
                (rf * scale).clamp(0.0, 255.0),
                (gf * scale).clamp(0.0, 255.0),
                (bf * scale).clamp(0.0, 255.0),
            )
        };

        // Smoothly pull neutral off-white paper highlights to pure white without desaturating
        // colored highlights.
        if lifting_white && chroma < 26.0 && mapped > 220.0 {
            let neutral_w = ((26.0 - chroma) * INV_6).clamp(0.0, 1.0);
            let hi_w = ((mapped - 220.0) * INV_35).clamp(0.0, 1.0);
            let wb = neutral_w * hi_w;
            nr += (mapped - nr) * wb;
            ng += (mapped - ng) * wb;
            nb += (mapped - nb) * wb;
        }

        let r1 = (nr.clamp(0.0, 255.0) + 0.5) as u8;
        let g1 = (ng.clamp(0.0, 255.0) + 0.5) as u8;
        let b1 = (nb.clamp(0.0, 255.0) + 0.5) as u8;
        if r1 != r0 || g1 != g0 || b1 != b0 {
            px[0] = r1;
            px[1] = g1;
            px[2] = b1;
            changed = true;
        }
    }
    changed
}
