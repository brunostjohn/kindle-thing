use super::typography_text::wrap_preview_paragraph;
use gpui_kit::{prelude::FluentBuilder, *};
use kt_epub::typography::{LiveTextAlign, PreviewViewport, ReadingPreset};

#[allow(clippy::too_many_arguments)]
pub(super) fn render_chapter_heading(
    chapter_title: &str,
    body_px: f32,
    em_px: f32,
    content_w: f32,
    tracking_px: f32,
    preset: ReadingPreset,
    heading_align_override: Option<LiveTextAlign>,
    heading_font: &Font,
    body_family: &SharedString,
    heading_color: Hsla,
    border_color: Hsla,
    window: &Window,
) -> (Vec<AnyElement>, f32) {
    let heading_px = (body_px * 1.28).clamp(8.0, 16.0);
    let heading_lh = heading_px * 1.25;
    let title_align = heading_align_override.unwrap_or(
        if matches!(
            preset,
            ReadingPreset::Publisher | ReadingPreset::Novel | ReadingPreset::Compact
        ) {
            LiveTextAlign::Center
        } else {
            LiveTextAlign::Left
        },
    );
    let heading_lines = wrap_preview_paragraph(
        chapter_title,
        content_w,
        content_w,
        0,
        heading_font,
        px(heading_px),
        tracking_px * 0.4,
        window,
    );
    let visible_heading: Vec<_> = heading_lines.into_iter().take(2).collect();
    let heading_block_h = visible_heading.len() as f32 * heading_lh;
    let justify_align = match title_align {
        LiveTextAlign::Center => Some("center"),
        LiveTextAlign::Right => Some("right"),
        LiveTextAlign::Left | LiveTextAlign::Justify => None,
    };

    let mut heading_col = div().w_full().flex().flex_col();
    for line in visible_heading {
        let text = line.words.join(" ");
        heading_col = heading_col.child(
            div()
                .w_full()
                .font_family(body_family.clone())
                .text_size(px(heading_px))
                .line_height(px(heading_lh))
                .font_weight(FontWeight::BOLD)
                .text_color(heading_color)
                .when(justify_align == Some("center"), |el| el.text_center())
                .when(justify_align == Some("right"), |el| el.text_right())
                .child(text),
        );
    }

    let rule_row = div()
        .w_full()
        .mt(px(3.))
        .mb(px((em_px * 0.75).clamp(4.0, 10.0)))
        .flex()
        .when(justify_align == Some("center"), |el| el.justify_center())
        .when(justify_align == Some("right"), |el| el.justify_end())
        .child(div().w(px(28.)).h(px(1.)).bg(border_color));

    let used_h = heading_block_h + 4.0 + (em_px * 0.75).clamp(4.0, 10.0);
    (
        vec![heading_col.into_any_element(), rule_row.into_any_element()],
        used_h,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_code_card(
    code_lines: &[String],
    is_tech: bool,
    muted_color: Hsla,
    border_color: Hsla,
    code_bg_color: Hsla,
    code_ink_color: Hsla,
    code_pad_y: f32,
    code_px: f32,
    code_lh_px: f32,
    mono_family: &SharedString,
) -> AnyElement {
    div()
        .w_full()
        .mt(px(2.))
        .rounded(px(3.))
        .border_1()
        .border_color(if is_tech { muted_color } else { border_color })
        .bg(code_bg_color)
        .px(px(6.))
        .py(px(code_pad_y))
        .overflow_hidden()
        .flex()
        .flex_col()
        .children(code_lines.iter().map(|line| {
            div()
                .w_full()
                .font_family(mono_family.clone())
                .text_size(px(code_px))
                .line_height(px(code_lh_px))
                .text_color(code_ink_color)
                .truncate()
                .child(line.clone())
        }))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_eink_screen(
    screen_w: f32,
    screen_h: f32,
    header_h: f32,
    footer_h: f32,
    pad_left: f32,
    pad_right: f32,
    paper_color: Hsla,
    muted_color: Hsla,
    border_color: Hsla,
    chrome_rule_color: Hsla,
    body_family: SharedString,
    ui_font_family: SharedString,
    book_title: &str,
    body_children: Vec<AnyElement>,
) -> Div {
    div()
        .w(px(screen_w))
        .h(px(screen_h))
        .flex_shrink_0()
        .bg(paper_color)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            // Running header
            div()
                .w_full()
                .h(px(header_h))
                .flex_shrink_0()
                .pl(px(pad_left))
                .pr(px(pad_right))
                .flex()
                .flex_col()
                .justify_end()
                .child(
                    div()
                        .w_full()
                        .text_center()
                        .truncate()
                        .font_family(body_family)
                        .text_size(px(6.5))
                        .line_height(px(9.0))
                        .text_color(muted_color)
                        .mb(px(2.5))
                        .child(book_title.to_owned()),
                )
                .child(div().w_full().h(px(1.)).bg(chrome_rule_color)),
        )
        .child(
            // Reading body
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .pt(px(6.))
                .pb(px(4.))
                .pl(px(pad_left))
                .pr(px(pad_right))
                .flex()
                .flex_col()
                .children(body_children),
        )
        .child(
            // Bottom Kindle location / progress bar
            div()
                .w_full()
                .h(px(footer_h))
                .flex_shrink_0()
                .pl(px(pad_left))
                .pr(px(pad_right))
                .flex()
                .flex_col()
                .justify_start()
                .child(div().w_full().h(px(1.)).bg(chrome_rule_color))
                .child(
                    div()
                        .flex_1()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .font_family(ui_font_family)
                                .text_size(px(6.5))
                                .text_color(muted_color)
                                .child("Loc 142 of 3840 · 4%"),
                        )
                        .child(
                            div()
                                .w(px(28.))
                                .h(px(2.))
                                .rounded_full()
                                .bg(border_color)
                                .overflow_hidden()
                                .child(div().w(px(6.)).h_full().bg(muted_color)),
                        ),
                ),
        )
}

pub(super) fn render_kindle_device_frame(viewport: PreviewViewport, screen: Div) -> AnyElement {
    match viewport {
        PreviewViewport::Paperwhite => {
            // Kindle Paperwhite (12th Gen, 7"): flush matte-black front glass, slim uniform
            // top/side bezels, tall bottom chin with centered `kindle` wordmark.
            div()
                .rounded(px(15.))
                .border_1()
                .border_color(rgb(0x2D3036))
                .bg(rgb(0x111214))
                .shadow_md()
                .pt(px(9.))
                .px(px(9.))
                .pb(px(0.))
                .flex()
                .flex_col()
                .items_center()
                .child(div().rounded(px(1.5)).overflow_hidden().child(screen))
                .child(
                    div()
                        .h(px(28.))
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .text_size(px(8.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(hsla(0., 0., 1., 0.33))
                                .child("kindle"),
                        ),
                )
                .into_any_element()
        }
        PreviewViewport::Scribe => {
            // Kindle Scribe (2025/Colorsoft): symmetrical slim matte charcoal bezels on all
            // sides, metallic graphite chamfer rim, flush glass, subtle bottom-right wordmark.
            div()
                .rounded(px(12.))
                .border_1()
                .border_color(rgb(0x4E525A))
                .bg(rgb(0x222428))
                .shadow_md()
                .pt(px(10.))
                .px(px(10.))
                .pb(px(0.))
                .flex()
                .flex_col()
                .items_center()
                .child(div().rounded(px(1.5)).overflow_hidden().child(screen))
                .child(
                    div()
                        .h(px(14.))
                        .w_full()
                        .pr(px(3.))
                        .flex()
                        .items_center()
                        .justify_end()
                        .child(
                            div()
                                .text_size(px(6.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(hsla(0., 0., 1., 0.22))
                                .child("kindle"),
                        ),
                )
                .into_any_element()
        }
        PreviewViewport::Basic => {
            // Kindle Basic (11th Gen, 6"): rounded molded plastic shell, wider outer bezels,
            // recessed screen well with visibly rounded inner corners, tall bottom chin.
            div()
                .rounded(px(17.))
                .border_1()
                .border_color(rgb(0x3D4049))
                .bg(rgb(0x25272C))
                .shadow_md()
                .p(px(1.5))
                .child(
                    div()
                        .rounded(px(15.5))
                        .border_1()
                        .border_color(hsla(0., 0., 1., 0.05))
                        .bg(rgb(0x282A30))
                        .pt(px(11.))
                        .px(px(11.))
                        .pb(px(0.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .child(
                            div()
                                .rounded(px(6.))
                                .pt(px(2.))
                                .px(px(1.5))
                                .pb(px(1.))
                                .bg(rgb(0x131417))
                                .border_1()
                                .border_color(rgb(0x181A1F))
                                .child(div().rounded(px(4.)).overflow_hidden().child(screen)),
                        )
                        .child(
                            div()
                                .h(px(31.))
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    div()
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(hsla(0., 0., 1., 0.29))
                                        .child("kindle"),
                                ),
                        ),
                )
                .into_any_element()
        }
    }
}
