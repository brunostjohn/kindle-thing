use super::KvgPath;

// ============================================================================
// Pure-Rust 2D MathML Vector Typesetter & Full Glyph Outline Engine
// ============================================================================
//
// Glyph-local coordinate convention (positive Y goes DOWN, matching KVG/SVG):
//   - Baseline:   y =  0.0
//   - Math axis:  y = -5.0  (fraction bars, '=', '+', '−', big-op centers)
//   - x-height:   y = -9.5
//   - Cap height: y = -14.0
//   - Descender:  y = +4.0

pub(super) const MATH_AXIS: f64 = 5.0;
pub(super) const MATH_SCRIPT_SCALE: f64 = 0.68;
pub(super) const MATH_ROOT_INDEX_SCALE: f64 = 0.58;
pub(super) const MATH_NESTED_FRAC_SCALE: f64 = 0.88;
pub(super) const MATH_ITALIC_SKEW: f64 = -0.18;
pub(super) const MATH_INK_COLOR: u32 = 0xFF00_0000;
pub(super) const MATH_BASE_STROKE: f64 = 1.25;
pub(super) const MATH_MIN_STROKE: f64 = 0.85;
pub(super) const MATH_VIEW_PAD: f64 = 4.0;
pub(super) const MAX_MATH_SHAPES: usize = 2048;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) enum GlyphKey {
    /// Authentic filled cubic-Bezier glyph from STIX Two Math (`kvg_math_font`).
    FontChar(char, bool),
    /// Stroke-outline fallback for rare Unicode glyphs not in `kvg_math_font`.
    Char(char),
    /// Horizontal rule / fraction bar of length `len_q * 0.5`.
    HBar(u16),
    /// Dynamic radical surd + spanning vinculum: `(rad_w_q, ascent_q, descent_q)` in 0.5 units.
    Radical(u16, u16, u16),
    /// Vertically-sized delimiter of height `height_q * 0.5`.
    TallDelim(char, u16),
    /// Spanning horizontal accent (`¯`, `^`, `~`, `→`, `←`, `↔`) of width `width_q * 0.5`.
    WideAccent(char, u16),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PlacedItem {
    pub(super) key: GlyphKey,
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) scale: f64,
    pub(super) italic: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct MathBox {
    pub(super) width: f64,
    /// Distance above the box baseline (positive upward).
    pub(super) ascent: f64,
    /// Distance below the box baseline (positive downward).
    pub(super) descent: f64,
    pub(super) items: Vec<PlacedItem>,
}

impl MathBox {
    pub(super) fn append_shifted(&mut self, child: MathBox, dx: f64, dy: f64, scale: f64) {
        self.items.reserve(child.items.len());
        for item in child.items {
            if self.items.len() >= MAX_MATH_SHAPES {
                break;
            }
            self.items.push(PlacedItem {
                key: item.key,
                x: dx + item.x * scale,
                y: dy + item.y * scale,
                scale: item.scale * scale,
                italic: item.italic,
            });
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct GlyphMetrics {
    pub(super) advance: f64,
    pub(super) ascent: f64,
    pub(super) descent: f64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ScriptPosition {
    Normal,
    Sup,
    Sub,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct NormalizedChar {
    pub(super) ch: char,
    pub(super) force_italic: bool,
    pub(super) force_upright: bool,
    pub(super) script: ScriptPosition,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MathVariant {
    Auto,
    Italic,
    Upright,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct MathLayoutCtx {
    pub(super) frac_depth: usize,
    pub(super) variant_override: MathVariant,
}

pub(super) fn quantize_half(v: f64, min_val: f64, max_val: f64) -> u16 {
    (v.clamp(min_val, max_val) * 2.0).round() as u16
}

pub(super) fn is_invisible_math_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{2061}' // FUNCTION APPLICATION
        | '\u{2062}' // INVISIBLE TIMES
        | '\u{2063}' // INVISIBLE SEPARATOR
        | '\u{2064}' // INVISIBLE PLUS
        | '\u{200B}' // ZERO WIDTH SPACE
        | '\u{200C}' // ZWNJ
        | '\u{200D}' // ZWJ
        | '\u{FEFF}' // BOM
        | '\u{00AD}' // SOFT HYPHEN
    )
}

pub(super) fn is_space_math_char(ch: char) -> Option<f64> {
    match ch {
        ' ' | '\u{00A0}' => Some(4.8),
        '\u{2009}' | '\u{202F}' => Some(2.6), // thin space
        '\u{200A}' => Some(1.6),              // hair space
        '\u{2004}' | '\u{2005}' | '\u{205F}' => Some(3.8),
        '\u{2002}' => Some(8.0),  // en space
        '\u{2003}' => Some(14.0), // em space
        c if c.is_whitespace() => Some(4.8),
        _ => None,
    }
}

fn decode_math_alphanumeric(cp: u32) -> Option<(char, bool)> {
    // Latin alphabets in Mathematical Alphanumeric Symbols (U+1D400..=U+1D6A3)
    const LATIN_BLOCKS: [(u32, bool); 13] = [
        (0x1D400, false), // Bold
        (0x1D434, true),  // Italic
        (0x1D468, true),  // Bold Italic
        (0x1D49C, true),  // Script
        (0x1D4D0, true),  // Bold Script
        (0x1D504, false), // Fraktur
        (0x1D538, false), // Double-Struck
        (0x1D56C, false), // Bold Fraktur
        (0x1D5A0, false), // Sans-Serif
        (0x1D5D4, false), // Sans-Serif Bold
        (0x1D608, true),  // Sans-Serif Italic
        (0x1D63C, true),  // Sans-Serif Bold Italic
        (0x1D670, false), // Monospace
    ];
    for (base, is_italic) in LATIN_BLOCKS {
        if cp >= base && cp < base + 52 {
            let off = (cp - base) as u8;
            let ch = if off < 26 {
                (b'A' + off) as char
            } else {
                (b'a' + (off - 26)) as char
            };
            return Some((ch, is_italic));
        }
    }
    if cp == 0x1D6A4 {
        return Some(('i', true));
    }
    if cp == 0x1D6A5 {
        return Some(('j', true));
    }
    // Greek blocks (5 styles x 58 entries, U+1D6A8..=U+1D7C9)
    const GREEK_UPPER: [char; 26] = [
        'A', 'B', 'Γ', 'Δ', 'E', 'Z', 'H', 'Θ', 'I', 'K', 'Λ', 'M', 'N', 'Ξ', 'O', 'Π', 'P', 'Θ',
        'Σ', 'T', 'Y', 'Φ', 'X', 'Ψ', 'Ω', '∇',
    ];
    const GREEK_LOWER: [char; 32] = [
        'α', 'β', 'γ', 'δ', 'ε', 'ζ', 'η', 'θ', 'ι', 'κ', 'λ', 'μ', 'ν', 'ξ', 'ο', 'π', 'ρ', 'ς',
        'σ', 'τ', 'υ', 'φ', 'χ', 'ψ', 'ω', '∂', 'ε', 'θ', 'κ', 'ϕ', 'ρ', 'π',
    ];
    const GREEK_BLOCKS: [(u32, bool); 5] = [
        (0x1D6A8, false), // Bold
        (0x1D6E2, true),  // Italic
        (0x1D71C, true),  // Bold Italic
        (0x1D756, false), // Sans-Serif Bold
        (0x1D790, true),  // Sans-Serif Bold Italic
    ];
    for (base, is_italic) in GREEK_BLOCKS {
        if cp >= base && cp < base + 58 {
            let off = (cp - base) as usize;
            let ch = if off < 26 {
                GREEK_UPPER[off]
            } else {
                GREEK_LOWER[off - 26]
            };
            return Some((ch, is_italic));
        }
    }
    // Digits (5 styles x 10 entries, U+1D7CE..=U+1D7FF)
    if (0x1D7CE..=0x1D7FF).contains(&cp) {
        let d = ((cp - 0x1D7CE) % 10) as u8;
        return Some(((b'0' + d) as char, false));
    }
    None
}

pub(super) fn normalize_math_char(ch: char) -> NormalizedChar {
    let cp = ch as u32;
    if (0x1D400..=0x1D7FF).contains(&cp)
        && let Some((mapped, is_italic)) = decode_math_alphanumeric(cp)
    {
        return NormalizedChar {
            ch: mapped,
            force_italic: is_italic,
            force_upright: !is_italic,
            script: ScriptPosition::Normal,
        };
    }

    // Unicode superscript characters
    if let Some(sup_base) = match ch {
        '⁰' => Some('0'),
        '¹' => Some('1'),
        '²' => Some('2'),
        '³' => Some('3'),
        '⁴' => Some('4'),
        '⁵' => Some('5'),
        '⁶' => Some('6'),
        '⁷' => Some('7'),
        '⁸' => Some('8'),
        '⁹' => Some('9'),
        '⁺' => Some('+'),
        '⁻' => Some('−'),
        '⁼' => Some('='),
        '⁽' => Some('('),
        '⁾' => Some(')'),
        'ⁿ' => Some('n'),
        'ⁱ' => Some('i'),
        _ => None,
    } {
        return NormalizedChar {
            ch: sup_base,
            force_italic: matches!(sup_base, 'n' | 'i'),
            force_upright: !matches!(sup_base, 'n' | 'i'),
            script: ScriptPosition::Sup,
        };
    }

    // Unicode subscript characters
    if let Some(sub_base) = match ch {
        '₀' => Some('0'),
        '₁' => Some('1'),
        '₂' => Some('2'),
        '₃' => Some('3'),
        '₄' => Some('4'),
        '₅' => Some('5'),
        '₆' => Some('6'),
        '₇' => Some('7'),
        '₈' => Some('8'),
        '₉' => Some('9'),
        '₊' => Some('+'),
        '₋' => Some('−'),
        '₌' => Some('='),
        '₍' => Some('('),
        '₎' => Some(')'),
        'ₐ' => Some('a'),
        'ₑ' => Some('e'),
        'ₒ' => Some('o'),
        'ₓ' => Some('x'),
        'ᵢ' => Some('i'),
        'ⱼ' => Some('j'),
        'ₖ' => Some('k'),
        'ₙ' => Some('n'),
        'ₘ' => Some('m'),
        _ => None,
    } {
        return NormalizedChar {
            ch: sub_base,
            force_italic: sub_base.is_ascii_alphabetic(),
            force_upright: !sub_base.is_ascii_alphabetic(),
            script: ScriptPosition::Sub,
        };
    }

    // Letterlike / variant / Greek homoglyph / accented Latin normalization
    let (mapped, force_italic, force_upright) = match ch {
        // Letterlike math symbols (holes in U+1D400 block)
        'ℎ' => ('h', true, false),
        'ℯ' => ('e', true, false),
        'ℊ' => ('g', true, false),
        'ℴ' => ('o', true, false),
        'ℓ' => ('l', true, false),
        'ℬ' => ('B', true, false),
        'ℰ' => ('E', true, false),
        'ℱ' => ('F', true, false),
        'ℋ' => ('H', true, false),
        'ℐ' => ('I', true, false),
        'ℒ' => ('L', true, false),
        'ℳ' => ('M', true, false),
        'ℛ' => ('R', true, false),
        'ℂ' => ('C', false, true),
        'ℍ' => ('H', false, true),
        'ℕ' => ('N', false, true),
        'ℙ' => ('P', false, true),
        'ℚ' => ('Q', false, true),
        'ℝ' => ('R', false, true),
        'ℤ' => ('Z', false, true),
        'ℜ' => ('R', false, true),
        'ℑ' => ('I', false, true),
        '℘' => ('p', true, false),
        // Uppercase Greek homoglyphs -> Latin capitals
        'Α' => ('A', false, false),
        'Β' => ('B', false, false),
        'Ε' => ('E', false, false),
        'Ζ' => ('Z', false, false),
        'Η' => ('H', false, false),
        'Ι' => ('I', false, false),
        'Κ' => ('K', false, false),
        'Μ' => ('M', false, false),
        'Ν' => ('N', false, false),
        'Ο' => ('O', false, false),
        'Ρ' => ('P', false, false),
        'Τ' => ('T', false, false),
        'Υ' => ('Y', false, false),
        'Χ' => ('X', false, false),
        // Greek symbol variants
        'ϵ' => ('ε', false, false),
        'ϑ' | 'ϴ' => ('θ', false, false),
        'ϰ' => ('κ', false, false),
        'ϖ' => ('π', false, false),
        'ϱ' => ('ρ', false, false),
        // Operator / punctuation synonyms
        '-' | '–' | '—' | '‐' | '‑' => ('−', false, true),
        '⋅' | '•' | '∙' => ('·', false, true),
        '\'' | '’' | '‘' => ('′', false, true),
        '"' | '”' | '“' => ('″', false, true),
        '⩽' => ('≤', false, true),
        '⩾' => ('≥', false, true),
        '∼' => ('~', false, true),
        '〈' | '⟨' | '⟪' => ('⟨', false, true),
        '〉' | '⟩' | '⟫' => ('⟩', false, true),
        '∣' => ('|', false, true),
        '‖' | '∥' => (ch, false, true),
        '∗' => ('*', false, true),
        '∶' => (':', false, true),
        'ˆ' => ('^', false, true),
        '˜' => ('~', false, true),
        '‾' => ('¯', false, true),
        '⟶' => ('→', false, true),
        '⟵' => ('←', false, true),
        '⟷' => ('↔', false, true),
        '⟹' => ('⇒', false, true),
        '⟸' => ('⇐', false, true),
        '⟺' => ('⇔', false, true),
        '⟼' => ('↦', false, true),
        // Common accented Latin letters
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' => ('A', false, false),
        'Ç' => ('C', false, false),
        'È' | 'É' | 'Ê' | 'Ë' => ('E', false, false),
        'Ì' | 'Í' | 'Î' | 'Ï' => ('I', false, false),
        'Ñ' => ('N', false, false),
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' => ('O', false, false),
        'Ù' | 'Ú' | 'Û' | 'Ü' => ('U', false, false),
        'Ý' => ('Y', false, false),
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => ('a', false, false),
        'ç' => ('c', false, false),
        'è' | 'é' | 'ê' | 'ë' => ('e', false, false),
        'ì' | 'í' | 'î' | 'ï' => ('i', false, false),
        'ñ' => ('n', false, false),
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => ('o', false, false),
        'ù' | 'ú' | 'û' | 'ü' => ('u', false, false),
        'ý' | 'ÿ' => ('y', false, false),
        c => (c, false, false),
    };

    NormalizedChar {
        ch: mapped,
        force_italic,
        force_upright,
        script: ScriptPosition::Normal,
    }
}

pub(super) fn is_italicizable_math_ident(ch: char) -> bool {
    ch.is_ascii_alphabetic()
        || matches!(
            ch,
            'α' | 'β'
                | 'γ'
                | 'δ'
                | 'ε'
                | 'ζ'
                | 'η'
                | 'θ'
                | 'ι'
                | 'κ'
                | 'λ'
                | 'μ'
                | 'ν'
                | 'ξ'
                | 'ο'
                | 'π'
                | 'ρ'
                | 'ς'
                | 'σ'
                | 'τ'
                | 'υ'
                | 'φ'
                | 'ϕ'
                | 'χ'
                | 'ψ'
                | 'ω'
                | 'Γ'
                | 'Δ'
                | 'Θ'
                | 'Λ'
                | 'Ξ'
                | 'Π'
                | 'Σ'
                | 'Φ'
                | 'Ψ'
                | 'Ω'
                | 'ℏ'
        )
}

pub(super) fn add_ellipse_subpath(p: &mut KvgPath, cx: f64, cy: f64, rx: f64, ry: f64) {
    let kx = rx * 0.552_284_749_8;
    let ky = ry * 0.552_284_749_8;
    p.move_to(cx + rx, cy);
    p.cubic_to(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry);
    p.cubic_to(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy);
    p.cubic_to(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry);
    p.cubic_to(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy);
    p.close();
}

pub(super) fn add_circle_subpath(p: &mut KvgPath, cx: f64, cy: f64, r: f64) {
    add_ellipse_subpath(p, cx, cy, r, r);
}

pub(super) fn add_dot_subpath(p: &mut KvgPath, cx: f64, cy: f64) {
    // Radius 0.48 self-fills cleanly under stroke_width >= 0.96 even with butt caps.
    add_circle_subpath(p, cx, cy, 0.48);
}
