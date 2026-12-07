use crate::engine::ion::{IonValue, SID_NAME};
use markup5ever_rcdom::{Handle, NodeData};
use rustc_hash::FxHashMap;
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

    /// Canonicalize a single closed 4-vertex axis-aligned rectangle path
    /// (`[0, x0, y0, 1, x1, y1, 1, x2, y2, 1, x3, y3, 4]`) to start at top-left
    /// `(min_x, min_y)` going clockwise.
    ///
    /// Kindle's KRF4 KVG fast-path rectangle renderer only triggers on single-subpath
    /// 4-vertex rectangles and treats `pt0` as top-left `(x, y)` with positive `(|dx|, |dy|)`
    /// extents, shifting glyphs whose OpenType outline starts at bottom-right (notably
    /// STIX Two Math's `−`, `-`, `_`, `|`) rightwards onto the following glyph. Multi-subpath
    /// glyphs (like `□` or `=`) are left untouched to preserve non-zero-winding hole polarity.
    pub fn canonicalize_axis_aligned_rects(&mut self) {
        let data = &mut self.0;
        if data.len() != 13 {
            return;
        }
        if (data[0] as i32) != 0
            || (data[3] as i32) != 1
            || (data[6] as i32) != 1
            || (data[9] as i32) != 1
            || (data[12] as i32) != 4
        {
            return;
        }
        let pts = [
            (data[1], data[2]),
            (data[4], data[5]),
            (data[7], data[8]),
            (data[10], data[11]),
        ];
        let eps = 1e-5;
        let all_axis_aligned = (0..4).all(|k| {
            let (ax, ay) = pts[k];
            let (bx, by) = pts[(k + 1) % 4];
            (ax - bx).abs() <= eps || (ay - by).abs() <= eps
        });
        if !all_axis_aligned {
            return;
        }
        let min_x = pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let max_x = pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
        let min_y = pts.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let max_y = pts.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
        if max_x - min_x > eps && max_y - min_y > eps {
            data[1] = min_x;
            data[2] = min_y;
            data[4] = max_x;
            data[5] = min_y;
            data[7] = max_x;
            data[8] = max_y;
            data[10] = min_x;
            data[11] = max_y;
        }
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
    path_dedup: FxHashMap<Box<[u64]>, usize>,
    scratch_key: Vec<u64>,
    math_glyph_cache: FxHashMap<GlyphKey, usize>,
}

impl PathBundleBuilder {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    pub fn push_path(&mut self, mut path: KvgPath) -> usize {
        path.canonicalize_axis_aligned_rects();
        self.scratch_key.clear();
        self.scratch_key.extend(
            path.0
                .iter()
                .map(|&v| if v == 0.0 { 0 } else { v.to_bits() }),
        );
        if let Some(&idx) = self.path_dedup.get(self.scratch_key.as_slice()) {
            return idx;
        }
        let idx = self.paths.len();
        let key: Box<[u64]> = self.scratch_key.as_slice().into();
        self.paths.push(path);
        self.path_dedup.insert(key, idx);
        idx
    }

    fn push_math_glyph_key(&mut self, key: GlyphKey) -> usize {
        if let Some(&idx) = self.math_glyph_cache.get(&key) {
            return idx;
        }
        let idx = self.push_path(build_glyph_key_path(key));
        self.math_glyph_cache.insert(key, idx);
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

fn next_svg_number(s: &str, i: &mut usize) -> Option<f64> {
    let bytes = s.as_bytes();
    while *i < bytes.len() {
        while *i < bytes.len() && (bytes[*i].is_ascii_whitespace() || bytes[*i] == b',') {
            *i += 1;
        }
        if *i >= bytes.len() {
            return None;
        }
        let start = *i;
        if matches!(bytes[*i], b'+' | b'-') {
            *i += 1;
        }
        let mut seen_dot = false;
        let mut digits = false;
        while *i < bytes.len() {
            match bytes[*i] {
                b'0'..=b'9' => {
                    digits = true;
                    *i += 1;
                }
                b'.' if !seen_dot => {
                    seen_dot = true;
                    *i += 1;
                }
                b'e' | b'E' if digits => {
                    *i += 1;
                    if *i < bytes.len() && matches!(bytes[*i], b'+' | b'-') {
                        *i += 1;
                    }
                }
                _ => break,
            }
        }
        if !digits {
            *i = start + 1;
            continue;
        }
        if let Ok(v) = s[start..*i].parse::<f64>()
            && v.is_finite()
        {
            return Some(v);
        }
    }
    None
}

fn parse_up_to_6_numbers(s: &str) -> ([f64; 6], usize) {
    let mut out = [0.0f64; 6];
    let mut n = 0usize;
    let mut i = 0usize;
    while n < 6 {
        let Some(v) = next_svg_number(s, &mut i) else {
            break;
        };
        out[n] = v;
        n += 1;
    }
    (out, n)
}

fn parse_svg_transform(raw: &str) -> [f64; 6] {
    let mut mat = IDENTITY;
    let mut rest = raw.trim();
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim().trim_start_matches(',').trim();
        let after = &rest[open + 1..];
        let Some(close) = after.find(')') else {
            break;
        };
        let (nums, count) = parse_up_to_6_numbers(&after[..close]);
        let step = if name.eq_ignore_ascii_case("translate") && count >= 1 {
            let tx = nums[0];
            let ty = if count >= 2 { nums[1] } else { 0.0 };
            [1.0, 0.0, 0.0, 1.0, tx, ty]
        } else if name.eq_ignore_ascii_case("scale") && count >= 1 {
            let sx = nums[0];
            let sy = if count >= 2 { nums[1] } else { sx };
            [sx, 0.0, 0.0, sy, 0.0, 0.0]
        } else if name.eq_ignore_ascii_case("rotate") && count >= 1 {
            let rad = nums[0].to_radians();
            let (s, c) = rad.sin_cos();
            if count >= 3 {
                let (cx, cy) = (nums[1], nums[2]);
                let t1 = [1.0, 0.0, 0.0, 1.0, cx, cy];
                let r = [c, s, -s, c, 0.0, 0.0];
                let t2 = [1.0, 0.0, 0.0, 1.0, -cx, -cy];
                mul_matrix(mul_matrix(t1, r), t2)
            } else {
                [c, s, -s, c, 0.0, 0.0]
            }
        } else if name.eq_ignore_ascii_case("skewx") && count >= 1 {
            [1.0, 0.0, nums[0].to_radians().tan(), 1.0, 0.0, 0.0]
        } else if name.eq_ignore_ascii_case("skewy") && count >= 1 {
            [1.0, nums[0].to_radians().tan(), 0.0, 1.0, 0.0, 0.0]
        } else if name.eq_ignore_ascii_case("matrix") && count >= 6 {
            [nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]]
        } else {
            IDENTITY
        };
        mat = mul_matrix(mat, step);
        rest = &after[close + 1..];
    }
    mat
}

fn parse_svg_points(s: &str, close: bool) -> KvgPath {
    let mut p = KvgPath(Vec::with_capacity(if s.is_empty() {
        0
    } else {
        (s.len() / 3).clamp(8, 65_536)
    }));
    let mut i = 0usize;
    let Some(x0) = next_svg_number(s, &mut i) else {
        return p;
    };
    let Some(y0) = next_svg_number(s, &mut i) else {
        return p;
    };
    p.move_to(x0, y0);
    while let (Some(x), Some(y)) = (next_svg_number(s, &mut i), next_svg_number(s, &mut i)) {
        p.line_to(x, y);
    }
    if close {
        p.close();
    }
    p
}

// ============================================================================
// CSS / SVG Paint Color Parser -> ARGB u32 (0xAARRGGBB)
// ============================================================================

pub fn parse_svg_color(raw: &str) -> Option<Option<u32>> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.eq_ignore_ascii_case("none") || s.eq_ignore_ascii_case("transparent") {
        return Some(None);
    }
    if s.eq_ignore_ascii_case("currentcolor") {
        return Some(Some(0xFF00_0000));
    }
    if let Some(hex) = s.strip_prefix('#') {
        if !hex.is_ascii() {
            return None;
        }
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
    if let Some(no_close) = s.strip_suffix(')') {
        let inner = if no_close.len() >= 5
            && no_close.as_bytes()[..5].eq_ignore_ascii_case(b"rgba(")
        {
            Some(&no_close[5..])
        } else if no_close.len() >= 4 && no_close.as_bytes()[..4].eq_ignore_ascii_case(b"rgb(") {
            Some(&no_close[4..])
        } else {
            None
        };
        if let Some(inner) = inner {
            let mut parts = inner
                .split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace())
                .filter(|p| !p.is_empty());
            if let (Some(p0), Some(p1), Some(p2)) = (parts.next(), parts.next(), parts.next()) {
                let p3 = parts.next();
                let parse_ch = |p: &str| -> Option<u8> {
                    if let Some(pct) = p.strip_suffix('%') {
                        let v = pct.parse::<f64>().ok()?;
                        Some((v.clamp(0.0, 100.0) * 2.55).round() as u8)
                    } else {
                        Some(p.parse::<f64>().ok()?.clamp(0.0, 255.0).round() as u8)
                    }
                };
                let r = parse_ch(p0)?;
                let g = parse_ch(p1)?;
                let b = parse_ch(p2)?;
                let a = if let Some(ap) = p3 {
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
    }
    if s.len() > 16 || !s.is_ascii() {
        return None;
    }
    let mut lower_buf = [0u8; 16];
    for (dst, &src) in lower_buf[..s.len()].iter_mut().zip(s.as_bytes()) {
        *dst = src.to_ascii_lowercase();
    }
    let lower = std::str::from_utf8(&lower_buf[..s.len()]).ok()?;
    let named = match lower {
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

fn build_rect_path(x: f64, y: f64, w: f64, h: f64, rx_in: f64, ry_in: f64) -> KvgPath {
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

fn build_ellipse_path(cx: f64, cy: f64, rx: f64, ry: f64) -> KvgPath {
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

// ============================================================================
// SVG Gradient Parser & Vector Strip/Ring Decomposer (<linearGradient>/<radialGradient>)
// ============================================================================

#[derive(Clone, Copy, Debug)]
struct GradCoord {
    value: f64,
    is_percent: bool,
}

impl GradCoord {
    fn resolve_bbox(self) -> f64 {
        if self.is_percent {
            self.value / 100.0
        } else {
            self.value
        }
    }

    fn resolve_user(self, origin: f64, extent: f64) -> f64 {
        if self.is_percent {
            origin + (self.value / 100.0) * extent
        } else {
            self.value
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct GradientStop {
    offset: f64,
    color: u32, // 0xAARRGGBB (stop-opacity folded into AA)
}

#[derive(Clone, Debug)]
enum SvgGradientKind {
    Linear {
        x1: Option<GradCoord>,
        y1: Option<GradCoord>,
        x2: Option<GradCoord>,
        y2: Option<GradCoord>,
    },
    Radial {
        cx: Option<GradCoord>,
        cy: Option<GradCoord>,
        r: Option<GradCoord>,
        fx: Option<GradCoord>,
        fy: Option<GradCoord>,
    },
}

#[derive(Clone, Debug)]
struct SvgGradient {
    kind: SvgGradientKind,
    user_space: Option<bool>,
    gradient_transform: Option<[f64; 6]>,
    stops: Vec<GradientStop>,
    href: Option<String>,
}

fn parse_grad_coord(raw: &str) -> Option<GradCoord> {
    let s = raw.trim();
    if let Some(pct) = s.strip_suffix('%') {
        let v = pct.trim().parse::<f64>().ok()?;
        v.is_finite().then_some(GradCoord {
            value: v,
            is_percent: true,
        })
    } else {
        let v = parse_svg_len(s)?;
        v.is_finite().then_some(GradCoord {
            value: v,
            is_percent: false,
        })
    }
}

fn parse_stop_offset(raw: &str) -> Option<f64> {
    let s = raw.trim();
    let v = if let Some(pct) = s.strip_suffix('%') {
        pct.trim().parse::<f64>().ok()? / 100.0
    } else {
        s.parse::<f64>().ok()?
    };
    v.is_finite().then_some(v.clamp(0.0, 1.0))
}

fn parse_svg_url_paint(raw: &str) -> Option<(String, Option<Option<u32>>)> {
    let s = raw.trim();
    if s.len() < 6 || !s.as_bytes()[..4].eq_ignore_ascii_case(b"url(") {
        return None;
    }
    let close = s[4..].find(')')?;
    let inside = s[4..4 + close]
        .trim()
        .trim_matches(|c| c == '\'' || c == '"')
        .trim();
    let id = inside.strip_prefix('#')?;
    if id.is_empty() {
        return None;
    }
    let rest = s[4 + close + 1..].trim();
    let fallback = if rest.is_empty() {
        None
    } else {
        parse_svg_color(rest)
    };
    Some((id.to_owned(), fallback))
}

fn parse_gradient_stop(node: &Handle) -> Option<GradientStop> {
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return None;
    };
    if !name.local.as_ref().eq_ignore_ascii_case("stop") {
        return None;
    }
    let mut offset = 0.0f64;
    let mut color = 0xFF00_0000u32;
    let mut stop_opacity = 1.0f64;

    let mut apply_stop_prop = |k: &str, v: &str| {
        if k.eq_ignore_ascii_case("offset") {
            if let Some(o) = parse_stop_offset(v) {
                offset = o;
            }
        } else if k.eq_ignore_ascii_case("stop-color") {
            if let Some(Some(c)) = parse_svg_color(v) {
                color = c;
            }
        } else if k.eq_ignore_ascii_case("stop-opacity")
            && let Ok(op) = v.trim().parse::<f64>()
            && op.is_finite()
        {
            stop_opacity = op.clamp(0.0, 1.0);
        }
    };

    for a in attrs.borrow().iter() {
        let local = a.name.local.as_ref();
        let val: &str = &a.value;
        if local.eq_ignore_ascii_case("style") {
            for item in val.split(';') {
                if let Some((sk, sv)) = item.split_once(':') {
                    apply_stop_prop(sk.trim(), sv.trim());
                }
            }
        } else {
            apply_stop_prop(local, val);
        }
    }

    let base_a = ((color >> 24) & 0xFF) as f64;
    let final_a = (base_a * stop_opacity).round().clamp(0.0, 255.0) as u32;
    Some(GradientStop {
        offset,
        color: (final_a << 24) | (color & 0x00FF_FFFF),
    })
}

fn collect_svg_gradients_walk(
    node: &Handle,
    out: &mut FxHashMap<String, SvgGradient>,
    depth: usize,
) {
    if depth >= MAX_KVG_TREE_DEPTH {
        return;
    }
    if let NodeData::Element { name, attrs, .. } = &node.data {
        let tag = name.local.as_ref();
        let is_linear = tag.eq_ignore_ascii_case("lineargradient");
        let is_radial = !is_linear && tag.eq_ignore_ascii_case("radialgradient");
        if is_linear || is_radial {
            let mut id: Option<String> = None;
            let mut user_space: Option<bool> = None;
            let mut grad_transform: Option<[f64; 6]> = None;
            let mut href: Option<String> = None;
            let mut x1 = None;
            let mut y1 = None;
            let mut x2 = None;
            let mut y2 = None;
            let mut cx = None;
            let mut cy = None;
            let mut r = None;
            let mut fx = None;
            let mut fy = None;

            for a in attrs.borrow().iter() {
                let local = a.name.local.as_ref();
                let val: &str = &a.value;
                if local.eq_ignore_ascii_case("id") {
                    let trimmed = val.trim();
                    if !trimmed.is_empty() {
                        id = Some(trimmed.to_owned());
                    }
                } else if local.eq_ignore_ascii_case("gradientunits") {
                    if val.trim().eq_ignore_ascii_case("userspaceonuse") {
                        user_space = Some(true);
                    } else if val.trim().eq_ignore_ascii_case("objectboundingbox") {
                        user_space = Some(false);
                    }
                } else if local.eq_ignore_ascii_case("gradienttransform") {
                    grad_transform = Some(parse_svg_transform(val));
                } else if local.eq_ignore_ascii_case("href")
                    || local.eq_ignore_ascii_case("xlink:href")
                {
                    if let Some(target) = val.trim().strip_prefix('#')
                        && !target.is_empty()
                    {
                        href = Some(target.to_owned());
                    }
                } else if is_linear {
                    if local.eq_ignore_ascii_case("x1") {
                        x1 = parse_grad_coord(val);
                    } else if local.eq_ignore_ascii_case("y1") {
                        y1 = parse_grad_coord(val);
                    } else if local.eq_ignore_ascii_case("x2") {
                        x2 = parse_grad_coord(val);
                    } else if local.eq_ignore_ascii_case("y2") {
                        y2 = parse_grad_coord(val);
                    }
                } else if local.eq_ignore_ascii_case("cx") {
                    cx = parse_grad_coord(val);
                } else if local.eq_ignore_ascii_case("cy") {
                    cy = parse_grad_coord(val);
                } else if local.eq_ignore_ascii_case("r") {
                    r = parse_grad_coord(val);
                } else if local.eq_ignore_ascii_case("fx") {
                    fx = parse_grad_coord(val);
                } else if local.eq_ignore_ascii_case("fy") {
                    fy = parse_grad_coord(val);
                }
            }

            let mut stops = Vec::new();
            for ch in node.children.borrow().iter() {
                if let Some(st) = parse_gradient_stop(ch) {
                    stops.push(st);
                }
            }
            stops.sort_by(|a, b| a.offset.total_cmp(&b.offset));

            if let Some(id_str) = id {
                let kind = if is_linear {
                    SvgGradientKind::Linear { x1, y1, x2, y2 }
                } else {
                    SvgGradientKind::Radial { cx, cy, r, fx, fy }
                };
                out.insert(
                    id_str,
                    SvgGradient {
                        kind,
                        user_space,
                        gradient_transform: grad_transform,
                        stops,
                        href,
                    },
                );
            }
            return;
        }
    }

    for ch in node.children.borrow().iter() {
        collect_svg_gradients_walk(ch, out, depth + 1);
    }
}

fn collect_svg_gradients(svg_node: &Handle) -> FxHashMap<String, SvgGradient> {
    let mut raw = FxHashMap::default();
    collect_svg_gradients_walk(svg_node, &mut raw, 0);
    if raw.is_empty() {
        return raw;
    }

    // Resolve `href` / `xlink:href` inheritance chains cleanly (up to depth 8).
    let keys: Vec<String> = raw.keys().cloned().collect();
    let mut resolved = FxHashMap::default();
    for key in keys {
        let mut cur = raw[&key].clone();
        let mut next_href = cur.href.clone();
        for _ in 0..8 {
            let Some(ref target_id) = next_href else {
                break;
            };
            let Some(parent) = raw.get(target_id) else {
                break;
            };
            if cur.stops.is_empty() && !parent.stops.is_empty() {
                cur.stops = parent.stops.clone();
            }
            if cur.user_space.is_none() {
                cur.user_space = parent.user_space;
            }
            if cur.gradient_transform.is_none() {
                cur.gradient_transform = parent.gradient_transform;
            }
            match (&mut cur.kind, &parent.kind) {
                (
                    SvgGradientKind::Linear { x1, y1, x2, y2 },
                    SvgGradientKind::Linear {
                        x1: px1,
                        y1: py1,
                        x2: px2,
                        y2: py2,
                    },
                ) => {
                    *x1 = x1.or(*px1);
                    *y1 = y1.or(*py1);
                    *x2 = x2.or(*px2);
                    *y2 = y2.or(*py2);
                }
                (
                    SvgGradientKind::Radial { cx, cy, r, fx, fy },
                    SvgGradientKind::Radial {
                        cx: pcx,
                        cy: pcy,
                        r: pr,
                        fx: pfx,
                        fy: pfy,
                    },
                ) => {
                    *cx = cx.or(*pcx);
                    *cy = cy.or(*pcy);
                    *r = r.or(*pr);
                    *fx = fx.or(*pfx);
                    *fy = fy.or(*pfy);
                }
                _ => {}
            }
            next_href = parent.href.clone();
        }
        resolved.insert(key, cur);
    }
    resolved
}

fn sample_gradient_stops(stops: &[GradientStop], t_in: f64) -> u32 {
    if stops.is_empty() {
        return 0xFF00_0000;
    }
    let t = t_in.clamp(0.0, 1.0);
    if t <= stops[0].offset {
        return stops[0].color;
    }
    let last = stops[stops.len() - 1];
    if t >= last.offset {
        return last.color;
    }
    for win in stops.windows(2) {
        let s0 = win[0];
        let s1 = win[1];
        if t >= s0.offset && t <= s1.offset {
            let span = s1.offset - s0.offset;
            if span <= 1e-9 {
                return s1.color;
            }
            let f = ((t - s0.offset) / span).clamp(0.0, 1.0);
            let lerp_ch = |shift: u32| -> u32 {
                let c0 = ((s0.color >> shift) & 0xFF) as f64;
                let c1 = ((s1.color >> shift) & 0xFF) as f64;
                ((c0 + (c1 - c0) * f).round().clamp(0.0, 255.0) as u32) << shift
            };
            return lerp_ch(24) | lerp_ch(16) | lerp_ch(8) | lerp_ch(0);
        }
    }
    last.color
}

fn apply_matrix_pt(m: [f64; 6], x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

fn build_rounded_rect_polygon(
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

fn build_ellipse_polygon(cx: f64, cy: f64, rx: f64, ry: f64) -> Vec<(f64, f64)> {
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

fn flatten_kvg_path_to_polygons(path: &KvgPath) -> Vec<Vec<(f64, f64)>> {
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
fn clip_polygon_half_plane(poly: &[(f64, f64)], a: f64, b: f64, c: f64) -> Vec<(f64, f64)> {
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

fn polygons_bbox(polys: &[Vec<(f64, f64)>]) -> Option<(f64, f64, f64, f64)> {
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

#[allow(clippy::too_many_arguments)]
fn emit_gradient_fill_shapes(
    grad: &SvgGradient,
    orig_path: &KvgPath,
    polygons: &[Vec<(f64, f64)>],
    st: &SvgPaintState,
    view_box: (f64, f64, f64, f64),
    bundle: &mut PathBundleBuilder,
    shapes: &mut Vec<KvgShape>,
) -> bool {
    if grad.stops.is_empty() {
        return false;
    }
    let eff_opacity = (st.opacity * st.fill_opacity).clamp(0.0, 1.0);
    let make_fill_shape = |path_index: usize, transform: [f64; 6], argb: u32| -> KvgShape {
        let stop_a = ((argb >> 24) & 0xFF) as f64 / 255.0;
        let total_op = (eff_opacity * stop_a).clamp(0.0, 1.0);
        KvgShape {
            path_index,
            transform,
            fill_color: Some(0xFF00_0000 | (argb & 0x00FF_FFFF)),
            fill_opacity: (total_op < 0.999).then_some(total_op),
            fill_rule_evenodd: st.fill_evenodd,
            stroke_color: None,
            stroke_width: 0.0,
        }
    };

    // Single-stop gradient reduces cleanly to one solid filled shape.
    if grad.stops.len() == 1 {
        let idx = bundle.push_path(orig_path.clone());
        shapes.push(make_fill_shape(idx, st.transform, grad.stops[0].color));
        return true;
    }

    let Some((min_x, min_y, max_x, max_y)) = polygons_bbox(polygons) else {
        return false;
    };
    let bw = (max_x - min_x).max(1e-6);
    let bh = (max_y - min_y).max(1e-6);
    let (vb_x, vb_y, vb_w, vb_h) = view_box;
    let user_space = grad.user_space.unwrap_or(false);
    let grad_mat = grad.gradient_transform.unwrap_or(IDENTITY);

    match grad.kind {
        SvgGradientKind::Linear { x1, y1, x2, y2 } => {
            let c_x1 = x1.unwrap_or(GradCoord {
                value: 0.0,
                is_percent: true,
            });
            let c_y1 = y1.unwrap_or(GradCoord {
                value: 0.0,
                is_percent: true,
            });
            let c_x2 = x2.unwrap_or(GradCoord {
                value: 100.0,
                is_percent: true,
            });
            let c_y2 = y2.unwrap_or(GradCoord {
                value: 0.0,
                is_percent: true,
            });

            let (gx1, gy1, gx2, gy2) = if user_space {
                let p1 = apply_matrix_pt(
                    grad_mat,
                    c_x1.resolve_user(vb_x, vb_w),
                    c_y1.resolve_user(vb_y, vb_h),
                );
                let p2 = apply_matrix_pt(
                    grad_mat,
                    c_x2.resolve_user(vb_x, vb_w),
                    c_y2.resolve_user(vb_y, vb_h),
                );
                (p1.0, p1.1, p2.0, p2.1)
            } else {
                let bbox_mat = [bw, 0.0, 0.0, bh, min_x, min_y];
                let eff_mat = mul_matrix(bbox_mat, grad_mat);
                let p1 = apply_matrix_pt(eff_mat, c_x1.resolve_bbox(), c_y1.resolve_bbox());
                let p2 = apply_matrix_pt(eff_mat, c_x2.resolve_bbox(), c_y2.resolve_bbox());
                (p1.0, p1.1, p2.0, p2.1)
            };

            let dx = gx2 - gx1;
            let dy = gy2 - gy1;
            let len_sq = dx * dx + dy * dy;
            if len_sq < 1e-9 {
                let idx = bundle.push_path(orig_path.clone());
                let col = grad.stops[grad.stops.len() - 1].color;
                shapes.push(make_fill_shape(idx, st.transform, col));
                return true;
            }

            let nx = dx / len_sq;
            let ny = dy / len_sq;
            let base = -(gx1 * dx + gy1 * dy) / len_sq;

            let mut t_min = f64::INFINITY;
            let mut t_max = f64::NEG_INFINITY;
            for poly in polygons {
                for &(px, py) in poly {
                    let t = nx * px + ny * py + base;
                    t_min = t_min.min(t);
                    t_max = t_max.max(t);
                }
            }
            if !t_min.is_finite() || !t_max.is_finite() || (t_max - t_min) < 1e-9 {
                let idx = bundle.push_path(orig_path.clone());
                let col = sample_gradient_stops(&grad.stops, 0.5);
                shapes.push(make_fill_shape(idx, st.transform, col));
                return true;
            }

            // Build sorted strip boundaries: pad region (< 0), 32 smooth strips over [0, 1]
            // (preserving exact intermediate stop offsets), and pad region (> 1).
            const LINEAR_STRIPS: usize = 32;
            let mut cuts: Vec<f64> = Vec::with_capacity(LINEAR_STRIPS + grad.stops.len() + 4);
            cuts.push(t_min);
            let span_lo = t_min.max(0.0);
            let span_hi = t_max.min(1.0);
            if span_hi > span_lo + 1e-6 {
                for k in 0..=LINEAR_STRIPS {
                    let t = span_lo + (span_hi - span_lo) * (k as f64 / LINEAR_STRIPS as f64);
                    cuts.push(t);
                }
                for stop in &grad.stops {
                    if stop.offset > span_lo + 1e-4 && stop.offset < span_hi - 1e-4 {
                        cuts.push(stop.offset);
                    }
                }
            }
            cuts.push(t_max);
            cuts.sort_by(f64::total_cmp);

            // Deduplicate nearly-coincident cut values
            let mut merged: Vec<f64> = Vec::with_capacity(cuts.len());
            for c in cuts {
                if let Some(&prev) = merged.last()
                    && (c - prev).abs() < 1e-4
                {
                    continue;
                }
                merged.push(c);
            }
            if merged.len() < 2 {
                let idx = bundle.push_path(orig_path.clone());
                let col = sample_gradient_stops(&grad.stops, 0.5 * (t_min + t_max));
                shapes.push(make_fill_shape(idx, st.transform, col));
                return true;
            }

            let grad_len = len_sq.sqrt();
            let seam_overlap_base = 0.5 / grad_len;
            let num_bands = merged.len() - 1;
            let mut emitted = 0usize;

            for k in 0..num_bands {
                let t0 = merged[k];
                let t1 = merged[k + 1];
                let t_mid = 0.5 * (t0 + t1);
                let argb = sample_gradient_stops(&grad.stops, t_mid);
                let stop_a = ((argb >> 24) & 0xFF) as f64 / 255.0;
                let total_op = (eff_opacity * stop_a).clamp(0.0, 1.0);

                // Overlap opaque strip seams by ~0.5px so rasterizers never show hairline gaps.
                let overlap = if total_op >= 0.999 && k + 1 < num_bands {
                    seam_overlap_base.min((t1 - t0) * 0.45)
                } else {
                    0.0
                };
                let lo = if k == 0 { t0 - 1e-4 } else { t0 };
                let hi = if k + 1 == num_bands {
                    t1 + 1e-4
                } else {
                    t1 + overlap
                };

                let mut strip_path = KvgPath::default();
                for poly in polygons {
                    let c1 = clip_polygon_half_plane(poly, nx, ny, base - lo);
                    if c1.len() < 3 {
                        continue;
                    }
                    let c2 = clip_polygon_half_plane(&c1, -nx, -ny, hi - base);
                    if c2.len() < 3 {
                        continue;
                    }
                    strip_path.move_to(c2[0].0, c2[0].1);
                    for &(px, py) in &c2[1..] {
                        strip_path.line_to(px, py);
                    }
                    strip_path.close();
                }
                if !strip_path.is_empty() {
                    let idx = bundle.push_path(strip_path);
                    shapes.push(make_fill_shape(idx, st.transform, argb));
                    emitted += 1;
                }
            }
            emitted > 0
        }
        SvgGradientKind::Radial { cx, cy, r, fx, fy } => {
            let c_cx = cx.unwrap_or(GradCoord {
                value: 50.0,
                is_percent: true,
            });
            let c_cy = cy.unwrap_or(GradCoord {
                value: 50.0,
                is_percent: true,
            });
            let c_r = r.unwrap_or(GradCoord {
                value: 50.0,
                is_percent: true,
            });
            let c_fx = fx.unwrap_or(c_cx);
            let c_fy = fy.unwrap_or(c_cy);

            let (rcx, rcy, rfx, rfy, r_norm) = if user_space {
                let p_c = apply_matrix_pt(
                    grad_mat,
                    c_cx.resolve_user(vb_x, vb_w),
                    c_cy.resolve_user(vb_y, vb_h),
                );
                let p_f = apply_matrix_pt(
                    grad_mat,
                    c_fx.resolve_user(vb_x, vb_w),
                    c_fy.resolve_user(vb_y, vb_h),
                );
                let r_val = c_r.resolve_user(0.0, ((vb_w * vb_w + vb_h * vb_h) * 0.5).sqrt());
                let shape_r = (bw.max(bh) * 0.5).max(1e-6);
                (
                    p_c.0.clamp(min_x, max_x),
                    p_c.1.clamp(min_y, max_y),
                    p_f.0.clamp(min_x, max_x),
                    p_f.1.clamp(min_y, max_y),
                    (r_val / shape_r).clamp(0.1, 4.0),
                )
            } else {
                let bbox_mat = [bw, 0.0, 0.0, bh, min_x, min_y];
                let eff_mat = mul_matrix(bbox_mat, grad_mat);
                let p_c = apply_matrix_pt(eff_mat, c_cx.resolve_bbox(), c_cy.resolve_bbox());
                let p_f = apply_matrix_pt(eff_mat, c_fx.resolve_bbox(), c_fy.resolve_bbox());
                (
                    p_c.0.clamp(min_x, max_x),
                    p_c.1.clamp(min_y, max_y),
                    p_f.0.clamp(min_x, max_x),
                    p_f.1.clamp(min_y, max_y),
                    (c_r.resolve_bbox() * 2.0).clamp(0.1, 4.0),
                )
            };

            // Emit 20 concentric scaled copies from outer (t=1.0) to inner (t=0.0)
            // reusing ONE single canonical path in `bundle`!
            const RADIAL_RINGS: usize = 20;
            let idx = bundle.push_path(orig_path.clone());
            for k in (0..RADIAL_RINGS).rev() {
                let frac = (k + 1) as f64 / RADIAL_RINGS as f64;
                let t_sample = if k + 1 == RADIAL_RINGS {
                    1.0
                } else if k == 0 {
                    0.0
                } else {
                    (k as f64 / (RADIAL_RINGS - 1) as f64 / r_norm).clamp(0.0, 1.0)
                };
                let argb = sample_gradient_stops(&grad.stops, t_sample);
                let cx_k = rfx + (rcx - rfx) * frac;
                let cy_k = rfy + (rcy - rfy) * frac;
                let local_mat = [frac, 0.0, 0.0, frac, cx_k - frac * rcx, cy_k - frac * rcy];
                let tr = mul_matrix(st.transform, local_mat);
                shapes.push(make_fill_shape(idx, tr, argb));
            }
            true
        }
    }
}

// ============================================================================
// SVG DOM & XML Compiler -> KvgDrawing
// ============================================================================

#[derive(Clone)]
struct SvgPaintState {
    transform: [f64; 6],
    fill: Option<u32>,
    fill_gradient: Option<String>,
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
            fill_gradient: None,
            fill_opacity: 1.0,
            fill_evenodd: false,
            stroke: None,
            stroke_width: 1.0,
            opacity: 1.0,
        }
    }
}

fn apply_paint_attr(state: &mut SvgPaintState, key: &str, val: &str) {
    if key.eq_ignore_ascii_case("transform") {
        state.transform = mul_matrix(state.transform, parse_svg_transform(val));
    } else if key.eq_ignore_ascii_case("fill") {
        if let Some((grad_id, fallback)) = parse_svg_url_paint(val) {
            state.fill_gradient = Some(grad_id);
            if let Some(fb) = fallback {
                state.fill = fb;
            }
        } else if let Some(c) = parse_svg_color(val) {
            state.fill = c;
            state.fill_gradient = None;
        }
    } else if key.eq_ignore_ascii_case("stroke") {
        if let Some(c) = parse_svg_color(val) {
            state.stroke = c;
        }
    } else if key.eq_ignore_ascii_case("stroke-width") {
        let trimmed = val.trim().trim_end_matches("px");
        if let Ok(w) = trimmed.parse::<f64>()
            && w >= 0.0
        {
            state.stroke_width = w;
        }
    } else if key.eq_ignore_ascii_case("opacity") {
        if let Ok(o) = val.trim().parse::<f64>() {
            state.opacity = (state.opacity * o.clamp(0.0, 1.0)).clamp(0.0, 1.0);
        }
    } else if key.eq_ignore_ascii_case("fill-opacity") {
        if let Ok(o) = val.trim().parse::<f64>() {
            state.fill_opacity = o.clamp(0.0, 1.0);
        }
    } else if key.eq_ignore_ascii_case("fill-rule") {
        state.fill_evenodd = val.trim().eq_ignore_ascii_case("evenodd");
    } else if key.eq_ignore_ascii_case("style") {
        for item in val.split(';') {
            if let Some((k, v)) = item.split_once(':') {
                apply_paint_attr(state, k.trim(), v.trim());
            }
        }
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

fn dom_attr_eq_ignore_case(node: &Handle, name: &str, expected: &str) -> bool {
    if let NodeData::Element { attrs, .. } = &node.data {
        for a in attrs.borrow().iter() {
            if a.name.local.as_ref().eq_ignore_ascii_case(name) {
                return a.value.trim().eq_ignore_ascii_case(expected);
            }
        }
    }
    false
}

#[cfg(test)]
fn dom_tag(node: &Handle) -> Option<String> {
    if let NodeData::Element { name, .. } = &node.data {
        Some(name.local.as_ref().to_ascii_lowercase())
    } else {
        None
    }
}

const MAX_KVG_TREE_DEPTH: usize = 64;

fn dom_plain_text(root: &Handle, out: &mut String) {
    let mut stack = vec![root.clone()];
    while let Some(node) = stack.pop() {
        match &node.data {
            NodeData::Text { contents } => out.push_str(&contents.borrow()),
            NodeData::Element { .. } | NodeData::Document => {
                for ch in node.children.borrow().iter().rev() {
                    stack.push(ch.clone());
                }
            }
            _ => {}
        }
    }
}

/// Compile an inline HTML5/EPUB `<svg>` DOM element directly into a native KFX KVG drawing.
pub fn compile_svg_dom(svg_node: &Handle, bundle: &mut PathBundleBuilder) -> Option<KvgDrawing> {
    let (mut vb_x, mut vb_y, mut vb_w, mut vb_h) = (0.0, 0.0, 0.0, 0.0);
    let mut attr_w = None;
    let mut attr_h = None;
    let mut alt_text = String::new();

    if let NodeData::Element { attrs, .. } = &svg_node.data {
        let attrs_ref = attrs.borrow();
        for a in attrs_ref.iter() {
            let local = a.name.local.as_ref();
            if local.eq_ignore_ascii_case("viewBox") {
                let (nums, count) = parse_up_to_6_numbers(&a.value);
                if count >= 4 && nums[2] > 0.0 && nums[3] > 0.0 {
                    vb_x = nums[0];
                    vb_y = nums[1];
                    vb_w = nums[2];
                    vb_h = nums[3];
                }
            } else if attr_w.is_none() && local.eq_ignore_ascii_case("width") {
                attr_w = parse_svg_len(&a.value);
            } else if attr_h.is_none() && local.eq_ignore_ascii_case("height") {
                attr_h = parse_svg_len(&a.value);
            } else if alt_text.is_empty() && local.eq_ignore_ascii_case("aria-label") {
                alt_text.push_str(&a.value);
            }
        }
    }

    if vb_w <= 0.0 {
        vb_w = attr_w.unwrap_or(200.0);
    }
    if vb_h <= 0.0 {
        vb_h = attr_h.unwrap_or(120.0);
    }
    let disp_w = attr_w.unwrap_or(vb_w).max(8.0);
    let disp_h = attr_h.unwrap_or(vb_h).max(8.0);

    let gradients = collect_svg_gradients(svg_node);
    let mut base_state = SvgPaintState::default();
    if vb_x.abs() > 1e-6 || vb_y.abs() > 1e-6 {
        base_state.transform = [1.0, 0.0, 0.0, 1.0, -vb_x, -vb_y];
    }
    let mut shapes = Vec::new();
    walk_svg_dom(
        svg_node,
        &base_state,
        &gradients,
        (vb_x, vb_y, vb_w, vb_h),
        bundle,
        &mut shapes,
        &mut alt_text,
        0,
    );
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

#[allow(clippy::too_many_arguments)]
fn walk_svg_dom(
    node: &Handle,
    parent: &SvgPaintState,
    gradients: &FxHashMap<String, SvgGradient>,
    view_box: (f64, f64, f64, f64),
    bundle: &mut PathBundleBuilder,
    shapes: &mut Vec<KvgShape>,
    alt_text: &mut String,
    depth: usize,
) {
    if depth >= MAX_KVG_TREE_DEPTH {
        return;
    }
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return;
    };
    let tag = name.local.as_ref();
    if tag.eq_ignore_ascii_case("defs")
        || tag.eq_ignore_ascii_case("lineargradient")
        || tag.eq_ignore_ascii_case("radialgradient")
        || tag.eq_ignore_ascii_case("clippath")
        || tag.eq_ignore_ascii_case("mask")
        || tag.eq_ignore_ascii_case("style")
        || tag.eq_ignore_ascii_case("metadata")
    {
        return;
    }
    if tag.eq_ignore_ascii_case("title") || tag.eq_ignore_ascii_case("desc") {
        if alt_text.is_empty() {
            dom_plain_text(node, alt_text);
        }
        return;
    }

    let mut st = parent.clone();
    let is_path = tag.eq_ignore_ascii_case("path");
    let is_rect = !is_path && tag.eq_ignore_ascii_case("rect");
    let is_circle = !is_path && !is_rect && tag.eq_ignore_ascii_case("circle");
    let is_ellipse = !is_path && !is_rect && !is_circle && tag.eq_ignore_ascii_case("ellipse");
    let is_line =
        !is_path && !is_rect && !is_circle && !is_ellipse && tag.eq_ignore_ascii_case("line");
    let is_polyline = !is_path
        && !is_rect
        && !is_circle
        && !is_ellipse
        && !is_line
        && tag.eq_ignore_ascii_case("polyline");
    let is_polygon = !is_path
        && !is_rect
        && !is_circle
        && !is_ellipse
        && !is_line
        && !is_polyline
        && tag.eq_ignore_ascii_case("polygon");

    let mut rect_geom: Option<(f64, f64, f64, f64, f64, f64)> = None;
    let mut ellipse_geom: Option<(f64, f64, f64, f64)> = None;

    let maybe_path = {
        let attrs_ref = attrs.borrow();
        let mut d_attr: Option<&str> = None;
        let mut points_attr: Option<&str> = None;
        let mut x: Option<f64> = None;
        let mut y: Option<f64> = None;
        let mut w: Option<f64> = None;
        let mut h: Option<f64> = None;
        let mut rx: Option<f64> = None;
        let mut ry: Option<f64> = None;
        let mut cx: Option<f64> = None;
        let mut cy: Option<f64> = None;
        let mut r: Option<f64> = None;
        let mut x1: Option<f64> = None;
        let mut y1: Option<f64> = None;
        let mut x2: Option<f64> = None;
        let mut y2: Option<f64> = None;

        for a in attrs_ref.iter() {
            let local = a.name.local.as_ref();
            let val: &str = &a.value;
            apply_paint_attr(&mut st, local, val);
            if is_path {
                if d_attr.is_none() && local.eq_ignore_ascii_case("d") {
                    d_attr = Some(val);
                }
            } else if is_rect {
                if x.is_none() && local.eq_ignore_ascii_case("x") {
                    x = parse_svg_len(val);
                } else if y.is_none() && local.eq_ignore_ascii_case("y") {
                    y = parse_svg_len(val);
                } else if w.is_none() && local.eq_ignore_ascii_case("width") {
                    w = parse_svg_len(val);
                } else if h.is_none() && local.eq_ignore_ascii_case("height") {
                    h = parse_svg_len(val);
                } else if rx.is_none() && local.eq_ignore_ascii_case("rx") {
                    rx = parse_svg_len(val);
                } else if ry.is_none() && local.eq_ignore_ascii_case("ry") {
                    ry = parse_svg_len(val);
                }
            } else if is_circle {
                if cx.is_none() && local.eq_ignore_ascii_case("cx") {
                    cx = parse_svg_len(val);
                } else if cy.is_none() && local.eq_ignore_ascii_case("cy") {
                    cy = parse_svg_len(val);
                } else if r.is_none() && local.eq_ignore_ascii_case("r") {
                    r = parse_svg_len(val);
                }
            } else if is_ellipse {
                if cx.is_none() && local.eq_ignore_ascii_case("cx") {
                    cx = parse_svg_len(val);
                } else if cy.is_none() && local.eq_ignore_ascii_case("cy") {
                    cy = parse_svg_len(val);
                } else if rx.is_none() && local.eq_ignore_ascii_case("rx") {
                    rx = parse_svg_len(val);
                } else if ry.is_none() && local.eq_ignore_ascii_case("ry") {
                    ry = parse_svg_len(val);
                }
            } else if is_line {
                if x1.is_none() && local.eq_ignore_ascii_case("x1") {
                    x1 = parse_svg_len(val);
                } else if y1.is_none() && local.eq_ignore_ascii_case("y1") {
                    y1 = parse_svg_len(val);
                } else if x2.is_none() && local.eq_ignore_ascii_case("x2") {
                    x2 = parse_svg_len(val);
                } else if y2.is_none() && local.eq_ignore_ascii_case("y2") {
                    y2 = parse_svg_len(val);
                }
            } else if (is_polyline || is_polygon)
                && points_attr.is_none()
                && local.eq_ignore_ascii_case("points")
            {
                points_attr = Some(val);
            }
        }

        if is_path {
            d_attr.map(parse_svg_path_d)
        } else if is_rect {
            let gx = x.unwrap_or(0.0);
            let gy = y.unwrap_or(0.0);
            let gw = w.unwrap_or(0.0);
            let gh = h.unwrap_or(0.0);
            let grx = rx.or(ry).unwrap_or(0.0);
            let gry = ry.or(rx).unwrap_or(0.0);
            rect_geom = Some((gx, gy, gw, gh, grx, gry));
            Some(build_rect_path(gx, gy, gw, gh, grx, gry))
        } else if is_circle {
            let gcx = cx.unwrap_or(0.0);
            let gcy = cy.unwrap_or(0.0);
            let rv = r.unwrap_or(0.0);
            ellipse_geom = Some((gcx, gcy, rv, rv));
            Some(build_ellipse_path(gcx, gcy, rv, rv))
        } else if is_ellipse {
            let gcx = cx.unwrap_or(0.0);
            let gcy = cy.unwrap_or(0.0);
            let grx = rx.unwrap_or(0.0);
            let gry = ry.unwrap_or(0.0);
            ellipse_geom = Some((gcx, gcy, grx, gry));
            Some(build_ellipse_path(gcx, gcy, grx, gry))
        } else if is_line {
            let mut p = KvgPath(Vec::with_capacity(6));
            p.move_to(x1.unwrap_or(0.0), y1.unwrap_or(0.0));
            p.line_to(x2.unwrap_or(0.0), y2.unwrap_or(0.0));
            Some(p)
        } else if is_polyline || is_polygon {
            Some(
                points_attr
                    .map(|pts| parse_svg_points(pts, is_polygon))
                    .unwrap_or_default(),
            )
        } else {
            None
        }
    };

    if let Some(path) = maybe_path
        && !path.is_empty()
    {
        let has_stroke = st.stroke.is_some() && st.stroke_width > 0.0;
        if !is_line
            && let Some(ref grad_id) = st.fill_gradient
            && let Some(grad) = gradients.get(grad_id)
        {
            let polygons = if let Some((gx, gy, gw, gh, grx, gry)) = rect_geom {
                let poly = build_rounded_rect_polygon(gx, gy, gw, gh, grx, gry);
                if poly.len() >= 3 { vec![poly] } else { vec![] }
            } else if let Some((gcx, gcy, grx, gry)) = ellipse_geom {
                let poly = build_ellipse_polygon(gcx, gcy, grx, gry);
                if poly.len() >= 3 { vec![poly] } else { vec![] }
            } else {
                flatten_kvg_path_to_polygons(&path)
            };

            if emit_gradient_fill_shapes(grad, &path, &polygons, &st, view_box, bundle, shapes) {
                if has_stroke {
                    let idx = bundle.push_path(path);
                    shapes.push(KvgShape {
                        path_index: idx,
                        transform: st.transform,
                        fill_color: None,
                        fill_opacity: None,
                        fill_rule_evenodd: st.fill_evenodd,
                        stroke_color: st.stroke,
                        stroke_width: st.stroke_width,
                    });
                }
                return;
            }
        }

        let idx = bundle.push_path(path);
        let eff_opacity = (st.opacity * st.fill_opacity).clamp(0.0, 1.0);
        shapes.push(KvgShape {
            path_index: idx,
            transform: st.transform,
            fill_color: if is_line { None } else { st.fill },
            fill_opacity: (eff_opacity < 0.999).then_some(eff_opacity),
            fill_rule_evenodd: st.fill_evenodd,
            stroke_color: st.stroke,
            stroke_width: if has_stroke { st.stroke_width } else { 0.0 },
        });
        return;
    }

    for child in node.children.borrow().iter() {
        walk_svg_dom(
            child,
            &st,
            gradients,
            view_box,
            bundle,
            shapes,
            alt_text,
            depth + 1,
        );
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
                fields.push((74, IonValue::Symbol(339))); // even_odd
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

fn serialize_xml_subtree(node: &Handle, out: &mut String, depth: usize) {
    if depth >= MAX_KVG_TREE_DEPTH {
        return;
    }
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
                serialize_xml_subtree(ch, out, depth + 1);
            }
            out.push_str("</");
            out.push_str(tag);
            out.push('>');
        }
        _ => {}
    }
}

fn to_superscript_char(ch: char) -> Option<char> {
    match ch {
        '0' => Some('⁰'),
        '1' => Some('¹'),
        '2' => Some('²'),
        '3' => Some('³'),
        '4' => Some('⁴'),
        '5' => Some('⁵'),
        '6' => Some('⁶'),
        '7' => Some('⁷'),
        '8' => Some('⁸'),
        '9' => Some('⁹'),
        '+' => Some('⁺'),
        '-' | '−' => Some('⁻'),
        '=' => Some('⁼'),
        '(' => Some('⁽'),
        ')' => Some('⁾'),
        'n' => Some('ⁿ'),
        'i' => Some('ⁱ'),
        _ => None,
    }
}

fn trim_appended_slice(out: &mut String, start: usize) {
    let trimmed_end = out[start..].trim_end().len();
    out.truncate(start + trimmed_end);
    let lead = out[start..].len() - out[start..].trim_start().len();
    if lead > 0 {
        out.drain(start..start + lead);
    }
}

fn collapse_ws_appended(out: &mut String, start: usize) {
    let mut collapsed = String::with_capacity(out.len() - start);
    let mut prev_ws = true;
    for ch in out[start..].chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                collapsed.push(' ');
                prev_ws = true;
            }
        } else {
            collapsed.push(ch);
            prev_ws = false;
        }
    }
    if collapsed.ends_with(' ') {
        collapsed.pop();
    }
    out.truncate(start);
    out.push_str(&collapsed);
}

fn mathml_to_readable_into(node: &Handle, depth: usize, out: &mut String) {
    if depth >= MAX_KVG_TREE_DEPTH {
        return;
    }
    let NodeData::Element { name, .. } = &node.data else {
        if let NodeData::Text { contents } = &node.data {
            out.push_str(contents.borrow().trim());
        }
        return;
    };
    let tag = name.local.as_ref();

    if tag.eq_ignore_ascii_case("mi")
        || tag.eq_ignore_ascii_case("mn")
        || tag.eq_ignore_ascii_case("mo")
        || tag.eq_ignore_ascii_case("mtext")
        || tag.eq_ignore_ascii_case("ms")
    {
        let start = out.len();
        dom_plain_text(node, out);
        trim_appended_slice(out, start);
        return;
    }
    if tag.eq_ignore_ascii_case("mspace") {
        out.push(' ');
        return;
    }

    let children = node.children.borrow();
    let mut elem_idx = [0usize; 3];
    let mut elem_count = 0usize;
    for (idx, ch) in children.iter().enumerate() {
        if matches!(ch.data, NodeData::Element { .. }) {
            if elem_count < 3 {
                elem_idx[elem_count] = idx;
            }
            elem_count += 1;
        }
    }

    if tag.eq_ignore_ascii_case("mfrac") && elem_count >= 2 {
        out.push('(');
        mathml_to_readable_into(&children[elem_idx[0]], depth + 1, out);
        out.push_str(")/(");
        mathml_to_readable_into(&children[elem_idx[1]], depth + 1, out);
        out.push(')');
    } else if tag.eq_ignore_ascii_case("msup") && elem_count >= 2 {
        mathml_to_readable_into(&children[elem_idx[0]], depth + 1, out);
        let exp_start = out.len();
        mathml_to_readable_into(&children[elem_idx[1]], depth + 1, out);
        if out[exp_start..]
            .chars()
            .all(|c| to_superscript_char(c).is_some())
        {
            let exp_len = out.len() - exp_start;
            if exp_len > 0 {
                if exp_len <= 32 {
                    let mut tmp = [0u8; 32];
                    tmp[..exp_len].copy_from_slice(&out.as_bytes()[exp_start..]);
                    out.truncate(exp_start);
                    if let Ok(s) = std::str::from_utf8(&tmp[..exp_len]) {
                        for ch in s.chars() {
                            if let Some(sup) = to_superscript_char(ch) {
                                out.push(sup);
                            }
                        }
                    }
                } else {
                    let exp_owned = out.split_off(exp_start);
                    for ch in exp_owned.chars() {
                        if let Some(sup) = to_superscript_char(ch) {
                            out.push(sup);
                        }
                    }
                }
            }
        } else {
            out.insert_str(exp_start, "^(");
            out.push(')');
        }
    } else if tag.eq_ignore_ascii_case("msub") && elem_count >= 2 {
        mathml_to_readable_into(&children[elem_idx[0]], depth + 1, out);
        out.push('_');
        mathml_to_readable_into(&children[elem_idx[1]], depth + 1, out);
    } else if tag.eq_ignore_ascii_case("msubsup") && elem_count >= 3 {
        mathml_to_readable_into(&children[elem_idx[0]], depth + 1, out);
        out.push('_');
        mathml_to_readable_into(&children[elem_idx[1]], depth + 1, out);
        out.push('^');
        mathml_to_readable_into(&children[elem_idx[2]], depth + 1, out);
    } else if tag.eq_ignore_ascii_case("msqrt") {
        out.push_str("√(");
        for ch in children.iter() {
            if matches!(ch.data, NodeData::Element { .. }) {
                mathml_to_readable_into(ch, depth + 1, out);
            }
        }
        out.push(')');
    } else if tag.eq_ignore_ascii_case("mroot") && elem_count >= 2 {
        mathml_to_readable_into(&children[elem_idx[1]], depth + 1, out);
        out.push_str("√(");
        mathml_to_readable_into(&children[elem_idx[0]], depth + 1, out);
        out.push(')');
    } else {
        let start = out.len();
        let mut emitted = 0usize;
        for ch in children.iter() {
            if !matches!(ch.data, NodeData::Element { .. }) {
                continue;
            }
            let before = out.len();
            if emitted > 0 {
                out.push(' ');
            }
            let after_sp = out.len();
            mathml_to_readable_into(ch, depth + 1, out);
            if out.len() > after_sp {
                emitted += 1;
            } else {
                out.truncate(before);
            }
        }
        if emitted == 0 {
            dom_plain_text(node, out);
            collapse_ws_appended(out, start);
        }
    }
}

// ============================================================================
// Pure-Rust 2D MathML Vector Typesetter & Full Glyph Outline Engine
// ============================================================================
//
// Glyph-local coordinate convention (positive Y goes DOWN, matching KVG/SVG):
//   - Baseline:   y =  0.0
//   - Math axis:  y = -5.0  (fraction bars, '=', '+', '−', big-op centers)
//   - x-height:   y = -9.5
//   - Cap height: y = -14.0
//   - Descender:  y = +4.0

const MATH_AXIS: f64 = 5.0;
const MATH_SCRIPT_SCALE: f64 = 0.68;
const MATH_ROOT_INDEX_SCALE: f64 = 0.58;
const MATH_NESTED_FRAC_SCALE: f64 = 0.88;
const MATH_ITALIC_SKEW: f64 = -0.18;
const MATH_INK_COLOR: u32 = 0xFF00_0000;
const MATH_BASE_STROKE: f64 = 1.25;
const MATH_MIN_STROKE: f64 = 0.85;
const MATH_VIEW_PAD: f64 = 4.0;
const MAX_MATH_SHAPES: usize = 2048;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
enum GlyphKey {
    /// Authentic filled cubic-Bezier glyph from STIX Two Math (`kvg_math_font`).
    FontChar(char, bool),
    /// Stroke-outline fallback for rare Unicode glyphs not in `kvg_math_font`.
    Char(char),
    /// Horizontal rule / fraction bar of length `len_q * 0.5`.
    HBar(u16),
    /// Dynamic radical surd + spanning vinculum: `(rad_w_q, ascent_q, descent_q)` in 0.5 units.
    Radical(u16, u16, u16),
    /// Vertically-sized delimiter of height `height_q * 0.5`.
    TallDelim(char, u16),
    /// Spanning horizontal accent (`¯`, `^`, `~`, `→`, `←`, `↔`) of width `width_q * 0.5`.
    WideAccent(char, u16),
}

#[derive(Clone, Copy, Debug)]
struct PlacedItem {
    key: GlyphKey,
    x: f64,
    y: f64,
    scale: f64,
    italic: bool,
}

#[derive(Clone, Debug, Default)]
struct MathBox {
    width: f64,
    /// Distance above the box baseline (positive upward).
    ascent: f64,
    /// Distance below the box baseline (positive downward).
    descent: f64,
    items: Vec<PlacedItem>,
}

impl MathBox {
    fn append_shifted(&mut self, child: MathBox, dx: f64, dy: f64, scale: f64) {
        self.items.reserve(child.items.len());
        for item in child.items {
            if self.items.len() >= MAX_MATH_SHAPES {
                break;
            }
            self.items.push(PlacedItem {
                key: item.key,
                x: dx + item.x * scale,
                y: dy + item.y * scale,
                scale: item.scale * scale,
                italic: item.italic,
            });
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct GlyphMetrics {
    advance: f64,
    ascent: f64,
    descent: f64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ScriptPosition {
    Normal,
    Sup,
    Sub,
}

#[derive(Clone, Copy, Debug)]
struct NormalizedChar {
    ch: char,
    force_italic: bool,
    force_upright: bool,
    script: ScriptPosition,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MathVariant {
    Auto,
    Italic,
    Upright,
}

#[derive(Clone, Copy, Debug)]
struct MathLayoutCtx {
    frac_depth: usize,
    variant_override: MathVariant,
}

fn quantize_half(v: f64, min_val: f64, max_val: f64) -> u16 {
    (v.clamp(min_val, max_val) * 2.0).round() as u16
}

fn is_invisible_math_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{2061}' // FUNCTION APPLICATION
        | '\u{2062}' // INVISIBLE TIMES
        | '\u{2063}' // INVISIBLE SEPARATOR
        | '\u{2064}' // INVISIBLE PLUS
        | '\u{200B}' // ZERO WIDTH SPACE
        | '\u{200C}' // ZWNJ
        | '\u{200D}' // ZWJ
        | '\u{FEFF}' // BOM
        | '\u{00AD}' // SOFT HYPHEN
    )
}

fn is_space_math_char(ch: char) -> Option<f64> {
    match ch {
        ' ' | '\u{00A0}' => Some(4.8),
        '\u{2009}' | '\u{202F}' => Some(2.6), // thin space
        '\u{200A}' => Some(1.6),              // hair space
        '\u{2004}' | '\u{2005}' | '\u{205F}' => Some(3.8),
        '\u{2002}' => Some(8.0),  // en space
        '\u{2003}' => Some(14.0), // em space
        c if c.is_whitespace() => Some(4.8),
        _ => None,
    }
}

fn decode_math_alphanumeric(cp: u32) -> Option<(char, bool)> {
    // Latin alphabets in Mathematical Alphanumeric Symbols (U+1D400..=U+1D6A3)
    const LATIN_BLOCKS: [(u32, bool); 13] = [
        (0x1D400, false), // Bold
        (0x1D434, true),  // Italic
        (0x1D468, true),  // Bold Italic
        (0x1D49C, true),  // Script
        (0x1D4D0, true),  // Bold Script
        (0x1D504, false), // Fraktur
        (0x1D538, false), // Double-Struck
        (0x1D56C, false), // Bold Fraktur
        (0x1D5A0, false), // Sans-Serif
        (0x1D5D4, false), // Sans-Serif Bold
        (0x1D608, true),  // Sans-Serif Italic
        (0x1D63C, true),  // Sans-Serif Bold Italic
        (0x1D670, false), // Monospace
    ];
    for (base, is_italic) in LATIN_BLOCKS {
        if cp >= base && cp < base + 52 {
            let off = (cp - base) as u8;
            let ch = if off < 26 {
                (b'A' + off) as char
            } else {
                (b'a' + (off - 26)) as char
            };
            return Some((ch, is_italic));
        }
    }
    if cp == 0x1D6A4 {
        return Some(('i', true));
    }
    if cp == 0x1D6A5 {
        return Some(('j', true));
    }
    // Greek blocks (5 styles x 58 entries, U+1D6A8..=U+1D7C9)
    const GREEK_UPPER: [char; 26] = [
        'A', 'B', 'Γ', 'Δ', 'E', 'Z', 'H', 'Θ', 'I', 'K', 'Λ', 'M', 'N', 'Ξ', 'O', 'Π', 'P', 'Θ',
        'Σ', 'T', 'Y', 'Φ', 'X', 'Ψ', 'Ω', '∇',
    ];
    const GREEK_LOWER: [char; 32] = [
        'α', 'β', 'γ', 'δ', 'ε', 'ζ', 'η', 'θ', 'ι', 'κ', 'λ', 'μ', 'ν', 'ξ', 'ο', 'π', 'ρ', 'ς',
        'σ', 'τ', 'υ', 'φ', 'χ', 'ψ', 'ω', '∂', 'ε', 'θ', 'κ', 'ϕ', 'ρ', 'π',
    ];
    const GREEK_BLOCKS: [(u32, bool); 5] = [
        (0x1D6A8, false), // Bold
        (0x1D6E2, true),  // Italic
        (0x1D71C, true),  // Bold Italic
        (0x1D756, false), // Sans-Serif Bold
        (0x1D790, true),  // Sans-Serif Bold Italic
    ];
    for (base, is_italic) in GREEK_BLOCKS {
        if cp >= base && cp < base + 58 {
            let off = (cp - base) as usize;
            let ch = if off < 26 {
                GREEK_UPPER[off]
            } else {
                GREEK_LOWER[off - 26]
            };
            return Some((ch, is_italic));
        }
    }
    // Digits (5 styles x 10 entries, U+1D7CE..=U+1D7FF)
    if (0x1D7CE..=0x1D7FF).contains(&cp) {
        let d = ((cp - 0x1D7CE) % 10) as u8;
        return Some(((b'0' + d) as char, false));
    }
    None
}

fn normalize_math_char(ch: char) -> NormalizedChar {
    let cp = ch as u32;
    if (0x1D400..=0x1D7FF).contains(&cp)
        && let Some((mapped, is_italic)) = decode_math_alphanumeric(cp)
    {
        return NormalizedChar {
            ch: mapped,
            force_italic: is_italic,
            force_upright: !is_italic,
            script: ScriptPosition::Normal,
        };
    }

    // Unicode superscript characters
    if let Some(sup_base) = match ch {
        '⁰' => Some('0'),
        '¹' => Some('1'),
        '²' => Some('2'),
        '³' => Some('3'),
        '⁴' => Some('4'),
        '⁵' => Some('5'),
        '⁶' => Some('6'),
        '⁷' => Some('7'),
        '⁸' => Some('8'),
        '⁹' => Some('9'),
        '⁺' => Some('+'),
        '⁻' => Some('−'),
        '⁼' => Some('='),
        '⁽' => Some('('),
        '⁾' => Some(')'),
        'ⁿ' => Some('n'),
        'ⁱ' => Some('i'),
        _ => None,
    } {
        return NormalizedChar {
            ch: sup_base,
            force_italic: matches!(sup_base, 'n' | 'i'),
            force_upright: !matches!(sup_base, 'n' | 'i'),
            script: ScriptPosition::Sup,
        };
    }

    // Unicode subscript characters
    if let Some(sub_base) = match ch {
        '₀' => Some('0'),
        '₁' => Some('1'),
        '₂' => Some('2'),
        '₃' => Some('3'),
        '₄' => Some('4'),
        '₅' => Some('5'),
        '₆' => Some('6'),
        '₇' => Some('7'),
        '₈' => Some('8'),
        '₉' => Some('9'),
        '₊' => Some('+'),
        '₋' => Some('−'),
        '₌' => Some('='),
        '₍' => Some('('),
        '₎' => Some(')'),
        'ₐ' => Some('a'),
        'ₑ' => Some('e'),
        'ₒ' => Some('o'),
        'ₓ' => Some('x'),
        'ᵢ' => Some('i'),
        'ⱼ' => Some('j'),
        'ₖ' => Some('k'),
        'ₙ' => Some('n'),
        'ₘ' => Some('m'),
        _ => None,
    } {
        return NormalizedChar {
            ch: sub_base,
            force_italic: sub_base.is_ascii_alphabetic(),
            force_upright: !sub_base.is_ascii_alphabetic(),
            script: ScriptPosition::Sub,
        };
    }

    // Letterlike / variant / Greek homoglyph / accented Latin normalization
    let (mapped, force_italic, force_upright) = match ch {
        // Letterlike math symbols (holes in U+1D400 block)
        'ℎ' => ('h', true, false),
        'ℯ' => ('e', true, false),
        'ℊ' => ('g', true, false),
        'ℴ' => ('o', true, false),
        'ℓ' => ('l', true, false),
        'ℬ' => ('B', true, false),
        'ℰ' => ('E', true, false),
        'ℱ' => ('F', true, false),
        'ℋ' => ('H', true, false),
        'ℐ' => ('I', true, false),
        'ℒ' => ('L', true, false),
        'ℳ' => ('M', true, false),
        'ℛ' => ('R', true, false),
        'ℂ' => ('C', false, true),
        'ℍ' => ('H', false, true),
        'ℕ' => ('N', false, true),
        'ℙ' => ('P', false, true),
        'ℚ' => ('Q', false, true),
        'ℝ' => ('R', false, true),
        'ℤ' => ('Z', false, true),
        'ℜ' => ('R', false, true),
        'ℑ' => ('I', false, true),
        '℘' => ('p', true, false),
        // Uppercase Greek homoglyphs -> Latin capitals
        'Α' => ('A', false, false),
        'Β' => ('B', false, false),
        'Ε' => ('E', false, false),
        'Ζ' => ('Z', false, false),
        'Η' => ('H', false, false),
        'Ι' => ('I', false, false),
        'Κ' => ('K', false, false),
        'Μ' => ('M', false, false),
        'Ν' => ('N', false, false),
        'Ο' => ('O', false, false),
        'Ρ' => ('P', false, false),
        'Τ' => ('T', false, false),
        'Υ' => ('Y', false, false),
        'Χ' => ('X', false, false),
        // Greek symbol variants
        'ϵ' => ('ε', false, false),
        'ϑ' | 'ϴ' => ('θ', false, false),
        'ϰ' => ('κ', false, false),
        'ϖ' => ('π', false, false),
        'ϱ' => ('ρ', false, false),
        // Operator / punctuation synonyms
        '-' | '–' | '—' | '‐' | '‑' => ('−', false, true),
        '⋅' | '•' | '∙' => ('·', false, true),
        '\'' | '’' | '‘' => ('′', false, true),
        '"' | '”' | '“' => ('″', false, true),
        '⩽' => ('≤', false, true),
        '⩾' => ('≥', false, true),
        '∼' => ('~', false, true),
        '〈' | '⟨' | '⟪' => ('⟨', false, true),
        '〉' | '⟩' | '⟫' => ('⟩', false, true),
        '∣' => ('|', false, true),
        '‖' | '∥' => (ch, false, true),
        '∗' => ('*', false, true),
        '∶' => (':', false, true),
        'ˆ' => ('^', false, true),
        '˜' => ('~', false, true),
        '‾' => ('¯', false, true),
        '⟶' => ('→', false, true),
        '⟵' => ('←', false, true),
        '⟷' => ('↔', false, true),
        '⟹' => ('⇒', false, true),
        '⟸' => ('⇐', false, true),
        '⟺' => ('⇔', false, true),
        '⟼' => ('↦', false, true),
        // Common accented Latin letters
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' => ('A', false, false),
        'Ç' => ('C', false, false),
        'È' | 'É' | 'Ê' | 'Ë' => ('E', false, false),
        'Ì' | 'Í' | 'Î' | 'Ï' => ('I', false, false),
        'Ñ' => ('N', false, false),
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' => ('O', false, false),
        'Ù' | 'Ú' | 'Û' | 'Ü' => ('U', false, false),
        'Ý' => ('Y', false, false),
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => ('a', false, false),
        'ç' => ('c', false, false),
        'è' | 'é' | 'ê' | 'ë' => ('e', false, false),
        'ì' | 'í' | 'î' | 'ï' => ('i', false, false),
        'ñ' => ('n', false, false),
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => ('o', false, false),
        'ù' | 'ú' | 'û' | 'ü' => ('u', false, false),
        'ý' | 'ÿ' => ('y', false, false),
        c => (c, false, false),
    };

    NormalizedChar {
        ch: mapped,
        force_italic,
        force_upright,
        script: ScriptPosition::Normal,
    }
}

fn is_italicizable_math_ident(ch: char) -> bool {
    ch.is_ascii_alphabetic()
        || matches!(
            ch,
            'α' | 'β'
                | 'γ'
                | 'δ'
                | 'ε'
                | 'ζ'
                | 'η'
                | 'θ'
                | 'ι'
                | 'κ'
                | 'λ'
                | 'μ'
                | 'ν'
                | 'ξ'
                | 'ο'
                | 'π'
                | 'ρ'
                | 'ς'
                | 'σ'
                | 'τ'
                | 'υ'
                | 'φ'
                | 'ϕ'
                | 'χ'
                | 'ψ'
                | 'ω'
                | 'Γ'
                | 'Δ'
                | 'Θ'
                | 'Λ'
                | 'Ξ'
                | 'Π'
                | 'Σ'
                | 'Φ'
                | 'Ψ'
                | 'Ω'
                | 'ℏ'
        )
}

fn add_ellipse_subpath(p: &mut KvgPath, cx: f64, cy: f64, rx: f64, ry: f64) {
    let kx = rx * 0.552_284_749_8;
    let ky = ry * 0.552_284_749_8;
    p.move_to(cx + rx, cy);
    p.cubic_to(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry);
    p.cubic_to(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy);
    p.cubic_to(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry);
    p.cubic_to(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy);
    p.close();
}

fn add_circle_subpath(p: &mut KvgPath, cx: f64, cy: f64, r: f64) {
    add_ellipse_subpath(p, cx, cy, r, r);
}

fn add_dot_subpath(p: &mut KvgPath, cx: f64, cy: f64) {
    // Radius 0.48 self-fills cleanly under stroke_width >= 0.96 even with butt caps.
    add_circle_subpath(p, cx, cy, 0.48);
}

fn glyph_metrics(ch: char) -> GlyphMetrics {
    let m = |advance: f64, ascent: f64, descent: f64| GlyphMetrics {
        advance,
        ascent,
        descent,
    };
    match ch {
        // Uppercase Latin
        'A' => m(10.5, 14.0, 0.0),
        'B' => m(10.0, 14.0, 0.0),
        'C' => m(10.0, 14.2, 0.2),
        'D' => m(10.5, 14.0, 0.0),
        'E' => m(9.5, 14.0, 0.0),
        'F' => m(9.0, 14.0, 0.0),
        'G' => m(10.5, 14.2, 0.2),
        'H' => m(10.5, 14.0, 0.0),
        'I' => m(5.8, 14.0, 0.0),
        'J' => m(8.2, 14.0, 0.2),
        'K' => m(10.0, 14.0, 0.0),
        'L' => m(8.8, 14.0, 0.0),
        'M' => m(12.5, 14.0, 0.0),
        'N' => m(10.5, 14.0, 0.0),
        'O' => m(11.0, 14.2, 0.2),
        'P' => m(9.8, 14.0, 0.0),
        'Q' => m(11.2, 14.2, 1.2),
        'R' => m(10.0, 14.0, 0.0),
        'S' => m(9.5, 14.2, 0.2),
        'T' => m(9.8, 14.0, 0.0),
        'U' => m(10.5, 14.0, 0.2),
        'V' => m(10.0, 14.0, 0.0),
        'W' => m(13.4, 14.0, 0.0),
        'X' => m(9.8, 14.0, 0.0),
        'Y' => m(9.8, 14.0, 0.0),
        'Z' => m(9.5, 14.0, 0.0),

        // Lowercase Latin
        'a' => m(9.0, 9.6, 0.2),
        'b' => m(9.2, 14.0, 0.2),
        'c' => m(8.2, 9.6, 0.2),
        'd' => m(9.2, 14.0, 0.2),
        'e' => m(8.6, 9.6, 0.2),
        'f' => m(6.4, 14.2, 0.0),
        'g' => m(9.2, 9.6, 4.1),
        'h' => m(9.0, 14.0, 0.0),
        'i' => m(4.6, 13.2, 0.0),
        'j' => m(5.0, 13.2, 4.1),
        'k' => m(8.4, 14.0, 0.0),
        'l' => m(4.8, 14.0, 0.1),
        'm' => m(13.0, 9.6, 0.0),
        'n' => m(9.0, 9.6, 0.0),
        'o' => m(9.0, 9.6, 0.2),
        'p' => m(9.2, 9.6, 4.0),
        'q' => m(9.2, 9.6, 4.0),
        'r' => m(6.2, 9.6, 0.0),
        's' => m(7.8, 9.6, 0.2),
        't' => m(6.2, 12.8, 0.2),
        'u' => m(9.0, 9.5, 0.2),
        'v' => m(8.4, 9.5, 0.0),
        'w' => m(11.8, 9.5, 0.0),
        'x' => m(8.4, 9.5, 0.0),
        'y' => m(8.4, 9.5, 4.1),
        'z' => m(7.8, 9.5, 0.0),

        // Digits
        '0' => m(9.5, 14.2, 0.2),
        '1' => m(7.8, 14.0, 0.0),
        '2' => m(9.2, 14.2, 0.0),
        '3' => m(9.2, 14.2, 0.2),
        '4' => m(9.4, 14.0, 0.0),
        '5' => m(9.2, 14.0, 0.2),
        '6' => m(9.4, 14.2, 0.2),
        '7' => m(9.0, 14.0, 0.0),
        '8' => m(9.4, 14.2, 0.2),
        '9' => m(9.4, 14.2, 0.2),

        // Lowercase Greek
        'α' => m(9.8, 9.6, 0.2),
        'β' => m(9.6, 14.2, 4.0),
        'γ' => m(8.8, 9.6, 4.2),
        'δ' => m(9.0, 14.4, 0.2),
        'ε' => m(8.0, 9.6, 0.2),
        'ζ' => m(8.2, 14.0, 4.1),
        'η' => m(9.2, 9.6, 4.0),
        'θ' => m(9.2, 14.2, 0.2),
        'ι' => m(5.0, 9.5, 0.2),
        'κ' => m(8.8, 9.5, 0.0),
        'λ' => m(9.4, 14.2, 0.0),
        'μ' => m(9.6, 9.5, 4.0),
        'ν' => m(8.6, 9.5, 0.0),
        'ξ' => m(8.2, 14.0, 4.1),
        'ο' => m(9.0, 9.6, 0.2),
        'π' => m(10.2, 9.6, 0.2),
        'ρ' => m(9.0, 9.6, 4.0),
        'ς' => m(8.2, 9.6, 4.1),
        'σ' => m(9.8, 9.6, 0.2),
        'τ' => m(8.6, 9.5, 0.2),
        'υ' => m(8.8, 9.6, 0.2),
        'φ' => m(10.2, 9.6, 4.0),
        'ϕ' => m(9.8, 12.6, 4.0),
        'χ' => m(9.2, 9.8, 4.2),
        'ψ' => m(10.6, 13.6, 4.0),
        'ω' => m(11.6, 9.6, 0.2),

        // Uppercase Greek
        'Γ' => m(9.0, 14.0, 0.0),
        'Δ' => m(11.0, 14.0, 0.0),
        'Θ' => m(11.2, 14.2, 0.2),
        'Λ' => m(10.4, 14.0, 0.0),
        'Ξ' => m(9.8, 14.0, 0.0),
        'Π' => m(10.8, 14.0, 0.0),
        'Σ' => m(10.4, 14.0, 0.0),
        'Φ' => m(11.4, 14.0, 0.0),
        'Ψ' => m(11.4, 14.0, 0.0),
        'Ω' => m(11.6, 14.2, 0.0),
        'ℏ' => m(9.2, 14.0, 0.0),

        // Big Operators
        '∑' | '∏' => m(13.4, 15.2, 5.2),
        '∫' => m(9.2, 16.0, 6.0),
        '∮' => m(10.2, 16.0, 6.0),

        // Delimiters
        '(' | ')' => m(6.2, 14.8, 3.0),
        '[' | ']' => m(5.8, 14.8, 3.0),
        '{' | '}' => m(6.8, 14.8, 3.0),
        '|' => m(4.6, 14.8, 3.0),
        '‖' | '∥' => m(6.6, 14.8, 3.0),
        '⟨' | '⟩' | '⌈' | '⌉' | '⌊' | '⌋' => m(6.4, 14.8, 3.0),
        '/' | '\\' => m(7.8, 14.5, 2.5),

        // Binary / Relational / Logic / Set Operators
        '+' | '−' | '=' | '÷' | '≡' | '±' | '∓' => m(10.5, 10.5, 0.4),
        '≠' => m(10.5, 10.8, 0.6),
        '≈' | '≃' | '≅' | '~' => m(10.8, 9.6, 0.4),
        '×' => m(10.0, 9.2, 0.4),
        '·' | '∘' => m(5.4, 7.0, 0.0),
        '<' | '>' | '≤' | '≥' => m(10.2, 10.5, 0.4),
        '≪' | '≫' => m(13.2, 10.0, 0.4),
        '∞' => m(13.6, 9.0, 0.0),
        '∂' => m(9.4, 14.2, 0.2),
        '∇' => m(11.2, 14.0, 0.0),
        '√' => m(10.0, 14.5, 0.2),
        '→' | '←' | '⇒' | '⇐' | '↦' => m(13.0, 9.5, 0.4),
        '↔' | '⇔' => m(13.6, 9.5, 0.4),
        '↑' | '↓' => m(8.2, 13.5, 1.5),
        '∈' | '∉' | '∋' | '⊂' | '⊃' | '⊆' | '⊇' | '∪' | '∩' | '∅' | '⊕' | '⊗' => {
            m(10.2, 10.5, 0.6)
        }
        '∖' => m(7.8, 11.0, 0.5),
        '∀' => m(10.6, 14.0, 0.0),
        '∃' | '∄' => m(9.8, 14.0, 0.0),
        '¬' | '∧' | '∨' => m(10.0, 10.0, 0.4),
        '⊥' => m(10.4, 11.5, 0.0),
        '∠' => m(10.6, 11.5, 0.4),
        '∝' => m(11.2, 8.8, 0.4),

        // Punctuation & Miscellaneous
        ',' => m(4.4, 2.0, 3.0),
        '.' => m(4.4, 2.0, 0.0),
        ':' => m(4.8, 8.8, 0.0),
        ';' => m(4.8, 8.8, 3.0),
        '!' => m(4.8, 14.0, 0.0),
        '?' => m(8.2, 14.2, 0.0),
        '′' => m(4.2, 14.2, 0.0),
        '″' => m(6.8, 14.2, 0.0),
        '°' => m(6.2, 14.2, 0.0),
        '^' => m(8.2, 13.8, 0.0),
        '_' => m(8.8, 1.0, 1.5),
        '*' => m(8.4, 11.0, 0.0),
        '¯' => m(9.0, 13.5, 0.0),
        '˙' => m(4.6, 13.0, 0.0),
        '¨' => m(7.2, 13.0, 0.0),
        '…' | '⋯' => m(12.2, 6.0, 0.0),
        '%' => m(11.8, 14.0, 0.2),
        '&' => m(10.6, 14.0, 0.2),
        '#' => m(10.4, 13.0, 0.0),
        '@' => m(12.4, 13.0, 1.0),
        _ => m(5.4, 7.0, 0.0),
    }
}

fn glyph_uppercase_latin(ch: char) -> Option<KvgPath> {
    let mut p = KvgPath::default();
    match ch {
        'A' => {
            p.move_to(1.0, 0.0);
            p.line_to(5.25, -14.0);
            p.line_to(9.5, 0.0);
            p.move_to(2.5, -4.6);
            p.line_to(8.0, -4.6);
        }
        'B' => {
            p.move_to(1.5, 0.0);
            p.line_to(1.5, -14.0);
            p.line_to(5.4, -14.0);
            p.cubic_to(8.5, -14.0, 8.5, -7.4, 5.4, -7.4);
            p.line_to(1.5, -7.4);
            p.move_to(5.4, -7.4);
            p.cubic_to(9.2, -7.4, 9.2, 0.0, 5.6, 0.0);
            p.line_to(1.5, 0.0);
        }
        'C' => {
            p.move_to(8.8, -11.4);
            p.cubic_to(7.8, -13.6, 6.0, -14.2, 4.6, -14.2);
            p.cubic_to(1.8, -14.2, 1.0, -11.2, 1.0, -7.0);
            p.cubic_to(1.0, -2.8, 1.8, 0.2, 4.6, 0.2);
            p.cubic_to(6.2, 0.2, 7.8, -0.5, 8.8, -2.6);
        }
        'D' => {
            p.move_to(1.5, 0.0);
            p.line_to(1.5, -14.0);
            p.line_to(4.6, -14.0);
            p.cubic_to(8.8, -14.0, 9.4, -10.5, 9.4, -7.0);
            p.cubic_to(9.4, -3.5, 8.8, 0.0, 4.6, 0.0);
            p.close();
        }
        'E' => {
            p.move_to(8.3, -14.0);
            p.line_to(1.5, -14.0);
            p.line_to(1.5, 0.0);
            p.line_to(8.5, 0.0);
            p.move_to(1.5, -7.2);
            p.line_to(7.2, -7.2);
        }
        'F' => {
            p.move_to(8.2, -14.0);
            p.line_to(1.5, -14.0);
            p.line_to(1.5, 0.0);
            p.move_to(1.5, -7.2);
            p.line_to(7.0, -7.2);
        }
        'G' => {
            p.move_to(9.0, -11.4);
            p.cubic_to(8.0, -13.6, 6.2, -14.2, 4.8, -14.2);
            p.cubic_to(1.8, -14.2, 1.0, -11.2, 1.0, -7.0);
            p.cubic_to(1.0, -2.6, 2.0, 0.2, 5.2, 0.2);
            p.cubic_to(7.2, 0.2, 8.6, -0.8, 9.2, -2.4);
            p.line_to(9.2, -6.5);
            p.line_to(5.4, -6.5);
        }
        'H' => {
            p.move_to(1.5, -14.0);
            p.line_to(1.5, 0.0);
            p.move_to(9.0, -14.0);
            p.line_to(9.0, 0.0);
            p.move_to(1.5, -7.2);
            p.line_to(9.0, -7.2);
        }
        'I' => {
            p.move_to(2.9, -14.0);
            p.line_to(2.9, 0.0);
            p.move_to(1.1, -14.0);
            p.line_to(4.7, -14.0);
            p.move_to(1.1, 0.0);
            p.line_to(4.7, 0.0);
        }
        'J' => {
            p.move_to(3.0, -14.0);
            p.line_to(7.2, -14.0);
            p.move_to(6.2, -14.0);
            p.line_to(6.2, -3.8);
            p.cubic_to(6.2, -0.5, 4.6, 0.2, 3.0, 0.2);
            p.quad_to(1.2, 0.2, 1.0, -1.8);
        }
        'K' => {
            p.move_to(1.5, -14.0);
            p.line_to(1.5, 0.0);
            p.move_to(8.8, -14.0);
            p.line_to(1.5, -6.2);
            p.move_to(3.8, -8.7);
            p.line_to(9.0, 0.0);
        }
        'L' => {
            p.move_to(1.5, -14.0);
            p.line_to(1.5, 0.0);
            p.line_to(8.0, 0.0);
        }
        'M' => {
            p.move_to(1.4, 0.0);
            p.line_to(1.4, -14.0);
            p.line_to(6.25, -3.5);
            p.line_to(11.1, -14.0);
            p.line_to(11.1, 0.0);
        }
        'N' => {
            p.move_to(1.5, 0.0);
            p.line_to(1.5, -14.0);
            p.line_to(9.0, 0.0);
            p.line_to(9.0, -14.0);
        }
        'O' => add_ellipse_subpath(&mut p, 5.5, -7.0, 4.3, 7.1),
        'P' => {
            p.move_to(1.5, 0.0);
            p.line_to(1.5, -14.0);
            p.line_to(5.6, -14.0);
            p.cubic_to(9.0, -14.0, 9.0, -6.8, 5.6, -6.8);
            p.line_to(1.5, -6.8);
        }
        'Q' => {
            add_ellipse_subpath(&mut p, 5.5, -7.0, 4.3, 7.1);
            p.move_to(6.3, -3.0);
            p.line_to(10.0, 1.0);
        }
        'R' => {
            p.move_to(1.5, 0.0);
            p.line_to(1.5, -14.0);
            p.line_to(5.5, -14.0);
            p.cubic_to(8.8, -14.0, 8.8, -7.0, 5.5, -7.0);
            p.line_to(1.5, -7.0);
            p.move_to(5.4, -7.0);
            p.line_to(9.0, 0.0);
        }
        'S' => {
            p.move_to(8.2, -11.6);
            p.cubic_to(7.6, -13.8, 5.8, -14.2, 4.4, -14.2);
            p.cubic_to(2.0, -14.2, 1.2, -12.6, 1.2, -10.8);
            p.cubic_to(1.2, -8.4, 3.4, -7.8, 5.2, -7.2);
            p.cubic_to(7.6, -6.4, 8.6, -5.2, 8.6, -3.3);
            p.cubic_to(8.6, -0.8, 6.6, 0.2, 4.4, 0.2);
            p.cubic_to(2.4, 0.2, 1.2, -0.8, 1.0, -2.5);
        }
        'T' => {
            p.move_to(0.8, -14.0);
            p.line_to(9.0, -14.0);
            p.move_to(4.9, -14.0);
            p.line_to(4.9, 0.0);
        }
        'U' => {
            p.move_to(1.5, -14.0);
            p.line_to(1.5, -4.5);
            p.cubic_to(1.5, -0.5, 3.2, 0.2, 5.25, 0.2);
            p.cubic_to(7.3, 0.2, 9.0, -0.5, 9.0, -4.5);
            p.line_to(9.0, -14.0);
        }
        'V' => {
            p.move_to(1.0, -14.0);
            p.line_to(5.0, 0.0);
            p.line_to(9.0, -14.0);
        }
        'W' => {
            p.move_to(0.9, -14.0);
            p.line_to(3.6, 0.0);
            p.line_to(6.7, -9.5);
            p.line_to(9.8, 0.0);
            p.line_to(12.5, -14.0);
        }
        'X' => {
            p.move_to(1.2, -14.0);
            p.line_to(8.6, 0.0);
            p.move_to(8.6, -14.0);
            p.line_to(1.2, 0.0);
        }
        'Y' => {
            p.move_to(1.0, -14.0);
            p.line_to(4.9, -6.8);
            p.line_to(8.8, -14.0);
            p.move_to(4.9, -6.8);
            p.line_to(4.9, 0.0);
        }
        'Z' => {
            p.move_to(1.2, -14.0);
            p.line_to(8.3, -14.0);
            p.line_to(1.2, 0.0);
            p.line_to(8.5, 0.0);
        }
        _ => return None,
    }
    Some(p)
}

fn glyph_lowercase_latin(ch: char) -> Option<KvgPath> {
    let mut p = KvgPath::default();
    match ch {
        'a' => {
            p.move_to(7.5, -6.8);
            p.cubic_to(7.1, -9.0, 5.6, -9.6, 4.2, -9.6);
            p.cubic_to(1.8, -9.6, 1.0, -7.5, 1.0, -4.8);
            p.cubic_to(1.0, -2.0, 1.8, 0.2, 4.2, 0.2);
            p.cubic_to(5.8, 0.2, 7.1, -0.8, 7.5, -2.8);
            p.move_to(7.5, -9.5);
            p.line_to(7.5, -1.0);
            p.quad_to(7.5, 0.1, 8.3, 0.0);
        }
        'b' => {
            p.move_to(1.5, -14.0);
            p.line_to(1.5, 0.0);
            p.move_to(1.5, -7.0);
            p.cubic_to(2.2, -9.2, 3.8, -9.6, 5.0, -9.6);
            p.cubic_to(7.4, -9.6, 8.2, -7.4, 8.2, -4.8);
            p.cubic_to(8.2, -2.0, 7.4, 0.2, 5.0, 0.2);
            p.cubic_to(3.6, 0.2, 2.2, -0.5, 1.5, -2.2);
        }
        'c' => {
            p.move_to(7.2, -7.5);
            p.cubic_to(6.6, -9.2, 5.4, -9.6, 4.2, -9.6);
            p.cubic_to(1.8, -9.6, 1.0, -7.5, 1.0, -4.75);
            p.cubic_to(1.0, -2.0, 1.8, 0.2, 4.2, 0.2);
            p.cubic_to(5.6, 0.2, 6.7, -0.5, 7.3, -2.0);
        }
        'd' => {
            p.move_to(7.7, -14.0);
            p.line_to(7.7, 0.0);
            p.move_to(7.7, -7.0);
            p.cubic_to(7.0, -9.2, 5.4, -9.6, 4.2, -9.6);
            p.cubic_to(1.8, -9.6, 1.0, -7.4, 1.0, -4.8);
            p.cubic_to(1.0, -2.0, 1.8, 0.2, 4.2, 0.2);
            p.cubic_to(5.6, 0.2, 7.0, -0.5, 7.7, -2.2);
        }
        'e' => {
            p.move_to(1.1, -5.0);
            p.line_to(7.7, -5.0);
            p.cubic_to(7.8, -7.8, 6.5, -9.6, 4.4, -9.6);
            p.cubic_to(2.0, -9.6, 1.0, -7.5, 1.0, -4.8);
            p.cubic_to(1.0, -1.8, 2.1, 0.2, 4.6, 0.2);
            p.cubic_to(6.0, 0.2, 7.0, -0.4, 7.6, -1.6);
        }
        'f' => {
            p.move_to(5.8, -13.4);
            p.cubic_to(5.0, -14.2, 3.4, -14.2, 2.8, -12.4);
            p.line_to(2.8, 0.0);
            p.move_to(0.8, -9.2);
            p.line_to(5.4, -9.2);
        }
        'g' => {
            p.move_to(7.6, -6.8);
            p.cubic_to(7.0, -9.1, 5.5, -9.6, 4.2, -9.6);
            p.cubic_to(1.8, -9.6, 1.0, -7.5, 1.0, -4.8);
            p.cubic_to(1.0, -2.2, 1.8, -0.1, 4.2, -0.1);
            p.cubic_to(5.6, -0.1, 7.0, -0.9, 7.6, -2.8);
            p.move_to(7.6, -9.5);
            p.line_to(7.6, 1.0);
            p.cubic_to(7.6, 3.4, 6.2, 4.1, 4.2, 4.1);
            p.cubic_to(2.6, 4.1, 1.6, 3.4, 1.3, 2.3);
        }
        'h' => {
            p.move_to(1.5, -14.0);
            p.line_to(1.5, 0.0);
            p.move_to(1.5, -6.5);
            p.cubic_to(2.2, -9.0, 3.8, -9.6, 5.2, -9.6);
            p.cubic_to(6.8, -9.6, 7.6, -8.5, 7.6, -6.4);
            p.line_to(7.6, 0.0);
        }
        'i' => {
            p.move_to(2.3, -9.3);
            p.line_to(2.3, 0.0);
            add_dot_subpath(&mut p, 2.3, -12.6);
        }
        'j' => {
            p.move_to(3.1, -9.3);
            p.line_to(3.1, 1.2);
            p.cubic_to(3.1, 3.5, 2.1, 4.1, 0.7, 3.8);
            add_dot_subpath(&mut p, 3.1, -12.6);
        }
        'k' => {
            p.move_to(1.5, -14.0);
            p.line_to(1.5, 0.0);
            p.move_to(7.3, -9.5);
            p.line_to(1.5, -4.2);
            p.move_to(3.5, -6.0);
            p.line_to(7.6, 0.0);
        }
        'l' => {
            p.move_to(2.2, -14.0);
            p.line_to(2.2, -1.2);
            p.quad_to(2.2, 0.1, 3.7, 0.0);
        }
        'm' => {
            p.move_to(1.4, -9.5);
            p.line_to(1.4, 0.0);
            p.move_to(1.4, -6.8);
            p.cubic_to(2.0, -9.0, 3.2, -9.6, 4.3, -9.6);
            p.cubic_to(5.8, -9.6, 6.5, -8.5, 6.5, -6.5);
            p.line_to(6.5, 0.0);
            p.move_to(6.5, -6.8);
            p.cubic_to(7.1, -9.0, 8.3, -9.6, 9.4, -9.6);
            p.cubic_to(10.9, -9.6, 11.6, -8.5, 11.6, -6.5);
            p.line_to(11.6, 0.0);
        }
        'n' => {
            p.move_to(1.5, -9.5);
            p.line_to(1.5, 0.0);
            p.move_to(1.5, -6.8);
            p.cubic_to(2.2, -9.0, 3.8, -9.6, 5.2, -9.6);
            p.cubic_to(6.8, -9.6, 7.6, -8.5, 7.6, -6.4);
            p.line_to(7.6, 0.0);
        }
        'o' => add_ellipse_subpath(&mut p, 4.5, -4.75, 3.5, 4.85),
        'p' => {
            p.move_to(1.5, -9.5);
            p.line_to(1.5, 4.0);
            p.move_to(1.5, -7.0);
            p.cubic_to(2.2, -9.2, 3.8, -9.6, 5.0, -9.6);
            p.cubic_to(7.4, -9.6, 8.2, -7.4, 8.2, -4.8);
            p.cubic_to(8.2, -2.0, 7.4, 0.2, 5.0, 0.2);
            p.cubic_to(3.6, 0.2, 2.2, -0.5, 1.5, -2.2);
        }
        'q' => {
            p.move_to(7.7, -9.5);
            p.line_to(7.7, 4.0);
            p.move_to(7.7, -7.0);
            p.cubic_to(7.0, -9.2, 5.4, -9.6, 4.2, -9.6);
            p.cubic_to(1.8, -9.6, 1.0, -7.4, 1.0, -4.8);
            p.cubic_to(1.0, -2.0, 1.8, 0.2, 4.2, 0.2);
            p.cubic_to(5.6, 0.2, 7.0, -0.5, 7.7, -2.2);
        }
        'r' => {
            p.move_to(1.5, -9.5);
            p.line_to(1.5, 0.0);
            p.move_to(1.5, -6.5);
            p.cubic_to(2.2, -8.8, 3.6, -9.6, 5.4, -9.4);
        }
        's' => {
            p.move_to(6.6, -7.8);
            p.cubic_to(6.2, -9.2, 5.0, -9.6, 3.8, -9.6);
            p.cubic_to(2.0, -9.6, 1.1, -8.6, 1.1, -7.3);
            p.cubic_to(1.1, -5.8, 2.7, -5.3, 4.1, -4.8);
            p.cubic_to(5.8, -4.3, 6.8, -3.5, 6.8, -2.1);
            p.cubic_to(6.8, -0.5, 5.4, 0.2, 3.8, 0.2);
            p.cubic_to(2.2, 0.2, 1.2, -0.4, 0.9, -1.6);
        }
        't' => {
            p.move_to(2.7, -12.8);
            p.line_to(2.7, -1.8);
            p.cubic_to(2.7, -0.2, 3.6, 0.2, 5.2, 0.0);
            p.move_to(0.8, -9.2);
            p.line_to(5.3, -9.2);
        }
        'u' => {
            p.move_to(1.5, -9.5);
            p.line_to(1.5, -3.0);
            p.cubic_to(1.5, -0.6, 2.7, 0.2, 4.3, 0.2);
            p.cubic_to(5.8, 0.2, 6.9, -0.8, 7.5, -2.6);
            p.move_to(7.5, -9.5);
            p.line_to(7.5, 0.0);
        }
        'v' => {
            p.move_to(1.0, -9.5);
            p.line_to(4.2, 0.0);
            p.line_to(7.4, -9.5);
        }
        'w' => {
            p.move_to(0.9, -9.5);
            p.line_to(3.2, 0.0);
            p.line_to(5.9, -7.0);
            p.line_to(8.6, 0.0);
            p.line_to(10.9, -9.5);
        }
        'x' => {
            p.move_to(1.2, -9.5);
            p.line_to(7.2, 0.0);
            p.move_to(7.2, -9.5);
            p.line_to(1.2, 0.0);
        }
        'y' => {
            p.move_to(1.0, -9.5);
            p.line_to(4.2, -0.2);
            p.move_to(7.4, -9.5);
            p.line_to(3.3, 1.8);
            p.cubic_to(2.6, 3.6, 1.9, 4.1, 0.8, 3.9);
        }
        'z' => {
            p.move_to(1.2, -9.5);
            p.line_to(6.7, -9.5);
            p.line_to(1.1, 0.0);
            p.line_to(6.9, 0.0);
        }
        _ => return None,
    }
    Some(p)
}

fn glyph_digit(ch: char) -> Option<KvgPath> {
    let mut p = KvgPath::default();
    match ch {
        '0' => add_ellipse_subpath(&mut p, 4.75, -7.0, 3.6, 7.1),
        '1' => {
            p.move_to(1.6, -11.4);
            p.line_to(4.3, -14.0);
            p.line_to(4.3, 0.0);
            p.move_to(1.8, 0.0);
            p.line_to(6.8, 0.0);
        }
        '2' => {
            p.move_to(1.3, -10.8);
            p.cubic_to(1.5, -13.2, 3.0, -14.2, 4.8, -14.2);
            p.cubic_to(7.0, -14.2, 8.0, -12.6, 8.0, -10.4);
            p.cubic_to(8.0, -8.0, 6.2, -6.0, 1.2, 0.0);
            p.line_to(8.4, 0.0);
        }
        '3' => {
            p.move_to(1.5, -11.8);
            p.cubic_to(2.2, -13.6, 3.4, -14.2, 4.8, -14.2);
            p.cubic_to(6.8, -14.2, 7.8, -12.8, 7.8, -10.9);
            p.cubic_to(7.8, -8.8, 6.4, -7.5, 3.8, -7.5);
            p.cubic_to(6.8, -7.5, 8.2, -6.0, 8.2, -3.7);
            p.cubic_to(8.2, -1.2, 6.6, 0.2, 4.5, 0.2);
            p.cubic_to(2.6, 0.2, 1.5, -0.8, 1.1, -2.2);
        }
        '4' => {
            p.move_to(6.6, 0.0);
            p.line_to(6.6, -14.0);
            p.line_to(0.9, -4.5);
            p.line_to(8.6, -4.5);
        }
        '5' => {
            p.move_to(7.8, -14.0);
            p.line_to(2.0, -14.0);
            p.line_to(1.5, -8.2);
            p.cubic_to(2.4, -9.0, 3.5, -9.4, 4.8, -9.4);
            p.cubic_to(7.2, -9.4, 8.2, -7.5, 8.2, -4.8);
            p.cubic_to(8.2, -1.6, 6.6, 0.2, 4.4, 0.2);
            p.cubic_to(2.6, 0.2, 1.5, -0.7, 1.1, -2.1);
        }
        '6' => {
            p.move_to(7.8, -12.2);
            p.cubic_to(7.2, -13.8, 6.0, -14.2, 4.8, -14.2);
            p.cubic_to(2.0, -14.2, 1.1, -10.8, 1.1, -6.2);
            p.cubic_to(1.1, -1.8, 2.4, 0.2, 4.8, 0.2);
            p.cubic_to(7.1, 0.2, 8.2, -1.6, 8.2, -4.2);
            p.cubic_to(8.2, -6.8, 7.0, -8.4, 4.8, -8.4);
            p.cubic_to(2.8, -8.4, 1.6, -7.2, 1.2, -5.2);
        }
        '7' => {
            p.move_to(1.1, -14.0);
            p.line_to(8.2, -14.0);
            p.cubic_to(6.2, -9.8, 4.2, -5.0, 3.2, 0.0);
        }
        '8' => {
            p.move_to(4.7, -7.5);
            p.cubic_to(2.4, -7.5, 1.5, -9.0, 1.5, -11.0);
            p.cubic_to(1.5, -13.0, 2.8, -14.2, 4.7, -14.2);
            p.cubic_to(6.6, -14.2, 7.9, -13.0, 7.9, -11.0);
            p.cubic_to(7.9, -9.0, 7.0, -7.5, 4.7, -7.5);
            p.cubic_to(2.0, -7.5, 1.1, -5.8, 1.1, -3.7);
            p.cubic_to(1.1, -1.2, 2.6, 0.2, 4.7, 0.2);
            p.cubic_to(6.8, 0.2, 8.3, -1.2, 8.3, -3.7);
            p.cubic_to(8.3, -5.8, 7.4, -7.5, 4.7, -7.5);
        }
        '9' => {
            p.move_to(1.6, -1.8);
            p.cubic_to(2.2, -0.2, 3.4, 0.2, 4.6, 0.2);
            p.cubic_to(7.4, 0.2, 8.3, -3.2, 8.3, -7.8);
            p.cubic_to(8.3, -12.2, 7.0, -14.2, 4.6, -14.2);
            p.cubic_to(2.3, -14.2, 1.2, -12.4, 1.2, -9.8);
            p.cubic_to(1.2, -7.2, 2.4, -5.6, 4.6, -5.6);
            p.cubic_to(6.6, -5.6, 7.8, -6.8, 8.2, -8.8);
        }
        _ => return None,
    }
    Some(p)
}

fn glyph_greek(ch: char) -> Option<KvgPath> {
    let mut p = KvgPath::default();
    match ch {
        // Lowercase Greek
        'α' => {
            p.move_to(8.5, -9.2);
            p.cubic_to(7.5, -4.0, 5.8, 0.2, 3.4, 0.2);
            p.cubic_to(1.6, 0.2, 0.9, -1.8, 0.9, -4.6);
            p.cubic_to(0.9, -7.6, 2.1, -9.6, 4.0, -9.6);
            p.cubic_to(6.0, -9.6, 6.9, -5.2, 7.6, -1.8);
            p.cubic_to(8.0, -0.2, 8.5, 0.2, 9.1, -0.2);
        }
        'β' => {
            p.move_to(1.5, 4.0);
            p.line_to(1.5, -10.5);
            p.cubic_to(1.5, -13.2, 3.0, -14.2, 5.0, -14.2);
            p.cubic_to(7.0, -14.2, 8.0, -12.8, 8.0, -11.0);
            p.cubic_to(8.0, -9.0, 6.6, -7.8, 4.0, -7.6);
            p.cubic_to(7.0, -7.4, 8.6, -5.6, 8.6, -3.4);
            p.cubic_to(8.6, -0.8, 6.8, 0.2, 4.6, 0.2);
            p.cubic_to(3.2, 0.2, 2.2, -0.4, 1.6, -1.4);
        }
        'γ' => {
            p.move_to(0.8, -7.8);
            p.cubic_to(1.4, -9.6, 2.8, -9.6, 3.6, -7.2);
            p.cubic_to(4.4, -4.6, 5.0, -0.2, 5.0, 2.2);
            p.cubic_to(5.0, 3.8, 4.6, 4.2, 4.2, 4.2);
            p.cubic_to(3.7, 4.2, 3.6, 3.2, 4.2, 0.8);
            p.cubic_to(5.2, -2.8, 6.8, -6.8, 8.0, -9.5);
        }
        'δ' => {
            p.move_to(7.4, -12.8);
            p.cubic_to(6.4, -14.2, 4.6, -14.4, 3.2, -13.4);
            p.cubic_to(1.8, -12.4, 2.2, -10.6, 4.2, -9.4);
            p.cubic_to(6.8, -7.8, 8.0, -6.0, 8.0, -3.8);
            p.cubic_to(8.0, -1.2, 6.4, 0.2, 4.3, 0.2);
            p.cubic_to(2.0, 0.2, 1.0, -1.6, 1.0, -4.2);
            p.cubic_to(1.0, -6.8, 2.4, -8.8, 5.0, -8.8);
        }
        'ε' => {
            p.move_to(6.8, -8.2);
            p.cubic_to(6.0, -9.4, 4.6, -9.6, 3.4, -9.6);
            p.cubic_to(1.6, -9.6, 1.0, -8.2, 1.0, -6.9);
            p.cubic_to(1.0, -5.6, 2.2, -4.9, 4.8, -4.9);
            p.cubic_to(2.0, -4.9, 0.9, -4.0, 0.9, -2.4);
            p.cubic_to(0.9, -0.6, 2.2, 0.2, 4.2, 0.2);
            p.cubic_to(5.8, 0.2, 6.8, -0.5, 7.2, -1.6);
        }
        'ζ' => {
            p.move_to(2.6, -14.0);
            p.cubic_to(1.8, -13.0, 2.8, -11.8, 4.6, -12.0);
            p.cubic_to(6.2, -12.2, 7.2, -12.8, 7.4, -13.2);
            p.cubic_to(4.0, -10.8, 1.2, -7.5, 1.2, -4.0);
            p.cubic_to(1.2, -1.0, 2.8, 0.0, 5.0, 0.0);
            p.cubic_to(6.8, 0.0, 7.5, 1.0, 7.2, 2.4);
            p.cubic_to(6.9, 3.6, 5.6, 4.1, 4.2, 3.8);
        }
        'η' => {
            p.move_to(0.8, -7.8);
            p.quad_to(1.5, -9.5, 2.2, -9.5);
            p.line_to(2.2, 0.0);
            p.move_to(2.2, -6.8);
            p.cubic_to(3.0, -9.0, 4.6, -9.6, 6.0, -9.6);
            p.cubic_to(7.4, -9.6, 8.0, -8.4, 8.0, -6.0);
            p.line_to(8.0, 4.0);
        }
        'θ' => {
            add_ellipse_subpath(&mut p, 4.6, -7.0, 3.4, 7.1);
            p.move_to(1.3, -7.0);
            p.line_to(7.9, -7.0);
        }
        'ι' => {
            p.move_to(2.4, -9.5);
            p.line_to(2.4, -1.4);
            p.cubic_to(2.4, -0.1, 3.1, 0.2, 4.2, -0.4);
        }
        'κ' => {
            p.move_to(1.5, -9.5);
            p.line_to(1.5, 0.0);
            p.move_to(7.6, -9.3);
            p.cubic_to(5.4, -8.6, 3.2, -6.6, 1.5, -4.4);
            p.move_to(3.5, -5.8);
            p.cubic_to(5.0, -3.2, 6.4, -0.4, 8.0, 0.0);
        }
        'λ' => {
            p.move_to(1.8, -13.4);
            p.cubic_to(2.6, -14.2, 3.6, -13.8, 4.2, -12.0);
            p.line_to(8.2, 0.0);
            p.move_to(4.9, -6.4);
            p.line_to(1.0, 0.0);
        }
        'μ' => {
            p.move_to(1.6, -9.5);
            p.line_to(1.6, 4.0);
            p.move_to(1.6, -3.0);
            p.cubic_to(1.6, -0.5, 2.8, 0.2, 4.6, 0.2);
            p.cubic_to(6.2, 0.2, 7.2, -0.8, 7.7, -2.6);
            p.move_to(7.7, -9.5);
            p.line_to(7.7, -1.2);
            p.cubic_to(7.7, -0.1, 8.3, 0.2, 9.0, -0.2);
        }
        'ν' => {
            p.move_to(0.9, -9.4);
            p.line_to(2.0, -9.4);
            p.line_to(3.2, 0.0);
            p.cubic_to(5.4, -2.2, 7.4, -5.8, 7.8, -9.5);
        }
        'ξ' => {
            p.move_to(2.6, -14.0);
            p.cubic_to(1.8, -13.2, 2.6, -12.2, 4.6, -12.2);
            p.line_to(7.0, -12.4);
            p.move_to(4.6, -12.2);
            p.cubic_to(2.2, -11.4, 1.6, -9.6, 2.2, -8.2);
            p.cubic_to(2.8, -7.0, 4.6, -6.6, 6.4, -6.6);
            p.cubic_to(2.8, -6.6, 1.1, -4.8, 1.1, -2.6);
            p.cubic_to(1.1, -0.6, 2.8, 0.0, 5.0, 0.0);
            p.cubic_to(6.8, 0.0, 7.5, 1.0, 7.2, 2.4);
            p.cubic_to(6.9, 3.6, 5.6, 4.1, 4.2, 3.8);
        }
        'ο' => add_ellipse_subpath(&mut p, 4.5, -4.75, 3.5, 4.85),
        'π' => {
            p.move_to(0.6, -8.2);
            p.quad_to(1.4, -9.5, 2.8, -9.5);
            p.line_to(9.4, -9.5);
            p.move_to(3.3, -9.5);
            p.cubic_to(3.2, -5.5, 2.8, -2.2, 2.1, 0.0);
            p.move_to(7.1, -9.5);
            p.line_to(7.1, -1.6);
            p.cubic_to(7.1, -0.2, 7.8, 0.2, 9.0, -0.3);
        }
        'ρ' => {
            p.move_to(1.4, 4.0);
            p.line_to(1.4, -4.8);
            p.cubic_to(1.4, -7.8, 2.8, -9.6, 5.0, -9.6);
            p.cubic_to(7.2, -9.6, 8.2, -7.8, 8.2, -4.8);
            p.cubic_to(8.2, -1.8, 7.0, 0.2, 4.8, 0.2);
            p.cubic_to(3.0, 0.2, 1.8, -0.8, 1.4, -2.6);
        }
        'ς' => {
            p.move_to(6.8, -7.8);
            p.cubic_to(6.2, -9.2, 5.0, -9.6, 3.8, -9.6);
            p.cubic_to(1.8, -9.6, 1.0, -7.5, 1.0, -4.8);
            p.cubic_to(1.0, -1.8, 2.4, -0.2, 4.8, 0.0);
            p.cubic_to(6.4, 0.2, 7.1, 1.2, 6.8, 2.5);
            p.cubic_to(6.5, 3.6, 5.4, 4.1, 4.2, 3.8);
        }
        'σ' => {
            add_ellipse_subpath(&mut p, 4.4, -4.75, 3.3, 4.85);
            p.move_to(4.4, -9.6);
            p.line_to(9.2, -9.6);
        }
        'τ' => {
            p.move_to(0.6, -8.4);
            p.quad_to(1.4, -9.5, 2.8, -9.5);
            p.line_to(8.0, -9.5);
            p.move_to(4.6, -9.5);
            p.line_to(4.6, -1.6);
            p.cubic_to(4.6, -0.1, 5.4, 0.2, 6.6, -0.3);
        }
        'υ' => {
            p.move_to(0.9, -7.8);
            p.cubic_to(1.4, -9.5, 2.6, -9.5, 2.6, -7.6);
            p.line_to(2.6, -3.2);
            p.cubic_to(2.6, -0.6, 3.6, 0.2, 5.2, 0.2);
            p.cubic_to(7.2, 0.2, 8.0, -2.0, 8.0, -5.6);
            p.cubic_to(8.0, -7.8, 7.5, -9.2, 6.6, -9.6);
        }
        'φ' => {
            p.move_to(3.6, -9.4);
            p.cubic_to(1.6, -8.4, 1.0, -6.2, 1.0, -4.0);
            p.cubic_to(1.0, -1.4, 2.6, 0.2, 4.8, 0.2);
            p.cubic_to(7.4, 0.2, 9.2, -2.0, 9.2, -5.2);
            p.cubic_to(9.2, -8.0, 7.8, -9.6, 6.4, -9.6);
            p.cubic_to(5.2, -9.6, 4.8, -8.0, 4.4, -4.6);
            p.line_to(3.6, 4.0);
        }
        'ϕ' => {
            add_ellipse_subpath(&mut p, 4.9, -4.8, 3.7, 4.7);
            p.move_to(4.9, -12.6);
            p.line_to(4.9, 4.0);
        }
        'χ' => {
            p.move_to(8.2, -9.5);
            p.line_to(1.0, 4.0);
            p.move_to(1.0, -8.4);
            p.cubic_to(1.8, -9.8, 2.8, -9.6, 3.6, -7.0);
            p.line_to(5.8, 1.4);
            p.cubic_to(6.6, 3.8, 7.6, 4.2, 8.4, 2.8);
        }
        'ψ' => {
            p.move_to(0.9, -7.8);
            p.cubic_to(1.5, -9.6, 2.4, -9.4, 2.4, -7.2);
            p.line_to(2.4, -3.4);
            p.cubic_to(2.4, -0.6, 3.8, 0.2, 5.5, 0.2);
            p.cubic_to(7.4, 0.2, 9.4, -1.6, 9.6, -6.4);
            p.cubic_to(9.7, -8.4, 9.2, -9.5, 8.4, -9.5);
            p.move_to(5.5, -13.6);
            p.line_to(5.5, 4.0);
        }
        'ω' => {
            p.move_to(3.2, -9.5);
            p.cubic_to(1.4, -8.2, 0.9, -5.8, 0.9, -3.4);
            p.cubic_to(0.9, -0.8, 2.1, 0.2, 3.6, 0.2);
            p.cubic_to(5.0, 0.2, 5.8, -1.2, 5.8, -3.6);
            p.line_to(5.8, -5.6);
            p.move_to(5.8, -3.6);
            p.cubic_to(5.8, -1.2, 6.6, 0.2, 8.0, 0.2);
            p.cubic_to(9.5, 0.2, 10.7, -0.8, 10.7, -3.4);
            p.cubic_to(10.7, -5.8, 10.2, -8.2, 8.4, -9.5);
        }

        // Uppercase Greek
        'Γ' => {
            p.move_to(1.5, 0.0);
            p.line_to(1.5, -14.0);
            p.line_to(8.2, -14.0);
            p.line_to(8.2, -11.5);
        }
        'Δ' => {
            p.move_to(1.0, 0.0);
            p.line_to(5.5, -14.0);
            p.line_to(10.0, 0.0);
            p.close();
        }
        'Θ' => {
            add_ellipse_subpath(&mut p, 5.6, -7.0, 4.4, 7.1);
            p.move_to(3.2, -7.0);
            p.line_to(8.0, -7.0);
            p.move_to(3.2, -8.4);
            p.line_to(3.2, -5.6);
            p.move_to(8.0, -8.4);
            p.line_to(8.0, -5.6);
        }
        'Λ' => {
            p.move_to(1.0, 0.0);
            p.line_to(5.2, -14.0);
            p.line_to(9.4, 0.0);
        }
        'Ξ' => {
            p.move_to(1.2, -14.0);
            p.line_to(8.6, -14.0);
            p.move_to(2.2, -7.0);
            p.line_to(7.6, -7.0);
            p.move_to(1.0, 0.0);
            p.line_to(8.8, 0.0);
        }
        'Π' => {
            p.move_to(1.6, 0.0);
            p.line_to(1.6, -14.0);
            p.line_to(9.2, -14.0);
            p.line_to(9.2, 0.0);
        }
        'Σ' => {
            p.move_to(9.2, -14.0);
            p.line_to(1.2, -14.0);
            p.line_to(6.4, -7.0);
            p.line_to(1.2, 0.0);
            p.line_to(9.4, 0.0);
        }
        'Φ' => {
            p.move_to(5.7, -14.0);
            p.line_to(5.7, 0.0);
            p.move_to(4.0, -14.0);
            p.line_to(7.4, -14.0);
            p.move_to(4.0, 0.0);
            p.line_to(7.4, 0.0);
            add_ellipse_subpath(&mut p, 5.7, -7.0, 4.4, 4.5);
        }
        'Ψ' => {
            p.move_to(5.7, -14.0);
            p.line_to(5.7, 0.0);
            p.move_to(1.3, -12.6);
            p.line_to(1.3, -8.2);
            p.cubic_to(1.3, -4.4, 3.0, -3.4, 5.7, -3.4);
            p.cubic_to(8.4, -3.4, 10.1, -4.4, 10.1, -8.2);
            p.line_to(10.1, -12.6);
        }
        'Ω' => {
            p.move_to(1.0, 0.0);
            p.line_to(3.8, 0.0);
            p.line_to(3.8, -1.8);
            p.cubic_to(1.8, -3.0, 1.1, -5.2, 1.1, -7.8);
            p.cubic_to(1.1, -11.6, 3.0, -14.2, 5.8, -14.2);
            p.cubic_to(8.6, -14.2, 10.5, -11.6, 10.5, -7.8);
            p.cubic_to(10.5, -5.2, 9.8, -3.0, 7.8, -1.8);
            p.line_to(7.8, 0.0);
            p.line_to(10.6, 0.0);
        }
        'ℏ' => {
            p.move_to(1.6, -14.0);
            p.line_to(1.6, 0.0);
            p.move_to(1.6, -6.5);
            p.cubic_to(2.3, -9.0, 3.9, -9.6, 5.3, -9.6);
            p.cubic_to(6.9, -9.6, 7.7, -8.5, 7.7, -6.4);
            p.line_to(7.7, 0.0);
            p.move_to(0.6, -11.2);
            p.line_to(5.6, -12.6);
        }
        _ => return None,
    }
    Some(p)
}

fn glyph_operator_or_symbol(ch: char) -> KvgPath {
    let mut p = KvgPath::default();
    match ch {
        '+' => {
            p.move_to(1.0, -5.0);
            p.line_to(9.5, -5.0);
            p.move_to(5.25, -9.25);
            p.line_to(5.25, -0.75);
        }
        '−' | '-' => {
            p.move_to(1.0, -5.0);
            p.line_to(9.5, -5.0);
        }
        '×' => {
            p.move_to(1.8, -8.4);
            p.line_to(8.2, -1.6);
            p.move_to(8.2, -8.4);
            p.line_to(1.8, -1.6);
        }
        '·' => add_dot_subpath(&mut p, 2.7, -5.0),
        '∘' => add_circle_subpath(&mut p, 2.7, -5.0, 1.9),
        '÷' => {
            p.move_to(1.0, -5.0);
            p.line_to(9.5, -5.0);
            add_dot_subpath(&mut p, 5.25, -8.4);
            add_dot_subpath(&mut p, 5.25, -1.6);
        }
        '=' => {
            p.move_to(1.0, -6.9);
            p.line_to(9.5, -6.9);
            p.move_to(1.0, -3.1);
            p.line_to(9.5, -3.1);
        }
        '≠' => {
            p.move_to(1.0, -6.9);
            p.line_to(9.5, -6.9);
            p.move_to(1.0, -3.1);
            p.line_to(9.5, -3.1);
            p.move_to(7.6, -10.2);
            p.line_to(2.9, 0.2);
        }
        '≈' => {
            p.move_to(1.0, -6.6);
            p.cubic_to(2.6, -8.8, 4.4, -8.8, 5.4, -6.9);
            p.cubic_to(6.4, -5.0, 8.2, -5.0, 9.8, -7.2);
            p.move_to(1.0, -2.8);
            p.cubic_to(2.6, -5.0, 4.4, -5.0, 5.4, -3.1);
            p.cubic_to(6.4, -1.2, 8.2, -1.2, 9.8, -3.4);
        }
        '≃' => {
            p.move_to(1.0, -6.6);
            p.cubic_to(2.6, -8.8, 4.4, -8.8, 5.4, -6.9);
            p.cubic_to(6.4, -5.0, 8.2, -5.0, 9.8, -7.2);
            p.move_to(1.0, -2.6);
            p.line_to(9.8, -2.6);
        }
        '≅' => {
            p.move_to(1.0, -8.2);
            p.cubic_to(2.6, -10.2, 4.4, -10.2, 5.4, -8.5);
            p.cubic_to(6.4, -6.8, 8.2, -6.8, 9.8, -8.8);
            p.move_to(1.0, -4.8);
            p.line_to(9.8, -4.8);
            p.move_to(1.0, -1.8);
            p.line_to(9.8, -1.8);
        }
        '≡' => {
            p.move_to(1.0, -8.0);
            p.line_to(9.5, -8.0);
            p.move_to(1.0, -5.0);
            p.line_to(9.5, -5.0);
            p.move_to(1.0, -2.0);
            p.line_to(9.5, -2.0);
        }
        '<' => {
            p.move_to(8.8, -9.0);
            p.line_to(1.4, -5.0);
            p.line_to(8.8, -1.0);
        }
        '>' => {
            p.move_to(1.4, -9.0);
            p.line_to(8.8, -5.0);
            p.line_to(1.4, -1.0);
        }
        '≤' => {
            p.move_to(8.8, -10.2);
            p.line_to(1.4, -6.5);
            p.line_to(8.8, -2.8);
            p.move_to(1.4, -0.4);
            p.line_to(8.8, -0.4);
        }
        '≥' => {
            p.move_to(1.4, -10.2);
            p.line_to(8.8, -6.5);
            p.line_to(1.4, -2.8);
            p.move_to(1.4, -0.4);
            p.line_to(8.8, -0.4);
        }
        '≪' => {
            p.move_to(7.0, -9.0);
            p.line_to(1.2, -5.0);
            p.line_to(7.0, -1.0);
            p.move_to(12.0, -9.0);
            p.line_to(6.2, -5.0);
            p.line_to(12.0, -1.0);
        }
        '≫' => {
            p.move_to(1.2, -9.0);
            p.line_to(7.0, -5.0);
            p.line_to(1.2, -1.0);
            p.move_to(6.2, -9.0);
            p.line_to(12.0, -5.0);
            p.line_to(6.2, -1.0);
        }
        '±' => {
            p.move_to(1.0, -6.8);
            p.line_to(9.5, -6.8);
            p.move_to(5.25, -10.8);
            p.line_to(5.25, -2.8);
            p.move_to(1.0, -0.6);
            p.line_to(9.5, -0.6);
        }
        '∓' => {
            p.move_to(1.0, -9.6);
            p.line_to(9.5, -9.6);
            p.move_to(1.0, -3.8);
            p.line_to(9.5, -3.8);
            p.move_to(5.25, -7.6);
            p.line_to(5.25, 0.0);
        }
        '∞' => {
            p.move_to(6.8, -5.0);
            p.cubic_to(5.2, -8.2, 3.4, -8.6, 2.2, -8.2);
            p.cubic_to(1.1, -7.7, 0.8, -6.4, 0.8, -5.0);
            p.cubic_to(0.8, -3.6, 1.1, -2.3, 2.2, -1.8);
            p.cubic_to(3.4, -1.4, 5.2, -1.8, 6.8, -5.0);
            p.cubic_to(8.4, -8.2, 10.2, -8.6, 11.4, -8.2);
            p.cubic_to(12.5, -7.7, 12.8, -6.4, 12.8, -5.0);
            p.cubic_to(12.8, -3.6, 12.5, -2.3, 11.4, -1.8);
            p.cubic_to(10.2, -1.4, 8.4, -1.8, 6.8, -5.0);
            p.close();
        }
        '∂' => {
            p.move_to(2.2, -12.4);
            p.cubic_to(3.2, -14.0, 5.0, -14.2, 6.4, -13.4);
            p.cubic_to(8.0, -12.4, 8.4, -9.6, 8.2, -5.8);
            p.cubic_to(8.0, -1.8, 6.4, 0.2, 4.2, 0.2);
            p.cubic_to(2.0, 0.2, 1.0, -1.6, 1.0, -4.0);
            p.cubic_to(1.0, -6.6, 2.4, -8.6, 4.8, -8.6);
            p.cubic_to(6.6, -8.6, 7.8, -7.2, 8.2, -5.4);
        }
        '∇' => {
            p.move_to(1.0, -14.0);
            p.line_to(10.2, -14.0);
            p.line_to(5.6, 0.0);
            p.close();
        }
        '∑' => {
            p.move_to(12.0, -12.6);
            p.line_to(12.0, -15.0);
            p.line_to(1.4, -15.0);
            p.line_to(7.8, -5.0);
            p.line_to(1.4, 5.0);
            p.line_to(12.0, 5.0);
            p.line_to(12.0, 2.6);
        }
        '∏' => {
            p.move_to(1.4, -15.0);
            p.line_to(12.0, -15.0);
            p.move_to(3.2, -15.0);
            p.line_to(3.2, 5.0);
            p.move_to(10.2, -15.0);
            p.line_to(10.2, 5.0);
            p.move_to(1.6, 5.0);
            p.line_to(4.8, 5.0);
            p.move_to(8.6, 5.0);
            p.line_to(11.8, 5.0);
        }
        '∫' => {
            p.move_to(8.4, -14.4);
            p.cubic_to(7.6, -15.8, 6.0, -15.8, 5.5, -13.2);
            p.line_to(3.7, 3.2);
            p.cubic_to(3.2, 5.8, 1.6, 5.8, 0.8, 4.4);
        }
        '∮' => {
            p.move_to(8.9, -14.4);
            p.cubic_to(8.1, -15.8, 6.5, -15.8, 6.0, -13.2);
            p.line_to(4.2, 3.2);
            p.cubic_to(3.7, 5.8, 2.1, 5.8, 1.3, 4.4);
            add_circle_subpath(&mut p, 5.1, -5.0, 3.1);
        }
        '√' => {
            p.move_to(0.8, -6.5);
            p.line_to(2.4, -7.2);
            p.line_to(4.2, 0.0);
            p.line_to(8.8, -14.5);
        }
        '(' => {
            p.move_to(5.0, -14.8);
            p.cubic_to(1.2, -11.0, 1.2, -1.0, 5.0, 3.0);
        }
        ')' => {
            p.move_to(1.2, -14.8);
            p.cubic_to(5.0, -11.0, 5.0, -1.0, 1.2, 3.0);
        }
        '[' => {
            p.move_to(4.8, -14.8);
            p.line_to(1.8, -14.8);
            p.line_to(1.8, 3.0);
            p.line_to(4.8, 3.0);
        }
        ']' => {
            p.move_to(1.0, -14.8);
            p.line_to(4.0, -14.8);
            p.line_to(4.0, 3.0);
            p.line_to(1.0, 3.0);
        }
        '{' => {
            p.move_to(5.6, -14.8);
            p.cubic_to(3.2, -14.8, 3.4, -12.6, 3.4, -9.2);
            p.cubic_to(3.4, -6.8, 2.4, -5.9, 1.0, -5.9);
            p.cubic_to(2.4, -5.9, 3.4, -5.0, 3.4, -2.6);
            p.cubic_to(3.4, 0.8, 3.2, 3.0, 5.6, 3.0);
        }
        '}' => {
            p.move_to(1.2, -14.8);
            p.cubic_to(3.6, -14.8, 3.4, -12.6, 3.4, -9.2);
            p.cubic_to(3.4, -6.8, 4.4, -5.9, 5.8, -5.9);
            p.cubic_to(4.4, -5.9, 3.4, -5.0, 3.4, -2.6);
            p.cubic_to(3.4, 0.8, 3.6, 3.0, 1.2, 3.0);
        }
        '|' => {
            p.move_to(2.3, -14.8);
            p.line_to(2.3, 3.0);
        }
        '‖' | '∥' => {
            p.move_to(2.0, -14.8);
            p.line_to(2.0, 3.0);
            p.move_to(4.6, -14.8);
            p.line_to(4.6, 3.0);
        }
        '⟨' => {
            p.move_to(5.4, -14.8);
            p.line_to(1.2, -5.9);
            p.line_to(5.4, 3.0);
        }
        '⟩' => {
            p.move_to(1.0, -14.8);
            p.line_to(5.2, -5.9);
            p.line_to(1.0, 3.0);
        }
        '⌈' => {
            p.move_to(5.2, -14.8);
            p.line_to(1.8, -14.8);
            p.line_to(1.8, 3.0);
        }
        '⌉' => {
            p.move_to(1.2, -14.8);
            p.line_to(4.6, -14.8);
            p.line_to(4.6, 3.0);
        }
        '⌊' => {
            p.move_to(1.8, -14.8);
            p.line_to(1.8, 3.0);
            p.line_to(5.2, 3.0);
        }
        '⌋' => {
            p.move_to(4.6, -14.8);
            p.line_to(4.6, 3.0);
            p.line_to(1.2, 3.0);
        }
        '/' => {
            p.move_to(1.2, 2.5);
            p.line_to(6.6, -14.5);
        }
        '\\' | '∖' => {
            p.move_to(1.2, -14.5);
            p.line_to(6.6, 2.5);
        }
        ',' => {
            add_dot_subpath(&mut p, 2.2, -0.6);
            p.move_to(2.5, -0.4);
            p.quad_to(2.6, 1.8, 1.2, 3.0);
        }
        '.' => add_dot_subpath(&mut p, 2.2, -0.6),
        ':' => {
            add_dot_subpath(&mut p, 2.4, -7.8);
            add_dot_subpath(&mut p, 2.4, -0.8);
        }
        ';' => {
            add_dot_subpath(&mut p, 2.4, -7.8);
            add_dot_subpath(&mut p, 2.4, -0.6);
            p.move_to(2.7, -0.4);
            p.quad_to(2.8, 1.8, 1.4, 3.0);
        }
        '!' => {
            p.move_to(2.4, -14.0);
            p.line_to(2.4, -3.6);
            add_dot_subpath(&mut p, 2.4, -0.6);
        }
        '?' => {
            p.move_to(1.6, -11.4);
            p.cubic_to(1.8, -13.6, 3.2, -14.2, 4.6, -14.2);
            p.cubic_to(6.4, -14.2, 7.2, -12.8, 7.2, -11.0);
            p.cubic_to(7.2, -9.0, 5.4, -8.0, 4.4, -6.6);
            p.line_to(4.4, -3.8);
            add_dot_subpath(&mut p, 4.4, -0.6);
        }
        '′' => {
            p.move_to(2.8, -14.2);
            p.line_to(1.4, -9.6);
        }
        '″' => {
            p.move_to(2.5, -14.2);
            p.line_to(1.2, -9.6);
            p.move_to(5.5, -14.2);
            p.line_to(4.2, -9.6);
        }
        '°' => add_circle_subpath(&mut p, 3.1, -12.2, 1.8),
        '→' => {
            p.move_to(1.0, -5.0);
            p.line_to(11.8, -5.0);
            p.move_to(8.6, -8.2);
            p.line_to(12.0, -5.0);
            p.line_to(8.6, -1.8);
        }
        '←' => {
            p.move_to(12.0, -5.0);
            p.line_to(1.2, -5.0);
            p.move_to(4.4, -8.2);
            p.line_to(1.0, -5.0);
            p.line_to(4.4, -1.8);
        }
        '↔' => {
            p.move_to(1.4, -5.0);
            p.line_to(12.2, -5.0);
            p.move_to(4.4, -8.0);
            p.line_to(1.2, -5.0);
            p.line_to(4.4, -2.0);
            p.move_to(9.2, -8.0);
            p.line_to(12.4, -5.0);
            p.line_to(9.2, -2.0);
        }
        '⇒' => {
            p.move_to(1.0, -6.6);
            p.line_to(10.0, -6.6);
            p.move_to(1.0, -3.4);
            p.line_to(10.0, -3.4);
            p.move_to(8.0, -9.0);
            p.line_to(12.0, -5.0);
            p.line_to(8.0, -1.0);
        }
        '⇐' => {
            p.move_to(12.0, -6.6);
            p.line_to(3.0, -6.6);
            p.move_to(12.0, -3.4);
            p.line_to(3.0, -3.4);
            p.move_to(5.0, -9.0);
            p.line_to(1.0, -5.0);
            p.line_to(5.0, -1.0);
        }
        '⇔' => {
            p.move_to(3.2, -6.6);
            p.line_to(10.4, -6.6);
            p.move_to(3.2, -3.4);
            p.line_to(10.4, -3.4);
            p.move_to(5.0, -8.8);
            p.line_to(1.2, -5.0);
            p.line_to(5.0, -1.2);
            p.move_to(8.6, -8.8);
            p.line_to(12.4, -5.0);
            p.line_to(8.6, -1.2);
        }
        '↦' => {
            p.move_to(1.2, -7.8);
            p.line_to(1.2, -2.2);
            p.move_to(1.2, -5.0);
            p.line_to(11.8, -5.0);
            p.move_to(8.6, -8.2);
            p.line_to(12.0, -5.0);
            p.line_to(8.6, -1.8);
        }
        '↑' => {
            p.move_to(4.1, 1.0);
            p.line_to(4.1, -13.0);
            p.move_to(1.3, -9.8);
            p.line_to(4.1, -13.2);
            p.line_to(6.9, -9.8);
        }
        '↓' => {
            p.move_to(4.1, -13.2);
            p.line_to(4.1, 0.8);
            p.move_to(1.3, -2.4);
            p.line_to(4.1, 1.0);
            p.line_to(6.9, -2.4);
        }
        '∈' => {
            p.move_to(8.8, -9.5);
            p.line_to(4.8, -9.5);
            p.cubic_to(2.0, -9.5, 1.2, -7.4, 1.2, -5.0);
            p.cubic_to(1.2, -2.6, 2.0, -0.5, 4.8, -0.5);
            p.line_to(8.8, -0.5);
            p.move_to(1.4, -5.0);
            p.line_to(8.6, -5.0);
        }
        '∉' => {
            p.move_to(8.8, -9.5);
            p.line_to(4.8, -9.5);
            p.cubic_to(2.0, -9.5, 1.2, -7.4, 1.2, -5.0);
            p.cubic_to(1.2, -2.6, 2.0, -0.5, 4.8, -0.5);
            p.line_to(8.8, -0.5);
            p.move_to(1.4, -5.0);
            p.line_to(8.6, -5.0);
            p.move_to(7.8, -10.8);
            p.line_to(2.4, 0.8);
        }
        '∋' => {
            p.move_to(1.4, -9.5);
            p.line_to(5.4, -9.5);
            p.cubic_to(8.2, -9.5, 9.0, -7.4, 9.0, -5.0);
            p.cubic_to(9.0, -2.6, 8.2, -0.5, 5.4, -0.5);
            p.line_to(1.4, -0.5);
            p.move_to(1.6, -5.0);
            p.line_to(8.8, -5.0);
        }
        '⊂' => {
            p.move_to(8.8, -9.5);
            p.line_to(4.8, -9.5);
            p.cubic_to(2.0, -9.5, 1.2, -7.4, 1.2, -5.0);
            p.cubic_to(1.2, -2.6, 2.0, -0.5, 4.8, -0.5);
            p.line_to(8.8, -0.5);
        }
        '⊃' => {
            p.move_to(1.4, -9.5);
            p.line_to(5.4, -9.5);
            p.cubic_to(8.2, -9.5, 9.0, -7.4, 9.0, -5.0);
            p.cubic_to(9.0, -2.6, 8.2, -0.5, 5.4, -0.5);
            p.line_to(1.4, -0.5);
        }
        '⊆' => {
            p.move_to(8.8, -10.4);
            p.line_to(4.8, -10.4);
            p.cubic_to(2.0, -10.4, 1.2, -8.6, 1.2, -6.5);
            p.cubic_to(1.2, -4.4, 2.0, -2.6, 4.8, -2.6);
            p.line_to(8.8, -2.6);
            p.move_to(1.4, 0.0);
            p.line_to(8.8, 0.0);
        }
        '⊇' => {
            p.move_to(1.4, -10.4);
            p.line_to(5.4, -10.4);
            p.cubic_to(8.2, -10.4, 9.0, -8.6, 9.0, -6.5);
            p.cubic_to(9.0, -4.4, 8.2, -2.6, 5.4, -2.6);
            p.line_to(1.4, -2.6);
            p.move_to(1.4, 0.0);
            p.line_to(8.8, 0.0);
        }
        '∪' => {
            p.move_to(1.4, -10.0);
            p.line_to(1.4, -4.2);
            p.cubic_to(1.4, -1.2, 2.8, -0.2, 5.1, -0.2);
            p.cubic_to(7.4, -0.2, 8.8, -1.2, 8.8, -4.2);
            p.line_to(8.8, -10.0);
        }
        '∩' => {
            p.move_to(1.4, -0.2);
            p.line_to(1.4, -6.0);
            p.cubic_to(1.4, -9.0, 2.8, -10.0, 5.1, -10.0);
            p.cubic_to(7.4, -10.0, 8.8, -9.0, 8.8, -6.0);
            p.line_to(8.8, -0.2);
        }
        '∅' => {
            add_circle_subpath(&mut p, 5.1, -5.2, 3.8);
            p.move_to(8.2, -10.6);
            p.line_to(2.0, 0.2);
        }
        '⊕' => {
            add_circle_subpath(&mut p, 5.1, -5.0, 3.9);
            p.move_to(1.2, -5.0);
            p.line_to(9.0, -5.0);
            p.move_to(5.1, -8.9);
            p.line_to(5.1, -1.1);
        }
        '⊗' => {
            add_circle_subpath(&mut p, 5.1, -5.0, 3.9);
            p.move_to(2.4, -7.7);
            p.line_to(7.8, -2.3);
            p.move_to(7.8, -7.7);
            p.line_to(2.4, -2.3);
        }
        '∀' => {
            p.move_to(1.0, -14.0);
            p.line_to(5.3, 0.0);
            p.line_to(9.6, -14.0);
            p.move_to(2.6, -9.4);
            p.line_to(8.0, -9.4);
        }
        '∃' => {
            p.move_to(1.4, -14.0);
            p.line_to(8.4, -14.0);
            p.line_to(8.4, 0.0);
            p.line_to(1.4, 0.0);
            p.move_to(2.4, -7.0);
            p.line_to(8.4, -7.0);
        }
        '∄' => {
            p.move_to(1.4, -14.0);
            p.line_to(8.4, -14.0);
            p.line_to(8.4, 0.0);
            p.line_to(1.4, 0.0);
            p.move_to(2.4, -7.0);
            p.line_to(8.4, -7.0);
            p.move_to(7.8, -14.4);
            p.line_to(2.0, 0.6);
        }
        '¬' => {
            p.move_to(1.0, -6.6);
            p.line_to(8.8, -6.6);
            p.line_to(8.8, -2.4);
        }
        '∧' => {
            p.move_to(1.2, -0.6);
            p.line_to(5.0, -9.8);
            p.line_to(8.8, -0.6);
        }
        '∨' => {
            p.move_to(1.2, -9.8);
            p.line_to(5.0, -0.6);
            p.line_to(8.8, -9.8);
        }
        '⊥' => {
            p.move_to(1.0, 0.0);
            p.line_to(9.4, 0.0);
            p.move_to(5.2, -11.5);
            p.line_to(5.2, 0.0);
        }
        '∠' => {
            p.move_to(8.8, -11.2);
            p.line_to(1.2, -0.4);
            p.line_to(9.4, -0.4);
        }
        '∝' => {
            p.move_to(9.8, -8.2);
            p.cubic_to(8.4, -8.4, 7.0, -7.4, 5.8, -5.0);
            p.cubic_to(4.6, -2.4, 3.4, -1.6, 2.2, -2.0);
            p.cubic_to(1.2, -2.4, 0.9, -3.6, 0.9, -5.0);
            p.cubic_to(0.9, -6.4, 1.2, -7.6, 2.2, -8.0);
            p.cubic_to(3.4, -8.4, 4.6, -7.6, 5.8, -5.0);
            p.cubic_to(7.0, -2.6, 8.4, -1.6, 9.8, -1.8);
        }
        '~' => {
            p.move_to(1.0, -4.7);
            p.cubic_to(2.6, -7.2, 4.2, -7.2, 5.3, -5.0);
            p.cubic_to(6.4, -2.8, 8.0, -2.8, 9.6, -5.3);
        }
        '^' => {
            p.move_to(1.2, -9.6);
            p.line_to(4.1, -13.8);
            p.line_to(7.0, -9.6);
        }
        '_' => {
            p.move_to(0.8, 1.2);
            p.line_to(8.0, 1.2);
        }
        '*' => {
            let cx = 4.2;
            let cy = -7.4;
            let r = 3.0;
            for k in 0..3 {
                let a = (k as f64) * PI / 3.0;
                let (s, c) = a.sin_cos();
                p.move_to(cx - r * s, cy - r * c);
                p.line_to(cx + r * s, cy + r * c);
            }
        }
        '¯' => {
            p.move_to(0.8, -13.0);
            p.line_to(8.2, -13.0);
        }
        '˙' => add_dot_subpath(&mut p, 2.3, -12.6),
        '¨' => {
            add_dot_subpath(&mut p, 2.0, -12.6);
            add_dot_subpath(&mut p, 5.2, -12.6);
        }
        '…' => {
            add_dot_subpath(&mut p, 2.1, -0.6);
            add_dot_subpath(&mut p, 6.1, -0.6);
            add_dot_subpath(&mut p, 10.1, -0.6);
        }
        '⋯' => {
            add_dot_subpath(&mut p, 2.1, -5.0);
            add_dot_subpath(&mut p, 6.1, -5.0);
            add_dot_subpath(&mut p, 10.1, -5.0);
        }
        '%' => {
            add_circle_subpath(&mut p, 3.0, -11.4, 2.0);
            add_circle_subpath(&mut p, 8.8, -2.4, 2.0);
            p.move_to(9.4, -14.0);
            p.line_to(2.4, 0.0);
        }
        '&' => {
            p.move_to(9.2, 0.0);
            p.line_to(2.8, -8.2);
            p.cubic_to(1.6, -10.0, 2.0, -13.8, 4.6, -13.8);
            p.cubic_to(6.6, -13.8, 7.2, -12.2, 6.6, -10.4);
            p.cubic_to(6.0, -8.6, 1.2, -6.2, 1.2, -3.2);
            p.cubic_to(1.2, -0.6, 3.2, 0.2, 5.2, 0.2);
            p.cubic_to(7.0, 0.2, 8.4, -1.6, 9.2, -5.0);
        }
        '#' => {
            p.move_to(3.6, -13.0);
            p.line_to(2.2, 0.0);
            p.move_to(8.0, -13.0);
            p.line_to(6.6, 0.0);
            p.move_to(1.0, -9.0);
            p.line_to(9.4, -9.0);
            p.move_to(0.6, -4.0);
            p.line_to(9.0, -4.0);
        }
        '@' => {
            add_ellipse_subpath(&mut p, 6.0, -5.2, 2.2, 2.8);
            p.move_to(8.2, -8.0);
            p.line_to(8.2, -3.2);
            p.cubic_to(8.2, -1.8, 10.6, -2.0, 10.8, -5.8);
            p.cubic_to(11.0, -10.4, 8.6, -12.6, 5.8, -12.6);
            p.cubic_to(2.6, -12.6, 1.2, -9.8, 1.2, -5.6);
            p.cubic_to(1.2, -1.0, 3.4, 0.8, 6.8, 0.8);
            p.quad_to(8.8, 0.8, 10.0, -0.4);
        }
        // Fallback for any truly unmapped character: crisp centered dot (never a tofu box!)
        _ => add_dot_subpath(&mut p, 2.7, -5.0),
    }
    p
}

fn build_char_glyph_path(ch: char) -> KvgPath {
    if let Some(p) = glyph_uppercase_latin(ch) {
        return p;
    }
    if let Some(p) = glyph_lowercase_latin(ch) {
        return p;
    }
    if let Some(p) = glyph_digit(ch) {
        return p;
    }
    if let Some(p) = glyph_greek(ch) {
        return p;
    }
    glyph_operator_or_symbol(ch)
}

fn tall_delim_width(ch: char, h: f64) -> f64 {
    match ch {
        '(' | ')' => (5.6 + h * 0.055).min(9.6),
        '[' | ']' | '⌈' | '⌉' | '⌊' | '⌋' => 6.4,
        '{' | '}' => 8.4,
        '|' => 4.8,
        '‖' | '∥' => 6.8,
        '⟨' | '⟩' => (6.6 + h * 0.04).min(9.6),
        _ => 6.4,
    }
}

fn build_tall_delim_path(ch: char, height_q: u16) -> KvgPath {
    let h = (height_q as f64 * 0.5).max(16.0);
    let w = tall_delim_width(ch, h);
    let m = h * 0.5;
    let mut p = KvgPath::default();
    match ch {
        '(' => {
            p.move_to(w - 1.2, 0.0);
            p.cubic_to(1.4, h * 0.22, 1.4, h * 0.78, w - 1.2, h);
        }
        ')' => {
            p.move_to(1.2, 0.0);
            p.cubic_to(w - 1.4, h * 0.22, w - 1.4, h * 0.78, 1.2, h);
        }
        '[' => {
            p.move_to(5.2, 0.0);
            p.line_to(1.6, 0.0);
            p.line_to(1.6, h);
            p.line_to(5.2, h);
        }
        ']' => {
            p.move_to(1.2, 0.0);
            p.line_to(4.8, 0.0);
            p.line_to(4.8, h);
            p.line_to(1.2, h);
        }
        '{' => {
            let corner = (h * 0.14).clamp(2.5, 6.0);
            let mid_bend = (h * 0.12).clamp(2.5, 5.0);
            p.move_to(7.0, 0.0);
            p.cubic_to(3.8, 0.0, 4.2, corner, 4.2, m - mid_bend);
            p.cubic_to(4.2, m - 1.0, 3.0, m, 1.2, m);
            p.cubic_to(3.0, m, 4.2, m + 1.0, 4.2, m + mid_bend);
            p.cubic_to(4.2, h - corner, 3.8, h, 7.0, h);
        }
        '}' => {
            let corner = (h * 0.14).clamp(2.5, 6.0);
            let mid_bend = (h * 0.12).clamp(2.5, 5.0);
            p.move_to(1.4, 0.0);
            p.cubic_to(4.6, 0.0, 4.2, corner, 4.2, m - mid_bend);
            p.cubic_to(4.2, m - 1.0, 5.4, m, 7.2, m);
            p.cubic_to(5.4, m, 4.2, m + 1.0, 4.2, m + mid_bend);
            p.cubic_to(4.2, h - corner, 4.6, h, 1.4, h);
        }
        '|' => {
            p.move_to(2.4, 0.0);
            p.line_to(2.4, h);
        }
        '‖' | '∥' => {
            p.move_to(2.0, 0.0);
            p.line_to(2.0, h);
            p.move_to(4.8, 0.0);
            p.line_to(4.8, h);
        }
        '⟨' => {
            p.move_to(w - 1.2, 0.0);
            p.line_to(1.4, m);
            p.line_to(w - 1.2, h);
        }
        '⟩' => {
            p.move_to(1.2, 0.0);
            p.line_to(w - 1.4, m);
            p.line_to(1.2, h);
        }
        '⌈' => {
            p.move_to(5.2, 0.0);
            p.line_to(1.6, 0.0);
            p.line_to(1.6, h);
        }
        '⌉' => {
            p.move_to(1.2, 0.0);
            p.line_to(4.8, 0.0);
            p.line_to(4.8, h);
        }
        '⌊' => {
            p.move_to(1.6, 0.0);
            p.line_to(1.6, h);
            p.line_to(5.2, h);
        }
        '⌋' => {
            p.move_to(4.8, 0.0);
            p.line_to(4.8, h);
            p.line_to(1.2, h);
        }
        _ => {
            p.move_to(3.2, 0.0);
            p.line_to(3.2, h);
        }
    }
    p
}

const RADICAL_SURD_W: f64 = 10.5;
const RADICAL_TOP_CLEAR: f64 = 3.5;

fn build_radical_path(rad_w_q: u16, ascent_q: u16, descent_q: u16) -> KvgPath {
    let rw = (rad_w_q as f64 * 0.5).max(4.0);
    let ra = (ascent_q as f64 * 0.5).max(8.0);
    let rd = (descent_q as f64 * 0.5).max(0.5);
    let top_y = -(ra + RADICAL_TOP_CLEAR);
    let bot_y = rd + 0.5;
    let hook_y = ((top_y + bot_y) * 0.5 + 1.5).clamp(top_y + 4.5, bot_y - 4.0);

    let mut p = KvgPath(Vec::with_capacity(15));
    p.move_to(0.8, hook_y + 1.4);
    p.line_to(2.8, hook_y);
    p.line_to(5.4, bot_y);
    p.line_to(RADICAL_SURD_W, top_y);
    p.line_to(RADICAL_SURD_W + rw + 2.5, top_y);
    p
}

fn build_wide_accent_path(ch: char, width_q: u16) -> KvgPath {
    let w = (width_q as f64 * 0.5).max(6.0);
    let mut p = KvgPath::default();
    match ch {
        '^' => {
            p.move_to(0.4, 0.0);
            p.line_to(w * 0.5, -3.2);
            p.line_to(w - 0.4, 0.0);
        }
        '~' => {
            p.move_to(0.4, -0.8);
            p.cubic_to(w * 0.25, -3.6, w * 0.42, -3.6, w * 0.5, -1.4);
            p.cubic_to(w * 0.58, 0.8, w * 0.75, 0.8, w - 0.4, -2.0);
        }
        '→' => {
            p.move_to(0.4, -1.8);
            p.line_to(w - 0.6, -1.8);
            p.move_to((w - 3.6).max(w * 0.6), -4.2);
            p.line_to(w - 0.4, -1.8);
            p.line_to((w - 3.6).max(w * 0.6), 0.6);
        }
        '←' => {
            p.move_to(w - 0.4, -1.8);
            p.line_to(0.6, -1.8);
            p.move_to(3.6_f64.min(w * 0.4), -4.2);
            p.line_to(0.4, -1.8);
            p.line_to(3.6_f64.min(w * 0.4), 0.6);
        }
        '↔' => {
            p.move_to(0.8, -1.8);
            p.line_to(w - 0.8, -1.8);
            p.move_to(3.4_f64.min(w * 0.35), -4.0);
            p.line_to(0.4, -1.8);
            p.line_to(3.4_f64.min(w * 0.35), 0.4);
            p.move_to((w - 3.4).max(w * 0.65), -4.0);
            p.line_to(w - 0.4, -1.8);
            p.line_to((w - 3.4).max(w * 0.65), 0.4);
        }
        _ => {
            p.move_to(0.0, 0.0);
            p.line_to(w, 0.0);
        }
    }
    p
}

fn build_glyph_key_path(key: GlyphKey) -> KvgPath {
    match key {
        GlyphKey::FontChar(ch, italic) => {
            if let Some((mg, _)) = crate::engine::kvg_math_font::lookup_math_glyph(ch, italic) {
                mg.to_kvg_path()
            } else {
                build_char_glyph_path(ch)
            }
        }
        GlyphKey::Char(ch) => build_char_glyph_path(ch),
        GlyphKey::HBar(len_q) => {
            let w = (len_q as f64 * 0.5).max(2.0);
            let mut p = KvgPath(Vec::with_capacity(6));
            p.move_to(0.0, 0.0);
            p.line_to(w, 0.0);
            p
        }
        GlyphKey::Radical(rw_q, ra_q, rd_q) => build_radical_path(rw_q, ra_q, rd_q),
        GlyphKey::TallDelim(ch, h_q) => build_tall_delim_path(ch, h_q),
        GlyphKey::WideAccent(ch, w_q) => build_wide_accent_path(ch, w_q),
    }
}

fn dom_attr_value(node: &Handle, name: &str) -> Option<String> {
    if let NodeData::Element { attrs, .. } = &node.data {
        for a in attrs.borrow().iter() {
            if a.name.local.as_ref().eq_ignore_ascii_case(name) {
                return Some(a.value.to_string());
            }
        }
    }
    None
}

fn parse_mathvariant(node: &Handle, inherited: MathVariant) -> MathVariant {
    let Some(val) = dom_attr_value(node, "mathvariant") else {
        return inherited;
    };
    let v = val.trim();
    if v.eq_ignore_ascii_case("italic")
        || v.eq_ignore_ascii_case("bold-italic")
        || v.eq_ignore_ascii_case("sans-serif-italic")
        || v.eq_ignore_ascii_case("sans-serif-bold-italic")
        || v.eq_ignore_ascii_case("script")
        || v.eq_ignore_ascii_case("bold-script")
    {
        MathVariant::Italic
    } else if v.eq_ignore_ascii_case("normal")
        || v.eq_ignore_ascii_case("bold")
        || v.eq_ignore_ascii_case("sans-serif")
        || v.eq_ignore_ascii_case("bold-sans-serif")
        || v.eq_ignore_ascii_case("monospace")
        || v.eq_ignore_ascii_case("fraktur")
        || v.eq_ignore_ascii_case("bold-fraktur")
        || v.eq_ignore_ascii_case("double-struck")
    {
        MathVariant::Upright
    } else {
        inherited
    }
}

fn collect_element_children(node: &Handle) -> Vec<Handle> {
    node.children
        .borrow()
        .iter()
        .filter(|ch| matches!(ch.data, NodeData::Element { .. }))
        .cloned()
        .collect()
}

fn layout_text_run(text: &str, default_italic: bool, variant: MathVariant) -> MathBox {
    let mut out = MathBox::default();
    let mut cursor_x = 0.0f64;

    for raw_ch in text.chars() {
        if is_invisible_math_char(raw_ch) {
            continue;
        }
        if let Some(sp_w) = is_space_math_char(raw_ch) {
            cursor_x += sp_w;
            continue;
        }
        let norm = normalize_math_char(raw_ch);
        let ch = norm.ch;
        let want_italic = if norm.force_italic {
            true
        } else if norm.force_upright {
            false
        } else {
            match variant {
                MathVariant::Italic => is_italicizable_math_ident(ch),
                MathVariant::Upright => false,
                MathVariant::Auto => default_italic && is_italicizable_math_ident(ch),
            }
        };

        let (key, metrics, synthetic_italic, italic_extra) = if let Some((mg, used_native_italic)) =
            crate::engine::kvg_math_font::lookup_math_glyph(ch, want_italic)
        {
            let sc = crate::engine::kvg_math_font::STIX_TO_KVG;
            let m = GlyphMetrics {
                advance: (mg.adv as f64) * sc,
                ascent: (mg.ascent as f64) * sc,
                descent: (mg.descent as f64) * sc,
            };
            let ic = (mg.ic as f64) * sc;
            if used_native_italic {
                (GlyphKey::FontChar(ch, true), m, false, ic * 0.35)
            } else {
                let extra = if want_italic {
                    m.ascent * 0.16 * 0.5
                } else {
                    ic * 0.35
                };
                (GlyphKey::FontChar(ch, false), m, want_italic, extra)
            }
        } else {
            let m = glyph_metrics(ch);
            let extra = if want_italic {
                m.ascent * 0.18 * 0.55
            } else {
                0.0
            };
            (GlyphKey::Char(ch), m, want_italic, extra)
        };

        let (scale, y_off) = match norm.script {
            ScriptPosition::Normal => (1.0, 0.0),
            ScriptPosition::Sup => (MATH_SCRIPT_SCALE, -6.2),
            ScriptPosition::Sub => (MATH_SCRIPT_SCALE, 5.4),
        };

        if out.items.len() < MAX_MATH_SHAPES {
            out.items.push(PlacedItem {
                key,
                x: cursor_x,
                y: y_off,
                scale,
                italic: synthetic_italic,
            });
        }
        cursor_x += (metrics.advance + italic_extra) * scale;
        out.ascent = out.ascent.max(-y_off + metrics.ascent * scale);
        out.descent = out.descent.max((y_off + metrics.descent * scale).max(0.0));
    }

    out.width = cursor_x;
    out
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OpClass {
    None,
    Relational,
    Binary,
    Punctuation,
    OpenDelim(char),
    CloseDelim(char),
    PipeDelim(char),
    OtherOp,
}

fn classify_operator(text: &str) -> OpClass {
    let mut visible = text.chars().filter(|&c| !is_invisible_math_char(c));
    let Some(first) = visible.next() else {
        return OpClass::None;
    };
    if visible.next().is_some() {
        return OpClass::OtherOp;
    }
    let ch = normalize_math_char(first).ch;
    match ch {
        '=' | '≠' | '≈' | '≡' | '≃' | '≅' | '<' | '>' | '≤' | '≥' | '≪' | '≫' | '→' | '←' | '↔'
        | '⇒' | '⇐' | '⇔' | '↦' | '∈' | '∉' | '∋' | '⊂' | '⊃' | '⊆' | '⊇' | '∝' | '~' => {
            OpClass::Relational
        }
        '+' | '−' | '±' | '∓' | '×' | '÷' | '·' | '∪' | '∩' | '∧' | '∨' | '⊕' | '⊗' | '∘' | '∖' => {
            OpClass::Binary
        }
        ',' | ';' | ':' => OpClass::Punctuation,
        '(' | '[' | '{' | '⟨' | '⌈' | '⌊' => OpClass::OpenDelim(ch),
        ')' | ']' | '}' | '⟩' | '⌉' | '⌋' => OpClass::CloseDelim(ch),
        '|' | '‖' => OpClass::PipeDelim(ch),
        _ => OpClass::OtherOp,
    }
}

fn matching_close_delim(open: char) -> char {
    match open {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '⟨' => '⟩',
        '⌈' => '⌉',
        '⌊' => '⌋',
        c => c,
    }
}

fn is_stretchy_delim_char(ch: char) -> bool {
    matches!(
        ch,
        '(' | ')' | '[' | ']' | '{' | '}' | '|' | '‖' | '⟨' | '⟩' | '⌈' | '⌉' | '⌊' | '⌋'
    )
}

fn build_tall_delim_box(ch: char, ascent: f64, descent: f64) -> MathBox {
    let h = (ascent + descent).max(18.0);
    let h_q = quantize_half(h, 18.0, 240.0);
    let w = tall_delim_width(ch, h_q as f64 * 0.5);
    MathBox {
        width: w,
        ascent,
        descent,
        items: vec![PlacedItem {
            key: GlyphKey::TallDelim(ch, h_q),
            x: 0.0,
            y: -ascent,
            scale: 1.0,
            italic: false,
        }],
    }
}

fn pad_box_horizontal(inner: MathBox, left: f64, right: f64) -> MathBox {
    if inner.items.is_empty() && inner.width <= 0.0 {
        return inner;
    }
    let mut out = MathBox {
        width: left + inner.width + right,
        ascent: inner.ascent,
        descent: inner.descent,
        items: Vec::with_capacity(inner.items.len()),
    };
    out.append_shifted(inner, left, 0.0, 1.0);
    out
}

fn element_mo_info(node: &Handle) -> Option<(String, OpClass, bool)> {
    let NodeData::Element { name, .. } = &node.data else {
        return None;
    };
    if !name.local.as_ref().eq_ignore_ascii_case("mo") {
        return None;
    }
    let mut raw = String::new();
    dom_plain_text(node, &mut raw);
    let trimmed = raw.trim().to_owned();
    let cls = classify_operator(&trimmed);
    let stretchy = !dom_attr_eq_ignore_case(node, "stretchy", "false");
    Some((trimmed, cls, stretchy))
}

fn is_multichar_function_mi(node: &Handle) -> bool {
    let NodeData::Element { name, .. } = &node.data else {
        return false;
    };
    if !name.local.as_ref().eq_ignore_ascii_case("mi") {
        return false;
    }
    let mut raw = String::new();
    dom_plain_text(node, &mut raw);
    raw.trim()
        .chars()
        .filter(|c| !c.is_whitespace() && !is_invisible_math_char(*c))
        .count()
        >= 2
}

fn layout_horizontal_children(children: &[Handle], ctx: MathLayoutCtx, depth: usize) -> MathBox {
    struct Entry {
        mbox: MathBox,
        op_class: OpClass,
        stretchy_delim: Option<char>,
        is_sign_op: bool,
        is_func_name: bool,
    }

    let mut entries: Vec<Entry> = Vec::with_capacity(children.len());
    for ch in children {
        if let NodeData::Element { name, .. } = &ch.data {
            let t = name.local.as_ref();
            if t.eq_ignore_ascii_case("annotation") || t.eq_ignore_ascii_case("annotation-xml") {
                continue;
            }
        }
        if let Some((text, op_class, stretchy)) = element_mo_info(ch) {
            let mbox = layout_text_run(&text, false, MathVariant::Upright);
            let stretchy_delim = if stretchy {
                match op_class {
                    OpClass::OpenDelim(c) | OpClass::CloseDelim(c) | OpClass::PipeDelim(c)
                        if is_stretchy_delim_char(c) =>
                    {
                        Some(c)
                    }
                    _ => None,
                }
            } else {
                None
            };
            let is_sign_op = {
                let mut it = text.chars().filter(|&c| !is_invisible_math_char(c));
                matches!(
                    (it.next().map(|c| normalize_math_char(c).ch), it.next()),
                    (Some('−' | '+' | '±' | '∓'), None)
                )
            };
            entries.push(Entry {
                mbox,
                op_class,
                stretchy_delim,
                is_sign_op,
                is_func_name: false,
            });
        } else {
            let mbox = layout_math_node(ch, ctx, depth + 1);
            entries.push(Entry {
                mbox,
                op_class: OpClass::None,
                stretchy_delim: None,
                is_sign_op: false,
                is_func_name: is_multichar_function_mi(ch),
            });
        }
    }

    // Auto-stretch delimiters enclosing or adjacent to tall structures (<mfrac>, <mtable>, etc.)
    let mut stretched_targets: Vec<Option<(f64, f64)>> = vec![None; entries.len()];
    let mut matched_delim = vec![false; entries.len()];
    let mut open_stack: Vec<(usize, char)> = Vec::new();
    let mut pipe_open: Option<(usize, char)> = None;

    for (i, e) in entries.iter().enumerate() {
        let Some(delim) = e.stretchy_delim else {
            continue;
        };
        match e.op_class {
            OpClass::OpenDelim(c) => open_stack.push((i, c)),
            OpClass::CloseDelim(c) => {
                if let Some(pos) = open_stack
                    .iter()
                    .rposition(|&(_, oc)| matching_close_delim(oc) == c)
                {
                    let (open_idx, _) = open_stack.remove(pos);
                    matched_delim[open_idx] = true;
                    matched_delim[i] = true;
                    let mut max_a = 0.0f64;
                    let mut max_d = 0.0f64;
                    for mid in &entries[open_idx + 1..i] {
                        max_a = max_a.max(mid.mbox.ascent);
                        max_d = max_d.max(mid.mbox.descent);
                    }
                    if max_a + max_d > 21.0 {
                        stretched_targets[open_idx] = Some((max_a + 1.5, max_d + 1.5));
                        stretched_targets[i] = Some((max_a + 1.5, max_d + 1.5));
                    }
                }
            }
            OpClass::PipeDelim(c) => {
                if let Some((open_idx, oc)) = pipe_open
                    && oc == c
                {
                    pipe_open = None;
                    matched_delim[open_idx] = true;
                    matched_delim[i] = true;
                    let mut max_a = 0.0f64;
                    let mut max_d = 0.0f64;
                    for mid in &entries[open_idx + 1..i] {
                        max_a = max_a.max(mid.mbox.ascent);
                        max_d = max_d.max(mid.mbox.descent);
                    }
                    if max_a + max_d > 21.0 {
                        stretched_targets[open_idx] = Some((max_a + 1.5, max_d + 1.5));
                        stretched_targets[i] = Some((max_a + 1.5, max_d + 1.5));
                    }
                } else {
                    pipe_open = Some((i, delim));
                }
            }
            _ => {}
        }
    }

    // Also stretch truly unmatched delimiters immediately adjacent to a tall sibling
    for i in 0..entries.len() {
        if entries[i].stretchy_delim.is_none() || matched_delim[i] || stretched_targets[i].is_some()
        {
            continue;
        }
        let mut max_a = 0.0f64;
        let mut max_d = 0.0f64;
        let check_left = matches!(
            entries[i].op_class,
            OpClass::CloseDelim(_) | OpClass::PipeDelim(_)
        );
        let check_right = matches!(
            entries[i].op_class,
            OpClass::OpenDelim(_) | OpClass::PipeDelim(_)
        );
        if check_left && i > 0 {
            max_a = max_a.max(entries[i - 1].mbox.ascent);
            max_d = max_d.max(entries[i - 1].mbox.descent);
        }
        if check_right && i + 1 < entries.len() {
            max_a = max_a.max(entries[i + 1].mbox.ascent);
            max_d = max_d.max(entries[i + 1].mbox.descent);
        }
        if max_a + max_d > 21.0 {
            stretched_targets[i] = Some((max_a + 1.5, max_d + 1.5));
        }
    }

    for (i, target) in stretched_targets.into_iter().enumerate() {
        if let (Some((a, d)), Some(ch)) = (target, entries[i].stretchy_delim) {
            entries[i].mbox = build_tall_delim_box(ch, a, d);
        }
    }

    let mut out = MathBox::default();
    let mut cursor_x = 0.0f64;
    let mut prev_is_prefix_ctx = true;
    let mut prev_is_func_name = false;

    for e in entries {
        if e.mbox.width <= 0.0 && e.mbox.items.is_empty() {
            continue;
        }
        // Add a crisp thin space between a multi-char function name (e.g. `cos`, `sin`, `log`)
        // and its following argument (`cos θ`, `sin x`).
        if prev_is_func_name && e.op_class == OpClass::None {
            cursor_x += 1.8;
        }
        let (pad_l, pad_r) = match e.op_class {
            OpClass::Relational => (3.8, 3.8),
            OpClass::Binary => {
                if e.is_sign_op && prev_is_prefix_ctx {
                    (0.5, 0.8)
                } else {
                    (2.8, 2.8)
                }
            }
            OpClass::Punctuation => (0.5, 2.6),
            OpClass::OpenDelim(_) => (0.8, 0.4),
            OpClass::CloseDelim(_) => (0.4, 0.8),
            OpClass::PipeDelim(_) => (1.0, 1.0),
            OpClass::OtherOp => (1.2, 1.2),
            OpClass::None => (0.0, 0.0),
        };
        let placed = pad_box_horizontal(e.mbox, pad_l, pad_r);
        out.ascent = out.ascent.max(placed.ascent);
        out.descent = out.descent.max(placed.descent);
        let w = placed.width;
        out.append_shifted(placed, cursor_x, 0.0, 1.0);
        cursor_x += w;

        prev_is_func_name = e.is_func_name;
        prev_is_prefix_ctx = matches!(
            e.op_class,
            OpClass::Relational
                | OpClass::Binary
                | OpClass::Punctuation
                | OpClass::OpenDelim(_)
                | OpClass::OtherOp
        );
    }

    out.width = cursor_x;
    out
}

fn layout_mfrac(children: &[Handle], node: &Handle, ctx: MathLayoutCtx, depth: usize) -> MathBox {
    if children.len() < 2 {
        return layout_horizontal_children(children, ctx, depth);
    }
    const FRAC_GAP: f64 = 3.0;
    let child_scale = if ctx.frac_depth >= 1 {
        MATH_NESTED_FRAC_SCALE
    } else {
        1.0
    };
    let child_ctx = MathLayoutCtx {
        frac_depth: ctx.frac_depth + 1,
        ..ctx
    };
    let num = layout_math_node(&children[0], child_ctx, depth + 1);
    let den = layout_math_node(&children[1], child_ctx, depth + 1);

    let num_w = num.width * child_scale;
    let num_a = num.ascent * child_scale;
    let num_d = num.descent * child_scale;
    let den_w = den.width * child_scale;
    let den_a = den.ascent * child_scale;
    let den_d = den.descent * child_scale;

    let bar_w = num_w.max(den_w) + 4.0;
    let side_pad = 1.2;
    let bar_x = side_pad;
    let bar_y = -MATH_AXIS;

    let num_x = bar_x + (bar_w - num_w) * 0.5;
    let num_y = bar_y - FRAC_GAP - num_d;
    let den_x = bar_x + (bar_w - den_w) * 0.5;
    let den_y = bar_y + FRAC_GAP + den_a;

    let show_bar = dom_attr_value(node, "linethickness")
        .and_then(|v| {
            let trimmed = v.trim().trim_end_matches("px").trim_end_matches("pt");
            trimmed.parse::<f64>().ok()
        })
        .is_none_or(|t| t > 0.0);

    let mut out = MathBox {
        width: bar_w + 2.0 * side_pad,
        ascent: (-num_y + num_a).max(MATH_AXIS + 1.0),
        descent: (den_y + den_d).max(0.0),
        items: Vec::with_capacity(num.items.len() + den.items.len() + 1),
    };
    out.append_shifted(num, num_x, num_y, child_scale);
    if show_bar && out.items.len() < MAX_MATH_SHAPES {
        out.items.push(PlacedItem {
            key: GlyphKey::HBar(quantize_half(bar_w, 2.0, 600.0)),
            x: bar_x,
            y: bar_y,
            scale: 1.0,
            italic: false,
        });
    }
    out.append_shifted(den, den_x, den_y, child_scale);
    out
}

fn layout_scripts(base: MathBox, sub: Option<MathBox>, sup: Option<MathBox>) -> MathBox {
    let script_x = base.width + 0.6;
    let mut width = base.width;
    let mut ascent = base.ascent;
    let mut descent = base.descent;
    let mut out = MathBox::default();

    let sup_y = sup.as_ref().map(|s| {
        let shift = (base.ascent - 7.5).max(6.2);
        -(shift + s.descent * MATH_SCRIPT_SCALE)
    });

    let sub_y = sub.as_ref().map(|s| {
        let mut y = base.descent * 0.4 + s.ascent * 0.36 + 1.8;
        if let (Some(sy), Some(sp)) = (sup_y, sup.as_ref()) {
            let sup_bot = sy + sp.descent * MATH_SCRIPT_SCALE;
            let min_y = sup_bot + 1.8 + s.ascent * MATH_SCRIPT_SCALE;
            y = y.max(min_y);
        }
        y
    });

    out.append_shifted(base, 0.0, 0.0, 1.0);
    if let (Some(s), Some(sy)) = (sup, sup_y) {
        let sw = s.width * MATH_SCRIPT_SCALE;
        let sa = s.ascent * MATH_SCRIPT_SCALE;
        let sd = s.descent * MATH_SCRIPT_SCALE;
        width = width.max(script_x + sw + 0.4);
        ascent = ascent.max(-sy + sa);
        descent = descent.max((sy + sd).max(0.0));
        out.append_shifted(s, script_x, sy, MATH_SCRIPT_SCALE);
    }
    if let (Some(s), Some(sy)) = (sub, sub_y) {
        let sw = s.width * MATH_SCRIPT_SCALE;
        let sa = s.ascent * MATH_SCRIPT_SCALE;
        let sd = s.descent * MATH_SCRIPT_SCALE;
        width = width.max(script_x + sw + 0.4);
        ascent = ascent.max((-sy + sa).max(0.0));
        descent = descent.max(sy + sd);
        out.append_shifted(s, script_x, sy, MATH_SCRIPT_SCALE);
    }
    out.width = width;
    out.ascent = ascent;
    out.descent = descent;
    out
}

fn layout_radical(rad: MathBox, index: Option<MathBox>) -> MathBox {
    let rw = rad.width.max(6.0);
    let ra = rad.ascent.max(10.0);
    let rd = rad.descent.max(0.5);
    let rw_q = quantize_half(rw, 4.0, 500.0);
    let ra_q = quantize_half(ra, 8.0, 200.0);
    let rd_q = quantize_half(rd, 0.5, 200.0);

    let top_y = -(ra + RADICAL_TOP_CLEAR);
    let bot_y = rd + 0.5;
    let hook_y = ((top_y + bot_y) * 0.5 + 1.5).clamp(top_y + 4.5, bot_y - 4.0);

    let mut shift_x = 0.0f64;
    let mut ascent = ra + RADICAL_TOP_CLEAR + 1.0;
    let descent = bot_y + 0.5;
    let mut out = MathBox::default();

    if let Some(idx) = index {
        let idx_w = idx.width * MATH_ROOT_INDEX_SCALE;
        let idx_a = idx.ascent * MATH_ROOT_INDEX_SCALE;
        let idx_d = idx.descent * MATH_ROOT_INDEX_SCALE;
        shift_x = (idx_w - 3.6).max(0.0);
        let idx_x = shift_x + 3.6 - idx_w;
        let idx_y = hook_y - 2.8 - idx_d;
        ascent = ascent.max(-(idx_y - idx_a));
        out.append_shifted(idx, idx_x, idx_y, MATH_ROOT_INDEX_SCALE);
    }

    if out.items.len() < MAX_MATH_SHAPES {
        out.items.push(PlacedItem {
            key: GlyphKey::Radical(rw_q, ra_q, rd_q),
            x: shift_x,
            y: 0.0,
            scale: 1.0,
            italic: false,
        });
    }
    out.append_shifted(rad, shift_x + RADICAL_SURD_W + 1.8, 0.0, 1.0);
    out.width = shift_x + RADICAL_SURD_W + rw + 3.8;
    out.ascent = ascent;
    out.descent = descent;
    out
}

fn wide_accent_char(node: &Handle) -> Option<char> {
    let NodeData::Element { name, .. } = &node.data else {
        return None;
    };
    if !name.local.as_ref().eq_ignore_ascii_case("mo") {
        return None;
    }
    let mut raw = String::new();
    dom_plain_text(node, &mut raw);
    let mut chars = raw.trim().chars().filter(|&c| !is_invisible_math_char(c));
    let first = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let ch = normalize_math_char(first).ch;
    match ch {
        '¯' | '−' | '_' | '^' | '~' | '→' | '←' | '↔' => Some(ch),
        _ => None,
    }
}

fn layout_over_under(
    base: MathBox,
    under: Option<MathBox>,
    over: Option<MathBox>,
    over_accent: Option<char>,
    under_accent: Option<char>,
) -> MathBox {
    const GAP: f64 = 2.6;
    let over_w = if over_accent.is_some() {
        base.width
    } else {
        over.as_ref().map_or(0.0, |o| o.width * MATH_SCRIPT_SCALE)
    };
    let under_w = if under_accent.is_some() {
        base.width
    } else {
        under.as_ref().map_or(0.0, |u| u.width * MATH_SCRIPT_SCALE)
    };
    let has_limit_script =
        (over.is_some() && over_accent.is_none()) || (under.is_some() && under_accent.is_none());
    let side_pad = if has_limit_script { 2.8 } else { 0.0 };
    let total_w = base.width.max(over_w).max(under_w);
    let base_x = side_pad + (total_w - base.width) * 0.5;
    let mut ascent = base.ascent;
    let mut descent = base.descent;
    let base_w = base.width;
    let base_is_single_italic = base.items.len() == 1
        && (base.items[0].italic || matches!(base.items[0].key, GlyphKey::FontChar(_, true)));

    let mut out = MathBox::default();
    out.append_shifted(base, base_x, 0.0, 1.0);

    if let Some(acc) = over_accent {
        let accent_w = if base_is_single_italic {
            (base_w - 1.2).max(6.0)
        } else {
            base_w.max(6.0)
        };
        let skew_shift = if base_is_single_italic {
            ascent * 0.14
        } else {
            0.0
        };
        let y = -(ascent + 2.2);
        let acc_h = match acc {
            '¯' | '−' | '_' => 1.0,
            '→' | '←' | '↔' => 4.4,
            _ => 3.6,
        };
        if out.items.len() < MAX_MATH_SHAPES {
            out.items.push(PlacedItem {
                key: GlyphKey::WideAccent(acc, quantize_half(accent_w, 6.0, 500.0)),
                x: base_x + skew_shift,
                y,
                scale: 1.0,
                italic: false,
            });
        }
        ascent = ascent + 2.2 + acc_h;
    } else if let Some(o) = over {
        let ow = o.width * MATH_SCRIPT_SCALE;
        let oa = o.ascent * MATH_SCRIPT_SCALE;
        let od = o.descent * MATH_SCRIPT_SCALE;
        let ox = side_pad + (total_w - ow) * 0.5;
        let oy = -(ascent + GAP + od);
        ascent = -oy + oa;
        out.append_shifted(o, ox, oy, MATH_SCRIPT_SCALE);
    }

    if let Some(acc) = under_accent {
        let accent_w = base_w.max(6.0);
        let y = descent + 2.4;
        if out.items.len() < MAX_MATH_SHAPES {
            out.items.push(PlacedItem {
                key: GlyphKey::WideAccent(acc, quantize_half(accent_w, 6.0, 500.0)),
                x: base_x,
                y,
                scale: 1.0,
                italic: false,
            });
        }
        descent = y + 1.5;
    } else if let Some(u) = under {
        let uw = u.width * MATH_SCRIPT_SCALE;
        let ua = u.ascent * MATH_SCRIPT_SCALE;
        let ud = u.descent * MATH_SCRIPT_SCALE;
        let ux = side_pad + (total_w - uw) * 0.5;
        let uy = descent + GAP + ua;
        descent = uy + ud;
        out.append_shifted(u, ux, uy, MATH_SCRIPT_SCALE);
    }

    out.width = total_w + 2.0 * side_pad;
    out.ascent = ascent;
    out.descent = descent;
    out
}

fn layout_mfenced(node: &Handle, children: &[Handle], ctx: MathLayoutCtx, depth: usize) -> MathBox {
    let open = dom_attr_value(node, "open").unwrap_or_else(|| "(".to_owned());
    let close = dom_attr_value(node, "close").unwrap_or_else(|| ")".to_owned());
    let seps_raw = dom_attr_value(node, "separators").unwrap_or_else(|| ",".to_owned());
    let seps: Vec<char> = seps_raw.chars().filter(|c| !c.is_whitespace()).collect();

    let mut inner = MathBox::default();
    let mut cursor_x = 0.0f64;
    for (i, ch) in children.iter().enumerate() {
        if i > 0 && !seps.is_empty() {
            let sep_ch = seps[(i - 1).min(seps.len() - 1)];
            let mut s = String::new();
            s.push(sep_ch);
            let sep_box =
                pad_box_horizontal(layout_text_run(&s, false, MathVariant::Upright), 0.5, 2.6);
            inner.ascent = inner.ascent.max(sep_box.ascent);
            inner.descent = inner.descent.max(sep_box.descent);
            let sw = sep_box.width;
            inner.append_shifted(sep_box, cursor_x, 0.0, 1.0);
            cursor_x += sw;
        }
        let child_box = layout_math_node(ch, ctx, depth + 1);
        inner.ascent = inner.ascent.max(child_box.ascent);
        inner.descent = inner.descent.max(child_box.descent);
        let cw = child_box.width;
        inner.append_shifted(child_box, cursor_x, 0.0, 1.0);
        cursor_x += cw;
    }
    inner.width = cursor_x;

    let make_delim = |s: &str, a: f64, d: f64| -> MathBox {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return MathBox::default();
        }
        let mut chars = trimmed.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            let norm = normalize_math_char(c).ch;
            if a + d > 21.0 && is_stretchy_delim_char(norm) {
                return build_tall_delim_box(norm, a + 1.5, d + 1.5);
            }
        }
        layout_text_run(trimmed, false, MathVariant::Upright)
    };

    let open_box = make_delim(&open, inner.ascent, inner.descent);
    let close_box = make_delim(&close, inner.ascent, inner.descent);

    let mut out = MathBox::default();
    let mut x = 0.0f64;
    for part in [open_box, inner, close_box] {
        out.ascent = out.ascent.max(part.ascent);
        out.descent = out.descent.max(part.descent);
        let pw = part.width;
        out.append_shifted(part, x, 0.0, 1.0);
        x += pw;
    }
    out.width = x;
    out
}

fn layout_mtable(children: &[Handle], ctx: MathLayoutCtx, depth: usize) -> MathBox {
    const COL_GAP: f64 = 10.0;
    const ROW_GAP: f64 = 5.0;

    let mut rows: Vec<Vec<MathBox>> = Vec::new();
    for row_node in children {
        let NodeData::Element { name, .. } = &row_node.data else {
            continue;
        };
        let rtag = name.local.as_ref();
        if rtag.eq_ignore_ascii_case("mtr") || rtag.eq_ignore_ascii_case("mlabeledtr") {
            let row_children = collect_element_children(row_node);
            let mut cells = Vec::with_capacity(row_children.len());
            for cell_node in row_children {
                let cell_children = collect_element_children(&cell_node);
                let cell = if cell_children.is_empty() {
                    layout_math_node(&cell_node, ctx, depth + 2)
                } else {
                    layout_horizontal_children(&cell_children, ctx, depth + 2)
                };
                cells.push(cell);
            }
            if !cells.is_empty() {
                rows.push(cells);
            }
        } else {
            rows.push(vec![layout_math_node(row_node, ctx, depth + 1)]);
        }
    }
    if rows.is_empty() {
        return MathBox::default();
    }

    let num_cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut col_widths = vec![0.0f64; num_cols];
    let mut row_ascents = vec![11.0f64; rows.len()];
    let mut row_descents = vec![2.5f64; rows.len()];

    for (r, row) in rows.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            col_widths[c] = col_widths[c].max(cell.width);
            row_ascents[r] = row_ascents[r].max(cell.ascent);
            row_descents[r] = row_descents[r].max(cell.descent);
        }
    }

    let total_w: f64 = col_widths.iter().sum::<f64>() + COL_GAP * num_cols.saturating_sub(1) as f64;
    let total_h: f64 = row_ascents
        .iter()
        .zip(&row_descents)
        .map(|(a, d)| a + d)
        .sum::<f64>()
        + ROW_GAP * rows.len().saturating_sub(1) as f64;

    let top_y = -MATH_AXIS - total_h * 0.5;
    let mut col_x = Vec::with_capacity(num_cols);
    let mut cx = 0.0f64;
    for &cw in &col_widths {
        col_x.push(cx);
        cx += cw + COL_GAP;
    }

    let mut out = MathBox {
        width: total_w,
        ascent: (MATH_AXIS + total_h * 0.5).max(14.0),
        descent: (total_h * 0.5 - MATH_AXIS).max(0.0),
        items: Vec::new(),
    };

    let mut cur_y = top_y;
    for (r, row) in rows.into_iter().enumerate() {
        let baseline_y = cur_y + row_ascents[r];
        for (c, cell) in row.into_iter().enumerate() {
            let cell_x = col_x[c] + (col_widths[c] - cell.width) * 0.5;
            out.append_shifted(cell, cell_x, baseline_y, 1.0);
        }
        cur_y += row_ascents[r] + row_descents[r] + ROW_GAP;
    }

    out
}

fn parse_mspace_width(node: &Handle) -> f64 {
    let Some(raw) = dom_attr_value(node, "width") else {
        return 6.0;
    };
    let s = raw.trim();
    if s.eq_ignore_ascii_case("veryverythinmathspace") {
        1.5
    } else if s.eq_ignore_ascii_case("verythinmathspace") {
        2.5
    } else if s.eq_ignore_ascii_case("thinmathspace") {
        3.5
    } else if s.eq_ignore_ascii_case("mediummathspace") {
        5.0
    } else if s.eq_ignore_ascii_case("thickmathspace") {
        6.5
    } else if s.eq_ignore_ascii_case("verythickmathspace") {
        8.5
    } else if s.eq_ignore_ascii_case("veryverythickmathspace") {
        10.5
    } else {
        parse_svg_len(s).unwrap_or(6.0).clamp(0.0, 64.0)
    }
}

fn layout_math_node(node: &Handle, ctx: MathLayoutCtx, depth: usize) -> MathBox {
    if depth >= MAX_KVG_TREE_DEPTH {
        return MathBox::default();
    }
    let NodeData::Element { name, .. } = &node.data else {
        if let NodeData::Text { contents } = &node.data {
            let t = contents.borrow();
            let trimmed = t.trim();
            if !trimmed.is_empty() {
                return layout_text_run(trimmed, false, ctx.variant_override);
            }
        }
        return MathBox::default();
    };
    let tag = name.local.as_ref();

    if tag.eq_ignore_ascii_case("annotation") || tag.eq_ignore_ascii_case("annotation-xml") {
        return MathBox::default();
    }
    if tag.eq_ignore_ascii_case("mspace") {
        return MathBox {
            width: parse_mspace_width(node),
            ascent: 0.0,
            descent: 0.0,
            items: Vec::new(),
        };
    }

    if tag.eq_ignore_ascii_case("mi") {
        let mut raw = String::new();
        dom_plain_text(node, &mut raw);
        let trimmed = raw.trim();
        let visible_count = trimmed
            .chars()
            .filter(|c| !c.is_whitespace() && !is_invisible_math_char(*c))
            .count();
        let variant = parse_mathvariant(node, ctx.variant_override);
        let default_italic = visible_count == 1;
        return layout_text_run(trimmed, default_italic, variant);
    }
    if tag.eq_ignore_ascii_case("mn") {
        let mut raw = String::new();
        dom_plain_text(node, &mut raw);
        let variant = parse_mathvariant(node, MathVariant::Upright);
        return layout_text_run(raw.trim(), false, variant);
    }
    if tag.eq_ignore_ascii_case("mo") {
        let mut raw = String::new();
        dom_plain_text(node, &mut raw);
        let trimmed = raw.trim();
        let cls = classify_operator(trimmed);
        let inner = layout_text_run(trimmed, false, MathVariant::Upright);
        return match cls {
            OpClass::Relational => pad_box_horizontal(inner, 3.8, 3.8),
            OpClass::Binary => pad_box_horizontal(inner, 2.8, 2.8),
            OpClass::Punctuation => pad_box_horizontal(inner, 0.5, 2.6),
            _ => inner,
        };
    }
    if tag.eq_ignore_ascii_case("mtext") || tag.eq_ignore_ascii_case("ms") {
        let mut raw = String::new();
        dom_plain_text(node, &mut raw);
        let variant = parse_mathvariant(node, MathVariant::Upright);
        return layout_text_run(raw.trim(), false, variant);
    }

    let children = collect_element_children(node);

    if tag.eq_ignore_ascii_case("semantics") {
        for ch in &children {
            if let NodeData::Element { name: cn, .. } = &ch.data {
                let ct = cn.local.as_ref();
                if !ct.eq_ignore_ascii_case("annotation")
                    && !ct.eq_ignore_ascii_case("annotation-xml")
                {
                    return layout_math_node(ch, ctx, depth + 1);
                }
            }
        }
        return MathBox::default();
    }
    if tag.eq_ignore_ascii_case("mphantom") {
        let mut b = layout_horizontal_children(&children, ctx, depth);
        b.items.clear();
        return b;
    }
    if tag.eq_ignore_ascii_case("mstyle") {
        let child_ctx = MathLayoutCtx {
            variant_override: parse_mathvariant(node, ctx.variant_override),
            ..ctx
        };
        return layout_horizontal_children(&children, child_ctx, depth);
    }
    if tag.eq_ignore_ascii_case("mfrac") {
        return layout_mfrac(&children, node, ctx, depth);
    }
    if tag.eq_ignore_ascii_case("msup") && children.len() >= 2 {
        let base = layout_math_node(&children[0], ctx, depth + 1);
        let sup = layout_math_node(&children[1], ctx, depth + 1);
        return layout_scripts(base, None, Some(sup));
    }
    if tag.eq_ignore_ascii_case("msub") && children.len() >= 2 {
        let base = layout_math_node(&children[0], ctx, depth + 1);
        let sub = layout_math_node(&children[1], ctx, depth + 1);
        return layout_scripts(base, Some(sub), None);
    }
    if tag.eq_ignore_ascii_case("msubsup") && children.len() >= 3 {
        let base = layout_math_node(&children[0], ctx, depth + 1);
        let sub = layout_math_node(&children[1], ctx, depth + 1);
        let sup = layout_math_node(&children[2], ctx, depth + 1);
        return layout_scripts(base, Some(sub), Some(sup));
    }
    if tag.eq_ignore_ascii_case("msqrt") {
        let rad = layout_horizontal_children(&children, ctx, depth);
        return layout_radical(rad, None);
    }
    if tag.eq_ignore_ascii_case("mroot") && children.len() >= 2 {
        let rad = layout_math_node(&children[0], ctx, depth + 1);
        let idx = layout_math_node(&children[1], ctx, depth + 1);
        return layout_radical(rad, Some(idx));
    }
    if tag.eq_ignore_ascii_case("mover") && children.len() >= 2 {
        let base = layout_math_node(&children[0], ctx, depth + 1);
        let accent = wide_accent_char(&children[1]);
        let over = if accent.is_some() {
            None
        } else {
            Some(layout_math_node(&children[1], ctx, depth + 1))
        };
        return layout_over_under(base, None, over, accent, None);
    }
    if tag.eq_ignore_ascii_case("munder") && children.len() >= 2 {
        let base = layout_math_node(&children[0], ctx, depth + 1);
        let accent = wide_accent_char(&children[1]).filter(|&c| matches!(c, '¯' | '−' | '_'));
        let under = if accent.is_some() {
            None
        } else {
            Some(layout_math_node(&children[1], ctx, depth + 1))
        };
        return layout_over_under(base, under, None, None, accent);
    }
    if tag.eq_ignore_ascii_case("munderover") && children.len() >= 3 {
        let base = layout_math_node(&children[0], ctx, depth + 1);
        let under = layout_math_node(&children[1], ctx, depth + 1);
        let over = layout_math_node(&children[2], ctx, depth + 1);
        return layout_over_under(base, Some(under), Some(over), None, None);
    }
    if tag.eq_ignore_ascii_case("mfenced") {
        return layout_mfenced(node, &children, ctx, depth);
    }
    if tag.eq_ignore_ascii_case("mtable") {
        return layout_mtable(&children, ctx, depth);
    }

    if !children.is_empty() {
        return layout_horizontal_children(&children, ctx, depth);
    }

    let mut raw = String::new();
    dom_plain_text(node, &mut raw);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        MathBox::default()
    } else {
        layout_text_run(trimmed, false, ctx.variant_override)
    }
}

/// Compile a MathML `<math>` DOM subtree into a publication-grade 2D vector `KvgDrawing`
/// using crisp Bézier stroke glyphs and deduplicated canonical paths in `bundle`.
fn build_math_kvg_from_dom(
    math_node: &Handle,
    readable: &str,
    bundle: &mut PathBundleBuilder,
) -> KvgDrawing {
    let ctx = MathLayoutCtx {
        frac_depth: 0,
        variant_override: MathVariant::Auto,
    };
    let root = layout_math_node(math_node, ctx, 0);
    if root.items.is_empty() {
        return KvgDrawing {
            view_width: 24.0,
            view_height: 24.0,
            width_em: 1.5,
            height_em: 1.5,
            is_text_glyphs: true,
            alt_text: readable.to_owned(),
            shapes: Vec::new(),
        };
    }

    let raw_w = root.width + 2.0 * MATH_VIEW_PAD;
    let raw_h = root.ascent + root.descent + 2.0 * MATH_VIEW_PAD;
    let view_width = raw_w.ceil().max(16.0);
    let view_height = raw_h.ceil().max(20.0);

    let offset_x = if raw_w < 16.0 {
        (view_width - root.width) * 0.5
    } else {
        MATH_VIEW_PAD
    };
    let offset_y = MATH_VIEW_PAD + (view_height - raw_h) * 0.5 + root.ascent;

    let mut shapes = Vec::with_capacity(root.items.len());

    for item in root.items {
        let path_index = bundle.push_math_glyph_key(item.key);
        let s = item.scale;
        let skew = if item.italic {
            MATH_ITALIC_SKEW * s
        } else {
            0.0
        };
        let is_filled_font = matches!(item.key, GlyphKey::FontChar(_, _));
        shapes.push(KvgShape {
            path_index,
            transform: [s, 0.0, skew, s, offset_x + item.x, offset_y + item.y],
            fill_color: if is_filled_font {
                Some(MATH_INK_COLOR)
            } else {
                None
            },
            fill_opacity: None,
            fill_rule_evenodd: false,
            stroke_color: if is_filled_font {
                None
            } else {
                Some(MATH_INK_COLOR)
            },
            stroke_width: if is_filled_font {
                0.0
            } else {
                (MATH_BASE_STROKE * s).max(MATH_MIN_STROKE)
            },
        });
    }

    // Preserve exact aspect ratio (width_em / height_em == view_width / view_height),
    // scaling proportionally whenever clamped to max width (26.0em) or max height (12.0em).
    let mut width_em = view_width / 16.0;
    let mut height_em = view_height / 16.0;
    if width_em > 26.0 {
        let factor = 26.0 / width_em;
        width_em = 26.0;
        height_em *= factor;
    }
    if height_em > 12.0 {
        let factor = 12.0 / height_em;
        height_em = 12.0;
        width_em *= factor;
    }

    KvgDrawing {
        view_width,
        view_height,
        width_em,
        height_em,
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
    serialize_xml_subtree(math_node, &mut raw_mathml, 0);
    let mut readable_alt = String::new();
    mathml_to_readable_into(math_node, 0, &mut readable_alt);
    if readable_alt.is_empty() {
        return None;
    }
    let display_block = dom_attr_eq_ignore_case(math_node, "display", "block");
    let kvg_preview = build_math_kvg_from_dom(math_node, &readable_alt, bundle);
    if kvg_preview.shapes.is_empty() {
        return None;
    }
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
    IonValue::Struct(vec![
        (155, IonValue::Int(outer_eid as i128)),
        (615, IonValue::Symbol(688)), // math
        (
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
        ),
        (156, IonValue::Symbol(323)),
        (684, IonValue::Symbol(441)), // pan_zoom_viewer
        (157, IonValue::Symbol(outer_style_sid)),
        (159, IonValue::Symbol(270)),
        (146, IonValue::List(vec![seg_node])),
    ])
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
        assert_eq!(block.kvg_preview.shapes.len(), 9);
        // Filled STIX Two Math glyphs use pure black fill (no stroke); structural rules/radicals use black stroke
        let mut filled_count = 0usize;
        let mut stroked_count = 0usize;
        for sh in &block.kvg_preview.shapes {
            if let Some(fill) = sh.fill_color {
                assert_eq!(fill, 0xFF00_0000);
                assert!(sh.stroke_color.is_none());
                filled_count += 1;
            } else {
                assert_eq!(sh.stroke_color, Some(0xFF00_0000));
                assert!(sh.stroke_width >= 0.85);
                stroked_count += 1;
            }
        }
        assert_eq!(filled_count, 7); // E, 2, =, a, b, +, x
        assert_eq!(stroked_count, 2); // fraction bar + radical surd
        // Single-char <mi>E</mi> uses native STIX italic outline (no synthetic skew); <mn>2</mn> is upright and scaled < 1.0
        assert_eq!(block.kvg_preview.shapes[0].transform[2], 0.0);
        assert_eq!(block.kvg_preview.shapes[1].transform[2], 0.0);
        assert!(block.kvg_preview.shapes[1].transform[0] < 1.0);
        assert!(
            block.kvg_preview.shapes[1].transform[5] < block.kvg_preview.shapes[0].transform[5]
        );
        // Exact aspect ratio preservation
        let em_ratio = block.kvg_preview.width_em / block.kvg_preview.height_em;
        let vb_ratio = block.kvg_preview.view_width / block.kvg_preview.view_height;
        assert!((em_ratio - vb_ratio).abs() < 1e-9);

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
        assert!(ion.field(601).is_none());
        assert_eq!(
            ion.field(683)
                .and_then(IonValue::as_list)
                .map(<[IonValue]>::len),
            Some(2)
        );

        // Non-block <math> emitted via mathml_to_ion must also omit $601:$283 (render: inline)
        let inline_block =
            compile_mathml_xml("<math><mi>x</mi><mo>+</mo><mn>1</mn></math>", &mut bundle)
                .expect("compiled inline-display MathML");
        assert!(!inline_block.display_block);
        let inline_ion = mathml_to_ion(
            2010,
            2011,
            2012,
            &inline_block,
            901,
            IonValue::String("alt".into()),
            IonValue::String("mathml".into()),
            902,
            903,
        );
        assert!(inline_ion.field(601).is_none());

        // M3: fill-rule="evenodd" must emit $74: $339 (even_odd symbol), not Int(1)
        let mut svg_bundle = PathBundleBuilder::default();
        let svg = r##"<svg viewBox="0 0 100 100"><path d="M 0 0 L 10 0 L 10 10 Z" fill="#000" fill-rule="evenodd"/><path d="M 0 0 L 5 0 L 5 5 Z" fill="#000"/></svg>"##;
        let drawing = compile_svg_xml(svg, &mut svg_bundle).expect("compiled SVG");
        let kvg_ion = kvg_drawing_to_ion(3000, &drawing, 950, None);
        let shapes = kvg_ion.field(250).and_then(IonValue::as_list).unwrap();
        assert_eq!(shapes[0].field(74).and_then(IonValue::as_symbol), Some(339));
        assert!(shapes[1].field(74).is_none());
    }

    #[test]
    fn rejects_non_ascii_hex_colors_and_empty_mathml_without_panicking() {
        // 3-byte UTF-8 chars (`—`, `あ`) previously triggered a panic slicing `&hex[0..1]`
        assert_eq!(parse_svg_color("#—"), None);
        assert_eq!(parse_svg_color("#あ"), None);
        assert_eq!(parse_svg_color("#——"), None);
        assert_eq!(parse_svg_color("#f0a"), Some(Some(0xFFFF_00AA)));

        let mut bundle = PathBundleBuilder::default();
        assert!(compile_mathml_xml("<math>   </math>", &mut bundle).is_none());
        assert!(compile_mathml_xml("<math><mspace/></math>", &mut bundle).is_none());
    }

    #[test]
    fn deduplicates_mathml_canonical_glyph_paths_with_transforms_and_zero_alloc_colors() {
        let mut bundle = PathBundleBuilder::default();
        let math = r#"<math display="block"><msup><mi>a</mi><mn>2</mn></msup><mo>+</mo><msup><mi>b</mi><mn>2</mn></msup><mo>+</mo><msup><mi>a</mi><mn>2</mn></msup><mo>=</mo><mfrac><mrow><mi>a</mi><mo>+</mo><mi>b</mi></mrow><mn>2</mn></mfrac></math>"#;
        let b1 = compile_mathml_xml(math, &mut bundle).expect("first formula");
        let paths_after_1 = bundle.paths.len();
        // Repeated glyphs (`a`, `2`, `+`, `b`) share canonical path indices within the formula
        assert!(
            b1.kvg_preview.shapes.len() > paths_after_1,
            "expected intra-formula path reuse: {} shapes vs {} unique paths",
            b1.kvg_preview.shapes.len(),
            paths_after_1
        );
        // Distinct letters/digits/operators produce distinct vector paths (never tofu boxes)
        assert!(
            paths_after_1 >= 6,
            "expected distinct glyph outlines, got only {paths_after_1}"
        );
        // Second formula reuses the exact same canonical paths (zero path growth!)
        let b2 = compile_mathml_xml(math, &mut bundle).expect("second formula");
        assert_eq!(bundle.paths.len(), paths_after_1);
        assert_eq!(b1.kvg_preview.shapes[0].transform[4], MATH_VIEW_PAD);
        assert!(b2.kvg_preview.shapes[1].transform[4] > MATH_VIEW_PAD);

        // Zero-alloc parse_svg_color checks
        assert_eq!(parse_svg_color("  CRIMSON "), Some(Some(0xFFDC_143C)));
        assert_eq!(
            parse_svg_color("RGB(100%, 0%, 50%)"),
            Some(Some(0xFFFF_007F))
        );
        assert_eq!(
            parse_svg_color("RGBA(10, 20, 30, 0.5)"),
            Some(Some(0x800A_141E))
        );
        assert_eq!(parse_svg_color("None"), Some(None));
        assert_eq!(parse_svg_color("CurrentColor"), Some(Some(0xFF00_0000)));
    }

    /// Compute the transformed vertical Y bounds `(min_y, max_y)` of a shape in viewBox space.
    fn shape_y_bounds(shape: &KvgShape, path: &KvgPath) -> (f64, f64) {
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        let [a, b, c, d, _e, f] = shape.transform;
        let _ = (a, c);
        let mut i = 0usize;
        let data = &path.0;
        let mut visit = |lx: f64, ly: f64| {
            let y = b * lx + d * ly + f;
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        };
        while i < data.len() {
            match data[i] as i32 {
                0 | 1 => {
                    visit(data[i + 1], data[i + 2]);
                    i += 3;
                }
                2 => {
                    visit(data[i + 1], data[i + 2]);
                    visit(data[i + 3], data[i + 4]);
                    i += 5;
                }
                3 => {
                    visit(data[i + 1], data[i + 2]);
                    visit(data[i + 3], data[i + 4]);
                    visit(data[i + 5], data[i + 6]);
                    i += 7;
                }
                4 => i += 1,
                _ => break,
            }
        }
        (min_y, max_y)
    }

    #[test]
    fn typesets_book32_fourier_equation_in_true_2d_with_distinct_glyphs_and_dedup() {
        let eq = r#"<math display="block"><mrow><mi>F</mi><mo>(</mo><mi>ω</mi><mo>)</mo><mo>=</mo><mfrac><msqrt><msup><mi>a</mi><mn>2</mn></msup><mo>+</mo><msup><mi>b</mi><mn>2</mn></msup></msqrt><mrow><mn>2</mn><mi>π</mi><mi>i</mi></mrow></mfrac></mrow></math>"#;
        let mut bundle = PathBundleBuilder::default();
        let block = compile_mathml_xml(eq, &mut bundle).expect("compiled Book 32 equation");
        let drawing = &block.kvg_preview;

        // 15 placed shapes: F, (, ω, ), =, Radical, a, 2, +, b, 2, FracBar, 2, π, i
        assert_eq!(drawing.shapes.len(), 15);
        // 13 unique canonical paths (`2` appears 3 times and is deduplicated to 1 path!)
        let paths_after_first = bundle.paths.len();
        assert_eq!(paths_after_first, 13);

        // Identify shapes in emission order
        let sh_f = &drawing.shapes[0];
        let sh_lparen = &drawing.shapes[1];
        let sh_omega = &drawing.shapes[2];
        let sh_rparen = &drawing.shapes[3];
        let sh_eq = &drawing.shapes[4];
        let sh_rad = &drawing.shapes[5];
        let sh_a = &drawing.shapes[6];
        let sh_sup_2a = &drawing.shapes[7];
        let sh_plus = &drawing.shapes[8];
        let sh_b = &drawing.shapes[9];
        let sh_sup_2b = &drawing.shapes[10];
        let sh_bar = &drawing.shapes[11];
        let sh_den_2 = &drawing.shapes[12];
        let sh_pi = &drawing.shapes[13];
        let sh_i = &drawing.shapes[14];

        // Distinct glyph paths exist for every unique symbol + radical + fraction bar
        let unique_ids: std::collections::HashSet<usize> = [
            sh_f, sh_lparen, sh_omega, sh_rparen, sh_eq, sh_rad, sh_a, sh_sup_2a, sh_plus, sh_b,
            sh_bar, sh_pi, sh_i,
        ]
        .iter()
        .map(|s| s.path_index)
        .collect();
        assert_eq!(unique_ids.len(), 13);

        // Path deduplication: all three occurrences of `2` share the exact same canonical path!
        assert_eq!(sh_sup_2a.path_index, sh_sup_2b.path_index);
        assert_eq!(sh_sup_2a.path_index, sh_den_2.path_index);

        // Single-char Latin/Greek `<mi>` tokens use genuine STIX Two Math filled italic outlines
        // (no synthetic skew needed; filled black with distinct path from upright variants)
        for italic_sh in [sh_f, sh_omega, sh_a, sh_b, sh_pi, sh_i] {
            assert_eq!(italic_sh.fill_color, Some(0xFF00_0000));
            assert!(italic_sh.stroke_color.is_none());
            assert_eq!(italic_sh.transform[2], 0.0);
        }
        for upright_sh in [sh_lparen, sh_rparen, sh_eq, sh_sup_2a, sh_plus, sh_den_2] {
            assert_eq!(upright_sh.fill_color, Some(0xFF00_0000));
            assert_eq!(upright_sh.transform[2], 0.0);
        }

        // <mfrac>: numerator shapes sit STRICTLY ABOVE fraction bar, denominator STRICTLY BELOW
        let (bar_min_y, bar_max_y) = shape_y_bounds(sh_bar, &bundle.paths[sh_bar.path_index]);
        assert!(
            (bar_min_y - bar_max_y).abs() < 1e-6,
            "fraction bar must be horizontal"
        );
        let bar_y = bar_min_y;
        for (label, num_sh) in [
            ("radical", sh_rad),
            ("a", sh_a),
            ("2a", sh_sup_2a),
            ("+", sh_plus),
            ("b", sh_b),
            ("2b", sh_sup_2b),
        ] {
            let (_min_y, max_y) = shape_y_bounds(num_sh, &bundle.paths[num_sh.path_index]);
            assert!(
                max_y < bar_y - 1.0,
                "numerator shape `{label}` bottom ({max_y}) must be strictly above fraction bar ({bar_y})"
            );
        }
        for (label, den_sh) in [("2", sh_den_2), ("π", sh_pi), ("i", sh_i)] {
            let (min_y, _max_y) = shape_y_bounds(den_sh, &bundle.paths[den_sh.path_index]);
            assert!(
                min_y > bar_y + 1.0,
                "denominator shape `{label}` top ({min_y}) must be strictly below fraction bar ({bar_y})"
            );
        }

        // <msup>: superscript `2`s sit higher (smaller Y) than bases `a` and `b`, scaled < 1.0
        assert!(sh_sup_2a.transform[0] < 1.0 && sh_sup_2a.transform[0] > 0.5);
        assert!(sh_sup_2b.transform[0] < 1.0 && sh_sup_2b.transform[0] > 0.5);
        assert!(sh_sup_2a.transform[5] < sh_a.transform[5] - 4.0);
        assert!(sh_sup_2b.transform[5] < sh_b.transform[5] - 4.0);

        // Exact aspect ratio preservation: width_em / height_em == view_width / view_height
        let em_ratio = drawing.width_em / drawing.height_em;
        let vb_ratio = drawing.view_width / drawing.view_height;
        assert!(
            (em_ratio - vb_ratio).abs() < 1e-9,
            "aspect ratio mismatch: em_ratio={em_ratio} vs vb_ratio={vb_ratio}"
        );

        // Recompiling the same equation + another equation reusing `+`, `=`, `2`, `a` deduplicates paths
        let _block2 = compile_mathml_xml(eq, &mut bundle).expect("second compile");
        assert_eq!(bundle.paths.len(), paths_after_first);

        let eq2 = r#"<math><msup><mi>a</mi><mn>2</mn></msup><mo>+</mo><mi>a</mi><mo>=</mo><mn>2</mn></math>"#;
        let _block3 = compile_mathml_xml(eq2, &mut bundle).expect("third compile");
        assert_eq!(
            bundle.paths.len(),
            paths_after_first,
            "shared glyphs across formulas must not add duplicate paths"
        );
    }

    #[test]
    fn lays_out_complex_2d_mathml_constructs_and_full_glyph_library() {
        // 1. Verify full glyph library coverage: every required character builds a non-empty,
        //    finite path and none collapse into an identical fallback rectangle.
        let required_chars = concat!(
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
            "abcdefghijklmnopqrstuvwxyz",
            "0123456789",
            "αβγδεζηθικλμνξοπρςστυφϕχψω",
            "ΓΔΘΛΞΠΣΦΨΩ",
            "+-−×·⋅÷=≠≈≡<>≤≥±∓∞∂∇∑∏∫∮√()[]{}|‖/\\,.:;!?′'″°",
            "→←↔⇒⇔∈∉⊂⊃⊆⊇∪∩∀∃¬∧∨⊥∥∠∝~^_*"
        );
        for ch in required_chars.chars() {
            let norm = normalize_math_char(ch);
            let path = build_char_glyph_path(norm.ch);
            assert!(
                !path.is_empty(),
                "empty glyph path for '{ch}' (norm '{}')",
                norm.ch
            );
            assert!(
                path.0.iter().all(|v| v.is_finite()),
                "non-finite coord in glyph '{ch}'"
            );
        }
        // Distinctness check across all 26 uppercase, 26 lowercase, 10 digits, and lowercase Greek
        let mut seen = std::collections::HashSet::new();
        for ch in "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789αβγδεζηθικλμνξπρςστυφϕχψωΓΔΘΛΞΠΣΦΨΩ"
            .chars()
        {
            let p = build_char_glyph_path(ch);
            let key: Vec<u64> = p.0.iter().map(|v| v.to_bits()).collect();
            assert!(seen.insert(key), "unexpected duplicate glyph outline for '{ch}'");
        }

        // 2. Test <munderover>, <msubsup>, <mroot>, <mover>, <munder>, <mfenced>, <mtable>,
        //    auto-stretching delimiters, <semantics>/<annotation>, and Math Alphanumeric Unicode
        let complex = r#"
            <math display="block">
                <semantics>
                    <mrow>
                        <munderover>
                            <mo>∑</mo>
                            <mrow><mi>i</mi><mo>=</mo><mn>1</mn></mrow>
                            <mi>n</mi>
                        </munderover>
                        <msubsup><mi>𝑥</mi><mi>i</mi><mn>2</mn></msubsup>
                        <mo>=</mo>
                        <mroot><mi>y</mi><mn>3</mn></mroot>
                        <mo>+</mo>
                        <mover><mi>x</mi><mo>¯</mo></mover>
                        <mo>+</mo>
                        <munder><mi>lim</mi><mrow><mi>t</mi><mo>→</mo><mn>0</mn></mrow></munder>
                        <mo>(</mo>
                        <mfrac><mi>α</mi><mi>β</mi></mfrac>
                        <mo>)</mo>
                        <mfenced open="[" close="]">
                            <mtable>
                                <mtr><mtd><mn>1</mn></mtd><mtd><mn>0</mn></mtd></mtr>
                                <mtr><mtd><mn>0</mn></mtd><mtd><mn>1</mn></mtd></mtr>
                            </mtable>
                        </mfenced>
                    </mrow>
                    <annotation encoding="application/x-tex">\sum_{i=1}^n x_i^2</annotation>
                </semantics>
            </math>
        "#;
        let mut bundle = PathBundleBuilder::default();
        let block = compile_mathml_xml(complex, &mut bundle).expect("compiled complex MathML");
        let drawing = &block.kvg_preview;
        assert!(drawing.shapes.len() >= 20);
        // Aspect ratio holds even if clamped to 26em max width
        let em_ratio = drawing.width_em / drawing.height_em;
        let vb_ratio = drawing.view_width / drawing.view_height;
        assert!((em_ratio - vb_ratio).abs() < 1e-9);
        assert!(drawing.width_em <= 26.0 + 1e-9);
        assert!(drawing.height_em <= 12.0 + 1e-9);

        // 3. Verify very wide equation clamps width_em to 26.0 while preserving exact aspect ratio
        let mut wide_xml = String::from("<math display=\"block\"><mrow>");
        for i in 0..40 {
            if i > 0 {
                wide_xml.push_str("<mo>+</mo>");
            }
            wide_xml.push_str("<msub><mi>x</mi><mn>1</mn></msub>");
        }
        wide_xml.push_str("</mrow></math>");
        let wide_block = compile_mathml_xml(&wide_xml, &mut bundle).expect("compiled wide MathML");
        let wd = &wide_block.kvg_preview;
        assert!((wd.width_em - 26.0).abs() < 1e-9);
        assert!(((wd.width_em / wd.height_em) - (wd.view_width / wd.view_height)).abs() < 1e-9);
    }

    #[test]
    fn decomposes_svg_linear_and_radial_gradients_into_interpolated_kvg_shapes() {
        // Inline SVG matching Book 32 Figure 2.1: rounded rect filled with a multi-stop linearGradient
        // plus a stroke border, and a circle filled with a radialGradient using style="stop-color:..."
        let svg = r##"
            <svg viewBox="0 0 320 180" width="320" height="180" aria-label="Figure 2.1">
                <defs>
                    <linearGradient id="g" x1="0%" y1="0%" x2="100%" y2="100%">
                        <stop offset="0%" stop-color="#1d4ed8"/>
                        <stop offset="50%" style="stop-color:#9333ea;stop-opacity:1"/>
                        <stop offset="100%" stop-color="#f97316"/>
                    </linearGradient>
                    <radialGradient id="rg" cx="50%" cy="50%" r="50%">
                        <stop offset="0%" style="stop-color:#fef08a;stop-opacity:1"/>
                        <stop offset="100%" stop-color="#dc2626" stop-opacity="0.85"/>
                    </radialGradient>
                </defs>
                <rect x="12" y="16" width="180" height="110" rx="12" fill="url(#g)" stroke="#111827" stroke-width="2"/>
                <circle cx="255" cy="71" r="45" fill="url(#rg)"/>
            </svg>
        "##;

        let mut bundle = PathBundleBuilder::default();
        let drawing = compile_svg_xml(svg, &mut bundle).expect("compiled gradient SVG");
        assert_eq!(drawing.alt_text, "Figure 2.1");

        // Linear gradient rect emits ~32 clipped strips + 1 stroke-only overlay on top,
        // and radial gradient circle emits 20 concentric scaled rings sharing 1 canonical path.
        let stroke_overlays: Vec<&KvgShape> = drawing
            .shapes
            .iter()
            .filter(|s| s.fill_color.is_none() && s.stroke_color == Some(0xFF11_1827))
            .collect();
        assert_eq!(
            stroke_overlays.len(),
            1,
            "expected 1 stroke overlay on top of linear gradient"
        );

        let stroke_idx = drawing
            .shapes
            .iter()
            .position(|s| s.fill_color.is_none() && s.stroke_color == Some(0xFF11_1827))
            .unwrap();
        let linear_strips = &drawing.shapes[..stroke_idx];
        assert!(
            linear_strips.len() >= 28,
            "expected >= 28 clipped linear gradient strips, got {}",
            linear_strips.len()
        );
        let linear_colors: std::collections::HashSet<u32> =
            linear_strips.iter().filter_map(|s| s.fill_color).collect();
        assert!(
            linear_colors.len() >= 16,
            "expected >= 16 distinct interpolated linear gradient fill colors, got {}",
            linear_colors.len()
        );
        // Verify gradient progression starts near blue (#1d4ed8) and ends near orange (#f97316)
        let first_rgb = linear_strips.first().unwrap().fill_color.unwrap();
        let last_rgb = linear_strips.last().unwrap().fill_color.unwrap();
        assert!(
            (first_rgb & 0xFF) > ((first_rgb >> 16) & 0xFF),
            "start should be blue-dominant"
        );
        assert!(
            ((last_rgb >> 16) & 0xFF) > (last_rgb & 0xFF),
            "end should be orange/red-dominant"
        );

        // Radial gradient emits 20 concentric shapes sharing 1 canonical circle path in path_bundle
        let radial_rings = &drawing.shapes[stroke_idx + 1..];
        assert_eq!(radial_rings.len(), 20);
        let radial_path_ids: std::collections::HashSet<usize> =
            radial_rings.iter().map(|s| s.path_index).collect();
        assert_eq!(
            radial_path_ids.len(),
            1,
            "radial rings must share 1 deduplicated path"
        );
        let radial_colors: std::collections::HashSet<u32> =
            radial_rings.iter().filter_map(|s| s.fill_color).collect();
        assert!(
            radial_colors.len() >= 16,
            "expected >= 16 distinct interpolated radial gradient colors, got {}",
            radial_colors.len()
        );
        // Outer radial ring carries stop-opacity 0.85 while inner ring is opaque
        assert!(radial_rings.first().unwrap().fill_opacity.is_some());
        assert!(radial_rings.last().unwrap().fill_opacity.is_none());

        // Serializes cleanly to valid KVG `$272` Ion with deduplicated `$692` path_bundle
        let ion = kvg_drawing_to_ion(4000, &drawing, 960, None);
        assert_eq!(ion.field(159).and_then(IonValue::as_symbol), Some(272));
        assert_eq!(
            ion.field(250)
                .and_then(IonValue::as_list)
                .map(<[IonValue]>::len),
            Some(drawing.shapes.len())
        );

        // Also test userSpaceOnUse + gradientTransform + <path> + href inheritance
        let svg_user = r##"
            <svg viewBox="0 0 200 100" width="200" height="100">
                <defs>
                    <linearGradient id="base">
                        <stop offset="0" stop-color="#000000"/>
                        <stop offset="1" stop-color="#ffffff"/>
                    </linearGradient>
                    <linearGradient id="derived" href="#base" gradientUnits="userSpaceOnUse" x1="20" y1="0" x2="180" y2="0" gradientTransform="rotate(15 100 50)"/>
                </defs>
                <path d="M 10 10 L 190 10 L 170 90 L 30 90 Z" fill="url(#derived)"/>
            </svg>
        "##;
        let mut bundle2 = PathBundleBuilder::default();
        let d2 = compile_svg_xml(svg_user, &mut bundle2).expect("compiled userSpaceOnUse gradient");
        let colors2: std::collections::HashSet<u32> =
            d2.shapes.iter().filter_map(|s| s.fill_color).collect();
        assert!(colors2.len() >= 16);
    }

    #[test]
    fn canonicalizes_single_rect_math_glyphs_to_top_left_clockwise_for_krf4() {
        for ch in ['−', '-', '_', '|'] {
            let (glyph, _) =
                crate::engine::kvg_math_font::lookup_math_glyph(ch, false).expect("STIX glyph");
            let p = glyph.to_kvg_path();
            assert_eq!(
                p.0.len(),
                13,
                "expected 4-vertex closed rect for {ch:?}, got len {}",
                p.0.len()
            );
            let (x0, y0) = (p.0[1], p.0[2]);
            let (x1, y1) = (p.0[4], p.0[5]);
            let (x2, y2) = (p.0[7], p.0[8]);
            let (x3, y3) = (p.0[10], p.0[11]);
            assert!(
                x1 > x0 && (y1 - y0).abs() < 1e-6,
                "{ch:?} must start at top-left going right: ({x0},{y0})->({x1},{y1})"
            );
            assert!(
                (x2 - x1).abs() < 1e-6 && y2 > y1,
                "{ch:?} must go down on right edge"
            );
            assert!(
                (x3 - x0).abs() < 1e-6 && (y3 - y2).abs() < 1e-6,
                "{ch:?} must close at bottom-left"
            );
        }
    }
}
