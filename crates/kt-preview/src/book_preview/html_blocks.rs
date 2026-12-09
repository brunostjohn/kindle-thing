use super::{
    html_inline::{
        InlineFlags, collect_inline_spans, collect_plain_text, extract_table_rows,
        inline_style_text_align, normalize_spans,
    },
    types::{BookPreviewBlock, BookPreviewSpan, MAX_BLOCKS_PER_SECTION},
};
use kt_core::{
    dom_util::{dom_attr, dom_text},
    text::collapse_whitespace,
};
use markup5ever_rcdom::{Handle, NodeData};

pub(super) fn collect_stylesheets(node: &Handle, links: &mut Vec<String>, inline_css: &mut String) {
    if let NodeData::Element { name, .. } = &node.data {
        let tag = name.local.as_ref();
        if tag.eq_ignore_ascii_case("link") {
            let is_sheet = dom_attr(node, "rel")
                .is_some_and(|rel| rel.to_ascii_lowercase().contains("stylesheet"));
            if is_sheet
                && let Some(href) = dom_attr(node, "href")
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
            {
                links.push(href);
            }
        } else if tag.eq_ignore_ascii_case("style") {
            let mut text = String::new();
            dom_text(node, &mut text);
            if !text.trim().is_empty() {
                inline_css.push_str(&text);
                inline_css.push('\n');
            }
            return;
        }
    }
    for child in node.children.borrow().iter() {
        collect_stylesheets(child, links, inline_css);
    }
}

pub(super) fn extract_blocks_from_dom<F>(root: &Handle, load_image: &mut F) -> Vec<BookPreviewBlock>
where
    F: FnMut(&str) -> Option<(Vec<u8>, u32, u32)>,
{
    let body = find_element_by_tag(root, "body").unwrap_or_else(|| root.clone());
    let mut blocks = Vec::new();
    walk_block_node(&body, &mut blocks, load_image, None, 0);
    blocks
}

fn find_element_by_tag(node: &Handle, target: &str) -> Option<Handle> {
    if let NodeData::Element { name, .. } = &node.data
        && name.local.as_ref().eq_ignore_ascii_case(target)
    {
        return Some(node.clone());
    }
    for child in node.children.borrow().iter() {
        if let Some(found) = find_element_by_tag(child, target) {
            return Some(found);
        }
    }
    None
}

fn walk_block_node<F>(
    node: &Handle,
    out: &mut Vec<BookPreviewBlock>,
    load_image: &mut F,
    list_counter: Option<&mut usize>,
    depth: usize,
) where
    F: FnMut(&str) -> Option<(Vec<u8>, u32, u32)>,
{
    if out.len() >= MAX_BLOCKS_PER_SECTION || depth > 48 {
        return;
    }

    let NodeData::Element { name, .. } = &node.data else {
        for child in node.children.borrow().iter() {
            walk_block_node(child, out, load_image, None, depth + 1);
        }
        return;
    };

    let tag = name.local.as_ref().to_ascii_lowercase();
    match tag.as_str() {
        "head" | "script" | "style" | "noscript" | "template" => return,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = tag.as_bytes()[1].saturating_sub(b'0').clamp(1, 6);
            let text = collapse_whitespace(&collect_plain_text(node));
            if !text.is_empty() {
                let align = inline_style_text_align(node);
                out.push(BookPreviewBlock::Heading { level, text, align });
            }
            return;
        }
        "hr" => {
            out.push(BookPreviewBlock::HorizontalRule);
            return;
        }
        "pre" => {
            let raw = collect_plain_text(node);
            let lines: Vec<String> = raw
                .lines()
                .map(|l| l.replace('\t', "  "))
                .take(40)
                .collect();
            if lines.iter().any(|l| !l.trim().is_empty()) {
                out.push(BookPreviewBlock::CodeBlock { lines });
            }
            return;
        }
        "blockquote" => {
            let text = collapse_whitespace(&collect_plain_text(node));
            if !text.is_empty() {
                out.push(BookPreviewBlock::Blockquote { text });
            }
            return;
        }
        "img" => {
            if let Some(src) = dom_attr(node, "src")
                && let Some((jpeg_bytes, width, height)) = load_image(&src)
            {
                let alt = dom_attr(node, "alt").unwrap_or_default().trim().to_owned();
                out.push(BookPreviewBlock::Image {
                    jpeg_bytes,
                    width,
                    height,
                    alt,
                });
            }
            return;
        }
        "svg" => {
            if let Some(href) = find_svg_image_href(node)
                && let Some((jpeg_bytes, width, height)) = load_image(&href)
            {
                out.push(BookPreviewBlock::Image {
                    jpeg_bytes,
                    width,
                    height,
                    alt: String::new(),
                });
            }
            return;
        }
        "ul" => {
            for child in node.children.borrow().iter() {
                walk_block_node(child, out, load_image, None, depth + 1);
            }
            return;
        }
        "ol" => {
            let mut counter = 1usize;
            for child in node.children.borrow().iter() {
                walk_block_node(child, out, load_image, Some(&mut counter), depth + 1);
            }
            return;
        }
        "li" => {
            let marker = match list_counter {
                Some(n) => {
                    let cur = *n;
                    *n += 1;
                    format!("{cur}.")
                }
                None => "•".to_owned(),
            };
            let mut spans = Vec::new();
            collect_inline_spans(node, InlineFlags::default(), &mut spans);
            let spans = normalize_spans(spans);
            if !spans.is_empty() {
                out.push(BookPreviewBlock::ListItem { marker, spans });
            }
            return;
        }
        "table" => {
            let rows = extract_table_rows(node);
            if !rows.is_empty() {
                let max_cols = rows.iter().map(Vec::len).max().unwrap_or(0);
                if max_cols >= 2 {
                    out.push(BookPreviewBlock::Table { rows });
                } else {
                    for row in rows {
                        for cell in row {
                            if !cell.is_empty() {
                                out.push(BookPreviewBlock::Paragraph {
                                    spans: vec![BookPreviewSpan {
                                        text: cell,
                                        bold: false,
                                        italic: false,
                                        code: false,
                                        strike: false,
                                        underline: false,
                                    }],
                                    align: None,
                                    is_chapter_lead: false,
                                });
                            }
                        }
                    }
                }
            }
            return;
        }
        "p" => {
            emit_paragraph_or_images(node, out, load_image);
            return;
        }
        _ => {}
    }

    // Generic container (`body`, `div`, `section`, `article`, `figure`, `figcaption`, etc.):
    // If it contains no nested block elements, treat its inline content as a paragraph;
    // otherwise walk its children, grouping adjacent inline runs into paragraphs.
    let children: Vec<Handle> = node.children.borrow().iter().cloned().collect();
    let has_block_child = children.iter().any(is_block_element);
    if !has_block_child {
        emit_paragraph_or_images(node, out, load_image);
        return;
    }

    let mut pending_inline: Vec<BookPreviewSpan> = Vec::new();
    for child in children {
        if out.len() >= MAX_BLOCKS_PER_SECTION {
            break;
        }
        if is_block_element(&child) {
            flush_pending_inline(&mut pending_inline, out);
            walk_block_node(&child, out, load_image, None, depth + 1);
        } else {
            collect_inline_spans(&child, InlineFlags::default(), &mut pending_inline);
        }
    }
    flush_pending_inline(&mut pending_inline, out);
}

fn emit_paragraph_or_images<F>(node: &Handle, out: &mut Vec<BookPreviewBlock>, load_image: &mut F)
where
    F: FnMut(&str) -> Option<(Vec<u8>, u32, u32)>,
{
    // Emit any embedded images first if this paragraph/container holds them
    let mut img_sources = Vec::new();
    collect_descendant_images(node, &mut img_sources);
    for (src, alt) in img_sources {
        if out.len() >= MAX_BLOCKS_PER_SECTION {
            break;
        }
        if let Some((jpeg_bytes, width, height)) = load_image(&src) {
            out.push(BookPreviewBlock::Image {
                jpeg_bytes,
                width,
                height,
                alt,
            });
        }
    }

    let mut spans = Vec::new();
    collect_inline_spans(node, InlineFlags::default(), &mut spans);
    let spans = normalize_spans(spans);
    if !spans.is_empty() && out.len() < MAX_BLOCKS_PER_SECTION {
        let align = inline_style_text_align(node);
        out.push(BookPreviewBlock::Paragraph {
            spans,
            align,
            is_chapter_lead: false,
        });
    }
}

fn flush_pending_inline(pending: &mut Vec<BookPreviewSpan>, out: &mut Vec<BookPreviewBlock>) {
    if pending.is_empty() {
        return;
    }
    let spans = normalize_spans(std::mem::take(pending));
    if !spans.is_empty() && out.len() < MAX_BLOCKS_PER_SECTION {
        out.push(BookPreviewBlock::Paragraph {
            spans,
            align: None,
            is_chapter_lead: false,
        });
    }
}

fn is_block_element(node: &Handle) -> bool {
    let NodeData::Element { name, .. } = &node.data else {
        return false;
    };
    matches!(
        name.local.as_ref().to_ascii_lowercase().as_str(),
        "div"
            | "section"
            | "article"
            | "aside"
            | "header"
            | "footer"
            | "main"
            | "nav"
            | "figure"
            | "figcaption"
            | "p"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "blockquote"
            | "pre"
            | "ul"
            | "ol"
            | "li"
            | "dl"
            | "dt"
            | "dd"
            | "table"
            | "hr"
            | "img"
            | "svg"
    )
}

fn collect_descendant_images(node: &Handle, out: &mut Vec<(String, String)>) {
    if let NodeData::Element { name, .. } = &node.data {
        let tag = name.local.as_ref();
        if tag.eq_ignore_ascii_case("img") {
            if let Some(src) = dom_attr(node, "src") {
                let alt = dom_attr(node, "alt").unwrap_or_default().trim().to_owned();
                out.push((src, alt));
            }
            return;
        }
        if tag.eq_ignore_ascii_case("svg") {
            if let Some(href) = find_svg_image_href(node) {
                out.push((href, String::new()));
            }
            return;
        }
    }
    for child in node.children.borrow().iter() {
        collect_descendant_images(child, out);
    }
}

fn find_svg_image_href(node: &Handle) -> Option<String> {
    if let NodeData::Element { name, attrs, .. } = &node.data
        && name.local.as_ref().eq_ignore_ascii_case("image")
    {
        let attrs_ref = attrs.borrow();
        for a in attrs_ref.iter() {
            if a.name.local.as_ref().eq_ignore_ascii_case("href") {
                let v = a.value.trim();
                if !v.is_empty() {
                    return Some(v.to_owned());
                }
            }
        }
    }
    for child in node.children.borrow().iter() {
        if let Some(found) = find_svg_image_href(child) {
            return Some(found);
        }
    }
    None
}
