use super::MAX_KVG_TREE_DEPTH;
use kt_core::{dom_util::dom_text, text::xml_escape_into};
use markup5ever_rcdom::{Handle, NodeData};

pub(super) fn serialize_xml_subtree(node: &Handle, out: &mut String, depth: usize) {
    if depth >= MAX_KVG_TREE_DEPTH {
        return;
    }
    match &node.data {
        NodeData::Text { contents } => {
            xml_escape_into(&contents.borrow(), out);
        }
        NodeData::Element { name, attrs, .. } => {
            let tag = name.local.as_ref();
            out.push('<');
            out.push_str(tag);
            for a in attrs.borrow().iter() {
                out.push(' ');
                out.push_str(a.name.local.as_ref());
                out.push_str("=\"");
                xml_escape_into(&a.value, out);
                out.push('"');
            }
            out.push('>');
            for ch in node.children.borrow().iter() {
                serialize_xml_subtree(ch, out, depth + 1);
            }
            out.push_str("</");
            out.push_str(tag);
            out.push('>');
        }
        _ => {}
    }
}

fn to_superscript_char(ch: char) -> Option<char> {
    match ch {
        '0' => Some('⁰'),
        '1' => Some('¹'),
        '2' => Some('²'),
        '3' => Some('³'),
        '4' => Some('⁴'),
        '5' => Some('⁵'),
        '6' => Some('⁶'),
        '7' => Some('⁷'),
        '8' => Some('⁸'),
        '9' => Some('⁹'),
        '+' => Some('⁺'),
        '-' | '−' => Some('⁻'),
        '=' => Some('⁼'),
        '(' => Some('⁽'),
        ')' => Some('⁾'),
        'n' => Some('ⁿ'),
        'i' => Some('ⁱ'),
        _ => None,
    }
}

fn trim_appended_slice(out: &mut String, start: usize) {
    let trimmed_end = out[start..].trim_end().len();
    out.truncate(start + trimmed_end);
    let lead = out[start..].len() - out[start..].trim_start().len();
    if lead > 0 {
        out.drain(start..start + lead);
    }
}

fn collapse_ws_appended(out: &mut String, start: usize) {
    let mut collapsed = String::with_capacity(out.len() - start);
    let mut prev_ws = true;
    for ch in out[start..].chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                collapsed.push(' ');
                prev_ws = true;
            }
        } else {
            collapsed.push(ch);
            prev_ws = false;
        }
    }
    if collapsed.ends_with(' ') {
        collapsed.pop();
    }
    out.truncate(start);
    out.push_str(&collapsed);
}

pub(super) fn mathml_to_readable_into(node: &Handle, depth: usize, out: &mut String) {
    if depth >= MAX_KVG_TREE_DEPTH {
        return;
    }
    let NodeData::Element { name, .. } = &node.data else {
        if let NodeData::Text { contents } = &node.data {
            out.push_str(contents.borrow().trim());
        }
        return;
    };
    let tag = name.local.as_ref();

    if tag.eq_ignore_ascii_case("mi")
        || tag.eq_ignore_ascii_case("mn")
        || tag.eq_ignore_ascii_case("mo")
        || tag.eq_ignore_ascii_case("mtext")
        || tag.eq_ignore_ascii_case("ms")
    {
        let start = out.len();
        dom_text(node, out);
        trim_appended_slice(out, start);
        return;
    }
    if tag.eq_ignore_ascii_case("mspace") {
        out.push(' ');
        return;
    }

    let children = node.children.borrow();
    let mut elem_idx = [0usize; 3];
    let mut elem_count = 0usize;
    for (idx, ch) in children.iter().enumerate() {
        if matches!(ch.data, NodeData::Element { .. }) {
            if elem_count < 3 {
                elem_idx[elem_count] = idx;
            }
            elem_count += 1;
        }
    }

    if tag.eq_ignore_ascii_case("mfrac") && elem_count >= 2 {
        out.push('(');
        mathml_to_readable_into(&children[elem_idx[0]], depth + 1, out);
        out.push_str(")/(");
        mathml_to_readable_into(&children[elem_idx[1]], depth + 1, out);
        out.push(')');
    } else if tag.eq_ignore_ascii_case("msup") && elem_count >= 2 {
        mathml_to_readable_into(&children[elem_idx[0]], depth + 1, out);
        let exp_start = out.len();
        mathml_to_readable_into(&children[elem_idx[1]], depth + 1, out);
        if out[exp_start..]
            .chars()
            .all(|c| to_superscript_char(c).is_some())
        {
            let exp_len = out.len() - exp_start;
            if exp_len > 0 {
                if exp_len <= 32 {
                    let mut tmp = [0u8; 32];
                    tmp[..exp_len].copy_from_slice(&out.as_bytes()[exp_start..]);
                    out.truncate(exp_start);
                    if let Ok(s) = std::str::from_utf8(&tmp[..exp_len]) {
                        for ch in s.chars() {
                            if let Some(sup) = to_superscript_char(ch) {
                                out.push(sup);
                            }
                        }
                    }
                } else {
                    let exp_owned = out.split_off(exp_start);
                    for ch in exp_owned.chars() {
                        if let Some(sup) = to_superscript_char(ch) {
                            out.push(sup);
                        }
                    }
                }
            }
        } else {
            out.insert_str(exp_start, "^(");
            out.push(')');
        }
    } else if tag.eq_ignore_ascii_case("msub") && elem_count >= 2 {
        mathml_to_readable_into(&children[elem_idx[0]], depth + 1, out);
        out.push('_');
        mathml_to_readable_into(&children[elem_idx[1]], depth + 1, out);
    } else if tag.eq_ignore_ascii_case("msubsup") && elem_count >= 3 {
        mathml_to_readable_into(&children[elem_idx[0]], depth + 1, out);
        out.push('_');
        mathml_to_readable_into(&children[elem_idx[1]], depth + 1, out);
        out.push('^');
        mathml_to_readable_into(&children[elem_idx[2]], depth + 1, out);
    } else if tag.eq_ignore_ascii_case("msqrt") {
        out.push_str("√(");
        for ch in children.iter() {
            if matches!(ch.data, NodeData::Element { .. }) {
                mathml_to_readable_into(ch, depth + 1, out);
            }
        }
        out.push(')');
    } else if tag.eq_ignore_ascii_case("mroot") && elem_count >= 2 {
        mathml_to_readable_into(&children[elem_idx[1]], depth + 1, out);
        out.push_str("√(");
        mathml_to_readable_into(&children[elem_idx[0]], depth + 1, out);
        out.push(')');
    } else {
        let start = out.len();
        let mut emitted = 0usize;
        for ch in children.iter() {
            if !matches!(ch.data, NodeData::Element { .. }) {
                continue;
            }
            let before = out.len();
            if emitted > 0 {
                out.push(' ');
            }
            let after_sp = out.len();
            mathml_to_readable_into(ch, depth + 1, out);
            if out.len() > after_sp {
                emitted += 1;
            } else {
                out.truncate(before);
            }
        }
        if emitted == 0 {
            dom_text(node, out);
            collapse_ws_appended(out, start);
        }
    }
}
