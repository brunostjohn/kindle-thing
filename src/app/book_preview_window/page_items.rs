use super::metrics::{PageItem, ReflowMetrics, StyledLine, StyledWord};
use crate::{
    app::components::rgb_to_hsla,
    engine::typography::{LivePalette, LiveTextAlign, mix_rgb},
};
use gpui_kit::{prelude::FluentBuilder, *};
use std::{collections::HashMap, sync::Arc};

pub(super) struct ReflowColors {
    pub ink: Hsla,
    pub muted: Hsla,
    pub code_bg: Hsla,
    pub border: Hsla,
    pub heading: Hsla,
    pub code_ink: Hsla,
}

pub(super) fn render_page_item(
    item: &PageItem,
    metrics: &ReflowMetrics,
    palette: &LivePalette,
    colors: &ReflowColors,
    is_technical: bool,
    inline_images: &HashMap<usize, Arc<RenderImage>>,
) -> AnyElement {
    match item {
        PageItem::Heading {
            lines,
            font_px,
            line_h,
            align,
            show_rule,
            ..
        } => {
            let mut col = div().w_full().flex().flex_col();
            for text in lines {
                col = col.child(
                    div()
                        .w_full()
                        .font_family(metrics.body_family.clone())
                        .text_size(px(*font_px))
                        .line_height(px(*line_h))
                        .font_weight(FontWeight::BOLD)
                        .text_color(colors.heading)
                        .when(*align == LiveTextAlign::Center, |el| el.text_center())
                        .when(*align == LiveTextAlign::Right, |el| el.text_right())
                        .child(text.clone()),
                );
            }
            if *show_rule {
                col = col.child(
                    div()
                        .w_full()
                        .mt(px(4.))
                        .mb(px(8.))
                        .flex()
                        .when(*align == LiveTextAlign::Center, |el| el.justify_center())
                        .when(*align == LiveTextAlign::Right, |el| el.justify_end())
                        .child(div().w(px(36.)).h(px(1.)).bg(colors.border)),
                );
            } else {
                col = col.mb(px(6.));
            }
            col.into_any_element()
        }
        PageItem::DropCapLead {
            drop_char,
            drop_w,
            drop_h,
            top_lines,
            narrow_w,
            align,
            ..
        } => {
            let dc_bg = rgb_to_hsla(mix_rgb(palette.code_bg, palette.paper, 0.55));
            let dc_font_px = (*drop_h * 0.78).clamp(24.0, 52.0);
            div()
                .w_full()
                .flex()
                .items_start()
                .gap(px(8.))
                .child(
                    div()
                        .w(px(*drop_w))
                        .h(px(*drop_h))
                        .flex_shrink_0()
                        .rounded(px(3.))
                        .border_1()
                        .border_color(colors.border)
                        .bg(dc_bg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .font_family(metrics.body_family.clone())
                        .font_weight(FontWeight::BOLD)
                        .text_size(px(dc_font_px))
                        .line_height(px(*drop_h))
                        .text_color(colors.ink)
                        .child(drop_char.to_uppercase().to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .children(top_lines.iter().map(|line| {
                            render_styled_line(
                                line,
                                *narrow_w,
                                0.0,
                                *align,
                                metrics,
                                colors.ink,
                                colors.code_ink,
                                colors.code_bg,
                            )
                        })),
                )
                .into_any_element()
        }
        PageItem::BodyLine {
            line,
            avail_w,
            indent_px,
            align,
            is_para_end,
            para_gap_px,
            ..
        } => div()
            .w_full()
            .when_some(palette.para_bg, |d, bg| d.bg(rgb_to_hsla(bg)))
            .when(*is_para_end && *para_gap_px > 0.5, |d| {
                d.mb(px(*para_gap_px))
            })
            .child(render_styled_line(
                line,
                *avail_w,
                *indent_px,
                *align,
                metrics,
                colors.ink,
                colors.code_ink,
                colors.code_bg,
            ))
            .into_any_element(),
        PageItem::BlockquoteLine {
            text,
            is_first,
            is_last,
            ..
        } => div()
            .w_full()
            .pl(px(12.))
            .border_l_2()
            .border_color(colors.border)
            .when(*is_first, |d| d.mt(px(4.)))
            .when(*is_last, |d| d.mb(px(8.)))
            .font_family(metrics.body_family.clone())
            .italic()
            .text_size(px(metrics.body_px * 0.95))
            .line_height(px(metrics.line_step_px))
            .text_color(colors.muted)
            .child(text.clone())
            .into_any_element(),
        PageItem::CodeBlock {
            lines,
            code_px,
            code_lh,
            ..
        } => div()
            .w_full()
            .my(px(5.))
            .px(px(10.))
            .py(px(7.))
            .rounded(px(4.))
            .bg(colors.code_bg)
            .when(is_technical, |el| el.border_1().border_color(colors.border))
            .flex()
            .flex_col()
            .children(lines.iter().map(|line| {
                div()
                    .w_full()
                    .font_family(metrics.mono_family.clone())
                    .text_size(px(*code_px))
                    .line_height(px(*code_lh))
                    .text_color(colors.code_ink)
                    .truncate()
                    .child(line.clone())
            }))
            .into_any_element(),
        PageItem::ListItemLine { marker, line, .. } => {
            let indent = 18.0f32;
            div()
                .w_full()
                .flex()
                .items_start()
                .child(
                    div()
                        .w(px(indent))
                        .flex_shrink_0()
                        .font_family(metrics.body_family.clone())
                        .text_size(px(metrics.body_px))
                        .line_height(px(metrics.line_step_px))
                        .text_color(colors.muted)
                        .child(marker.clone().unwrap_or_default()),
                )
                .child(render_styled_line(
                    line,
                    (metrics.content_w - indent).max(80.0),
                    0.0,
                    LiveTextAlign::Left,
                    metrics,
                    colors.ink,
                    colors.code_ink,
                    colors.code_bg,
                ))
                .into_any_element()
        }
        PageItem::HorizontalRule { .. } => div()
            .w_full()
            .my(px(8.))
            .flex()
            .justify_center()
            .child(div().w(px(80.)).h(px(1.)).bg(colors.border))
            .into_any_element(),
        PageItem::Image {
            block_idx,
            render_w,
            render_h,
            alt,
            ..
        } => {
            let img_opt = inline_images.get(block_idx).cloned();
            div()
                .w_full()
                .my(px(6.))
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .w(px(*render_w))
                        .h(px(*render_h))
                        .rounded(px(2.))
                        .overflow_hidden()
                        .bg(colors.code_bg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .when_some(img_opt, |el, image| {
                            el.child(img(image).size_full().object_fit(ObjectFit::Contain))
                        })
                        .when(!inline_images.contains_key(block_idx), |el| {
                            el.child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(colors.muted)
                                    .child("Loading illustration…"),
                            )
                        }),
                )
                .when(!alt.is_empty(), |col| {
                    col.child(
                        div()
                            .max_w(px(*render_w))
                            .text_size(px(10.))
                            .text_color(colors.muted)
                            .text_center()
                            .truncate()
                            .child(alt.clone()),
                    )
                })
                .into_any_element()
        }
        PageItem::Table { rows, .. } => div()
            .w_full()
            .my(px(6.))
            .rounded(px(3.))
            .border_1()
            .border_color(colors.border)
            .overflow_hidden()
            .flex()
            .flex_col()
            .children(rows.iter().enumerate().map(|(r_ix, row)| {
                div()
                    .w_full()
                    .when(r_ix > 0, |d| d.border_t_1().border_color(colors.border))
                    .when(r_ix == 0, |d| d.bg(colors.code_bg))
                    .flex()
                    .children(row.iter().enumerate().map(|(c_ix, cell)| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .py_1()
                            .when(c_ix > 0, |d| d.border_l_1().border_color(colors.border))
                            .font_family(metrics.body_family.clone())
                            .text_size(px((metrics.body_px * 0.82).max(9.5)))
                            .when(r_ix == 0, |d| d.font_weight(FontWeight::SEMIBOLD))
                            .text_color(colors.ink)
                            .truncate()
                            .child(cell.clone())
                    }))
            }))
            .into_any_element(),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_styled_line(
    line: &StyledLine,
    avail_w: f32,
    pad_l: f32,
    align: LiveTextAlign,
    metrics: &ReflowMetrics,
    ink_color: Hsla,
    code_ink_color: Hsla,
    code_bg_color: Hsla,
) -> AnyElement {
    let justified = align == LiveTextAlign::Justify && !line.is_last && line.words.len() > 1;
    let mut row = div()
        .w(px(avail_w))
        .when(pad_l > 0.1, |el| el.ml(px(pad_l)))
        .h(px(metrics.line_step_px))
        .flex()
        .items_center()
        .overflow_hidden();

    let render_word = |w: &StyledWord| -> AnyElement {
        let family = if w.code {
            &metrics.mono_family
        } else {
            &metrics.body_family
        };
        let font_px = if w.code {
            metrics.code_px
        } else {
            metrics.body_px
        };
        let color = if w.code { code_ink_color } else { ink_color };

        let mut el = div()
            .flex_shrink_0()
            .font_family(family.clone())
            .text_size(px(font_px))
            .line_height(px(metrics.line_step_px))
            .text_color(color)
            .whitespace_nowrap()
            .when(w.bold, |d| d.font_weight(FontWeight::BOLD))
            .when(w.italic, |d| d.italic())
            .when(w.underline, |d| d.underline())
            .when(w.strike, |d| d.line_through())
            .when(w.code, |d| d.px(px(2.5)).rounded(px(2.)).bg(code_bg_color));

        if metrics.tracking_px > 0.08 && !w.code {
            el = el
                .flex()
                .items_baseline()
                .gap(px(metrics.tracking_px))
                .children(w.text.chars().map(|ch| div().child(ch.to_string())));
        } else {
            el = el.child(w.text.clone());
        }
        el.into_any_element()
    };

    if justified {
        row = row
            .justify_between()
            .children(line.words.iter().map(render_word));
    } else {
        let space_gap = (metrics.body_px * 0.27 + metrics.tracking_px).max(3.0);
        row = row
            .gap(px(space_gap))
            .when(align == LiveTextAlign::Center, |el| el.justify_center())
            .when(align == LiveTextAlign::Right, |el| el.justify_end())
            .children(line.words.iter().map(render_word));
    }
    row.into_any_element()
}
