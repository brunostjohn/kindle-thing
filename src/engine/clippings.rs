use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClippingKind {
    Highlight,
    Note,
    Bookmark,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClippingEntry {
    pub book_title: String,
    pub author: String,
    pub kind: ClippingKind,
    pub page: Option<String>,
    pub location: Option<String>,
    pub location_start: Option<u64>,
    pub added_on: Option<String>,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookClippings {
    pub title: String,
    pub author: String,
    pub entries: Vec<ClippingEntry>,
}

/// Parse Amazon Kindle's `documents/My Clippings.txt`, supporting international Kindle locales,
/// nested parenthetical titles, overlapping highlight deduplication, and location sorting.
pub fn parse_clippings(raw_text: &str) -> Vec<BookClippings> {
    let cleaned = raw_text
        .trim_start_matches('\u{FEFF}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");

    let mut grouped: BTreeMap<(String, String), Vec<ClippingEntry>> = BTreeMap::new();

    for block in cleaned.split("==========") {
        let lines: Vec<&str> = block.trim().lines().collect();
        if lines.len() < 2 {
            continue;
        }
        let header_line = lines[0].trim().trim_start_matches('\u{FEFF}').trim();
        let meta_line = lines[1].trim();
        if header_line.is_empty() || meta_line.is_empty() {
            continue;
        }

        let (book_title, author) = split_title_and_author(header_line);
        let (kind, page, location, location_start, added_on) = parse_meta_line(meta_line);

        let body = if lines.len() > 2 {
            lines[2..]
                .iter()
                .map(|l| l.trim_end())
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_owned()
        } else {
            String::new()
        };

        if body.is_empty() && kind != ClippingKind::Bookmark {
            continue;
        }

        let key = (book_title.clone(), author.clone());
        let list = grouped.entry(key).or_default();

        // Deduplicate adjusted/overlapping highlights at the same or nearby location (keep later/longer revision)
        if kind == ClippingKind::Highlight
            && let Some(prev) = list.iter_mut().rev().take(6).find(|e| {
                e.kind == ClippingKind::Highlight
                    && ((location_start.is_some() && e.location_start == location_start)
                        || body.contains(&e.body)
                        || e.body.contains(&body))
            })
        {
            if body.len() >= prev.body.len() {
                prev.body = body;
                prev.location = location.or(prev.location.take());
                prev.page = page.or(prev.page.take());
                prev.added_on = added_on.or(prev.added_on.take());
            }
            continue;
        }

        list.push(ClippingEntry {
            book_title,
            author,
            kind,
            page,
            location,
            location_start,
            added_on,
            body,
        });
    }

    let mut books: Vec<BookClippings> = grouped
        .into_iter()
        .map(|((title, author), mut entries)| {
            entries.sort_by_key(|e| e.location_start.unwrap_or(u64::MAX));
            BookClippings {
                title,
                author,
                entries,
            }
        })
        .collect();
    books.sort_by_key(|a| a.title.to_lowercase());
    books
}

/// Export parsed Kindle highlights & notes as clean Obsidian/Notion-friendly Markdown.
pub fn export_clippings_markdown(books: &[BookClippings]) -> String {
    let total_entries: usize = books.iter().map(|b| b.entries.len()).sum();
    let mut out = format!(
        "# Kindle Highlights & Notes\n\n*{} books · {} clippings*\n\n",
        books.len(),
        total_entries
    );
    for book in books {
        out.push_str(&format!("## {}\n", book.title));
        if !book.author.is_empty() {
            out.push_str(&format!("*by {}*\n", book.author));
        }
        out.push('\n');
        for entry in &book.entries {
            let mut meta_parts = Vec::new();
            if let Some(ref p) = entry.page {
                meta_parts.push(format!("Page {p}"));
            }
            if let Some(ref loc) = entry.location {
                meta_parts.push(format!("Location {loc}"));
            }
            if let Some(ref added) = entry.added_on {
                meta_parts.push(added.clone());
            }
            let meta_suffix = if meta_parts.is_empty() {
                String::new()
            } else {
                format!(" *({})*", meta_parts.join(" · "))
            };
            match entry.kind {
                ClippingKind::Highlight => {
                    for line in entry.body.lines() {
                        out.push_str(&format!("> {line}\n"));
                    }
                    if !meta_suffix.is_empty() {
                        out.push_str(&format!("{}\n", meta_suffix.trim()));
                    }
                    out.push('\n');
                }
                ClippingKind::Note => {
                    out.push_str(&format!("**Note:** {}{meta_suffix}\n\n", entry.body));
                }
                ClippingKind::Bookmark => {
                    out.push_str(&format!("- Bookmark{meta_suffix}\n\n"));
                }
            }
        }
        out.push_str("---\n\n");
    }
    out
}

/// Export parsed Kindle highlights & notes as pretty JSON.
pub fn export_clippings_json(books: &[BookClippings]) -> Result<String> {
    Ok(serde_json::to_string_pretty(books)?)
}

fn split_title_and_author(line: &str) -> (String, String) {
    let trimmed = line.trim();
    if let Some(without_close) = trimmed.strip_suffix(')') {
        // Walk backward matching balanced parentheses so `Dune (Book 1) (Frank Herbert)` extracts `Frank Herbert`
        let bytes = without_close.as_bytes();
        let mut depth = 1usize;
        let mut open_idx = None;
        for i in (0..bytes.len()).rev() {
            match bytes[i] {
                b')' => depth += 1,
                b'(' => {
                    depth -= 1;
                    if depth == 0 {
                        open_idx = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        if let Some(idx) = open_idx {
            let title = without_close[..idx].trim();
            let author = without_close[idx + 1..].trim();
            if !title.is_empty() {
                return (title.to_owned(), author.to_owned());
            }
        }
    }
    (trimmed.to_owned(), String::new())
}

fn parse_meta_line(
    meta: &str,
) -> (
    ClippingKind,
    Option<String>,
    Option<String>,
    Option<u64>,
    Option<String>,
) {
    let lower = meta.to_ascii_lowercase();
    let kind = if lower.contains("note")
        || lower.contains("notiz")
        || lower.contains("nota")
        || meta.contains("メモ")
    {
        ClippingKind::Note
    } else if lower.contains("bookmark")
        || lower.contains("lesezeichen")
        || lower.contains("signet")
        || lower.contains("marcador")
        || meta.contains("ブックマーク")
    {
        ClippingKind::Bookmark
    } else {
        ClippingKind::Highlight
    };

    let mut page = None;
    let mut location = None;
    let mut location_start = None;
    let mut added_on = None;

    for part in meta.split('|').map(str::trim) {
        let pl = part.to_ascii_lowercase();
        if pl.contains("added on") || pl.contains("hinzugefügt") || pl.contains("ajouté") {
            let date_val = part
                .split_once("on ")
                .map(|(_, r)| r)
                .or_else(|| part.split_once("am ").map(|(_, r)| r))
                .or_else(|| part.split_once("le ").map(|(_, r)| r))
                .unwrap_or(part)
                .trim();
            if !date_val.is_empty() {
                added_on = Some(date_val.to_owned());
            }
        } else if pl.contains("location")
            || pl.contains("loc.")
            || pl.contains("position")
            || part.contains("位置")
        {
            if let Some(range) = extract_number_range(part) {
                location_start = range.split('-').next().and_then(|n| n.parse::<u64>().ok());
                location = Some(range);
            }
        } else if (pl.contains("page")
            || pl.contains("seite")
            || pl.contains("página")
            || part.contains("ページ"))
            && let Some(pg) = extract_number_range(part)
        {
            page = Some(pg);
        }
    }
    (kind, page, location, location_start, added_on)
}

fn extract_number_range(s: &str) -> Option<String> {
    let mut start = None;
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        if ch.is_ascii_digit() {
            if start.is_none() {
                start = Some(idx);
            }
            end = idx + ch.len_utf8();
        } else if start.is_some() && ch == '-' {
            end = idx + 1;
        } else if start.is_some() {
            break;
        }
    }
    let st = start?;
    let range = s[st..end].trim_end_matches('-');
    (!range.is_empty()).then_some(range.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_deduplicates_sorts_and_exports_kindle_clippings() {
        let raw = "\u{FEFF}Dune (Dune Chronicles, Book 1) (Frank Herbert)\r\n\
- Your Highlight on page 12 | Location 210-212 | Added on Monday, January 1, 2026 9:00:00 AM\r\n\
\r\n\
Fear is the mind-killer.\r\n\
==========\r\n\
Dune (Dune Chronicles, Book 1) (Frank Herbert)\r\n\
- Your Highlight on page 12 | Location 210-215 | Added on Monday, January 1, 2026 9:01:00 AM\r\n\
\r\n\
Fear is the mind-killer. Fear is the little-death.\r\n\
==========\r\n\
Dune (Dune Chronicles, Book 1) (Frank Herbert)\r\n\
- Your Note on page 12 | Location 215 | Added on Monday, January 1, 2026 9:02:00 AM\r\n\
\r\n\
Litany against fear.\r\n\
==========\r\n\
Der Prozess (Franz Kafka)\r\n\
- Ihre Markierung bei Position 45-48 | Hinzugefügt am Dienstag, 2. Januar 2026\r\n\
\r\n\
Jemand musste Josef K. verleumdet haben.\r\n\
==========\r\n";

        let books = parse_clippings(raw);
        assert_eq!(books.len(), 2);
        assert_eq!(books[0].title, "Der Prozess");
        assert_eq!(books[0].author, "Franz Kafka");
        assert_eq!(books[0].entries.len(), 1);
        assert_eq!(books[0].entries[0].location_start, Some(45));

        assert_eq!(books[1].title, "Dune (Dune Chronicles, Book 1)");
        assert_eq!(books[1].author, "Frank Herbert");
        // Overlapping adjusted highlight at Location 210 deduplicated to the longer revised version!
        assert_eq!(books[1].entries.len(), 2);
        assert_eq!(
            books[1].entries[0].body,
            "Fear is the mind-killer. Fear is the little-death."
        );
        assert_eq!(books[1].entries[1].kind, ClippingKind::Note);

        let md = export_clippings_markdown(&books);
        assert!(md.contains("## Dune (Dune Chronicles, Book 1)"));
        assert!(md.contains("> Fear is the mind-killer. Fear is the little-death."));
        assert!(md.contains("**Note:** Litany against fear."));

        let json = export_clippings_json(&books).unwrap();
        let rt: Vec<BookClippings> = serde_json::from_str(&json).unwrap();
        assert_eq!(rt, books);
    }
}
