use super::css_parse::CssProps;
use super::css_sheet::elem_attr;
use super::inline_accum::InlineAccum;
use super::inline_math::mathml_has_2d_layout;
use super::inline_walk::walk_inline_nodes;
use super::style_key::StyleKey;
use super::text_emit::emit_assembled_segments;
use super::types::{BlockContext, DraftItem, DraftWalkState};
use crate::epub_rich::{FootnoteRole, RichCssProps, with_ascii_lower};
use crate::kfx_extras::ListStyleKind;
use markup5ever_rcdom::{Handle, NodeData};

pub(super) const MAX_LIST_NESTING: usize = 16;
pub(super) const MAX_CONTAINER_NESTING: usize = 12;

pub(super) fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "html"
            | "body"
            | "p"
            | "div"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "aside"
            | "main"
            | "nav"
            | "blockquote"
            | "ul"
            | "ol"
            | "dl"
            | "dt"
            | "dd"
            | "pre"
            | "hr"
            | "table"
            | "figure"
            | "figcaption"
            | "math"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
    )
}

pub(super) fn is_block_node(node: &Handle) -> bool {
    if let NodeData::Element { name, .. } = &node.data {
        let tag = name.local.as_ref();
        if tag.eq_ignore_ascii_case("math") {
            let is_explicit_inline =
                elem_attr(node, "display").is_some_and(|d| d.trim().eq_ignore_ascii_case("inline"));
            if is_explicit_inline && !mathml_has_2d_layout(node) {
                return false;
            }
            return true;
        }
        with_ascii_lower(tag, is_block_tag)
    } else {
        false
    }
}

pub(super) fn is_skip_metadata_tag(tag: &str) -> bool {
    matches!(
        tag,
        "head" | "script" | "style" | "title" | "meta" | "link" | "noscript"
    )
}

pub(super) fn flush_inline_run(
    nodes: &[Handle],
    state: &mut DraftWalkState<'_>,
    css: &CssProps,
    ctx: &BlockContext,
    id: Option<&str>,
) {
    if nodes.is_empty() {
        return;
    }
    let mut acc = InlineAccum::new(false, false, true);
    for n in nodes {
        // Record empty anchor/span IDs encountered in inline runs onto the flushed block
        if let Some(nid) = elem_attr(n, "id")
            && !nid.is_empty()
        {
            state.items.push(DraftItem::PendingId(nid));
        }
    }
    walk_inline_nodes(nodes, state, &mut acc);
    let (segments, images, kvgs, maths) = acc.finish_segments();
    emit_assembled_segments(
        segments, images, kvgs, maths, state, css, ctx, None, false, false, id,
    );
}

pub(super) fn has_box_styling(css: &CssProps) -> bool {
    let Some(r) = css.rich.as_deref() else {
        return false;
    };
    r.bg_color.is_some()
        || r.bg_gradient.is_some()
        || r.background_image_href.is_some()
        || r.border_all.is_some()
        || r.border_top.is_some()
        || r.border_left.is_some()
        || r.border_bottom.is_some()
        || r.border_right.is_some()
        || r.border_radius_pt_x10.is_some_and(|rad| rad > 0)
        || r.box_shadow.is_some()
        || r.padding_pt_x10.is_some_and(|p| p.iter().any(|&v| v > 0))
        || r.break_inside.is_some()
        || r.float_sid.is_some()
        || r.clear_sid.is_some()
        || r.direction_sid.is_some()
        || r.writing_mode_sid.is_some()
}

pub(super) fn propagate_inheritable_css(css: &CssProps, ctx: &mut BlockContext) {
    if css.align.is_some() {
        ctx.inherited_align = css.align;
    }
    if let Some(it) = css.italic {
        ctx.inherited_italic = it;
    }
    if let Some(b) = css.bold {
        ctx.inherited_bold = b;
    }
    if let Some(r) = css.rich.as_deref() {
        if let Some(c) = r.text_color {
            ctx.inherited_text_color = Some(c);
        }
        if let Some(sh) = r.text_shadow {
            ctx.inherited_text_shadow = Some(sh);
        }
        if let Some(ref fam) = r.font_family_custom {
            ctx.inherited_font_family = Some(fam.clone());
        }
        if let Some(d) = r.direction_sid {
            ctx.dir_sid = Some(d);
        }
        if let Some(wm) = r.writing_mode_sid {
            ctx.inherited_writing_mode_sid = Some(wm);
        }
        if let Some(bu) = r.bidi_unicode_sid {
            ctx.inherited_bidi_unicode_sid = Some(bu);
        }
        if let Some(h) = r.hyphens {
            ctx.inherited_hyphens = Some(h);
        }
    }
}

pub(super) fn build_container_style(
    css: &CssProps,
    parent_ctx: &BlockContext,
    is_blockquote: bool,
) -> StyleKey {
    let mut style = StyleKey {
        font_size_milli: css.font_size_milli.unwrap_or(1000),
        line_height_milli: css.line_height_milli.unwrap_or(1000),
        align: css.align.unwrap_or(0),
        italic: css.italic.unwrap_or(false),
        bold: if css.bold == Some(true) { 2 } else { 0 },
        font_family_mono: css.mono == Some(true),
        underline: css.underline == Some(true),
        strikethrough: css.strike == Some(true),
        margin_top_milli: css
            .margin_top_milli
            .unwrap_or(if is_blockquote { 833 } else { 0 }),
        margin_bottom_milli: css
            .margin_bottom_milli
            .unwrap_or(if is_blockquote { 833 } else { 0 }),
        margin_left_pct_x10: css
            .margin_left_pct_x10
            .unwrap_or(if is_blockquote { 62 } else { 0 }),
        margin_right_pct_x10: css.margin_right_pct_x10.unwrap_or(if is_blockquote {
            62
        } else {
            0
        }),
        rich: css.rich.clone(),
        ..Default::default()
    };
    if let Some(c) = parent_ctx.inherited_text_color
        && style.rich.as_deref().and_then(|r| r.text_color).is_none()
    {
        style.rich_mut().text_color = Some(c);
    }
    if !style.font_family_mono
        && let Some(ref fam) = parent_ctx.inherited_font_family
        && style
            .rich
            .as_deref()
            .and_then(|r| r.font_family_custom.as_ref())
            .is_none()
    {
        style.rich_mut().font_family_custom = Some(fam.clone());
    }
    style
}

pub(super) enum WalkTask {
    VisitBlock {
        node: Handle,
        ctx: BlockContext,
    },
    FlushInline {
        nodes: Vec<Handle>,
        css: CssProps,
        ctx: BlockContext,
    },
    StartListItem {
        li_node: Handle,
        li_id: Option<String>,
        li_ctx: BlockContext,
    },
    FinishListItem {
        li_id: Option<String>,
        saved_items: Vec<DraftItem>,
    },
    FinishList {
        id: Option<String>,
        ordered: bool,
        depth: usize,
        list_style_kind: Option<ListStyleKind>,
        rich: Option<Box<RichCssProps>>,
    },
    FinishContainer {
        id: Option<String>,
        style: StyleKey,
        is_sidebar: bool,
        footnote_role: Option<FootnoteRole>,
        saved_items: Vec<DraftItem>,
    },
}

pub(super) fn push_mixed_children(
    node: &Handle,
    css: &CssProps,
    ctx: &BlockContext,
    tasks: &mut Vec<WalkTask>,
) {
    let mut ordered: Vec<WalkTask> = Vec::new();
    let mut inline_buf: Vec<Handle> = Vec::new();
    for child in node.children.borrow().iter() {
        if is_block_node(child) {
            if !inline_buf.is_empty() {
                ordered.push(WalkTask::FlushInline {
                    nodes: std::mem::take(&mut inline_buf),
                    css: css.clone(),
                    ctx: ctx.clone(),
                });
            }
            ordered.push(WalkTask::VisitBlock {
                node: child.clone(),
                ctx: ctx.clone(),
            });
        } else {
            // Skip metadata/script/style elements inside containers
            if let NodeData::Element { name, .. } = &child.data
                && with_ascii_lower(name.local.as_ref(), is_skip_metadata_tag)
            {
                continue;
            }
            inline_buf.push(child.clone());
        }
    }
    if !inline_buf.is_empty() {
        ordered.push(WalkTask::FlushInline {
            nodes: inline_buf,
            css: css.clone(),
            ctx: ctx.clone(),
        });
    }
    for task in ordered.into_iter().rev() {
        tasks.push(task);
    }
}
