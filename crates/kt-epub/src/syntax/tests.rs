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
            .any(|s| s.kind == TokenKind::StringLit && slice_span(lines[4], s).starts_with("r#\""))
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
            .any(|s| s.kind == TokenKind::Function && slice_span(lines[1], s) == "quadratic_roots")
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
