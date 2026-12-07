use crate::engine::ion::{IonValue, SID_VERSION};

// ============================================================================
// 1. Rich List Numbering & Bullet Styles ($340-$347, $694-$695, $736-$748, $791-$796, $551-$553)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ListStyleKind {
    Disc,
    Circle,
    Square,
    Decimal,
    LowerRoman,
    UpperRoman,
    LowerAlpha,
    UpperAlpha,
    DecimalLeadingZero,
    LowerGreek,
    UpperGreek,
    CjkIdeographic,
    Hiragana,
    Katakana,
    ArabicIndic,
    Persian,
    None,
}

pub fn parse_css_list_style_type(val: &str) -> Option<ListStyleKind> {
    crate::engine::epub_rich::with_ascii_lower(val.trim(), |s| match s {
        "disc" => Some(ListStyleKind::Disc),
        "circle" => Some(ListStyleKind::Circle),
        "square" => Some(ListStyleKind::Square),
        "decimal" => Some(ListStyleKind::Decimal),
        "lower-roman" => Some(ListStyleKind::LowerRoman),
        "upper-roman" => Some(ListStyleKind::UpperRoman),
        "lower-alpha" | "lower-latin" => Some(ListStyleKind::LowerAlpha),
        "upper-alpha" | "upper-latin" => Some(ListStyleKind::UpperAlpha),
        "decimal-leading-zero" => Some(ListStyleKind::DecimalLeadingZero),
        "lower-greek" => Some(ListStyleKind::LowerGreek),
        "upper-greek" => Some(ListStyleKind::UpperGreek),
        "cjk-ideographic" | "trad-chinese-informal" | "simp-chinese-informal" => {
            Some(ListStyleKind::CjkIdeographic)
        }
        "hiragana" => Some(ListStyleKind::Hiragana),
        "katakana" => Some(ListStyleKind::Katakana),
        "arabic-indic" => Some(ListStyleKind::ArabicIndic),
        "persian" => Some(ListStyleKind::Persian),
        "none" => Some(ListStyleKind::None),
        _ => None,
    })
}

/// Map `ListStyleKind` to its verified official Amazon `YJ_symbols` v10 ID.
pub const fn list_style_kfx_symbol(kind: ListStyleKind) -> u32 {
    match kind {
        ListStyleKind::Disc => 340,
        ListStyleKind::Square => 341,
        ListStyleKind::Circle => 342,
        ListStyleKind::Decimal => 343,
        ListStyleKind::LowerRoman => 344,
        ListStyleKind::UpperRoman => 345,
        ListStyleKind::LowerAlpha => 346,
        ListStyleKind::UpperAlpha => 347,
        ListStyleKind::None => 349,
        ListStyleKind::ArabicIndic => 694,
        ListStyleKind::Persian => 695,
        ListStyleKind::CjkIdeographic => 736,
        ListStyleKind::Hiragana => 739,
        ListStyleKind::Katakana => 741,
        ListStyleKind::LowerGreek => 791,
        ListStyleKind::UpperGreek => 792,
        ListStyleKind::DecimalLeadingZero => 796,
    }
}

pub fn parse_css_list_style_position(val: &str) -> Option<u32> {
    let t = val.trim();
    if t.eq_ignore_ascii_case("inside") {
        Some(552)
    } else if t.eq_ignore_ascii_case("outside") {
        Some(553)
    } else {
        None
    }
}

/// Map HTML `<ol type="a|A|i|I|1">` attribute to `ListStyleKind`.
pub fn list_style_from_html_type(attr: &str) -> Option<ListStyleKind> {
    match attr.trim() {
        "1" => Some(ListStyleKind::Decimal),
        "a" => Some(ListStyleKind::LowerAlpha),
        "A" => Some(ListStyleKind::UpperAlpha),
        "i" => Some(ListStyleKind::LowerRoman),
        "I" => Some(ListStyleKind::UpperRoman),
        _ => None,
    }
}

// ============================================================================
// 2. Table Complexity Metadata ($821-$825)
// ============================================================================

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TableMetrics {
    pub row_count: usize,
    pub col_count: usize,
    pub cell_count: usize,
    pub char_count: usize,
}

impl TableMetrics {
    pub const fn is_large_table(self) -> bool {
        self.col_count >= 4
            || self.row_count >= 12
            || self.cell_count >= 25
            || self.char_count >= 500
    }

    /// Encode `$821 table_metadata` struct:
    /// `{ $822 table_row_count, $823 table_column_count, $824 table_cell_count, $825 table_character_count }`.
    pub fn to_ion(self) -> IonValue {
        IonValue::Struct(vec![
            (822, IonValue::Int(self.row_count as i128)),
            (823, IonValue::Int(self.col_count as i128)),
            (824, IonValue::Int(self.cell_count as i128)),
            (825, IonValue::Int(self.char_count as i128)),
        ])
    }
}

// ============================================================================
// 3. Fine-Grained Line-Breaking, White-Space, Word-Break, Text-Overflow & Overlines
// ============================================================================

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextFlowExtras {
    pub overline: bool,
    pub overline_color: Option<u32>,
    pub white_space_nowrap: bool,
    pub word_break_all: bool,
    pub text_overflow_ellipsis: bool,
    pub line_break_sid: Option<u32>, // $781 loose, $782 strict, $783 anywhere, $350 normal
}

impl TextFlowExtras {
    pub fn is_empty(&self) -> bool {
        !self.overline
            && self.overline_color.is_none()
            && !self.white_space_nowrap
            && !self.word_break_all
            && !self.text_overflow_ellipsis
            && self.line_break_sid.is_none()
    }
}

pub fn parse_text_flow_css(key: &str, val: &str, out: &mut TextFlowExtras) {
    match key {
        "text-decoration" | "text-decoration-line" => {
            if val.contains("overline") {
                out.overline = true;
            }
        }
        "text-decoration-color" => {
            if let Some(c) = crate::engine::kvg::parse_svg_color(val).flatten() {
                out.overline_color = Some(c);
            }
        }
        "white-space" => {
            if val == "nowrap" {
                out.white_space_nowrap = true;
            }
        }
        "word-break" => {
            if val == "break-all" {
                out.word_break_all = true;
            }
        }
        "text-overflow" => {
            if val == "ellipsis" {
                out.text_overflow_ellipsis = true;
            }
        }
        "line-break" | "-epub-line-break" | "-webkit-line-break" => {
            out.line_break_sid = match val {
                "loose" => Some(781),
                "strict" => Some(782),
                "anywhere" => Some(783),
                "normal" => Some(350),
                _ => out.line_break_sid,
            };
        }
        _ => {}
    }
}

pub fn merge_text_flow(dst: &mut TextFlowExtras, src: &TextFlowExtras) {
    if src.overline {
        dst.overline = true;
    }
    if src.overline_color.is_some() {
        dst.overline_color = src.overline_color;
    }
    if src.white_space_nowrap {
        dst.white_space_nowrap = true;
    }
    if src.word_break_all {
        dst.word_break_all = true;
    }
    if src.text_overflow_ellipsis {
        dst.text_overflow_ellipsis = true;
    }
    if src.line_break_sid.is_some() {
        dst.line_break_sid = src.line_break_sid;
    }
}

pub fn append_text_flow_ion(extras: &TextFlowExtras, fields: &mut Vec<(u32, IonValue)>) {
    if extras.overline {
        fields.push((554, IonValue::Symbol(328))); // overline: solid
        if let Some(c) = extras.overline_color {
            fields.push((555, IonValue::Int(c as i128))); // overline_color
        }
    }
    if extras.white_space_nowrap {
        fields.push((45, IonValue::Bool(true))); // no_break (official KP3 3.107.0 nowrap symbol)
    }
    if extras.word_break_all {
        fields.push((569, IonValue::Symbol(570))); // word_break: break_all
    }
    if extras.text_overflow_ellipsis {
        fields.push((566, IonValue::Symbol(567))); // text_overflow: ellipsis
    }
    if let Some(lb) = extras.line_break_sid {
        fields.push((780, IonValue::Symbol(lb))); // line_break
    }
}

// ============================================================================
// 4. CSS Linear, Conic & Radial Gradients (Parser + Smooth JPEG Rasterizer)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GradientKind {
    Linear,
    Conic,
    Radial,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GradientStop {
    pub color_argb: u32,
    pub position_pct: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CssGradient {
    pub kind: GradientKind,
    pub is_conic: bool,
    pub angle_deg: Option<i16>,
    pub direction_sid: Option<u32>,
    pub stops: Vec<GradientStop>,
}

fn parse_css_angle_deg(raw: &str) -> Option<f64> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(n) = s.strip_suffix("deg") {
        n.trim().parse::<f64>().ok()
    } else if let Some(n) = s.strip_suffix("turn") {
        n.trim().parse::<f64>().ok().map(|v| v * 360.0)
    } else if let Some(n) = s.strip_suffix("grad") {
        n.trim().parse::<f64>().ok().map(|v| v * 0.9)
    } else if let Some(n) = s.strip_suffix("rad") {
        n.trim().parse::<f64>().ok().map(f64::to_degrees)
    } else {
        None
    }
}

pub fn parse_css_gradient(raw: &str) -> Option<CssGradient> {
    let trimmed = raw.trim();
    // Fast reject: almost all `background` values are solid colors or `url(...)`, not gradients.
    let tb = trimmed.as_bytes();
    if !crate::engine::epub_rich::contains_ascii_ignore_case(trimmed, "gradient(") {
        return None;
    }

    let candidates = [
        (
            crate::engine::epub_rich::find_ascii_ignore_case(tb, b"linear-gradient("),
            "linear-gradient(".len(),
            GradientKind::Linear,
        ),
        (
            crate::engine::epub_rich::find_ascii_ignore_case(tb, b"conic-gradient("),
            "conic-gradient(".len(),
            GradientKind::Conic,
        ),
        (
            crate::engine::epub_rich::find_ascii_ignore_case(tb, b"radial-gradient("),
            "radial-gradient(".len(),
            GradientKind::Radial,
        ),
    ];
    let (idx, prefix_len, kind) = candidates
        .into_iter()
        .filter_map(|(pos, len, k)| pos.map(|p| (p, len, k)))
        .min_by_key(|(pos, _, _)| *pos)?;
    let prefix = &trimmed[idx + prefix_len..];

    // Extract balanced paren body
    let mut depth = 1i32;
    let mut end_idx = None;
    for (i, ch) in prefix.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    end_idx = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let inner = &prefix[..end_idx?];

    // Split top-level comma arguments (respecting rgb(...)/rgba(...) parens)
    let mut args = Vec::new();
    let mut start = 0usize;
    let mut pdepth = 0i32;
    for (i, ch) in inner.char_indices() {
        match ch {
            '(' => pdepth += 1,
            ')' => pdepth -= 1,
            ',' if pdepth == 0 => {
                args.push(inner[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    args.push(inner[start..].trim());

    let mut angle_deg = None;
    let mut direction_sid = None;
    let mut stops = Vec::new();
    for (i, arg) in args.iter().enumerate() {
        let la = arg.to_ascii_lowercase();
        if i == 0 {
            match kind {
                GradientKind::Linear => {
                    if la.starts_with("to ") {
                        direction_sid = match la.as_str() {
                            "to right" => Some(807),
                            "to left" => Some(808),
                            "to top" => Some(809),
                            "to bottom" => Some(810),
                            "to top right" | "to right top" => Some(811),
                            "to top left" | "to left top" => Some(812),
                            "to bottom right" | "to right bottom" => Some(813),
                            "to bottom left" | "to left bottom" => Some(814),
                            _ => None,
                        };
                        continue;
                    }
                    if let Some(deg) = parse_css_angle_deg(&la) {
                        angle_deg = Some(deg.round() as i16);
                        continue;
                    }
                }
                GradientKind::Conic => {
                    if let Some(rest) = la.strip_prefix("from ") {
                        let angle_tok = rest.split_whitespace().next().unwrap_or("");
                        if let Some(deg) = parse_css_angle_deg(angle_tok) {
                            angle_deg = Some(deg.round() as i16);
                        }
                        continue;
                    }
                    if la.starts_with("at ") {
                        continue;
                    }
                    if let Some(deg) = parse_css_angle_deg(&la) {
                        angle_deg = Some(deg.round() as i16);
                        continue;
                    }
                }
                GradientKind::Radial => {
                    let is_radial_shape = la == "circle"
                        || la == "ellipse"
                        || la.starts_with("circle ")
                        || la.starts_with("ellipse ")
                        || la.starts_with("closest-")
                        || la.starts_with("farthest-")
                        || la.starts_with("at ")
                        || la.contains(" at ");
                    if is_radial_shape {
                        continue;
                    }
                }
            }
        }
        // Parse stop: "<color> [pos%|deg]"
        let mut color_opt = None;
        let mut pos_opt = None;
        if let Some(c) = crate::engine::kvg::parse_svg_color(arg).flatten() {
            color_opt = Some(c);
        } else {
            // Split last whitespace token if it is a percentage or conic angle
            let parts: Vec<&str> = arg.rsplitn(2, char::is_whitespace).collect();
            if parts.len() == 2 {
                if let Some(pct_s) = parts[0].strip_suffix('%')
                    && let Ok(pct) = pct_s.parse::<f64>()
                {
                    pos_opt = Some(pct.clamp(0.0, 100.0).round() as u8);
                    color_opt = crate::engine::kvg::parse_svg_color(parts[1]).flatten();
                } else if kind == GradientKind::Conic
                    && let Some(deg) = parse_css_angle_deg(parts[0])
                {
                    pos_opt = Some(((deg / 360.0) * 100.0).clamp(0.0, 100.0).round() as u8);
                    color_opt = crate::engine::kvg::parse_svg_color(parts[1]).flatten();
                }
            }
        }
        if let Some(color_argb) = color_opt {
            stops.push(GradientStop {
                color_argb,
                position_pct: pos_opt,
            });
        }
    }

    if stops.len() < 2 {
        return None;
    }
    Some(CssGradient {
        kind,
        is_conic: kind == GradientKind::Conic,
        angle_deg,
        direction_sid,
        stops,
    })
}

fn resolve_gradient_stops(grad: &CssGradient) -> Vec<(f64, [f64; 3])> {
    let n = grad.stops.len();
    if n == 0 {
        return Vec::new();
    }
    let mut positions: Vec<Option<f64>> = grad
        .stops
        .iter()
        .map(|s| s.position_pct.map(|p| (p as f64 / 100.0).clamp(0.0, 1.0)))
        .collect();
    if positions[0].is_none() {
        positions[0] = Some(0.0);
    }
    if n > 1 && positions[n - 1].is_none() {
        positions[n - 1] = Some(1.0);
    }
    // Linearly distribute any unspecified intermediate stops between known endpoints.
    let mut i = 0usize;
    while i < n {
        if positions[i].is_some() {
            i += 1;
            continue;
        }
        let start_idx = i - 1;
        let start_pos = positions[start_idx].unwrap_or(0.0);
        let mut end_idx = i;
        while end_idx < n && positions[end_idx].is_none() {
            end_idx += 1;
        }
        let end_pos = positions.get(end_idx).and_then(|p| *p).unwrap_or(1.0);
        let span = (end_idx - start_idx) as f64;
        for (k, slot) in positions[start_idx + 1..end_idx].iter_mut().enumerate() {
            *slot = Some(start_pos + (end_pos - start_pos) * ((k + 1) as f64 / span));
        }
        i = end_idx + 1;
    }

    let mut out = Vec::with_capacity(n);
    let mut prev_pos = 0.0f64;
    for (stop, pos_opt) in grad.stops.iter().zip(positions) {
        let pos = pos_opt.unwrap_or(prev_pos).max(prev_pos).clamp(0.0, 1.0);
        prev_pos = pos;
        let a = ((stop.color_argb >> 24) & 0xFF) as f64 / 255.0;
        let r = ((stop.color_argb >> 16) & 0xFF) as f64;
        let g = ((stop.color_argb >> 8) & 0xFF) as f64;
        let b = (stop.color_argb & 0xFF) as f64;
        // Composite semi-transparent stops over white for opaque JPEG output
        let rgb = [
            r * a + 255.0 * (1.0 - a),
            g * a + 255.0 * (1.0 - a),
            b * a + 255.0 * (1.0 - a),
        ];
        out.push((pos, rgb));
    }
    out
}

fn sample_gradient_rgb(stops: &[(f64, [f64; 3])], t: f64) -> [u8; 3] {
    if stops.is_empty() {
        return [0, 0, 0];
    }
    let t = t.clamp(0.0, 1.0);
    if t <= stops[0].0 {
        let c = stops[0].1;
        return [
            c[0].round().clamp(0.0, 255.0) as u8,
            c[1].round().clamp(0.0, 255.0) as u8,
            c[2].round().clamp(0.0, 255.0) as u8,
        ];
    }
    let last = stops[stops.len() - 1];
    if t >= last.0 {
        let c = last.1;
        return [
            c[0].round().clamp(0.0, 255.0) as u8,
            c[1].round().clamp(0.0, 255.0) as u8,
            c[2].round().clamp(0.0, 255.0) as u8,
        ];
    }
    for win in stops.windows(2) {
        let (p0, c0) = win[0];
        let (p1, c1) = win[1];
        if t <= p1 {
            let span = p1 - p0;
            let f = if span > 1e-6 {
                ((t - p0) / span).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let inv = 1.0 - f;
            return [
                (c0[0] * inv + c1[0] * f).round().clamp(0.0, 255.0) as u8,
                (c0[1] * inv + c1[1] * f).round().clamp(0.0, 255.0) as u8,
                (c0[2] * inv + c1[2] * f).round().clamp(0.0, 255.0) as u8,
            ];
        }
    }
    let c = last.1;
    [
        c[0].round().clamp(0.0, 255.0) as u8,
        c[1].round().clamp(0.0, 255.0) as u8,
        c[2].round().clamp(0.0, 255.0) as u8,
    ]
}

/// Compute an opaque ARGB (`0xFFRRGGBB`) fallback fill color from the midpoint of a CSS gradient.
pub fn gradient_fallback_argb(grad: &CssGradient) -> u32 {
    let stops = resolve_gradient_stops(grad);
    if stops.is_empty() {
        return 0xFF00_0000;
    }
    let [r, g, b] = sample_gradient_rgb(&stops, 0.5);
    0xFF00_0000 | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

/// Render a CSS `linear-gradient`, `conic-gradient`, or `radial-gradient` into an RGB8 image.
fn render_gradient_rgb_image(
    grad: &CssGradient,
    width: u32,
    height: u32,
) -> Option<image::RgbImage> {
    if width == 0 || height == 0 || grad.stops.len() < 2 {
        return None;
    }
    let stops = resolve_gradient_stops(grad);
    let mut rgb = image::RgbImage::new(width, height);
    let w_f = width as f64;
    let h_f = height as f64;

    match grad.kind {
        GradientKind::Linear => {
            let deg = grad
                .angle_deg
                .map(|d| d as f64)
                .or_else(|| {
                    grad.direction_sid.map(|sid| match sid {
                        809 => 0.0,   // to top
                        811 => 45.0,  // to top right
                        807 => 90.0,  // to right
                        813 => 135.0, // to bottom right
                        810 => 180.0, // to bottom
                        814 => 225.0, // to bottom left
                        808 => 270.0, // to left
                        812 => 315.0, // to top left
                        _ => 180.0,
                    })
                })
                .unwrap_or(180.0);
            let rad = deg.to_radians();
            let vx = rad.sin();
            let vy = -rad.cos();
            let denom = (vx.abs() + vy.abs()).max(1e-6);

            let raw: &mut [u8] = rgb.as_mut();
            let row_stride = (width as usize) * 3;
            for y in 0..height {
                let dy = (y as f64 + 0.5) / h_f - 0.5;
                let dy_vy = dy * vy;
                let row = &mut raw[(y as usize) * row_stride..(y as usize + 1) * row_stride];
                for (x, px) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    let dx = (x as f64 + 0.5) / w_f - 0.5;
                    let t = (0.5 + (dx * vx + dy_vy) / denom).clamp(0.0, 1.0);
                    *px = sample_gradient_rgb(&stops, t);
                }
            }
        }
        GradientKind::Conic => {
            let start_deg = grad.angle_deg.unwrap_or(0) as f64;
            let raw: &mut [u8] = rgb.as_mut();
            let row_stride = (width as usize) * 3;
            for y in 0..height {
                let dy = (y as f64 + 0.5) / h_f - 0.5;
                let neg_dy = -dy;
                let row = &mut raw[(y as usize) * row_stride..(y as usize + 1) * row_stride];
                for (x, px) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    let dx = (x as f64 + 0.5) / w_f - 0.5;
                    // CSS conic angle: 0deg is straight up (0, -1), increasing clockwise
                    let theta_deg = dx.atan2(neg_dy).to_degrees();
                    let t = (theta_deg - start_deg).rem_euclid(360.0) / 360.0;
                    *px = sample_gradient_rgb(&stops, t);
                }
            }
        }
        GradientKind::Radial => {
            let max_dist = std::f64::consts::FRAC_1_SQRT_2;
            let raw: &mut [u8] = rgb.as_mut();
            let row_stride = (width as usize) * 3;
            for y in 0..height {
                let dy = (y as f64 + 0.5) / h_f - 0.5;
                let dy2 = dy * dy;
                let row = &mut raw[(y as usize) * row_stride..(y as usize + 1) * row_stride];
                for (x, px) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    let dx = (x as f64 + 0.5) / w_f - 0.5;
                    let dist = (dx * dx + dy2).sqrt();
                    let t = (dist / max_dist).clamp(0.0, 1.0);
                    *px = sample_gradient_rgb(&stops, t);
                }
            }
        }
    }

    Some(rgb)
}

/// Smoothly rasterize a CSS `linear-gradient`, `conic-gradient`, or `radial-gradient`
/// into an opaque baseline RGB JPEG suitable for KFX `$479 background_image`.
pub fn rasterize_gradient_jpeg(grad: &CssGradient, width: u32, height: u32) -> Option<Vec<u8>> {
    let rgb = render_gradient_rgb_image(grad, width, height)?;
    crate::engine::images::encode_opaque_jpeg_rgb(&rgb, 90).ok()
}

/// Map a CSS gradient to Amazon's native KFX `$263 gradient` `$109 gradient_type` symbol
/// supported by Kindle `libYJR` `SkiaGradient` (`$322 horizontal`, `$323 vertical`, `$327 radial`),
/// plus whether stops must be reversed (for right-to-left or bottom-to-top CSS directions).
/// Returns `None` for `conic-gradient` (which has no native `SkiaGradient` mode and must keep
/// the raster `$479 background_image` fallback).
pub fn native_kfx_gradient_type(grad: &CssGradient) -> Option<(u32, bool)> {
    if grad.stops.len() < 2 {
        return None;
    }
    match grad.kind {
        GradientKind::Conic => None,
        GradientKind::Radial => Some((327, false)), // $327 radial
        GradientKind::Linear => {
            if grad.is_conic {
                return None;
            }
            let deg = grad
                .angle_deg
                .map(|d| d as f64)
                .or_else(|| {
                    grad.direction_sid.map(|sid| match sid {
                        809 => 0.0,   // to top
                        811 => 45.0,  // to top right
                        807 => 90.0,  // to right
                        813 => 135.0, // to bottom right
                        810 => 180.0, // to bottom
                        814 => 225.0, // to bottom left
                        808 => 270.0, // to left
                        812 => 315.0, // to top left
                        _ => 180.0,
                    })
                })
                .unwrap_or(180.0);
            let rad = deg.to_radians();
            let vx = rad.sin();
            let vy = -rad.cos();
            // Favor `$322 horizontal` for horizontal & 45°/135° diagonal gradients (landscape cards)
            // and `$323 vertical` for vertical-dominant directions.
            if vx.abs() + 1e-6 >= vy.abs() {
                Some((322, vx < 0.0)) // $322 horizontal (left->right; reverse if pointing left)
            } else {
                Some((323, vy < 0.0)) // $323 vertical (top->bottom; reverse if pointing up)
            }
        }
    }
}

/// Serialize a CSS linear or radial gradient into a native KFX `$263 gradient` entity payload:
/// `{ $177 gradient_name: grad_sid, $109 gradient_type: $322|$323|$327, $110 gradient_stops: [
///     { $111 gradient_stop: Decimal(0.0..=1.0), $70 fill_color: Int(argb), [$72 fill_opacity: Decimal] }, ...
/// ] }` matching Amazon `libYJSDK` `GradientParserHandler` / `Gradient::getStops` and `libYJR`
/// `SkiaGradient`, which natively clips to `$459..$462 border_radius_*` alongside borders & `$496`.
pub fn native_gradient_to_ion(grad: &CssGradient, grad_sid: u32) -> Option<IonValue> {
    let (grad_type_sid, reverse) = native_kfx_gradient_type(grad)?;
    let n = grad.stops.len();
    let mut positions: Vec<Option<f64>> = grad
        .stops
        .iter()
        .map(|s| s.position_pct.map(|p| (p as f64 / 100.0).clamp(0.0, 1.0)))
        .collect();
    if positions[0].is_none() {
        positions[0] = Some(0.0);
    }
    if n > 1 && positions[n - 1].is_none() {
        positions[n - 1] = Some(1.0);
    }
    let mut i = 0usize;
    while i < n {
        if positions[i].is_some() {
            i += 1;
            continue;
        }
        let start_idx = i - 1;
        let start_pos = positions[start_idx].unwrap_or(0.0);
        let mut end_idx = i;
        while end_idx < n && positions[end_idx].is_none() {
            end_idx += 1;
        }
        let end_pos = positions.get(end_idx).and_then(|p| *p).unwrap_or(1.0);
        let span = (end_idx - start_idx) as f64;
        for (k, slot) in positions[start_idx + 1..end_idx].iter_mut().enumerate() {
            *slot = Some(start_pos + (end_pos - start_pos) * ((k + 1) as f64 / span));
        }
        i = end_idx + 1;
    }

    let mut resolved: Vec<(f64, u32)> = Vec::with_capacity(n);
    let mut prev_pos = 0.0f64;
    for (stop, pos_opt) in grad.stops.iter().zip(positions) {
        let pos = pos_opt.unwrap_or(prev_pos).max(prev_pos).clamp(0.0, 1.0);
        prev_pos = pos;
        resolved.push((pos, stop.color_argb));
    }
    if reverse {
        resolved.reverse();
        let mut prev = 0.0f64;
        for (pos, _) in &mut resolved {
            *pos = (1.0 - *pos).max(prev).clamp(0.0, 1.0);
            prev = *pos;
        }
    }

    let stops_ion: Vec<IonValue> = resolved
        .into_iter()
        .map(|(pos, argb)| {
            let alpha = (argb >> 24) & 0xFF;
            let opaque_argb = argb | 0xFF00_0000;
            let mut st = vec![
                (111, IonValue::dec_from_f64((pos * 1000.0).round() / 1000.0)),
                (70, IonValue::Int(opaque_argb as i128)),
            ];
            if alpha < 0xFF {
                let op = ((alpha as f64 / 255.0) * 1000.0).round() / 1000.0;
                st.push((72, IonValue::dec_from_f64(op)));
            }
            IonValue::Struct(st)
        })
        .collect();

    Some(IonValue::Struct(vec![
        (177, IonValue::Symbol(grad_sid)),
        (109, IonValue::Symbol(grad_type_sid)),
        (110, IonValue::List(stops_ion)),
    ]))
}

#[allow(dead_code)]
pub fn gradient_to_ion(grad: &CssGradient) -> IonValue {
    let mut fields = vec![(
        109,
        IonValue::Symbol(if grad.is_conic || grad.kind == GradientKind::Conic {
            819
        } else {
            820
        }), // conic vs linear
    )];
    if let Some(deg) = grad.angle_deg {
        fields.push((
            805,
            IonValue::Struct(vec![
                (307, IonValue::dec_int(deg as i128)),
                (306, IonValue::Symbol(815)), // deg
            ]),
        ));
    }
    if let Some(dir) = grad.direction_sid {
        fields.push((806, IonValue::Symbol(dir)));
    }
    let stops_ion: Vec<IonValue> = grad
        .stops
        .iter()
        .enumerate()
        .map(|(i, st)| {
            let pct = st.position_pct.unwrap_or_else(|| {
                if grad.stops.len() <= 1 {
                    0
                } else {
                    ((i * 100) / (grad.stops.len() - 1)) as u8
                }
            });
            IonValue::Struct(vec![
                (498, IonValue::Int(st.color_argb as i128)),
                (
                    183,
                    IonValue::Struct(vec![
                        (307, IonValue::dec_int(pct as i128)),
                        (306, IonValue::Symbol(314)), // percent
                    ]),
                ),
            ])
        })
        .collect();
    fields.push((110, IonValue::List(stops_ion)));
    IonValue::Struct(fields)
}

// ============================================================================
// 5. Illustrated Layout ("Kindle in Motion"-style, $660 yj.illustrated_layout)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IllustratedTrigger {
    pub anchor_eid: i64,
    pub res_name: String,
    pub width: u32,
    pub height: u32,
}

/// Build a top-level `$157` style for an Amazon Illustrated Layout full-bleed `$141` page template
/// (verified against Amazon `com.amazon.adapter.common.b.a.j` + `PageBleedTransformer`):
/// - `$479 background_image: res_sid` with centered `cover` sizing (`$480: 50%`, `$481: 50%`,
///   `$482: 100%`, `$483: 100%`, `$484: $487 no_repeat`)
/// - `$639..$642` (`yj.user_margin_*_percentage`) set to bare `Decimal(-100)` so the backdrop
///   bleeds edge-to-edge into all 4 user margins on every page (including continuation & final pages).
pub fn build_illustrated_template_style(style_sid: u32, res_sid: u32) -> IonValue {
    let pct = |v: i128| {
        IonValue::Struct(vec![
            (307, IonValue::dec_int(v)),
            (306, IonValue::Symbol(314)), // percent
        ])
    };
    IonValue::Struct(vec![
        (173, IonValue::Symbol(style_sid)),
        (479, IonValue::Symbol(res_sid)),
        (480, pct(50)),
        (481, pct(50)),
        (482, pct(100)),
        (483, pct(100)),
        (484, IonValue::Symbol(487)), // no_repeat
        (639, IonValue::dec_int(-100)),
        (640, IonValue::dec_int(-100)),
        (641, IonValue::dec_int(-100)),
        (642, IonValue::dec_int(-100)),
    ])
}

/// Build a top-level `$157` style (`s_il_body`) for the inner `$269` storyline container inside
/// an Amazon Illustrated Layout full-bleed `$141` page template (matching `com.amazon.adapter.common.b.a.k.a()`):
/// - `$639..$642` (`yj.user_margin_*_percentage`) set to bare `Decimal(100)` inside a proper `$157`
///   style entity so Kindle KRF4 restores all 4 reader user margins on EVERY page.
/// - `$52 padding_top: 3%` adds clean breathing room below decorative full-bleed backdrop top
///   banners so continuation-page lists and figures never collide with the header band.
pub fn build_illustrated_body_style(style_sid: u32) -> IonValue {
    let pct = |v: i128| {
        IonValue::Struct(vec![
            (307, IonValue::dec_int(v)),
            (306, IonValue::Symbol(314)), // percent
        ])
    };
    IonValue::Struct(vec![
        (173, IonValue::Symbol(style_sid)),
        (52, pct(3)),
        (639, IonValue::dec_int(100)),
        (640, IonValue::dec_int(100)),
        (641, IonValue::dec_int(100)),
        (642, IonValue::dec_int(100)),
    ])
}

/// Build an Amazon `$298` (`<`) range condition S-Exp for `$171`: `($298 $183 ($266 anchor_sid))`
/// (verified from `com.amazon.adapter.common.b.a.j` `LESS_THAN` and `kfxlib/yj_position_location.py:422`).
pub fn build_illustrated_range_condition(anchor_sid: u32) -> IonValue {
    IonValue::SExp(vec![
        IonValue::Symbol(298),
        IonValue::Symbol(183),
        IonValue::SExp(vec![IonValue::Symbol(266), IonValue::Symbol(anchor_sid)]),
    ])
}

/// Build an authentic Amazon Illustrated Layout full-bleed `$141` page template
/// (`com.amazon.adapter.common.b.a.k.b()` + `b.a.j`):
/// - Outer `$270` container (`$156: $324 fixed`, `$56 width: 100%`, `$57 height: 100%`,
///   `$157: style_sid`, `$645 yj.max_crop: {0%, 0%, 100%, 100%}`) so even short/partial pages
///   span 100% of screen height edge-to-edge and keep Kindle's progress footer pinned to the bottom.
/// - Child `$269` storyline container (`$176: story_sid`, `$157: body_style_sid` with
///   `$639..$642 = Decimal(100)` + `$52 padding_top: 3%`).
pub fn build_illustrated_full_bleed_template(
    outer_eid: i64,
    inner_eid: i64,
    style_sid: u32,
    body_style_sid: u32,
    story_sid: u32,
    condition: Option<IonValue>,
) -> IonValue {
    let pct = |v: i128| {
        IonValue::Struct(vec![
            (307, IonValue::dec_int(v)),
            (306, IonValue::Symbol(314)),
        ])
    };
    let mut fields = vec![(155, IonValue::Int(outer_eid as i128))];
    if let Some(cond) = condition {
        fields.push((171, cond));
    }
    fields.push((56, pct(100))); // width: 100%
    fields.push((57, pct(100))); // height: 100%
    fields.push((156, IonValue::Symbol(324))); // layout: fixed
    fields.push((157, IonValue::Symbol(style_sid)));
    fields.push((159, IonValue::Symbol(270))); // container
    fields.push((
        645,
        IonValue::Struct(vec![
            (58, pct(0)),
            (59, pct(0)),
            (60, pct(100)),
            (61, pct(100)),
        ]),
    ));
    fields.push((
        146,
        IonValue::List(vec![IonValue::Struct(vec![
            (155, IonValue::Int(inner_eid as i128)),
            (157, IonValue::Symbol(body_style_sid)),
            (159, IonValue::Symbol(269)), // storyline text
            (176, IonValue::Symbol(story_sid)),
        ])]),
    ));
    IonValue::Struct(fields)
}

/// Build a plain reflowable `$269` storyline page template (with optional `$171` range condition
/// when an illustrated backdrop starts mid-chapter).
pub fn build_plain_storyline_template(
    tpl_eid: i64,
    story_sid: u32,
    condition: Option<IonValue>,
) -> IonValue {
    let mut fields = vec![(155, IonValue::Int(tpl_eid as i128))];
    if let Some(cond) = condition {
        fields.push((171, cond));
    }
    fields.push((176, IonValue::Symbol(story_sid)));
    fields.push((159, IonValue::Symbol(269)));
    IonValue::Struct(fields)
}

pub fn illustrated_layout_feature_entry() -> IonValue {
    IonValue::Struct(vec![
        (586, IonValue::String("com.amazon.yjconversion".into())),
        (492, IonValue::String("yj.illustrated_layout".into())),
        (
            589,
            IonValue::Struct(vec![(
                SID_VERSION,
                IonValue::Struct(vec![(587, IonValue::Int(1)), (588, IonValue::Int(0))]),
            )]),
        ),
    ])
}

pub fn conditional_structure_feature_entry() -> IonValue {
    IonValue::Struct(vec![
        (586, IonValue::String("com.amazon.yjconversion".into())),
        (492, IonValue::String("yj.conditional_structure".into())),
        (
            589,
            IonValue::Struct(vec![(
                SID_VERSION,
                IonValue::Struct(vec![(587, IonValue::Int(1)), (588, IonValue::Int(0))]),
            )]),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_rich_list_styles_and_table_metrics() {
        assert_eq!(
            list_style_kfx_symbol(parse_css_list_style_type("upper-roman").unwrap()),
            345
        );
        assert_eq!(
            list_style_kfx_symbol(parse_css_list_style_type("hiragana").unwrap()),
            739
        );
        assert_eq!(
            list_style_kfx_symbol(parse_css_list_style_type("decimal-leading-zero").unwrap()),
            796
        );
        assert_eq!(parse_css_list_style_position("inside"), Some(552));

        let m = TableMetrics {
            row_count: 15,
            col_count: 5,
            cell_count: 75,
            char_count: 920,
        };
        assert!(m.is_large_table());
        let ion = m.to_ion();
        assert_eq!(ion.field(822).and_then(IonValue::as_i64), Some(15));
        assert_eq!(ion.field(823).and_then(IonValue::as_i64), Some(5));
        assert_eq!(ion.field(824).and_then(IonValue::as_i64), Some(75));
        assert_eq!(ion.field(825).and_then(IonValue::as_i64), Some(920));
    }

    #[test]
    fn parses_linear_conic_and_radial_gradients_and_rasterizes_jpegs() {
        let g = parse_css_gradient("linear-gradient(to bottom right, #eef0ff 0%, #335599 100%)")
            .expect("parsed linear gradient");
        assert_eq!(g.kind, GradientKind::Linear);
        assert!(!g.is_conic);
        assert_eq!(g.direction_sid, Some(813));
        assert_eq!(g.stops.len(), 2);
        let ion = gradient_to_ion(&g);
        assert_eq!(ion.field(109).and_then(IonValue::as_symbol), Some(820));
        assert!(ion.field(159).is_none());
        assert!(ion.field(146).is_none());
        assert_eq!(ion.field(806).and_then(IonValue::as_symbol), Some(813));
        let stops = ion.field(110).and_then(IonValue::as_list).unwrap();
        assert_eq!(stops.len(), 2);
        assert_eq!(
            stops[0].field(498).and_then(IonValue::as_i64),
            Some(0xFFEE_F0FF)
        );
        assert!(stops[0].field(70).is_none());
        assert_eq!(
            stops[1].field(498).and_then(IonValue::as_i64),
            Some(0xFF33_5599)
        );
        assert!(stops[1].field(70).is_none());

        let conic = parse_css_gradient("conic-gradient(45deg, #112233 0%, #abcdef 100%)")
            .expect("parsed conic gradient");
        assert_eq!(conic.kind, GradientKind::Conic);
        assert!(conic.is_conic);
        let conic_ion = gradient_to_ion(&conic);
        assert_eq!(
            conic_ion.field(109).and_then(IonValue::as_symbol),
            Some(819)
        );
        assert_eq!(
            conic_ion
                .field(805)
                .and_then(|a| a.field(306))
                .and_then(IonValue::as_symbol),
            Some(815)
        );

        let radial = parse_css_gradient("radial-gradient(circle, #fde047 0%, #ea580c 100%)")
            .expect("parsed radial gradient");
        assert_eq!(radial.kind, GradientKind::Radial);
        assert!(!radial.is_conic);
        assert_eq!(radial.stops.len(), 2);
        assert_eq!(radial.stops[0].color_argb, 0xFFFD_E047);
        assert_eq!(radial.stops[1].color_argb, 0xFFEA_580C);

        let linear3 =
            parse_css_gradient("linear-gradient(135deg, #1e3a8a 0%, #7c3aed 50%, #ec4899 100%)")
                .expect("parsed 3-stop linear gradient");
        assert_eq!(gradient_fallback_argb(&linear3), 0xFF7C_3AED);

        for grad in [&linear3, &g, &conic, &radial] {
            let jpg = rasterize_gradient_jpeg(grad, 256, 128).expect("rasterized JPEG");
            assert!(jpg.starts_with(&[0xFF, 0xD8]), "expected JPEG SOI");
            assert!(jpg.ends_with(&[0xFF, 0xD9]), "expected JPEG EOI");
            let dec = image::load_from_memory(&jpg)
                .expect("valid JPEG decode")
                .to_rgb8();
            assert_eq!(dec.dimensions(), (256, 128));
        }

        // Verify linear 135deg direction: top-left is close to #1e3a8a (blue), bottom-right to #ec4899 (pink)
        let lin_img = image::load_from_memory(&rasterize_gradient_jpeg(&linear3, 64, 64).unwrap())
            .unwrap()
            .to_rgb8();
        let tl = lin_img.get_pixel(1, 1).0;
        let br = lin_img.get_pixel(62, 62).0;
        assert!(tl[2] > tl[0], "top-left should be blue-dominant: {tl:?}");
        assert!(
            br[0] > br[1],
            "bottom-right should be pink-dominant: {br:?}"
        );

        // Verify radial gradient: center is yellow (#fde047), corner is orange (#ea580c)
        let rad_img = image::load_from_memory(&rasterize_gradient_jpeg(&radial, 64, 64).unwrap())
            .unwrap()
            .to_rgb8();
        let center = rad_img.get_pixel(32, 32).0;
        let corner = rad_img.get_pixel(0, 0).0;
        assert!(
            center[1] > corner[1] + 80,
            "radial center {center:?} should be much brighter yellow than corner {corner:?}"
        );

        // Verify native KFX `$263 gradient` mapping & Ion schema:
        assert_eq!(native_kfx_gradient_type(&g), Some((322, false)));
        assert_eq!(native_kfx_gradient_type(&linear3), Some((322, false)));
        assert_eq!(native_kfx_gradient_type(&radial), Some((327, false)));
        assert_eq!(native_kfx_gradient_type(&conic), None);
        let v_down = parse_css_gradient("linear-gradient(180deg, #111111, #eeeeee)").unwrap();
        assert_eq!(native_kfx_gradient_type(&v_down), Some((323, false)));
        let v_up = parse_css_gradient("linear-gradient(to top, #111111, #eeeeee)").unwrap();
        assert_eq!(native_kfx_gradient_type(&v_up), Some((323, true)));
        let h_left =
            parse_css_gradient("linear-gradient(270deg, #ff0000 20%, #0000ff 80%)").unwrap();
        assert_eq!(native_kfx_gradient_type(&h_left), Some((322, true)));
        let h_left_ion = native_gradient_to_ion(&h_left, 900).unwrap();
        assert_eq!(
            h_left_ion.field(177).and_then(IonValue::as_symbol),
            Some(900)
        );
        assert_eq!(
            h_left_ion.field(109).and_then(IonValue::as_symbol),
            Some(322)
        );
        let rev_stops = h_left_ion.field(110).and_then(IonValue::as_list).unwrap();
        assert_eq!(rev_stops.len(), 2);
        assert_eq!(
            rev_stops[0].field(70).and_then(IonValue::as_i64),
            Some(0xFF00_00FF)
        );
        assert_eq!(
            rev_stops[1].field(70).and_then(IonValue::as_i64),
            Some(0xFFFF_0000)
        );
        let alpha_g =
            parse_css_gradient("linear-gradient(to right, rgba(37, 99, 235, 0.5), #ffffff)")
                .unwrap();
        let alpha_ion = native_gradient_to_ion(&alpha_g, 901).unwrap();
        let alpha_stops = alpha_ion.field(110).and_then(IonValue::as_list).unwrap();
        assert!(alpha_stops[0].field(72).is_some());
        assert!(alpha_stops[1].field(72).is_none());

        let mut tf = TextFlowExtras::default();
        parse_text_flow_css("text-decoration", "overline", &mut tf);
        parse_text_flow_css("white-space", "nowrap", &mut tf);
        parse_text_flow_css("word-break", "break-all", &mut tf);
        parse_text_flow_css("text-overflow", "ellipsis", &mut tf);
        parse_text_flow_css("line-break", "strict", &mut tf);
        let mut fields = Vec::new();
        append_text_flow_ion(&tf, &mut fields);
        assert!(fields.iter().any(|(k, _)| *k == 554));
        assert!(fields.iter().any(|(k, _)| *k == 45));
        assert!(
            fields.iter().all(|(k, _)| *k != 716 && *k != 715),
            "invalid symbols $715/$716 must never be emitted"
        );
        assert!(fields.iter().any(|(k, _)| *k == 569));
        assert!(fields.iter().any(|(k, _)| *k == 566));
        assert!(fields.iter().any(|(k, _)| *k == 780));

        // white-space: pre must NOT set white_space_nowrap
        let mut pre_tf = TextFlowExtras::default();
        parse_text_flow_css("white-space", "pre", &mut pre_tf);
        assert!(!pre_tf.white_space_nowrap);
    }

    #[test]
    fn builds_illustrated_layout_full_bleed_templates_and_conditions() {
        let style = build_illustrated_template_style(800, 920);
        assert_eq!(style.field(173).and_then(IonValue::as_symbol), Some(800));
        assert_eq!(style.field(479).and_then(IonValue::as_symbol), Some(920));
        assert_eq!(style.field(484).and_then(IonValue::as_symbol), Some(487));
        for margin_sid in [639u32, 640, 641, 642] {
            assert_eq!(
                style.field(margin_sid),
                Some(&IonValue::dec_int(-100)),
                "outer illustrated style must bleed -100% on ${margin_sid}"
            );
        }

        let body_style = build_illustrated_body_style(801);
        assert_eq!(
            body_style.field(173).and_then(IonValue::as_symbol),
            Some(801)
        );
        assert!(body_style.field(52).is_some());
        for margin_sid in [639u32, 640, 641, 642] {
            assert_eq!(
                body_style.field(margin_sid),
                Some(&IonValue::dec_int(100)),
                "inner illustrated body style must restore +100% margin on ${margin_sid}"
            );
        }

        let cond = build_illustrated_range_condition(910);
        assert!(matches!(cond, IonValue::SExp(ref v) if v.len() == 3));
        let tpl = build_illustrated_full_bleed_template(1001, 1002, 800, 801, 900, Some(cond));
        assert!(tpl.field(171).is_some());
        assert_eq!(tpl.field(155).and_then(IonValue::as_i64), Some(1001));
        assert!(tpl.field(56).is_some());
        assert!(tpl.field(57).is_some());
        assert_eq!(tpl.field(156).and_then(IonValue::as_symbol), Some(324));
        assert_eq!(tpl.field(157).and_then(IonValue::as_symbol), Some(800));
        assert_eq!(tpl.field(159).and_then(IonValue::as_symbol), Some(270));
        assert!(tpl.field(645).is_some());
        let children = tpl.field(146).and_then(IonValue::as_list).unwrap();
        assert_eq!(children.len(), 1);
        assert_eq!(
            children[0].field(155).and_then(IonValue::as_i64),
            Some(1002)
        );
        assert_eq!(
            children[0].field(157).and_then(IonValue::as_symbol),
            Some(801)
        );
        assert_eq!(
            children[0].field(159).and_then(IonValue::as_symbol),
            Some(269)
        );
        assert_eq!(
            children[0].field(176).and_then(IonValue::as_symbol),
            Some(900)
        );
        for margin_sid in [639u32, 640, 641, 642] {
            assert!(
                children[0].field(margin_sid).is_none(),
                "user margins must live on $157 body_style, not inline on $269"
            );
        }

        let plain = build_plain_storyline_template(1000, 900, None);
        assert!(plain.field(171).is_none());
        assert_eq!(plain.field(155).and_then(IonValue::as_i64), Some(1000));
        assert_eq!(plain.field(176).and_then(IonValue::as_symbol), Some(900));
        assert_eq!(plain.field(159).and_then(IonValue::as_symbol), Some(269));

        let cond_feat = conditional_structure_feature_entry();
        assert_eq!(
            cond_feat.field(492).and_then(IonValue::as_str),
            Some("yj.conditional_structure")
        );
    }
}
