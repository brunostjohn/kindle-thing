use super::{
    MAX_KVG_TREE_DEPTH,
    svg_color::{parse_svg_color, parse_svg_transform},
    svg_compile::parse_svg_len,
};
use markup5ever_rcdom::{Handle, NodeData};
use rustc_hash::FxHashMap;

// ============================================================================
// SVG Gradient Parser & Vector Strip/Ring Decomposer (<linearGradient>/<radialGradient>)
// ============================================================================

#[derive(Clone, Copy, Debug)]
pub(super) struct GradCoord {
    pub(super) value: f64,
    pub(super) is_percent: bool,
}

impl GradCoord {
    pub(super) fn resolve_bbox(self) -> f64 {
        if self.is_percent {
            self.value / 100.0
        } else {
            self.value
        }
    }

    pub(super) fn resolve_user(self, origin: f64, extent: f64) -> f64 {
        if self.is_percent {
            origin + (self.value / 100.0) * extent
        } else {
            self.value
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct GradientStop {
    pub(super) offset: f64,
    pub(super) color: u32, // 0xAARRGGBB (stop-opacity folded into AA)
}

#[derive(Clone, Debug)]
pub(super) enum SvgGradientKind {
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
pub(super) struct SvgGradient {
    pub(super) kind: SvgGradientKind,
    pub(super) user_space: Option<bool>,
    pub(super) gradient_transform: Option<[f64; 6]>,
    pub(super) stops: Vec<GradientStop>,
    pub(super) href: Option<String>,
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

pub(super) fn parse_svg_url_paint(raw: &str) -> Option<(String, Option<Option<u32>>)> {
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

pub(super) fn collect_svg_gradients(svg_node: &Handle) -> FxHashMap<String, SvgGradient> {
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

pub(super) fn sample_gradient_stops(stops: &[GradientStop], t_in: f64) -> u32 {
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

pub(super) fn apply_matrix_pt(m: [f64; 6], x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}
