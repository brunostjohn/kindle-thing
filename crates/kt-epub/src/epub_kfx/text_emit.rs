use super::css_parse::CssProps;
use super::inline_accum::{
    InlineImage, InlineKvg, InlineMath, InlineSegment, collect_inline_segments,
};
use super::style_key::StyleKey;
use super::tables_media::{emit_image, emit_kvg_drawing, emit_mathml_block};
use super::types::{BlockContext, DraftItem, DraftWalkState, InlineSpan};
use crate::epub_rich::merge_rich_css_opt;
use markup5ever_rcdom::Handle;

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_text_block(
    node: &Handle,
    state: &mut DraftWalkState<'_>,
    css: &CssProps,
    ctx: &BlockContext,
    heading_level: Option<u8>,
    preserve_ws: bool,
    is_caption: bool,
    id: Option<&str>,
) {
    let (segments, inline_images, inline_kvgs, inline_maths) =
        collect_inline_segments(node, state, preserve_ws);
    emit_assembled_segments(
        segments,
        inline_images,
        inline_kvgs,
        inline_maths,
        state,
        css,
        ctx,
        heading_level,
        preserve_ws,
        is_caption,
        id,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_assembled_segments(
    segments: Vec<InlineSegment>,
    inline_images: Vec<InlineImage>,
    inline_kvgs: Vec<InlineKvg>,
    inline_maths: Vec<InlineMath>,
    state: &mut DraftWalkState<'_>,
    css: &CssProps,
    ctx: &BlockContext,
    heading_level: Option<u8>,
    preserve_ws: bool,
    is_caption: bool,
    id: Option<&str>,
) {
    let mut emitted_any = false;
    let mut emitted_first_text = false;

    for seg in segments {
        match seg {
            InlineSegment::Text { text, spans } => {
                if text.is_empty() {
                    continue;
                }
                let seg_id = if !emitted_any {
                    emitted_any = true;
                    id
                } else {
                    None
                };
                if !emitted_first_text {
                    emitted_first_text = true;
                    emit_assembled_text_and_images(
                        text,
                        spans,
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        state,
                        css,
                        ctx,
                        heading_level,
                        preserve_ws,
                        is_caption,
                        seg_id,
                    );
                } else {
                    let mut cont_css = css.clone();
                    cont_css.first_line_small_caps = false;
                    cont_css.text_indent_milli = Some(0);
                    if let Some(ref mut r) = cont_css.rich {
                        r.dropcap_lines = None;
                        r.dropcap_chars = None;
                    }
                    emit_assembled_text_and_images(
                        text,
                        spans,
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        state,
                        &cont_css,
                        ctx,
                        heading_level,
                        preserve_ws,
                        is_caption,
                        seg_id,
                    );
                }
            }
            InlineSegment::MathBlock(block, math_id, math_css) => {
                let eff_id = math_id.as_deref().or_else(|| {
                    if !emitted_any {
                        emitted_any = true;
                        id
                    } else {
                        None
                    }
                });
                emit_mathml_block(block, eff_id, &math_css, state);
            }
        }
    }

    for (src, alt, img_id, img_css) in inline_images {
        emit_image(
            &src,
            &alt,
            img_id.as_deref().or(if !emitted_any { id } else { None }),
            &img_css,
            state,
        );
    }
    for (drawing, svg_id, svg_css) in inline_kvgs {
        emit_kvg_drawing(
            drawing,
            svg_id.as_deref().or(if !emitted_any { id } else { None }),
            &svg_css,
            state,
        );
    }
    for (block, math_id, math_css) in inline_maths {
        emit_mathml_block(
            block,
            math_id.as_deref().or(if !emitted_any { id } else { None }),
            &math_css,
            state,
        );
    }
}

pub(super) fn promote_full_block_span(
    style: &mut StyleKey,
    spans: &mut Vec<InlineSpan>,
    text: &str,
) {
    if spans.len() != 1 {
        return;
    }
    let sp = &spans[0];
    if sp.href.is_some()
        || sp.is_note_ref
        || sp.ruby_text.is_some()
        || sp.offset != 0
        || sp.len != text.chars().count()
    {
        return;
    }
    let Some(ref inline) = sp.style else {
        return;
    };
    if inline.baseline != 0 {
        return;
    }
    if inline.italic {
        style.italic = true;
    }
    if inline.bold != 0 {
        style.bold = inline.bold;
    }
    if inline.underline {
        style.underline = true;
    }
    if inline.strikethrough {
        style.strikethrough = true;
    }
    if inline.font_family_mono {
        style.font_family_mono = true;
    }
    if inline.font_size_milli > 0 {
        style.font_size_milli = inline.font_size_milli;
    }
    merge_rich_css_opt(&mut style.rich, inline.rich.as_deref());
    spans.clear();
}

#[allow(clippy::too_many_arguments)]
fn emit_assembled_text_and_images(
    text: String,
    mut spans: Vec<InlineSpan>,
    inline_images: Vec<InlineImage>,
    inline_kvgs: Vec<InlineKvg>,
    inline_maths: Vec<InlineMath>,
    state: &mut DraftWalkState<'_>,
    css: &CssProps,
    ctx: &BlockContext,
    heading_level: Option<u8>,
    preserve_ws: bool,
    is_caption: bool,
    id: Option<&str>,
) {
    let had_text = !text.is_empty();

    if had_text {
        let mut style = StyleKey {
            font_size_milli: 1000,
            line_height_milli: 1000,
            ..Default::default()
        };

        if let Some(lvl) = heading_level {
            style.bold = 1;
            style.keep_with_next = true;
            style.font_size_milli = match lvl {
                1 => 2000,
                2 => 1500,
                3 => 1250,
                4 => 1100,
                _ => 1000,
            };
            style.margin_top_milli = 833;
            style.margin_bottom_milli = 558;
        } else if preserve_ws {
            style.font_family_mono = true;
            style.margin_top_milli = 833;
            style.margin_bottom_milli = 833;
        } else if is_caption {
            style.italic = true;
            style.font_size_milli = 900;
            style.align = 3;
            style.margin_bottom_milli = 600;
        } else if ctx.list_depth > 0 {
            style.margin_bottom_milli = 160;
        } else {
            style.margin_bottom_milli = 417;
        }

        if ctx.in_blockquote {
            style.margin_left_pct_x10 = 62;
            style.margin_right_pct_x10 = 62;
            style.margin_top_milli = 833;
            style.margin_bottom_milli = 833;
        }
        if let Some(a) = css.align.or(ctx.inherited_align) {
            style.align = a;
        }
        if css.italic.unwrap_or(ctx.inherited_italic) {
            style.italic = true;
        }
        if let Some(b) = css.bold {
            if b {
                style.bold = if heading_level.is_some() { 1 } else { 2 };
            } else if heading_level.is_none() {
                style.bold = 0;
            }
        } else if ctx.inherited_bold && heading_level.is_none() {
            style.bold = 2;
        }
        if css.mono == Some(true) {
            style.font_family_mono = true;
        }
        if css.underline == Some(true) {
            style.underline = true;
        }
        if css.strike == Some(true) {
            style.strikethrough = true;
        }
        if let Some(indent) = css.text_indent_milli {
            style.text_indent_milli = Some(indent);
        }
        if let Some(mt) = css.margin_top_milli {
            style.margin_top_milli = mt;
        }
        if let Some(mb) = css.margin_bottom_milli {
            style.margin_bottom_milli = mb;
        }
        if let Some(ml) = css.margin_left_pct_x10 {
            style.margin_left_pct_x10 = ml;
        }
        if let Some(mr) = css.margin_right_pct_x10 {
            style.margin_right_pct_x10 = mr;
        }
        if let Some(fs) = css.font_size_milli {
            style.font_size_milli = fs;
        }
        if let Some(lh) = css.line_height_milli {
            style.line_height_milli = lh;
        }
        if css.first_line_small_caps {
            style.first_line_small_caps = true;
        }
        merge_rich_css_opt(&mut style.rich, css.rich.as_deref());
        if let Some(c) = ctx.inherited_text_color
            && style.rich.as_deref().and_then(|r| r.text_color).is_none()
        {
            style.rich_mut().text_color = Some(c);
        }
        if let Some(sh) = ctx.inherited_text_shadow
            && style.rich.as_deref().and_then(|r| r.text_shadow).is_none()
        {
            style.rich_mut().text_shadow = Some(sh);
        }
        if !style.font_family_mono
            && let Some(ref fam) = ctx.inherited_font_family
            && style
                .rich
                .as_deref()
                .and_then(|r| r.font_family_custom.as_ref())
                .is_none()
        {
            style.rich_mut().font_family_custom = Some(fam.clone());
        }
        if let Some(dir_sid) = ctx.dir_sid
            && style
                .rich
                .as_deref()
                .and_then(|r| r.direction_sid)
                .is_none()
        {
            style.rich_mut().direction_sid = Some(dir_sid);
        }
        if let Some(bu) = ctx.inherited_bidi_unicode_sid
            && style
                .rich
                .as_deref()
                .and_then(|r| r.bidi_unicode_sid)
                .is_none()
        {
            style.rich_mut().bidi_unicode_sid = Some(bu);
        }
        if let Some(wm) = ctx.inherited_writing_mode_sid
            && style
                .rich
                .as_deref()
                .and_then(|r| r.writing_mode_sid)
                .is_none()
        {
            style.rich_mut().writing_mode_sid = Some(wm);
        }
        if let Some(h) = ctx.inherited_hyphens
            && style.rich.as_deref().and_then(|r| r.hyphens).is_none()
        {
            style.rich_mut().hyphens = Some(h);
        }
        if heading_level.is_none() {
            promote_full_block_span(&mut style, &mut spans, &text);
        }

        // Typographic drop-cap sanity guard
        if style
            .rich
            .as_deref()
            .and_then(|r| r.dropcap_lines)
            .is_some()
        {
            let trimmed = text.trim();
            let first_ok = trimmed.chars().next().is_some_and(char::is_alphabetic);
            let is_prefix = trimmed.starts_with("Figure ")
                || trimmed.starts_with("Fig. ")
                || trimmed.starts_with("Table ")
                || trimmed.starts_with("Listing ")
                || trimmed.starts_with("Title:")
                || trimmed.starts_with("Author:");
            let too_short = !state.auto_drop_caps && trimmed.chars().count() < 140;
            if is_caption
                || heading_level.is_some()
                || matches!(style.align, 2 | 3)
                || style.italic
                || style.bold >= 2
                || trimmed.ends_with(':')
                || !first_ok
                || is_prefix
                || too_short
            {
                let r = style.rich_mut();
                r.dropcap_lines = None;
                r.dropcap_chars = None;
            }
        }

        state.note_plain_text(&text, heading_level);
        state.items.push(DraftItem::Text {
            id: id.map(str::to_owned),
            text,
            style,
            heading_level,
            spans,
            footnote_role: if ctx.footnote_tagged_by_ancestor {
                None
            } else {
                ctx.footnote_role
            },
            is_sidebar: ctx.in_sidebar && !ctx.sidebar_tagged_by_ancestor,
            is_caption,
        });
    }

    // Emit any images, vector SVGs, or MathML formulas embedded inside this paragraph/div/figure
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
