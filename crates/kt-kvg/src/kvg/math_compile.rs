use super::{
    KvgDrawing, KvgShape, MAX_KVG_TREE_DEPTH, MathMlBlock, PathBundleBuilder,
    math_chars::{
        GlyphKey, MATH_BASE_STROKE, MATH_INK_COLOR, MATH_ITALIC_SKEW, MATH_MIN_STROKE,
        MATH_VIEW_PAD, MathBox, MathLayoutCtx, MathVariant, is_invisible_math_char,
    },
    math_layout_blocks::{
        layout_mfenced, layout_mfrac, layout_mtable, layout_over_under, layout_radical,
        layout_scripts, parse_mspace_width, wide_accent_char,
    },
    math_layout_row::{
        OpClass, classify_operator, collect_element_children, layout_horizontal_children,
        layout_text_run, pad_box_horizontal, parse_mathvariant,
    },
    math_readable::{mathml_to_readable_into, serialize_xml_subtree},
};
use kt_core::dom_util::{dom_attr_eq_ignore_case, dom_text};
use markup5ever_rcdom::{Handle, NodeData};

pub(super) fn layout_math_node(node: &Handle, ctx: MathLayoutCtx, depth: usize) -> MathBox {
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
        dom_text(node, &mut raw);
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
        dom_text(node, &mut raw);
        let variant = parse_mathvariant(node, MathVariant::Upright);
        return layout_text_run(raw.trim(), false, variant);
    }
    if tag.eq_ignore_ascii_case("mo") {
        let mut raw = String::new();
        dom_text(node, &mut raw);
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
        dom_text(node, &mut raw);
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
    dom_text(node, &mut raw);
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

pub fn compile_mathml_xml(math_xml: &str, bundle: &mut PathBundleBuilder) -> Option<MathMlBlock> {
    use kt_core::dom_util::{dom_tag, parse_html_dom};
    let dom = parse_html_dom(math_xml);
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
