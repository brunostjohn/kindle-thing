use super::KvgPath;
use std::f64::consts::PI;

pub(super) fn build_rounded_rect_polygon(
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    rx_in: f64,
    ry_in: f64,
) -> Vec<(f64, f64)> {
    if w <= 0.0 || h <= 0.0 {
        return Vec::new();
    }
    let rx = rx_in.min(w * 0.5).max(0.0);
    let ry = ry_in.min(h * 0.5).max(0.0);
    if rx < 1e-4 && ry < 1e-4 {
        return vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
    }
    const CORNER_SEGS: usize = 10;
    let mut pts: Vec<(f64, f64)> = Vec::with_capacity((CORNER_SEGS + 1) * 4);
    let corners = [
        (x + w - rx, y + ry, -PI * 0.5, 0.0),
        (x + w - rx, y + h - ry, 0.0, PI * 0.5),
        (x + rx, y + h - ry, PI * 0.5, PI),
        (x + rx, y + ry, PI, PI * 1.5),
    ];
    for (cx, cy, a0, a1) in corners {
        for k in 0..=CORNER_SEGS {
            let t = k as f64 / CORNER_SEGS as f64;
            let a = a0 + (a1 - a0) * t;
            let (s, c) = a.sin_cos();
            let px = cx + rx * c;
            let py = cy + ry * s;
            if let Some(&last) = pts.last()
                && (px - last.0).abs() < 1e-6
                && (py - last.1).abs() < 1e-6
            {
                continue;
            }
            pts.push((px, py));
        }
    }
    if pts.len() >= 2 {
        let first = pts[0];
        let last = pts[pts.len() - 1];
        if (first.0 - last.0).abs() < 1e-6 && (first.1 - last.1).abs() < 1e-6 {
            pts.pop();
        }
    }
    pts
}

pub(super) fn build_ellipse_polygon(cx: f64, cy: f64, rx: f64, ry: f64) -> Vec<(f64, f64)> {
    if rx <= 0.0 || ry <= 0.0 {
        return Vec::new();
    }
    const SEGS: usize = 48;
    let mut pts = Vec::with_capacity(SEGS);
    for k in 0..SEGS {
        let a = (k as f64 / SEGS as f64) * 2.0 * PI;
        let (s, c) = a.sin_cos();
        pts.push((cx + rx * c, cy + ry * s));
    }
    pts
}

pub(super) fn flatten_kvg_path_to_polygons(path: &KvgPath) -> Vec<Vec<(f64, f64)>> {
    let mut polys: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut cur: Vec<(f64, f64)> = Vec::new();
    let mut cx = 0.0f64;
    let mut cy = 0.0f64;
    let d = &path.0;
    let mut i = 0usize;

    let flush = |cur: &mut Vec<(f64, f64)>, polys: &mut Vec<Vec<(f64, f64)>>| {
        if cur.len() >= 2 {
            let first = cur[0];
            let last = cur[cur.len() - 1];
            if (first.0 - last.0).abs() < 1e-6 && (first.1 - last.1).abs() < 1e-6 {
                cur.pop();
            }
        }
        if cur.len() >= 3 {
            polys.push(std::mem::take(cur));
        } else {
            cur.clear();
        }
    };

    while i < d.len() {
        match d[i] as i32 {
            0 => {
                if i + 2 >= d.len() {
                    break;
                }
                flush(&mut cur, &mut polys);
                cx = d[i + 1];
                cy = d[i + 2];
                cur.push((cx, cy));
                i += 3;
            }
            1 => {
                if i + 2 >= d.len() {
                    break;
                }
                cx = d[i + 1];
                cy = d[i + 2];
                cur.push((cx, cy));
                i += 3;
            }
            2 => {
                if i + 4 >= d.len() {
                    break;
                }
                let (qx, qy, x2, y2) = (d[i + 1], d[i + 2], d[i + 3], d[i + 4]);
                const STEPS: usize = 8;
                for k in 1..=STEPS {
                    let t = k as f64 / STEPS as f64;
                    let mt = 1.0 - t;
                    let px = mt * mt * cx + 2.0 * mt * t * qx + t * t * x2;
                    let py = mt * mt * cy + 2.0 * mt * t * qy + t * t * y2;
                    cur.push((px, py));
                }
                cx = x2;
                cy = y2;
                i += 5;
            }
            3 => {
                if i + 6 >= d.len() {
                    break;
                }
                let (x1, y1, x2, y2, x3, y3) =
                    (d[i + 1], d[i + 2], d[i + 3], d[i + 4], d[i + 5], d[i + 6]);
                const STEPS: usize = 10;
                for k in 1..=STEPS {
                    let t = k as f64 / STEPS as f64;
                    let mt = 1.0 - t;
                    let mt2 = mt * mt;
                    let t2 = t * t;
                    let px = mt2 * mt * cx + 3.0 * mt2 * t * x1 + 3.0 * mt * t2 * x2 + t2 * t * x3;
                    let py = mt2 * mt * cy + 3.0 * mt2 * t * y1 + 3.0 * mt * t2 * y2 + t2 * t * y3;
                    cur.push((px, py));
                }
                cx = x3;
                cy = y3;
                i += 7;
            }
            4 => {
                flush(&mut cur, &mut polys);
                i += 1;
            }
            _ => break,
        }
    }
    flush(&mut cur, &mut polys);
    polys
}

/// Pure-Rust 2D Sutherland-Hodgman polygon clipper against half-plane `a*x + b*y + c >= 0`.
pub(super) fn clip_polygon_half_plane(
    poly: &[(f64, f64)],
    a: f64,
    b: f64,
    c: f64,
) -> Vec<(f64, f64)> {
    if poly.len() < 3 {
        return Vec::new();
    }
    let eval = |p: (f64, f64)| a * p.0 + b * p.1 + c;
    let mut out = Vec::with_capacity(poly.len() + 2);
    let mut prev = poly[poly.len() - 1];
    let mut prev_d = eval(prev);
    let mut prev_in = prev_d >= -1e-9;

    for &curr in poly {
        let curr_d = eval(curr);
        let curr_in = curr_d >= -1e-9;

        if curr_in != prev_in {
            let denom = prev_d - curr_d;
            if denom.abs() > 1e-12 {
                let alpha = (prev_d / denom).clamp(0.0, 1.0);
                out.push((
                    prev.0 + (curr.0 - prev.0) * alpha,
                    prev.1 + (curr.1 - prev.1) * alpha,
                ));
            }
        }
        if curr_in {
            out.push(curr);
        }
        prev = curr;
        prev_d = curr_d;
        prev_in = curr_in;
    }

    let mut cleaned: Vec<(f64, f64)> = Vec::with_capacity(out.len());
    for pt in out {
        if let Some(&last) = cleaned.last()
            && (pt.0 - last.0).abs() < 1e-6
            && (pt.1 - last.1).abs() < 1e-6
        {
            continue;
        }
        cleaned.push(pt);
    }
    if cleaned.len() >= 2 {
        let first = cleaned[0];
        let last = cleaned[cleaned.len() - 1];
        if (first.0 - last.0).abs() < 1e-6 && (first.1 - last.1).abs() < 1e-6 {
            cleaned.pop();
        }
    }
    if cleaned.len() < 3 {
        Vec::new()
    } else {
        cleaned
    }
}

pub(super) fn polygons_bbox(polys: &[Vec<(f64, f64)>]) -> Option<(f64, f64, f64, f64)> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for poly in polys {
        for &(x, y) in poly {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    if min_x.is_finite() && min_y.is_finite() && max_x >= min_x && max_y >= min_y {
        Some((min_x, min_y, max_x, max_y))
    } else {
        None
    }
}
