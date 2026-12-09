use super::{SyntaxLang, is_ident_byte};
use kt_core::text::contains_ascii_ignore_case;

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
        if contains_ascii_ignore_case(code, kw) {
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
