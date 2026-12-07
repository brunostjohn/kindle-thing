//! Pure-Rust syntax highlighter with heuristic language auto-detection and
//! Kindle Colorsoft / high-contrast E-Ink color palette.
//!
//! Zero external dependencies, zero `unsafe`. All `HighlightSpan` offsets and
//! lengths are Unicode scalar (`char`) indices matching KFX `$142 style_events`
//! (`$143 offset` / `$144 length`).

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
enum MultilineString {
    TripleDouble,
    TripleSingle,
    Backtick,
    RustRaw { hashes: usize },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HighlightState {
    block_comment_depth: usize,
    in_html_comment: bool,
    multiline_string: Option<MultilineString>,
}

/// Parse an explicit language hint (e.g. `"rust"`, `"language-python"`, `"lang-ts"`,
/// `"c++"`, `"sh"`). Strips leading `language-` / `lang-` / `source-` / `brush:` prefixes.
pub fn parse_lang_hint(hint: &str) -> Option<SyntaxLang> {
    let raw = hint
        .trim()
        .split(|c: char| c.is_whitespace() || c == ',' || c == '{' || c == ';')
        .next()?
        .trim()
        .trim_start_matches('.');
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    let stripped = lower
        .strip_prefix("language-")
        .or_else(|| lower.strip_prefix("lang-"))
        .or_else(|| lower.strip_prefix("source-"))
        .or_else(|| lower.strip_prefix("brush:"))
        .unwrap_or(&lower);
    match stripped {
        "rust" | "rs" => Some(SyntaxLang::Rust),
        "python" | "py" | "python3" | "py3" => Some(SyntaxLang::Python),
        "javascript" | "js" | "jsx" | "mjs" | "cjs" => Some(SyntaxLang::JavaScript),
        "typescript" | "ts" | "tsx" | "mts" | "cts" => Some(SyntaxLang::TypeScript),
        "c" | "h" => Some(SyntaxLang::C),
        "cpp" | "c++" | "cxx" | "cc" | "hpp" | "hxx" => Some(SyntaxLang::Cpp),
        "go" | "golang" => Some(SyntaxLang::Go),
        "java" => Some(SyntaxLang::Java),
        "sql" | "sqlite" | "postgres" | "postgresql" | "mysql" | "plsql" => Some(SyntaxLang::Sql),
        "json" | "jsonc" | "json5" => Some(SyntaxLang::Json),
        "yaml" | "yml" => Some(SyntaxLang::Yaml),
        "toml" => Some(SyntaxLang::Toml),
        "html" | "htm" | "xml" | "xhtml" | "svg" | "mathml" => Some(SyntaxLang::HtmlXml),
        "css" | "scss" | "less" => Some(SyntaxLang::Css),
        "sh" | "bash" | "zsh" | "shell" | "shellsession" | "console" | "fish" => {
            Some(SyntaxLang::Shell)
        }
        "diff" | "patch" => Some(SyntaxLang::Diff),
        "plain" | "plaintext" | "text" | "txt" | "none" => Some(SyntaxLang::Plain),
        _ => None,
    }
}

/// Extract a language hint from an HTML `class="..."` attribute value.
/// Only recognizes explicit prefixed classes (`language-*`, `lang-*`, `source-*`, `brush:*`)
/// so unrelated short CSS class names (e.g. `.c`, `.go`) are never misclassified.
pub fn parse_lang_from_class_attr(class_attr: &str) -> Option<SyntaxLang> {
    for tok in class_attr.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        if (lower.starts_with("language-")
            || lower.starts_with("lang-")
            || lower.starts_with("source-")
            || lower.starts_with("brush:"))
            && let Some(lang) = parse_lang_hint(&lower)
        {
            return Some(lang);
        }
    }
    None
}

/// Heuristic language auto-detector used when a `<pre>` / code block carries no language hint.
pub fn detect_language(code: &str) -> SyntaxLang {
    let trimmed = code.trim();
    if trimmed.len() < 4 {
        return SyntaxLang::Plain;
    }

    // 1. Unambiguous shebangs
    if let Some(first_line) = trimmed.lines().next() {
        let fl = first_line.trim();
        if let Some(rest) = fl.strip_prefix("#!") {
            let r = rest.to_ascii_lowercase();
            if r.contains("python") {
                return SyntaxLang::Python;
            }
            if r.contains("bash") || r.contains("/sh") || r.contains("zsh") || r.contains("fish") {
                return SyntaxLang::Shell;
            }
            if r.contains("node") || r.contains("deno") || r.contains("bun") {
                return SyntaxLang::JavaScript;
            }
        }
    }

    // 2. Unified diff
    let has_diff_git = trimmed.lines().any(|l| l.starts_with("diff --git "));
    let has_diff_hunk = trimmed.lines().any(|l| l.starts_with("@@ "));
    let has_diff_files = trimmed.lines().any(|l| l.starts_with("--- "))
        && trimmed.lines().any(|l| l.starts_with("+++ "));
    if has_diff_git
        || (has_diff_hunk && (has_diff_files || trimmed.lines().any(|l| l.starts_with('+'))))
    {
        return SyntaxLang::Diff;
    }

    // 3. Strict JSON object/array check
    if ((trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']')))
        && trimmed.contains("\":")
        && !trimmed.contains(';')
        && !trimmed.contains("fn ")
        && !trimmed.contains("def ")
        && !trimmed.contains("function ")
        && !trimmed.contains("=>")
        && !trimmed.contains("#include")
    {
        return SyntaxLang::Json;
    }

    // 4. HTML / XML document header
    let trimmed_lower_prefix: String = trimmed
        .chars()
        .take(32)
        .collect::<String>()
        .to_ascii_lowercase();
    if trimmed_lower_prefix.starts_with("<!doctype") || trimmed_lower_prefix.starts_with("<?xml") {
        return SyntaxLang::HtmlXml;
    }

    // 5. Weighted token scoring across all languages
    let mut scores = [0i32; 16];
    const IDX_RUST: usize = 0;
    const IDX_PY: usize = 1;
    const IDX_JS: usize = 2;
    const IDX_TS: usize = 3;
    const IDX_C: usize = 4;
    const IDX_CPP: usize = 5;
    const IDX_GO: usize = 6;
    const IDX_JAVA: usize = 7;
    const IDX_SQL: usize = 8;
    const IDX_YAML: usize = 9;
    const IDX_TOML: usize = 10;
    const IDX_HTML: usize = 11;
    const IDX_CSS: usize = 12;
    const IDX_SH: usize = 13;

    let add_if = |scores: &mut [i32; 16], idx: usize, needle: &str, weight: i32| {
        if code.contains(needle) {
            scores[idx] += weight;
        }
    };

    // Rust signals
    add_if(&mut scores, IDX_RUST, "pub fn ", 7);
    add_if(&mut scores, IDX_RUST, "fn ", 4);
    add_if(&mut scores, IDX_RUST, "let mut ", 7);
    add_if(&mut scores, IDX_RUST, "impl ", 5);
    add_if(&mut scores, IDX_RUST, "crate::", 6);
    add_if(&mut scores, IDX_RUST, "::", 2);
    add_if(&mut scores, IDX_RUST, " -> ", 3);
    add_if(&mut scores, IDX_RUST, "#[", 5);
    add_if(&mut scores, IDX_RUST, "println!", 6);
    add_if(&mut scores, IDX_RUST, "format!", 5);
    add_if(&mut scores, IDX_RUST, "vec!", 5);
    add_if(&mut scores, IDX_RUST, "&str", 5);
    add_if(&mut scores, IDX_RUST, "&mut ", 5);
    add_if(&mut scores, IDX_RUST, "Option<", 5);
    add_if(&mut scores, IDX_RUST, "Result<", 5);
    add_if(&mut scores, IDX_RUST, "Vec<", 5);
    add_if(&mut scores, IDX_RUST, "match ", 3);
    add_if(&mut scores, IDX_RUST, "struct ", 2);
    add_if(&mut scores, IDX_RUST, "enum ", 2);
    add_if(&mut scores, IDX_RUST, "trait ", 4);
    for rty in ["f32", "f64", "u32", "u64", "i32", "i64", "usize", "isize"] {
        if contains_word(code, rty) {
            scores[IDX_RUST] += 3;
        }
    }

    // Python signals
    add_if(&mut scores, IDX_PY, "def ", 7);
    add_if(&mut scores, IDX_PY, "elif ", 6);
    add_if(&mut scores, IDX_PY, "self.", 5);
    add_if(&mut scores, IDX_PY, "__init__", 7);
    add_if(&mut scores, IDX_PY, "__name__", 6);
    add_if(&mut scores, IDX_PY, "except ", 5);
    add_if(&mut scores, IDX_PY, "lambda ", 4);
    add_if(&mut scores, IDX_PY, "tuple[", 5);
    add_if(&mut scores, IDX_PY, "list[", 4);
    add_if(&mut scores, IDX_PY, "dict[", 4);
    add_if(&mut scores, IDX_PY, " ** ", 3);
    if contains_word(code, "from") && contains_word(code, "import") {
        scores[IDX_PY] += 6;
    } else if contains_word(code, "import") {
        scores[IDX_PY] += 2;
    }
    if contains_word(code, "None") {
        scores[IDX_PY] += 3;
    }
    if contains_word(code, "True") || contains_word(code, "False") {
        scores[IDX_PY] += 3;
    }
    if code.lines().any(|l| {
        let t = l.trim();
        t.ends_with(':')
            && (t.starts_with("def ")
                || t.starts_with("class ")
                || t.starts_with("if ")
                || t.starts_with("for ")
                || t.starts_with("while ")
                || t.starts_with("with ")
                || t.starts_with("try")
                || t.starts_with("else"))
    }) {
        scores[IDX_PY] += 5;
    }

    // JavaScript / TypeScript signals
    add_if(&mut scores, IDX_JS, "function ", 5);
    add_if(&mut scores, IDX_JS, "console.", 6);
    add_if(&mut scores, IDX_JS, "document.", 5);
    add_if(&mut scores, IDX_JS, "window.", 5);
    add_if(&mut scores, IDX_JS, "export default", 6);
    add_if(&mut scores, IDX_JS, "require(", 5);
    add_if(&mut scores, IDX_JS, "===", 4);
    add_if(&mut scores, IDX_JS, "!==", 4);
    add_if(&mut scores, IDX_JS, " => ", 4);
    add_if(&mut scores, IDX_JS, "${", 3);
    add_if(&mut scores, IDX_JS, "const ", 2);
    add_if(&mut scores, IDX_JS, "let ", 2);
    add_if(&mut scores, IDX_JS, "var ", 3);

    add_if(&mut scores, IDX_TS, "interface ", 6);
    add_if(&mut scores, IDX_TS, ": string", 5);
    add_if(&mut scores, IDX_TS, ": number", 5);
    add_if(&mut scores, IDX_TS, ": boolean", 5);
    add_if(&mut scores, IDX_TS, "readonly ", 5);
    add_if(&mut scores, IDX_TS, "as const", 5);
    add_if(&mut scores, IDX_TS, "Record<", 5);
    if scores[IDX_TS] >= 5 {
        scores[IDX_TS] += scores[IDX_JS];
    }

    // C / C++ signals
    add_if(&mut scores, IDX_C, "#include <stdio.h>", 8);
    add_if(&mut scores, IDX_C, "#include <stdlib.h>", 8);
    add_if(&mut scores, IDX_C, "#include <stdint.h>", 8);
    add_if(&mut scores, IDX_C, "#include <string.h>", 8);
    add_if(&mut scores, IDX_C, "#include ", 4);
    add_if(&mut scores, IDX_C, "#define ", 4);
    add_if(&mut scores, IDX_C, "int main(", 6);
    add_if(&mut scores, IDX_C, "printf(", 5);
    add_if(&mut scores, IDX_C, "malloc(", 5);
    add_if(&mut scores, IDX_C, "sizeof(", 4);
    add_if(&mut scores, IDX_C, "typedef struct", 6);
    add_if(&mut scores, IDX_C, "uint8_t", 4);
    add_if(&mut scores, IDX_C, "size_t", 4);

    add_if(&mut scores, IDX_CPP, "std::", 8);
    add_if(&mut scores, IDX_CPP, "#include <iostream>", 8);
    add_if(&mut scores, IDX_CPP, "#include <vector>", 8);
    add_if(&mut scores, IDX_CPP, "#include <string>", 8);
    add_if(&mut scores, IDX_CPP, "template<", 6);
    add_if(&mut scores, IDX_CPP, "template <", 6);
    add_if(&mut scores, IDX_CPP, "namespace ", 5);
    add_if(&mut scores, IDX_CPP, "nullptr", 6);
    add_if(&mut scores, IDX_CPP, "constexpr ", 6);
    add_if(&mut scores, IDX_CPP, "public:", 5);
    add_if(&mut scores, IDX_CPP, "private:", 5);
    if scores[IDX_CPP] >= 5 && code.contains("#include") {
        scores[IDX_CPP] += 4;
    }

    // Go signals
    add_if(&mut scores, IDX_GO, "package ", 6);
    add_if(&mut scores, IDX_GO, "func ", 6);
    add_if(&mut scores, IDX_GO, ":=", 5);
    add_if(&mut scores, IDX_GO, "fmt.", 6);
    add_if(&mut scores, IDX_GO, "defer ", 5);
    add_if(&mut scores, IDX_GO, "chan ", 4);
    add_if(&mut scores, IDX_GO, "err != nil", 7);
    add_if(&mut scores, IDX_GO, "interface{}", 6);

    // Java signals
    add_if(&mut scores, IDX_JAVA, "public class ", 8);
    add_if(&mut scores, IDX_JAVA, "public static void main", 9);
    add_if(&mut scores, IDX_JAVA, "System.out.", 7);
    add_if(&mut scores, IDX_JAVA, "@Override", 6);
    add_if(&mut scores, IDX_JAVA, "import java.", 8);
    add_if(&mut scores, IDX_JAVA, "private final ", 5);
    add_if(&mut scores, IDX_JAVA, "implements ", 4);
    add_if(&mut scores, IDX_JAVA, "extends ", 3);

    // SQL signals (zero-alloc ASCII case-insensitive search)
    for (kw, w) in [
        ("SELECT ", 5),
        ("FROM ", 4),
        ("WHERE ", 4),
        ("INSERT INTO ", 7),
        ("CREATE TABLE ", 7),
        ("UPDATE ", 3),
        ("JOIN ", 4),
        ("GROUP BY ", 5),
        ("ORDER BY ", 5),
        ("PRIMARY KEY", 6),
        ("VARCHAR", 5),
    ] {
        if crate::engine::epub_rich::contains_ascii_ignore_case(code, kw) {
            scores[IDX_SQL] += w;
        }
    }

    // HTML / XML signals
    if code.contains("</") && code.contains('<') && code.contains('>') && !code.contains("#include")
    {
        let close_tags = code.matches("</").count();
        scores[IDX_HTML] += (close_tags.min(4) as i32) * 3;
        add_if(&mut scores, IDX_HTML, "xmlns", 5);
        add_if(&mut scores, IDX_HTML, "class=\"", 4);
        add_if(&mut scores, IDX_HTML, "href=\"", 4);
    }

    // CSS signals
    if code.contains('{') && code.contains('}') && code.contains(':') && code.contains(';') {
        for prop in [
            "color:",
            "background:",
            "background-color:",
            "margin:",
            "padding:",
            "display:",
            "font-size:",
            "font-family:",
            "border:",
            "@media",
        ] {
            if code.contains(prop) {
                scores[IDX_CSS] += 4;
            }
        }
    }

    // Shell signals
    add_if(&mut scores, IDX_SH, "export ", 4);
    add_if(&mut scores, IDX_SH, "echo ", 4);
    add_if(&mut scores, IDX_SH, "if [ ", 6);
    add_if(&mut scores, IDX_SH, "if [[ ", 6);
    add_if(&mut scores, IDX_SH, "$(", 3);
    add_if(&mut scores, IDX_SH, "| grep", 5);
    add_if(&mut scores, IDX_SH, "| awk", 5);
    add_if(&mut scores, IDX_SH, "| sed", 5);
    if code
        .lines()
        .any(|l| matches!(l.trim(), "fi" | "done" | "esac"))
    {
        scores[IDX_SH] += 5;
    }

    // TOML signals
    if !code.contains('{') && !code.contains(';') {
        let has_toml_section = code.lines().any(|l| {
            let t = l.trim();
            t.starts_with('[')
                && t.ends_with(']')
                && t.len() >= 3
                && !t.starts_with("#[")
                && !t.contains(' ')
        });
        let kv_eq_lines = code
            .lines()
            .filter(|l| {
                let t = l.trim();
                !t.is_empty()
                    && !t.starts_with('#')
                    && t.split_once('=').is_some_and(|(k, v)| {
                        let k = k.trim();
                        !k.is_empty()
                            && k.bytes().all(|b| {
                                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
                            })
                            && !v.trim().is_empty()
                    })
            })
            .count();
        if has_toml_section && kv_eq_lines >= 1 {
            scores[IDX_TOML] += 8;
        }
    }

    // YAML signals
    if !code.contains('{') && !code.contains(';') && scores[IDX_PY] < 4 {
        let yaml_kv_lines = code
            .lines()
            .filter(|l| {
                let t = l.trim();
                !t.is_empty()
                    && !t.starts_with('#')
                    && t.split_once(": ").is_some_and(|(k, _)| {
                        let k = k.trim().trim_start_matches("- ");
                        !k.is_empty()
                            && k.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    })
            })
            .count();
        if yaml_kv_lines >= 2 {
            scores[IDX_YAML] += 6;
        }
    }

    let langs = [
        SyntaxLang::Rust,
        SyntaxLang::Python,
        SyntaxLang::JavaScript,
        SyntaxLang::TypeScript,
        SyntaxLang::C,
        SyntaxLang::Cpp,
        SyntaxLang::Go,
        SyntaxLang::Java,
        SyntaxLang::Sql,
        SyntaxLang::Yaml,
        SyntaxLang::Toml,
        SyntaxLang::HtmlXml,
        SyntaxLang::Css,
        SyntaxLang::Shell,
    ];
    let mut best_idx = None;
    let mut best_score = 3; // minimum threshold
    for (idx, &sc) in scores.iter().take(langs.len()).enumerate() {
        if sc >= best_score {
            best_score = sc;
            best_idx = Some(idx);
        }
    }
    best_idx.map_or(SyntaxLang::Plain, |i| langs[i])
}

fn contains_word(haystack: &str, word: &str) -> bool {
    let bytes = haystack.as_bytes();
    let wb = word.as_bytes();
    if wb.is_empty() || bytes.len() < wb.len() {
        return false;
    }
    let mut start = 0usize;
    while let Some(rel) = haystack[start..].find(word) {
        let pos = start + rel;
        let end = pos + wb.len();
        let left_ok = pos == 0 || !is_ident_byte(bytes[pos - 1]);
        let right_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

#[inline]
fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn is_ident_start(ch: char, allow_dollar: bool) -> bool {
    ch.is_ascii_alphabetic() || ch == '_' || (allow_dollar && ch == '$')
}

#[inline]
fn is_ident_cont(ch: char, allow_dollar: bool) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || (allow_dollar && ch == '$')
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
        SyntaxLang::Diff => highlight_diff(&chars),
        SyntaxLang::HtmlXml => highlight_html_xml(&chars, state),
        SyntaxLang::Css => highlight_css(&chars, state),
        SyntaxLang::Json => highlight_json(&chars),
        SyntaxLang::Yaml => highlight_yaml(&chars),
        SyntaxLang::Toml => highlight_toml(&chars, state),
        _ => highlight_code(&chars, lang, state),
    }
}

fn push_span(out: &mut Vec<HighlightSpan>, start: usize, len: usize, kind: TokenKind) {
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

fn slice_starts_with(chars: &[char], i: usize, pat: &[char]) -> bool {
    chars.len().saturating_sub(i) >= pat.len() && &chars[i..i + pat.len()] == pat
}

fn chars_to_string(chars: &[char]) -> String {
    chars.iter().collect()
}

fn highlight_diff(chars: &[char]) -> Vec<HighlightSpan> {
    let n = chars.len();
    if n == 0 {
        return Vec::new();
    }
    if slice_starts_with(chars, 0, &['+', '+', '+', ' '])
        || slice_starts_with(chars, 0, &['-', '-', '-', ' '])
        || slice_starts_with(chars, 0, &['d', 'i', 'f', 'f', ' '])
        || slice_starts_with(chars, 0, &['i', 'n', 'd', 'e', 'x', ' '])
    {
        return vec![HighlightSpan {
            start: 0,
            len: n,
            kind: TokenKind::Function,
        }];
    }
    if slice_starts_with(chars, 0, &['@', '@']) {
        let mut end_hunk = 2;
        while end_hunk + 1 < n {
            if chars[end_hunk] == '@' && chars[end_hunk + 1] == '@' {
                end_hunk += 2;
                break;
            }
            end_hunk += 1;
        }
        let mut out = vec![HighlightSpan {
            start: 0,
            len: end_hunk.min(n),
            kind: TokenKind::Keyword,
        }];
        if end_hunk < n {
            out.push(HighlightSpan {
                start: end_hunk,
                len: n - end_hunk,
                kind: TokenKind::Comment,
            });
        }
        return out;
    }
    if chars[0] == '+' {
        return vec![HighlightSpan {
            start: 0,
            len: n,
            kind: TokenKind::StringLit,
        }];
    }
    if chars[0] == '-' {
        return vec![HighlightSpan {
            start: 0,
            len: n,
            kind: TokenKind::Macro,
        }];
    }
    Vec::new()
}

fn highlight_html_xml(chars: &[char], state: &mut HighlightState) -> Vec<HighlightSpan> {
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < n {
        if state.in_html_comment {
            let start = i;
            while i < n {
                if slice_starts_with(chars, i, &['-', '-', '>']) {
                    i += 3;
                    state.in_html_comment = false;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Comment);
            continue;
        }

        if slice_starts_with(chars, i, &['<', '!', '-', '-']) {
            let start = i;
            i += 4;
            state.in_html_comment = true;
            while i < n {
                if slice_starts_with(chars, i, &['-', '-', '>']) {
                    i += 3;
                    state.in_html_comment = false;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Comment);
            continue;
        }

        if slice_starts_with(chars, i, &['<', '!']) || slice_starts_with(chars, i, &['<', '?']) {
            let start = i;
            i += 2;
            while i < n && chars[i] != '>' {
                i += 1;
            }
            if i < n {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Macro);
            continue;
        }

        if chars[i] == '<' {
            let open_start = i;
            i += 1;
            if i < n && chars[i] == '/' {
                i += 1;
            }
            push_span(&mut out, open_start, i - open_start, TokenKind::Punctuation);
            // Tag name
            let name_start = i;
            while i < n
                && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], ':' | '-' | '_' | '.'))
            {
                i += 1;
            }
            push_span(&mut out, name_start, i - name_start, TokenKind::Keyword);
            // Attributes until '>'
            while i < n {
                if chars[i] == '>' {
                    push_span(&mut out, i, 1, TokenKind::Punctuation);
                    i += 1;
                    break;
                }
                if slice_starts_with(chars, i, &['/', '>']) {
                    push_span(&mut out, i, 2, TokenKind::Punctuation);
                    i += 2;
                    break;
                }
                if chars[i].is_whitespace() {
                    i += 1;
                    continue;
                }
                if chars[i] == '=' {
                    push_span(&mut out, i, 1, TokenKind::Punctuation);
                    i += 1;
                    continue;
                }
                if chars[i] == '"' || chars[i] == '\'' {
                    let q = chars[i];
                    let s_start = i;
                    i += 1;
                    while i < n && chars[i] != q {
                        i += 1;
                    }
                    if i < n {
                        i += 1;
                    }
                    push_span(&mut out, s_start, i - s_start, TokenKind::StringLit);
                    continue;
                }
                if chars[i].is_ascii_alphabetic() || chars[i] == '_' {
                    let a_start = i;
                    while i < n
                        && (chars[i].is_ascii_alphanumeric()
                            || matches!(chars[i], ':' | '-' | '_' | '.'))
                    {
                        i += 1;
                    }
                    push_span(&mut out, a_start, i - a_start, TokenKind::Property);
                    continue;
                }
                i += 1;
            }
            continue;
        }

        if chars[i] == '&' {
            let e_start = i;
            let mut j = i + 1;
            while j < n
                && j - e_start <= 12
                && (chars[j].is_ascii_alphanumeric() || chars[j] == '#')
            {
                j += 1;
            }
            if j < n && chars[j] == ';' && j > e_start + 1 {
                push_span(&mut out, e_start, j + 1 - e_start, TokenKind::Macro);
                i = j + 1;
                continue;
            }
        }

        i += 1;
    }
    out
}

fn highlight_css(chars: &[char], state: &mut HighlightState) -> Vec<HighlightSpan> {
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < n {
        if state.block_comment_depth > 0 {
            let start = i;
            while i < n {
                if slice_starts_with(chars, i, &['*', '/']) {
                    i += 2;
                    state.block_comment_depth = 0;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Comment);
            continue;
        }
        if slice_starts_with(chars, i, &['/', '*']) {
            let start = i;
            i += 2;
            state.block_comment_depth = 1;
            while i < n {
                if slice_starts_with(chars, i, &['*', '/']) {
                    i += 2;
                    state.block_comment_depth = 0;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Comment);
            continue;
        }
        if chars[i] == '"' || chars[i] == '\'' {
            let q = chars[i];
            let start = i;
            i += 1;
            while i < n {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::StringLit);
            continue;
        }
        if chars[i] == '@' {
            let start = i;
            i += 1;
            while i < n && (chars[i].is_ascii_alphanumeric() || chars[i] == '-') {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Macro);
            continue;
        }
        if chars[i] == '!' {
            let start = i;
            i += 1;
            while i < n && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Keyword);
            continue;
        }
        if chars[i] == '#' && i + 1 < n && chars[i + 1].is_ascii_hexdigit() {
            let start = i;
            i += 1;
            let mut hex_only = true;
            while i < n && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '-' | '_')) {
                if !chars[i].is_ascii_hexdigit() {
                    hex_only = false;
                }
                i += 1;
            }
            let len = i - start;
            let kind = if hex_only && matches!(len - 1, 3 | 4 | 6 | 8) {
                TokenKind::Number
            } else {
                TokenKind::Function
            };
            push_span(&mut out, start, len, kind);
            continue;
        }
        if chars[i].is_ascii_digit()
            || (chars[i] == '.' && i + 1 < n && chars[i + 1].is_ascii_digit())
        {
            let start = i;
            i += 1;
            while i < n && (chars[i].is_ascii_digit() || chars[i] == '.') {
                i += 1;
            }
            while i < n && (chars[i].is_ascii_alphabetic() || chars[i] == '%') {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Number);
            continue;
        }
        if chars[i] == '.'
            && i + 1 < n
            && (chars[i + 1].is_ascii_alphabetic() || chars[i + 1] == '_')
        {
            let start = i;
            i += 1;
            while i < n && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '-' | '_')) {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Type);
            continue;
        }
        if chars[i].is_ascii_alphabetic() || chars[i] == '-' || chars[i] == '_' {
            let start = i;
            while i < n && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '-' | '_')) {
                i += 1;
            }
            let mut peek = i;
            while peek < n && chars[peek].is_whitespace() {
                peek += 1;
            }
            if peek < n && chars[peek] == ':' && !(peek + 1 < n && chars[peek + 1] == ':') {
                push_span(&mut out, start, i - start, TokenKind::Property);
            } else if peek < n && chars[peek] == '(' {
                push_span(&mut out, start, i - start, TokenKind::Function);
            }
            continue;
        }
        i += 1;
    }
    out
}

fn highlight_json(chars: &[char]) -> Vec<HighlightSpan> {
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < n {
        if chars[i] == '"' {
            let start = i;
            i += 1;
            while i < n {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == '"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let mut peek = i;
            while peek < n && chars[peek].is_whitespace() {
                peek += 1;
            }
            let kind = if peek < n && chars[peek] == ':' {
                TokenKind::Property
            } else {
                TokenKind::StringLit
            };
            push_span(&mut out, start, i - start, kind);
            continue;
        }
        if chars[i].is_ascii_digit()
            || (chars[i] == '-' && i + 1 < n && chars[i + 1].is_ascii_digit())
        {
            let start = i;
            i += 1;
            while i < n
                && (chars[i].is_ascii_digit() || matches!(chars[i], '.' | 'e' | 'E' | '+' | '-'))
            {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Number);
            continue;
        }
        if chars[i].is_ascii_alphabetic() {
            let start = i;
            while i < n && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            let word = chars_to_string(&chars[start..i]);
            if matches!(word.as_str(), "true" | "false" | "null") {
                push_span(&mut out, start, i - start, TokenKind::Keyword);
            }
            continue;
        }
        i += 1;
    }
    out
}

fn highlight_yaml(chars: &[char]) -> Vec<HighlightSpan> {
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < n && chars[i].is_whitespace() {
        i += 1;
    }
    if i < n && chars[i] == '#' {
        push_span(&mut out, i, n - i, TokenKind::Comment);
        return out;
    }
    if slice_starts_with(chars, i, &['-', '-', '-'])
        || slice_starts_with(chars, i, &['.', '.', '.'])
    {
        push_span(&mut out, i, 3, TokenKind::Punctuation);
        i += 3;
    }
    // Skip leading list marker `- `
    if i + 1 < n && chars[i] == '-' && chars[i + 1] == ' ' {
        i += 2;
        while i < n && chars[i].is_whitespace() {
            i += 1;
        }
    }
    // Check for `key:` mapping at start
    let key_start = i;
    let mut j = i;
    while j < n && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '_' | '-' | '.')) {
        j += 1;
    }
    if j > key_start && j < n && chars[j] == ':' && (j + 1 == n || chars[j + 1].is_whitespace()) {
        push_span(&mut out, key_start, j - key_start, TokenKind::Property);
        i = j + 1;
    }
    while i < n {
        if chars[i] == '#' && (i == 0 || chars[i - 1].is_whitespace()) {
            push_span(&mut out, i, n - i, TokenKind::Comment);
            break;
        }
        if chars[i] == '"' || chars[i] == '\'' {
            let q = chars[i];
            let start = i;
            i += 1;
            while i < n {
                if q == '"' && chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::StringLit);
            continue;
        }
        if (chars[i].is_ascii_digit()
            || (chars[i] == '-' && i + 1 < n && chars[i + 1].is_ascii_digit()))
            && (i == 0 || !is_ident_cont(chars[i - 1], false))
        {
            let start = i;
            i += 1;
            while i < n && (chars[i].is_ascii_digit() || matches!(chars[i], '.' | '_' | 'e' | 'E'))
            {
                i += 1;
            }
            if i == n || chars[i].is_whitespace() || matches!(chars[i], ',' | ']' | '}') {
                push_span(&mut out, start, i - start, TokenKind::Number);
            }
            continue;
        }
        if chars[i].is_ascii_alphabetic() && (i == 0 || !is_ident_cont(chars[i - 1], false)) {
            let start = i;
            while i < n && is_ident_cont(chars[i], false) {
                i += 1;
            }
            let w = chars_to_string(&chars[start..i]).to_ascii_lowercase();
            if matches!(w.as_str(), "true" | "false" | "null" | "yes" | "no")
                && (i == n || chars[i].is_whitespace() || matches!(chars[i], ',' | ']' | '}'))
            {
                push_span(&mut out, start, i - start, TokenKind::Keyword);
            }
            continue;
        }
        i += 1;
    }
    out
}

fn highlight_toml(chars: &[char], state: &mut HighlightState) -> Vec<HighlightSpan> {
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;

    if let Some(ms) = state.multiline_string {
        let delim = match ms {
            MultilineString::TripleDouble => ['"', '"', '"'],
            _ => ['\'', '\'', '\''],
        };
        let start = i;
        while i < n {
            if ms == MultilineString::TripleDouble && chars[i] == '\\' && i + 1 < n {
                i += 2;
                continue;
            }
            if slice_starts_with(chars, i, &delim) {
                i += 3;
                state.multiline_string = None;
                break;
            }
            i += 1;
        }
        push_span(&mut out, start, i - start, TokenKind::StringLit);
        if i >= n {
            return out;
        }
    }

    while i < n && chars[i].is_whitespace() {
        i += 1;
    }
    if i < n && chars[i] == '[' {
        let start = i;
        while i < n && chars[i] != '#' {
            i += 1;
        }
        let mut end = i;
        while end > start && chars[end - 1].is_whitespace() {
            end -= 1;
        }
        push_span(&mut out, start, end - start, TokenKind::Type);
        if i < n && chars[i] == '#' {
            push_span(&mut out, i, n - i, TokenKind::Comment);
        }
        return out;
    }

    // Check leading key before '='
    let key_start = i;
    let mut j = i;
    while j < n && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '_' | '-' | '.')) {
        j += 1;
    }
    let mut peek = j;
    while peek < n && chars[peek].is_whitespace() {
        peek += 1;
    }
    if j > key_start && peek < n && chars[peek] == '=' {
        push_span(&mut out, key_start, j - key_start, TokenKind::Property);
        i = peek + 1;
    }

    while i < n {
        if chars[i] == '#' {
            push_span(&mut out, i, n - i, TokenKind::Comment);
            break;
        }
        if slice_starts_with(chars, i, &['"', '"', '"'])
            || slice_starts_with(chars, i, &['\'', '\'', '\''])
        {
            let q = chars[i];
            let ms = if q == '"' {
                MultilineString::TripleDouble
            } else {
                MultilineString::TripleSingle
            };
            let delim = [q, q, q];
            let start = i;
            i += 3;
            state.multiline_string = Some(ms);
            while i < n {
                if q == '"' && chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if slice_starts_with(chars, i, &delim) {
                    i += 3;
                    state.multiline_string = None;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::StringLit);
            continue;
        }
        if chars[i] == '"' || chars[i] == '\'' {
            let q = chars[i];
            let start = i;
            i += 1;
            while i < n {
                if q == '"' && chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::StringLit);
            continue;
        }
        if chars[i].is_ascii_digit()
            || (matches!(chars[i], '+' | '-') && i + 1 < n && chars[i + 1].is_ascii_digit())
        {
            let start = i;
            i += 1;
            while i < n
                && (chars[i].is_ascii_alphanumeric()
                    || matches!(chars[i], '.' | '_' | '-' | ':' | '+'))
            {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Number);
            continue;
        }
        if chars[i].is_ascii_alphabetic() {
            let start = i;
            while i < n && is_ident_cont(chars[i], false) {
                i += 1;
            }
            let w = chars_to_string(&chars[start..i]);
            if matches!(w.as_str(), "true" | "false") {
                push_span(&mut out, start, i - start, TokenKind::Keyword);
            }
            continue;
        }
        i += 1;
    }
    out
}

fn highlight_code(
    chars: &[char],
    lang: SyntaxLang,
    state: &mut HighlightState,
) -> Vec<HighlightSpan> {
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;
    let allow_dollar = matches!(lang, SyntaxLang::JavaScript | SyntaxLang::TypeScript);
    let nested_block_comments = lang == SyntaxLang::Rust;
    let has_c_comments = matches!(
        lang,
        SyntaxLang::Rust
            | SyntaxLang::JavaScript
            | SyntaxLang::TypeScript
            | SyntaxLang::C
            | SyntaxLang::Cpp
            | SyntaxLang::Go
            | SyntaxLang::Java
    );
    let has_hash_comments = matches!(lang, SyntaxLang::Python | SyntaxLang::Shell);
    let has_sql_comments = lang == SyntaxLang::Sql;

    let mut expect_fn_name = false;
    let mut at_line_start = true;

    while i < n {
        // 1. Continue multi-line block comment
        if state.block_comment_depth > 0 {
            let start = i;
            while i < n && state.block_comment_depth > 0 {
                if nested_block_comments && slice_starts_with(chars, i, &['/', '*']) {
                    state.block_comment_depth += 1;
                    i += 2;
                } else if slice_starts_with(chars, i, &['*', '/']) {
                    state.block_comment_depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            push_span(&mut out, start, i - start, TokenKind::Comment);
            continue;
        }

        // 2. Continue multi-line string
        if let Some(ms) = state.multiline_string {
            let start = i;
            match ms {
                MultilineString::TripleDouble => {
                    while i < n {
                        if chars[i] == '\\' && i + 1 < n {
                            i += 2;
                            continue;
                        }
                        if slice_starts_with(chars, i, &['"', '"', '"']) {
                            i += 3;
                            state.multiline_string = None;
                            break;
                        }
                        i += 1;
                    }
                }
                MultilineString::TripleSingle => {
                    while i < n {
                        if chars[i] == '\\' && i + 1 < n {
                            i += 2;
                            continue;
                        }
                        if slice_starts_with(chars, i, &['\'', '\'', '\'']) {
                            i += 3;
                            state.multiline_string = None;
                            break;
                        }
                        i += 1;
                    }
                }
                MultilineString::Backtick => {
                    while i < n {
                        if lang != SyntaxLang::Go && chars[i] == '\\' && i + 1 < n {
                            i += 2;
                            continue;
                        }
                        if chars[i] == '`' {
                            i += 1;
                            state.multiline_string = None;
                            break;
                        }
                        i += 1;
                    }
                }
                MultilineString::RustRaw { hashes } => {
                    while i < n {
                        if chars[i] == '"'
                            && i + hashes < n
                            && chars[i + 1..=i + hashes].iter().all(|&c| c == '#')
                        {
                            i += 1 + hashes;
                            state.multiline_string = None;
                            break;
                        }
                        i += 1;
                    }
                }
            }
            push_span(&mut out, start, i - start, TokenKind::StringLit);
            continue;
        }

        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }

        // 3. Comments
        if has_c_comments && slice_starts_with(chars, i, &['/', '/']) {
            push_span(&mut out, i, n - i, TokenKind::Comment);
            break;
        }
        if (has_c_comments || has_sql_comments) && slice_starts_with(chars, i, &['/', '*']) {
            let start = i;
            i += 2;
            state.block_comment_depth = 1;
            while i < n && state.block_comment_depth > 0 {
                if nested_block_comments && slice_starts_with(chars, i, &['/', '*']) {
                    state.block_comment_depth += 1;
                    i += 2;
                } else if slice_starts_with(chars, i, &['*', '/']) {
                    state.block_comment_depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            push_span(&mut out, start, i - start, TokenKind::Comment);
            continue;
        }
        if has_sql_comments && slice_starts_with(chars, i, &['-', '-']) {
            push_span(&mut out, i, n - i, TokenKind::Comment);
            break;
        }
        if has_hash_comments && ch == '#' {
            let kind = if lang == SyntaxLang::Shell
                && i == 0
                && slice_starts_with(chars, 0, &['#', '!'])
            {
                TokenKind::Macro
            } else {
                TokenKind::Comment
            };
            push_span(&mut out, i, n - i, kind);
            break;
        }

        // 4. C/C++ preprocessor directives (#include, #define, etc.)
        if matches!(lang, SyntaxLang::C | SyntaxLang::Cpp) && at_line_start && ch == '#' {
            let start = i;
            i += 1;
            while i < n && chars[i].is_whitespace() {
                i += 1;
            }
            let kw_start = i;
            while i < n && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            let dir_name = chars_to_string(&chars[kw_start..i]);
            push_span(&mut out, start, i - start, TokenKind::Macro);
            at_line_start = false;
            if dir_name == "include" {
                while i < n && chars[i].is_whitespace() {
                    i += 1;
                }
                if i < n && (chars[i] == '<' || chars[i] == '"') {
                    let close = if chars[i] == '<' { '>' } else { '"' };
                    let s_start = i;
                    i += 1;
                    while i < n && chars[i] != close {
                        i += 1;
                    }
                    if i < n {
                        i += 1;
                    }
                    push_span(&mut out, s_start, i - s_start, TokenKind::StringLit);
                }
            }
            continue;
        }

        // 5. Rust attributes `#[...]` / `#![...]`
        if lang == SyntaxLang::Rust
            && (slice_starts_with(chars, i, &['#', '['])
                || slice_starts_with(chars, i, &['#', '!', '[']))
        {
            let start = i;
            i += if chars[i + 1] == '!' { 3 } else { 2 };
            while i < n && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '_' | ':')) {
                i += 1;
            }
            if i < n && chars[i] == ']' {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Macro);
            at_line_start = false;
            continue;
        }

        // 6. Decorators / Annotations (`@property`, `@Override`)
        if matches!(
            lang,
            SyntaxLang::Python | SyntaxLang::Java | SyntaxLang::TypeScript | SyntaxLang::JavaScript
        ) && ch == '@'
            && i + 1 < n
            && is_ident_start(chars[i + 1], false)
        {
            let start = i;
            i += 1;
            while i < n && (is_ident_cont(chars[i], false) || chars[i] == '.') {
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::Macro);
            at_line_start = false;
            continue;
        }

        // 7. Shell variables (`$VAR`, `${VAR}`, `$1`)
        if lang == SyntaxLang::Shell && ch == '$' {
            let start = i;
            i += 1;
            if i < n && chars[i] == '{' {
                i += 1;
                while i < n && chars[i] != '}' {
                    i += 1;
                }
                if i < n {
                    i += 1;
                }
            } else if i < n && (is_ident_start(chars[i], false) || chars[i].is_ascii_digit()) {
                while i < n && is_ident_cont(chars[i], false) {
                    i += 1;
                }
            } else if i < n && matches!(chars[i], '?' | '@' | '*' | '#' | '$' | '!') {
                i += 1;
            }
            if i > start + 1 {
                push_span(&mut out, start, i - start, TokenKind::Property);
                at_line_start = false;
                continue;
            }
        }

        at_line_start = false;

        // 8. Rust raw strings `r#"..."#`, `br#"..."#`, `cr#"..."#`
        if lang == SyntaxLang::Rust
            && let Some((prefix_len, hashes)) = match_rust_raw_string(chars, i)
        {
            let start = i;
            i += prefix_len;
            state.multiline_string = Some(MultilineString::RustRaw { hashes });
            while i < n {
                if chars[i] == '"'
                    && i + hashes < n
                    && chars[i + 1..=i + hashes].iter().all(|&c| c == '#')
                {
                    i += 1 + hashes;
                    state.multiline_string = None;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::StringLit);
            expect_fn_name = false;
            continue;
        }

        // 9. Python prefixed strings (`f"..."`, `r"""..."""`, `b'...'`)
        if lang == SyntaxLang::Python
            && let Some(prefix_len) = match_python_string_prefix(chars, i)
        {
            let start = i;
            i += prefix_len;
            let q = chars[i];
            if slice_starts_with(chars, i, &[q, q, q]) {
                let ms = if q == '"' {
                    MultilineString::TripleDouble
                } else {
                    MultilineString::TripleSingle
                };
                i += 3;
                state.multiline_string = Some(ms);
                while i < n {
                    if chars[i] == '\\' && i + 1 < n {
                        i += 2;
                        continue;
                    }
                    if slice_starts_with(chars, i, &[q, q, q]) {
                        i += 3;
                        state.multiline_string = None;
                        break;
                    }
                    i += 1;
                }
            } else {
                i += 1;
                while i < n {
                    if chars[i] == '\\' && i + 1 < n {
                        i += 2;
                        continue;
                    }
                    if chars[i] == q {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            push_span(&mut out, start, i - start, TokenKind::StringLit);
            expect_fn_name = false;
            continue;
        }

        // 10. Rust byte/c-string literal `b"..."`, `c"..."`, `b'...'`
        if lang == SyntaxLang::Rust
            && matches!(ch, 'b' | 'c')
            && i + 1 < n
            && (chars[i + 1] == '"' || (ch == 'b' && chars[i + 1] == '\''))
        {
            let start = i;
            let q = chars[i + 1];
            i += 2;
            while i < n {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::StringLit);
            expect_fn_name = false;
            continue;
        }

        // 11. Triple-quoted Python strings (`"""`, `'''`)
        if lang == SyntaxLang::Python
            && (slice_starts_with(chars, i, &['"', '"', '"'])
                || slice_starts_with(chars, i, &['\'', '\'', '\'']))
        {
            let q = ch;
            let ms = if q == '"' {
                MultilineString::TripleDouble
            } else {
                MultilineString::TripleSingle
            };
            let start = i;
            i += 3;
            state.multiline_string = Some(ms);
            while i < n {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if slice_starts_with(chars, i, &[q, q, q]) {
                    i += 3;
                    state.multiline_string = None;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::StringLit);
            expect_fn_name = false;
            continue;
        }

        // 12. Backtick strings (JS/TS/Go/Shell)
        if ch == '`'
            && matches!(
                lang,
                SyntaxLang::JavaScript
                    | SyntaxLang::TypeScript
                    | SyntaxLang::Go
                    | SyntaxLang::Shell
            )
        {
            let start = i;
            i += 1;
            let multiline = matches!(
                lang,
                SyntaxLang::JavaScript | SyntaxLang::TypeScript | SyntaxLang::Go
            );
            if multiline {
                state.multiline_string = Some(MultilineString::Backtick);
            }
            while i < n {
                if lang != SyntaxLang::Go && chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == '`' {
                    i += 1;
                    state.multiline_string = None;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::StringLit);
            expect_fn_name = false;
            continue;
        }

        // 13. Double-quoted string
        if ch == '"' {
            let start = i;
            i += 1;
            while i < n {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == '"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            push_span(&mut out, start, i - start, TokenKind::StringLit);
            expect_fn_name = false;
            continue;
        }

        // 14. Single-quoted string / char literal / Rust lifetime
        if ch == '\'' {
            if lang == SyntaxLang::Rust {
                if let Some(end) = match_rust_char_literal(chars, i) {
                    push_span(&mut out, i, end - i, TokenKind::StringLit);
                    i = end;
                    expect_fn_name = false;
                    continue;
                }
                if i + 1 < n && is_ident_start(chars[i + 1], false) {
                    let start = i;
                    i += 1;
                    while i < n && is_ident_cont(chars[i], false) {
                        i += 1;
                    }
                    push_span(&mut out, start, i - start, TokenKind::Type);
                    expect_fn_name = false;
                    continue;
                }
            } else {
                let start = i;
                i += 1;
                while i < n {
                    if lang == SyntaxLang::Sql {
                        if chars[i] == '\'' {
                            if i + 1 < n && chars[i + 1] == '\'' {
                                i += 2;
                                continue;
                            }
                            i += 1;
                            break;
                        }
                        i += 1;
                        continue;
                    }
                    if lang != SyntaxLang::Shell && chars[i] == '\\' && i + 1 < n {
                        i += 2;
                        continue;
                    }
                    if chars[i] == '\'' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                push_span(&mut out, start, i - start, TokenKind::StringLit);
                expect_fn_name = false;
                continue;
            }
        }

        // 15. Numbers (hex, binary, octal, floats with `_` separators & type suffixes)
        if ch.is_ascii_digit() {
            let start = i;
            if ch == '0' && i + 1 < n && matches!(chars[i + 1], 'x' | 'X' | 'b' | 'B' | 'o' | 'O') {
                i += 2;
                while i < n && (chars[i].is_ascii_hexdigit() || chars[i] == '_') {
                    i += 1;
                }
            } else {
                i += 1;
                while i < n && (chars[i].is_ascii_digit() || chars[i] == '_') {
                    i += 1;
                }
                if i + 1 < n && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
                    i += 1;
                    while i < n && (chars[i].is_ascii_digit() || chars[i] == '_') {
                        i += 1;
                    }
                }
                if i < n && matches!(chars[i], 'e' | 'E') {
                    let mut j = i + 1;
                    if j < n && matches!(chars[j], '+' | '-') {
                        j += 1;
                    }
                    if j < n && chars[j].is_ascii_digit() {
                        i = j + 1;
                        while i < n && (chars[i].is_ascii_digit() || chars[i] == '_') {
                            i += 1;
                        }
                    }
                }
            }
            // Optional numeric type suffix (e.g. f64, u32, usize, L, UL, f)
            if i < n && chars[i].is_ascii_alphabetic() {
                let suf_start = i;
                while i < n && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let suf = chars_to_string(&chars[suf_start..i]);
                if !is_number_suffix(&suf) {
                    i = suf_start;
                }
            }
            push_span(&mut out, start, i - start, TokenKind::Number);
            expect_fn_name = false;
            continue;
        }

        // 16. Identifiers, keywords, types, functions, macros
        if is_ident_start(ch, allow_dollar) {
            let start = i;
            i += 1;
            while i < n && is_ident_cont(chars[i], allow_dollar) {
                i += 1;
            }
            let word = chars_to_string(&chars[start..i]);

            // Rust macro invocation `foo!` (not `!=`)
            if lang == SyntaxLang::Rust
                && i < n
                && chars[i] == '!'
                && chars.get(i + 1) != Some(&'=')
            {
                i += 1;
                push_span(&mut out, start, i - start, TokenKind::Macro);
                expect_fn_name = false;
                continue;
            }

            let kind = if is_keyword(lang, &word) {
                expect_fn_name = matches!(
                    (lang, word.as_str()),
                    (SyntaxLang::Rust, "fn")
                        | (SyntaxLang::Python, "def")
                        | (SyntaxLang::Go, "func")
                        | (SyntaxLang::JavaScript | SyntaxLang::TypeScript, "function")
                        | (SyntaxLang::Shell, "function")
                );
                TokenKind::Keyword
            } else if expect_fn_name {
                expect_fn_name = false;
                TokenKind::Function
            } else if is_builtin_type(lang, &word) {
                TokenKind::Type
            } else if lang == SyntaxLang::Shell && is_shell_builtin(&word) {
                TokenKind::Function
            } else {
                let mut peek = i;
                while peek < n && chars[peek].is_whitespace() {
                    peek += 1;
                }
                if peek < n && chars[peek] == '(' {
                    TokenKind::Function
                } else if is_pascal_case(&word) {
                    TokenKind::Type
                } else {
                    TokenKind::Plain
                }
            };
            push_span(&mut out, start, i - start, kind);
            continue;
        }

        // 17. Operators & punctuation
        expect_fn_name = false;
        if matches!(
            ch,
            '+' | '-' | '*' | '/' | '%' | '=' | '<' | '>' | '!' | '&' | '|' | '^' | '~' | '?'
        ) {
            push_span(&mut out, i, 1, TokenKind::Operator);
            i += 1;
            continue;
        }
        if matches!(
            ch,
            '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | ':' | '.'
        ) {
            push_span(&mut out, i, 1, TokenKind::Punctuation);
            i += 1;
            continue;
        }

        push_span(&mut out, i, 1, TokenKind::Plain);
        i += 1;
    }

    out
}

fn match_rust_raw_string(chars: &[char], i: usize) -> Option<(usize, usize)> {
    let n = chars.len();
    let mut j = i;
    if j < n && matches!(chars[j], 'b' | 'c') {
        j += 1;
    }
    if j >= n || chars[j] != 'r' {
        return None;
    }
    j += 1;
    let mut hashes = 0usize;
    while j < n && chars[j] == '#' {
        hashes += 1;
        j += 1;
    }
    if j < n && chars[j] == '"' {
        Some((j + 1 - i, hashes))
    } else {
        None
    }
}

fn match_rust_char_literal(chars: &[char], i: usize) -> Option<usize> {
    let n = chars.len();
    if i + 2 >= n || chars[i] != '\'' {
        return None;
    }
    if chars[i + 1] == '\\' {
        let mut j = i + 2;
        if j >= n {
            return None;
        }
        if chars[j] == 'u' && j + 1 < n && chars[j + 1] == '{' {
            j += 2;
            while j < n && chars[j] != '}' && j - i <= 12 {
                j += 1;
            }
            if j + 1 < n && chars[j] == '}' && chars[j + 1] == '\'' {
                return Some(j + 2);
            }
            return None;
        }
        if chars[j] == 'x' && j + 3 < n && chars[j + 3] == '\'' {
            return Some(j + 4);
        }
        if j + 1 < n && chars[j + 1] == '\'' {
            return Some(j + 2);
        }
        return None;
    }
    if chars[i + 1] != '\'' && chars[i + 2] == '\'' {
        return Some(i + 3);
    }
    None
}

fn match_python_string_prefix(chars: &[char], i: usize) -> Option<usize> {
    let n = chars.len();
    if i + 1 < n
        && matches!(chars[i], 'f' | 'F' | 'r' | 'R' | 'b' | 'B' | 'u' | 'U')
        && matches!(chars[i + 1], '"' | '\'')
    {
        return Some(1);
    }
    if i + 2 < n
        && matches!(chars[i], 'f' | 'F' | 'r' | 'R' | 'b' | 'B')
        && matches!(chars[i + 1], 'f' | 'F' | 'r' | 'R' | 'b' | 'B')
        && !chars[i].eq_ignore_ascii_case(&chars[i + 1])
        && matches!(chars[i + 2], '"' | '\'')
    {
        return Some(2);
    }
    None
}

fn is_number_suffix(s: &str) -> bool {
    matches!(
        s,
        "i8" | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "f32"
            | "f64"
            | "u"
            | "U"
            | "l"
            | "L"
            | "ul"
            | "UL"
            | "ll"
            | "LL"
            | "ull"
            | "ULL"
            | "f"
            | "F"
            | "d"
            | "D"
            | "n"
            | "j"
            | "J"
    )
}

fn is_pascal_case(word: &str) -> bool {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_uppercase() && chars.any(|c| c.is_ascii_lowercase())
}

fn is_keyword(lang: SyntaxLang, word: &str) -> bool {
    match lang {
        SyntaxLang::Rust => matches!(
            word,
            "as" | "async"
                | "await"
                | "break"
                | "const"
                | "continue"
                | "crate"
                | "dyn"
                | "else"
                | "enum"
                | "extern"
                | "false"
                | "fn"
                | "for"
                | "if"
                | "impl"
                | "in"
                | "let"
                | "loop"
                | "match"
                | "mod"
                | "move"
                | "mut"
                | "pub"
                | "ref"
                | "return"
                | "self"
                | "static"
                | "struct"
                | "super"
                | "trait"
                | "true"
                | "type"
                | "unsafe"
                | "use"
                | "where"
                | "while"
                | "yield"
        ),
        SyntaxLang::Python => matches!(
            word,
            "and"
                | "as"
                | "assert"
                | "async"
                | "await"
                | "break"
                | "case"
                | "class"
                | "continue"
                | "def"
                | "del"
                | "elif"
                | "else"
                | "except"
                | "False"
                | "finally"
                | "for"
                | "from"
                | "global"
                | "if"
                | "import"
                | "in"
                | "is"
                | "lambda"
                | "match"
                | "None"
                | "nonlocal"
                | "not"
                | "or"
                | "pass"
                | "raise"
                | "return"
                | "True"
                | "try"
                | "while"
                | "with"
                | "yield"
        ),
        SyntaxLang::JavaScript => matches!(
            word,
            "async"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "debugger"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "export"
                | "extends"
                | "false"
                | "finally"
                | "for"
                | "from"
                | "function"
                | "if"
                | "import"
                | "in"
                | "instanceof"
                | "let"
                | "new"
                | "null"
                | "of"
                | "return"
                | "static"
                | "super"
                | "switch"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "typeof"
                | "undefined"
                | "var"
                | "void"
                | "while"
                | "with"
                | "yield"
        ),
        SyntaxLang::TypeScript => {
            is_keyword(SyntaxLang::JavaScript, word)
                || matches!(
                    word,
                    "abstract"
                        | "as"
                        | "asserts"
                        | "declare"
                        | "enum"
                        | "implements"
                        | "infer"
                        | "interface"
                        | "is"
                        | "keyof"
                        | "module"
                        | "namespace"
                        | "override"
                        | "private"
                        | "protected"
                        | "public"
                        | "readonly"
                        | "satisfies"
                        | "type"
                )
        }
        SyntaxLang::C => matches!(
            word,
            "auto"
                | "break"
                | "case"
                | "const"
                | "continue"
                | "default"
                | "do"
                | "else"
                | "enum"
                | "extern"
                | "for"
                | "goto"
                | "if"
                | "inline"
                | "register"
                | "restrict"
                | "return"
                | "sizeof"
                | "static"
                | "struct"
                | "switch"
                | "typedef"
                | "union"
                | "volatile"
                | "while"
                | "NULL"
                | "true"
                | "false"
        ),
        SyntaxLang::Cpp => {
            is_keyword(SyntaxLang::C, word)
                || matches!(
                    word,
                    "alignas"
                        | "alignof"
                        | "catch"
                        | "class"
                        | "co_await"
                        | "co_return"
                        | "co_yield"
                        | "concept"
                        | "consteval"
                        | "constexpr"
                        | "constinit"
                        | "decltype"
                        | "delete"
                        | "explicit"
                        | "final"
                        | "friend"
                        | "mutable"
                        | "namespace"
                        | "new"
                        | "noexcept"
                        | "nullptr"
                        | "operator"
                        | "override"
                        | "private"
                        | "protected"
                        | "public"
                        | "requires"
                        | "template"
                        | "this"
                        | "throw"
                        | "try"
                        | "typename"
                        | "using"
                        | "virtual"
                )
        }
        SyntaxLang::Go => matches!(
            word,
            "break"
                | "case"
                | "chan"
                | "const"
                | "continue"
                | "default"
                | "defer"
                | "else"
                | "fallthrough"
                | "false"
                | "for"
                | "func"
                | "go"
                | "goto"
                | "if"
                | "import"
                | "interface"
                | "iota"
                | "map"
                | "nil"
                | "package"
                | "range"
                | "return"
                | "select"
                | "struct"
                | "switch"
                | "true"
                | "type"
                | "var"
        ),
        SyntaxLang::Java => matches!(
            word,
            "abstract"
                | "assert"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "default"
                | "do"
                | "else"
                | "enum"
                | "extends"
                | "false"
                | "final"
                | "finally"
                | "for"
                | "if"
                | "implements"
                | "import"
                | "instanceof"
                | "interface"
                | "native"
                | "new"
                | "null"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "record"
                | "return"
                | "sealed"
                | "static"
                | "super"
                | "switch"
                | "synchronized"
                | "this"
                | "throw"
                | "throws"
                | "transient"
                | "true"
                | "try"
                | "var"
                | "volatile"
                | "while"
                | "yield"
        ),
        SyntaxLang::Sql => {
            let up = word.to_ascii_uppercase();
            matches!(
                up.as_str(),
                "ALL"
                    | "ALTER"
                    | "ANALYZE"
                    | "AND"
                    | "AS"
                    | "ASC"
                    | "BEGIN"
                    | "BETWEEN"
                    | "BY"
                    | "CASE"
                    | "CHECK"
                    | "COMMIT"
                    | "CONSTRAINT"
                    | "CREATE"
                    | "CROSS"
                    | "DEFAULT"
                    | "DELETE"
                    | "DESC"
                    | "DISTINCT"
                    | "DROP"
                    | "ELSE"
                    | "END"
                    | "EXISTS"
                    | "EXPLAIN"
                    | "FALSE"
                    | "FOREIGN"
                    | "FROM"
                    | "FULL"
                    | "GROUP"
                    | "HAVING"
                    | "ILIKE"
                    | "IN"
                    | "INDEX"
                    | "INNER"
                    | "INSERT"
                    | "INTO"
                    | "IS"
                    | "JOIN"
                    | "KEY"
                    | "LEFT"
                    | "LIKE"
                    | "LIMIT"
                    | "NOT"
                    | "NULL"
                    | "OFFSET"
                    | "ON"
                    | "OR"
                    | "ORDER"
                    | "OUTER"
                    | "PRIMARY"
                    | "RECURSIVE"
                    | "REFERENCES"
                    | "RETURNING"
                    | "RIGHT"
                    | "ROLLBACK"
                    | "SELECT"
                    | "SET"
                    | "TABLE"
                    | "THEN"
                    | "TRUE"
                    | "UNION"
                    | "UNIQUE"
                    | "UPDATE"
                    | "VALUES"
                    | "VIEW"
                    | "WHEN"
                    | "WHERE"
                    | "WITH"
            )
        }
        SyntaxLang::Shell => matches!(
            word,
            "break"
                | "case"
                | "continue"
                | "declare"
                | "do"
                | "done"
                | "elif"
                | "else"
                | "esac"
                | "exit"
                | "export"
                | "false"
                | "fi"
                | "for"
                | "function"
                | "if"
                | "in"
                | "local"
                | "readonly"
                | "return"
                | "select"
                | "shift"
                | "source"
                | "then"
                | "true"
                | "unset"
                | "until"
                | "while"
        ),
        _ => false,
    }
}

fn is_builtin_type(lang: SyntaxLang, word: &str) -> bool {
    match lang {
        SyntaxLang::Rust => matches!(
            word,
            "bool"
                | "char"
                | "str"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "isize"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "usize"
                | "f32"
                | "f64"
                | "Self"
                | "String"
                | "Vec"
                | "Option"
                | "Result"
                | "Box"
                | "Arc"
                | "Rc"
                | "Cell"
                | "RefCell"
                | "Mutex"
                | "HashMap"
                | "HashSet"
                | "BTreeMap"
                | "BTreeSet"
                | "Cow"
                | "Path"
                | "PathBuf"
                | "Some"
                | "None"
                | "Ok"
                | "Err"
        ),
        SyntaxLang::Python => matches!(
            word,
            "int"
                | "float"
                | "str"
                | "bool"
                | "bytes"
                | "bytearray"
                | "list"
                | "tuple"
                | "dict"
                | "set"
                | "frozenset"
                | "object"
                | "type"
                | "complex"
                | "range"
                | "Any"
                | "Optional"
                | "Union"
                | "Sequence"
                | "Mapping"
                | "Callable"
                | "Iterable"
                | "Iterator"
                | "Self"
        ),
        SyntaxLang::JavaScript | SyntaxLang::TypeScript => matches!(
            word,
            "string"
                | "number"
                | "boolean"
                | "bigint"
                | "symbol"
                | "object"
                | "any"
                | "unknown"
                | "never"
                | "void"
                | "Array"
                | "Map"
                | "Set"
                | "Promise"
                | "Record"
                | "Partial"
                | "Required"
                | "Readonly"
                | "Pick"
                | "Omit"
                | "Date"
                | "RegExp"
                | "Error"
                | "Uint8Array"
        ),
        SyntaxLang::C | SyntaxLang::Cpp => matches!(
            word,
            "void"
                | "bool"
                | "char"
                | "short"
                | "int"
                | "long"
                | "float"
                | "double"
                | "signed"
                | "unsigned"
                | "size_t"
                | "ssize_t"
                | "ptrdiff_t"
                | "int8_t"
                | "int16_t"
                | "int32_t"
                | "int64_t"
                | "uint8_t"
                | "uint16_t"
                | "uint32_t"
                | "uint64_t"
                | "uintptr_t"
                | "FILE"
                | "string"
                | "vector"
                | "map"
                | "unordered_map"
                | "unique_ptr"
                | "shared_ptr"
                | "optional"
                | "span"
        ),
        SyntaxLang::Go => matches!(
            word,
            "bool"
                | "byte"
                | "complex64"
                | "complex128"
                | "error"
                | "float32"
                | "float64"
                | "int"
                | "int8"
                | "int16"
                | "int32"
                | "int64"
                | "rune"
                | "string"
                | "uint"
                | "uint8"
                | "uint16"
                | "uint32"
                | "uint64"
                | "uintptr"
                | "any"
                | "comparable"
        ),
        SyntaxLang::Java => matches!(
            word,
            "boolean"
                | "byte"
                | "char"
                | "double"
                | "float"
                | "int"
                | "long"
                | "short"
                | "void"
                | "String"
                | "Object"
                | "Integer"
                | "Long"
                | "Double"
                | "Float"
                | "Boolean"
                | "List"
                | "Map"
                | "Set"
                | "Optional"
                | "Stream"
        ),
        SyntaxLang::Sql => {
            let up = word.to_ascii_uppercase();
            matches!(
                up.as_str(),
                "INT"
                    | "INTEGER"
                    | "BIGINT"
                    | "SMALLINT"
                    | "TINYINT"
                    | "SERIAL"
                    | "BIGSERIAL"
                    | "FLOAT"
                    | "DOUBLE"
                    | "REAL"
                    | "DECIMAL"
                    | "NUMERIC"
                    | "VARCHAR"
                    | "CHAR"
                    | "TEXT"
                    | "BLOB"
                    | "BYTEA"
                    | "BOOLEAN"
                    | "BOOL"
                    | "DATE"
                    | "TIME"
                    | "TIMESTAMP"
                    | "TIMESTAMPTZ"
                    | "UUID"
                    | "JSON"
                    | "JSONB"
            )
        }
        _ => false,
    }
}

fn is_shell_builtin(word: &str) -> bool {
    matches!(
        word,
        "echo"
            | "printf"
            | "cd"
            | "pwd"
            | "ls"
            | "cat"
            | "grep"
            | "rg"
            | "sed"
            | "awk"
            | "find"
            | "mkdir"
            | "rm"
            | "cp"
            | "mv"
            | "chmod"
            | "chown"
            | "curl"
            | "wget"
            | "tar"
            | "git"
            | "cargo"
            | "rustc"
            | "python"
            | "python3"
            | "node"
            | "npm"
            | "docker"
            | "test"
            | "read"
            | "set"
            | "trap"
            | "eval"
            | "exec"
            | "xargs"
            | "sort"
            | "uniq"
            | "head"
            | "tail"
            | "wc"
            | "cut"
            | "tr"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slice_span(line: &str, sp: &HighlightSpan) -> String {
        line.chars().skip(sp.start).take(sp.len).collect()
    }

    fn assert_spans_valid(line: &str, spans: &[HighlightSpan]) {
        let total = line.chars().count();
        let mut prev_end = 0usize;
        for sp in spans {
            assert!(sp.len > 0, "zero-length span in {line:?}");
            assert!(
                sp.start >= prev_end,
                "overlapping/unsorted spans in {line:?}: prev_end={prev_end}, span={sp:?}"
            );
            assert!(
                sp.start + sp.len <= total,
                "span out of bounds in {line:?}: total={total}, span={sp:?}"
            );
            prev_end = sp.start + sp.len;
        }
    }

    #[test]
    fn parses_language_hints_and_class_attributes() {
        assert_eq!(parse_lang_hint("rust"), Some(SyntaxLang::Rust));
        assert_eq!(parse_lang_hint("language-RS"), Some(SyntaxLang::Rust));
        assert_eq!(parse_lang_hint("lang-py"), Some(SyntaxLang::Python));
        assert_eq!(parse_lang_hint("C++"), Some(SyntaxLang::Cpp));
        assert_eq!(parse_lang_hint("ts,no_run"), Some(SyntaxLang::TypeScript));
        assert_eq!(parse_lang_hint("bash"), Some(SyntaxLang::Shell));
        assert_eq!(parse_lang_hint("xhtml"), Some(SyntaxLang::HtmlXml));
        assert_eq!(
            parse_lang_from_class_attr("code-block language-rust highlight"),
            Some(SyntaxLang::Rust)
        );
        // Bare short CSS class `.c` must NOT falsely trigger C highlighting
        assert_eq!(parse_lang_from_class_attr("c box"), None);
    }

    #[test]
    fn auto_detects_major_languages() {
        assert_eq!(
            detect_language(
                "pub fn energy_mass_equivalence(mass_kg: f64) -> f64 {\n    const C: f64 = 299_792_458.0;\n    mass_kg * C * C\n}"
            ),
            SyntaxLang::Rust
        );
        assert_eq!(
            detect_language(
                "pub fn radial_freq(fx: f32, fy: f32) -> f32 {\n    (fx * fx + fy * fy).sqrt()\n}"
            ),
            SyntaxLang::Rust
        );
        assert_eq!(
            detect_language(
                "def quadratic_roots(a: float, b: float, c: float) -> tuple[float, float]:\n    disc = (b * b - 4 * a * c) ** 0.5\n    return ((-b + disc) / (2 * a), (-b - disc) / (2 * a))"
            ),
            SyntaxLang::Python
        );
        assert_eq!(
            detect_language("SELECT id, name FROM users WHERE active = 1 ORDER BY id DESC;"),
            SyntaxLang::Sql
        );
        assert_eq!(
            detect_language("{\"title\": \"Kindle\", \"pages\": 42, \"color\": true}"),
            SyntaxLang::Json
        );
        assert_eq!(
            detect_language("package main\nimport \"fmt\"\nfunc main() { x := 1; fmt.Println(x) }"),
            SyntaxLang::Go
        );
        assert_eq!(
            detect_language("#!/bin/bash\nexport FOO=bar\necho \"$FOO\" | grep bar"),
            SyntaxLang::Shell
        );
        assert_eq!(
            detect_language("interface User {\n  readonly id: number;\n  name: string;\n}"),
            SyntaxLang::TypeScript
        );
        assert_eq!(
            detect_language("#include <iostream>\nint main() { std::cout << \"hi\"; }"),
            SyntaxLang::Cpp
        );
        assert_eq!(
            detect_language("<html><body><p class=\"lead\">Hi</p></body></html>"),
            SyntaxLang::HtmlXml
        );
        assert_eq!(
            detect_language(".card { background-color: #fff; padding: 12px; color: #222; }"),
            SyntaxLang::Css
        );
    }

    #[test]
    fn highlights_rust_tokens_multiline_comments_and_raw_strings() {
        let lines = [
            "#[derive(Debug)]",
            "pub fn radial_freq(fx: f32, fy: f32) -> f32 {",
            "    /* outer /* nested */",
            "       still comment */",
            "    let s = r#\"hello \"world\"\"#; // moiré note",
            "    const C: f64 = 299_792_458.0;",
            "    println!(\"{}\", (fx * fx + fy * fy).sqrt());",
            "}",
        ];
        let mut st = HighlightState::default();
        let mut all = Vec::new();
        for l in &lines {
            let sp = highlight_line(l, SyntaxLang::Rust, &mut st);
            assert_spans_valid(l, &sp);
            all.push(sp);
        }
        assert_eq!(st.block_comment_depth, 0);
        // Line 0: #[derive macro + Debug type
        assert!(
            all[0]
                .iter()
                .any(|s| s.kind == TokenKind::Macro && slice_span(lines[0], s) == "#[derive")
        );
        assert!(
            all[0]
                .iter()
                .any(|s| s.kind == TokenKind::Type && slice_span(lines[0], s) == "Debug")
        );
        // Line 1: pub, fn keywords; radial_freq function; f32 type
        assert!(
            all[1]
                .iter()
                .any(|s| s.kind == TokenKind::Keyword && slice_span(lines[1], s) == "pub")
        );
        assert!(
            all[1]
                .iter()
                .any(|s| s.kind == TokenKind::Keyword && slice_span(lines[1], s) == "fn")
        );
        assert!(
            all[1]
                .iter()
                .any(|s| s.kind == TokenKind::Function && slice_span(lines[1], s) == "radial_freq")
        );
        assert!(
            all[1]
                .iter()
                .any(|s| s.kind == TokenKind::Type && slice_span(lines[1], s) == "f32")
        );
        // Line 3: continuation of nested block comment
        assert!(all[3].iter().any(|s| s.kind == TokenKind::Comment));
        // Line 4: raw string + unicode comment
        assert!(
            all[4]
                .iter()
                .any(|s| s.kind == TokenKind::StringLit
                    && slice_span(lines[4], s).starts_with("r#\""))
        );
        assert!(
            all[4]
                .iter()
                .any(|s| s.kind == TokenKind::Comment && slice_span(lines[4], s).contains("moiré"))
        );
        // Line 5: float with underscores
        assert!(
            all[5]
                .iter()
                .any(|s| s.kind == TokenKind::Number && slice_span(lines[5], s) == "299_792_458.0")
        );
        // Line 6: println! macro + sqrt function
        assert!(
            all[6]
                .iter()
                .any(|s| s.kind == TokenKind::Macro && slice_span(lines[6], s) == "println!")
        );
        assert!(
            all[6]
                .iter()
                .any(|s| s.kind == TokenKind::Function && slice_span(lines[6], s) == "sqrt")
        );
    }

    #[test]
    fn highlights_python_triple_quoted_strings_and_types() {
        let lines = [
            "@staticmethod",
            "def quadratic_roots(a: float, b: float, c: float) -> tuple[float, float]:",
            "    \"\"\"Multi-line",
            "    docstring\"\"\"",
            "    disc = (b * b - 4 * a * c) ** 0.5",
            "    return ((-b + disc) / (2 * a), (-b - disc) / (2 * a))",
        ];
        let mut st = HighlightState::default();
        let mut all = Vec::new();
        for l in &lines {
            let sp = highlight_line(l, SyntaxLang::Python, &mut st);
            assert_spans_valid(l, &sp);
            all.push(sp);
        }
        assert!(st.multiline_string.is_none());
        assert!(
            all[0]
                .iter()
                .any(|s| s.kind == TokenKind::Macro && slice_span(lines[0], s) == "@staticmethod")
        );
        assert!(
            all[1]
                .iter()
                .any(|s| s.kind == TokenKind::Keyword && slice_span(lines[1], s) == "def")
        );
        assert!(
            all[1]
                .iter()
                .any(|s| s.kind == TokenKind::Function
                    && slice_span(lines[1], s) == "quadratic_roots")
        );
        assert!(
            all[1]
                .iter()
                .any(|s| s.kind == TokenKind::Type && slice_span(lines[1], s) == "tuple")
        );
        assert!(all[2].iter().any(|s| s.kind == TokenKind::StringLit));
        assert!(all[3].iter().any(|s| s.kind == TokenKind::StringLit));
        assert!(
            all[4]
                .iter()
                .any(|s| s.kind == TokenKind::Number && slice_span(lines[4], s) == "0.5")
        );
        assert!(
            all[5]
                .iter()
                .any(|s| s.kind == TokenKind::Keyword && slice_span(lines[5], s) == "return")
        );
    }
}
