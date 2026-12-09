use super::types::LiveBookExcerpt;
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use kt_core::{dom_util::dom_tag, text::collapse_whitespace};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use std::io::Cursor;

pub(super) const MAX_DOM_WALK_DEPTH: usize = 128;

const MIN_EXCERPT_PROSE_CHARS: usize = 80;
const MAX_EXCERPT_PARAGRAPHS: usize = 4;
const MAX_PARAGRAPH_CHARS: usize = 420;
const MAX_CODE_SAMPLE_LINES: usize = 6;
const MAX_CODE_SAMPLE_CHARS: usize = 360;

pub(super) fn collect_dom_plain_text(node: &Handle, out: &mut String, preserve_newlines: bool) {
    collect_dom_plain_text_inner(node, out, preserve_newlines, 0);
}

fn collect_dom_plain_text_inner(
    node: &Handle,
    out: &mut String,
    preserve_newlines: bool,
    depth: usize,
) {
    if depth >= MAX_DOM_WALK_DEPTH {
        return;
    }
    match &node.data {
        NodeData::Text { contents } => out.push_str(&contents.borrow()),
        NodeData::Element { .. } => {
            let Some(tag) = dom_tag(node) else {
                return;
            };
            if matches!(tag.as_str(), "script" | "style" | "noscript" | "rt" | "rp") {
                return;
            }
            if tag == "br" {
                out.push(if preserve_newlines { '\n' } else { ' ' });
                return;
            }
            for child in node.children.borrow().iter() {
                collect_dom_plain_text_inner(child, out, preserve_newlines, depth + 1);
            }
        }
        NodeData::Document => {
            for child in node.children.borrow().iter() {
                collect_dom_plain_text_inner(child, out, preserve_newlines, depth + 1);
            }
        }
        _ => {}
    }
}

#[derive(Default)]
struct ExcerptCollector {
    heading: Option<String>,
    fallback_h3: Option<String>,
    doc_title: Option<String>,
    paragraphs: Vec<String>,
    div_paragraphs: Vec<String>,
    code_sample: Option<String>,
}

pub(super) fn extract_excerpt_from_xhtml(
    bytes: &[u8],
    book_title: &str,
) -> Option<LiveBookExcerpt> {
    let html = String::from_utf8_lossy(bytes);
    let dom = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(html.as_bytes()))
        .ok()?;
    let mut collector = ExcerptCollector::default();
    walk_excerpt_dom(&dom.document, &mut collector, false);

    let p_chars: usize = collector.paragraphs.iter().map(|p| p.chars().count()).sum();
    let div_chars: usize = collector
        .div_paragraphs
        .iter()
        .map(|p| p.chars().count())
        .sum();

    let chosen_paragraphs = if p_chars >= MIN_EXCERPT_PROSE_CHARS {
        collector.paragraphs
    } else if div_chars >= MIN_EXCERPT_PROSE_CHARS {
        collector.div_paragraphs
    } else {
        return None;
    };

    let chapter_title = collector
        .heading
        .or(collector.fallback_h3)
        .or_else(|| {
            collector
                .doc_title
                .filter(|t| !t.eq_ignore_ascii_case(book_title))
        })
        .unwrap_or_default();

    Some(LiveBookExcerpt {
        book_title: book_title.to_owned(),
        chapter_title,
        paragraphs: chosen_paragraphs,
        code_sample: collector.code_sample,
    })
}

fn has_block_child(node: &Handle) -> bool {
    node.children.borrow().iter().any(|c| {
        matches!(
            dom_tag(c).as_deref(),
            Some(
                "p" | "div"
                    | "section"
                    | "article"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "pre"
                    | "ul"
                    | "ol"
                    | "table"
                    | "blockquote"
            )
        )
    })
}

fn walk_excerpt_dom(node: &Handle, out: &mut ExcerptCollector, in_head: bool) {
    walk_excerpt_dom_inner(node, out, in_head, 0);
}

fn walk_excerpt_dom_inner(node: &Handle, out: &mut ExcerptCollector, in_head: bool, depth: usize) {
    if depth >= MAX_DOM_WALK_DEPTH {
        return;
    }
    match &node.data {
        NodeData::Document => {
            for child in node.children.borrow().iter() {
                walk_excerpt_dom_inner(child, out, false, depth + 1);
            }
        }
        NodeData::Element { .. } => {
            let Some(tag) = dom_tag(node) else {
                return;
            };
            if tag == "head" {
                for child in node.children.borrow().iter() {
                    walk_excerpt_dom_inner(child, out, true, depth + 1);
                }
                return;
            }
            if in_head {
                if tag == "title" && out.doc_title.is_none() {
                    let mut buf = String::new();
                    collect_dom_plain_text(node, &mut buf, false);
                    let clean = collapse_whitespace(&buf);
                    if !clean.is_empty() {
                        out.doc_title = Some(truncate_on_word_boundary(&clean, 120));
                    }
                }
                return;
            }
            if matches!(
                tag.as_str(),
                "script" | "style" | "noscript" | "svg" | "nav" | "meta" | "link"
            ) {
                return;
            }

            match tag.as_str() {
                "h1" | "h2" => {
                    if out.heading.is_none() {
                        let mut buf = String::new();
                        collect_dom_plain_text(node, &mut buf, false);
                        let clean = collapse_whitespace(&buf);
                        if !clean.is_empty() {
                            out.heading = Some(truncate_on_word_boundary(&clean, 120));
                        }
                    }
                }
                "h3" => {
                    if out.fallback_h3.is_none() {
                        let mut buf = String::new();
                        collect_dom_plain_text(node, &mut buf, false);
                        let clean = collapse_whitespace(&buf);
                        if !clean.is_empty() {
                            out.fallback_h3 = Some(truncate_on_word_boundary(&clean, 120));
                        }
                    }
                }
                "p" => {
                    if out.paragraphs.len() < MAX_EXCERPT_PARAGRAPHS {
                        let mut buf = String::new();
                        collect_dom_plain_text(node, &mut buf, false);
                        let clean = collapse_whitespace(&buf);
                        if is_substantive_paragraph(&clean) {
                            out.paragraphs
                                .push(truncate_on_word_boundary(&clean, MAX_PARAGRAPH_CHARS));
                        }
                    }
                }
                "pre" => {
                    if out.code_sample.is_none() {
                        let mut buf = String::new();
                        collect_dom_plain_text(node, &mut buf, true);
                        if let Some(code) = clean_code_sample(&buf) {
                            out.code_sample = Some(code);
                        }
                    }
                }
                "div" => {
                    if has_block_child(node) {
                        for child in node.children.borrow().iter() {
                            walk_excerpt_dom_inner(child, out, false, depth + 1);
                        }
                    } else if out.div_paragraphs.len() < MAX_EXCERPT_PARAGRAPHS {
                        let mut buf = String::new();
                        collect_dom_plain_text(node, &mut buf, false);
                        let clean = collapse_whitespace(&buf);
                        if is_substantive_paragraph(&clean) {
                            out.div_paragraphs
                                .push(truncate_on_word_boundary(&clean, MAX_PARAGRAPH_CHARS));
                        }
                    }
                }
                _ => {
                    for child in node.children.borrow().iter() {
                        walk_excerpt_dom_inner(child, out, false, depth + 1);
                    }
                }
            }
        }
        _ => {}
    }
}

fn is_substantive_paragraph(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    text.chars().any(char::is_alphanumeric)
}

fn truncate_on_word_boundary(text: &str, max_chars: usize) -> String {
    let mut last_space_byte = None;
    let mut cutoff_byte = None;
    for (char_count, (byte_idx, ch)) in text.char_indices().enumerate() {
        if char_count == max_chars {
            cutoff_byte = Some(byte_idx);
            break;
        }
        if ch.is_whitespace() {
            last_space_byte = Some(byte_idx);
        }
    }
    let Some(end_byte) = cutoff_byte else {
        return text.to_owned();
    };
    let split_at = last_space_byte
        .filter(|&sp| sp * 2 >= end_byte)
        .unwrap_or(end_byte);
    format!("{}...", text[..split_at].trim_end())
}

fn clean_code_sample(raw: &str) -> Option<String> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized
        .lines()
        .skip_while(|l| l.trim().is_empty())
        .collect();
    let trimmed_len = lines
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .map_or(0, |idx| idx + 1);
    if trimmed_len == 0 {
        return None;
    }
    let mut out = String::new();
    let mut total_chars = 0usize;
    for (idx, line) in lines[..trimmed_len]
        .iter()
        .take(MAX_CODE_SAMPLE_LINES)
        .enumerate()
    {
        if idx > 0 {
            if total_chars >= MAX_CODE_SAMPLE_CHARS {
                break;
            }
            out.push('\n');
            total_chars += 1;
        }
        let expanded = line.replace('\t', "  ");
        let clean_line = expanded.trim_end();
        for ch in clean_line.chars() {
            if total_chars >= MAX_CODE_SAMPLE_CHARS {
                break;
            }
            out.push(ch);
            total_chars += 1;
        }
        if total_chars >= MAX_CODE_SAMPLE_CHARS {
            break;
        }
    }
    (!out.trim().is_empty()).then_some(out)
}
