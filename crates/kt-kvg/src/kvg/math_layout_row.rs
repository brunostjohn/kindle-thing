use super::{
    math_chars::{
        GlyphKey, GlyphMetrics, MATH_SCRIPT_SCALE, MAX_MATH_SHAPES, MathBox, MathLayoutCtx,
        MathVariant, PlacedItem, ScriptPosition, is_invisible_math_char,
        is_italicizable_math_ident, is_space_math_char, normalize_math_char, quantize_half,
    },
    math_compile::layout_math_node,
    math_glyphs_stretch::tall_delim_width,
    math_metrics::glyph_metrics,
};
use kt_core::dom_util::{dom_attr, dom_attr_eq_ignore_case, dom_text};
use markup5ever_rcdom::{Handle, NodeData};

pub(super) fn parse_mathvariant(node: &Handle, inherited: MathVariant) -> MathVariant {
    let Some(val) = dom_attr(node, "mathvariant") else {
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

pub(super) fn collect_element_children(node: &Handle) -> Vec<Handle> {
    node.children
        .borrow()
        .iter()
        .filter(|ch| matches!(ch.data, NodeData::Element { .. }))
        .cloned()
        .collect()
}

pub(super) fn layout_text_run(text: &str, default_italic: bool, variant: MathVariant) -> MathBox {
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
            crate::kvg_math_font::lookup_math_glyph(ch, want_italic)
        {
            let sc = crate::kvg_math_font::STIX_TO_KVG;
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
pub(super) enum OpClass {
    None,
    Relational,
    Binary,
    Punctuation,
    OpenDelim(char),
    CloseDelim(char),
    PipeDelim(char),
    OtherOp,
}

pub(super) fn classify_operator(text: &str) -> OpClass {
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

pub(super) fn is_stretchy_delim_char(ch: char) -> bool {
    matches!(
        ch,
        '(' | ')' | '[' | ']' | '{' | '}' | '|' | '‖' | '⟨' | '⟩' | '⌈' | '⌉' | '⌊' | '⌋'
    )
}

pub(super) fn build_tall_delim_box(ch: char, ascent: f64, descent: f64) -> MathBox {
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

pub(super) fn pad_box_horizontal(inner: MathBox, left: f64, right: f64) -> MathBox {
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
    dom_text(node, &mut raw);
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
    dom_text(node, &mut raw);
    raw.trim()
        .chars()
        .filter(|c| !c.is_whitespace() && !is_invisible_math_char(*c))
        .count()
        >= 2
}

pub(super) fn layout_horizontal_children(
    children: &[Handle],
    ctx: MathLayoutCtx,
    depth: usize,
) -> MathBox {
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
