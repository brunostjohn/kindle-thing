//! Amazon Kindle `documents/My Clippings.txt` parser, search filter, and exporters.

mod export;
#[cfg(test)]
mod tests;

pub use export::{
    export_clippings_json, export_clippings_markdown, export_clippings_readwise_csv,
    export_clippings_to_dir,
};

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
