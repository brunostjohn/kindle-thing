use super::metrics::{PageItem, PaginatedPage, ReflowMetrics, StyledLine, StyledWord};
use crate::{
    app::components::{measure_text_px, measure_tracked_word_px},
    engine::{
        book_preview::{BookPreviewBlock, BookPreviewSpan},
        typography::{CustomCssOverrides, LiveTextAlign, ReadingPreset, split_drop_cap_char},
    },
};
use gpui_kit::*;

fn font_for_word(word: &StyledWord, metrics: &ReflowMetrics) -> (Font, Pixels) {
    let weight = if word.bold {
        FontWeight::BOLD
    } else {
        FontWeight::NORMAL
    };
    let style = if word.italic {
        FontStyle::Italic
    } else {
        FontStyle::Normal
    };
    if word.code {
        (
            Font {
                family: metrics.mono_family.clone(),
                weight,
                style,
                ..Default::default()
            },
            px(metrics.code_px),
        )
    } else {
        (
            Font {
                family: metrics.body_family.clone(),
                weight,
                style,
                ..Default::default()
            },
            px(metrics.body_px),
        )
    }
}

fn spans_to_styled_words(spans: &[BookPreviewSpan]) -> Vec<StyledWord> {
    let mut words = Vec::new();
    for span in spans {
        for raw in span.text.split_whitespace() {
            words.push(StyledWord {
                text: raw.to_owned(),
                bold: span.bold,
                italic: span.italic,
                code: span.code,
                strike: span.strike,
                underline: span.underline,
            });
        }
    }
    words
}

fn wrap_styled_words(
    words: &[StyledWord],
    first_w: f32,
    body_w: f32,
    narrow_rows: usize,
    metrics: &ReflowMetrics,
    window: &Window,
) -> Vec<StyledLine> {
    let base_font = Font {
        family: metrics.body_family.clone(),
        weight: FontWeight::NORMAL,
        ..Default::default()
    };
    let space_w = (measure_text_px(" ", &base_font, px(metrics.body_px), window)
        + metrics.tracking_px.max(0.0))
    .max(2.5);

    let mut lines: Vec<Vec<StyledWord>> = Vec::new();
    let mut cur: Vec<StyledWord> = Vec::new();
    let mut cur_w = 0.0f32;

    let limit_for = |row: usize| if row < narrow_rows { first_w } else { body_w };

    for word in words {
        let (font, size_px) = font_for_word(word, metrics);
        let word_w =
            measure_tracked_word_px(&word.text, &font, size_px, metrics.tracking_px, window);
        let limit = limit_for(lines.len());
        if cur.is_empty() {
            cur.push(word.clone());
            cur_w = word_w;
        } else if cur_w + space_w + word_w <= limit + 0.5 {
            cur.push(word.clone());
            cur_w += space_w + word_w;
        } else {
            lines.push(std::mem::take(&mut cur));
            cur.push(word.clone());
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
        .map(|(i, w)| StyledLine {
            words: w,
            is_last: i + 1 == total,
        })
        .collect()
}

fn wrap_plain_lines(
    text: &str,
    max_w: f32,
    font: &Font,
    font_size: Pixels,
    tracking_px: f32,
    window: &Window,
) -> Vec<String> {
    let space_w = (measure_text_px(" ", font, font_size, window) + tracking_px.max(0.0)).max(2.5);
    let mut lines = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0.0f32;
    for word in text.split_whitespace() {
        let ww = measure_tracked_word_px(word, font, font_size, tracking_px, window);
        if cur.is_empty() {
            cur.push_str(word);
            cur_w = ww;
        } else if cur_w + space_w + ww <= max_w + 0.5 {
            cur.push(' ');
            cur.push_str(word);
            cur_w += space_w + ww;
        } else {
            lines.push(std::mem::take(&mut cur));
            cur.push_str(word);
            cur_w = ww;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

fn strip_leading_drop_cap_from_spans(
    spans: &[BookPreviewSpan],
) -> Option<(char, Vec<BookPreviewSpan>)> {
    let mut out = Vec::with_capacity(spans.len());
    let mut extracted: Option<char> = None;
    for span in spans {
        if extracted.is_none() {
            let trimmed = span.text.trim_start();
            let (dc, rest) = split_drop_cap_char(trimmed);
            if let Some(ch) = dc {
                extracted = Some(ch);
                if !rest.is_empty() {
                    let mut next = span.clone();
                    next.text = rest.to_owned();
                    out.push(next);
                }
                continue;
            }
        }
        out.push(span.clone());
    }
    extracted.map(|ch| (ch, out))
}

pub(super) fn paginate_chapter_blocks(
    chapter_title: &str,
    blocks: &[BookPreviewBlock],
    effective_css: &CustomCssOverrides,
    allow_drop_caps: bool,
    preset: ReadingPreset,
    metrics: &ReflowMetrics,
    window: &Window,
) -> Vec<PaginatedPage> {
    let mut all_items: Vec<PageItem> = Vec::new();

    let heading_font = Font {
        family: metrics.body_family.clone(),
        weight: FontWeight::BOLD,
        ..Default::default()
    };
    let italic_font = Font {
        family: metrics.body_family.clone(),
        style: FontStyle::Italic,
        ..Default::default()
    };

    let has_leading_heading = matches!(blocks.first(), Some(BookPreviewBlock::Heading { .. }));
    if !has_leading_heading && !chapter_title.trim().is_empty() {
        let font_px = (metrics.body_px * 1.32).clamp(15.0, 24.0);
        let line_h = font_px * 1.25;
        let align = effective_css.heading_align.unwrap_or(
            if matches!(
                preset,
                ReadingPreset::Publisher | ReadingPreset::Novel | ReadingPreset::Compact
            ) {
                LiveTextAlign::Center
            } else {
                LiveTextAlign::Left
            },
        );
        let lines = wrap_plain_lines(
            chapter_title.trim(),
            metrics.content_w,
            &heading_font,
            px(font_px),
            metrics.tracking_px * 0.4,
            window,
        );
        if !lines.is_empty() {
            let height_px = lines.len() as f32 * line_h + 13.0;
            all_items.push(PageItem::Heading {
                lines,
                font_px,
                line_h,
                align,
                show_rule: true,
                height_px,
            });
        }
    }

    let mut is_first_para = true;
    for (block_idx, block) in blocks.iter().enumerate() {
        match block {
            BookPreviewBlock::Heading { level, text, align } => {
                let scale = match level {
                    1 => 1.34,
                    2 => 1.20,
                    3 => 1.10,
                    _ => 1.04,
                };
                let font_px = (metrics.body_px * scale).clamp(13.0, 25.0);
                let line_h = font_px * 1.25;
                let resolved_align = align.or(effective_css.heading_align).unwrap_or(
                    if *level == 1
                        && matches!(
                            preset,
                            ReadingPreset::Publisher
                                | ReadingPreset::Novel
                                | ReadingPreset::Compact
                        )
                    {
                        LiveTextAlign::Center
                    } else {
                        LiveTextAlign::Left
                    },
                );
                let lines = wrap_plain_lines(
                    text,
                    metrics.content_w,
                    &heading_font,
                    px(font_px),
                    metrics.tracking_px * 0.4,
                    window,
                );
                if !lines.is_empty() {
                    let show_rule = *level == 1;
                    let height_px =
                        lines.len() as f32 * line_h + if show_rule { 13.0 } else { 8.0 };
                    all_items.push(PageItem::Heading {
                        lines,
                        font_px,
                        line_h,
                        align: resolved_align,
                        show_rule,
                        height_px,
                    });
                }
            }
            BookPreviewBlock::Paragraph {
                spans,
                align,
                is_chapter_lead,
            } => {
                let resolved_align = align.unwrap_or(metrics.text_align);
                let use_dc = allow_drop_caps && *is_chapter_lead;
                if use_dc && let Some((dc, rest_spans)) = strip_leading_drop_cap_from_spans(spans) {
                    let drop_lines = 3usize;
                    let drop_h = (drop_lines as f32 * metrics.line_step_px - 3.0).clamp(36.0, 72.0);
                    let drop_w = (drop_h * 0.86).clamp(32.0, metrics.content_w * 0.24);
                    let narrow_w = (metrics.content_w - drop_w - 8.0).max(80.0);
                    let words = spans_to_styled_words(&rest_spans);
                    let mut lines = wrap_styled_words(
                        &words,
                        narrow_w,
                        metrics.content_w,
                        drop_lines,
                        metrics,
                        window,
                    );
                    let top_count = lines.len().min(drop_lines);
                    let tail = lines.split_off(top_count);
                    let top_h = (top_count as f32 * metrics.line_step_px).max(drop_h + 2.0);
                    let tail_empty = tail.is_empty();
                    all_items.push(PageItem::DropCapLead {
                        drop_char: dc,
                        drop_w,
                        drop_h,
                        top_lines: lines,
                        narrow_w,
                        align: resolved_align,
                        height_px: top_h + if tail_empty { metrics.para_gap_px } else { 0.0 },
                    });
                    let tail_len = tail.len();
                    for (idx, line) in tail.into_iter().enumerate() {
                        let is_end = idx + 1 == tail_len;
                        all_items.push(PageItem::BodyLine {
                            line,
                            avail_w: metrics.content_w,
                            indent_px: 0.0,
                            align: resolved_align,
                            is_para_end: is_end,
                            para_gap_px: if is_end { metrics.para_gap_px } else { 0.0 },
                            height_px: metrics.line_step_px
                                + if is_end { metrics.para_gap_px } else { 0.0 },
                        });
                    }
                    is_first_para = false;
                    continue;
                }

                let first_indent = if !is_first_para
                    && matches!(resolved_align, LiveTextAlign::Left | LiveTextAlign::Justify)
                {
                    metrics.indent_px
                } else {
                    0.0
                };
                let words = spans_to_styled_words(spans);
                let lines = wrap_styled_words(
                    &words,
                    (metrics.content_w - first_indent).max(80.0),
                    metrics.content_w,
                    usize::from(first_indent > 0.5),
                    metrics,
                    window,
                );
                let total_lines = lines.len();
                for (idx, line) in lines.into_iter().enumerate() {
                    let is_end = idx + 1 == total_lines;
                    let ind = if idx == 0 { first_indent } else { 0.0 };
                    all_items.push(PageItem::BodyLine {
                        line,
                        avail_w: (metrics.content_w - ind).max(80.0),
                        indent_px: ind,
                        align: resolved_align,
                        is_para_end: is_end,
                        para_gap_px: if is_end { metrics.para_gap_px } else { 0.0 },
                        height_px: metrics.line_step_px
                            + if is_end { metrics.para_gap_px } else { 0.0 },
                    });
                }
                is_first_para = false;
            }
            BookPreviewBlock::Blockquote { text } => {
                let lines = wrap_plain_lines(
                    text,
                    (metrics.content_w - 16.0).max(80.0),
                    &italic_font,
                    px(metrics.body_px * 0.95),
                    metrics.tracking_px,
                    window,
                );
                let total = lines.len();
                for (i, line) in lines.into_iter().enumerate() {
                    let is_first = i == 0;
                    let is_last = i + 1 == total;
                    all_items.push(PageItem::BlockquoteLine {
                        text: line,
                        is_first,
                        is_last,
                        height_px: metrics.line_step_px
                            + if is_first { 4.0 } else { 0.0 }
                            + if is_last { 8.0 } else { 0.0 },
                    });
                }
            }
            BookPreviewBlock::CodeBlock { lines } => {
                // Split very long code blocks into <= 14-line chunks so they paginate smoothly
                for chunk in lines.chunks(14) {
                    let height_px = chunk.len() as f32 * metrics.code_lh + 24.0;
                    all_items.push(PageItem::CodeBlock {
                        lines: chunk.to_vec(),
                        code_px: metrics.code_px,
                        code_lh: metrics.code_lh,
                        height_px: height_px.min(metrics.body_avail_h),
                    });
                }
            }
            BookPreviewBlock::ListItem { marker, spans } => {
                let words = spans_to_styled_words(spans);
                let avail = (metrics.content_w - 18.0).max(80.0);
                let lines = wrap_styled_words(&words, avail, avail, 0, metrics, window);
                let total = lines.len();
                for (i, line) in lines.into_iter().enumerate() {
                    let is_end = i + 1 == total;
                    all_items.push(PageItem::ListItemLine {
                        marker: (i == 0).then(|| marker.clone()),
                        line,
                        height_px: metrics.line_step_px + if is_end { 3.0 } else { 0.0 },
                    });
                }
            }
            BookPreviewBlock::HorizontalRule => {
                all_items.push(PageItem::HorizontalRule { height_px: 18.0 });
            }
            BookPreviewBlock::Image {
                width, height, alt, ..
            } => {
                let nat_w = (*width).max(1) as f32;
                let nat_h = (*height).max(1) as f32;
                let max_w = metrics.content_w;
                let max_h = (metrics.body_avail_h * 0.62).max(120.0);
                let scale = (max_w / nat_w).min(max_h / nat_h).min(1.0);
                let render_w = (nat_w * scale).max(40.0);
                let render_h = (nat_h * scale).max(40.0);
                let caption_h = if alt.is_empty() { 0.0 } else { 18.0 };
                all_items.push(PageItem::Image {
                    block_idx,
                    render_w,
                    render_h,
                    alt: alt.clone(),
                    height_px: (render_h + caption_h + 14.0).min(metrics.body_avail_h),
                });
            }
            BookPreviewBlock::Table { rows } => {
                let row_h = (metrics.body_px * 1.45 + 8.0).max(22.0);
                for chunk in rows.chunks(10) {
                    let height_px = (chunk.len() as f32 * row_h + 14.0).min(metrics.body_avail_h);
                    all_items.push(PageItem::Table {
                        rows: chunk.to_vec(),
                        height_px,
                    });
                }
            }
        }
    }

    // Greedily pack PageItems into screen-sized pages with orphan-heading protection
    let mut pages: Vec<PaginatedPage> = Vec::new();
    let mut current: Vec<PageItem> = Vec::new();
    let mut used_h = 0.0f32;

    let item_count = all_items.len();
    for (idx, item) in all_items.into_iter().enumerate() {
        let item_h = item.height_px();
        let is_heading = matches!(item, PageItem::Heading { .. });
        let next_h = if is_heading && idx + 1 < item_count {
            metrics.line_step_px * 2.0
        } else {
            0.0
        };

        if !current.is_empty() && used_h + item_h + next_h > metrics.body_avail_h {
            pages.push(PaginatedPage {
                items: std::mem::take(&mut current),
            });
            used_h = 0.0;
        }
        used_h += item_h;
        current.push(item);
    }

    if !current.is_empty() || pages.is_empty() {
        pages.push(PaginatedPage { items: current });
    }
    pages
}
