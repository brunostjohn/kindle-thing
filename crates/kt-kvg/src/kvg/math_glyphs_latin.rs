use super::{
    KvgPath,
    math_chars::{add_dot_subpath, add_ellipse_subpath},
};

pub(super) fn glyph_uppercase_latin(ch: char) -> Option<KvgPath> {
    let mut p = KvgPath::default();
    match ch {
        'A' => {
            p.move_to(1.0, 0.0);
            p.line_to(5.25, -14.0);
            p.line_to(9.5, 0.0);
            p.move_to(2.5, -4.6);
            p.line_to(8.0, -4.6);
        }
        'B' => {
            p.move_to(1.5, 0.0);
            p.line_to(1.5, -14.0);
            p.line_to(5.4, -14.0);
            p.cubic_to(8.5, -14.0, 8.5, -7.4, 5.4, -7.4);
            p.line_to(1.5, -7.4);
            p.move_to(5.4, -7.4);
            p.cubic_to(9.2, -7.4, 9.2, 0.0, 5.6, 0.0);
            p.line_to(1.5, 0.0);
        }
        'C' => {
            p.move_to(8.8, -11.4);
            p.cubic_to(7.8, -13.6, 6.0, -14.2, 4.6, -14.2);
            p.cubic_to(1.8, -14.2, 1.0, -11.2, 1.0, -7.0);
            p.cubic_to(1.0, -2.8, 1.8, 0.2, 4.6, 0.2);
            p.cubic_to(6.2, 0.2, 7.8, -0.5, 8.8, -2.6);
        }
        'D' => {
            p.move_to(1.5, 0.0);
            p.line_to(1.5, -14.0);
            p.line_to(4.6, -14.0);
            p.cubic_to(8.8, -14.0, 9.4, -10.5, 9.4, -7.0);
            p.cubic_to(9.4, -3.5, 8.8, 0.0, 4.6, 0.0);
            p.close();
        }
        'E' => {
            p.move_to(8.3, -14.0);
            p.line_to(1.5, -14.0);
            p.line_to(1.5, 0.0);
            p.line_to(8.5, 0.0);
            p.move_to(1.5, -7.2);
            p.line_to(7.2, -7.2);
        }
        'F' => {
            p.move_to(8.2, -14.0);
            p.line_to(1.5, -14.0);
            p.line_to(1.5, 0.0);
            p.move_to(1.5, -7.2);
            p.line_to(7.0, -7.2);
        }
        'G' => {
            p.move_to(9.0, -11.4);
            p.cubic_to(8.0, -13.6, 6.2, -14.2, 4.8, -14.2);
            p.cubic_to(1.8, -14.2, 1.0, -11.2, 1.0, -7.0);
            p.cubic_to(1.0, -2.6, 2.0, 0.2, 5.2, 0.2);
            p.cubic_to(7.2, 0.2, 8.6, -0.8, 9.2, -2.4);
            p.line_to(9.2, -6.5);
            p.line_to(5.4, -6.5);
        }
        'H' => {
            p.move_to(1.5, -14.0);
            p.line_to(1.5, 0.0);
            p.move_to(9.0, -14.0);
            p.line_to(9.0, 0.0);
            p.move_to(1.5, -7.2);
            p.line_to(9.0, -7.2);
        }
        'I' => {
            p.move_to(2.9, -14.0);
            p.line_to(2.9, 0.0);
            p.move_to(1.1, -14.0);
            p.line_to(4.7, -14.0);
            p.move_to(1.1, 0.0);
            p.line_to(4.7, 0.0);
        }
        'J' => {
            p.move_to(3.0, -14.0);
            p.line_to(7.2, -14.0);
            p.move_to(6.2, -14.0);
            p.line_to(6.2, -3.8);
            p.cubic_to(6.2, -0.5, 4.6, 0.2, 3.0, 0.2);
            p.quad_to(1.2, 0.2, 1.0, -1.8);
        }
        'K' => {
            p.move_to(1.5, -14.0);
            p.line_to(1.5, 0.0);
            p.move_to(8.8, -14.0);
            p.line_to(1.5, -6.2);
            p.move_to(3.8, -8.7);
            p.line_to(9.0, 0.0);
        }
        'L' => {
            p.move_to(1.5, -14.0);
            p.line_to(1.5, 0.0);
            p.line_to(8.0, 0.0);
        }
        'M' => {
            p.move_to(1.4, 0.0);
            p.line_to(1.4, -14.0);
            p.line_to(6.25, -3.5);
            p.line_to(11.1, -14.0);
            p.line_to(11.1, 0.0);
        }
        'N' => {
            p.move_to(1.5, 0.0);
            p.line_to(1.5, -14.0);
            p.line_to(9.0, 0.0);
            p.line_to(9.0, -14.0);
        }
        'O' => add_ellipse_subpath(&mut p, 5.5, -7.0, 4.3, 7.1),
        'P' => {
            p.move_to(1.5, 0.0);
            p.line_to(1.5, -14.0);
            p.line_to(5.6, -14.0);
            p.cubic_to(9.0, -14.0, 9.0, -6.8, 5.6, -6.8);
            p.line_to(1.5, -6.8);
        }
        'Q' => {
            add_ellipse_subpath(&mut p, 5.5, -7.0, 4.3, 7.1);
            p.move_to(6.3, -3.0);
            p.line_to(10.0, 1.0);
        }
        'R' => {
            p.move_to(1.5, 0.0);
            p.line_to(1.5, -14.0);
            p.line_to(5.5, -14.0);
            p.cubic_to(8.8, -14.0, 8.8, -7.0, 5.5, -7.0);
            p.line_to(1.5, -7.0);
            p.move_to(5.4, -7.0);
            p.line_to(9.0, 0.0);
        }
        'S' => {
            p.move_to(8.2, -11.6);
            p.cubic_to(7.6, -13.8, 5.8, -14.2, 4.4, -14.2);
            p.cubic_to(2.0, -14.2, 1.2, -12.6, 1.2, -10.8);
            p.cubic_to(1.2, -8.4, 3.4, -7.8, 5.2, -7.2);
            p.cubic_to(7.6, -6.4, 8.6, -5.2, 8.6, -3.3);
            p.cubic_to(8.6, -0.8, 6.6, 0.2, 4.4, 0.2);
            p.cubic_to(2.4, 0.2, 1.2, -0.8, 1.0, -2.5);
        }
        'T' => {
            p.move_to(0.8, -14.0);
            p.line_to(9.0, -14.0);
            p.move_to(4.9, -14.0);
            p.line_to(4.9, 0.0);
        }
        'U' => {
            p.move_to(1.5, -14.0);
            p.line_to(1.5, -4.5);
            p.cubic_to(1.5, -0.5, 3.2, 0.2, 5.25, 0.2);
            p.cubic_to(7.3, 0.2, 9.0, -0.5, 9.0, -4.5);
            p.line_to(9.0, -14.0);
        }
        'V' => {
            p.move_to(1.0, -14.0);
            p.line_to(5.0, 0.0);
            p.line_to(9.0, -14.0);
        }
        'W' => {
            p.move_to(0.9, -14.0);
            p.line_to(3.6, 0.0);
            p.line_to(6.7, -9.5);
            p.line_to(9.8, 0.0);
            p.line_to(12.5, -14.0);
        }
        'X' => {
            p.move_to(1.2, -14.0);
            p.line_to(8.6, 0.0);
            p.move_to(8.6, -14.0);
            p.line_to(1.2, 0.0);
        }
        'Y' => {
            p.move_to(1.0, -14.0);
            p.line_to(4.9, -6.8);
            p.line_to(8.8, -14.0);
            p.move_to(4.9, -6.8);
            p.line_to(4.9, 0.0);
        }
        'Z' => {
            p.move_to(1.2, -14.0);
            p.line_to(8.3, -14.0);
            p.line_to(1.2, 0.0);
            p.line_to(8.5, 0.0);
        }
        _ => return None,
    }
    Some(p)
}

pub(super) fn glyph_lowercase_latin(ch: char) -> Option<KvgPath> {
    let mut p = KvgPath::default();
    match ch {
        'a' => {
            p.move_to(7.5, -6.8);
            p.cubic_to(7.1, -9.0, 5.6, -9.6, 4.2, -9.6);
            p.cubic_to(1.8, -9.6, 1.0, -7.5, 1.0, -4.8);
            p.cubic_to(1.0, -2.0, 1.8, 0.2, 4.2, 0.2);
            p.cubic_to(5.8, 0.2, 7.1, -0.8, 7.5, -2.8);
            p.move_to(7.5, -9.5);
            p.line_to(7.5, -1.0);
            p.quad_to(7.5, 0.1, 8.3, 0.0);
        }
        'b' => {
            p.move_to(1.5, -14.0);
            p.line_to(1.5, 0.0);
            p.move_to(1.5, -7.0);
            p.cubic_to(2.2, -9.2, 3.8, -9.6, 5.0, -9.6);
            p.cubic_to(7.4, -9.6, 8.2, -7.4, 8.2, -4.8);
            p.cubic_to(8.2, -2.0, 7.4, 0.2, 5.0, 0.2);
            p.cubic_to(3.6, 0.2, 2.2, -0.5, 1.5, -2.2);
        }
        'c' => {
            p.move_to(7.2, -7.5);
            p.cubic_to(6.6, -9.2, 5.4, -9.6, 4.2, -9.6);
            p.cubic_to(1.8, -9.6, 1.0, -7.5, 1.0, -4.75);
            p.cubic_to(1.0, -2.0, 1.8, 0.2, 4.2, 0.2);
            p.cubic_to(5.6, 0.2, 6.7, -0.5, 7.3, -2.0);
        }
        'd' => {
            p.move_to(7.7, -14.0);
            p.line_to(7.7, 0.0);
            p.move_to(7.7, -7.0);
            p.cubic_to(7.0, -9.2, 5.4, -9.6, 4.2, -9.6);
            p.cubic_to(1.8, -9.6, 1.0, -7.4, 1.0, -4.8);
            p.cubic_to(1.0, -2.0, 1.8, 0.2, 4.2, 0.2);
            p.cubic_to(5.6, 0.2, 7.0, -0.5, 7.7, -2.2);
        }
        'e' => {
            p.move_to(1.1, -5.0);
            p.line_to(7.7, -5.0);
            p.cubic_to(7.8, -7.8, 6.5, -9.6, 4.4, -9.6);
            p.cubic_to(2.0, -9.6, 1.0, -7.5, 1.0, -4.8);
            p.cubic_to(1.0, -1.8, 2.1, 0.2, 4.6, 0.2);
            p.cubic_to(6.0, 0.2, 7.0, -0.4, 7.6, -1.6);
        }
        'f' => {
            p.move_to(5.8, -13.4);
            p.cubic_to(5.0, -14.2, 3.4, -14.2, 2.8, -12.4);
            p.line_to(2.8, 0.0);
            p.move_to(0.8, -9.2);
            p.line_to(5.4, -9.2);
        }
        'g' => {
            p.move_to(7.6, -6.8);
            p.cubic_to(7.0, -9.1, 5.5, -9.6, 4.2, -9.6);
            p.cubic_to(1.8, -9.6, 1.0, -7.5, 1.0, -4.8);
            p.cubic_to(1.0, -2.2, 1.8, -0.1, 4.2, -0.1);
            p.cubic_to(5.6, -0.1, 7.0, -0.9, 7.6, -2.8);
            p.move_to(7.6, -9.5);
            p.line_to(7.6, 1.0);
            p.cubic_to(7.6, 3.4, 6.2, 4.1, 4.2, 4.1);
            p.cubic_to(2.6, 4.1, 1.6, 3.4, 1.3, 2.3);
        }
        'h' => {
            p.move_to(1.5, -14.0);
            p.line_to(1.5, 0.0);
            p.move_to(1.5, -6.5);
            p.cubic_to(2.2, -9.0, 3.8, -9.6, 5.2, -9.6);
            p.cubic_to(6.8, -9.6, 7.6, -8.5, 7.6, -6.4);
            p.line_to(7.6, 0.0);
        }
        'i' => {
            p.move_to(2.3, -9.3);
            p.line_to(2.3, 0.0);
            add_dot_subpath(&mut p, 2.3, -12.6);
        }
        'j' => {
            p.move_to(3.1, -9.3);
            p.line_to(3.1, 1.2);
            p.cubic_to(3.1, 3.5, 2.1, 4.1, 0.7, 3.8);
            add_dot_subpath(&mut p, 3.1, -12.6);
        }
        'k' => {
            p.move_to(1.5, -14.0);
            p.line_to(1.5, 0.0);
            p.move_to(7.3, -9.5);
            p.line_to(1.5, -4.2);
            p.move_to(3.5, -6.0);
            p.line_to(7.6, 0.0);
        }
        'l' => {
            p.move_to(2.2, -14.0);
            p.line_to(2.2, -1.2);
            p.quad_to(2.2, 0.1, 3.7, 0.0);
        }
        'm' => {
            p.move_to(1.4, -9.5);
            p.line_to(1.4, 0.0);
            p.move_to(1.4, -6.8);
            p.cubic_to(2.0, -9.0, 3.2, -9.6, 4.3, -9.6);
            p.cubic_to(5.8, -9.6, 6.5, -8.5, 6.5, -6.5);
            p.line_to(6.5, 0.0);
            p.move_to(6.5, -6.8);
            p.cubic_to(7.1, -9.0, 8.3, -9.6, 9.4, -9.6);
            p.cubic_to(10.9, -9.6, 11.6, -8.5, 11.6, -6.5);
            p.line_to(11.6, 0.0);
        }
        'n' => {
            p.move_to(1.5, -9.5);
            p.line_to(1.5, 0.0);
            p.move_to(1.5, -6.8);
            p.cubic_to(2.2, -9.0, 3.8, -9.6, 5.2, -9.6);
            p.cubic_to(6.8, -9.6, 7.6, -8.5, 7.6, -6.4);
            p.line_to(7.6, 0.0);
        }
        'o' => add_ellipse_subpath(&mut p, 4.5, -4.75, 3.5, 4.85),
        'p' => {
            p.move_to(1.5, -9.5);
            p.line_to(1.5, 4.0);
            p.move_to(1.5, -7.0);
            p.cubic_to(2.2, -9.2, 3.8, -9.6, 5.0, -9.6);
            p.cubic_to(7.4, -9.6, 8.2, -7.4, 8.2, -4.8);
            p.cubic_to(8.2, -2.0, 7.4, 0.2, 5.0, 0.2);
            p.cubic_to(3.6, 0.2, 2.2, -0.5, 1.5, -2.2);
        }
        'q' => {
            p.move_to(7.7, -9.5);
            p.line_to(7.7, 4.0);
            p.move_to(7.7, -7.0);
            p.cubic_to(7.0, -9.2, 5.4, -9.6, 4.2, -9.6);
            p.cubic_to(1.8, -9.6, 1.0, -7.4, 1.0, -4.8);
            p.cubic_to(1.0, -2.0, 1.8, 0.2, 4.2, 0.2);
            p.cubic_to(5.6, 0.2, 7.0, -0.5, 7.7, -2.2);
        }
        'r' => {
            p.move_to(1.5, -9.5);
            p.line_to(1.5, 0.0);
            p.move_to(1.5, -6.5);
            p.cubic_to(2.2, -8.8, 3.6, -9.6, 5.4, -9.4);
        }
        's' => {
            p.move_to(6.6, -7.8);
            p.cubic_to(6.2, -9.2, 5.0, -9.6, 3.8, -9.6);
            p.cubic_to(2.0, -9.6, 1.1, -8.6, 1.1, -7.3);
            p.cubic_to(1.1, -5.8, 2.7, -5.3, 4.1, -4.8);
            p.cubic_to(5.8, -4.3, 6.8, -3.5, 6.8, -2.1);
            p.cubic_to(6.8, -0.5, 5.4, 0.2, 3.8, 0.2);
            p.cubic_to(2.2, 0.2, 1.2, -0.4, 0.9, -1.6);
        }
        't' => {
            p.move_to(2.7, -12.8);
            p.line_to(2.7, -1.8);
            p.cubic_to(2.7, -0.2, 3.6, 0.2, 5.2, 0.0);
            p.move_to(0.8, -9.2);
            p.line_to(5.3, -9.2);
        }
        'u' => {
            p.move_to(1.5, -9.5);
            p.line_to(1.5, -3.0);
            p.cubic_to(1.5, -0.6, 2.7, 0.2, 4.3, 0.2);
            p.cubic_to(5.8, 0.2, 6.9, -0.8, 7.5, -2.6);
            p.move_to(7.5, -9.5);
            p.line_to(7.5, 0.0);
        }
        'v' => {
            p.move_to(1.0, -9.5);
            p.line_to(4.2, 0.0);
            p.line_to(7.4, -9.5);
        }
        'w' => {
            p.move_to(0.9, -9.5);
            p.line_to(3.2, 0.0);
            p.line_to(5.9, -7.0);
            p.line_to(8.6, 0.0);
            p.line_to(10.9, -9.5);
        }
        'x' => {
            p.move_to(1.2, -9.5);
            p.line_to(7.2, 0.0);
            p.move_to(7.2, -9.5);
            p.line_to(1.2, 0.0);
        }
        'y' => {
            p.move_to(1.0, -9.5);
            p.line_to(4.2, -0.2);
            p.move_to(7.4, -9.5);
            p.line_to(3.3, 1.8);
            p.cubic_to(2.6, 3.6, 1.9, 4.1, 0.8, 3.9);
        }
        'z' => {
            p.move_to(1.2, -9.5);
            p.line_to(6.7, -9.5);
            p.line_to(1.1, 0.0);
            p.line_to(6.9, 0.0);
        }
        _ => return None,
    }
    Some(p)
}
