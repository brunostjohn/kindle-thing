use super::KvgPath;

// ============================================================================
// Affine Transform Math (2x3 SVG / KVG Matrix [a, b, c, d, e, f])
// ============================================================================

pub(super) const IDENTITY: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

pub(super) fn mul_matrix(m1: [f64; 6], m2: [f64; 6]) -> [f64; 6] {
    [
        m1[0] * m2[0] + m1[2] * m2[1],
        m1[1] * m2[0] + m1[3] * m2[1],
        m1[0] * m2[2] + m1[2] * m2[3],
        m1[1] * m2[2] + m1[3] * m2[3],
        m1[0] * m2[4] + m1[2] * m2[5] + m1[4],
        m1[1] * m2[4] + m1[3] * m2[5] + m1[5],
    ]
}

pub(super) fn next_svg_number(s: &str, i: &mut usize) -> Option<f64> {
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

pub(super) fn parse_up_to_6_numbers(s: &str) -> ([f64; 6], usize) {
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

pub(super) fn parse_svg_transform(raw: &str) -> [f64; 6] {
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

pub(super) fn parse_svg_points(s: &str, close: bool) -> KvgPath {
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
