use super::{
    font_engine::{TextDrawSpec, draw_text_aa, glyph_advance_px, measure_text_width},
    types::LiveTextAlign,
};
use image::{Rgb, RgbImage};

pub(super) struct WrappedLine {
    pub(super) words: Vec<String>,
}

pub(super) fn wrap_paragraph_lines(
    text: &str,
    first_line_w: f32,
    body_line_w: f32,
    narrow_rows: usize,
    scale: f32,
    bold: bool,
    tracking_px: f32,
) -> Vec<WrappedLine> {
    let space_w = (3.4 * scale + tracking_px).max(1.5);
    let mut lines: Vec<WrappedLine> = Vec::new();
    let mut cur_words: Vec<String> = Vec::new();
    let mut cur_w = 0.0f32;

    let line_limit = |row_idx: usize| -> f32 {
        if row_idx < narrow_rows {
            first_line_w
        } else {
            body_line_w
        }
    };

    for raw_word in text.split_whitespace() {
        let word = normalize_preview_text(raw_word);
        if word.is_empty() {
            continue;
        }
        let max_w = line_limit(lines.len());
        let word_w = measure_text_width(&word, scale, bold, false, tracking_px);

        if cur_words.is_empty() {
            if word_w <= max_w {
                cur_words.push(word);
                cur_w = word_w;
            } else {
                // Hard-break an overly long token so it never overflows the page margin
                let chunks = break_long_word(&word, max_w, scale, bold, tracking_px);
                for (i, chunk) in chunks.into_iter().enumerate() {
                    let cw = measure_text_width(&chunk, scale, bold, false, tracking_px);
                    if i == 0 {
                        cur_words.push(chunk);
                        cur_w = cw;
                    } else {
                        lines.push(WrappedLine {
                            words: std::mem::take(&mut cur_words),
                        });
                        cur_words.push(chunk);
                        cur_w = cw;
                    }
                }
            }
        } else if cur_w + space_w + word_w <= max_w {
            cur_words.push(word);
            cur_w += space_w + word_w;
        } else {
            lines.push(WrappedLine {
                words: std::mem::take(&mut cur_words),
            });
            let next_max_w = line_limit(lines.len());
            if word_w <= next_max_w {
                cur_words.push(word);
                cur_w = word_w;
            } else {
                let chunks = break_long_word(&word, next_max_w, scale, bold, tracking_px);
                for (i, chunk) in chunks.into_iter().enumerate() {
                    let cw = measure_text_width(&chunk, scale, bold, false, tracking_px);
                    if i == 0 {
                        cur_words.push(chunk);
                        cur_w = cw;
                    } else {
                        lines.push(WrappedLine {
                            words: std::mem::take(&mut cur_words),
                        });
                        cur_words.push(chunk);
                        cur_w = cw;
                    }
                }
            }
        }
    }

    if !cur_words.is_empty() {
        lines.push(WrappedLine { words: cur_words });
    }
    lines
}

fn break_long_word(
    word: &str,
    max_w: f32,
    scale: f32,
    bold: bool,
    tracking_px: f32,
) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut cur_w = 0.0f32;
    for ch in word.chars() {
        let adv = glyph_advance_px(ch, scale, bold, false, tracking_px);
        if !current.is_empty() && cur_w + adv > max_w {
            parts.push(std::mem::take(&mut current));
            cur_w = 0.0;
        }
        current.push(ch);
        cur_w += adv;
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

pub(super) struct WrappedLineDraw<'a> {
    pub(super) words: &'a [String],
    pub(super) x0: f32,
    pub(super) avail_w: f32,
    pub(super) y: f32,
    pub(super) scale: f32,
    pub(super) bold: bool,
    pub(super) tracking_px: f32,
    pub(super) align: LiveTextAlign,
    pub(super) is_last_line: bool,
    pub(super) color: Rgb<u8>,
}

pub(super) fn draw_wrapped_line(img: &mut RgbImage, spec: &WrappedLineDraw<'_>) {
    if spec.words.is_empty() {
        return;
    }
    let space_w = (3.4 * spec.scale + spec.tracking_px).max(1.5);
    let mut word_widths: Vec<f32> = Vec::with_capacity(spec.words.len());
    let mut words_total = 0.0f32;
    for w in spec.words {
        let ww = measure_text_width(w, spec.scale, spec.bold, false, spec.tracking_px);
        word_widths.push(ww);
        words_total += ww;
    }
    let gaps = spec.words.len().saturating_sub(1);
    let natural_w = words_total + gaps as f32 * space_w;

    let (mut x, gap_w) = match spec.align {
        LiveTextAlign::Left => (spec.x0, space_w),
        LiveTextAlign::Right => (spec.x0 + (spec.avail_w - natural_w).max(0.0), space_w),
        LiveTextAlign::Center => (
            spec.x0 + ((spec.avail_w - natural_w) * 0.5).max(0.0),
            space_w,
        ),
        LiveTextAlign::Justify => {
            if !spec.is_last_line && gaps > 0 && spec.avail_w > natural_w {
                let extra = (spec.avail_w - natural_w) / gaps as f32;
                let justified_gap = (space_w + extra).min(space_w * 3.6);
                (spec.x0, justified_gap)
            } else {
                (spec.x0, space_w)
            }
        }
    };

    for (word, &ww) in spec.words.iter().zip(&word_widths) {
        draw_text_aa(
            img,
            &TextDrawSpec {
                text: word,
                x,
                y: spec.y,
                scale: spec.scale,
                bold: spec.bold,
                mono: false,
                tracking_px: spec.tracking_px,
                color: spec.color,
            },
        );
        x += ww + gap_w;
    }
}

pub(super) fn truncate_text_to_width(
    text: &str,
    max_w: f32,
    scale: f32,
    bold: bool,
    tracking_px: f32,
) -> String {
    let normalized = normalize_preview_text(text);
    if measure_text_width(&normalized, scale, bold, false, tracking_px) <= max_w {
        return normalized;
    }
    let ellipsis = "...";
    let ellipsis_w = measure_text_width(ellipsis, scale, bold, false, tracking_px);
    let target = (max_w - ellipsis_w).max(0.0);
    let mut out = String::new();
    let mut cur_w = 0.0f32;
    for ch in normalized.chars() {
        let adv = glyph_advance_px(ch, scale, bold, false, tracking_px);
        if cur_w + adv > target {
            break;
        }
        out.push(ch);
        cur_w += adv;
    }
    let trimmed = out.trim_end();
    format!("{trimmed}{ellipsis}")
}

pub(super) fn truncate_mono_to_width(line: &str, max_w: f32, scale: f32) -> String {
    let normalized = normalize_preview_text(line);
    let cell_w = 6.4 * scale;
    let max_chars = (max_w / cell_w).floor().max(1.0) as usize;
    normalized.chars().take(max_chars).collect()
}

fn normalize_preview_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\u{2026}' => out.push_str("..."),
            '\u{200B}' | '\u{00AD}' | '\u{FEFF}' => {}
            'À'..='Å' => out.push('A'),
            'à'..='å' => out.push('a'),
            'Ç' => out.push('C'),
            'ç' => out.push('c'),
            'È'..='Ë' => out.push('E'),
            'è'..='ë' => out.push('e'),
            'Ì'..='Ï' => out.push('I'),
            'ì'..='ï' => out.push('i'),
            'Ñ' => out.push('N'),
            'ñ' => out.push('n'),
            'Ò'..='Ö' | 'Ø' => out.push('O'),
            'ò'..='ö' | 'ø' => out.push('o'),
            'Ù'..='Ü' => out.push('U'),
            'ù'..='ü' => out.push('u'),
            'Ý' => out.push('Y'),
            'ý' | 'ÿ' => out.push('y'),
            'ß' => out.push('s'),
            '‘' | '’' => out.push('\''),
            '“' | '”' => out.push('"'),
            '–' | '−' => out.push('-'),
            '—' => out.push('—'),
            '·' | '•' => out.push('·'),
            '\u{00A0}' | '\u{2009}' | '\u{202F}' | '\t' => out.push(' '),
            c if (' '..='~').contains(&c) => out.push(c),
            _ => out.push(' '),
        }
    }
    out
}
