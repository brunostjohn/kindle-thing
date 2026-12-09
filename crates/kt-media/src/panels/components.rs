use super::PanelRect;
use super::rim::histogram_percentile;

pub(super) fn gaussian_blur_3_into(
    src: &[u8],
    w: usize,
    h: usize,
    tmp: &mut Vec<u8>,
    dst: &mut Vec<u8>,
) {
    let n = w * h;
    tmp.resize(n, 0);
    dst.resize(n, 0);
    if w == 0 || h == 0 {
        return;
    }
    for y in 0..h {
        let srow = &src[y * w..(y + 1) * w];
        let drow = &mut tmp[y * w..(y + 1) * w];
        if w >= 3 {
            drow[0] = ((3u16 * u16::from(srow[0]) + u16::from(srow[1]) + 2) >> 2) as u8;
            for (((d, &l), &c), &r) in drow[1..w - 1]
                .iter_mut()
                .zip(srow[..w - 2].iter())
                .zip(srow[1..w - 1].iter())
                .zip(srow[2..w].iter())
            {
                *d = ((u16::from(l) + 2 * u16::from(c) + u16::from(r) + 2) >> 2) as u8;
            }
            drow[w - 1] = ((u16::from(srow[w - 2]) + 3u16 * u16::from(srow[w - 1]) + 2) >> 2) as u8;
        } else {
            drow.copy_from_slice(srow);
        }
    }
    for y in 0..h {
        let r_m1 = &tmp[y.saturating_sub(1) * w..(y.saturating_sub(1) + 1) * w];
        let r_0 = &tmp[y * w..(y + 1) * w];
        let r_p1 = &tmp[(y + 1).min(h - 1) * w..((y + 1).min(h - 1) + 1) * w];
        let drow = &mut dst[y * w..(y + 1) * w];
        for (((d, &a), &b), &c) in drow
            .iter_mut()
            .zip(r_m1.iter())
            .zip(r_0.iter())
            .zip(r_p1.iter())
        {
            *d = ((u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) >> 2) as u8;
        }
    }
}

pub(super) fn sobel_magnitude_and_threshold_into(
    src: &[u8],
    w: usize,
    h: usize,
    grad: &mut Vec<u16>,
) -> u16 {
    let n = w * h;
    grad.resize(n, 0);
    if w <= 2 || h <= 2 {
        grad[..n].fill(0);
        return 36;
    }
    // Zero border pixels because `grad` is reused across pages via thread-local scratch.
    grad[..w].fill(0);
    grad[(h - 1) * w..n].fill(0);

    // Pass 1: pure branchless `i16` row-slice Sobel (auto-vectorizes to 8-wide NEON/AVX2).
    for y in 1..h - 1 {
        let r0 = &src[(y - 1) * w..y * w];
        let r1 = &src[y * w..(y + 1) * w];
        let r2 = &src[(y + 1) * w..(y + 2) * w];
        let grow = &mut grad[y * w..(y + 1) * w];
        grow[0] = 0;
        grow[w - 1] = 0;
        let inner = w - 2;
        let g_mid = &mut grow[1..1 + inner];
        for x in 0..inner {
            let tl = i16::from(r0[x]);
            let tc = i16::from(r0[x + 1]);
            let tr = i16::from(r0[x + 2]);
            let ml = i16::from(r1[x]);
            let mr = i16::from(r1[x + 2]);
            let bl = i16::from(r2[x]);
            let bc = i16::from(r2[x + 1]);
            let br = i16::from(r2[x + 2]);
            let gx = -tl + tr - 2 * ml + 2 * mr - bl + br;
            let gy = -tl - 2 * tc - tr + bl + 2 * bc + br;
            g_mid[x] = (gx.unsigned_abs() + gy.unsigned_abs()).min(1020);
        }
    }

    // Pass 2: 4-way unrolled histogram (breaks store-to-load forwarding stalls on flat regions).
    let mut h0 = [0u32; 256];
    let mut h1 = [0u32; 256];
    let mut h2 = [0u32; 256];
    let mut h3 = [0u32; 256];
    for y in 1..h - 1 {
        let g_mid = &grad[y * w + 1..(y + 1) * w - 1];
        let (quads, tail) = g_mid.as_chunks::<4>();
        for &[m0, m1, m2, m3] in quads {
            h0[(m0 >> 2) as usize] += 1;
            h1[(m1 >> 2) as usize] += 1;
            h2[(m2 >> 2) as usize] += 1;
            h3[(m3 >> 2) as usize] += 1;
        }
        for &m in tail {
            h0[(m >> 2) as usize] += 1;
        }
    }
    let mut hist = [0u32; 256];
    for i in 0..256 {
        hist[i] = h0[i] + h1[i] + h2[i] + h3[i];
    }
    let count = ((w - 2) * (h - 2)) as u32;
    let p80 = (histogram_percentile(&hist, count, 80) as u16) << 2;
    p80.clamp(36, 140)
}

/// Scanline-span flood-fill of background pixels reachable from the canvas perimeter;
/// everything else is solid panel. Exact 4-connected reachability, 5–8× fewer stack pushes.
pub(super) fn fill_interior_holes_into(
    mask: &[u8],
    w: usize,
    h: usize,
    exterior: &mut Vec<u8>,
    stack: &mut Vec<u32>,
) {
    let n = w * h;
    exterior.resize(n, 0);
    let ext = &mut exterior[..n];
    ext.fill(0);
    stack.clear();
    if w == 0 || h == 0 {
        return;
    }

    let last_y = h - 1;
    let last_x = w - 1;
    // Seed horizontal runs on top & bottom borders (1 push per contiguous run instead of per pixel)
    let border_rows = [0usize, last_y];
    let border_slice = if last_y == 0 {
        &border_rows[..1]
    } else {
        &border_rows[..]
    };
    for &by in border_slice {
        let row = by * w;
        let mut x = 0usize;
        while x < w {
            if mask[row + x] == 0 && ext[row + x] == 0 {
                stack.push(((by as u32) << 16) | (x as u32));
                while x < w && mask[row + x] == 0 {
                    x += 1;
                }
            } else {
                x += 1;
            }
        }
    }
    for y in 1..last_y {
        let left = y * w;
        if mask[left] == 0 {
            stack.push((y as u32) << 16);
        }
        let right = left + last_x;
        if mask[right] == 0 {
            stack.push(((y as u32) << 16) | (last_x as u32));
        }
    }

    while let Some(packed) = stack.pop() {
        let sx = (packed & 0xFFFF) as usize;
        let cy = (packed >> 16) as usize;
        let row = cy * w;
        if mask[row + sx] != 0 || ext[row + sx] != 0 {
            continue;
        }
        let mut xl = sx;
        while xl > 0 && mask[row + xl - 1] == 0 && ext[row + xl - 1] == 0 {
            xl -= 1;
        }
        let mut xr = sx;
        while xr + 1 < w && mask[row + xr + 1] == 0 && ext[row + xr + 1] == 0 {
            xr += 1;
        }
        ext[row + xl..=row + xr].fill(1);

        // Scan row above and row below for unvisited background spans
        for ny in [cy.checked_sub(1), (cy < last_y).then_some(cy + 1)]
            .into_iter()
            .flatten()
        {
            let nrow = ny * w;
            let ny_hi = (ny as u32) << 16;
            let mut in_span = false;
            for x in xl..=xr {
                let open = mask[nrow + x] == 0 && ext[nrow + x] == 0;
                if open {
                    if !in_span {
                        stack.push(ny_hi | (x as u32));
                        in_span = true;
                    }
                } else {
                    in_span = false;
                }
            }
        }
    }
    for e in ext {
        *e ^= 1;
    }
}

/// Exact 8-connected scanline-span connected components extraction (identical boxes, pixel counts,
/// and lexicographic discovery order to pixel-by-pixel DFS, with 50–100× fewer stack pushes).
pub(super) fn extract_connected_boxes_into(
    mask: &[u8],
    w: usize,
    h: usize,
    visited: &mut Vec<u8>,
    stack: &mut Vec<u32>,
) -> Vec<(PanelRect, u64)> {
    let n = w * h;
    visited.resize(n, 0);
    let vis = &mut visited[..n];
    vis.fill(0);
    stack.clear();

    let mut boxes = Vec::new();
    if w == 0 || h == 0 {
        return boxes;
    }
    let last_x = w - 1;
    let last_y = h - 1;

    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let start = row + x;
            if mask[start] == 0 || vis[start] != 0 {
                continue;
            }
            stack.push(((y as u32) << 16) | (x as u32));
            let (mut min_x, mut max_x) = (x, x);
            let (mut min_y, mut max_y) = (y, y);
            let mut px_count = 0u64;
            while let Some(packed) = stack.pop() {
                let sx = (packed & 0xFFFF) as usize;
                let cy = (packed >> 16) as usize;
                let crow = cy * w;
                if mask[crow + sx] == 0 || vis[crow + sx] != 0 {
                    continue;
                }
                let mut xl = sx;
                while xl > 0 && mask[crow + xl - 1] != 0 && vis[crow + xl - 1] == 0 {
                    xl -= 1;
                }
                let mut xr = sx;
                while xr < last_x && mask[crow + xr + 1] != 0 && vis[crow + xr + 1] == 0 {
                    xr += 1;
                }
                vis[crow + xl..=crow + xr].fill(1);
                px_count += (xr - xl + 1) as u64;
                min_x = min_x.min(xl);
                max_x = max_x.max(xr);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);

                // 8-connectivity: check [xl-1 ..= xr+1] on row above and row below for unvisited runs.
                let n_xl = xl.saturating_sub(1);
                let n_xr = (xr + 1).min(last_x);
                for ny in [cy.checked_sub(1), (cy < last_y).then_some(cy + 1)]
                    .into_iter()
                    .flatten()
                {
                    let nrow = ny * w;
                    let ny_hi = (ny as u32) << 16;
                    let mut in_span = false;
                    for nx in n_xl..=n_xr {
                        let open = mask[nrow + nx] != 0 && vis[nrow + nx] == 0;
                        if open {
                            if !in_span {
                                stack.push(ny_hi | (nx as u32));
                                in_span = true;
                            }
                        } else {
                            in_span = false;
                        }
                    }
                }
            }
            boxes.push((
                PanelRect {
                    x: min_x as u32,
                    y: min_y as u32,
                    width: (max_x - min_x + 1) as u32,
                    height: (max_y - min_y + 1) as u32,
                },
                px_count,
            ));
        }
    }
    boxes
}

/// Build 2D Summed-Area Tables (Integral Images) `(w + 1) * (h + 1)` for `fg` and `grad` once per
/// page so gutter-cut projections and foreground tightening run in O(1) per row/column query.
pub(super) fn build_sat_tables(
    fg: &[u8],
    grad: &[u16],
    w: usize,
    h: usize,
    sat_fg: &mut Vec<u32>,
    sat_grad: &mut Vec<u32>,
) -> usize {
    let sat_w = w + 1;
    let sat_len = sat_w * (h + 1);
    sat_fg.resize(sat_len, 0);
    sat_grad.resize(sat_len, 0);
    sat_fg[..sat_w].fill(0);
    sat_grad[..sat_w].fill(0);

    for y in 0..h {
        let fg_row = &fg[y * w..(y + 1) * w];
        let grad_row = &grad[y * w..(y + 1) * w];
        let (prev_fg_all, rest_fg) = sat_fg.split_at_mut((y + 1) * sat_w);
        let prev_fg = &prev_fg_all[y * sat_w + 1..(y + 1) * sat_w];
        let curr_fg = &mut rest_fg[..sat_w];
        curr_fg[0] = 0;

        let (prev_gr_all, rest_gr) = sat_grad.split_at_mut((y + 1) * sat_w);
        let prev_gr = &prev_gr_all[y * sat_w + 1..(y + 1) * sat_w];
        let curr_gr = &mut rest_gr[..sat_w];
        curr_gr[0] = 0;

        let mut row_fg = 0u32;
        let mut row_grad = 0u32;
        for ((((dst_f, &pf), &f), (dst_g, &pg)), &g) in curr_fg[1..sat_w]
            .iter_mut()
            .zip(prev_fg.iter())
            .zip(fg_row.iter())
            .zip(curr_gr[1..sat_w].iter_mut().zip(prev_gr.iter()))
            .zip(grad_row.iter())
        {
            row_fg += u32::from(f);
            row_grad += u32::from(g);
            *dst_f = pf + row_fg;
            *dst_g = pg + row_grad;
        }
    }
    sat_w
}

/// O(1) sum over `[x0..x1) × [y0..y1)` using 4 SAT lookups.
#[inline]
pub(super) fn sat_rect_sum(
    sat: &[u32],
    sat_w: usize,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
) -> u32 {
    let right = sat[y1 * sat_w + x1] - sat[y0 * sat_w + x1];
    let left = sat[y1 * sat_w + x0] - sat[y0 * sat_w + x0];
    right - left
}
