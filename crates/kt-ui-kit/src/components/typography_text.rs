use gpui_kit::{prelude::FluentBuilder, *};
use kt_epub::typography::LiveTextAlign;

pub fn rgb_to_hsla(c: image::Rgb<u8>) -> Hsla {
    rgba(
        ((u32::from(c.0[0])) << 24)
            | ((u32::from(c.0[1])) << 16)
            | ((u32::from(c.0[2])) << 8)
            | 0xFF,
    )
    .into()
}

pub fn preview_serif_family() -> SharedString {
    #[cfg(target_os = "macos")]
    {
        SharedString::from("Charter")
    }
    #[cfg(target_os = "windows")]
    {
        SharedString::from("Georgia")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        SharedString::from("serif")
    }
}

pub(super) struct PreviewWrappedLine {
    pub(super) words: Vec<String>,
    pub(super) is_last: bool,
}

pub fn measure_text_px(text: &str, font: &Font, font_size: Pixels, window: &Window) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let run = TextRun {
        len: text.len(),
        font: font.clone(),
        color: black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    f32::from(
        window
            .text_system()
            .layout_line(text, font_size, &[run], None)
            .width,
    )
}

pub fn measure_tracked_word_px(
    word: &str,
    font: &Font,
    font_size: Pixels,
    tracking_px: f32,
    window: &Window,
) -> f32 {
    let base = measure_text_px(word, font, font_size, window);
    if tracking_px > 0.05 {
        let chars = word.chars().count();
        base + tracking_px * chars.saturating_sub(1) as f32
    } else {
        base
    }
}

pub(super) fn render_tracked_word(
    word: &str,
    tracking_px: f32,
    font_family: &SharedString,
    font_size: Pixels,
    line_height: Pixels,
    bold: bool,
    color: Hsla,
) -> AnyElement {
    if tracking_px <= 0.08 {
        return div()
            .flex_shrink_0()
            .font_family(font_family.clone())
            .text_size(font_size)
            .line_height(line_height)
            .when(bold, |el| el.font_weight(FontWeight::BOLD))
            .text_color(color)
            .whitespace_nowrap()
            .child(word.to_owned())
            .into_any_element();
    }
    div()
        .flex_shrink_0()
        .flex()
        .items_baseline()
        .gap(px(tracking_px))
        .children(word.chars().map(|ch| {
            div()
                .font_family(font_family.clone())
                .text_size(font_size)
                .line_height(line_height)
                .when(bold, |el| el.font_weight(FontWeight::BOLD))
                .text_color(color)
                .child(ch.to_string())
        }))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn wrap_preview_paragraph(
    text: &str,
    first_w: f32,
    body_w: f32,
    narrow_rows: usize,
    font: &Font,
    font_size: Pixels,
    tracking_px: f32,
    window: &Window,
) -> Vec<PreviewWrappedLine> {
    let space_w = (measure_text_px(" ", font, font_size, window) + tracking_px.max(0.0)).max(2.0);
    let mut lines: Vec<Vec<String>> = Vec::new();
    let mut cur: Vec<String> = Vec::new();
    let mut cur_w = 0.0f32;

    let limit_for = |row: usize| if row < narrow_rows { first_w } else { body_w };

    for word in text.split_whitespace() {
        let word_w = measure_tracked_word_px(word, font, font_size, tracking_px, window);
        let limit = limit_for(lines.len());
        if cur.is_empty() {
            cur.push(word.to_owned());
            cur_w = word_w;
        } else if cur_w + space_w + word_w <= limit + 0.5 {
            cur.push(word.to_owned());
            cur_w += space_w + word_w;
        } else {
            lines.push(std::mem::take(&mut cur));
            cur.push(word.to_owned());
            cur_w = word_w;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }

    let total = lines.len();
    lines
        .into_iter()
        .enumerate()
        .map(|(idx, words)| PreviewWrappedLine {
            words,
            is_last: idx + 1 == total,
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_word_line(
    line: &PreviewWrappedLine,
    avail_w: f32,
    pad_l: f32,
    align: LiveTextAlign,
    body_px: f32,
    line_step_px: f32,
    tracking_px: f32,
    body_family: &SharedString,
    ink_color: Hsla,
) -> AnyElement {
    let justified = align == LiveTextAlign::Justify && !line.is_last && line.words.len() > 1;
    let mut row = div()
        .w(px(avail_w))
        .when(pad_l > 0.1, |el| el.ml(px(pad_l)))
        .h(px(line_step_px))
        .flex()
        .items_center()
        .overflow_hidden();

    if justified {
        row = row.justify_between().children(line.words.iter().map(|w| {
            render_tracked_word(
                w,
                tracking_px,
                body_family,
                px(body_px),
                px(line_step_px),
                false,
                ink_color,
            )
        }));
    } else {
        let space_gap = (body_px * 0.27 + tracking_px).max(2.0);
        row = row
            .gap(px(space_gap))
            .when(align == LiveTextAlign::Center, |el| el.justify_center())
            .when(align == LiveTextAlign::Right, |el| el.justify_end())
            .children(line.words.iter().map(|w| {
                render_tracked_word(
                    w,
                    tracking_px,
                    body_family,
                    px(body_px),
                    px(line_step_px),
                    false,
                    ink_color,
                )
            }));
    }
    row.into_any_element()
}
