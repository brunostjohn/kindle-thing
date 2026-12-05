use crate::engine::ion::{IonValue, SID_NAME};
use markup5ever_rcdom::{Handle, NodeData};
use std::f64::consts::PI;

// Amazon KFX KVG path command opcodes verified from Kindle Previewer 3.107.0 output:
// 0 = moveTo(x, y)
// 1 = lineTo(x, y)
// 2 = quadTo(cx, cy, x, y)
// 3 = cubicTo(cx1, cy1, cx2, cy2, x, y)
// 4 = closePath()

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KvgPath(pub Vec<f64>);

impl KvgPath {
    pub fn move_to(&mut self, x: f64, y: f64) {
        self.0.extend_from_slice(&[0.0, x, y]);
    }

    pub fn line_to(&mut self, x: f64, y: f64) {
        self.0.extend_from_slice(&[1.0, x, y]);
    }

    pub fn quad_to(&mut self, cx: f64, cy: f64, x: f64, y: f64) {
        self.0.extend_from_slice(&[2.0, cx, cy, x, y]);
    }

    pub fn cubic_to(&mut self, cx1: f64, cy1: f64, cx2: f64, cy2: f64, x: f64, y: f64) {
        self.0.extend_from_slice(&[3.0, cx1, cy1, cx2, cy2, x, y]);
    }

    pub fn close(&mut self) {
        self.0.push(4.0);
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct KvgShape {
    pub path_index: usize,
    pub transform: [f64; 6],
    pub fill_color: Option<u32>,
    pub fill_opacity: Option<f64>,
    pub fill_rule_evenodd: bool,
    pub stroke_color: Option<u32>,
    pub stroke_width: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KvgDrawing {
    pub view_width: f64,
    pub view_height: f64,
    pub width_em: f64,
    pub height_em: f64,
    pub is_text_glyphs: bool,
    pub alt_text: String,
    pub shapes: Vec<KvgShape>,
}

#[derive(Clone, Debug, Default)]
pub struct PathBundleBuilder {
    pub paths: Vec<KvgPath>,
}

impl PathBundleBuilder {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    pub fn push_path(&mut self, path: KvgPath) -> usize {
        let idx = self.paths.len();
        self.paths.push(path);
        idx
    }

    /// Encode `$692 path_bundle` Ion struct: `{ $4(name): bundle_sid, $693(path_list): [[...], ...] }`.
    pub fn to_ion(&self, bundle_sid: u32) -> IonValue {
        let path_list = self
            .paths
            .iter()
            .map(|p| IonValue::List(p.0.iter().map(|&v| IonValue::dec_from_f64(v)).collect()))
            .collect();
        IonValue::Struct(vec![
            (SID_NAME, IonValue::Symbol(bundle_sid)),
            (693, IonValue::List(path_list)),
        ])
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MathMlBlock {
    pub raw_mathml: String,
    pub readable_alt: String,
    pub display_block: bool,
    pub kvg_preview: KvgDrawing,
}

// ============================================================================
// Affine Transform Math (2x3 SVG / KVG Matrix [a, b, c, d, e, f])
// ============================================================================

const IDENTITY: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

fn mul_matrix(m1: [f64; 6], m2: [f64; 6]) -> [f64; 6] {
    [
        m1[0] * m2[0] + m1[2] * m2[1],
        m1[1] * m2[0] + m1[3] * m2[1],
        m1[0] * m2[2] + m1[2] * m2[3],
        m1[1] * m2[2] + m1[3] * m2[3],
        m1[0] * m2[4] + m1[2] * m2[5] + m1[4],
        m1[1] * m2[4] + m1[3] * m2[5] + m1[5],
    ]
}

fn parse_svg_transform(raw: &str) -> [f64; 6] {
    let mut mat = IDENTITY;
    let mut rest = raw.trim();
    while let Some(open) = rest.find('(') {
        let name = rest[..open]
            .trim()
            .trim_start_matches(',')
            .trim()
            .to_ascii_lowercase();
        let after = &rest[open + 1..];
        let Some(close) = after.find(')') else {
            break;
        };
        let nums = parse_number_list(&after[..close]);
        let step = match name.as_str() {
            "translate" if !nums.is_empty() => {
                let tx = nums[0];
                let ty = nums.get(1).copied().unwrap_or(0.0);
                [1.0, 0.0, 0.0, 1.0, tx, ty]
            }
            "scale" if !nums.is_empty() => {
                let sx = nums[0];
                let sy = nums.get(1).copied().unwrap_or(sx);
                [sx, 0.0, 0.0, sy, 0.0, 0.0]
            }
            "rotate" if !nums.is_empty() => {
                let rad = nums[0].to_radians();
                let (s, c) = rad.sin_cos();
                if nums.len() >= 3 {
                    let (cx, cy) = (nums[1], nums[2]);
                    let t1 = [1.0, 0.0, 0.0, 1.0, cx, cy];
                    let r = [c, s, -s, c, 0.0, 0.0];
                    let t2 = [1.0, 0.0, 0.0, 1.0, -cx, -cy];
                    mul_matrix(mul_matrix(t1, r), t2)
                } else {
                    [c, s, -s, c, 0.0, 0.0]
                }
            }
            "skewx" if !nums.is_empty() => [1.0, 0.0, nums[0].to_radians().tan(), 1.0, 0.0, 0.0],
            "skewy" if !nums.is_empty() => [1.0, nums[0].to_radians().tan(), 0.0, 1.0, 0.0, 0.0],
            "matrix" if nums.len() >= 6 => [nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]],
            _ => IDENTITY,
        };
        mat = mul_matrix(mat, step);
        rest = &after[close + 1..];
    }
    mat
}

fn parse_number_list(s: &str) -> Vec<f64> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        if matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        let mut seen_dot = false;
        while i < bytes.len() {
            match bytes[i] {
                b'0'..=b'9' => i += 1,
                b'.' if !seen_dot => {
                    seen_dot = true;
                    i += 1;
                }
                b'e' | b'E' => {
                    i += 1;
                    if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
                        i += 1;
                    }
                }
                _ => break,
            }
        }
        if i == start {
            i += 1;
            continue;
        }
        if let Ok(v) = s[start..i].parse::<f64>()
            && v.is_finite()
        {
            out.push(v);
        }
    }
    out
}

// ============================================================================
// CSS / SVG Paint Color Parser -> ARGB u32 (0xAARRGGBB)
// ============================================================================

pub fn parse_svg_color(raw: &str) -> Option<Option<u32>> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    if s == "none" || s == "transparent" {
        return Some(None);
    }
    if s == "currentcolor" {
        return Some(Some(0xFF00_0000));
    }
    if let Some(hex) = s.strip_prefix('#') {
        let argb = match hex.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                0xFF00_0000 | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
            }
            6 => {
                let rgb = u32::from_str_radix(hex, 16).ok()?;
                0xFF00_0000 | rgb
            }
            8 => {
                let rgba = u32::from_str_radix(hex, 16).ok()?;
                let a = rgba & 0xFF;
                (a << 24) | (rgba >> 8)
            }
            _ => return None,
        };
        return Some(Some(argb));
    }
    if let Some(inner) = s
        .strip_prefix("rgba(")
        .or_else(|| s.strip_prefix("rgb("))
        .and_then(|x| x.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner
            .split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() >= 3 {
            let parse_ch = |p: &str| -> Option<u8> {
                if let Some(pct) = p.strip_suffix('%') {
                    let v = pct.parse::<f64>().ok()?;
                    Some((v.clamp(0.0, 100.0) * 2.55).round() as u8)
                } else {
                    Some(p.parse::<f64>().ok()?.clamp(0.0, 255.0).round() as u8)
                }
            };
            let r = parse_ch(parts[0])?;
            let g = parse_ch(parts[1])?;
            let b = parse_ch(parts[2])?;
            let a = if let Some(ap) = parts.get(3) {
                if let Some(pct) = ap.strip_suffix('%') {
                    (pct.parse::<f64>().ok()?.clamp(0.0, 100.0) * 2.55).round() as u8
                } else {
                    (ap.parse::<f64>().ok()?.clamp(0.0, 1.0) * 255.0).round() as u8
                }
            } else {
                255
            };
            return Some(Some(
                ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32),
            ));
        }
    }
    let named = match s.as_str() {
        "black" => 0xFF00_0000,
        "white" => 0xFFFF_FFFF,
        "red" => 0xFFFF_0000,
        "green" => 0xFF00_8000,
        "lime" => 0xFF00_FF00,
        "blue" => 0xFF00_00FF,
        "yellow" => 0xFFFF_FF00,
        "cyan" | "aqua" => 0xFF00_FFFF,
        "magenta" | "fuchsia" => 0xFFFF_00FF,
        "gray" | "grey" => 0xFF80_8080,
        "silver" => 0xFFC0_C0C0,
        "maroon" => 0xFF80_0000,
        "olive" => 0xFF80_8000,
        "purple" => 0xFF80_0080,
        "teal" => 0xFF00_8080,
        "navy" => 0xFF00_0080,
        "orange" => 0xFFFF_A500,
        "crimson" => 0xFFDC_143C,
        "gold" => 0xFFFF_D700,
        "indigo" => 0xFF4B_0082,
        "coral" => 0xFFFF_7F50,
        "steelblue" => 0xFF46_82B4,
        "slategray" | "slategrey" => 0xFF70_8090,
        "darkgray" | "darkgrey" => 0xFFA9_A9A9,
        "lightgray" | "lightgrey" => 0xFFD3_D3D3,
        "brown" => 0xFFA5_2A2A,
        "pink" => 0xFFFF_C0CB,
        "darkred" => 0xFF8B_0000,
        "darkblue" => 0xFF00_008B,
        "darkgreen" => 0xFF00_6400,
        _ => return None,
    };
    Some(Some(named))
}

// ============================================================================
// SVG Path `d="..."` Parser (M/L/H/V/Q/T/C/S/A/Z)
// ============================================================================

pub fn parse_svg_path_d(d: &str) -> KvgPath {
    let mut path = KvgPath::default();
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

fn build_rect_path(x: f64, y: f64, w: f64, h: f64, rx_in: f64, ry_in: f64) -> KvgPath {
    let mut p = KvgPath::default();
    if w <= 0.0 || h <= 0.0 {
        return p;
    }
    let rx = rx_in.min(w * 0.5).max(0.0);
    let ry = ry_in.min(h * 0.5).max(0.0);
    if rx < 1e-4 && ry < 1e-4 {
        p.move_to(x, y);
        p.line_to(x + w, y);
        p.line_to(x + w, y + h);
        p.line_to(x, y + h);
        p.close();
        return p;
    }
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

fn build_ellipse_path(cx: f64, cy: f64, rx: f64, ry: f64) -> KvgPath {
    let mut p = KvgPath::default();
    if rx <= 0.0 || ry <= 0.0 {
        return p;
    }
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

// ============================================================================
// SVG DOM & XML Compiler -> KvgDrawing
// ============================================================================

#[derive(Clone, Copy)]
struct SvgPaintState {
    transform: [f64; 6],
    fill: Option<u32>,
    fill_opacity: f64,
    fill_evenodd: bool,
    stroke: Option<u32>,
    stroke_width: f64,
    opacity: f64,
}

impl Default for SvgPaintState {
    fn default() -> Self {
        Self {
            transform: IDENTITY,
            fill: Some(0xFF00_0000),
            fill_opacity: 1.0,
            fill_evenodd: false,
            stroke: None,
            stroke_width: 1.0,
            opacity: 1.0,
        }
    }
}

fn apply_paint_attr(state: &mut SvgPaintState, key: &str, val: &str) {
    match key {
        "transform" => state.transform = mul_matrix(state.transform, parse_svg_transform(val)),
        "fill" => {
            if let Some(c) = parse_svg_color(val) {
                state.fill = c;
            }
        }
        "stroke" => {
            if let Some(c) = parse_svg_color(val) {
                state.stroke = c;
            }
        }
        "stroke-width" => {
            let trimmed = val.trim().trim_end_matches("px");
            if let Ok(w) = trimmed.parse::<f64>()
                && w >= 0.0
            {
                state.stroke_width = w;
            }
        }
        "opacity" => {
            if let Ok(o) = val.trim().parse::<f64>() {
                state.opacity = (state.opacity * o.clamp(0.0, 1.0)).clamp(0.0, 1.0);
            }
        }
        "fill-opacity" => {
            if let Ok(o) = val.trim().parse::<f64>() {
                state.fill_opacity = o.clamp(0.0, 1.0);
            }
        }
        "fill-rule" => {
            state.fill_evenodd = val.trim().eq_ignore_ascii_case("evenodd");
        }
        "style" => {
            for item in val.split(';') {
                if let Some((k, v)) = item.split_once(':') {
                    apply_paint_attr(state, &k.trim().to_ascii_lowercase(), v.trim());
                }
            }
        }
        _ => {}
    }
}

fn parse_svg_len(val: &str) -> Option<f64> {
    let s = val.trim();
    let num_str = s
        .strip_suffix("px")
        .or_else(|| s.strip_suffix("pt"))
        .or_else(|| s.strip_suffix("em"))
        .unwrap_or(s);
    let v = num_str.trim().parse::<f64>().ok()?;
    if s.ends_with("pt") {
        Some(v * 1.3333)
    } else if s.ends_with("em") {
        Some(v * 16.0)
    } else {
        Some(v)
    }
}

fn dom_attr(node: &Handle, name: &str) -> Option<String> {
    if let NodeData::Element { attrs, .. } = &node.data {
        for a in attrs.borrow().iter() {
            if a.name.local.as_ref().eq_ignore_ascii_case(name) {
                return Some(a.value.to_string());
            }
        }
    }
    None
}

fn dom_tag(node: &Handle) -> Option<String> {
    if let NodeData::Element { name, .. } = &node.data {
        Some(name.local.as_ref().to_ascii_lowercase())
    } else {
        None
    }
}

fn dom_plain_text(node: &Handle, out: &mut String) {
    match &node.data {
        NodeData::Text { contents } => out.push_str(&contents.borrow()),
        NodeData::Element { .. } | NodeData::Document => {
            for ch in node.children.borrow().iter() {
                dom_plain_text(ch, out);
            }
        }
        _ => {}
    }
}

/// Compile an inline HTML5/EPUB `<svg>` DOM element directly into a native KFX KVG drawing.
pub fn compile_svg_dom(svg_node: &Handle, bundle: &mut PathBundleBuilder) -> Option<KvgDrawing> {
    let (mut vb_x, mut vb_y, mut vb_w, mut vb_h) = (0.0, 0.0, 0.0, 0.0);
    if let Some(vb) = dom_attr(svg_node, "viewBox") {
        let nums = parse_number_list(&vb);
        if nums.len() >= 4 && nums[2] > 0.0 && nums[3] > 0.0 {
            vb_x = nums[0];
            vb_y = nums[1];
            vb_w = nums[2];
            vb_h = nums[3];
        }
    }
    let attr_w = dom_attr(svg_node, "width").and_then(|s| parse_svg_len(&s));
    let attr_h = dom_attr(svg_node, "height").and_then(|s| parse_svg_len(&s));
    if vb_w <= 0.0 {
        vb_w = attr_w.unwrap_or(200.0);
    }
    if vb_h <= 0.0 {
        vb_h = attr_h.unwrap_or(120.0);
    }
    let disp_w = attr_w.unwrap_or(vb_w).max(8.0);
    let disp_h = attr_h.unwrap_or(vb_h).max(8.0);

    let mut alt_text = dom_attr(svg_node, "aria-label").unwrap_or_default();
    let mut base_state = SvgPaintState::default();
    if vb_x.abs() > 1e-6 || vb_y.abs() > 1e-6 {
        base_state.transform = [1.0, 0.0, 0.0, 1.0, -vb_x, -vb_y];
    }
    let mut shapes = Vec::new();
    walk_svg_dom(svg_node, base_state, bundle, &mut shapes, &mut alt_text);
    if shapes.is_empty() {
        return None;
    }
    Some(KvgDrawing {
        view_width: vb_w,
        view_height: vb_h,
        width_em: (disp_w / 16.0).clamp(0.5, 40.0),
        height_em: (disp_h / 16.0).clamp(0.5, 40.0),
        is_text_glyphs: false,
        alt_text: alt_text.trim().to_owned(),
        shapes,
    })
}

fn walk_svg_dom(
    node: &Handle,
    parent: SvgPaintState,
    bundle: &mut PathBundleBuilder,
    shapes: &mut Vec<KvgShape>,
    alt_text: &mut String,
) {
    let Some(tag) = dom_tag(node) else {
        return;
    };
    if matches!(
        tag.as_str(),
        "defs" | "clippath" | "mask" | "style" | "metadata"
    ) {
        return;
    }
    if matches!(tag.as_str(), "title" | "desc") {
        if alt_text.is_empty() {
            dom_plain_text(node, alt_text);
        }
        return;
    }
    let mut st = parent;
    if let NodeData::Element { attrs, .. } = &node.data {
        for a in attrs.borrow().iter() {
            apply_paint_attr(
                &mut st,
                &a.name.local.as_ref().to_ascii_lowercase(),
                &a.value,
            );
        }
    }

    let maybe_path = match tag.as_str() {
        "path" => dom_attr(node, "d").map(|d| parse_svg_path_d(&d)),
        "rect" => {
            let x = dom_attr(node, "x")
                .and_then(|s| parse_svg_len(&s))
                .unwrap_or(0.0);
            let y = dom_attr(node, "y")
                .and_then(|s| parse_svg_len(&s))
                .unwrap_or(0.0);
            let w = dom_attr(node, "width")
                .and_then(|s| parse_svg_len(&s))
                .unwrap_or(0.0);
            let h = dom_attr(node, "height")
                .and_then(|s| parse_svg_len(&s))
                .unwrap_or(0.0);
            let rx = dom_attr(node, "rx").and_then(|s| parse_svg_len(&s));
            let ry = dom_attr(node, "ry").and_then(|s| parse_svg_len(&s));
            Some(build_rect_path(
                x,
                y,
                w,
                h,
                rx.or(ry).unwrap_or(0.0),
                ry.or(rx).unwrap_or(0.0),
            ))
        }
        "circle" => {
            let cx = dom_attr(node, "cx")
                .and_then(|s| parse_svg_len(&s))
                .unwrap_or(0.0);
            let cy = dom_attr(node, "cy")
                .and_then(|s| parse_svg_len(&s))
                .unwrap_or(0.0);
            let r = dom_attr(node, "r")
                .and_then(|s| parse_svg_len(&s))
                .unwrap_or(0.0);
            Some(build_ellipse_path(cx, cy, r, r))
        }
        "ellipse" => {
            let cx = dom_attr(node, "cx")
                .and_then(|s| parse_svg_len(&s))
                .unwrap_or(0.0);
            let cy = dom_attr(node, "cy")
                .and_then(|s| parse_svg_len(&s))
                .unwrap_or(0.0);
            let rx = dom_attr(node, "rx")
                .and_then(|s| parse_svg_len(&s))
                .unwrap_or(0.0);
            let ry = dom_attr(node, "ry")
                .and_then(|s| parse_svg_len(&s))
                .unwrap_or(0.0);
            Some(build_ellipse_path(cx, cy, rx, ry))
        }
        "line" => {
            let x1 = dom_attr(node, "x1")
                .and_then(|s| parse_svg_len(&s))
                .unwrap_or(0.0);
            let y1 = dom_attr(node, "y1")
                .and_then(|s| parse_svg_len(&s))
                .unwrap_or(0.0);
            let x2 = dom_attr(node, "x2")
                .and_then(|s| parse_svg_len(&s))
                .unwrap_or(0.0);
            let y2 = dom_attr(node, "y2")
                .and_then(|s| parse_svg_len(&s))
                .unwrap_or(0.0);
            let mut p = KvgPath::default();
            p.move_to(x1, y1);
            p.line_to(x2, y2);
            Some(p)
        }
        "polyline" | "polygon" => {
            let pts = dom_attr(node, "points")
                .map(|s| parse_number_list(&s))
                .unwrap_or_default();
            let mut p = KvgPath::default();
            let (pairs, _) = pts.as_chunks::<2>();
            if let Some((first, rest)) = pairs.split_first() {
                p.move_to(first[0], first[1]);
                for pair in rest {
                    p.line_to(pair[0], pair[1]);
                }
                if tag == "polygon" {
                    p.close();
                }
            }
            Some(p)
        }
        _ => None,
    };

    if let Some(path) = maybe_path
        && !path.is_empty()
    {
        let idx = bundle.push_path(path);
        let eff_opacity = (st.opacity * st.fill_opacity).clamp(0.0, 1.0);
        let has_stroke = st.stroke.is_some() && st.stroke_width > 0.0;
        let is_open_line = tag == "line";
        shapes.push(KvgShape {
            path_index: idx,
            transform: st.transform,
            fill_color: if is_open_line { None } else { st.fill },
            fill_opacity: (eff_opacity < 0.999).then_some(eff_opacity),
            fill_rule_evenodd: st.fill_evenodd,
            stroke_color: st.stroke,
            stroke_width: if has_stroke { st.stroke_width } else { 0.0 },
        });
        return;
    }

    for child in node.children.borrow().iter() {
        walk_svg_dom(child, st, bundle, shapes, alt_text);
    }
}

/// Compile standalone SVG XML text into a native KFX KVG drawing.
#[cfg(test)]
pub fn compile_svg_xml(svg_xml: &str, bundle: &mut PathBundleBuilder) -> Option<KvgDrawing> {
    use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
    use markup5ever_rcdom::RcDom;
    let dom = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut std::io::Cursor::new(svg_xml.as_bytes()))
        .ok()?;
    fn find_svg(node: &Handle) -> Option<Handle> {
        if dom_tag(node).as_deref() == Some("svg") {
            return Some(node.clone());
        }
        for ch in node.children.borrow().iter() {
            if let Some(f) = find_svg(ch) {
                return Some(f);
            }
        }
        None
    }
    let svg = find_svg(&dom.document)?;
    compile_svg_dom(&svg, bundle)
}

/// Serialize a `KvgDrawing` as an Amazon KFX `$272 kvg` Ion struct matching Kindle Previewer 3.107.0.
pub fn kvg_drawing_to_ion(
    eid: i64,
    drawing: &KvgDrawing,
    bundle_sid: u32,
    style_sid: Option<u32>,
) -> IonValue {
    let shape_list: Vec<IonValue> = drawing
        .shapes
        .iter()
        .map(|sh| {
            let mut fields = vec![
                (
                    249,
                    IonValue::Struct(vec![
                        (403, IonValue::Int(sh.path_index as i128)),
                        (SID_NAME, IonValue::Symbol(bundle_sid)),
                    ]),
                ),
                (
                    98,
                    IonValue::List(
                        sh.transform
                            .iter()
                            .map(|&v| IonValue::dec_from_f64(v))
                            .collect(),
                    ),
                ),
                (76, IonValue::dec_from_f64(sh.stroke_width)),
                (159, IonValue::Symbol(273)), // shape
            ];
            if let Some(fill) = sh.fill_color {
                fields.push((70, IonValue::Int(fill as i128)));
            }
            if let Some(op) = sh.fill_opacity {
                fields.push((72, IonValue::dec_from_f64(op)));
            }
            if sh.fill_rule_evenodd {
                fields.push((74, IonValue::Int(1)));
            }
            if let Some(stroke) = sh.stroke_color {
                fields.push((75, IonValue::Int(stroke as i128)));
            }
            IonValue::Struct(fields)
        })
        .collect();

    let mut fields = vec![
        (155, IonValue::Int(eid as i128)),
        (
            66,
            IonValue::Int(drawing.view_width.round().max(1.0) as i128),
        ),
        (
            67,
            IonValue::Int(drawing.view_height.round().max(1.0) as i128),
        ),
        (
            56,
            IonValue::Struct(vec![
                (307, IonValue::dec_from_f64(drawing.width_em)),
                (306, IonValue::Symbol(308)), // em
            ]),
        ),
        (
            57,
            IonValue::Struct(vec![
                (307, IonValue::dec_from_f64(drawing.height_em)),
                (306, IonValue::Symbol(308)), // em
            ]),
        ),
        (250, IonValue::List(shape_list)),
        (
            686,
            IonValue::Symbol(if drawing.is_text_glyphs { 269 } else { 271 }),
        ),
        (159, IonValue::Symbol(272)), // kvg
    ];
    if let Some(st) = style_sid {
        fields.push((157, IonValue::Symbol(st)));
    }
    if !drawing.alt_text.is_empty() {
        fields.push((584, IonValue::String(drawing.alt_text.clone())));
    }
    if !drawing.is_text_glyphs && drawing.width_em >= 3.0 {
        fields.push((684, IonValue::Symbol(441))); // pan_zoom_viewer: enabled
    }
    IonValue::Struct(fields)
}

// ============================================================================
// Native MathML (<math>) Compiler -> $688 math / $689 mathsegment / $690 mathml
// ============================================================================

fn serialize_xml_subtree(node: &Handle, out: &mut String) {
    match &node.data {
        NodeData::Text { contents } => {
            for ch in contents.borrow().chars() {
                match ch {
                    '&' => out.push_str("&amp;"),
                    '<' => out.push_str("&lt;"),
                    '>' => out.push_str("&gt;"),
                    c => out.push(c),
                }
            }
        }
        NodeData::Element { name, attrs, .. } => {
            let tag = name.local.as_ref();
            out.push('<');
            out.push_str(tag);
            for a in attrs.borrow().iter() {
                out.push(' ');
                out.push_str(a.name.local.as_ref());
                out.push_str("=\"");
                for ch in a.value.chars() {
                    match ch {
                        '&' => out.push_str("&amp;"),
                        '"' => out.push_str("&quot;"),
                        '<' => out.push_str("&lt;"),
                        c => out.push(c),
                    }
                }
                out.push('"');
            }
            out.push('>');
            for ch in node.children.borrow().iter() {
                serialize_xml_subtree(ch, out);
            }
            out.push_str("</");
            out.push_str(tag);
            out.push('>');
        }
        _ => {}
    }
}

fn to_superscript_str(s: &str) -> Option<String> {
    let mut out = String::new();
    for ch in s.chars() {
        let mapped = match ch {
            '0' => '⁰',
            '1' => '¹',
            '2' => '²',
            '3' => '³',
            '4' => '⁴',
            '5' => '⁵',
            '6' => '⁶',
            '7' => '⁷',
            '8' => '⁸',
            '9' => '⁹',
            '+' => '⁺',
            '-' | '−' => '⁻',
            '=' => '⁼',
            '(' => '⁽',
            ')' => '⁾',
            'n' => 'ⁿ',
            'i' => 'ⁱ',
            _ => return None,
        };
        out.push(mapped);
    }
    Some(out)
}

fn mathml_to_readable(node: &Handle) -> String {
    let Some(tag) = dom_tag(node) else {
        if let NodeData::Text { contents } = &node.data {
            return contents.borrow().trim().to_owned();
        }
        return String::new();
    };
    let elem_children: Vec<Handle> = node
        .children
        .borrow()
        .iter()
        .filter(|c| dom_tag(c).is_some())
        .cloned()
        .collect();
    match tag.as_str() {
        "mi" | "mn" | "mo" | "mtext" | "ms" => {
            let mut s = String::new();
            dom_plain_text(node, &mut s);
            s.trim().to_owned()
        }
        "mfrac" if elem_children.len() >= 2 => {
            let num = mathml_to_readable(&elem_children[0]);
            let den = mathml_to_readable(&elem_children[1]);
            format!("({num})/({den})")
        }
        "msup" if elem_children.len() >= 2 => {
            let base = mathml_to_readable(&elem_children[0]);
            let exp = mathml_to_readable(&elem_children[1]);
            if let Some(sup) = to_superscript_str(&exp) {
                format!("{base}{sup}")
            } else {
                format!("{base}^({exp})")
            }
        }
        "msub" if elem_children.len() >= 2 => {
            let base = mathml_to_readable(&elem_children[0]);
            let sub = mathml_to_readable(&elem_children[1]);
            format!("{base}_{sub}")
        }
        "msubsup" if elem_children.len() >= 3 => {
            let base = mathml_to_readable(&elem_children[0]);
            let sub = mathml_to_readable(&elem_children[1]);
            let sup = mathml_to_readable(&elem_children[2]);
            format!("{base}_{sub}^{sup}")
        }
        "msqrt" => {
            let inner: String = elem_children.iter().map(mathml_to_readable).collect();
            format!("√({inner})")
        }
        "mroot" if elem_children.len() >= 2 => {
            let base = mathml_to_readable(&elem_children[0]);
            let idx = mathml_to_readable(&elem_children[1]);
            format!("{idx}√({base})")
        }
        "mspace" => " ".into(),
        _ => {
            let mut parts = Vec::new();
            for ch in &elem_children {
                let p = mathml_to_readable(ch);
                if !p.is_empty() {
                    parts.push(p);
                }
            }
            if parts.is_empty() {
                let mut s = String::new();
                dom_plain_text(node, &mut s);
                s.split_whitespace().collect::<Vec<_>>().join(" ")
            } else {
                parts.join(" ")
            }
        }
    }
}

/// Build a crisp geometric vector KVG glyph strip for MathML formulas so every `$688 math`
/// container has valid, scalable KVG strokes alongside its `$690 mathml` and `$584 alt_text`.
fn build_math_kvg_preview(readable: &str, bundle: &mut PathBundleBuilder) -> KvgDrawing {
    let mut shapes = Vec::new();
    let mut cursor_x = 4.0f64;
    let glyph_h = 18.0f64;
    let baseline_y = 22.0f64;

    for ch in readable.chars().take(64) {
        if ch.is_whitespace() {
            cursor_x += 7.0;
            continue;
        }
        let mut p = KvgPath::default();
        let adv = match ch {
            '+' => {
                p.move_to(cursor_x + 1.0, baseline_y - 7.0);
                p.line_to(cursor_x + 11.0, baseline_y - 7.0);
                p.move_to(cursor_x + 6.0, baseline_y - 12.0);
                p.line_to(cursor_x + 6.0, baseline_y - 2.0);
                14.0
            }
            '-' | '−' => {
                p.move_to(cursor_x + 1.0, baseline_y - 7.0);
                p.line_to(cursor_x + 11.0, baseline_y - 7.0);
                14.0
            }
            '=' => {
                p.move_to(cursor_x + 1.0, baseline_y - 9.0);
                p.line_to(cursor_x + 11.0, baseline_y - 9.0);
                p.move_to(cursor_x + 1.0, baseline_y - 5.0);
                p.line_to(cursor_x + 11.0, baseline_y - 5.0);
                14.0
            }
            '/' => {
                p.move_to(cursor_x + 1.0, baseline_y);
                p.line_to(cursor_x + 9.0, baseline_y - glyph_h);
                12.0
            }
            '√' => {
                p.move_to(cursor_x, baseline_y - 6.0);
                p.line_to(cursor_x + 3.0, baseline_y);
                p.line_to(cursor_x + 7.0, baseline_y - glyph_h);
                p.line_to(cursor_x + 16.0, baseline_y - glyph_h);
                16.0
            }
            '(' => {
                p.move_to(cursor_x + 6.0, baseline_y - glyph_h);
                p.quad_to(
                    cursor_x,
                    baseline_y - glyph_h * 0.5,
                    cursor_x + 6.0,
                    baseline_y,
                );
                9.0
            }
            ')' => {
                p.move_to(cursor_x + 2.0, baseline_y - glyph_h);
                p.quad_to(
                    cursor_x + 8.0,
                    baseline_y - glyph_h * 0.5,
                    cursor_x + 2.0,
                    baseline_y,
                );
                9.0
            }
            _ => {
                // Clean minimalist typographic stroke glyph bounding bar
                p.move_to(cursor_x + 1.5, baseline_y - 13.0);
                p.line_to(cursor_x + 8.5, baseline_y - 13.0);
                p.line_to(cursor_x + 8.5, baseline_y - 1.0);
                p.line_to(cursor_x + 1.5, baseline_y - 1.0);
                p.close();
                11.0
            }
        };
        let idx = bundle.push_path(p);
        shapes.push(KvgShape {
            path_index: idx,
            transform: IDENTITY,
            fill_color: None,
            fill_opacity: None,
            fill_rule_evenodd: false,
            stroke_color: Some(0xFF00_0000),
            stroke_width: 1.4,
        });
        cursor_x += adv;
    }

    let total_w = (cursor_x + 4.0).max(24.0);
    let total_h = 28.0;
    KvgDrawing {
        view_width: total_w,
        view_height: total_h,
        width_em: (total_w / 16.0).clamp(1.0, 28.0),
        height_em: (total_h / 16.0).clamp(1.2, 6.0),
        is_text_glyphs: true,
        alt_text: readable.to_owned(),
        shapes,
    }
}

pub fn compile_mathml_dom(
    math_node: &Handle,
    bundle: &mut PathBundleBuilder,
) -> Option<MathMlBlock> {
    let mut raw_mathml = String::new();
    serialize_xml_subtree(math_node, &mut raw_mathml);
    let readable_alt = mathml_to_readable(math_node);
    if readable_alt.is_empty() && raw_mathml.is_empty() {
        return None;
    }
    let display_block =
        dom_attr(math_node, "display").is_some_and(|d| d.trim().eq_ignore_ascii_case("block"));
    let kvg_preview = build_math_kvg_preview(&readable_alt, bundle);
    Some(MathMlBlock {
        raw_mathml,
        readable_alt,
        display_block,
        kvg_preview,
    })
}

#[cfg(test)]
pub fn compile_mathml_xml(math_xml: &str, bundle: &mut PathBundleBuilder) -> Option<MathMlBlock> {
    use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
    use markup5ever_rcdom::RcDom;
    let dom = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut std::io::Cursor::new(math_xml.as_bytes()))
        .ok()?;
    fn find_math(node: &Handle) -> Option<Handle> {
        if dom_tag(node).as_deref() == Some("math") {
            return Some(node.clone());
        }
        for ch in node.children.borrow().iter() {
            if let Some(f) = find_math(ch) {
                return Some(f);
            }
        }
        None
    }
    let math = find_math(&dom.document)?;
    compile_mathml_dom(&math, bundle)
}

/// Emit official Amazon KFX MathML container matching Kindle Previewer 3.107.0:
/// `$270 ($615: $688 math, $684: $441 pan_zoom_viewer, $683 annotations: [alt_text, mathml])`
///   -> `$270 ($615: $689 mathsegment)`
///     -> `$272 kvg`
#[allow(clippy::too_many_arguments)]
pub fn mathml_to_ion(
    outer_eid: i64,
    seg_eid: i64,
    kvg_eid: i64,
    block: &MathMlBlock,
    bundle_sid: u32,
    alt_content_ref: IonValue,
    mathml_content_ref: IonValue,
    outer_style_sid: u32,
    kvg_style_sid: u32,
) -> IonValue {
    let kvg_node = kvg_drawing_to_ion(kvg_eid, &block.kvg_preview, bundle_sid, Some(kvg_style_sid));
    let seg_node = IonValue::Struct(vec![
        (155, IonValue::Int(seg_eid as i128)),
        (156, IonValue::Symbol(323)),
        (159, IonValue::Symbol(270)),
        (615, IonValue::Symbol(689)), // mathsegment
        (146, IonValue::List(vec![kvg_node])),
    ]);
    let mut fields = vec![
        (155, IonValue::Int(outer_eid as i128)),
        (615, IonValue::Symbol(688)), // math
    ];
    if !block.display_block {
        fields.push((601, IonValue::Symbol(283))); // inline render
    }
    fields.push((
        683,
        IonValue::List(vec![
            IonValue::Struct(vec![
                (145, alt_content_ref),
                (687, IonValue::Symbol(584)), // alt_text
            ]),
            IonValue::Struct(vec![
                (145, mathml_content_ref),
                (687, IonValue::Symbol(690)), // mathml
            ]),
        ]),
    ));
    fields.push((156, IonValue::Symbol(323)));
    fields.push((684, IonValue::Symbol(441))); // pan_zoom_viewer
    fields.push((157, IonValue::Symbol(outer_style_sid)));
    fields.push((159, IonValue::Symbol(270)));
    fields.push((146, IonValue::List(vec![seg_node])));
    IonValue::Struct(fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_svg_primitives_paths_arcs_and_transforms_to_kvg() {
        let svg = r##"
            <svg viewBox="0 0 200 120" width="200" height="120" aria-label="Vector Diagram">
                <g transform="translate(10, 5) scale(2)" fill="#224488" stroke="crimson" stroke-width="2">
                    <rect x="2" y="2" width="30" height="20" rx="4"/>
                    <circle cx="50" cy="20" r="10"/>
                    <ellipse cx="80" cy="20" rx="12" ry="6"/>
                    <line x1="0" y1="0" x2="15" y2="15"/>
                    <polyline points="0,30 10,40 20,30"/>
                    <polygon points="30,30 40,40 30,50"/>
                    <path d="M 10 10 L 30 10 H 40 V 25 Q 45 30 35 35 T 20 35 C 15 35 10 30 10 25 S 5 15 10 10 A 8 8 0 0 1 18 18 Z"/>
                </g>
            </svg>
        "##;
        let mut bundle = PathBundleBuilder::default();
        let drawing = compile_svg_xml(svg, &mut bundle).expect("compiled SVG");
        assert_eq!(drawing.alt_text, "Vector Diagram");
        assert_eq!(drawing.shapes.len(), 7);
        assert_eq!(bundle.paths.len(), 7);
        assert_eq!(drawing.shapes[0].fill_color, Some(0xFF22_4488));
        assert_eq!(drawing.shapes[0].stroke_color, Some(0xFFDC_143C));
        assert_eq!(drawing.shapes[0].transform, [2.0, 0.0, 0.0, 2.0, 10.0, 5.0]);

        let ion = kvg_drawing_to_ion(1001, &drawing, 900, None);
        assert_eq!(ion.field(159).and_then(IonValue::as_symbol), Some(272));
        assert_eq!(ion.field(686).and_then(IonValue::as_symbol), Some(271));
        assert_eq!(
            ion.field(250)
                .and_then(IonValue::as_list)
                .map(<[IonValue]>::len),
            Some(7)
        );

        let pb_ion = bundle.to_ion(900);
        assert_eq!(
            pb_ion
                .field(693)
                .and_then(IonValue::as_list)
                .map(<[IonValue]>::len),
            Some(7)
        );
    }

    #[test]
    fn compiles_mathml_to_kfx_math_and_kvg_ion() {
        let math = r#"<math display="block"><msup><mi>E</mi><mn>2</mn></msup><mo>=</mo><mfrac><mi>a</mi><mi>b</mi></mfrac><mo>+</mo><msqrt><mi>x</mi></msqrt></math>"#;
        let mut bundle = PathBundleBuilder::default();
        let block = compile_mathml_xml(math, &mut bundle).expect("compiled MathML");
        assert!(block.display_block);
        assert!(block.readable_alt.contains("E²"));
        assert!(block.readable_alt.contains("(a)/(b)"));
        assert!(block.readable_alt.contains("√(x)"));
        assert!(block.raw_mathml.contains("<mfrac>"));
        assert!(!block.kvg_preview.shapes.is_empty());

        let ion = mathml_to_ion(
            2000,
            2001,
            2002,
            &block,
            901,
            IonValue::String("alt".into()),
            IonValue::String("mathml".into()),
            902,
            903,
        );
        assert_eq!(ion.field(615).and_then(IonValue::as_symbol), Some(688));
        assert_eq!(ion.field(684).and_then(IonValue::as_symbol), Some(441));
        assert_eq!(
            ion.field(683)
                .and_then(IonValue::as_list)
                .map(<[IonValue]>::len),
            Some(2)
        );
    }
}
