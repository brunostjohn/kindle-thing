use super::*;
use std::fs;
use uuid::Uuid;

#[test]
fn parses_markdown_frontmatter_tables_math_footnotes_and_blocks_traversal() {
    let dir = std::env::temp_dir().join(format!("kindle-md-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let md = r#"---
title: Quantum Notes
author: Richard Feynman
series: Lecture Series
series_index: 3
---

# Chapter 1

Energy satisfies $E = \frac{1}{2} m v^2$ as shown[^e1].

| Symbol | Meaning |
|---|---|
| E | Energy |

![blocked](../../../etc/passwd)

[^e1]: Kinetic energy formula.
"#;
    let book = parse_markdown_str(md, &dir, "Fallback").unwrap();
    assert_eq!(book.title, "Quantum Notes");
    assert_eq!(book.authors, vec!["Richard Feynman"]);
    assert_eq!(book.series.as_deref(), Some("Lecture Series"));
    assert_eq!(book.series_index.as_deref(), Some("3"));
    assert_eq!(book.footnotes.len(), 1);
    assert!(book.images.is_empty()); // traversal blocked
    assert!(book.chapters[0].body_xhtml.contains("<math "));
    assert!(book.chapters[0].body_xhtml.contains("<mfrac>"));
    assert!(book.chapters[0].body_xhtml.contains("<table>"));
    assert!(book.chapters[0].body_xhtml.contains("notes.xhtml#md_fn_1"));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn parses_html_preserving_ruby_svg_and_inline_styles() {
    let dir = std::env::temp_dir().join(format!("kindle-html-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let html = r#"<!doctype html><html lang="ja"><head><title>Tokyo Essay</title><meta name="author" content="Soseki"/><style>p { color: #222; }</style></head><body><h1>Intro</h1><p><ruby>漢字<rt>かんじ</rt></ruby></p><script>alert(1)</script></body></html>"#;
    let book = parse_html_str(html, &dir, "Fallback").unwrap();
    assert_eq!(book.title, "Tokyo Essay");
    assert_eq!(book.authors, vec!["Soseki"]);
    assert!(book.extra_css.contains("color: #222"));
    assert!(book.chapters[0].body_xhtml.contains("<ruby>"));
    assert!(!book.chapters[0].body_xhtml.contains("alert(1)"));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn parses_rtf_info_formatting_unicode_and_footnotes() {
    let rtf = br#"{\rtf1\ansi{\info{\title RTF Novel}{\author Jane Doe}}\pard\fs36\b Chapter 1: Unicode Escapes in RTF\b0\fs24\par Hello \b world\b0 \u8212?{\*\footnote RTF popup note.}\par\pard\fs32\b Chapter 2: Typographic Verification\b0\fs24\par Smart quotes \u8220?like these\u8221?.\par}"#;
    let book = parse_rtf_bytes(rtf, "Fallback").unwrap();
    assert_eq!(book.title, "RTF Novel");
    assert_eq!(book.authors, vec!["Jane Doe"]);
    assert_eq!(book.footnotes.len(), 1);
    assert_eq!(book.chapters.len(), 2);
    assert!(
        book.chapters[0]
            .body_xhtml
            .contains("<h1><strong>Chapter 1: Unicode Escapes in RTF</strong></h1>"),
        "bold RTF H1 must be detected via plain char length and coalesced: {}",
        book.chapters[0].body_xhtml
    );
    assert!(
        book.chapters[1]
            .body_xhtml
            .contains("<h1><strong>Chapter 2: Typographic Verification</strong></h1>"),
        "RTF Chapter 2 heading at \\fs32 must promote to H1 chapter boundary: {}",
        book.chapters[1].body_xhtml
    );
    assert!(
        book.chapters[0]
            .body_xhtml
            .contains("<strong>world</strong>")
    );
    assert!(book.chapters[0].body_xhtml.contains('\u{2014}'));
    assert!(book.chapters[0].body_xhtml.contains("notes.xhtml#rtf_fn_1"));
}

#[test]
fn parses_plain_txt_leading_metadata_headers_without_gutenberg_banner() {
    let txt = "Title: Dune & The Art of \"Testing\"\nAuthor: Sanitization QA\n\nCHAPTER I\n\nBody paragraph here.\n";
    let book = parse_txt_str(txt, "Fallback").unwrap();
    assert_eq!(book.title, "Dune & The Art of \"Testing\"");
    assert_eq!(book.authors, vec!["Sanitization QA"]);
    assert_eq!(book.chapters.len(), 1);
    assert!(
        !book.chapters[0]
            .body_xhtml
            .contains("Author: Sanitization QA")
    );
    assert!(book.chapters[0].body_xhtml.contains("<h1>CHAPTER I</h1>"));
}

#[test]
fn parses_project_gutenberg_txt_chapters_and_scene_breaks() {
    let txt = "Title: Pride and Prejudice\nAuthor: Jane Austen\n\n*** START OF THE PROJECT GUTENBERG EBOOK ***\n\nCHAPTER I\n\nIt is a truth universally acknowledged.\n\n***\n\nCHAPTER II\n\nMr. Bennet was among the earliest.\n\n*** END OF THE PROJECT GUTENBERG EBOOK ***\nFooter text.";
    let book = parse_txt_str(txt, "Fallback").unwrap();
    assert_eq!(book.title, "Pride and Prejudice");
    assert_eq!(book.authors, vec!["Jane Austen"]);
    assert_eq!(book.chapters.len(), 2);
    assert!(book.chapters[0].body_xhtml.contains("<hr/>"));
    assert!(
        book.chapters[0]
            .body_xhtml
            .contains("class=\"chapter-lead\"")
    );
    assert!(!book.chapters[1].body_xhtml.contains("Footer text"));
}

#[test]
fn converts_latex_math_accents_big_ops_functions_roots_and_md_code_langs() {
    let fourier = latex_math_to_mathml(
        r"\hat{L}(k_x, k_y) = \sum_{x=0}^{N-1} \sum^{N-1}_{y=0} L(x, y) \log N",
        true,
    );
    assert!(
        fourier.contains("<mover><mrow><mi>L</mi></mrow><mo>^</mo></mover>"),
        "expected <mover> for \\hat{{L}}: {fourier}"
    );
    assert!(
        fourier.contains("<munderover><mo>\u{2211}</mo>"),
        "expected <munderover> for \\sum with _ and ^: {fourier}"
    );
    assert!(
        fourier.contains("<mi>log</mi>"),
        "expected upright <mi>log</mi>: {fourier}"
    );

    let deg = latex_math_to_mathml(r"45^\circ", false);
    assert!(
        deg.contains("<mo>\u{00B0}</mo>"),
        "expected degree sign: {deg}"
    );

    let root = latex_math_to_mathml(r"\sqrt[3]{f_x^2 + \hbar}", false);
    assert!(root.contains("<mroot>"), "expected <mroot>: {root}");
    assert!(
        root.contains("<msubsup>"),
        "expected <msubsup> for f_x^2: {root}"
    );
    assert!(root.contains("\u{210F}"), "expected hbar: {root}");

    let dir = std::env::temp_dir().join(format!("kindle-md-lang-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let md = "# Code\n\n```rust\npub fn f() {}\n```\n\n```\nplain text\n```\n";
    let book = parse_markdown_str(md, &dir, "Code").unwrap();
    assert!(
        book.chapters[0]
            .body_xhtml
            .contains("<pre><code class=\"language-rust\">")
    );
    assert!(
        book.chapters[0]
            .body_xhtml
            .contains("<pre><code>plain text")
    );
    let _ = fs::remove_dir_all(dir);
}
