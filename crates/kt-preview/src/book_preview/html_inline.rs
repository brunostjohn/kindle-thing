use super::types::BookPreviewSpan;
use kt_core::{dom_util::dom_attr, text::collapse_whitespace};
use kt_epub::typography::LiveTextAlign;
use markup5ever_rcdom::{Handle, NodeData};

#[derive(Clone, Copy, Default)]
pub(super) struct InlineFlags {
    bold: bool,
    italic: bool,
    code: bool,
    strike: bool,
    underline: bool,
}

pub(super) fn collect_inline_spans(
    node: &Handle,
    mut flags: InlineFlags,
    out: &mut Vec<BookPreviewSpan>,
) {
    match &node.data {
        NodeData::Text { contents } => {
            let raw = contents.borrow();
            if !raw.is_empty() {
                push_span(out, &raw, flags);
            }
        }
        NodeData::Element { name, .. } => {
            let tag = name.local.as_ref().to_ascii_lowercase();
            match tag.as_str() {
                "script" | "style" | "img" | "svg" => return,
                "br" => {
                    push_span(out, " ", flags);
                    return;
                }
                "b" | "strong" => flags.bold = true,
                "i" | "em" | "cite" | "dfn" | "var" => flags.italic = true,
                "code" | "tt" | "kbd" | "samp" => flags.code = true,
                "s" | "del" | "strike" => flags.strike = true,
                "u" | "ins" => flags.underline = true,
                _ => {}
            }
            if let Some(style) = dom_attr(node, "style") {
                let sl = style.to_ascii_lowercase();
                if sl.contains("font-weight") && (sl.contains("bold") || sl.contains("700")) {
                    flags.bold = true;
                }
                if sl.contains("font-style") && (sl.contains("italic") || sl.contains("oblique")) {
                    flags.italic = true;
                }
                if sl.contains("line-through") {
                    flags.strike = true;
                }
                if sl.contains("underline") {
                    flags.underline = true;
                }
            }
            for child in node.children.borrow().iter() {
                collect_inline_spans(child, flags, out);
            }
        }
        NodeData::Document => {
            for child in node.children.borrow().iter() {
                collect_inline_spans(child, flags, out);
            }
        }
        _ => {}
    }
}

fn push_span(out: &mut Vec<BookPreviewSpan>, text: &str, flags: InlineFlags) {
    if let Some(last) = out.last_mut()
        && last.bold == flags.bold
        && last.italic == flags.italic
        && last.code == flags.code
        && last.strike == flags.strike
        && last.underline == flags.underline
    {
        last.text.push_str(text);
        return;
    }
    out.push(BookPreviewSpan {
        text: text.to_owned(),
        bold: flags.bold,
        italic: flags.italic,
        code: flags.code,
        strike: flags.strike,
        underline: flags.underline,
    });
}

pub(super) fn normalize_spans(raw: Vec<BookPreviewSpan>) -> Vec<BookPreviewSpan> {
    let mut out = Vec::with_capacity(raw.len());
    let mut prev_ended_space = true;
    for mut span in raw {
        let mut collapsed = String::with_capacity(span.text.len());
        for ch in span.text.chars() {
            if ch.is_whitespace() {
                if !prev_ended_space {
                    collapsed.push(' ');
                    prev_ended_space = true;
                }
            } else {
                collapsed.push(ch);
                prev_ended_space = false;
            }
        }
        if !collapsed.is_empty() {
            span.text = collapsed;
            out.push(span);
        }
    }
    while let Some(last) = out.last_mut() {
        let trimmed = last.text.trim_end();
        if trimmed.is_empty() {
            out.pop();
        } else {
            last.text = trimmed.to_owned();
            break;
        }
    }
    out
}

pub(super) fn extract_table_rows(table: &Handle) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    collect_table_rows_rec(table, &mut rows);
    rows
}

fn collect_table_rows_rec(node: &Handle, out: &mut Vec<Vec<String>>) {
    if out.len() >= 24 {
        return;
    }
    if let NodeData::Element { name, .. } = &node.data
        && name.local.as_ref().eq_ignore_ascii_case("tr")
    {
        let mut cells = Vec::new();
        for child in node.children.borrow().iter() {
            if let NodeData::Element { name: cn, .. } = &child.data {
                let tag = cn.local.as_ref();
                if tag.eq_ignore_ascii_case("td") || tag.eq_ignore_ascii_case("th") {
                    cells.push(collapse_whitespace(&collect_plain_text(child)));
                }
            }
        }
        if !cells.is_empty() {
            out.push(cells);
        }
        return;
    }
    for child in node.children.borrow().iter() {
        collect_table_rows_rec(child, out);
    }
}

pub(super) fn collect_plain_text(node: &Handle) -> String {
    let mut out = String::new();
    collect_plain_text_rec(node, &mut out);
    out
}

fn collect_plain_text_rec(node: &Handle, out: &mut String) {
    match &node.data {
        NodeData::Text { contents } => out.push_str(&contents.borrow()),
        NodeData::Element { name, .. } => {
            let tag = name.local.as_ref();
            if tag.eq_ignore_ascii_case("script") || tag.eq_ignore_ascii_case("style") {
                return;
            }
            if tag.eq_ignore_ascii_case("br") {
                out.push('\n');
                return;
            }
            for child in node.children.borrow().iter() {
                collect_plain_text_rec(child, out);
            }
        }
        NodeData::Document => {
            for child in node.children.borrow().iter() {
                collect_plain_text_rec(child, out);
            }
        }
        _ => {}
    }
}

pub(super) fn inline_style_text_align(node: &Handle) -> Option<LiveTextAlign> {
    let style = dom_attr(node, "style")?;
    for decl in style.split(';') {
        let Some((k, v)) = decl.split_once(':') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("text-align") {
            let val = v.split("!important").next().unwrap_or(v).trim();
            return match val.to_ascii_lowercase().as_str() {
                "left" | "start" => Some(LiveTextAlign::Left),
                "right" | "end" => Some(LiveTextAlign::Right),
                "center" => Some(LiveTextAlign::Center),
                "justify" => Some(LiveTextAlign::Justify),
                _ => None,
            };
        }
    }
    None
}
