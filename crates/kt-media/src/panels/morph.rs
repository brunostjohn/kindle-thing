/// SIMD-friendly bitwise separable morphological pass for binary `{0, 1}` masks with radius 1 or 2.
fn morph_horiz_binary_r1_r2(
    mask: &[u8],
    tmp: &mut [u8],
    w: usize,
    h: usize,
    radius: usize,
    dilate: bool,
) {
    if radius == 1 && w >= 3 {
        if dilate {
            for y in 0..h {
                let s = &mask[y * w..(y + 1) * w];
                let t = &mut tmp[y * w..(y + 1) * w];
                t[0] = s[0] | s[1];
                for x in 1..w - 1 {
                    t[x] = s[x - 1] | s[x] | s[x + 1];
                }
                t[w - 1] = s[w - 2] | s[w - 1];
            }
        } else {
            for y in 0..h {
                let s = &mask[y * w..(y + 1) * w];
                let t = &mut tmp[y * w..(y + 1) * w];
                t[0] = s[0] & s[1];
                for x in 1..w - 1 {
                    t[x] = s[x - 1] & s[x] & s[x + 1];
                }
                t[w - 1] = s[w - 2] & s[w - 1];
            }
        }
    } else if radius == 2 && w >= 5 {
        if dilate {
            for y in 0..h {
                let s = &mask[y * w..(y + 1) * w];
                let t = &mut tmp[y * w..(y + 1) * w];
                t[0] = s[0] | s[1] | s[2];
                t[1] = s[0] | s[1] | s[2] | s[3];
                for x in 2..w - 2 {
                    t[x] = s[x - 2] | s[x - 1] | s[x] | s[x + 1] | s[x + 2];
                }
                t[w - 2] = s[w - 4] | s[w - 3] | s[w - 2] | s[w - 1];
                t[w - 1] = s[w - 3] | s[w - 2] | s[w - 1];
            }
        } else {
            for y in 0..h {
                let s = &mask[y * w..(y + 1) * w];
                let t = &mut tmp[y * w..(y + 1) * w];
                t[0] = s[0] & s[1] & s[2];
                t[1] = s[0] & s[1] & s[2] & s[3];
                for x in 2..w - 2 {
                    t[x] = s[x - 2] & s[x - 1] & s[x] & s[x + 1] & s[x + 2];
                }
                t[w - 2] = s[w - 4] & s[w - 3] & s[w - 2] & s[w - 1];
                t[w - 1] = s[w - 3] & s[w - 2] & s[w - 1];
            }
        }
    }
}

fn morph_vert_binary_r1_r2(
    tmp: &[u8],
    out: &mut [u8],
    w: usize,
    h: usize,
    radius: usize,
    dilate: bool,
) {
    if radius == 1 && h >= 3 {
        if dilate {
            for x in 0..w {
                out[x] = tmp[x] | tmp[w + x];
            }
            for y in 1..h - 1 {
                let r0 = &tmp[(y - 1) * w..y * w];
                let r1 = &tmp[y * w..(y + 1) * w];
                let r2 = &tmp[(y + 1) * w..(y + 2) * w];
                let dst = &mut out[y * w..(y + 1) * w];
                for x in 0..w {
                    dst[x] = r0[x] | r1[x] | r2[x];
                }
            }
            let r0 = &tmp[(h - 2) * w..(h - 1) * w];
            let r1 = &tmp[(h - 1) * w..h * w];
            let dst = &mut out[(h - 1) * w..h * w];
            for x in 0..w {
                dst[x] = r0[x] | r1[x];
            }
        } else {
            for x in 0..w {
                out[x] = tmp[x] & tmp[w + x];
            }
            for y in 1..h - 1 {
                let r0 = &tmp[(y - 1) * w..y * w];
                let r1 = &tmp[y * w..(y + 1) * w];
                let r2 = &tmp[(y + 1) * w..(y + 2) * w];
                let dst = &mut out[y * w..(y + 1) * w];
                for x in 0..w {
                    dst[x] = r0[x] & r1[x] & r2[x];
                }
            }
            let r0 = &tmp[(h - 2) * w..(h - 1) * w];
            let r1 = &tmp[(h - 1) * w..h * w];
            let dst = &mut out[(h - 1) * w..h * w];
            for x in 0..w {
                dst[x] = r0[x] & r1[x];
            }
        }
    } else if radius == 2 && h >= 5 {
        if dilate {
            for y in 0..h {
                let dst = &mut out[y * w..(y + 1) * w];
                if y == 0 {
                    let (r0, r1, r2) = (&tmp[..w], &tmp[w..2 * w], &tmp[2 * w..3 * w]);
                    for x in 0..w {
                        dst[x] = r0[x] | r1[x] | r2[x];
                    }
                } else if y == 1 {
                    let (r0, r1, r2, r3) = (
                        &tmp[..w],
                        &tmp[w..2 * w],
                        &tmp[2 * w..3 * w],
                        &tmp[3 * w..4 * w],
                    );
                    for x in 0..w {
                        dst[x] = r0[x] | r1[x] | r2[x] | r3[x];
                    }
                } else if y == h - 2 {
                    let (r0, r1, r2, r3) = (
                        &tmp[(h - 4) * w..(h - 3) * w],
                        &tmp[(h - 3) * w..(h - 2) * w],
                        &tmp[(h - 2) * w..(h - 1) * w],
                        &tmp[(h - 1) * w..h * w],
                    );
                    for x in 0..w {
                        dst[x] = r0[x] | r1[x] | r2[x] | r3[x];
                    }
                } else if y == h - 1 {
                    let (r0, r1, r2) = (
                        &tmp[(h - 3) * w..(h - 2) * w],
                        &tmp[(h - 2) * w..(h - 1) * w],
                        &tmp[(h - 1) * w..h * w],
                    );
                    for x in 0..w {
                        dst[x] = r0[x] | r1[x] | r2[x];
                    }
                } else {
                    let r0 = &tmp[(y - 2) * w..(y - 1) * w];
                    let r1 = &tmp[(y - 1) * w..y * w];
                    let r2 = &tmp[y * w..(y + 1) * w];
                    let r3 = &tmp[(y + 1) * w..(y + 2) * w];
                    let r4 = &tmp[(y + 2) * w..(y + 3) * w];
                    for x in 0..w {
                        dst[x] = r0[x] | r1[x] | r2[x] | r3[x] | r4[x];
                    }
                }
            }
        } else {
            for y in 0..h {
                let dst = &mut out[y * w..(y + 1) * w];
                if y == 0 {
                    let (r0, r1, r2) = (&tmp[..w], &tmp[w..2 * w], &tmp[2 * w..3 * w]);
                    for x in 0..w {
                        dst[x] = r0[x] & r1[x] & r2[x];
                    }
                } else if y == 1 {
                    let (r0, r1, r2, r3) = (
                        &tmp[..w],
                        &tmp[w..2 * w],
                        &tmp[2 * w..3 * w],
                        &tmp[3 * w..4 * w],
                    );
                    for x in 0..w {
                        dst[x] = r0[x] & r1[x] & r2[x] & r3[x];
                    }
                } else if y == h - 2 {
                    let (r0, r1, r2, r3) = (
                        &tmp[(h - 4) * w..(h - 3) * w],
                        &tmp[(h - 3) * w..(h - 2) * w],
                        &tmp[(h - 2) * w..(h - 1) * w],
                        &tmp[(h - 1) * w..h * w],
                    );
                    for x in 0..w {
                        dst[x] = r0[x] & r1[x] & r2[x] & r3[x];
                    }
                } else if y == h - 1 {
                    let (r0, r1, r2) = (
                        &tmp[(h - 3) * w..(h - 2) * w],
                        &tmp[(h - 2) * w..(h - 1) * w],
                        &tmp[(h - 1) * w..h * w],
                    );
                    for x in 0..w {
                        dst[x] = r0[x] & r1[x] & r2[x];
                    }
                } else {
                    let r0 = &tmp[(y - 2) * w..(y - 1) * w];
                    let r1 = &tmp[(y - 1) * w..y * w];
                    let r2 = &tmp[y * w..(y + 1) * w];
                    let r3 = &tmp[(y + 1) * w..(y + 2) * w];
                    let r4 = &tmp[(y + 2) * w..(y + 3) * w];
                    for x in 0..w {
                        dst[x] = r0[x] & r1[x] & r2[x] & r3[x] & r4[x];
                    }
                }
            }
        }
    }
}

/// O(W*H) separable morphological close = dilate(radius) followed by erode(radius),
/// using only 2 ping-pong image buffers (`tmp` and `out`, with pass 2 writing directly back into
/// `out` / dilated) in cache-friendly row-major order.
#[allow(clippy::too_many_arguments)]
pub(super) fn morph_close_into(
    mask: &[u8],
    w: usize,
    h: usize,
    radius: usize,
    tmp: &mut Vec<u8>,
    out: &mut Vec<u8>,
    prefix: &mut Vec<u32>,
    col_sum: &mut Vec<u32>,
) {
    let n = w * h;
    tmp.resize(n, 0);
    out.resize(n, 0);

    if (radius == 1 && w >= 3 && h >= 3) || (radius == 2 && w >= 5 && h >= 5) {
        morph_horiz_binary_r1_r2(mask, &mut tmp[..n], w, h, radius, true);
        morph_vert_binary_r1_r2(&tmp[..n], &mut out[..n], w, h, radius, true);
        morph_horiz_binary_r1_r2(&out[..n], &mut tmp[..n], w, h, radius, false);
        morph_vert_binary_r1_r2(&tmp[..n], &mut out[..n], w, h, radius, false);
        return;
    }

    prefix.resize(w + 1, 0);
    col_sum.resize(w, 0);

    // Pass 1: Dilate (`mask` -> `tmp` -> `out`)
    morph_horiz_into(mask, &mut tmp[..n], &mut prefix[..=w], w, h, radius, true);
    morph_vert_into(
        &tmp[..n],
        &mut out[..n],
        &mut col_sum[..w],
        w,
        h,
        radius,
        true,
    );

    // Pass 2: Erode (`out` -> `tmp` -> `out`, writing directly back into `out` / dilated)
    morph_horiz_into(
        &out[..n],
        &mut tmp[..n],
        &mut prefix[..=w],
        w,
        h,
        radius,
        false,
    );
    morph_vert_into(
        &tmp[..n],
        &mut out[..n],
        &mut col_sum[..w],
        w,
        h,
        radius,
        false,
    );
}

fn morph_horiz_into(
    mask: &[u8],
    tmp: &mut [u8],
    prefix: &mut [u32],
    w: usize,
    h: usize,
    radius: usize,
    dilate: bool,
) {
    for y in 0..h {
        let srow = &mask[y * w..(y + 1) * w];
        let trow = &mut tmp[y * w..(y + 1) * w];
        prefix[0] = 0;
        let mut acc = 0u32;
        for x in 0..w {
            acc += srow[x] as u32;
            prefix[x + 1] = acc;
        }
        if dilate {
            for (x, out) in trow.iter_mut().enumerate().take(w) {
                let l = x.saturating_sub(radius);
                let r = (x + radius + 1).min(w);
                *out = u8::from(prefix[r] - prefix[l] > 0);
            }
        } else {
            for (x, out) in trow.iter_mut().enumerate().take(w) {
                let l = x.saturating_sub(radius);
                let r = (x + radius + 1).min(w);
                let span = (r - l) as u32;
                *out = u8::from(prefix[r] - prefix[l] == span);
            }
        }
    }
}

fn morph_vert_into(
    tmp: &[u8],
    out: &mut [u8],
    col_sum: &mut [u32],
    w: usize,
    h: usize,
    radius: usize,
    dilate: bool,
) {
    col_sum.fill(0);
    let init_end = (radius + 1).min(h);
    for y in 0..init_end {
        let trow = &tmp[y * w..(y + 1) * w];
        for x in 0..w {
            col_sum[x] += trow[x] as u32;
        }
    }
    for y in 0..h {
        let t = y.saturating_sub(radius);
        let b = (y + radius + 1).min(h);
        let span = (b - t) as u32;
        let orow = &mut out[y * w..(y + 1) * w];
        if dilate {
            for x in 0..w {
                orow[x] = u8::from(col_sum[x] > 0);
            }
        } else {
            for x in 0..w {
                orow[x] = u8::from(col_sum[x] == span);
            }
        }
        // Slide vertical window down by 1 row for next iteration (y + 1)
        if y + 1 < h {
            if y >= radius {
                let old_row = &tmp[(y - radius) * w..(y - radius + 1) * w];
                for x in 0..w {
                    col_sum[x] -= old_row[x] as u32;
                }
            }
            let add_y = y + radius + 1;
            if add_y < h {
                let new_row = &tmp[add_y * w..(add_y + 1) * w];
                for x in 0..w {
                    col_sum[x] += new_row[x] as u32;
                }
            }
        }
    }
}
