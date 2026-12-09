use super::css_parse::CssProps;
use super::css_sheet::{ClassesBuf, elem_attr, elem_tag_eq};
use super::inline_accum::collect_inline_with_opts;
use super::style_key::StyleKey;
use super::text_emit::promote_full_block_span;
use super::types::{DraftItem, DraftTableCaption, DraftTableCell, DraftTableRow, DraftWalkState};
use crate::epub_rich::RichCssProps;
use crate::kfx_extras::TableMetrics;
use kt_core::zip_util::resolve_zip_relative;
use kt_kvg::{KvgDrawing, MathMlBlock};
use markup5ever_rcdom::{Handle, NodeData};

pub(super) fn emit_kvg_drawing(
    drawing: KvgDrawing,
    id: Option<&str>,
    css: &CssProps,
    state: &mut DraftWalkState<'_>,
) {
    let style = StyleKey {
        font_size_milli: 1000,
        line_height_milli: 1000,
        margin_top_milli: css.margin_top_milli.unwrap_or(417),
        margin_bottom_milli: css.margin_bottom_milli.unwrap_or(417),
        align: css.align.unwrap_or(3),
        rich: css.rich.clone(),
        ..Default::default()
    };
    state.items.push(DraftItem::Kvg {
        id: id.map(str::to_owned),
        drawing,
        style,
    });
}

pub(super) fn emit_mathml_block(
    block: MathMlBlock,
    id: Option<&str>,
    css: &CssProps,
    state: &mut DraftWalkState<'_>,
) {
    state.has_mathml = true;
    let style = StyleKey {
        font_size_milli: 1000,
        line_height_milli: 1000,
        margin_top_milli: css.margin_top_milli.unwrap_or(417),
        margin_bottom_milli: css.margin_bottom_milli.unwrap_or(417),
        align: css.align.unwrap_or(if block.display_block { 3 } else { 0 }),
        rich: css.rich.clone(),
        ..Default::default()
    };
    state.items.push(DraftItem::Math {
        id: id.map(str::to_owned),
        block,
        style,
    });
}

pub(super) fn emit_table(
    node: &Handle,
    state: &mut DraftWalkState<'_>,
    table_css: &CssProps,
    id: Option<&str>,
) {
    let mut rows: Vec<(bool, DraftTableRow)> = Vec::new();
    let mut caption_block: Option<DraftTableCaption> = None;
    for child in node.children.borrow().iter() {
        if elem_tag_eq(child, "caption") && caption_block.is_none() {
            let (text, mut spans, _, _, _) = collect_inline_with_opts(child, state, false, true);
            if !text.is_empty() {
                let mut cap_style = StyleKey {
                    font_size_milli: 920,
                    line_height_milli: 1000,
                    italic: true,
                    align: 3,
                    margin_bottom_milli: 300,
                    ..Default::default()
                };
                promote_full_block_span(&mut cap_style, &mut spans, &text);
                caption_block = Some(DraftTableCaption {
                    id: elem_attr(child, "id"),
                    text,
                    style: cap_style,
                    spans,
                });
            }
        }
    }
    collect_table_rows(node, false, state, &mut rows);
    if rows.is_empty() {
        return;
    }

    // Compute table complexity metrics ($821-$825)
    let mut metrics = TableMetrics::default();
    for (_, row) in &rows {
        metrics.row_count += 1;
        let mut row_cols = 0usize;
        for cell in &row.cells {
            metrics.cell_count += 1;
            row_cols += cell.colspan.max(1) as usize;
            metrics.char_count += cell.text.chars().count();
        }
        metrics.col_count = metrics.col_count.max(row_cols);
    }

    state.items.push(DraftItem::Table {
        id: id.map(str::to_owned),
        caption: caption_block.map(Box::new),
        border_collapse: table_css
            .rich
            .as_deref()
            .and_then(|r| r.border_collapse)
            .unwrap_or(false),
        metrics,
        rows,
        style: Box::new(StyleKey {
            font_size_milli: 1000,
            line_height_milli: 1000,
            margin_top_milli: table_css.margin_top_milli.unwrap_or(833),
            margin_bottom_milli: table_css.margin_bottom_milli.unwrap_or(833),
            rich: table_css.rich.clone(),
            ..Default::default()
        }),
    });
}

fn collect_table_rows(
    root: &Handle,
    root_in_thead: bool,
    state: &mut DraftWalkState<'_>,
    rows_out: &mut Vec<(bool, DraftTableRow)>,
) {
    let mut stack: Vec<(Handle, bool)> = vec![(root.clone(), root_in_thead)];
    while let Some((node, in_thead)) = stack.pop() {
        if elem_tag_eq(&node, "tr") {
            let mut cells = Vec::new();
            let mut all_th = true;
            for cell_node in node.children.borrow().iter() {
                let NodeData::Element { name, attrs, .. } = &cell_node.data else {
                    continue;
                };
                let ctag = name.local.as_ref();
                let is_td = ctag.eq_ignore_ascii_case("td");
                let is_th = !is_td && ctag.eq_ignore_ascii_case("th");
                if !is_td && !is_th {
                    continue;
                }
                let is_header = in_thead || is_th;
                if !is_header {
                    all_th = false;
                }
                let (cell_id, cell_css, colspan, rowspan) = {
                    let attrs_ref = attrs.borrow();
                    let mut id_v: Option<&str> = None;
                    let mut class_v: Option<&str> = None;
                    let mut style_v: Option<&str> = None;
                    let mut cs_v: Option<&str> = None;
                    let mut rs_v: Option<&str> = None;
                    for a in attrs_ref.iter() {
                        let l = a.name.local.as_ref();
                        let val: &str = &a.value;
                        if id_v.is_none() && l.eq_ignore_ascii_case("id") {
                            id_v = Some(val);
                        } else if class_v.is_none() && l.eq_ignore_ascii_case("class") {
                            class_v = Some(val);
                        } else if style_v.is_none() && l.eq_ignore_ascii_case("style") {
                            style_v = Some(val);
                        } else if cs_v.is_none() && l.eq_ignore_ascii_case("colspan") {
                            cs_v = Some(val);
                        } else if rs_v.is_none() && l.eq_ignore_ascii_case("rowspan") {
                            rs_v = Some(val);
                        }
                    }
                    let classes_buf = ClassesBuf::from_attr(class_v);
                    let resolved = state.sheet.resolve(
                        if is_th { "th" } else { "td" },
                        classes_buf.as_slice(),
                        id_v,
                        style_v,
                        &state.doc_path,
                    );
                    if let Some(bg_zip) = resolved
                        .rich
                        .as_deref()
                        .and_then(|r| r.background_image_href.as_deref())
                    {
                        state.referenced_images.push(bg_zip.to_owned());
                    }
                    let cs = cs_v
                        .and_then(|s| s.trim().parse::<u16>().ok())
                        .unwrap_or(1)
                        .clamp(1, 64);
                    let rs = rs_v
                        .and_then(|s| s.trim().parse::<u16>().ok())
                        .unwrap_or(1)
                        .clamp(1, 64);
                    (id_v.map(str::to_owned), resolved, cs, rs)
                };

                let (text, mut spans, _, _, _) =
                    collect_inline_with_opts(cell_node, state, false, true);
                let mut style = StyleKey {
                    font_size_milli: 1000,
                    line_height_milli: 1000,
                    bold: if is_header { 2 } else { 0 },
                    align: cell_css.align.unwrap_or(0),
                    rich: cell_css
                        .rich
                        .as_deref()
                        .and_then(|r| r.text_color)
                        .map(|c| {
                            Box::new(RichCssProps {
                                text_color: Some(c),
                                ..Default::default()
                            })
                        }),
                    ..Default::default()
                };
                promote_full_block_span(&mut style, &mut spans, &text);
                let cell_style = StyleKey {
                    font_size_milli: 1000,
                    line_height_milli: 1000,
                    colspan,
                    rowspan,
                    rich: cell_css.rich,
                    ..Default::default()
                };
                cells.push(DraftTableCell {
                    id: cell_id,
                    is_header,
                    colspan,
                    rowspan,
                    cell_style,
                    text,
                    text_style: style,
                    spans,
                });
            }
            if !cells.is_empty() {
                let is_header_row = in_thead || (all_th && rows_out.is_empty());
                rows_out.push((is_header_row, DraftTableRow { cells }));
            }
            continue;
        }
        for child in node.children.borrow().iter().rev() {
            let NodeData::Element { name, .. } = &child.data else {
                continue;
            };
            let tag = name.local.as_ref();
            if tag.eq_ignore_ascii_case("thead") {
                stack.push((child.clone(), true));
            } else if tag.eq_ignore_ascii_case("tbody") || tag.eq_ignore_ascii_case("tfoot") {
                stack.push((child.clone(), false));
            } else if tag.eq_ignore_ascii_case("tr") {
                stack.push((child.clone(), in_thead));
            }
        }
    }
}

pub(super) fn find_svg_image_href(root: &Handle) -> Option<String> {
    let mut stack = vec![root.clone()];
    while let Some(node) = stack.pop() {
        if let NodeData::Element { name, attrs, .. } = &node.data
            && name.local.as_ref().eq_ignore_ascii_case("image")
        {
            let attrs_ref = attrs.borrow();
            let mut href = None;
            let mut xlink = None;
            for a in attrs_ref.iter() {
                let l = a.name.local.as_ref();
                if href.is_none() && l.eq_ignore_ascii_case("href") {
                    href = Some(a.value.as_ref());
                } else if xlink.is_none() && l.eq_ignore_ascii_case("xlink:href") {
                    xlink = Some(a.value.as_ref());
                }
            }
            if let Some(h) = href.or(xlink) {
                return Some(h.to_owned());
            }
        }
        for child in node.children.borrow().iter().rev() {
            stack.push(child.clone());
        }
    }
    None
}

pub(super) fn emit_image(
    src: &str,
    alt: &str,
    id: Option<&str>,
    css: &CssProps,
    state: &mut DraftWalkState<'_>,
) {
    let resolved = resolve_zip_relative(&state.doc_path, src);
    state.referenced_images.push(resolved.clone());
    let is_floated = css.rich.as_deref().is_some_and(|r| r.float_sid.is_some());
    state.items.push(DraftItem::Image {
        id: id.map(str::to_owned),
        zip_path: resolved,
        alt: alt.to_owned(),
        style: StyleKey {
            font_size_milli: 1000,
            line_height_milli: 1000,
            width_pct: if is_floated { 45 } else { 100 },
            margin_top_milli: css.margin_top_milli.unwrap_or(417),
            margin_bottom_milli: css.margin_bottom_milli.unwrap_or(417),
            rich: css.rich.clone(),
            ..Default::default()
        },
    });
}
