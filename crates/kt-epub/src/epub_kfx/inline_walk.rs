use super::css_sheet::{ClassesBuf, collect_plain_text};
use super::inline_accum::{InlineAccum, InlineFormat, InlineSegment};
use super::inline_math::mathml_to_inline_styled_runs;
use super::tables_media::find_svg_image_href;
use super::types::DraftWalkState;
use crate::epub_rich::{
    is_footnote_ref_link, merge_rich_css_opt, parse_ruby_dom, with_ascii_lower,
};
use kt_core::zip_util::resolve_zip_relative;
use kt_kvg::{compile_mathml_dom, compile_svg_dom};
use markup5ever_rcdom::{Handle, NodeData};
use std::rc::Rc;

pub(super) fn walk_inline_nodes(
    nodes: &[Handle],
    state: &mut DraftWalkState<'_>,
    acc: &mut InlineAccum,
) {
    if nodes.is_empty() {
        return;
    }
    let root_fmt = Rc::new(InlineFormat::default());
    let mut stack: Vec<(Handle, Rc<InlineFormat>)> = Vec::with_capacity(nodes.len().max(8));
    for n in nodes.iter().rev() {
        stack.push((n.clone(), Rc::clone(&root_fmt)));
    }

    while let Some((node, mut fmt)) = stack.pop() {
        match &node.data {
            NodeData::Text { contents } => {
                let raw = contents.borrow();
                if !acc.preserve_ws && fmt.mono {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty()
                        && trimmed.chars().count() <= 28
                        && trimmed.contains(char::is_whitespace)
                    {
                        // Lock internal spaces in short inline `<code>` tokens (e.g. `column-count: 2`)
                        // with U+00A0 so Kindle's full-justification engine does not stretch
                        // monospace spaces into wide gaps or split short tokens across lines.
                        let has_lead_ws = raw.starts_with(char::is_whitespace);
                        let has_trail_ws = raw.ends_with(char::is_whitespace);
                        let mut locked = String::with_capacity(raw.len() + 8);
                        if has_lead_ws {
                            locked.push(' ');
                        }
                        let mut prev_ws = false;
                        for ch in trimmed.chars() {
                            if ch.is_whitespace() {
                                if !prev_ws {
                                    locked.push('\u{00A0}');
                                    prev_ws = true;
                                }
                            } else {
                                locked.push(ch);
                                prev_ws = false;
                            }
                        }
                        if has_trail_ws {
                            locked.push(' ');
                        }
                        acc.push_str(&locked, &fmt);
                    } else {
                        acc.push_str(&raw, &fmt);
                    }
                } else {
                    acc.push_str(&raw, &fmt);
                }
            }
            NodeData::Element { name, attrs, .. } => {
                let tag_raw = name.local.as_ref();
                if tag_raw.eq_ignore_ascii_case("script") || tag_raw.eq_ignore_ascii_case("style") {
                    continue;
                }
                if tag_raw.eq_ignore_ascii_case("br") {
                    acc.push_newline();
                    continue;
                }
                if tag_raw.eq_ignore_ascii_case("ruby") {
                    let segs = parse_ruby_dom(&node);
                    for seg in segs {
                        if seg.base_text.is_empty() {
                            continue;
                        }
                        if !seg.ruby_text.is_empty() {
                            let mut rfmt = (*fmt).clone();
                            rfmt.ruby_text = Some(seg.ruby_text);
                            state.has_ruby = true;
                            acc.push_str(&seg.base_text, &Rc::new(rfmt));
                        } else {
                            acc.push_str(&seg.base_text, &fmt);
                        }
                    }
                    continue;
                }

                // Single-pass borrowed attribute extraction!
                let attrs_ref = attrs.borrow();
                let mut id_attr: Option<&str> = None;
                let mut class_attr: Option<&str> = None;
                let mut inline_style: Option<&str> = None;
                let mut dir_attr: Option<&str> = None;
                let mut href_attr: Option<&str> = None;
                let mut epub_type_attr: Option<&str> = None;
                let mut type_attr: Option<&str> = None;
                let mut role_attr: Option<&str> = None;
                let mut src_attr: Option<&str> = None;
                let mut alt_attr: Option<&str> = None;

                for a in attrs_ref.iter() {
                    let local = a.name.local.as_ref();
                    let val: &str = &a.value;
                    if id_attr.is_none() && local.eq_ignore_ascii_case("id") {
                        id_attr = Some(val);
                    } else if class_attr.is_none() && local.eq_ignore_ascii_case("class") {
                        class_attr = Some(val);
                    } else if inline_style.is_none() && local.eq_ignore_ascii_case("style") {
                        inline_style = Some(val);
                    } else if dir_attr.is_none() && local.eq_ignore_ascii_case("dir") {
                        dir_attr = Some(val);
                    } else if href_attr.is_none() && local.eq_ignore_ascii_case("href") {
                        href_attr = Some(val);
                    } else if epub_type_attr.is_none() && local.eq_ignore_ascii_case("epub:type") {
                        epub_type_attr = Some(val);
                    } else if type_attr.is_none() && local.eq_ignore_ascii_case("type") {
                        type_attr = Some(val);
                    } else if role_attr.is_none() && local.eq_ignore_ascii_case("role") {
                        role_attr = Some(val);
                    } else if src_attr.is_none() && local.eq_ignore_ascii_case("src") {
                        src_attr = Some(val);
                    } else if alt_attr.is_none() && local.eq_ignore_ascii_case("alt") {
                        alt_attr = Some(val);
                    }
                }

                let classes_buf = ClassesBuf::from_attr(class_attr);
                let classes = classes_buf.as_slice();
                let css = with_ascii_lower(tag_raw, |tag| {
                    state
                        .sheet
                        .resolve(tag, classes, id_attr, inline_style, &state.doc_path)
                });
                if css.display_none {
                    continue;
                }

                if tag_raw.eq_ignore_ascii_case("img") {
                    if let Some(src) = src_attr {
                        acc.images.push((
                            src.to_owned(),
                            alt_attr.unwrap_or("").to_owned(),
                            id_attr.map(str::to_owned),
                            css,
                        ));
                    }
                    continue;
                }
                if tag_raw.eq_ignore_ascii_case("svg") {
                    let id_owned = id_attr.map(str::to_owned);
                    drop(attrs_ref);
                    if let Some(href) = find_svg_image_href(&node) {
                        acc.images.push((href, String::new(), id_owned, css));
                    } else if let Some(drawing) = compile_svg_dom(&node, &mut state.local_paths) {
                        acc.kvgs.push((drawing, id_owned, css));
                    }
                    continue;
                }
                if tag_raw.eq_ignore_ascii_case("math") {
                    let id_owned = id_attr.map(str::to_owned);
                    drop(attrs_ref);
                    if let Some(runs) = mathml_to_inline_styled_runs(&node, acc.force_inline_math) {
                        for run in runs {
                            let mut rfmt = (*fmt).clone();
                            rfmt.italic = run.italic;
                            if run.baseline != 0 {
                                rfmt.baseline = run.baseline;
                                rfmt.font_size_milli = run.font_size_milli;
                            }
                            if let Some(ref mc) = css.rich.as_deref().and_then(|r| r.text_color) {
                                rfmt.rich_mut().text_color = Some(*mc);
                            }
                            acc.push_str(&run.text, &Rc::new(rfmt));
                        }
                    } else if let Some(block) = compile_mathml_dom(&node, &mut state.local_paths) {
                        state.has_mathml = true;
                        if acc.split_on_block_math {
                            acc.flush_current_text_segment();
                            acc.segments
                                .push(InlineSegment::MathBlock(block, id_owned, css));
                        } else {
                            acc.maths.push((block, id_owned, css));
                        }
                    }
                    continue;
                }

                let dir_sid = dir_attr.and_then(|d| {
                    if d.eq_ignore_ascii_case("rtl") {
                        Some(375u32)
                    } else if d.eq_ignore_ascii_case("ltr") {
                        Some(376u32)
                    } else {
                        None
                    }
                });
                let safe_href = if tag_raw.eq_ignore_ascii_case("a") {
                    href_attr
                        .map(str::trim)
                        .filter(|t| !t.is_empty() && !is_unsafe_href_scheme(t))
                } else {
                    None
                };
                let tag_modifies = with_ascii_lower(tag_raw, |tag| {
                    matches!(
                        tag,
                        "em" | "i"
                            | "cite"
                            | "var"
                            | "dfn"
                            | "strong"
                            | "b"
                            | "u"
                            | "ins"
                            | "s"
                            | "strike"
                            | "del"
                            | "sup"
                            | "sub"
                            | "code"
                            | "tt"
                            | "kbd"
                            | "samp"
                            | "bdi"
                            | "bdo"
                    )
                });
                let css_modifies = css.italic.is_some()
                    || css.bold.is_some()
                    || css.underline.is_some()
                    || css.strike.is_some()
                    || css.mono.is_some()
                    || css.baseline.is_some()
                    || css.font_size_milli.is_some()
                    || css.rich.is_some();

                if tag_modifies || safe_href.is_some() || dir_sid.is_some() || css_modifies {
                    let next = Rc::make_mut(&mut fmt);
                    with_ascii_lower(tag_raw, |tag| match tag {
                        "em" | "i" | "cite" | "var" | "dfn" => next.italic = true,
                        "strong" | "b" => next.bold = true,
                        "u" | "ins" => next.underline = true,
                        "s" | "strike" | "del" => next.strike = true,
                        "sup" => next.baseline = 1,
                        "sub" => next.baseline = 2,
                        "code" | "tt" | "kbd" | "samp" => next.mono = true,
                        "bdi" => next.rich_mut().bidi_unicode_sid = Some(676), // isolate
                        "bdo" => {
                            next.rich_mut().bidi_unicode_sid = Some(677); // override
                            if let Some(ds) = dir_sid {
                                next.rich_mut().direction_sid = Some(ds);
                            }
                        }
                        "a" => {
                            if let Some(trimmed) = safe_href {
                                let epub_type = epub_type_attr.or(type_attr);
                                let mut link_txt = String::new();
                                collect_plain_text(&node, &mut link_txt);
                                if is_footnote_ref_link(
                                    epub_type, role_attr, classes, &link_txt, trimmed,
                                ) {
                                    next.is_note_ref = true;
                                    state.has_footnotes = true;
                                }
                                next.href = Some(resolve_link_href(&state.doc_path, trimmed));
                            }
                        }
                        _ => {}
                    });
                    if let Some(ds) = dir_sid {
                        next.rich_mut().direction_sid = Some(ds);
                    }
                    if let Some(it) = css.italic {
                        next.italic = it;
                    }
                    if let Some(b) = css.bold {
                        next.bold = b;
                    }
                    if let Some(u) = css.underline {
                        next.underline = u;
                    }
                    if let Some(s) = css.strike {
                        next.strike = s;
                    }
                    if let Some(m) = css.mono {
                        next.mono = m;
                    }
                    if let Some(bl) = css.baseline {
                        next.baseline = bl;
                    }
                    if let Some(fs) = css.font_size_milli {
                        next.font_size_milli = Some(fs);
                    }
                    merge_rich_css_opt(&mut next.rich, css.rich.as_deref());
                }

                drop(attrs_ref);
                let children = node.children.borrow();
                if let Some((first, rest)) = children.split_first() {
                    for child in rest.iter().rev() {
                        stack.push((child.clone(), Rc::clone(&fmt)));
                    }
                    stack.push((first.clone(), fmt));
                }
            }
            _ => {}
        }
    }
}

pub(super) fn is_unsafe_href_scheme(href: &str) -> bool {
    let mut buf = [0u8; 16];
    let mut n = 0usize;
    for ch in href.chars() {
        if ch.is_ascii_control() || ch.is_ascii_whitespace() {
            continue;
        }
        if !ch.is_ascii() {
            break;
        }
        buf[n] = (ch as u8).to_ascii_lowercase();
        n += 1;
        if n == buf.len() {
            break;
        }
    }
    let prefix = &buf[..n];
    prefix.starts_with(b"javascript:")
        || prefix.starts_with(b"vbscript:")
        || prefix.starts_with(b"data:")
}

pub(super) fn resolve_link_href(doc_path: &str, href: &str) -> String {
    if href.starts_with("http://") || href.starts_with("https://") || href.starts_with("mailto:") {
        return href.to_owned();
    }
    if let Some(frag) = href.strip_prefix('#') {
        return format!("{doc_path}#{frag}");
    }
    let (path_part, frag_opt) = match href.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (href, None),
    };
    let resolved = resolve_zip_relative(doc_path, path_part);
    match frag_opt {
        Some(f) if !f.is_empty() => format!("{resolved}#{f}"),
        _ => resolved,
    }
}
