use super::*;
use std::fs;
use uuid::Uuid;

#[test]
fn parses_latex_chapters_math_tables_and_footnotes() {
    let dir = std::env::temp_dir().join(format!("kindle-tex-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let tex = r#"
\documentclass{book}
\title{Principia Mathematica}
\author{Isaac Newton}
\begin{document}
\chapter{Laws of Motion}
Force equals $\vec{F} = m a$\footnote{Second law of motion.}.
\begin{equation}
\frac{dp}{dt} = F
\end{equation}
\begin{tabular}{ll}
Quantity & Unit \\
Force & Newton \\
\end{tabular}
\end{document}
"#;
    let book = parse_latex_str(tex, &dir, "Fallback").unwrap();
    assert_eq!(book.title, "Principia Mathematica");
    assert_eq!(book.authors, vec!["Isaac Newton"]);
    assert_eq!(book.footnotes.len(), 1);
    assert!(book.chapters[0].body_xhtml.contains("<math "));
    assert!(book.chapters[0].body_xhtml.contains("<mfrac>"));
    assert!(book.chapters[0].body_xhtml.contains("<table>"));
    assert!(book.chapters[0].body_xhtml.contains("notes.xhtml#tex_fn_1"));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn parses_org_mode_headings_tables_code_and_footnotes() {
    let dir = std::env::temp_dir().join(format!("kindle-org-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let org = r#"
#+TITLE: Systems Handbook
#+AUTHOR: Alan Turing
#+SERIES: CS Notes
#+VOLUME: 2

* Chapter One
This has *bold* text[fn:n1] and inline[fn::Inline note text].

| Key | Value |
|-----+-------|
| CPU | RISC  |

#+BEGIN_SRC rust
fn main() {}
#+END_SRC

[fn:n1] Named Org footnote.
"#;
    let book = parse_org_str(org, &dir, "Fallback").unwrap();
    assert_eq!(book.title, "Systems Handbook");
    assert_eq!(book.authors, vec!["Alan Turing"]);
    assert_eq!(book.series.as_deref(), Some("CS Notes"));
    assert_eq!(book.series_index.as_deref(), Some("2"));
    assert_eq!(book.footnotes.len(), 2);
    assert!(
        book.chapters[0]
            .body_xhtml
            .contains("<strong>bold</strong>")
    );
    assert!(book.chapters[0].body_xhtml.contains("<table>"));
    assert!(
        book.chapters[0]
            .body_xhtml
            .contains("<pre><code class=\"language-rust\">")
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn parses_latex_accents_and_lstlisting_language_without_leaking_options() {
    let dir = std::env::temp_dir().join(format!("kindle-tex-acc-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let tex = r#"
\documentclass{book}
\title{Spectral Methods}
\begin{document}
\chapter{Optics}
Suppresses chromatic moir\'e, na\"{\i}ve fa\c{c}ade, Schr\"odinger, \v{s}um, \o, \ae, \ss.

\begin{lstlisting}[language=Rust]
pub fn radial_freq(fx: f32, fy: f32) -> f32 {
    (fx * fx + fy * fy).sqrt()
}
\end{lstlisting}

\begin{minted}[linenos]{python}
def f(x): return x + 1
\end{minted}
\end{document}
"#;
    let book = parse_latex_str(tex, &dir, "Fallback").unwrap();
    let html = &book.chapters[0].body_xhtml;
    assert!(html.contains("moir\u{00E9}"), "expected moiré in {html}");
    assert!(!html.contains("moir'e"), "unexpected literal moir'e");
    assert!(html.contains("na\u{00EF}ve"), "expected naïve in {html}");
    assert!(html.contains("fa\u{00E7}ade"), "expected façade in {html}");
    assert!(
        html.contains("Schr\u{00F6}dinger"),
        "expected Schrödinger in {html}"
    );
    assert!(html.contains("\u{0161}um"), "expected šum in {html}");
    assert!(html.contains("\u{00F8}"), "expected ø in {html}");
    assert!(html.contains("\u{00E6}"), "expected æ in {html}");
    assert!(html.contains("\u{00DF}"), "expected ß in {html}");
    assert!(
        html.contains("<pre><code class=\"language-rust\">pub fn radial_freq"),
        "expected language-rust class and stripped [language=Rust]: {html}"
    );
    assert!(
        !html.contains("[language=Rust]"),
        "[language=Rust] option must be stripped from code body"
    );
    assert!(
        html.contains("<pre><code class=\"language-python\">def f(x):"),
        "expected language-python class for minted: {html}"
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn parses_asciidoc_chapters_admonitions_math_tables_and_footnotes() {
    let dir = std::env::temp_dir().join(format!("kindle-adoc-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let adoc = r#"
= Practical Compilers
Grace Hopper <grace@navy.mil>
:series: Compiler Craft
:volume: 1

== Lexical Analysis

Tokens use *regular* rulesfootnote:[Deterministic finite automata.] with stem:[\alpha + \beta].

NOTE: Keep scanners linear-time.

|===
| Token | Pattern
| ID | [a-z]+
|===
"#;
    let book = parse_asciidoc_str(adoc, &dir, "Fallback").unwrap();
    assert_eq!(book.title, "Practical Compilers");
    assert_eq!(book.authors, vec!["Grace Hopper"]);
    assert_eq!(book.series.as_deref(), Some("Compiler Craft"));
    assert_eq!(book.series_index.as_deref(), Some("1"));
    assert_eq!(book.footnotes.len(), 1);
    assert!(
        book.chapters[0]
            .body_xhtml
            .contains("<strong>NOTE:</strong>")
    );
    assert!(book.chapters[0].body_xhtml.contains("<math "));
    assert!(book.chapters[0].body_xhtml.contains("<table>"));
    assert!(
        book.chapters[0]
            .body_xhtml
            .contains("notes.xhtml#adoc_fn_1")
    );
    let _ = fs::remove_dir_all(dir);
}
