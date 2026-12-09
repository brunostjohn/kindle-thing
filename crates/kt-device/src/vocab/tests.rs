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
    let db_path = std::env::temp_dir().join(format!("kt-vocab-test-full-{}.db", Uuid::new_v4()));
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
        tsv_lines[3].contains("<b>running</b> &amp; shouting &quot;fast&quot;<br>in &lt;rain&gt;.")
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
