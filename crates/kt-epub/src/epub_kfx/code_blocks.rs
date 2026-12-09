use super::css_parse::CssProps;
use super::css_sheet::elem_tag_eq;
use super::inline_accum::collect_inline_with_opts;
use super::style_key::StyleKey;
use super::tables_media::{emit_image, emit_kvg_drawing, emit_mathml_block};
use super::text_emit::promote_full_block_span;
use super::types::{BlockContext, DraftItem, DraftWalkState, InlineSpan};
use crate::epub_rich::{BorderStyleSpec, RichCssProps};
use crate::syntax::{
    HighlightState, SyntaxLang, detect_language, highlight_line, parse_lang_from_class_attr,
    parse_lang_hint,
};
use markup5ever_rcdom::{Handle, NodeData};

fn format_code_line_preserving_spaces(line: &str) -> (String, Option<Vec<usize>>, usize) {
    if line.is_empty() {
        return ("\u{00A0}".to_owned(), None, 0);
    }
    let bytes = line.as_bytes();
    if !bytes.contains(&b'\t') {
        // Fast path: without tabs, every Unicode scalar maps 1-to-1 (identity `char_map`),
        // eliminating both `Vec<char>` and `Vec<usize>` allocations per code line.
        let mut out = String::with_capacity(line.len() + 16);
        let mut in_leading = true;
        let mut char_count = 0usize;
        for (byte_i, ch) in line.char_indices() {
            if ch == ' ' {
                let is_consecutive = (byte_i > 0 && bytes[byte_i - 1] == b' ')
                    || (byte_i + 1 < bytes.len() && bytes[byte_i + 1] == b' ');
                if in_leading || is_consecutive {
                    out.push('\u{00A0}');
                } else {
                    out.push(' ');
                }
            } else {
                in_leading = false;
                out.push(ch);
            }
            char_count += 1;
        }
        return (out, None, char_count);
    }

    let mut out = String::with_capacity(line.len() + 16);
    let mut char_map = Vec::with_capacity(line.len() + 1);
    let mut out_chars = 0usize;
    let mut in_leading = true;
    for (byte_i, ch) in line.char_indices() {
        char_map.push(out_chars);
        if ch == '\t' {
            out.push_str("\u{00A0}\u{00A0}\u{00A0}\u{00A0}");
            out_chars += 4;
        } else if ch == ' ' {
            let is_consecutive = (byte_i > 0 && bytes[byte_i - 1] == b' ')
                || (byte_i + 1 < bytes.len() && bytes[byte_i + 1] == b' ');
            if in_leading || is_consecutive {
                out.push('\u{00A0}');
            } else {
                out.push(' ');
            }
            out_chars += 1;
        } else {
            in_leading = false;
            out.push(ch);
            out_chars += 1;
        }
    }
    char_map.push(out_chars);
    let max_idx = char_map.len().saturating_sub(1);
    (out, Some(char_map), max_idx)
}

fn extract_code_lang_from_elem(node: &Handle) -> Option<SyntaxLang> {
    if let NodeData::Element { attrs, .. } = &node.data {
        let attrs_ref = attrs.borrow();
        let mut class_val: Option<&str> = None;
        let mut data_lang: Option<&str> = None;
        for a in attrs_ref.iter() {
            let l = a.name.local.as_ref();
            if class_val.is_none() && l.eq_ignore_ascii_case("class") {
                class_val = Some(a.value.as_ref());
            } else if data_lang.is_none()
                && (l.eq_ignore_ascii_case("data-lang") || l.eq_ignore_ascii_case("data-language"))
            {
                data_lang = Some(a.value.as_ref());
            }
        }
        if let Some(dl) = data_lang
            && let Some(lang) = parse_lang_hint(dl)
        {
            return Some(lang);
        }
        if let Some(cls) = class_val
            && let Some(lang) = parse_lang_from_class_attr(cls)
        {
            return Some(lang);
        }
    }
    None
}

fn extract_code_lang_from_pre(node: &Handle) -> Option<SyntaxLang> {
    if let Some(lang) = extract_code_lang_from_elem(node) {
        return Some(lang);
    }
    for child in node.children.borrow().iter() {
        if elem_tag_eq(child, "code")
            && let Some(lang) = extract_code_lang_from_elem(child)
        {
            return Some(lang);
        }
    }
    None
}

pub(super) fn emit_pre_code_block(
    node: &Handle,
    state: &mut DraftWalkState<'_>,
    css: &CssProps,
    ctx: &BlockContext,
    id: Option<&str>,
) {
    let explicit_lang = extract_code_lang_from_pre(node);
    let (raw_text, spans, inline_images, inline_kvgs, inline_maths) =
        collect_inline_with_opts(node, state, true, false);

    if !raw_text.is_empty() {
        let code_lang = explicit_lang.unwrap_or_else(|| detect_language(&raw_text));
        let has_author_colors = spans.iter().any(|sp| {
            sp.style
                .as_ref()
                .and_then(|s| s.rich.as_deref())
                .and_then(|r| r.text_color)
                .is_some()
        });

        // Split raw_text by '\n' into (start_char, end_char, slice), trimming a single trailing
        // empty line if raw_text ends with '\n'.
        let mut line_ranges: Vec<(usize, usize, &str)> = Vec::new();
        let mut line_byte_start = 0usize;
        let mut line_char_start = 0usize;
        let mut cur_char = 0usize;
        for (byte_idx, ch) in raw_text.char_indices() {
            if ch == '\n' {
                line_ranges.push((
                    line_char_start,
                    cur_char,
                    &raw_text[line_byte_start..byte_idx],
                ));
                line_byte_start = byte_idx + 1;
                cur_char += 1;
                line_char_start = cur_char;
            } else {
                cur_char += 1;
            }
        }
        if line_byte_start < raw_text.len() || line_ranges.is_empty() {
            line_ranges.push((line_char_start, cur_char, &raw_text[line_byte_start..]));
        }

        let mut box_rich = css.rich.as_deref().cloned().unwrap_or_default();
        if box_rich.bg_color.is_none() && box_rich.bg_gradient.is_none() {
            box_rich.bg_color = Some(0xFFF4_F4F4);
        }
        let has_any_border = box_rich.border_all.is_some()
            || box_rich.border_top.is_some()
            || box_rich.border_left.is_some()
            || box_rich.border_bottom.is_some()
            || box_rich.border_right.is_some();
        if !has_any_border {
            box_rich.border_all = Some(BorderStyleSpec {
                color: Some(0xFFCC_CCCC),
                style_sid: 328,
                width_pt_x10: 5, // 0.5pt
            });
        }
        if box_rich.padding_pt_x10.is_none() {
            box_rich.padding_pt_x10 = Some([60, 80, 60, 80]); // 6pt 8pt
        }
        box_rich.text_flow.white_space_nowrap = false;

        let box_style = StyleKey {
            font_size_milli: 1000,
            line_height_milli: 1000,
            margin_top_milli: css.margin_top_milli.unwrap_or(600),
            margin_bottom_milli: css.margin_bottom_milli.unwrap_or(600),
            margin_left_pct_x10: css.margin_left_pct_x10.unwrap_or(0),
            margin_right_pct_x10: css.margin_right_pct_x10.unwrap_or(0),
            rich: Some(Box::new(box_rich)),
            ..Default::default()
        };

        let line_text_color = css
            .rich
            .as_deref()
            .and_then(|r| r.text_color)
            .or(ctx.inherited_text_color)
            .or_else(|| {
                (!has_author_colors && code_lang != SyntaxLang::Plain).then_some(0xFF1F_2328)
            });
        let base_line_style = StyleKey {
            font_family_mono: true,
            font_size_milli: css.font_size_milli.unwrap_or(850),
            align: 1, // $34: $59 left (NEVER justified)
            line_height_milli: css.line_height_milli.unwrap_or(1200),
            margin_top_milli: 0,
            margin_bottom_milli: 0,
            text_indent_milli: None,
            rich: line_text_color.map(|c| {
                Box::new(RichCssProps {
                    text_color: Some(c),
                    ..Default::default()
                })
            }),
            ..Default::default()
        };

        let mut hl_state = HighlightState::default();
        let mut line_items = Vec::with_capacity(line_ranges.len());
        let mut span_cursor = 0usize;
        for (lc_start, lc_end, slice) in line_ranges {
            state.note_plain_text(slice, None);
            let (line_text, char_map_opt, max_idx) = format_code_line_preserving_spaces(slice);
            let map_idx = |i: usize| -> usize {
                match char_map_opt.as_deref() {
                    Some(cm) => cm[i],
                    None => i,
                }
            };
            let mut line_spans = Vec::new();
            if lc_end > lc_start {
                while span_cursor < spans.len()
                    && spans[span_cursor].offset + spans[span_cursor].len <= lc_start
                {
                    span_cursor += 1;
                }
                for sp in &spans[span_cursor..] {
                    if sp.offset >= lc_end {
                        break;
                    }
                    let sp_end = sp.offset + sp.len;
                    let ov_start = sp.offset.max(lc_start);
                    let ov_end = sp_end.min(lc_end);
                    if ov_start < ov_end {
                        let rel_s = ov_start - lc_start;
                        let rel_e = ov_end - lc_start;
                        let mapped_s = map_idx(rel_s);
                        let mapped_e = map_idx(rel_e);
                        if mapped_e > mapped_s {
                            let mut sp_style = sp.style.clone();
                            if let Some(ref mut sk) = sp_style
                                && sk.font_family_mono
                                && sk.bold == 0
                                && !sk.italic
                                && !sk.underline
                                && !sk.strikethrough
                                && sk.baseline == 0
                                && (sk.font_size_milli == 0
                                    || sk.font_size_milli == base_line_style.font_size_milli)
                                && sk.rich.is_none()
                            {
                                // Line already has monospace at the same size; omit redundant <code> span.
                                sp_style = None;
                            }
                            if sp_style.is_some() || sp.href.is_some() || sp.ruby_text.is_some() {
                                line_spans.push(InlineSpan {
                                    offset: mapped_s,
                                    len: mapped_e - mapped_s,
                                    style: sp_style,
                                    href: sp.href.clone(),
                                    is_note_ref: sp.is_note_ref,
                                    ruby_text: sp.ruby_text.clone(),
                                });
                            }
                        }
                    }
                }
            }
            if !has_author_colors && code_lang != SyntaxLang::Plain {
                let hl_spans = highlight_line(slice, code_lang, &mut hl_state);
                if line_spans.is_empty() && !slice.is_empty() {
                    for hs in hl_spans {
                        if hs.kind.is_default_ink() {
                            continue;
                        }
                        let end_idx = (hs.start + hs.len).min(max_idx);
                        let start_idx = hs.start.min(end_idx);
                        let mapped_s = map_idx(start_idx);
                        let mapped_e = map_idx(end_idx);
                        if mapped_e > mapped_s {
                            let ts = hs.kind.style();
                            let token_style = StyleKey {
                                font_family_mono: true,
                                bold: if ts.bold { 1 } else { 0 }, // $13: $361
                                italic: ts.italic,                 // $12: $382
                                is_inline: true,
                                rich: Some(Box::new(RichCssProps {
                                    text_color: Some(ts.argb),
                                    ..Default::default()
                                })),
                                ..Default::default()
                            };
                            line_spans.push(InlineSpan {
                                offset: mapped_s,
                                len: mapped_e - mapped_s,
                                style: Some(token_style),
                                href: None,
                                is_note_ref: false,
                                ruby_text: None,
                            });
                        }
                    }
                }
            }
            let mut line_style = base_line_style.clone();
            promote_full_block_span(&mut line_style, &mut line_spans, &line_text);
            line_items.push(DraftItem::Text {
                id: None,
                text: line_text,
                style: line_style,
                heading_level: None,
                spans: line_spans,
                footnote_role: None,
                is_sidebar: false,
                is_caption: false,
            });
        }

        state.items.push(DraftItem::Container {
            id: id.filter(|s| !s.is_empty()).map(str::to_owned),
            style: box_style,
            is_sidebar: ctx.in_sidebar && !ctx.sidebar_tagged_by_ancestor,
            footnote_role: if ctx.footnote_tagged_by_ancestor {
                None
            } else {
                ctx.footnote_role
            },
            items: line_items,
        });
    }

    let had_text = !raw_text.is_empty();
    for (src, alt, img_id, img_css) in inline_images {
        emit_image(
            &src,
            &alt,
            img_id.as_deref().or(if !had_text { id } else { None }),
            &img_css,
            state,
        );
    }
    for (drawing, svg_id, svg_css) in inline_kvgs {
        emit_kvg_drawing(
            drawing,
            svg_id.as_deref().or(if !had_text { id } else { None }),
            &svg_css,
            state,
        );
    }
    for (block, math_id, math_css) in inline_maths {
        emit_mathml_block(
            block,
            math_id.as_deref().or(if !had_text { id } else { None }),
            &math_css,
            state,
        );
    }
}
