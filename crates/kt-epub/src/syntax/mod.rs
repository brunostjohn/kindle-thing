//! Pure-Rust syntax highlighter with heuristic language auto-detection and
//! Kindle Colorsoft / high-contrast E-Ink color palette.
//!
//! Zero external dependencies, zero `unsafe`. All `HighlightSpan` offsets and
//! lengths are Unicode scalar (`char`) indices matching KFX `$142 style_events`
//! (`$143 offset` / `$144 length`).

mod builtins;
mod code;
mod code_literals;
mod data;
mod detect;
mod keywords;
mod markup;
#[cfg(test)]
mod tests;

pub use detect::{detect_language, parse_lang_from_class_attr, parse_lang_hint};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SyntaxLang {
    Rust,
    Python,
    JavaScript,
    TypeScript,
    C,
    Cpp,
    Go,
    Java,
    Sql,
    Json,
    Yaml,
    Toml,
    HtmlXml,
    Css,
    Shell,
    Diff,
    Plain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenKind {
    Plain,
    Keyword,
    Type,
    StringLit,
    Number,
    Comment,
    Function,
    Macro,
    Operator,
    Punctuation,
    Property,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TokenStyle {
    pub argb: u32,
    /// Emits KFX `$13: $361` bold.
    pub bold: bool,
    /// Emits KFX `$12: $382` italic.
    pub italic: bool,
}

impl TokenKind {
    /// Kindle Colorsoft (150-PPI color) + monochrome 300-PPI E-Ink high-contrast palette
    /// tuned for light `#F4F4F4` code container backgrounds.
    pub const fn style(self) -> TokenStyle {
        match self {
            Self::Keyword => TokenStyle {
                argb: 0xFF6B_21A8, // deep indigo/purple
                bold: true,
                italic: false,
            },
            Self::Type => TokenStyle {
                argb: 0xFF0F_766E, // deep teal
                bold: false,
                italic: false,
            },
            Self::StringLit => TokenStyle {
                argb: 0xFF16_6534, // forest green
                bold: false,
                italic: false,
            },
            Self::Number => TokenStyle {
                argb: 0xFFB4_5309, // burnt amber
                bold: false,
                italic: false,
            },
            Self::Comment => TokenStyle {
                argb: 0xFF57_606A, // muted slate
                bold: false,
                italic: true,
            },
            Self::Function => TokenStyle {
                argb: 0xFF1D_4ED8, // royal blue
                bold: false,
                italic: false,
            },
            Self::Macro | Self::Property => TokenStyle {
                argb: 0xFF9F_1239, // crimson/rose
                bold: false,
                italic: false,
            },
            Self::Plain | Self::Operator | Self::Punctuation => TokenStyle {
                argb: 0xFF1F_2328, // dark ink
                bold: false,
                italic: false,
            },
        }
    }

    pub const fn is_default_ink(self) -> bool {
        matches!(self, Self::Plain | Self::Operator | Self::Punctuation)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HighlightSpan {
    /// Unicode scalar (`char`) offset within the line.
    pub start: usize,
    /// Unicode scalar (`char`) length within the line.
    pub len: usize,
    pub kind: TokenKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MultilineString {
    TripleDouble,
    TripleSingle,
    Backtick,
    RustRaw { hashes: usize },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HighlightState {
    pub(super) block_comment_depth: usize,
    pub(super) in_html_comment: bool,
    pub(super) multiline_string: Option<MultilineString>,
}

/// Tokenize a single line of source code, updating `state` for multi-line comments
/// and multi-line strings. Returned spans are sorted, non-overlapping, non-empty,
/// and use Unicode scalar (`char`) offsets within `line`.
pub fn highlight_line(
    line: &str,
    lang: SyntaxLang,
    state: &mut HighlightState,
) -> Vec<HighlightSpan> {
    if lang == SyntaxLang::Plain || line.is_empty() {
        return Vec::new();
    }
    let chars: Vec<char> = line.chars().collect();
    match lang {
        SyntaxLang::Plain => Vec::new(),
        SyntaxLang::Diff => markup::highlight_diff(&chars),
        SyntaxLang::HtmlXml => markup::highlight_html_xml(&chars, state),
        SyntaxLang::Css => markup::highlight_css(&chars, state),
        SyntaxLang::Json => data::highlight_json(&chars),
        SyntaxLang::Yaml => data::highlight_yaml(&chars),
        SyntaxLang::Toml => data::highlight_toml(&chars, state),
        _ => code::highlight_code(&chars, lang, state),
    }
}

#[inline]
pub(super) fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
pub(super) fn is_ident_start(ch: char, allow_dollar: bool) -> bool {
    ch.is_ascii_alphabetic() || ch == '_' || (allow_dollar && ch == '$')
}

#[inline]
pub(super) fn is_ident_cont(ch: char, allow_dollar: bool) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || (allow_dollar && ch == '$')
}

pub(super) fn push_span(out: &mut Vec<HighlightSpan>, start: usize, len: usize, kind: TokenKind) {
    if len == 0 {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.kind == kind
        && last.start + last.len == start
    {
        last.len += len;
        return;
    }
    out.push(HighlightSpan { start, len, kind });
}

pub(super) fn slice_starts_with(chars: &[char], i: usize, pat: &[char]) -> bool {
    chars.len().saturating_sub(i) >= pat.len() && &chars[i..i + pat.len()] == pat
}

pub(super) fn chars_to_string(chars: &[char]) -> String {
    chars.iter().collect()
}
