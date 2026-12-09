use kt_core::text::contains_ascii_ignore_case;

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
    if !contains_ascii_ignore_case(trimmed, "gradient(") {
        return None;
    }

    let candidates = [
        (
            crate::epub_rich::find_ascii_ignore_case(tb, b"linear-gradient("),
            "linear-gradient(".len(),
            GradientKind::Linear,
        ),
        (
            crate::epub_rich::find_ascii_ignore_case(tb, b"conic-gradient("),
            "conic-gradient(".len(),
            GradientKind::Conic,
        ),
        (
            crate::epub_rich::find_ascii_ignore_case(tb, b"radial-gradient("),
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
        if let Some(c) = kt_kvg::parse_svg_color(arg).flatten() {
            color_opt = Some(c);
        } else {
            // Split last whitespace token if it is a percentage or conic angle
            let parts: Vec<&str> = arg.rsplitn(2, char::is_whitespace).collect();
            if parts.len() == 2 {
                if let Some(pct_s) = parts[0].strip_suffix('%')
                    && let Ok(pct) = pct_s.parse::<f64>()
                {
                    pos_opt = Some(pct.clamp(0.0, 100.0).round() as u8);
                    color_opt = kt_kvg::parse_svg_color(parts[1]).flatten();
                } else if kind == GradientKind::Conic
                    && let Some(deg) = parse_css_angle_deg(parts[0])
                {
                    pos_opt = Some(((deg / 360.0) * 100.0).clamp(0.0, 100.0).round() as u8);
                    color_opt = kt_kvg::parse_svg_color(parts[1]).flatten();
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
    kt_media::images::encode_opaque_jpeg_rgb(&rgb, 90).ok()
}
