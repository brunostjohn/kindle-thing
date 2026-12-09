use super::{
    KvgDrawing, KvgPath, KvgShape, MAX_KVG_TREE_DEPTH, PathBundleBuilder,
    svg_color::{
        IDENTITY, mul_matrix, parse_svg_color, parse_svg_points, parse_svg_transform,
        parse_up_to_6_numbers,
    },
    svg_gradient::{SvgGradient, collect_svg_gradients, parse_svg_url_paint},
    svg_gradient_emit::emit_gradient_fill_shapes,
    svg_path::{build_ellipse_path, build_rect_path, parse_svg_path_d},
    svg_poly::{build_ellipse_polygon, build_rounded_rect_polygon, flatten_kvg_path_to_polygons},
};
use kt_core::dom_util::dom_text;
use markup5ever_rcdom::{Handle, NodeData};
use rustc_hash::FxHashMap;

#[derive(Clone)]
pub(super) struct SvgPaintState {
    pub(super) transform: [f64; 6],
    pub(super) fill: Option<u32>,
    pub(super) fill_gradient: Option<String>,
    pub(super) fill_opacity: f64,
    pub(super) fill_evenodd: bool,
    pub(super) stroke: Option<u32>,
    pub(super) stroke_width: f64,
    pub(super) opacity: f64,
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

pub(super) fn parse_svg_len(val: &str) -> Option<f64> {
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
            dom_text(node, alt_text);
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
pub fn compile_svg_xml(svg_xml: &str, bundle: &mut PathBundleBuilder) -> Option<KvgDrawing> {
    use kt_core::dom_util::{dom_tag, parse_html_dom};
    let dom = parse_html_dom(svg_xml);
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
