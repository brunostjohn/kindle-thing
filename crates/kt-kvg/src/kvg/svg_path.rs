use super::KvgPath;
use std::f64::consts::PI;

// ============================================================================
// SVG Path `d="..."` Parser (M/L/H/V/Q/T/C/S/A/Z)
// ============================================================================

pub fn parse_svg_path_d(d: &str) -> KvgPath {
    let mut path = KvgPath(Vec::with_capacity(if d.is_empty() {
        0
    } else {
        (d.len() / 2).clamp(8, 65_536)
    }));
    let bytes = d.as_bytes();
    let mut i = 0usize;
    let mut cur_x = 0.0f64;
    let mut cur_y = 0.0f64;
    let mut start_x = 0.0f64;
    let mut start_y = 0.0f64;
    let mut last_ctrl: Option<(f64, f64)> = None;
    let mut last_cmd = b' ';

    let skip_sep = |idx: &mut usize| {
        while *idx < bytes.len() && (bytes[*idx].is_ascii_whitespace() || bytes[*idx] == b',') {
            *idx += 1;
        }
    };
    let read_num = |idx: &mut usize| -> Option<f64> {
        skip_sep(idx);
        if *idx >= bytes.len() {
            return None;
        }
        let s = *idx;
        if matches!(bytes[*idx], b'+' | b'-') {
            *idx += 1;
        }
        let mut seen_dot = false;
        let mut digits = false;
        while *idx < bytes.len() {
            match bytes[*idx] {
                b'0'..=b'9' => {
                    digits = true;
                    *idx += 1;
                }
                b'.' if !seen_dot => {
                    seen_dot = true;
                    *idx += 1;
                }
                b'e' | b'E' if digits => {
                    *idx += 1;
                    if *idx < bytes.len() && matches!(bytes[*idx], b'+' | b'-') {
                        *idx += 1;
                    }
                }
                _ => break,
            }
        }
        if !digits {
            *idx = s;
            return None;
        }
        d[s..*idx].parse::<f64>().ok().filter(|v| v.is_finite())
    };
    let read_flag = |idx: &mut usize| -> Option<bool> {
        skip_sep(idx);
        if *idx < bytes.len() && matches!(bytes[*idx], b'0' | b'1') {
            let v = bytes[*idx] == b'1';
            *idx += 1;
            Some(v)
        } else {
            None
        }
    };

    let mut cmd = b' ';
    while i < bytes.len() {
        skip_sep(&mut i);
        if i >= bytes.len() {
            break;
        }
        if bytes[i].is_ascii_alphabetic() {
            cmd = bytes[i];
            i += 1;
        } else if cmd == b' ' {
            break;
        }
        let rel = cmd.is_ascii_lowercase();
        let upper = cmd.to_ascii_uppercase();
        match upper {
            b'Z' => {
                path.close();
                cur_x = start_x;
                cur_y = start_y;
                last_ctrl = None;
                last_cmd = b'Z';
                cmd = b' ';
            }
            b'M' => {
                let (Some(mut x), Some(mut y)) = (read_num(&mut i), read_num(&mut i)) else {
                    break;
                };
                if rel {
                    x += cur_x;
                    y += cur_y;
                }
                path.move_to(x, y);
                cur_x = x;
                cur_y = y;
                start_x = x;
                start_y = y;
                last_ctrl = None;
                last_cmd = b'M';
                // Implicit subsequent coordinate pairs after M/m are L/l
                cmd = if rel { b'l' } else { b'L' };
            }
            b'L' => {
                let (Some(mut x), Some(mut y)) = (read_num(&mut i), read_num(&mut i)) else {
                    break;
                };
                if rel {
                    x += cur_x;
                    y += cur_y;
                }
                path.line_to(x, y);
                cur_x = x;
                cur_y = y;
                last_ctrl = None;
                last_cmd = b'L';
            }
            b'H' => {
                let Some(mut x) = read_num(&mut i) else {
                    break;
                };
                if rel {
                    x += cur_x;
                }
                path.line_to(x, cur_y);
                cur_x = x;
                last_ctrl = None;
                last_cmd = b'H';
            }
            b'V' => {
                let Some(mut y) = read_num(&mut i) else {
                    break;
                };
                if rel {
                    y += cur_y;
                }
                path.line_to(cur_x, y);
                cur_y = y;
                last_ctrl = None;
                last_cmd = b'V';
            }
            b'Q' => {
                let (Some(mut cx), Some(mut cy), Some(mut x), Some(mut y)) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                ) else {
                    break;
                };
                if rel {
                    cx += cur_x;
                    cy += cur_y;
                    x += cur_x;
                    y += cur_y;
                }
                path.quad_to(cx, cy, x, y);
                last_ctrl = Some((cx, cy));
                cur_x = x;
                cur_y = y;
                last_cmd = b'Q';
            }
            b'T' => {
                let (Some(mut x), Some(mut y)) = (read_num(&mut i), read_num(&mut i)) else {
                    break;
                };
                if rel {
                    x += cur_x;
                    y += cur_y;
                }
                let (cx, cy) = if matches!(last_cmd, b'Q' | b'T')
                    && let Some((lx, ly)) = last_ctrl
                {
                    (2.0 * cur_x - lx, 2.0 * cur_y - ly)
                } else {
                    (cur_x, cur_y)
                };
                path.quad_to(cx, cy, x, y);
                last_ctrl = Some((cx, cy));
                cur_x = x;
                cur_y = y;
                last_cmd = b'T';
            }
            b'C' => {
                let (
                    Some(mut x1),
                    Some(mut y1),
                    Some(mut x2),
                    Some(mut y2),
                    Some(mut x),
                    Some(mut y),
                ) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                )
                else {
                    break;
                };
                if rel {
                    x1 += cur_x;
                    y1 += cur_y;
                    x2 += cur_x;
                    y2 += cur_y;
                    x += cur_x;
                    y += cur_y;
                }
                path.cubic_to(x1, y1, x2, y2, x, y);
                last_ctrl = Some((x2, y2));
                cur_x = x;
                cur_y = y;
                last_cmd = b'C';
            }
            b'S' => {
                let (Some(mut x2), Some(mut y2), Some(mut x), Some(mut y)) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                ) else {
                    break;
                };
                if rel {
                    x2 += cur_x;
                    y2 += cur_y;
                    x += cur_x;
                    y += cur_y;
                }
                let (x1, y1) = if matches!(last_cmd, b'C' | b'S')
                    && let Some((lx, ly)) = last_ctrl
                {
                    (2.0 * cur_x - lx, 2.0 * cur_y - ly)
                } else {
                    (cur_x, cur_y)
                };
                path.cubic_to(x1, y1, x2, y2, x, y);
                last_ctrl = Some((x2, y2));
                cur_x = x;
                cur_y = y;
                last_cmd = b'S';
            }
            b'A' => {
                let (
                    Some(rx),
                    Some(ry),
                    Some(rot),
                    Some(large),
                    Some(sweep),
                    Some(mut x),
                    Some(mut y),
                ) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_flag(&mut i),
                    read_flag(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                )
                else {
                    break;
                };
                if rel {
                    x += cur_x;
                    y += cur_y;
                }
                append_arc_as_cubics(&mut path, cur_x, cur_y, rx, ry, rot, large, sweep, x, y);
                cur_x = x;
                cur_y = y;
                last_ctrl = None;
                last_cmd = b'A';
            }
            _ => break,
        }
    }
    path
}

#[allow(clippy::too_many_arguments)]
fn append_arc_as_cubics(
    path: &mut KvgPath,
    x1: f64,
    y1: f64,
    rx_in: f64,
    ry_in: f64,
    phi_deg: f64,
    large_arc: bool,
    sweep: bool,
    x2: f64,
    y2: f64,
) {
    let mut rx = rx_in.abs();
    let mut ry = ry_in.abs();
    if rx < 1e-6 || ry < 1e-6 || ((x1 - x2).abs() < 1e-6 && (y1 - y2).abs() < 1e-6) {
        path.line_to(x2, y2);
        return;
    }
    let phi = phi_deg.to_radians();
    let (sin_p, cos_p) = phi.sin_cos();
    let dx2 = (x1 - x2) * 0.5;
    let dy2 = (y1 - y2) * 0.5;
    let x1p = cos_p * dx2 + sin_p * dy2;
    let y1p = -sin_p * dx2 + cos_p * dy2;

    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }
    let num = (rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p).max(0.0);
    let den = (rx * rx * y1p * y1p + ry * ry * x1p * x1p).max(1e-12);
    let sign = if large_arc == sweep { -1.0 } else { 1.0 };
    let coef = sign * (num / den).sqrt();
    let cxp = coef * (rx * y1p / ry);
    let cyp = coef * (-ry * x1p / rx);
    let cx = cos_p * cxp - sin_p * cyp + (x1 + x2) * 0.5;
    let cy = sin_p * cxp + cos_p * cyp + (y1 + y2) * 0.5;

    let angle_between = |ux: f64, uy: f64, vx: f64, vy: f64| -> f64 {
        let dot = ux * vx + uy * vy;
        let len = ((ux * ux + uy * uy) * (vx * vx + vy * vy))
            .sqrt()
            .max(1e-12);
        let a = (dot / len).clamp(-1.0, 1.0).acos();
        if ux * vy - uy * vx < 0.0 { -a } else { a }
    };
    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;
    let theta1 = angle_between(1.0, 0.0, ux, uy);
    let mut dtheta = angle_between(ux, uy, vx, vy);
    if !sweep && dtheta > 0.0 {
        dtheta -= 2.0 * PI;
    } else if sweep && dtheta < 0.0 {
        dtheta += 2.0 * PI;
    }

    let segs = (dtheta.abs() / (PI * 0.5)).ceil().max(1.0) as usize;
    let delta = dtheta / segs as f64;
    let t = (4.0 / 3.0) * (delta * 0.25).tan();
    for k in 0..segs {
        let a1 = theta1 + k as f64 * delta;
        let a2 = a1 + delta;
        let (s1, c1) = a1.sin_cos();
        let (s2, c2) = a2.sin_cos();
        let map_pt = |px: f64, py: f64| -> (f64, f64) {
            (
                cx + cos_p * rx * px - sin_p * ry * py,
                cy + sin_p * rx * px + cos_p * ry * py,
            )
        };
        let (q1x, q1y) = map_pt(c1 - t * s1, s1 + t * c1);
        let (q2x, q2y) = map_pt(c2 + t * s2, s2 - t * c2);
        let (ex, ey) = map_pt(c2, s2);
        path.cubic_to(q1x, q1y, q2x, q2y, ex, ey);
    }
}

pub(super) fn build_rect_path(x: f64, y: f64, w: f64, h: f64, rx_in: f64, ry_in: f64) -> KvgPath {
    if w <= 0.0 || h <= 0.0 {
        return KvgPath::default();
    }
    let rx = rx_in.min(w * 0.5).max(0.0);
    let ry = ry_in.min(h * 0.5).max(0.0);
    if rx < 1e-4 && ry < 1e-4 {
        let mut p = KvgPath(Vec::with_capacity(13));
        p.move_to(x, y);
        p.line_to(x + w, y);
        p.line_to(x + w, y + h);
        p.line_to(x, y + h);
        p.close();
        return p;
    }
    let mut p = KvgPath(Vec::with_capacity(44));
    let kx = rx * 0.552_284_749_8;
    let ky = ry * 0.552_284_749_8;
    p.move_to(x + rx, y);
    p.line_to(x + w - rx, y);
    p.cubic_to(x + w - rx + kx, y, x + w, y + ry - ky, x + w, y + ry);
    p.line_to(x + w, y + h - ry);
    p.cubic_to(
        x + w,
        y + h - ry + ky,
        x + w - rx + kx,
        y + h,
        x + w - rx,
        y + h,
    );
    p.line_to(x + rx, y + h);
    p.cubic_to(x + rx - kx, y + h, x, y + h - ry + ky, x, y + h - ry);
    p.line_to(x, y + ry);
    p.cubic_to(x, y + ry - ky, x + rx - kx, y, x + rx, y);
    p.close();
    p
}

pub(super) fn build_ellipse_path(cx: f64, cy: f64, rx: f64, ry: f64) -> KvgPath {
    if rx <= 0.0 || ry <= 0.0 {
        return KvgPath::default();
    }
    let mut p = KvgPath(Vec::with_capacity(32));
    let kx = rx * 0.552_284_749_8;
    let ky = ry * 0.552_284_749_8;
    p.move_to(cx + rx, cy);
    p.cubic_to(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry);
    p.cubic_to(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy);
    p.cubic_to(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry);
    p.cubic_to(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy);
    p.close();
    p
}
