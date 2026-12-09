use super::{
    KvgPath,
    math_chars::{add_circle_subpath, add_dot_subpath},
};

pub(super) fn glyph_operator_basic(ch: char) -> Option<KvgPath> {
    let mut p = KvgPath::default();
    match ch {
        '+' => {
            p.move_to(1.0, -5.0);
            p.line_to(9.5, -5.0);
            p.move_to(5.25, -9.25);
            p.line_to(5.25, -0.75);
        }
        '−' | '-' => {
            p.move_to(1.0, -5.0);
            p.line_to(9.5, -5.0);
        }
        '×' => {
            p.move_to(1.8, -8.4);
            p.line_to(8.2, -1.6);
            p.move_to(8.2, -8.4);
            p.line_to(1.8, -1.6);
        }
        '·' => add_dot_subpath(&mut p, 2.7, -5.0),
        '∘' => add_circle_subpath(&mut p, 2.7, -5.0, 1.9),
        '÷' => {
            p.move_to(1.0, -5.0);
            p.line_to(9.5, -5.0);
            add_dot_subpath(&mut p, 5.25, -8.4);
            add_dot_subpath(&mut p, 5.25, -1.6);
        }
        '=' => {
            p.move_to(1.0, -6.9);
            p.line_to(9.5, -6.9);
            p.move_to(1.0, -3.1);
            p.line_to(9.5, -3.1);
        }
        '≠' => {
            p.move_to(1.0, -6.9);
            p.line_to(9.5, -6.9);
            p.move_to(1.0, -3.1);
            p.line_to(9.5, -3.1);
            p.move_to(7.6, -10.2);
            p.line_to(2.9, 0.2);
        }
        '≈' => {
            p.move_to(1.0, -6.6);
            p.cubic_to(2.6, -8.8, 4.4, -8.8, 5.4, -6.9);
            p.cubic_to(6.4, -5.0, 8.2, -5.0, 9.8, -7.2);
            p.move_to(1.0, -2.8);
            p.cubic_to(2.6, -5.0, 4.4, -5.0, 5.4, -3.1);
            p.cubic_to(6.4, -1.2, 8.2, -1.2, 9.8, -3.4);
        }
        '≃' => {
            p.move_to(1.0, -6.6);
            p.cubic_to(2.6, -8.8, 4.4, -8.8, 5.4, -6.9);
            p.cubic_to(6.4, -5.0, 8.2, -5.0, 9.8, -7.2);
            p.move_to(1.0, -2.6);
            p.line_to(9.8, -2.6);
        }
        '≅' => {
            p.move_to(1.0, -8.2);
            p.cubic_to(2.6, -10.2, 4.4, -10.2, 5.4, -8.5);
            p.cubic_to(6.4, -6.8, 8.2, -6.8, 9.8, -8.8);
            p.move_to(1.0, -4.8);
            p.line_to(9.8, -4.8);
            p.move_to(1.0, -1.8);
            p.line_to(9.8, -1.8);
        }
        '≡' => {
            p.move_to(1.0, -8.0);
            p.line_to(9.5, -8.0);
            p.move_to(1.0, -5.0);
            p.line_to(9.5, -5.0);
            p.move_to(1.0, -2.0);
            p.line_to(9.5, -2.0);
        }
        '<' => {
            p.move_to(8.8, -9.0);
            p.line_to(1.4, -5.0);
            p.line_to(8.8, -1.0);
        }
        '>' => {
            p.move_to(1.4, -9.0);
            p.line_to(8.8, -5.0);
            p.line_to(1.4, -1.0);
        }
        '≤' => {
            p.move_to(8.8, -10.2);
            p.line_to(1.4, -6.5);
            p.line_to(8.8, -2.8);
            p.move_to(1.4, -0.4);
            p.line_to(8.8, -0.4);
        }
        '≥' => {
            p.move_to(1.4, -10.2);
            p.line_to(8.8, -6.5);
            p.line_to(1.4, -2.8);
            p.move_to(1.4, -0.4);
            p.line_to(8.8, -0.4);
        }
        '≪' => {
            p.move_to(7.0, -9.0);
            p.line_to(1.2, -5.0);
            p.line_to(7.0, -1.0);
            p.move_to(12.0, -9.0);
            p.line_to(6.2, -5.0);
            p.line_to(12.0, -1.0);
        }
        '≫' => {
            p.move_to(1.2, -9.0);
            p.line_to(7.0, -5.0);
            p.line_to(1.2, -1.0);
            p.move_to(6.2, -9.0);
            p.line_to(12.0, -5.0);
            p.line_to(6.2, -1.0);
        }
        '±' => {
            p.move_to(1.0, -6.8);
            p.line_to(9.5, -6.8);
            p.move_to(5.25, -10.8);
            p.line_to(5.25, -2.8);
            p.move_to(1.0, -0.6);
            p.line_to(9.5, -0.6);
        }
        '∓' => {
            p.move_to(1.0, -9.6);
            p.line_to(9.5, -9.6);
            p.move_to(1.0, -3.8);
            p.line_to(9.5, -3.8);
            p.move_to(5.25, -7.6);
            p.line_to(5.25, 0.0);
        }
        '∞' => {
            p.move_to(6.8, -5.0);
            p.cubic_to(5.2, -8.2, 3.4, -8.6, 2.2, -8.2);
            p.cubic_to(1.1, -7.7, 0.8, -6.4, 0.8, -5.0);
            p.cubic_to(0.8, -3.6, 1.1, -2.3, 2.2, -1.8);
            p.cubic_to(3.4, -1.4, 5.2, -1.8, 6.8, -5.0);
            p.cubic_to(8.4, -8.2, 10.2, -8.6, 11.4, -8.2);
            p.cubic_to(12.5, -7.7, 12.8, -6.4, 12.8, -5.0);
            p.cubic_to(12.8, -3.6, 12.5, -2.3, 11.4, -1.8);
            p.cubic_to(10.2, -1.4, 8.4, -1.8, 6.8, -5.0);
            p.close();
        }
        '∂' => {
            p.move_to(2.2, -12.4);
            p.cubic_to(3.2, -14.0, 5.0, -14.2, 6.4, -13.4);
            p.cubic_to(8.0, -12.4, 8.4, -9.6, 8.2, -5.8);
            p.cubic_to(8.0, -1.8, 6.4, 0.2, 4.2, 0.2);
            p.cubic_to(2.0, 0.2, 1.0, -1.6, 1.0, -4.0);
            p.cubic_to(1.0, -6.6, 2.4, -8.6, 4.8, -8.6);
            p.cubic_to(6.6, -8.6, 7.8, -7.2, 8.2, -5.4);
        }
        '∇' => {
            p.move_to(1.0, -14.0);
            p.line_to(10.2, -14.0);
            p.line_to(5.6, 0.0);
            p.close();
        }
        '∑' => {
            p.move_to(12.0, -12.6);
            p.line_to(12.0, -15.0);
            p.line_to(1.4, -15.0);
            p.line_to(7.8, -5.0);
            p.line_to(1.4, 5.0);
            p.line_to(12.0, 5.0);
            p.line_to(12.0, 2.6);
        }
        '∏' => {
            p.move_to(1.4, -15.0);
            p.line_to(12.0, -15.0);
            p.move_to(3.2, -15.0);
            p.line_to(3.2, 5.0);
            p.move_to(10.2, -15.0);
            p.line_to(10.2, 5.0);
            p.move_to(1.6, 5.0);
            p.line_to(4.8, 5.0);
            p.move_to(8.6, 5.0);
            p.line_to(11.8, 5.0);
        }
        '∫' => {
            p.move_to(8.4, -14.4);
            p.cubic_to(7.6, -15.8, 6.0, -15.8, 5.5, -13.2);
            p.line_to(3.7, 3.2);
            p.cubic_to(3.2, 5.8, 1.6, 5.8, 0.8, 4.4);
        }
        '∮' => {
            p.move_to(8.9, -14.4);
            p.cubic_to(8.1, -15.8, 6.5, -15.8, 6.0, -13.2);
            p.line_to(4.2, 3.2);
            p.cubic_to(3.7, 5.8, 2.1, 5.8, 1.3, 4.4);
            add_circle_subpath(&mut p, 5.1, -5.0, 3.1);
        }
        '√' => {
            p.move_to(0.8, -6.5);
            p.line_to(2.4, -7.2);
            p.line_to(4.2, 0.0);
            p.line_to(8.8, -14.5);
        }
        '(' => {
            p.move_to(5.0, -14.8);
            p.cubic_to(1.2, -11.0, 1.2, -1.0, 5.0, 3.0);
        }
        ')' => {
            p.move_to(1.2, -14.8);
            p.cubic_to(5.0, -11.0, 5.0, -1.0, 1.2, 3.0);
        }
        '[' => {
            p.move_to(4.8, -14.8);
            p.line_to(1.8, -14.8);
            p.line_to(1.8, 3.0);
            p.line_to(4.8, 3.0);
        }
        ']' => {
            p.move_to(1.0, -14.8);
            p.line_to(4.0, -14.8);
            p.line_to(4.0, 3.0);
            p.line_to(1.0, 3.0);
        }
        '{' => {
            p.move_to(5.6, -14.8);
            p.cubic_to(3.2, -14.8, 3.4, -12.6, 3.4, -9.2);
            p.cubic_to(3.4, -6.8, 2.4, -5.9, 1.0, -5.9);
            p.cubic_to(2.4, -5.9, 3.4, -5.0, 3.4, -2.6);
            p.cubic_to(3.4, 0.8, 3.2, 3.0, 5.6, 3.0);
        }
        '}' => {
            p.move_to(1.2, -14.8);
            p.cubic_to(3.6, -14.8, 3.4, -12.6, 3.4, -9.2);
            p.cubic_to(3.4, -6.8, 4.4, -5.9, 5.8, -5.9);
            p.cubic_to(4.4, -5.9, 3.4, -5.0, 3.4, -2.6);
            p.cubic_to(3.4, 0.8, 3.6, 3.0, 1.2, 3.0);
        }
        '|' => {
            p.move_to(2.3, -14.8);
            p.line_to(2.3, 3.0);
        }
        '‖' | '∥' => {
            p.move_to(2.0, -14.8);
            p.line_to(2.0, 3.0);
            p.move_to(4.6, -14.8);
            p.line_to(4.6, 3.0);
        }
        '⟨' => {
            p.move_to(5.4, -14.8);
            p.line_to(1.2, -5.9);
            p.line_to(5.4, 3.0);
        }
        '⟩' => {
            p.move_to(1.0, -14.8);
            p.line_to(5.2, -5.9);
            p.line_to(1.0, 3.0);
        }
        '⌈' => {
            p.move_to(5.2, -14.8);
            p.line_to(1.8, -14.8);
            p.line_to(1.8, 3.0);
        }
        '⌉' => {
            p.move_to(1.2, -14.8);
            p.line_to(4.6, -14.8);
            p.line_to(4.6, 3.0);
        }
        '⌊' => {
            p.move_to(1.8, -14.8);
            p.line_to(1.8, 3.0);
            p.line_to(5.2, 3.0);
        }
        '⌋' => {
            p.move_to(4.6, -14.8);
            p.line_to(4.6, 3.0);
            p.line_to(1.2, 3.0);
        }
        '/' => {
            p.move_to(1.2, 2.5);
            p.line_to(6.6, -14.5);
        }
        '\\' | '∖' => {
            p.move_to(1.2, -14.5);
            p.line_to(6.6, 2.5);
        }
        ',' => {
            add_dot_subpath(&mut p, 2.2, -0.6);
            p.move_to(2.5, -0.4);
            p.quad_to(2.6, 1.8, 1.2, 3.0);
        }
        '.' => add_dot_subpath(&mut p, 2.2, -0.6),
        ':' => {
            add_dot_subpath(&mut p, 2.4, -7.8);
            add_dot_subpath(&mut p, 2.4, -0.8);
        }
        ';' => {
            add_dot_subpath(&mut p, 2.4, -7.8);
            add_dot_subpath(&mut p, 2.4, -0.6);
            p.move_to(2.7, -0.4);
            p.quad_to(2.8, 1.8, 1.4, 3.0);
        }
        '!' => {
            p.move_to(2.4, -14.0);
            p.line_to(2.4, -3.6);
            add_dot_subpath(&mut p, 2.4, -0.6);
        }
        '?' => {
            p.move_to(1.6, -11.4);
            p.cubic_to(1.8, -13.6, 3.2, -14.2, 4.6, -14.2);
            p.cubic_to(6.4, -14.2, 7.2, -12.8, 7.2, -11.0);
            p.cubic_to(7.2, -9.0, 5.4, -8.0, 4.4, -6.6);
            p.line_to(4.4, -3.8);
            add_dot_subpath(&mut p, 4.4, -0.6);
        }
        '′' => {
            p.move_to(2.8, -14.2);
            p.line_to(1.4, -9.6);
        }
        '″' => {
            p.move_to(2.5, -14.2);
            p.line_to(1.2, -9.6);
            p.move_to(5.5, -14.2);
            p.line_to(4.2, -9.6);
        }
        '°' => add_circle_subpath(&mut p, 3.1, -12.2, 1.8),
        _ => return None,
    }
    Some(p)
}
