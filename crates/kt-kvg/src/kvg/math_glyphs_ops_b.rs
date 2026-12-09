use super::{
    KvgPath,
    math_chars::{add_circle_subpath, add_dot_subpath, add_ellipse_subpath},
    math_glyphs_greek::{glyph_digit, glyph_greek},
    math_glyphs_latin::{glyph_lowercase_latin, glyph_uppercase_latin},
    math_glyphs_ops_a::glyph_operator_basic,
};
use std::f64::consts::PI;

fn glyph_operator_extended(ch: char) -> KvgPath {
    let mut p = KvgPath::default();
    match ch {
        '→' => {
            p.move_to(1.0, -5.0);
            p.line_to(11.8, -5.0);
            p.move_to(8.6, -8.2);
            p.line_to(12.0, -5.0);
            p.line_to(8.6, -1.8);
        }
        '←' => {
            p.move_to(12.0, -5.0);
            p.line_to(1.2, -5.0);
            p.move_to(4.4, -8.2);
            p.line_to(1.0, -5.0);
            p.line_to(4.4, -1.8);
        }
        '↔' => {
            p.move_to(1.4, -5.0);
            p.line_to(12.2, -5.0);
            p.move_to(4.4, -8.0);
            p.line_to(1.2, -5.0);
            p.line_to(4.4, -2.0);
            p.move_to(9.2, -8.0);
            p.line_to(12.4, -5.0);
            p.line_to(9.2, -2.0);
        }
        '⇒' => {
            p.move_to(1.0, -6.6);
            p.line_to(10.0, -6.6);
            p.move_to(1.0, -3.4);
            p.line_to(10.0, -3.4);
            p.move_to(8.0, -9.0);
            p.line_to(12.0, -5.0);
            p.line_to(8.0, -1.0);
        }
        '⇐' => {
            p.move_to(12.0, -6.6);
            p.line_to(3.0, -6.6);
            p.move_to(12.0, -3.4);
            p.line_to(3.0, -3.4);
            p.move_to(5.0, -9.0);
            p.line_to(1.0, -5.0);
            p.line_to(5.0, -1.0);
        }
        '⇔' => {
            p.move_to(3.2, -6.6);
            p.line_to(10.4, -6.6);
            p.move_to(3.2, -3.4);
            p.line_to(10.4, -3.4);
            p.move_to(5.0, -8.8);
            p.line_to(1.2, -5.0);
            p.line_to(5.0, -1.2);
            p.move_to(8.6, -8.8);
            p.line_to(12.4, -5.0);
            p.line_to(8.6, -1.2);
        }
        '↦' => {
            p.move_to(1.2, -7.8);
            p.line_to(1.2, -2.2);
            p.move_to(1.2, -5.0);
            p.line_to(11.8, -5.0);
            p.move_to(8.6, -8.2);
            p.line_to(12.0, -5.0);
            p.line_to(8.6, -1.8);
        }
        '↑' => {
            p.move_to(4.1, 1.0);
            p.line_to(4.1, -13.0);
            p.move_to(1.3, -9.8);
            p.line_to(4.1, -13.2);
            p.line_to(6.9, -9.8);
        }
        '↓' => {
            p.move_to(4.1, -13.2);
            p.line_to(4.1, 0.8);
            p.move_to(1.3, -2.4);
            p.line_to(4.1, 1.0);
            p.line_to(6.9, -2.4);
        }
        '∈' => {
            p.move_to(8.8, -9.5);
            p.line_to(4.8, -9.5);
            p.cubic_to(2.0, -9.5, 1.2, -7.4, 1.2, -5.0);
            p.cubic_to(1.2, -2.6, 2.0, -0.5, 4.8, -0.5);
            p.line_to(8.8, -0.5);
            p.move_to(1.4, -5.0);
            p.line_to(8.6, -5.0);
        }
        '∉' => {
            p.move_to(8.8, -9.5);
            p.line_to(4.8, -9.5);
            p.cubic_to(2.0, -9.5, 1.2, -7.4, 1.2, -5.0);
            p.cubic_to(1.2, -2.6, 2.0, -0.5, 4.8, -0.5);
            p.line_to(8.8, -0.5);
            p.move_to(1.4, -5.0);
            p.line_to(8.6, -5.0);
            p.move_to(7.8, -10.8);
            p.line_to(2.4, 0.8);
        }
        '∋' => {
            p.move_to(1.4, -9.5);
            p.line_to(5.4, -9.5);
            p.cubic_to(8.2, -9.5, 9.0, -7.4, 9.0, -5.0);
            p.cubic_to(9.0, -2.6, 8.2, -0.5, 5.4, -0.5);
            p.line_to(1.4, -0.5);
            p.move_to(1.6, -5.0);
            p.line_to(8.8, -5.0);
        }
        '⊂' => {
            p.move_to(8.8, -9.5);
            p.line_to(4.8, -9.5);
            p.cubic_to(2.0, -9.5, 1.2, -7.4, 1.2, -5.0);
            p.cubic_to(1.2, -2.6, 2.0, -0.5, 4.8, -0.5);
            p.line_to(8.8, -0.5);
        }
        '⊃' => {
            p.move_to(1.4, -9.5);
            p.line_to(5.4, -9.5);
            p.cubic_to(8.2, -9.5, 9.0, -7.4, 9.0, -5.0);
            p.cubic_to(9.0, -2.6, 8.2, -0.5, 5.4, -0.5);
            p.line_to(1.4, -0.5);
        }
        '⊆' => {
            p.move_to(8.8, -10.4);
            p.line_to(4.8, -10.4);
            p.cubic_to(2.0, -10.4, 1.2, -8.6, 1.2, -6.5);
            p.cubic_to(1.2, -4.4, 2.0, -2.6, 4.8, -2.6);
            p.line_to(8.8, -2.6);
            p.move_to(1.4, 0.0);
            p.line_to(8.8, 0.0);
        }
        '⊇' => {
            p.move_to(1.4, -10.4);
            p.line_to(5.4, -10.4);
            p.cubic_to(8.2, -10.4, 9.0, -8.6, 9.0, -6.5);
            p.cubic_to(9.0, -4.4, 8.2, -2.6, 5.4, -2.6);
            p.line_to(1.4, -2.6);
            p.move_to(1.4, 0.0);
            p.line_to(8.8, 0.0);
        }
        '∪' => {
            p.move_to(1.4, -10.0);
            p.line_to(1.4, -4.2);
            p.cubic_to(1.4, -1.2, 2.8, -0.2, 5.1, -0.2);
            p.cubic_to(7.4, -0.2, 8.8, -1.2, 8.8, -4.2);
            p.line_to(8.8, -10.0);
        }
        '∩' => {
            p.move_to(1.4, -0.2);
            p.line_to(1.4, -6.0);
            p.cubic_to(1.4, -9.0, 2.8, -10.0, 5.1, -10.0);
            p.cubic_to(7.4, -10.0, 8.8, -9.0, 8.8, -6.0);
            p.line_to(8.8, -0.2);
        }
        '∅' => {
            add_circle_subpath(&mut p, 5.1, -5.2, 3.8);
            p.move_to(8.2, -10.6);
            p.line_to(2.0, 0.2);
        }
        '⊕' => {
            add_circle_subpath(&mut p, 5.1, -5.0, 3.9);
            p.move_to(1.2, -5.0);
            p.line_to(9.0, -5.0);
            p.move_to(5.1, -8.9);
            p.line_to(5.1, -1.1);
        }
        '⊗' => {
            add_circle_subpath(&mut p, 5.1, -5.0, 3.9);
            p.move_to(2.4, -7.7);
            p.line_to(7.8, -2.3);
            p.move_to(7.8, -7.7);
            p.line_to(2.4, -2.3);
        }
        '∀' => {
            p.move_to(1.0, -14.0);
            p.line_to(5.3, 0.0);
            p.line_to(9.6, -14.0);
            p.move_to(2.6, -9.4);
            p.line_to(8.0, -9.4);
        }
        '∃' => {
            p.move_to(1.4, -14.0);
            p.line_to(8.4, -14.0);
            p.line_to(8.4, 0.0);
            p.line_to(1.4, 0.0);
            p.move_to(2.4, -7.0);
            p.line_to(8.4, -7.0);
        }
        '∄' => {
            p.move_to(1.4, -14.0);
            p.line_to(8.4, -14.0);
            p.line_to(8.4, 0.0);
            p.line_to(1.4, 0.0);
            p.move_to(2.4, -7.0);
            p.line_to(8.4, -7.0);
            p.move_to(7.8, -14.4);
            p.line_to(2.0, 0.6);
        }
        '¬' => {
            p.move_to(1.0, -6.6);
            p.line_to(8.8, -6.6);
            p.line_to(8.8, -2.4);
        }
        '∧' => {
            p.move_to(1.2, -0.6);
            p.line_to(5.0, -9.8);
            p.line_to(8.8, -0.6);
        }
        '∨' => {
            p.move_to(1.2, -9.8);
            p.line_to(5.0, -0.6);
            p.line_to(8.8, -9.8);
        }
        '⊥' => {
            p.move_to(1.0, 0.0);
            p.line_to(9.4, 0.0);
            p.move_to(5.2, -11.5);
            p.line_to(5.2, 0.0);
        }
        '∠' => {
            p.move_to(8.8, -11.2);
            p.line_to(1.2, -0.4);
            p.line_to(9.4, -0.4);
        }
        '∝' => {
            p.move_to(9.8, -8.2);
            p.cubic_to(8.4, -8.4, 7.0, -7.4, 5.8, -5.0);
            p.cubic_to(4.6, -2.4, 3.4, -1.6, 2.2, -2.0);
            p.cubic_to(1.2, -2.4, 0.9, -3.6, 0.9, -5.0);
            p.cubic_to(0.9, -6.4, 1.2, -7.6, 2.2, -8.0);
            p.cubic_to(3.4, -8.4, 4.6, -7.6, 5.8, -5.0);
            p.cubic_to(7.0, -2.6, 8.4, -1.6, 9.8, -1.8);
        }
        '~' => {
            p.move_to(1.0, -4.7);
            p.cubic_to(2.6, -7.2, 4.2, -7.2, 5.3, -5.0);
            p.cubic_to(6.4, -2.8, 8.0, -2.8, 9.6, -5.3);
        }
        '^' => {
            p.move_to(1.2, -9.6);
            p.line_to(4.1, -13.8);
            p.line_to(7.0, -9.6);
        }
        '_' => {
            p.move_to(0.8, 1.2);
            p.line_to(8.0, 1.2);
        }
        '*' => {
            let cx = 4.2;
            let cy = -7.4;
            let r = 3.0;
            for k in 0..3 {
                let a = (k as f64) * PI / 3.0;
                let (s, c) = a.sin_cos();
                p.move_to(cx - r * s, cy - r * c);
                p.line_to(cx + r * s, cy + r * c);
            }
        }
        '¯' => {
            p.move_to(0.8, -13.0);
            p.line_to(8.2, -13.0);
        }
        '˙' => add_dot_subpath(&mut p, 2.3, -12.6),
        '¨' => {
            add_dot_subpath(&mut p, 2.0, -12.6);
            add_dot_subpath(&mut p, 5.2, -12.6);
        }
        '…' => {
            add_dot_subpath(&mut p, 2.1, -0.6);
            add_dot_subpath(&mut p, 6.1, -0.6);
            add_dot_subpath(&mut p, 10.1, -0.6);
        }
        '⋯' => {
            add_dot_subpath(&mut p, 2.1, -5.0);
            add_dot_subpath(&mut p, 6.1, -5.0);
            add_dot_subpath(&mut p, 10.1, -5.0);
        }
        '%' => {
            add_circle_subpath(&mut p, 3.0, -11.4, 2.0);
            add_circle_subpath(&mut p, 8.8, -2.4, 2.0);
            p.move_to(9.4, -14.0);
            p.line_to(2.4, 0.0);
        }
        '&' => {
            p.move_to(9.2, 0.0);
            p.line_to(2.8, -8.2);
            p.cubic_to(1.6, -10.0, 2.0, -13.8, 4.6, -13.8);
            p.cubic_to(6.6, -13.8, 7.2, -12.2, 6.6, -10.4);
            p.cubic_to(6.0, -8.6, 1.2, -6.2, 1.2, -3.2);
            p.cubic_to(1.2, -0.6, 3.2, 0.2, 5.2, 0.2);
            p.cubic_to(7.0, 0.2, 8.4, -1.6, 9.2, -5.0);
        }
        '#' => {
            p.move_to(3.6, -13.0);
            p.line_to(2.2, 0.0);
            p.move_to(8.0, -13.0);
            p.line_to(6.6, 0.0);
            p.move_to(1.0, -9.0);
            p.line_to(9.4, -9.0);
            p.move_to(0.6, -4.0);
            p.line_to(9.0, -4.0);
        }
        '@' => {
            add_ellipse_subpath(&mut p, 6.0, -5.2, 2.2, 2.8);
            p.move_to(8.2, -8.0);
            p.line_to(8.2, -3.2);
            p.cubic_to(8.2, -1.8, 10.6, -2.0, 10.8, -5.8);
            p.cubic_to(11.0, -10.4, 8.6, -12.6, 5.8, -12.6);
            p.cubic_to(2.6, -12.6, 1.2, -9.8, 1.2, -5.6);
            p.cubic_to(1.2, -1.0, 3.4, 0.8, 6.8, 0.8);
            p.quad_to(8.8, 0.8, 10.0, -0.4);
        }
        // Fallback for any truly unmapped character: crisp centered dot (never a tofu box!)
        _ => add_dot_subpath(&mut p, 2.7, -5.0),
    }
    p
}

pub(super) fn build_char_glyph_path(ch: char) -> KvgPath {
    if let Some(p) = glyph_uppercase_latin(ch) {
        return p;
    }
    if let Some(p) = glyph_lowercase_latin(ch) {
        return p;
    }
    if let Some(p) = glyph_digit(ch) {
        return p;
    }
    if let Some(p) = glyph_greek(ch) {
        return p;
    }
    if let Some(p) = glyph_operator_basic(ch) {
        return p;
    }
    glyph_operator_extended(ch)
}
