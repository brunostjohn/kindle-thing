//! Anki TSV, RFC 4180 CSV, Obsidian Markdown, JSON, and bundle exporters for Kindle vocabulary.

use super::{VocabEntry, format_timestamp_iso};
use anyhow::{Context, Result};
use kt_core::text::csv_escape;
use regex::{Regex, RegexBuilder};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

/// Export vocabulary entries as an Anki-ready UTF-8 TSV deck with HTML formatting and tags.
pub fn export_vocab_anki_tsv(entries: &[VocabEntry]) -> String {
    let mut out = String::from("#separator:tab\n#html:true\n#tags column:3\n");
    for entry in entries {
        let front =
            if !entry.stem.is_empty() && entry.stem.to_lowercase() != entry.word.to_lowercase() {
                format!(
                    "<b>{}</b> <small>({})</small>",
                    html_escape_inline(&entry.word),
                    html_escape_inline(&entry.stem)
                )
            } else {
                format!("<b>{}</b>", html_escape_inline(&entry.word))
            };

        let usage_html = highlight_word_in_usage(&entry.usage, &entry.word, &entry.stem);
        let citation = match (entry.book_title.is_empty(), entry.authors.is_empty()) {
            (false, false) => format!(
                "{} — {}",
                html_escape_inline(&entry.book_title),
                html_escape_inline(&entry.authors)
            ),
            (false, true) => html_escape_inline(&entry.book_title),
            (true, false) => html_escape_inline(&entry.authors),
            (true, true) => String::new(),
        };
        let back = match (usage_html.is_empty(), citation.is_empty()) {
            (false, false) => format!("{usage_html}<br><small>{citation}</small>"),
            (false, true) => usage_html,
            (true, false) => format!("<small>{citation}</small>"),
            (true, true) => String::new(),
        };

        let mut tags = vec!["kindle-vocab".to_owned()];
        let clean_lang = sanitize_anki_tag(&entry.lang);
        if !clean_lang.is_empty() {
            tags.push(format!("lang-{clean_lang}"));
        }
        let clean_book = sanitize_anki_tag(&entry.book_title);
        if !clean_book.is_empty() {
            tags.push(format!("book-{clean_book}"));
        }

        let _ = writeln!(out, "{front}\t{back}\t{}", tags.join(" "));
    }
    out
}

/// Export vocabulary entries as RFC 4180 CSV (`word,stem,lang,usage,book_title,authors,date,mastered`).
pub fn export_vocab_csv(entries: &[VocabEntry]) -> String {
    let mut out = String::from("word,stem,lang,usage,book_title,authors,date,mastered\n");
    for entry in entries {
        let date = format_timestamp_iso(entry.timestamp_ms);
        let mastered = if entry.mastered { "true" } else { "false" };
        let _ = writeln!(
            out,
            "{},{},{},{},{},{},{},{}",
            csv_escape(&entry.word),
            csv_escape(&entry.stem),
            csv_escape(&entry.lang),
            csv_escape(&entry.usage),
            csv_escape(&entry.book_title),
            csv_escape(&entry.authors),
            csv_escape(&date),
            mastered,
        );
    }
    out
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct BookGroupKey {
    is_unknown: bool,
    title_lower: String,
    authors_lower: String,
}

struct BookGroup<'a> {
    title: &'a str,
    authors: &'a str,
    entries: Vec<&'a VocabEntry>,
}

/// Export vocabulary entries as grouped-by-book Obsidian-friendly Markdown.
pub fn export_vocab_markdown(entries: &[VocabEntry]) -> String {
    let mut grouped: BTreeMap<BookGroupKey, BookGroup<'_>> = BTreeMap::new();
    for entry in entries {
        let key = BookGroupKey {
            is_unknown: entry.book_title.is_empty(),
            title_lower: entry.book_title.to_lowercase(),
            authors_lower: entry.authors.to_lowercase(),
        };
        grouped
            .entry(key)
            .or_insert_with(|| BookGroup {
                title: entry.book_title.as_str(),
                authors: entry.authors.as_str(),
                entries: Vec::new(),
            })
            .entries
            .push(entry);
    }

    let mut out = String::new();
    let _ = writeln!(out, "# Kindle Vocabulary\n");
    let _ = writeln!(
        out,
        "*{} {} · {} {}*\n",
        grouped.len(),
        if grouped.len() == 1 { "book" } else { "books" },
        entries.len(),
        if entries.len() == 1 { "word" } else { "words" },
    );

    for group in grouped.into_values() {
        let heading = if group.title.is_empty() {
            "Unknown Book"
        } else {
            group.title
        };
        let _ = writeln!(out, "## {heading}");
        if !group.authors.is_empty() {
            let _ = writeln!(out, "*by {}*", group.authors);
        }
        out.push('\n');

        for entry in group.entries {
            let mut meta = Vec::new();
            if !entry.stem.is_empty() && entry.stem.to_lowercase() != entry.word.to_lowercase() {
                meta.push(format!("stem: {}", entry.stem));
            }
            if !entry.lang.is_empty() {
                meta.push(entry.lang.clone());
            }
            let iso = format_timestamp_iso(entry.timestamp_ms);
            if !iso.is_empty() {
                meta.push(iso);
            }
            if entry.mastered {
                meta.push("Mastered".to_owned());
            }

            if meta.is_empty() {
                let _ = writeln!(out, "- **{}**", entry.word);
            } else {
                let _ = writeln!(out, "- **{}** *({})*", entry.word, meta.join(" · "));
            }

            if !entry.usage.is_empty() {
                for line in entry.usage.lines() {
                    let _ = writeln!(out, "  > {line}");
                }
            }
        }
        out.push_str("\n---\n\n");
    }

    out
}

/// Export vocabulary entries as pretty-printed JSON.
pub fn export_vocab_json(entries: &[VocabEntry]) -> Result<String> {
    Ok(serde_json::to_string_pretty(entries)?)
}

/// Export a complete vocabulary bundle (Anki TSV, CSV, Markdown, JSON) into `dest_dir`,
/// returning the path to `Kindle Vocabulary (Anki).tsv`.
pub fn export_vocab_bundle_to_dir(entries: &[VocabEntry], dest_dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(dest_dir)
        .with_context(|| format!("Couldn't create export folder {}", dest_dir.display()))?;

    let anki_path = dest_dir.join("Kindle Vocabulary (Anki).tsv");
    let csv_path = dest_dir.join("Kindle Vocabulary.csv");
    let md_path = dest_dir.join("Kindle Vocabulary.md");
    let json_path = dest_dir.join("Kindle Vocabulary.json");

    fs::write(&anki_path, export_vocab_anki_tsv(entries))
        .with_context(|| format!("Couldn't write {}", anki_path.display()))?;
    fs::write(&csv_path, export_vocab_csv(entries))
        .with_context(|| format!("Couldn't write {}", csv_path.display()))?;
    fs::write(&md_path, export_vocab_markdown(entries))
        .with_context(|| format!("Couldn't write {}", md_path.display()))?;
    let json = export_vocab_json(entries)?;
    fs::write(&json_path, json)
        .with_context(|| format!("Couldn't write {}", json_path.display()))?;

    Ok(anki_path)
}

fn highlight_word_in_usage(usage: &str, word: &str, stem: &str) -> String {
    if usage.is_empty() {
        return String::new();
    }

    let word_trimmed = word.trim();
    let stem_trimmed = stem.trim();

    let matched_re = find_highlight_regex(usage, word_trimmed).or_else(|| {
        if !stem_trimmed.is_empty() && stem_trimmed.to_lowercase() != word_trimmed.to_lowercase() {
            find_highlight_regex(usage, stem_trimmed)
        } else {
            None
        }
    });

    let Some(re) = matched_re else {
        return html_escape_multiline(usage);
    };

    let mut out = String::with_capacity(usage.len() + 16);
    let mut last = 0usize;
    for m in re.find_iter(usage) {
        out.push_str(&html_escape_multiline(&usage[last..m.start()]));
        out.push_str("<b>");
        out.push_str(&html_escape_multiline(m.as_str()));
        out.push_str("</b>");
        last = m.end();
    }
    out.push_str(&html_escape_multiline(&usage[last..]));
    out
}

fn find_highlight_regex(usage: &str, needle: &str) -> Option<Regex> {
    if needle.is_empty() {
        return None;
    }
    let escaped = regex::escape(needle);
    if let Ok(re) = RegexBuilder::new(&format!(r"\b{escaped}\b"))
        .case_insensitive(true)
        .build()
        && re.is_match(usage)
    {
        return Some(re);
    }

    let starts_alnum = needle.chars().next().is_some_and(char::is_alphanumeric);
    let ends_alnum = needle
        .chars()
        .next_back()
        .is_some_and(char::is_alphanumeric);
    let has_non_spaced_script = needle.chars().any(is_non_spaced_script);
    if (has_non_spaced_script || !starts_alnum || !ends_alnum)
        && let Ok(re) = RegexBuilder::new(&escaped).case_insensitive(true).build()
        && re.is_match(usage)
    {
        return Some(re);
    }
    None
}

fn is_non_spaced_script(c: char) -> bool {
    matches!(
        c,
        '\u{0E00}'..='\u{0E7F}'
            | '\u{3040}'..='\u{30FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
    )
}

fn html_escape_inline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' | '\r' => out.push(' '),
            _ => out.push(ch),
        }
    }
    out
}

fn html_escape_multiline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push(' '),
            '\r' => {
                chars.next_if_eq(&'\n');
                out.push_str("<br>");
            }
            '\n' => out.push_str("<br>"),
            _ => out.push(ch),
        }
    }
    out
}

fn sanitize_anki_tag(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = true;
    for ch in raw.chars() {
        if ch.is_alphanumeric() {
            out.extend(ch.to_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_end_matches('-');
    trimmed
        .chars()
        .take(64)
        .collect::<String>()
        .trim_end_matches('-')
        .to_owned()
}
