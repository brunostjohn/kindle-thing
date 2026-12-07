use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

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

    // Split only on standalone `==========` separator lines (never mid-passage text).
    let mut blocks: Vec<Vec<&str>> = Vec::new();
    let mut cur_block: Vec<&str> = Vec::new();
    for line in cleaned.lines() {
        if line.trim().trim_start_matches('\u{FEFF}').trim() == "==========" {
            if !cur_block.is_empty() {
                blocks.push(std::mem::take(&mut cur_block));
            }
        } else {
            cur_block.push(line);
        }
    }
    if !cur_block.is_empty() {
        blocks.push(cur_block);
    }

    for raw_lines in blocks {
        // Drop leading/trailing blank or BOM-only lines without losing mid-file BOM headers.
        let mut start = 0usize;
        while start < raw_lines.len()
            && raw_lines[start]
                .trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}')
                .is_empty()
        {
            start += 1;
        }
        let mut end = raw_lines.len();
        while end > start
            && raw_lines[end - 1]
                .trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}')
                .is_empty()
        {
            end -= 1;
        }
        let lines = &raw_lines[start..end];
        if lines.len() < 2 {
            continue;
        }
        let header_line = lines[0]
            .trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}')
            .trim();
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

        // Deduplicate adjusted/overlapping highlights only when at the same or nearby location
        // (or when neither has a parsed location), so unrelated repeats across chapters are preserved.
        if kind == ClippingKind::Highlight
            && let Some(prev) = list.iter_mut().rev().take(6).find(|e| {
                if e.kind != ClippingKind::Highlight {
                    return false;
                }
                let same_loc = location_start.is_some() && e.location_start == location_start;
                let near_loc = match (location_start, e.location_start) {
                    (Some(a), Some(b)) => a.abs_diff(b) <= 50,
                    (None, None) => true,
                    _ => false,
                };
                same_loc || (near_loc && (body.contains(&e.body) || e.body.contains(&body)))
            })
        {
            if body.len() >= prev.body.len() {
                prev.body = body;
                prev.location = location.or(prev.location.take());
                prev.location_start = location_start.or(prev.location_start);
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

const MAX_NOTE_LOCATION_DISTANCE: u64 = 5;

/// Export parsed Kindle highlights & notes as an official Readwise CSV
/// (`Highlight,Title,Author,URL,Note,Location,Date`), attaching any adjacent `Note`
/// at the same or nearby location to its highlight when applicable.
pub fn export_clippings_readwise_csv(books: &[BookClippings]) -> String {
    let mut out = String::from("Highlight,Title,Author,URL,Note,Location,Date\n");

    for book in books {
        let mut attached_notes: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
        let mut attached_note_indices: HashSet<usize> = HashSet::new();

        for (note_idx, entry) in book.entries.iter().enumerate() {
            if entry.kind != ClippingKind::Note || entry.body.trim().is_empty() {
                continue;
            }
            if let Some(highlight_idx) = find_highlight_for_note(&book.entries, note_idx, entry) {
                attached_notes
                    .entry(highlight_idx)
                    .or_default()
                    .push(entry.body.as_str());
                attached_note_indices.insert(note_idx);
            }
        }

        for (idx, entry) in book.entries.iter().enumerate() {
            match entry.kind {
                ClippingKind::Bookmark => {}
                ClippingKind::Highlight => {
                    if entry.body.trim().is_empty() {
                        continue;
                    }
                    let note_text = attached_notes
                        .get(&idx)
                        .map(|notes| notes.join("\n\n"))
                        .unwrap_or_default();
                    write_readwise_row(&mut out, book, entry, &entry.body, &note_text);
                }
                ClippingKind::Note => {
                    if attached_note_indices.contains(&idx) || entry.body.trim().is_empty() {
                        continue;
                    }
                    write_readwise_row(&mut out, book, entry, &entry.body, "");
                }
            }
        }
    }

    out
}

/// Case-insensitive multi-token search across book title, author, and highlight body.
pub fn filter_clippings(books: &[BookClippings], query: &str) -> Vec<BookClippings> {
    let tokens: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if tokens.is_empty() {
        return books.to_vec();
    }

    let mut filtered = Vec::new();
    for book in books {
        let title_lower = book.title.to_lowercase();
        let author_lower = book.author.to_lowercase();
        let remaining_tokens: Vec<&str> = tokens
            .iter()
            .map(String::as_str)
            .filter(|&tok| !title_lower.contains(tok) && !author_lower.contains(tok))
            .collect();

        if remaining_tokens.is_empty() {
            filtered.push(book.clone());
            continue;
        }

        let matching_entries: Vec<ClippingEntry> = book
            .entries
            .iter()
            .filter(|entry| {
                let body_lower = entry.body.to_lowercase();
                let entry_title = entry.book_title.to_lowercase();
                let entry_author = entry.author.to_lowercase();
                remaining_tokens.iter().all(|&tok| {
                    body_lower.contains(tok)
                        || entry_title.contains(tok)
                        || entry_author.contains(tok)
                })
            })
            .cloned()
            .collect();

        if !matching_entries.is_empty() {
            filtered.push(BookClippings {
                title: book.title.clone(),
                author: book.author.clone(),
                entries: matching_entries,
            });
        }
    }
    filtered
}

/// Export parsed Kindle clippings into `dest_dir`, writing `kindle-clippings.md`,
/// `kindle-clippings.json`, and `Kindle Highlights (Readwise).csv`, returning the
/// primary Markdown file path.
pub fn export_clippings_to_dir(books: &[BookClippings], dest_dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(dest_dir)
        .with_context(|| format!("Couldn't create export folder {}", dest_dir.display()))?;

    let md_path = dest_dir.join("kindle-clippings.md");
    let json_path = dest_dir.join("kindle-clippings.json");
    let readwise_csv_path = dest_dir.join("Kindle Highlights (Readwise).csv");

    fs::write(&md_path, export_clippings_markdown(books))
        .with_context(|| format!("Couldn't write {}", md_path.display()))?;
    let json = export_clippings_json(books)?;
    fs::write(&json_path, json)
        .with_context(|| format!("Couldn't write {}", json_path.display()))?;
    fs::write(&readwise_csv_path, export_clippings_readwise_csv(books))
        .with_context(|| format!("Couldn't write {}", readwise_csv_path.display()))?;

    Ok(md_path)
}

fn write_readwise_row(
    out: &mut String,
    book: &BookClippings,
    entry: &ClippingEntry,
    highlight: &str,
    note: &str,
) {
    let location = entry
        .location
        .clone()
        .or_else(|| entry.location_start.map(|n| n.to_string()))
        .unwrap_or_default();
    let date = entry.added_on.as_deref().unwrap_or("");
    let _ = writeln!(
        out,
        "{},{},{},,{},{},{}",
        csv_escape(highlight),
        csv_escape(&book.title),
        csv_escape(&book.author),
        csv_escape(note),
        csv_escape(&location),
        csv_escape(date),
    );
}

fn find_highlight_for_note(
    entries: &[ClippingEntry],
    note_idx: usize,
    note: &ClippingEntry,
) -> Option<usize> {
    if let Some(note_bounds) = parse_location_bounds(note) {
        let mut best: Option<((u64, bool, usize), usize)> = None;
        for (idx, candidate) in entries.iter().enumerate() {
            if candidate.kind != ClippingKind::Highlight || candidate.body.trim().is_empty() {
                continue;
            }
            let Some(cand_bounds) = parse_location_bounds(candidate) else {
                continue;
            };
            let dist = location_distance(cand_bounds, note_bounds);
            if dist > MAX_NOTE_LOCATION_DISTANCE {
                continue;
            }
            let score = (dist, idx > note_idx, note_idx.abs_diff(idx));
            if best.is_none_or(|(best_score, _)| score < best_score) {
                best = Some((score, idx));
            }
        }
        return best.map(|(_, idx)| idx);
    }

    let neighbors = [note_idx.checked_sub(1), note_idx.checked_add(1)];
    for candidate_idx in neighbors.into_iter().flatten() {
        if let Some(candidate) = entries.get(candidate_idx)
            && candidate.kind == ClippingKind::Highlight
            && !candidate.body.trim().is_empty()
            && (note.page.is_none() || candidate.page == note.page)
        {
            return Some(candidate_idx);
        }
    }
    None
}

fn parse_location_bounds(entry: &ClippingEntry) -> Option<(u64, u64)> {
    if let Some(ref loc) = entry.location {
        let mut parts = loc.split('-');
        if let Some(start) = parts.next().and_then(|s| s.trim().parse::<u64>().ok()) {
            let end = parts
                .next()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(start);
            return Some((start.min(end), start.max(end)));
        }
    }
    entry.location_start.map(|s| (s, s))
}

fn location_distance(a: (u64, u64), b: (u64, u64)) -> u64 {
    if a.0 <= b.1 && b.0 <= a.1 {
        0
    } else if a.1 < b.0 {
        b.0 - a.1
    } else {
        a.0 - b.1
    }
}

fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        let mut out = String::with_capacity(field.len() + 2);
        out.push('"');
        for ch in field.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
        out
    } else {
        field.to_owned()
    }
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

    #[test]
    fn exports_readwise_csv_attaching_adjacent_notes_and_escaping_rfc4180() {
        let books = vec![BookClippings {
            title: "Dune, Book 1".into(),
            author: "Frank \"Arrakis\" Herbert".into(),
            entries: vec![
                ClippingEntry {
                    book_title: "Dune, Book 1".into(),
                    author: "Frank \"Arrakis\" Herbert".into(),
                    kind: ClippingKind::Highlight,
                    page: Some("12".into()),
                    location: Some("210-215".into()),
                    location_start: Some(210),
                    added_on: Some("Monday, January 1, 2026 9:01:00 AM".into()),
                    body: "Fear is the \"mind-killer\".".into(),
                },
                ClippingEntry {
                    book_title: "Dune, Book 1".into(),
                    author: "Frank \"Arrakis\" Herbert".into(),
                    kind: ClippingKind::Note,
                    page: Some("12".into()),
                    location: Some("215".into()),
                    location_start: Some(215),
                    added_on: Some("Monday, January 1, 2026 9:02:00 AM".into()),
                    body: "Litany against fear.".into(),
                },
                ClippingEntry {
                    book_title: "Dune, Book 1".into(),
                    author: "Frank \"Arrakis\" Herbert".into(),
                    kind: ClippingKind::Highlight,
                    page: Some("20".into()),
                    location: Some("300-305".into()),
                    location_start: Some(300),
                    added_on: None,
                    body: "The spice must flow.".into(),
                },
                ClippingEntry {
                    book_title: "Dune, Book 1".into(),
                    author: "Frank \"Arrakis\" Herbert".into(),
                    kind: ClippingKind::Note,
                    page: Some("20".into()),
                    location: Some("308".into()),
                    location_start: Some(308),
                    added_on: None,
                    body: "Nearby note within 5 locations.".into(),
                },
                ClippingEntry {
                    book_title: "Dune, Book 1".into(),
                    author: "Frank \"Arrakis\" Herbert".into(),
                    kind: ClippingKind::Bookmark,
                    page: Some("25".into()),
                    location: Some("400".into()),
                    location_start: Some(400),
                    added_on: None,
                    body: String::new(),
                },
                ClippingEntry {
                    book_title: "Dune, Book 1".into(),
                    author: "Frank \"Arrakis\" Herbert".into(),
                    kind: ClippingKind::Note,
                    page: Some("50".into()),
                    location: Some("900".into()),
                    location_start: Some(900),
                    added_on: None,
                    body: "Standalone note far from highlights.".into(),
                },
            ],
        }];

        let csv = export_clippings_readwise_csv(&books);
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines[0], "Highlight,Title,Author,URL,Note,Location,Date");
        // 3 data rows: highlight+attached note, highlight+nearby note, standalone note (bookmark skipped)
        assert_eq!(lines.len(), 4);

        assert_eq!(
            lines[1],
            "\"Fear is the \"\"mind-killer\"\".\",\"Dune, Book 1\",\"Frank \"\"Arrakis\"\" Herbert\",,Litany against fear.,210-215,\"Monday, January 1, 2026 9:01:00 AM\""
        );
        assert_eq!(
            lines[2],
            "The spice must flow.,\"Dune, Book 1\",\"Frank \"\"Arrakis\"\" Herbert\",,Nearby note within 5 locations.,300-305,"
        );
        assert_eq!(
            lines[3],
            "Standalone note far from highlights.,\"Dune, Book 1\",\"Frank \"\"Arrakis\"\" Herbert\",,,900,"
        );
    }

    #[test]
    fn filters_clippings_multi_token_case_insensitive() {
        let books = vec![
            BookClippings {
                title: "Dune".into(),
                author: "Frank Herbert".into(),
                entries: vec![
                    ClippingEntry {
                        book_title: "Dune".into(),
                        author: "Frank Herbert".into(),
                        kind: ClippingKind::Highlight,
                        page: None,
                        location: Some("210".into()),
                        location_start: Some(210),
                        added_on: None,
                        body: "Fear is the mind-killer.".into(),
                    },
                    ClippingEntry {
                        book_title: "Dune".into(),
                        author: "Frank Herbert".into(),
                        kind: ClippingKind::Highlight,
                        page: None,
                        location: Some("300".into()),
                        location_start: Some(300),
                        added_on: None,
                        body: "The spice must flow.".into(),
                    },
                ],
            },
            BookClippings {
                title: "Der Prozess".into(),
                author: "Franz Kafka".into(),
                entries: vec![ClippingEntry {
                    book_title: "Der Prozess".into(),
                    author: "Franz Kafka".into(),
                    kind: ClippingKind::Highlight,
                    page: None,
                    location: Some("45".into()),
                    location_start: Some(45),
                    added_on: None,
                    body: "Jemand musste Josef K. verleumdet haben.".into(),
                }],
            },
        ];

        assert_eq!(filter_clippings(&books, "").len(), 2);
        assert_eq!(filter_clippings(&books, "   ").len(), 2);

        // Matching book title keeps all entries in that book
        let by_title = filter_clippings(&books, "DUNE");
        assert_eq!(by_title.len(), 1);
        assert_eq!(by_title[0].entries.len(), 2);

        // Multi-token across author + highlight body narrows entries
        let narrow = filter_clippings(&books, "herbert SPICE");
        assert_eq!(narrow.len(), 1);
        assert_eq!(narrow[0].entries.len(), 1);
        assert_eq!(narrow[0].entries[0].body, "The spice must flow.");

        // Body-only match across another book
        let by_body = filter_clippings(&books, "josef verleumdet");
        assert_eq!(by_body.len(), 1);
        assert_eq!(by_body[0].title, "Der Prozess");

        assert!(filter_clippings(&books, "herbert kafka").is_empty());
    }

    #[test]
    fn exports_clippings_to_dir_writes_md_json_and_readwise_csv() {
        let raw = "Dune (Frank Herbert)\r\n\
- Your Highlight on page 12 | Location 210-215 | Added on Monday, January 1, 2026 9:01:00 AM\r\n\
\r\n\
Fear is the mind-killer.\r\n\
==========\r\n\
Dune (Frank Herbert)\r\n\
- Your Note on page 12 | Location 215 | Added on Monday, January 1, 2026 9:02:00 AM\r\n\
\r\n\
Litany against fear.\r\n\
==========\r\n";

        let books = parse_clippings(raw);
        let dir =
            std::env::temp_dir().join(format!("kt-clippings-export-{}", uuid::Uuid::new_v4()));
        let md_path = export_clippings_to_dir(&books, &dir).unwrap();

        assert_eq!(md_path, dir.join("kindle-clippings.md"));
        assert!(dir.join("kindle-clippings.md").is_file());
        assert!(dir.join("kindle-clippings.json").is_file());
        let readwise_path = dir.join("Kindle Highlights (Readwise).csv");
        assert!(readwise_path.is_file());

        let csv = fs::read_to_string(&readwise_path).unwrap();
        assert!(csv.starts_with("Highlight,Title,Author,URL,Note,Location,Date\n"));
        assert!(csv.contains(
            "Fear is the mind-killer.,Dune,Frank Herbert,,Litany against fear.,210-215,"
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn strips_mid_file_bom_preserves_embedded_equals_and_keeps_distant_substrings() {
        let raw = "\u{FEFF}Dune (Frank Herbert)\r\n\
- Your Highlight on page 10 | Location 100-105 | Added on Monday, January 1, 2026 9:01:00 AM\r\n\
\r\n\
Header line ========== still part of highlight.\r\n\
==========\r\n\
\u{FEFF}Dune (Frank Herbert)\r\n\
- Your Highlight on page 90 | Location 900-905 | Added on Monday, January 1, 2026 9:05:00 AM\r\n\
\r\n\
still part of highlight.\r\n\
==========\r\n";

        let books = parse_clippings(raw);
        assert_eq!(books.len(), 1);
        assert_eq!(books[0].title, "Dune");
        // Both highlights must survive because location 100 and 900 are >50 apart,
        // and embedded `==========` inside text must not split the clipping.
        assert_eq!(books[0].entries.len(), 2);
        assert!(books[0].entries[0].body.contains("=========="));
        assert_eq!(books[0].entries[1].body, "still part of highlight.");
    }
}
