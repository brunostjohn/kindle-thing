use super::{KvgPath, math_chars::GlyphKey, math_glyphs_ops_b::build_char_glyph_path};

pub(super) fn tall_delim_width(ch: char, h: f64) -> f64 {
    match ch {
        '(' | ')' => (5.6 + h * 0.055).min(9.6),
        '[' | ']' | '⌈' | '⌉' | '⌊' | '⌋' => 6.4,
        '{' | '}' => 8.4,
        '|' => 4.8,
        '‖' | '∥' => 6.8,
        '⟨' | '⟩' => (6.6 + h * 0.04).min(9.6),
        _ => 6.4,
    }
}

fn build_tall_delim_path(ch: char, height_q: u16) -> KvgPath {
    let h = (height_q as f64 * 0.5).max(16.0);
    let w = tall_delim_width(ch, h);
    let m = h * 0.5;
    let mut p = KvgPath::default();
    match ch {
        '(' => {
            p.move_to(w - 1.2, 0.0);
            p.cubic_to(1.4, h * 0.22, 1.4, h * 0.78, w - 1.2, h);
        }
        ')' => {
            p.move_to(1.2, 0.0);
            p.cubic_to(w - 1.4, h * 0.22, w - 1.4, h * 0.78, 1.2, h);
        }
        '[' => {
            p.move_to(5.2, 0.0);
            p.line_to(1.6, 0.0);
            p.line_to(1.6, h);
            p.line_to(5.2, h);
        }
        ']' => {
            p.move_to(1.2, 0.0);
            p.line_to(4.8, 0.0);
            p.line_to(4.8, h);
            p.line_to(1.2, h);
        }
        '{' => {
            let corner = (h * 0.14).clamp(2.5, 6.0);
            let mid_bend = (h * 0.12).clamp(2.5, 5.0);
            p.move_to(7.0, 0.0);
            p.cubic_to(3.8, 0.0, 4.2, corner, 4.2, m - mid_bend);
            p.cubic_to(4.2, m - 1.0, 3.0, m, 1.2, m);
            p.cubic_to(3.0, m, 4.2, m + 1.0, 4.2, m + mid_bend);
            p.cubic_to(4.2, h - corner, 3.8, h, 7.0, h);
        }
        '}' => {
            let corner = (h * 0.14).clamp(2.5, 6.0);
            let mid_bend = (h * 0.12).clamp(2.5, 5.0);
            p.move_to(1.4, 0.0);
            p.cubic_to(4.6, 0.0, 4.2, corner, 4.2, m - mid_bend);
            p.cubic_to(4.2, m - 1.0, 5.4, m, 7.2, m);
            p.cubic_to(5.4, m, 4.2, m + 1.0, 4.2, m + mid_bend);
            p.cubic_to(4.2, h - corner, 4.6, h, 1.4, h);
        }
        '|' => {
            p.move_to(2.4, 0.0);
            p.line_to(2.4, h);
        }
        '‖' | '∥' => {
            p.move_to(2.0, 0.0);
            p.line_to(2.0, h);
            p.move_to(4.8, 0.0);
            p.line_to(4.8, h);
        }
        '⟨' => {
            p.move_to(w - 1.2, 0.0);
            p.line_to(1.4, m);
            p.line_to(w - 1.2, h);
        }
        '⟩' => {
            p.move_to(1.2, 0.0);
            p.line_to(w - 1.4, m);
            p.line_to(1.2, h);
        }
        '⌈' => {
            p.move_to(5.2, 0.0);
            p.line_to(1.6, 0.0);
            p.line_to(1.6, h);
        }
        '⌉' => {
            p.move_to(1.2, 0.0);
            p.line_to(4.8, 0.0);
            p.line_to(4.8, h);
        }
        '⌊' => {
            p.move_to(1.6, 0.0);
            p.line_to(1.6, h);
            p.line_to(5.2, h);
        }
        '⌋' => {
            p.move_to(4.8, 0.0);
            p.line_to(4.8, h);
            p.line_to(1.2, h);
        }
        _ => {
            p.move_to(3.2, 0.0);
            p.line_to(3.2, h);
        }
    }
    p
}

pub(super) const RADICAL_SURD_W: f64 = 10.5;
pub(super) const RADICAL_TOP_CLEAR: f64 = 3.5;

fn build_radical_path(rad_w_q: u16, ascent_q: u16, descent_q: u16) -> KvgPath {
    let rw = (rad_w_q as f64 * 0.5).max(4.0);
    let ra = (ascent_q as f64 * 0.5).max(8.0);
    let rd = (descent_q as f64 * 0.5).max(0.5);
    let top_y = -(ra + RADICAL_TOP_CLEAR);
    let bot_y = rd + 0.5;
    let hook_y = ((top_y + bot_y) * 0.5 + 1.5).clamp(top_y + 4.5, bot_y - 4.0);

    let mut p = KvgPath(Vec::with_capacity(15));
    p.move_to(0.8, hook_y + 1.4);
    p.line_to(2.8, hook_y);
    p.line_to(5.4, bot_y);
    p.line_to(RADICAL_SURD_W, top_y);
    p.line_to(RADICAL_SURD_W + rw + 2.5, top_y);
    p
}

fn build_wide_accent_path(ch: char, width_q: u16) -> KvgPath {
    let w = (width_q as f64 * 0.5).max(6.0);
    let mut p = KvgPath::default();
    match ch {
        '^' => {
            p.move_to(0.4, 0.0);
            p.line_to(w * 0.5, -3.2);
            p.line_to(w - 0.4, 0.0);
        }
        '~' => {
            p.move_to(0.4, -0.8);
            p.cubic_to(w * 0.25, -3.6, w * 0.42, -3.6, w * 0.5, -1.4);
            p.cubic_to(w * 0.58, 0.8, w * 0.75, 0.8, w - 0.4, -2.0);
        }
        '→' => {
            p.move_to(0.4, -1.8);
            p.line_to(w - 0.6, -1.8);
            p.move_to((w - 3.6).max(w * 0.6), -4.2);
            p.line_to(w - 0.4, -1.8);
            p.line_to((w - 3.6).max(w * 0.6), 0.6);
        }
        '←' => {
            p.move_to(w - 0.4, -1.8);
            p.line_to(0.6, -1.8);
            p.move_to(3.6_f64.min(w * 0.4), -4.2);
            p.line_to(0.4, -1.8);
            p.line_to(3.6_f64.min(w * 0.4), 0.6);
        }
        '↔' => {
            p.move_to(0.8, -1.8);
            p.line_to(w - 0.8, -1.8);
            p.move_to(3.4_f64.min(w * 0.35), -4.0);
            p.line_to(0.4, -1.8);
            p.line_to(3.4_f64.min(w * 0.35), 0.4);
            p.move_to((w - 3.4).max(w * 0.65), -4.0);
            p.line_to(w - 0.4, -1.8);
            p.line_to((w - 3.4).max(w * 0.65), 0.4);
        }
        _ => {
            p.move_to(0.0, 0.0);
            p.line_to(w, 0.0);
        }
    }
    p
}

pub(super) fn build_glyph_key_path(key: GlyphKey) -> KvgPath {
    match key {
        GlyphKey::FontChar(ch, italic) => {
            if let Some((mg, _)) = crate::kvg_math_font::lookup_math_glyph(ch, italic) {
                mg.to_kvg_path()
            } else {
                build_char_glyph_path(ch)
            }
        }
        GlyphKey::Char(ch) => build_char_glyph_path(ch),
        GlyphKey::HBar(len_q) => {
            let w = (len_q as f64 * 0.5).max(2.0);
            let mut p = KvgPath(Vec::with_capacity(6));
            p.move_to(0.0, 0.0);
            p.line_to(w, 0.0);
            p
        }
        GlyphKey::Radical(rw_q, ra_q, rd_q) => build_radical_path(rw_q, ra_q, rd_q),
        GlyphKey::TallDelim(ch, h_q) => build_tall_delim_path(ch, h_q),
        GlyphKey::WideAccent(ch, w_q) => build_wide_accent_path(ch, w_q),
    }
}
