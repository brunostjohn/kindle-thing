use super::css_sheet::{collect_plain_text, elem_attr};
use super::inline_math_walk::collect_inline_math_runs;
use markup5ever_rcdom::{Handle, NodeData};

#[derive(Clone, Debug)]
pub(super) struct InlineRun {
    pub(super) text: String,
    pub(super) italic: bool,
    pub(super) baseline: u8, // 0 = normal, 1 = super ($370), 2 = sub ($371)
    pub(super) font_size_milli: Option<i32>,
}

pub(super) const MAX_INLINE_MATH_DEPTH: usize = 64;

pub(super) fn mathml_has_2d_layout(node: &Handle) -> bool {
    fn walk(n: &Handle, depth: usize) -> bool {
        if depth >= MAX_INLINE_MATH_DEPTH {
            return false;
        }
        if let NodeData::Element { name, .. } = &n.data {
            let tag = name.local.as_ref();
            if tag.eq_ignore_ascii_case("annotation")
                || tag.eq_ignore_ascii_case("annotation-xml")
                || tag.eq_ignore_ascii_case("mphantom")
            {
                return false;
            }
            if tag.eq_ignore_ascii_case("mfrac")
                || tag.eq_ignore_ascii_case("msqrt")
                || tag.eq_ignore_ascii_case("mroot")
                || tag.eq_ignore_ascii_case("mtable")
                || tag.eq_ignore_ascii_case("munderover")
                || tag.eq_ignore_ascii_case("mover")
                || tag.eq_ignore_ascii_case("munder")
            {
                return true;
            }
        }
        for ch in n.children.borrow().iter() {
            if walk(ch, depth + 1) {
                return true;
            }
        }
        false
    }
    walk(node, 0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MathInlinePrev {
    None,
    OpenDelim,
    Operator,
    SpaceAfter,
    FunctionName,
    Atom,
}

pub(super) struct MathInlineBuilder {
    pub(super) runs: Vec<InlineRun>,
    pub(super) prev: MathInlinePrev,
}

impl MathInlineBuilder {
    pub(super) fn new() -> Self {
        Self {
            runs: Vec::new(),
            prev: MathInlinePrev::None,
        }
    }

    pub(super) fn push_raw(&mut self, text: &str, italic: bool, baseline: u8) {
        if text.is_empty() {
            return;
        }
        let font_size_milli = (baseline != 0).then_some(750);
        if let Some(last) = self.runs.last_mut()
            && last.italic == italic
            && last.baseline == baseline
            && last.font_size_milli == font_size_milli
        {
            last.text.push_str(text);
            return;
        }
        self.runs.push(InlineRun {
            text: text.to_owned(),
            italic,
            baseline,
            font_size_milli,
        });
    }

    pub(super) fn push_space(&mut self, baseline: u8) {
        if self.runs.is_empty() || self.runs.last().is_some_and(|r| r.text.ends_with(' ')) {
            return;
        }
        self.push_raw(" ", false, baseline);
    }

    pub(super) fn flush_pending_space(&mut self, baseline: u8) {
        if baseline == 0 && self.prev == MathInlinePrev::SpaceAfter {
            self.push_space(0);
        }
    }
}

pub(super) fn math_elem_children(node: &Handle) -> Vec<Handle> {
    node.children
        .borrow()
        .iter()
        .filter(|ch| matches!(ch.data, NodeData::Element { .. }))
        .cloned()
        .collect()
}

pub(super) fn math_trimmed_plain_text(node: &Handle) -> String {
    let mut raw = String::new();
    collect_plain_text(node, &mut raw);
    raw.trim().to_owned()
}

pub(super) fn math_is_degree_script(node: &Handle) -> bool {
    let t = math_trimmed_plain_text(node);
    matches!(t.as_str(), "\u{00B0}" | "\u{2218}")
}

fn math_is_compound_node(node: &Handle) -> bool {
    let children = math_elem_children(node);
    if children.len() > 1 {
        return true;
    }
    if children.len() == 1
        && let NodeData::Element { name, .. } = &node.data
        && name.local.as_ref().eq_ignore_ascii_case("mrow")
    {
        return math_is_compound_node(&children[0]);
    }
    false
}

/// Fallback rendering for 2D MathML inside table cells (`<td>`/`<th>`/`<caption>`) so cells are NEVER blank.
/// Returns `true` if handled.
pub(super) fn collect_inline_math_2d_fallback(
    tag: &str,
    children: &[Handle],
    baseline: u8,
    variant_italic: Option<bool>,
    depth: usize,
    out: &mut MathInlineBuilder,
) -> bool {
    if tag.eq_ignore_ascii_case("mfrac") && children.len() >= 2 {
        out.flush_pending_space(baseline);
        let num_compound = math_is_compound_node(&children[0]);
        let den_compound = math_is_compound_node(&children[1]);
        if num_compound {
            out.push_raw("(", false, baseline);
            out.prev = MathInlinePrev::OpenDelim;
        }
        collect_inline_math_runs(&children[0], baseline, variant_italic, true, depth + 1, out);
        if num_compound {
            out.push_raw(")", false, baseline);
        }
        out.push_raw("/", false, baseline);
        out.prev = MathInlinePrev::Operator;
        if den_compound {
            out.push_raw("(", false, baseline);
            out.prev = MathInlinePrev::OpenDelim;
        }
        collect_inline_math_runs(&children[1], baseline, variant_italic, true, depth + 1, out);
        if den_compound {
            out.push_raw(")", false, baseline);
        }
        out.prev = MathInlinePrev::Atom;
        return true;
    }
    if tag.eq_ignore_ascii_case("msqrt") {
        out.flush_pending_space(baseline);
        out.push_raw("\u{221A}(", false, baseline);
        out.prev = MathInlinePrev::OpenDelim;
        for ch in children {
            collect_inline_math_runs(ch, baseline, variant_italic, true, depth + 1, out);
        }
        out.push_raw(")", false, baseline);
        out.prev = MathInlinePrev::Atom;
        return true;
    }
    if tag.eq_ignore_ascii_case("mroot") && children.len() >= 2 {
        out.flush_pending_space(baseline);
        out.prev = MathInlinePrev::None;
        collect_inline_math_runs(&children[1], 1, variant_italic, true, depth + 1, out);
        out.push_raw("\u{221A}(", false, baseline);
        out.prev = MathInlinePrev::OpenDelim;
        collect_inline_math_runs(&children[0], baseline, variant_italic, true, depth + 1, out);
        out.push_raw(")", false, baseline);
        out.prev = MathInlinePrev::Atom;
        return true;
    }
    if tag.eq_ignore_ascii_case("mover") && children.len() >= 2 {
        collect_inline_math_runs(&children[0], baseline, variant_italic, true, depth + 1, out);
        let over_txt = math_trimmed_plain_text(&children[1]);
        let combining = match over_txt.as_str() {
            "^" => Some("\u{0302}"),
            "\u{00AF}" | "\u{2212}" | "-" => Some("\u{0304}"),
            "\u{2192}" => Some("\u{20D7}"),
            "~" | "\u{02DC}" => Some("\u{0303}"),
            "\u{02D9}" => Some("\u{0307}"),
            "\u{00A8}" => Some("\u{0308}"),
            _ => None,
        };
        if let Some(c) = combining {
            if let Some(last) = out.runs.last_mut() {
                last.text.push_str(c);
            } else {
                out.push_raw(c, false, baseline);
            }
        } else if !over_txt.is_empty() {
            out.push_space(baseline);
            collect_inline_math_runs(&children[1], baseline, variant_italic, true, depth + 1, out);
        }
        out.prev = MathInlinePrev::Atom;
        return true;
    }
    if tag.eq_ignore_ascii_case("munder") && children.len() >= 2 {
        collect_inline_math_runs(&children[0], baseline, variant_italic, true, depth + 1, out);
        out.prev = MathInlinePrev::None;
        collect_inline_math_runs(&children[1], 2, variant_italic, true, depth + 1, out);
        out.prev = MathInlinePrev::Atom;
        return true;
    }
    if tag.eq_ignore_ascii_case("munderover") && children.len() >= 3 {
        collect_inline_math_runs(&children[0], baseline, variant_italic, true, depth + 1, out);
        out.prev = MathInlinePrev::None;
        collect_inline_math_runs(&children[1], 2, variant_italic, true, depth + 1, out);
        out.prev = MathInlinePrev::None;
        collect_inline_math_runs(&children[2], 1, variant_italic, true, depth + 1, out);
        out.prev = MathInlinePrev::Atom;
        return true;
    }
    if tag.eq_ignore_ascii_case("mtable") {
        out.flush_pending_space(baseline);
        for (ri, row) in children.iter().enumerate() {
            if ri > 0 {
                out.push_raw("; ", false, baseline);
                out.prev = MathInlinePrev::Operator;
            }
            let cells = math_elem_children(row);
            for (ci, cell) in cells.iter().enumerate() {
                if ci > 0 {
                    out.push_raw(", ", false, baseline);
                    out.prev = MathInlinePrev::Operator;
                }
                collect_inline_math_runs(cell, baseline, variant_italic, true, depth + 1, out);
            }
        }
        out.prev = MathInlinePrev::Atom;
        return true;
    }
    false
}

/// Convert inline MathML (`display != "block"` without vertical 2D layout, or any MathML
/// inside table cells when `force_inline == true`) into styled inline runs spliced directly
/// inside paragraphs, list items, and table cells.
pub(super) fn mathml_to_inline_styled_runs(
    math_handle: &Handle,
    force_inline: bool,
) -> Option<Vec<InlineRun>> {
    if !force_inline {
        if elem_attr(math_handle, "display").is_some_and(|d| d.trim().eq_ignore_ascii_case("block"))
        {
            return None;
        }
        if mathml_has_2d_layout(math_handle) {
            return None;
        }
    }
    let mut builder = MathInlineBuilder::new();
    collect_inline_math_runs(math_handle, 0, None, force_inline, 0, &mut builder);
    if builder.runs.is_empty() {
        None
    } else {
        Some(builder.runs)
    }
}
