//! Kindle Vocabulary Builder (`vocab.db`) SQLite3 reader, filter, and exporters.

mod export;
#[cfg(test)]
mod tests;

pub use export::{
    export_vocab_anki_tsv, export_vocab_bundle_to_dir, export_vocab_csv, export_vocab_json,
    export_vocab_markdown,
};

use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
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

pub(super) struct TempFileGuard(pub(super) PathBuf);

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
