// Kindle Vocabulary Builder (vocab.db) SQLite3 reader & exporters.

use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat};
use regex::{Regex, RegexBuilder};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VocabEntry {
    pub id: String,
    pub word: String,
    pub stem: String,
    pub lang: String,
    pub usage: String,
    pub book_title: String,
    pub authors: String,
    pub timestamp_ms: i64,
    pub mastered: bool,
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        let mut wal = self.0.as_os_str().to_os_string();
        wal.push("-wal");
        let _ = fs::remove_file(PathBuf::from(wal));
        let mut shm = self.0.as_os_str().to_os_string();
        shm.push("-shm");
        let _ = fs::remove_file(PathBuf::from(shm));
    }
}

/// Parse Kindle's `system/vocabulary/vocab.db` from in-memory bytes (with optional `-wal` bytes
/// so uncheckpointed Kindle lookups are preserved) by staging a unique temporary file and
/// opening it read-only via SQLite.
pub fn parse_vocab_db_bytes_with_wal(
    db_bytes: &[u8],
    wal_bytes: Option<&[u8]>,
) -> Result<Vec<VocabEntry>> {
    let tmp_path = std::env::temp_dir().join(format!("kindle-vocab-{}.db", Uuid::new_v4()));
    let _guard = TempFileGuard(tmp_path.clone());
    fs::write(&tmp_path, db_bytes).with_context(|| {
        format!(
            "Couldn't stage temporary vocabulary DB {}",
            tmp_path.display()
        )
    })?;
    if let Some(wal) = wal_bytes
        && !wal.is_empty()
    {
        let mut wal_path = tmp_path.as_os_str().to_os_string();
        wal_path.push("-wal");
        let _ = fs::write(PathBuf::from(wal_path), wal);
    }
    parse_vocab_db_file(&tmp_path)
}

/// Parse Kindle's `system/vocabulary/vocab.db` from in-memory bytes by staging a unique
/// temporary file (always removed on drop) and opening it read-only via SQLite.
#[cfg(test)]
pub fn parse_vocab_db_bytes(db_bytes: &[u8]) -> Result<Vec<VocabEntry>> {
    parse_vocab_db_bytes_with_wal(db_bytes, None)
}

/// Open and parse a Kindle `vocab.db` file read-only, supporting both the full standard schema
/// (`WORDS`, `LOOKUPS`, `BOOK_INFO`) and partial/empty schemas gracefully.
pub fn parse_vocab_db_file(path: &Path) -> Result<Vec<VocabEntry>> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = match Connection::open_with_flags(path, flags) {
        Ok(c) => c,
        Err(first_err) => {
            // WAL-mode databases inside read-only directories cannot create `-shm`; retry with immutable=1.
            let uri_path = path.to_string_lossy().replace('\\', "/");
            let encoded = uri_path
                .replace('%', "%25")
                .replace('?', "%3F")
                .replace('#', "%23");
            let uri = if encoded.starts_with('/') {
                format!("file:{encoded}?immutable=1")
            } else {
                format!("file:/{encoded}?immutable=1")
            };
            Connection::open_with_flags(&uri, flags | OpenFlags::SQLITE_OPEN_URI).with_context(
                || {
                    format!(
                        "Couldn't open Kindle vocabulary database {} ({first_err})",
                        path.display()
                    )
                },
            )?
        }
    };

    let tables = list_tables(&conn)?;
    if !tables.contains("WORDS") {
        return Ok(Vec::new());
    }

    let words_cols = table_columns(&conn, "WORDS")?;
    let lookups_cols = if tables.contains("LOOKUPS") {
        table_columns(&conn, "LOOKUPS")?
    } else {
        HashSet::new()
    };
    let book_cols = if tables.contains("BOOK_INFO") {
        table_columns(&conn, "BOOK_INFO")?
    } else {
        HashSet::new()
    };

    let join_lookups = words_cols.contains("id") && lookups_cols.contains("word_key");
    let join_books = join_lookups && lookups_cols.contains("book_key") && book_cols.contains("id");

    let id_expr = if words_cols.contains("id") {
        "CAST(COALESCE(w.id, '') AS TEXT)"
    } else if table_has_rowid(&conn, "WORDS") {
        "CAST(w.rowid AS TEXT)"
    } else {
        "''"
    };
    let word_expr = if words_cols.contains("word") {
        "CAST(COALESCE(w.word, '') AS TEXT)"
    } else {
        "''"
    };
    let stem_expr = if words_cols.contains("stem") {
        "CAST(COALESCE(w.stem, '') AS TEXT)"
    } else {
        "''"
    };
    let lang_expr = if words_cols.contains("lang") {
        "CAST(COALESCE(w.lang, '') AS TEXT)"
    } else {
        "''"
    };
    let usage_expr = if join_lookups && lookups_cols.contains("usage") {
        "CAST(COALESCE(l.usage, '') AS TEXT)"
    } else {
        "''"
    };
    let title_expr = if join_books && book_cols.contains("title") {
        "CAST(COALESCE(b.title, '') AS TEXT)"
    } else {
        "''"
    };
    let authors_expr = if join_books && book_cols.contains("authors") {
        "CAST(COALESCE(b.authors, '') AS TEXT)"
    } else {
        "''"
    };

    let has_l_ts = join_lookups && lookups_cols.contains("timestamp");
    let has_w_ts = words_cols.contains("timestamp");
    let ts_expr = match (has_l_ts, has_w_ts) {
        (true, true) => "CAST(COALESCE(l.timestamp, w.timestamp, 0) AS INTEGER)",
        (true, false) => "CAST(COALESCE(l.timestamp, 0) AS INTEGER)",
        (false, true) => "CAST(COALESCE(w.timestamp, 0) AS INTEGER)",
        (false, false) => "0",
    };
    let cat_expr = if words_cols.contains("category") {
        "CAST(COALESCE(w.category, 0) AS INTEGER)"
    } else {
        "0"
    };
    let order_word = if words_cols.contains("word") {
        "w.word ASC"
    } else {
        "1 ASC"
    };

    let mut sql = format!(
        "SELECT\n  {id_expr},\n  {word_expr},\n  {stem_expr},\n  {lang_expr},\n  {usage_expr},\n  {title_expr},\n  {authors_expr},\n  {ts_expr},\n  {cat_expr}\nFROM WORDS w"
    );
    if join_lookups {
        sql.push_str("\nLEFT JOIN LOOKUPS l ON l.word_key = w.id");
    }
    if join_books {
        sql.push_str("\nLEFT JOIN BOOK_INFO b ON b.id = l.book_key");
    }
    if ts_expr == "0" {
        let _ = write!(sql, "\nORDER BY {order_word}");
    } else {
        let _ = write!(sql, "\nORDER BY {ts_expr} DESC, {order_word}");
    }

    let mut stmt = conn
        .prepare(&sql)
        .context("Couldn't prepare Kindle vocabulary query.")?;
    let rows = stmt
        .query_map([], |row| {
            let id: String = row.get(0)?;
            let word: String = row.get(1)?;
            let stem: String = row.get(2)?;
            let lang: String = row.get(3)?;
            let usage: String = row.get(4)?;
            let book_title: String = row.get(5)?;
            let authors: String = row.get(6)?;
            let timestamp_ms: i64 = row.get(7)?;
            let category: i64 = row.get(8)?;
            Ok(VocabEntry {
                id: id.trim().to_owned(),
                word: word.trim().to_owned(),
                stem: stem.trim().to_owned(),
                lang: lang.trim().to_owned(),
                usage: usage.trim().to_owned(),
                book_title: book_title.trim().to_owned(),
                authors: authors.trim().to_owned(),
                timestamp_ms,
                mastered: category == 100,
            })
        })
        .context("Couldn't query Kindle vocabulary entries.")?;

    let mut entries = Vec::new();
    let mut seen: HashSet<(String, String, String)> = HashSet::new();
    for row in rows {
        let entry = row.context("Couldn't decode Kindle vocabulary row.")?;
        if entry.word.is_empty() {
            continue;
        }
        let dedup_key = (
            entry.word.to_lowercase(),
            entry.lang.to_lowercase(),
            entry.usage.clone(),
        );
        if seen.insert(dedup_key) {
            entries.push(entry);
        }
    }
    Ok(entries)
}

/// Format a millisecond Unix timestamp as an ISO 8601 UTC string (`""` if `ts_ms <= 0`).
pub fn format_timestamp_iso(ts_ms: i64) -> String {
    if ts_ms <= 0 {
        return String::new();
    }
    DateTime::from_timestamp_millis(ts_ms)
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, true))
        .unwrap_or_default()
}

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

/// Case-insensitive multi-token search across `word`, `stem`, `usage`, `book_title`,
/// `authors`, and `lang`, returning the matching entry indices in original order.
pub fn filter_vocab_indices(entries: &[VocabEntry], query: &str) -> Vec<usize> {
    let tokens: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if tokens.is_empty() {
        return (0..entries.len()).collect();
    }

    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            let word = entry.word.to_lowercase();
            let stem = entry.stem.to_lowercase();
            let usage = entry.usage.to_lowercase();
            let book_title = entry.book_title.to_lowercase();
            let authors = entry.authors.to_lowercase();
            let lang = entry.lang.to_lowercase();
            tokens.iter().all(|tok| {
                let needle = tok.as_str();
                word.contains(needle)
                    || stem.contains(needle)
                    || usage.contains(needle)
                    || book_title.contains(needle)
                    || authors.contains(needle)
                    || lang.contains(needle)
            })
        })
        .map(|(idx, _)| idx)
        .collect()
}

fn table_has_rowid(conn: &Connection, table: &str) -> bool {
    let sql = match table {
        "WORDS" => "SELECT rowid FROM WORDS LIMIT 0",
        _ => return false,
    };
    conn.prepare(sql).is_ok()
}

fn list_tables(conn: &Connection) -> Result<HashSet<String>> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type IN ('table', 'view')")
        .context("File is not a valid SQLite vocabulary database.")?;
    let names = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .context("Couldn't inspect tables in Kindle vocabulary database.")?
        .collect::<std::result::Result<Vec<_>, _>>()
        .context("Couldn't read table list from Kindle vocabulary database.")?;
    Ok(names
        .into_iter()
        .map(|name| name.to_ascii_uppercase())
        .collect())
}

fn table_columns(conn: &Connection, table: &str) -> Result<HashSet<String>> {
    let pragma = match table {
        "WORDS" => "PRAGMA table_info(WORDS)",
        "LOOKUPS" => "PRAGMA table_info(LOOKUPS)",
        "BOOK_INFO" => "PRAGMA table_info(BOOK_INFO)",
        _ => return Ok(HashSet::new()),
    };
    let mut stmt = conn
        .prepare(pragma)
        .with_context(|| format!("Couldn't inspect columns of {table} table."))?;
    let cols = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .with_context(|| format!("Couldn't query columns of {table} table."))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .with_context(|| format!("Couldn't read column names of {table} table."))?;
    Ok(cols.into_iter().map(|c| c.to_ascii_lowercase()).collect())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn create_sample_vocab_db(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE WORDS (
                id TEXT PRIMARY KEY NOT NULL,
                word TEXT,
                stem TEXT,
                lang TEXT,
                category INTEGER DEFAULT 0,
                timestamp INTEGER DEFAULT 0,
                profileid TEXT
            );
            CREATE TABLE BOOK_INFO (
                id TEXT PRIMARY KEY NOT NULL,
                asin TEXT,
                guid TEXT,
                lang TEXT,
                title TEXT,
                authors TEXT
            );
            CREATE TABLE LOOKUPS (
                id TEXT PRIMARY KEY NOT NULL,
                word_key TEXT,
                book_key TEXT,
                dict_key TEXT,
                pos TEXT,
                usage TEXT,
                timestamp INTEGER DEFAULT 0
            );

            INSERT INTO BOOK_INFO (id, asin, title, authors, lang) VALUES
                ('book-dune', 'B001', 'Dune (Book 1)', 'Frank Herbert', 'en'),
                ('book-hobbit', 'B002', 'The Hobbit', 'J.R.R. Tolkien', 'en');

            INSERT INTO WORDS (id, word, stem, lang, category, timestamp) VALUES
                ('en:ephemeral', 'ephemeral', 'ephemeral', 'en', 100, 1704099000000),
                ('en:running', 'running', 'run', 'en', 0, 1704098000000),
                ('en:sonder', 'sonder', 'sonder', 'en', 0, 1704000000000);

            INSERT INTO LOOKUPS (id, word_key, book_key, usage, timestamp) VALUES
                ('l1', 'en:ephemeral', 'book-dune', 'The ephemeral beauty of dawn.', 1704099500000),
                ('l2', 'en:ephemeral', 'book-dune', 'The ephemeral beauty of dawn.', 1704099600000),
                ('l3', 'en:ephemeral', 'book-dune', 'Ephemeral sands shift in the wind.', 1704100000000),
                ('l4', 'en:running', 'book-hobbit', 'Bilbo was running down the lane.', 1704099200000);
            "#,
        )
        .unwrap();
    }

    #[test]
    fn parses_full_vocab_db_deduplicates_and_preserves_zero_lookup_words() {
        let db_path =
            std::env::temp_dir().join(format!("kt-vocab-test-full-{}.db", Uuid::new_v4()));
        let _guard = TempFileGuard(db_path.clone());
        create_sample_vocab_db(&db_path);

        let from_file = parse_vocab_db_file(&db_path).unwrap();
        let bytes = fs::read(&db_path).unwrap();
        let from_bytes = parse_vocab_db_bytes(&bytes).unwrap();
        assert_eq!(from_file, from_bytes);

        // 4 entries: 2 distinct lookups for ephemeral (duplicate l1/l2 collapsed to newer l2),
        // 1 lookup for running, and 1 word (sonder) with 0 lookups preserved.
        assert_eq!(from_file.len(), 4);

        assert_eq!(from_file[0].word, "ephemeral");
        assert_eq!(from_file[0].usage, "Ephemeral sands shift in the wind.");
        assert_eq!(from_file[0].timestamp_ms, 1_704_100_000_000);
        assert!(from_file[0].mastered);
        assert_eq!(from_file[0].book_title, "Dune (Book 1)");
        assert_eq!(from_file[0].authors, "Frank Herbert");

        assert_eq!(from_file[1].word, "ephemeral");
        assert_eq!(from_file[1].usage, "The ephemeral beauty of dawn.");
        // Kept the newer timestamp when deduplicating identical (word, usage)
        assert_eq!(from_file[1].timestamp_ms, 1_704_099_600_000);

        assert_eq!(from_file[2].word, "running");
        assert_eq!(from_file[2].stem, "run");
        assert!(!from_file[2].mastered);
        assert_eq!(from_file[2].book_title, "The Hobbit");

        assert_eq!(from_file[3].word, "sonder");
        assert_eq!(from_file[3].usage, "");
        assert_eq!(from_file[3].book_title, "");
        assert_eq!(from_file[3].timestamp_ms, 1_704_000_000_000);
    }

    #[test]
    fn handles_partial_schema_empty_tables_and_invalid_bytes() {
        // Minimal schema with only WORDS(word) and no LOOKUPS or BOOK_INFO
        let minimal_path =
            std::env::temp_dir().join(format!("kt-vocab-test-min-{}.db", Uuid::new_v4()));
        let _min_guard = TempFileGuard(minimal_path.clone());
        {
            let conn = Connection::open(&minimal_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE WORDS (word TEXT); INSERT INTO WORDS (word) VALUES ('vellichor');",
            )
            .unwrap();
        }
        let entries = parse_vocab_db_file(&minimal_path).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].word, "vellichor");
        assert_eq!(entries[0].usage, "");
        assert_eq!(entries[0].timestamp_ms, 0);
        assert!(!entries[0].mastered);

        // Valid SQLite database with no WORDS table
        let empty_path =
            std::env::temp_dir().join(format!("kt-vocab-test-empty-{}.db", Uuid::new_v4()));
        let _empty_guard = TempFileGuard(empty_path.clone());
        {
            let conn = Connection::open(&empty_path).unwrap();
            conn.execute_batch("CREATE TABLE OTHER (x INTEGER);")
                .unwrap();
        }
        assert!(parse_vocab_db_file(&empty_path).unwrap().is_empty());

        // Non-SQLite bytes must return an error
        assert!(parse_vocab_db_bytes(b"definitely not a sqlite database").is_err());
    }

    #[test]
    fn formats_iso_timestamps_safely() {
        assert_eq!(format_timestamp_iso(0), "");
        assert_eq!(format_timestamp_iso(-1_000), "");
        assert_eq!(format_timestamp_iso(i64::MAX), "");
        assert_eq!(
            format_timestamp_iso(1_704_099_600_000),
            "2024-01-01T09:00:00Z"
        );
    }

    #[test]
    fn exports_anki_tsv_csv_markdown_json_and_bundle() {
        let entries = vec![
            VocabEntry {
                id: "en:running".into(),
                word: "running".into(),
                stem: "run".into(),
                lang: "en".into(),
                usage: "He was running & shouting\t\"fast\"\nin <rain>.".into(),
                book_title: "Dune, Book 1".into(),
                authors: "Frank Herbert".into(),
                timestamp_ms: 1_704_099_600_000,
                mastered: true,
            },
            VocabEntry {
                id: "ja:無常".into(),
                word: "無常".into(),
                stem: "無常".into(),
                lang: "ja".into(),
                usage: "世の無常を感じる。".into(),
                book_title: String::new(),
                authors: String::new(),
                timestamp_ms: 0,
                mastered: false,
            },
        ];

        // Anki TSV
        let tsv = export_vocab_anki_tsv(&entries);
        let tsv_lines: Vec<&str> = tsv.lines().collect();
        assert_eq!(tsv_lines[0], "#separator:tab");
        assert_eq!(tsv_lines[1], "#html:true");
        assert_eq!(tsv_lines[2], "#tags column:3");
        assert_eq!(tsv_lines.len(), 5);
        for data_line in &tsv_lines[3..] {
            assert_eq!(data_line.matches('\t').count(), 2);
        }
        assert!(tsv_lines[3].starts_with("<b>running</b> <small>(run)</small>\t"));
        assert!(
            tsv_lines[3]
                .contains("<b>running</b> &amp; shouting &quot;fast&quot;<br>in &lt;rain&gt;.")
        );
        assert!(tsv_lines[3].contains("<br><small>Dune, Book 1 — Frank Herbert</small>"));
        assert!(tsv_lines[3].ends_with("\tkindle-vocab lang-en book-dune-book-1"));
        assert!(tsv_lines[4].contains("世の<b>無常</b>を感じる。"));
        assert!(tsv_lines[4].ends_with("\tkindle-vocab lang-ja"));

        // RFC 4180 CSV
        let csv = export_vocab_csv(&entries);
        assert!(csv.starts_with("word,stem,lang,usage,book_title,authors,date,mastered\n"));
        assert!(csv.contains("\"Dune, Book 1\""));
        assert!(csv.contains("\"\"fast\"\""));
        assert!(csv.contains("2024-01-01T09:00:00Z,true"));
        assert!(csv.contains("無常,無常,ja,世の無常を感じる。,,,,false"));

        // Markdown
        let md = export_vocab_markdown(&entries);
        assert!(md.contains("# Kindle Vocabulary"));
        assert!(md.contains("## Dune, Book 1"));
        assert!(md.contains("*by Frank Herbert*"));
        assert!(md.contains("stem: run"));
        assert!(md.contains("Mastered"));
        assert!(md.contains("## Unknown Book"));
        assert!(md.contains("- **無常** *(ja)*"));

        // JSON round-trip
        let json = export_vocab_json(&entries).unwrap();
        let parsed: Vec<VocabEntry> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, entries);

        // Bundle export
        let dir = std::env::temp_dir().join(format!("kt-vocab-bundle-{}", Uuid::new_v4()));
        let anki_path = export_vocab_bundle_to_dir(&entries, &dir).unwrap();
        assert_eq!(anki_path, dir.join("Kindle Vocabulary (Anki).tsv"));
        assert!(dir.join("Kindle Vocabulary (Anki).tsv").is_file());
        assert!(dir.join("Kindle Vocabulary.csv").is_file());
        assert!(dir.join("Kindle Vocabulary.md").is_file());
        assert!(dir.join("Kindle Vocabulary.json").is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn filters_vocab_indices_multi_token_case_insensitive() {
        let entries = vec![
            VocabEntry {
                id: "en:ephemeral".into(),
                word: "ephemeral".into(),
                stem: "ephemeral".into(),
                lang: "en".into(),
                usage: "The ephemeral beauty of dawn.".into(),
                book_title: "Dune".into(),
                authors: "Frank Herbert".into(),
                timestamp_ms: 1000,
                mastered: true,
            },
            VocabEntry {
                id: "en:running".into(),
                word: "running".into(),
                stem: "run".into(),
                lang: "en".into(),
                usage: "Bilbo was running down the lane.".into(),
                book_title: "The Hobbit".into(),
                authors: "J.R.R. Tolkien".into(),
                timestamp_ms: 900,
                mastered: false,
            },
            VocabEntry {
                id: "de:fernweh".into(),
                word: "Fernweh".into(),
                stem: "fernweh".into(),
                lang: "de".into(),
                usage: "Ein tiefes Fernweh packte ihn.".into(),
                book_title: "Der Prozess".into(),
                authors: "Franz Kafka".into(),
                timestamp_ms: 800,
                mastered: false,
            },
        ];

        assert_eq!(filter_vocab_indices(&entries, ""), vec![0, 1, 2]);
        assert_eq!(filter_vocab_indices(&entries, "   "), vec![0, 1, 2]);
        assert_eq!(filter_vocab_indices(&entries, "HERBERT dawn"), vec![0]);
        assert_eq!(filter_vocab_indices(&entries, "run tolkien"), vec![1]);
        assert_eq!(filter_vocab_indices(&entries, "de kafka"), vec![2]);
        assert_eq!(filter_vocab_indices(&entries, "en"), vec![0, 1]);
        assert!(filter_vocab_indices(&entries, "nonexistent").is_empty());
    }
}
