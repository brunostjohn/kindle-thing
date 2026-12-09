//! Markdown, JSON, Readwise CSV, and bundle exporters for parsed Kindle clippings.

use super::{BookClippings, ClippingEntry, ClippingKind};
use anyhow::{Context, Result};
use kt_core::text::csv_escape;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

const MAX_NOTE_LOCATION_DISTANCE: u64 = 5;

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
