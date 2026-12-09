use super::css_sheet::elem_attr;
use super::inline_math::{
    MAX_INLINE_MATH_DEPTH, MathInlineBuilder, MathInlinePrev, collect_inline_math_2d_fallback,
    math_elem_children, math_is_degree_script, math_trimmed_plain_text,
};
use markup5ever_rcdom::{Handle, NodeData};

pub(super) fn collect_inline_math_runs(
    node: &Handle,
    baseline: u8,
    variant_italic: Option<bool>,
    force_fallback: bool,
    depth: usize,
    out: &mut MathInlineBuilder,
) {
    if depth >= MAX_INLINE_MATH_DEPTH {
        return;
    }
    let NodeData::Element { name, .. } = &node.data else {
        if let NodeData::Text { contents } = &node.data {
            let s = contents.borrow();
            let t = s.trim();
            if !t.is_empty() {
                out.flush_pending_space(baseline);
                out.push_raw(t, variant_italic.unwrap_or(false), baseline);
                out.prev = MathInlinePrev::Atom;
            }
        }
        return;
    };
    let tag = name.local.as_ref();

    if tag.eq_ignore_ascii_case("annotation")
        || tag.eq_ignore_ascii_case("annotation-xml")
        || tag.eq_ignore_ascii_case("mphantom")
    {
        return;
    }
    if tag.eq_ignore_ascii_case("mspace") {
        out.push_space(baseline);
        out.prev = MathInlinePrev::Operator;
        return;
    }
    if tag.eq_ignore_ascii_case("semantics") {
        for ch in math_elem_children(node) {
            if let NodeData::Element { name: cn, .. } = &ch.data {
                let ct = cn.local.as_ref();
                if !ct.eq_ignore_ascii_case("annotation")
                    && !ct.eq_ignore_ascii_case("annotation-xml")
                {
                    collect_inline_math_runs(
                        &ch,
                        baseline,
                        variant_italic,
                        force_fallback,
                        depth + 1,
                        out,
                    );
                    break;
                }
            }
        }
        return;
    }
    if tag.eq_ignore_ascii_case("mstyle") {
        let next_var = elem_attr(node, "mathvariant")
            .and_then(|v| {
                if v.eq_ignore_ascii_case("normal") || v.eq_ignore_ascii_case("bold") {
                    Some(false)
                } else if v.eq_ignore_ascii_case("italic") || v.eq_ignore_ascii_case("bold-italic")
                {
                    Some(true)
                } else {
                    None
                }
            })
            .or(variant_italic);
        for ch in math_elem_children(node) {
            collect_inline_math_runs(&ch, baseline, next_var, force_fallback, depth + 1, out);
        }
        return;
    }
    if tag.eq_ignore_ascii_case("mi") {
        let trimmed = math_trimmed_plain_text(node);
        if trimmed.is_empty() {
            return;
        }
        let mut vis_chars = trimmed
            .chars()
            .filter(|c| !c.is_whitespace() && !matches!(*c, '\u{2061}'..='\u{2064}'));
        let Some(first_ch) = vis_chars.next() else {
            return;
        };
        let is_multi_char = vis_chars.next().is_some();
        let own_var = elem_attr(node, "mathvariant").and_then(|v| {
            if v.eq_ignore_ascii_case("normal") || v.eq_ignore_ascii_case("bold") {
                Some(false)
            } else if v.eq_ignore_ascii_case("italic") || v.eq_ignore_ascii_case("bold-italic") {
                Some(true)
            } else {
                None
            }
        });
        if is_multi_char {
            if baseline == 0
                && matches!(
                    out.prev,
                    MathInlinePrev::Atom
                        | MathInlinePrev::FunctionName
                        | MathInlinePrev::SpaceAfter
                )
            {
                out.push_space(0);
            }
            let italic = own_var.or(variant_italic).unwrap_or(false);
            out.push_raw(&trimmed, italic, baseline);
            out.prev = MathInlinePrev::FunctionName;
        } else {
            if baseline == 0
                && matches!(
                    out.prev,
                    MathInlinePrev::FunctionName | MathInlinePrev::SpaceAfter
                )
            {
                out.push_space(0);
            }
            let italic = own_var
                .or(variant_italic)
                .unwrap_or(first_ch.is_alphabetic());
            out.push_raw(&trimmed, italic, baseline);
            out.prev = MathInlinePrev::Atom;
        }
        return;
    }
    if tag.eq_ignore_ascii_case("mn") {
        let trimmed = math_trimmed_plain_text(node);
        if trimmed.is_empty() {
            return;
        }
        if baseline == 0
            && matches!(
                out.prev,
                MathInlinePrev::FunctionName | MathInlinePrev::SpaceAfter
            )
        {
            out.push_space(0);
        }
        out.push_raw(&trimmed, false, baseline);
        out.prev = MathInlinePrev::Atom;
        return;
    }
    if tag.eq_ignore_ascii_case("mtext") || tag.eq_ignore_ascii_case("ms") {
        let trimmed = math_trimmed_plain_text(node);
        if trimmed.is_empty() {
            return;
        }
        if baseline == 0
            && matches!(
                out.prev,
                MathInlinePrev::FunctionName | MathInlinePrev::SpaceAfter
            )
        {
            out.push_space(0);
        }
        out.push_raw(&trimmed, variant_italic.unwrap_or(false), baseline);
        out.prev = MathInlinePrev::Atom;
        return;
    }
    if tag.eq_ignore_ascii_case("mo") {
        emit_math_operator(node, baseline, out);
        return;
    }

    let children = math_elem_children(node);

    if tag.eq_ignore_ascii_case("msup") && children.len() >= 2 {
        collect_inline_math_runs(
            &children[0],
            baseline,
            variant_italic,
            force_fallback,
            depth + 1,
            out,
        );
        if math_is_degree_script(&children[1]) {
            out.push_raw("\u{00B0}", false, baseline);
        } else {
            out.prev = MathInlinePrev::None;
            collect_inline_math_runs(
                &children[1],
                1,
                variant_italic,
                force_fallback,
                depth + 1,
                out,
            );
        }
        out.prev = MathInlinePrev::Atom;
        return;
    }
    if tag.eq_ignore_ascii_case("msub") && children.len() >= 2 {
        collect_inline_math_runs(
            &children[0],
            baseline,
            variant_italic,
            force_fallback,
            depth + 1,
            out,
        );
        out.prev = MathInlinePrev::None;
        collect_inline_math_runs(
            &children[1],
            2,
            variant_italic,
            force_fallback,
            depth + 1,
            out,
        );
        out.prev = MathInlinePrev::Atom;
        return;
    }
    if tag.eq_ignore_ascii_case("msubsup") && children.len() >= 3 {
        collect_inline_math_runs(
            &children[0],
            baseline,
            variant_italic,
            force_fallback,
            depth + 1,
            out,
        );
        out.prev = MathInlinePrev::None;
        collect_inline_math_runs(
            &children[1],
            2,
            variant_italic,
            force_fallback,
            depth + 1,
            out,
        );
        out.prev = MathInlinePrev::None;
        collect_inline_math_runs(
            &children[2],
            1,
            variant_italic,
            force_fallback,
            depth + 1,
            out,
        );
        out.prev = MathInlinePrev::Atom;
        return;
    }
    if tag.eq_ignore_ascii_case("mfenced") {
        let open = elem_attr(node, "open").unwrap_or_else(|| "(".to_owned());
        let close = elem_attr(node, "close").unwrap_or_else(|| ")".to_owned());
        let seps = elem_attr(node, "separators").unwrap_or_else(|| ",".to_owned());
        let sep_ch = seps.trim().chars().next().unwrap_or(',');
        out.flush_pending_space(baseline);
        out.push_raw(&open, false, baseline);
        out.prev = MathInlinePrev::OpenDelim;
        for (idx, ch) in children.iter().enumerate() {
            if idx > 0 {
                out.push_raw(&sep_ch.to_string(), false, baseline);
                out.prev = if baseline == 0 {
                    MathInlinePrev::SpaceAfter
                } else {
                    MathInlinePrev::Operator
                };
            }
            collect_inline_math_runs(ch, baseline, variant_italic, force_fallback, depth + 1, out);
        }
        out.push_raw(&close, false, baseline);
        out.prev = MathInlinePrev::Atom;
        return;
    }

    if force_fallback
        && collect_inline_math_2d_fallback(tag, &children, baseline, variant_italic, depth, out)
    {
        return;
    }

    if !children.is_empty() {
        for ch in &children {
            collect_inline_math_runs(ch, baseline, variant_italic, force_fallback, depth + 1, out);
        }
    } else {
        let trimmed = math_trimmed_plain_text(node);
        if !trimmed.is_empty() {
            out.flush_pending_space(baseline);
            out.push_raw(&trimmed, variant_italic.unwrap_or(false), baseline);
            out.prev = MathInlinePrev::Atom;
        }
    }
}

fn emit_math_operator(node: &Handle, baseline: u8, out: &mut MathInlineBuilder) {
    let trimmed = math_trimmed_plain_text(node);
    if trimmed.is_empty() {
        return;
    }
    // Invisible function application / times operators
    if trimmed
        .chars()
        .all(|c| matches!(c, '\u{2061}' | '\u{2062}' | '\u{2063}' | '\u{2064}'))
    {
        return;
    }
    if matches!(
        trimmed.as_str(),
        "(" | "[" | "{" | "\u{27E8}" | "\u{230A}" | "\u{2308}"
    ) {
        out.flush_pending_space(baseline);
        out.push_raw(&trimmed, false, baseline);
        out.prev = MathInlinePrev::OpenDelim;
        return;
    }
    if matches!(
        trimmed.as_str(),
        ")" | "]"
            | "}"
            | "\u{27E9}"
            | "\u{230B}"
            | "\u{2309}"
            | "!"
            | "\u{00B0}"
            | "\u{2032}"
            | "'"
    ) {
        out.push_raw(&trimmed, false, baseline);
        out.prev = MathInlinePrev::Atom;
        return;
    }
    if matches!(trimmed.as_str(), "," | ";") {
        out.push_raw(&trimmed, false, baseline);
        out.prev = if baseline == 0 {
            MathInlinePrev::SpaceAfter
        } else {
            MathInlinePrev::Operator
        };
        return;
    }
    let is_relational = matches!(
        trimmed.as_str(),
        "=" | "<"
            | ">"
            | "\u{2264}"
            | "\u{2265}"
            | "\u{2260}"
            | "\u{2248}"
            | "\u{2261}"
            | "\u{223C}"
            | "\u{221D}"
            | "\u{2192}"
            | "\u{2190}"
            | "\u{21D2}"
            | "\u{21D4}"
            | "\u{2208}"
            | "\u{2209}"
            | "\u{2282}"
            | "\u{2286}"
            | "\u{22A5}"
            | "\u{2225}"
    );
    let is_binary = matches!(
        trimmed.as_str(),
        "+" | "-"
            | "\u{2212}"
            | "\u{00B1}"
            | "\u{2213}"
            | "\u{00D7}"
            | "\u{00B7}"
            | "\u{22C5}"
            | "\u{00F7}"
            | "\u{222A}"
            | "\u{2229}"
    );
    if is_relational {
        if baseline == 0 && !matches!(out.prev, MathInlinePrev::None | MathInlinePrev::OpenDelim) {
            out.push_space(0);
        }
        out.push_raw(&trimmed, false, baseline);
        out.prev = if baseline == 0 {
            MathInlinePrev::SpaceAfter
        } else {
            MathInlinePrev::Operator
        };
        return;
    }
    if is_binary {
        let is_unary_sign = matches!(
            trimmed.as_str(),
            "+" | "-" | "\u{2212}" | "\u{00B1}" | "\u{2213}"
        ) && matches!(
            out.prev,
            MathInlinePrev::None
                | MathInlinePrev::OpenDelim
                | MathInlinePrev::Operator
                | MathInlinePrev::SpaceAfter
        );
        if is_unary_sign {
            out.flush_pending_space(baseline);
            out.push_raw(&trimmed, false, baseline);
            out.prev = MathInlinePrev::Operator;
        } else {
            if baseline == 0
                && !matches!(out.prev, MathInlinePrev::None | MathInlinePrev::OpenDelim)
            {
                out.push_space(0);
            }
            out.push_raw(&trimmed, false, baseline);
            out.prev = if baseline == 0 {
                MathInlinePrev::SpaceAfter
            } else {
                MathInlinePrev::Operator
            };
        }
        return;
    }
    out.flush_pending_space(baseline);
    out.push_raw(&trimmed, false, baseline);
    out.prev = MathInlinePrev::Atom;
}
