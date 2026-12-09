use crate::doc_formats::{NormalizedBook, NormalizedChapter, decode_text_bytes, xml_escape};
use anyhow::{Context, Result};
use std::{fs, path::Path};

pub fn parse_txt_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let raw = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    let text = decode_text_bytes(&raw);
    parse_txt_str(&text, fallback_title)
}

pub fn parse_txt_str(input: &str, fallback_title: &str) -> Result<NormalizedBook> {
    let mut book = NormalizedBook {
        title: fallback_title.to_owned(),
        language: "en".into(),
        ..Default::default()
    };

    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.lines().collect();

    // Detect Project Gutenberg START / END markers and extract header metadata
    let mut start_line = 0usize;
    let mut end_line = lines.len();
    for (idx, line) in lines.iter().enumerate() {
        let up = line.trim().to_ascii_uppercase();
        if up.starts_with("*** START OF") && up.contains("PROJECT GUTENBERG") {
            start_line = idx + 1;
            break;
        }
    }
    let apply_txt_header_line = |line: &str, book: &mut NormalizedBook| -> bool {
        if let Some(v) = line.strip_prefix("Title:") {
            let t = v.trim();
            if !t.is_empty() {
                book.title = t.to_owned();
            }
            true
        } else if let Some(v) = line.strip_prefix("Author:") {
            let a = v.trim();
            if !a.is_empty() && !book.authors.iter().any(|x| x == a) {
                book.authors.push(a.to_owned());
            }
            true
        } else if let Some(v) = line.strip_prefix("Language:") {
            let l = v.trim().to_ascii_lowercase();
            if l.starts_with("en") {
                book.language = "en".into();
            } else if l.starts_with("fr") {
                book.language = "fr".into();
            } else if l.starts_with("de") {
                book.language = "de".into();
            } else if l.starts_with("es") {
                book.language = "es".into();
            } else if !l.is_empty() {
                book.language = l;
            }
            true
        } else {
            false
        }
    };

    if start_line > 0 {
        for line in &lines[..start_line] {
            apply_txt_header_line(line, &mut book);
        }
        for (idx, line) in lines.iter().enumerate().skip(start_line) {
            let up = line.trim().to_ascii_uppercase();
            if up.starts_with("*** END OF") && up.contains("PROJECT GUTENBERG") {
                end_line = idx;
                break;
            }
        }
    } else {
        // Also extract standalone leading `Title:` / `Author:` / `Language:` metadata blocks
        // (before the first blank line) in plain-text manuscripts without a Gutenberg banner.
        let mut first_non_empty = 0usize;
        while first_non_empty < lines.len() && lines[first_non_empty].trim().is_empty() {
            first_non_empty += 1;
        }
        let mut block_end = first_non_empty;
        while block_end < lines.len() && !lines[block_end].trim().is_empty() {
            block_end += 1;
        }
        let block = &lines[first_non_empty..block_end];
        let is_meta_header = !block.is_empty()
            && block.len() <= 6
            && block.iter().all(|l| {
                let t = l.trim();
                t.starts_with("Title:") || t.starts_with("Author:") || t.starts_with("Language:")
            });
        if is_meta_header && block_end < lines.len() {
            for line in block {
                apply_txt_header_line(line.trim(), &mut book);
            }
            start_line = block_end + 1;
        }
    }

    let content = lines[start_line..end_line].join("\n");
    let mut cur_title = book.title.clone();
    let mut cur_html = String::new();
    let mut has_lead = false;

    for raw_para in content.split("\n\n") {
        let joined: String = raw_para
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if joined.is_empty() {
            continue;
        }
        if is_txt_scene_break(&joined) {
            cur_html.push_str("<hr/>\n");
            continue;
        }
        if is_txt_chapter_heading(&joined) {
            if !cur_html.trim().is_empty() {
                let href = format!("ch{}.xhtml", book.chapters.len());
                book.chapters.push(NormalizedChapter {
                    title: cur_title.clone(),
                    href,
                    body_xhtml: std::mem::take(&mut cur_html),
                });
                has_lead = false;
            }
            cur_title = joined.clone();
            cur_html.push_str(&format!("<h1>{}</h1>\n", xml_escape(&joined)));
            continue;
        }
        if !has_lead {
            cur_html.push_str(&format!(
                "<p class=\"chapter-lead\">{}</p>\n",
                xml_escape(&joined)
            ));
            has_lead = true;
        } else {
            cur_html.push_str(&format!("<p>{}</p>\n", xml_escape(&joined)));
        }
    }

    if !cur_html.trim().is_empty() {
        let href = format!("ch{}.xhtml", book.chapters.len());
        book.chapters.push(NormalizedChapter {
            title: cur_title,
            href,
            body_xhtml: cur_html,
        });
    }
    Ok(book)
}

fn is_txt_scene_break(s: &str) -> bool {
    let compact: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3
        && compact.len() <= 20
        && compact
            .bytes()
            .all(|b| matches!(b, b'*' | b'-' | b'_' | b'~' | b'#'))
}

fn is_txt_chapter_heading(s: &str) -> bool {
    if s.len() > 80 {
        return false;
    }
    let up = s.to_ascii_uppercase();
    for prefix in ["CHAPTER ", "PART ", "BOOK ", "ACT ", "SCENE ", "SECTION "] {
        if up.starts_with(prefix) {
            return true;
        }
    }
    matches!(
        up.as_str(),
        "PROLOGUE" | "EPILOGUE" | "INTRODUCTION" | "PREFACE" | "FOREWORD" | "AFTERWORD"
    ) || is_standalone_roman(&up)
}

fn is_standalone_roman(s: &str) -> bool {
    let clean = s.trim_end_matches('.');
    !clean.is_empty()
        && clean.len() <= 7
        && clean
            .bytes()
            .all(|b| matches!(b, b'I' | b'V' | b'X' | b'L' | b'C'))
}
