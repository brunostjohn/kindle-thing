use super::{
    math_chars::{
        GlyphKey, MATH_AXIS, MATH_NESTED_FRAC_SCALE, MATH_ROOT_INDEX_SCALE, MATH_SCRIPT_SCALE,
        MAX_MATH_SHAPES, MathBox, MathLayoutCtx, MathVariant, PlacedItem, is_invisible_math_char,
        normalize_math_char, quantize_half,
    },
    math_compile::layout_math_node,
    math_glyphs_stretch::{RADICAL_SURD_W, RADICAL_TOP_CLEAR},
    math_layout_row::{
        build_tall_delim_box, collect_element_children, is_stretchy_delim_char,
        layout_horizontal_children, layout_text_run, pad_box_horizontal,
    },
    svg_compile::parse_svg_len,
};
use kt_core::dom_util::{dom_attr, dom_text};
use markup5ever_rcdom::{Handle, NodeData};

pub(super) fn layout_mfrac(
    children: &[Handle],
    node: &Handle,
    ctx: MathLayoutCtx,
    depth: usize,
) -> MathBox {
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

    let show_bar = dom_attr(node, "linethickness")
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

pub(super) fn layout_scripts(base: MathBox, sub: Option<MathBox>, sup: Option<MathBox>) -> MathBox {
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

pub(super) fn layout_radical(rad: MathBox, index: Option<MathBox>) -> MathBox {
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

pub(super) fn wide_accent_char(node: &Handle) -> Option<char> {
    let NodeData::Element { name, .. } = &node.data else {
        return None;
    };
    if !name.local.as_ref().eq_ignore_ascii_case("mo") {
        return None;
    }
    let mut raw = String::new();
    dom_text(node, &mut raw);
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

pub(super) fn layout_over_under(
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

pub(super) fn layout_mfenced(
    node: &Handle,
    children: &[Handle],
    ctx: MathLayoutCtx,
    depth: usize,
) -> MathBox {
    let open = dom_attr(node, "open").unwrap_or_else(|| "(".to_owned());
    let close = dom_attr(node, "close").unwrap_or_else(|| ")".to_owned());
    let seps_raw = dom_attr(node, "separators").unwrap_or_else(|| ",".to_owned());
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

pub(super) fn layout_mtable(children: &[Handle], ctx: MathLayoutCtx, depth: usize) -> MathBox {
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

pub(super) fn parse_mspace_width(node: &Handle) -> f64 {
    let Some(raw) = dom_attr(node, "width") else {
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
