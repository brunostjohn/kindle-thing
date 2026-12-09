use super::code_blocks::emit_pre_code_block;
use super::css_parse::CssProps;
use super::css_sheet::{ClassesBuf, collect_plain_text, elem_attr, elem_tag_eq};
use super::dom_helpers::{
    MAX_CONTAINER_NESTING, MAX_LIST_NESTING, WalkTask, build_container_style, flush_inline_run,
    has_box_styling, is_skip_metadata_tag, propagate_inheritable_css, push_mixed_children,
};
use super::style_key::StyleKey;
use super::tables_media::{
    emit_image, emit_kvg_drawing, emit_mathml_block, emit_table, find_svg_image_href,
};
use super::text_emit::emit_text_block;
use super::types::{BlockContext, DraftItem, DraftListItem, DraftWalkState};
use crate::epub_rich::{classify_footnote_target, contains_ascii_ignore_case, with_ascii_lower};
use crate::kfx_extras::list_style_from_html_type;
use kt_core::text::collapse_whitespace;
use kt_core::zip_util::resolve_zip_relative;
use kt_kvg::{compile_mathml_dom, compile_svg_dom};
use markup5ever_rcdom::{Handle, NodeData};

#[derive(Default)]
struct BlockAttrs<'a> {
    id: Option<&'a str>,
    class: Option<&'a str>,
    inline_style: Option<&'a str>,
    epub_type: Option<&'a str>,
    ty: Option<&'a str>,
    role: Option<&'a str>,
    dir: Option<&'a str>,
    kindle_bg: Option<&'a str>,
    data_bg: Option<&'a str>,
    src: Option<&'a str>,
    alt: Option<&'a str>,
}

fn extract_block_attrs(attrs: &[html5ever::Attribute]) -> BlockAttrs<'_> {
    let mut out = BlockAttrs::default();
    for a in attrs {
        let local = a.name.local.as_ref();
        let val: &str = &a.value;
        if out.id.is_none() && local.eq_ignore_ascii_case("id") {
            out.id = Some(val);
        } else if out.class.is_none() && local.eq_ignore_ascii_case("class") {
            out.class = Some(val);
        } else if out.inline_style.is_none() && local.eq_ignore_ascii_case("style") {
            out.inline_style = Some(val);
        } else if out.epub_type.is_none() && local.eq_ignore_ascii_case("epub:type") {
            out.epub_type = Some(val);
        } else if out.ty.is_none() && local.eq_ignore_ascii_case("type") {
            out.ty = Some(val);
        } else if out.role.is_none() && local.eq_ignore_ascii_case("role") {
            out.role = Some(val);
        } else if out.dir.is_none() && local.eq_ignore_ascii_case("dir") {
            out.dir = Some(val);
        } else if out.kindle_bg.is_none() && local.eq_ignore_ascii_case("data-kindle-bg") {
            out.kindle_bg = Some(val);
        } else if out.data_bg.is_none() && local.eq_ignore_ascii_case("data-bg-image") {
            out.data_bg = Some(val);
        } else if out.src.is_none() && local.eq_ignore_ascii_case("src") {
            out.src = Some(val);
        } else if out.alt.is_none() && local.eq_ignore_ascii_case("alt") {
            out.alt = Some(val);
        }
    }
    out
}

pub(super) fn walk_dom_blocks(
    root: &Handle,
    state: &mut DraftWalkState<'_>,
    root_ctx: BlockContext,
) {
    let mut tasks: Vec<WalkTask> = vec![WalkTask::VisitBlock {
        node: root.clone(),
        ctx: root_ctx,
    }];
    let mut list_stack: Vec<Vec<DraftListItem>> = Vec::new();

    while let Some(task) = tasks.pop() {
        match task {
            WalkTask::FlushInline { nodes, css, ctx } => {
                flush_inline_run(&nodes, state, &css, &ctx, None);
            }
            WalkTask::StartListItem {
                li_node,
                li_id,
                li_ctx,
            } => {
                let saved_items = std::mem::take(&mut state.items);
                tasks.push(WalkTask::FinishListItem { li_id, saved_items });
                push_mixed_children(&li_node, &CssProps::default(), &li_ctx, &mut tasks);
            }
            WalkTask::FinishListItem { li_id, saved_items } => {
                let children = std::mem::replace(&mut state.items, saved_items);
                if let Some(cur_list) = list_stack.last_mut() {
                    cur_list.push(DraftListItem {
                        id: li_id,
                        children,
                    });
                }
            }
            WalkTask::FinishList {
                id,
                ordered,
                depth,
                list_style_kind,
                rich,
            } => {
                let list_items = list_stack.pop().unwrap_or_default();
                if !list_items.is_empty() {
                    state.items.push(DraftItem::List {
                        id,
                        ordered,
                        depth,
                        list_style_kind,
                        rich,
                        items: list_items,
                    });
                }
            }
            WalkTask::FinishContainer {
                id,
                style,
                is_sidebar,
                footnote_role,
                saved_items,
            } => {
                let children = std::mem::replace(&mut state.items, saved_items);
                if !children.is_empty() {
                    state.items.push(DraftItem::Container {
                        id,
                        style,
                        is_sidebar,
                        footnote_role,
                        items: children,
                    });
                } else if let Some(cid) = id {
                    state.items.push(DraftItem::PendingId(cid));
                }
            }
            WalkTask::VisitBlock { node, ctx } => match &node.data {
                NodeData::Document => {
                    push_mixed_children(&node, &CssProps::default(), &ctx, &mut tasks);
                }
                NodeData::Element { name, attrs, .. } => {
                    let tag_buf = name.local.as_ref();
                    if with_ascii_lower(tag_buf, is_skip_metadata_tag) {
                        continue;
                    }

                    let attrs_ref = attrs.borrow();
                    let ba = extract_block_attrs(&attrs_ref);

                    let mut classes_buf = ClassesBuf::from_attr(ba.class);
                    let is_p = tag_buf.eq_ignore_ascii_case("p");
                    let auto_lead_candidate = is_p
                        && state.auto_drop_caps
                        && state.just_saw_heading
                        && !ctx.in_blockquote
                        && !ctx.in_figure
                        && !ctx.in_sidebar
                        && ctx.footnote_role.is_none()
                        && ctx.list_depth == 0;
                    if auto_lead_candidate && !classes_buf.as_slice().contains(&"chapter-lead") {
                        classes_buf.push("chapter-lead");
                    }
                    let classes = classes_buf.as_slice();
                    let epub_type = ba.epub_type.or(ba.ty);

                    let mut css = with_ascii_lower(tag_buf, |tag| {
                        state
                            .sheet
                            .resolve(tag, classes, ba.id, ba.inline_style, &state.doc_path)
                    });
                    if css.display_none {
                        continue;
                    }

                    // Register CSS `background-image: url(...)` paths for Phase 2 parallel transcoding
                    if let Some(bg_zip) = css
                        .rich
                        .as_deref()
                        .and_then(|r| r.background_image_href.as_deref())
                    {
                        state.referenced_images.push(bg_zip.to_owned());
                    }

                    // Inherit HTML dir="rtl" / "ltr"
                    let mut local_ctx = ctx.clone();
                    if let Some(dir) = ba.dir {
                        let d = dir.trim();
                        if d.eq_ignore_ascii_case("rtl") {
                            local_ctx.dir_sid = Some(375);
                            css.rich_mut().direction_sid = Some(375);
                        } else if d.eq_ignore_ascii_case("ltr") {
                            local_ctx.dir_sid = Some(376);
                            css.rich_mut().direction_sid = Some(376);
                        }
                    }

                    // Track writing modes for $585 language / mixed writing features
                    if let Some(wm) = css.rich.as_deref().and_then(|r| r.writing_mode_sid) {
                        if wm == 558 || wm == 559 {
                            state.has_vertical_writing = true;
                        } else if wm == 557 {
                            state.has_horizontal_writing = true;
                        }
                    }

                    // Check for Illustrated Layout background trigger attribute (`data-kindle-bg="..."`).
                    if let Some(bg_href) = ba
                        .kindle_bg
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| ba.data_bg.filter(|s| !s.trim().is_empty()))
                    {
                        let resolved = resolve_zip_relative(&state.doc_path, bg_href.trim());
                        state.referenced_images.push(resolved.clone());
                        state.items.push(DraftItem::PendingBg(resolved));
                    }

                    // Classify sidebar / footnote target containers
                    let is_sidebar_attr = epub_type
                        .is_some_and(|t| contains_ascii_ignore_case(t, "sidebar"))
                        || ba
                            .role
                            .is_some_and(|r| r.eq_ignore_ascii_case("complementary"))
                        || classes
                            .iter()
                            .any(|c| contains_ascii_ignore_case(c, "sidebar"));
                    if is_sidebar_attr {
                        local_ctx.in_sidebar = true;
                    } else if local_ctx.footnote_role.is_none()
                        && let Some(fn_role) =
                            classify_footnote_target(tag_buf, epub_type, ba.role, classes, ba.id)
                    {
                        local_ctx.footnote_role = Some(fn_role);
                        state.has_footnotes = true;
                    }

                    with_ascii_lower(tag_buf, |tag| match tag {
                        "html" | "body" | "figure" | "nav" | "dl" => {
                            if let Some(id_val) = ba.id.filter(|s| !s.is_empty()) {
                                state.items.push(DraftItem::PendingId(id_val.to_owned()));
                            }
                            if let Some(wm) = css.rich.as_deref().and_then(|r| r.writing_mode_sid)
                                && (tag == "body"
                                    || (tag == "html" && state.body_writing_mode_sid.is_none()))
                            {
                                state.body_writing_mode_sid = Some(wm);
                            }
                            let mut child_ctx = local_ctx;
                            if tag == "figure" {
                                child_ctx.in_figure = true;
                            }
                            propagate_inheritable_css(&css, &mut child_ctx);
                            push_mixed_children(&node, &css, &child_ctx, &mut tasks);
                        }
                        "div" | "aside" | "section" | "article" | "blockquote" | "header"
                        | "footer" | "main" => {
                            let is_blockquote = tag == "blockquote";
                            if is_blockquote {
                                state.just_saw_heading = false;
                            }
                            let mut child_ctx = local_ctx;
                            propagate_inheritable_css(&css, &mut child_ctx);

                            let should_wrap = child_ctx.container_depth < MAX_CONTAINER_NESTING
                                && has_box_styling(&css);

                            if should_wrap {
                                let container_is_sidebar = !ctx.in_sidebar && child_ctx.in_sidebar;
                                let container_footnote_role = if ctx.footnote_role.is_none() {
                                    child_ctx.footnote_role
                                } else {
                                    None
                                };
                                if container_is_sidebar {
                                    child_ctx.sidebar_tagged_by_ancestor = true;
                                }
                                if container_footnote_role.is_some() {
                                    child_ctx.footnote_tagged_by_ancestor = true;
                                }
                                child_ctx.container_depth += 1;

                                let is_styled_callout_box = css.align.is_none()
                                    && child_ctx.inherited_align.is_none()
                                    && child_ctx.dir_sid != Some(375)
                                    && !is_blockquote
                                    && css.rich.as_deref().is_some_and(|r| {
                                        r.bg_cover != Some(true)
                                            && (r.bg_color.is_some()
                                                || r.bg_gradient.is_some()
                                                || r.border_all.is_some()
                                                || r.border_top.is_some()
                                                || r.border_left.is_some()
                                                || r.border_bottom.is_some()
                                                || r.border_right.is_some()
                                                || r.padding_pt_x10
                                                    .is_some_and(|p| p.iter().any(|&v| v > 0)))
                                    });
                                let mut box_style =
                                    build_container_style(&css, &ctx, is_blockquote);
                                if is_styled_callout_box {
                                    box_style.align = 1;
                                    child_ctx.inherited_align = Some(1);
                                }
                                let saved_items = std::mem::take(&mut state.items);
                                tasks.push(WalkTask::FinishContainer {
                                    id: ba.id.filter(|s| !s.is_empty()).map(str::to_owned),
                                    style: box_style,
                                    is_sidebar: container_is_sidebar,
                                    footnote_role: container_footnote_role,
                                    saved_items,
                                });
                                push_mixed_children(
                                    &node,
                                    &CssProps::default(),
                                    &child_ctx,
                                    &mut tasks,
                                );
                            } else {
                                if is_blockquote {
                                    child_ctx.in_blockquote = true;
                                }
                                if let Some(id_val) = ba.id.filter(|s| !s.is_empty()) {
                                    state.items.push(DraftItem::PendingId(id_val.to_owned()));
                                }
                                push_mixed_children(&node, &css, &child_ctx, &mut tasks);
                            }
                        }
                        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                            let level = tag.as_bytes()[1] - b'0';
                            let before_len = state.items.len();
                            emit_text_block(
                                &node,
                                state,
                                &css,
                                &local_ctx,
                                Some(level),
                                false,
                                false,
                                ba.id,
                            );
                            if state.items.len() > before_len {
                                state.just_saw_heading = level <= 2;
                            }
                        }
                        "figcaption" => {
                            let mut cap_text = String::new();
                            collect_plain_text(&node, &mut cap_text);
                            let clean_cap = collapse_whitespace(&cap_text);
                            let saved = std::mem::take(&mut state.items);
                            emit_text_block(
                                &node, state, &css, &local_ctx, None, false, true, ba.id,
                            );
                            let cap_items = std::mem::replace(&mut state.items, saved);
                            if !cap_items.is_empty() {
                                state.items.push(DraftItem::Figcaption {
                                    clean_cap,
                                    items: cap_items,
                                });
                            }
                        }
                        "p" | "dt" | "dd" => {
                            let before_len = state.items.len();
                            emit_text_block(
                                &node, state, &css, &local_ctx, None, false, false, ba.id,
                            );
                            if state.items.len() > before_len {
                                state.just_saw_heading = false;
                            }
                        }
                        "pre" => {
                            state.just_saw_heading = false;
                            emit_pre_code_block(&node, state, &css, &local_ctx, ba.id);
                        }
                        "hr" => {
                            state.items.push(DraftItem::Hr {
                                id: ba.id.map(str::to_owned),
                                style: StyleKey {
                                    margin_top_milli: 833,
                                    margin_bottom_milli: 833,
                                    rich: css.rich,
                                    ..Default::default()
                                },
                            });
                        }
                        "ul" | "ol" => {
                            if local_ctx.list_depth >= MAX_LIST_NESTING {
                                push_mixed_children(&node, &css, &local_ctx, &mut tasks);
                                return;
                            }
                            let ordered = tag == "ol";
                            let list_style_kind = css
                                .rich
                                .as_deref()
                                .and_then(|r| r.list_style_type)
                                .or_else(|| {
                                    if ordered {
                                        ba.ty.and_then(list_style_from_html_type)
                                    } else {
                                        None
                                    }
                                });
                            let mut li_ctx = local_ctx.clone();
                            li_ctx.list_depth = local_ctx.list_depth + 1;
                            let li_children: Vec<Handle> = node
                                .children
                                .borrow()
                                .iter()
                                .filter(|c| elem_tag_eq(c, "li"))
                                .cloned()
                                .collect();
                            list_stack.push(Vec::new());
                            tasks.push(WalkTask::FinishList {
                                id: ba.id.map(str::to_owned),
                                ordered,
                                depth: local_ctx.list_depth,
                                list_style_kind,
                                rich: css.rich,
                            });
                            let mut li_tasks: Vec<WalkTask> = Vec::with_capacity(li_children.len());
                            for li_node in li_children {
                                let li_id = elem_attr(&li_node, "id");
                                li_tasks.push(WalkTask::StartListItem {
                                    li_node,
                                    li_id,
                                    li_ctx: li_ctx.clone(),
                                });
                            }
                            for t in li_tasks.into_iter().rev() {
                                tasks.push(t);
                            }
                        }
                        "img" => {
                            if let Some(src) = ba.src {
                                let alt = ba.alt.unwrap_or("");
                                emit_image(src, alt, ba.id, &css, state);
                            }
                        }
                        "svg" => {
                            if let Some(href) = find_svg_image_href(&node) {
                                emit_image(&href, "", ba.id, &css, state);
                            } else if let Some(drawing) =
                                compile_svg_dom(&node, &mut state.local_paths)
                            {
                                emit_kvg_drawing(drawing, ba.id, &css, state);
                            }
                        }
                        "math" => {
                            if let Some(block) = compile_mathml_dom(&node, &mut state.local_paths) {
                                emit_mathml_block(block, ba.id, &css, state);
                            }
                        }
                        "table" => {
                            emit_table(&node, state, &css, ba.id);
                        }
                        _ => {
                            push_mixed_children(&node, &css, &local_ctx, &mut tasks);
                        }
                    });
                }
                _ => {}
            },
        }
    }
}
