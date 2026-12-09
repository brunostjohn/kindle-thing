use super::{sqlite::SQLITE_PAGE_SIZE, wordwise::base64_encode_standard, wordwise_glossary, *};
use image::{Rgb, RgbImage};
use kt_media::images::encode_opaque_jpeg_rgb;

#[test]
fn sqlite3_builder_handles_multi_page_btree_and_user_version() {
    let mut rows = Vec::new();
    for i in 1..=350i64 {
        rows.push((
            i,
            vec![
                SqlVal::Int(i),
                SqlVal::Text(format!("Entity number {i} with descriptive text payload.")),
                SqlVal::Real(i as f64 * 0.5),
                SqlVal::Null,
            ],
        ));
    }
    let db = build_sqlite3_with_user_version(
        &[SqlTable {
            name: "items".into(),
            create_sql:
                "CREATE TABLE items(id INTEGER PRIMARY KEY, label TEXT, score REAL, note TEXT)"
                    .into(),
            rows,
        }],
        1,
    )
    .unwrap();
    assert_eq!(&db[0..16], b"SQLite format 3\0");
    assert_eq!(db.len() % SQLITE_PAGE_SIZE, 0);
    assert_eq!(u32::from_be_bytes(db[60..64].try_into().unwrap()), 1);
    assert!(db.len() / SQLITE_PAGE_SIZE >= 4);
}

#[test]
fn generates_cover_thumbnail_xray_wordwise_and_offline_klld_validated_with_rusqlite() {
    let img = RgbImage::from_pixel(800, 1200, Rgb([40, 80, 140]));
    let cov = encode_opaque_jpeg_rgb(&img, 85).unwrap();
    let runs = vec![
        PidTextRun {
            start_pid: 100,
            text: concat!(
                "In the storm, Kaladin Stormblessed felt a profound melancholy yet remained tenacious. ",
                "Later, Kaladin Stormblessed spoke with Dalinar Kholin about the ubiquitous threat. ",
                "Even Kaladin said Dalinar Kholin was magnanimous and sagacious. ",
                "Finally, Dalinar Kholin looked across Roshar in ephemeral silence."
            )
            .into(),
        },
    ];

    let bundle = generate_sidecar_bundle_from_pid_runs_with_progress(
        "Way_of_Kings",
        "B003P2WO5E",
        "CR!TEST1234567890123456789012345",
        "EBOK",
        Some(&cov),
        &runs,
        500,
        SidecarOptions::default(),
        |_, _| {},
    );
    assert_eq!(
        bundle.thumbnail_filename.as_deref(),
        Some("thumbnail_B003P2WO5E_EBOK_portrait.jpg")
    );
    let thumb_img = image::load_from_memory(bundle.thumbnail_jpeg.as_ref().unwrap()).unwrap();
    assert!(thumb_img.width() <= KINDLE_THUMB_W && thumb_img.height() <= KINDLE_THUMB_H);

    let xray = bundle.xray_bytes.as_ref().expect("xray sidecar generated");
    assert_eq!(
        bundle.xray_filename.as_deref(),
        Some("XRAY.entities.B003P2WO5E.asc")
    );
    assert_eq!(u32::from_be_bytes(xray[60..64].try_into().unwrap()), 1);

    let ww = bundle
        .wordwise_bytes
        .as_ref()
        .expect("wordwise sidecar generated");
    assert_eq!(
        bundle.wordwise_filename.as_deref(),
        Some("LanguageLayer.en.B003P2WO5E.kll")
    );

    let klld = build_wordwise_dictionary_klld("kll.en.en").expect("build klld");

    // Validate ALL THREE SQLite databases with real rusqlite queries matching Kindle 5.20.3!
    let dir = std::env::temp_dir().join(format!("kt-sidecar-verify-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let xray_p = dir.join("xray.asc");
    let ww_p = dir.join("ww.kll");
    let klld_p = dir.join("kll.en.en.klld");
    std::fs::write(&xray_p, xray).unwrap();
    std::fs::write(&ww_p, ww).unwrap();
    std::fs::write(&klld_p, &klld).unwrap();

    // 1. Verify X-Ray PRAGMA integrity_check, user_version == 1, preview_images == "", exact PIDs
    {
        let conn = rusqlite::Connection::open(&xray_p).unwrap();
        let ic: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ic, "ok");
        let uv: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(uv, 1);
        let (erl, preview_imgs): (i64, String) = conn
            .query_row(
                "SELECT erl, preview_images FROM book_metadata LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(erl, 500);
        assert!(preview_imgs.is_empty());
        let min_occ_start: i64 = conn
            .query_row("SELECT MIN(start) FROM occurrence", [], |r| r.get(0))
            .unwrap();
        assert!(
            min_occ_start >= 100,
            "occurrence PID must respect start_pid=100"
        );
        let str_people: String = conn
            .query_row(
                "SELECT text FROM string WHERE id=1 AND language='en'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(str_people, "People");
        let ex_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM excerpt", [], |r| r.get(0))
            .unwrap();
        assert!(ex_count >= 1);
    }

    // 2. Verify Word Wise .kll metadata keys & exact PIDs, and join every sense_id into .klld!
    {
        let ww_conn = rusqlite::Connection::open(&ww_p).unwrap();
        let ic: String = ww_conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ic, "ok");
        let dict_id: String = ww_conn
            .query_row(
                "SELECT value FROM metadata WHERE key='enDictionaryId'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dict_id, "kll.en.en");
        let mut stmt = ww_conn
            .prepare("SELECT start, end, difficulty, sense_id FROM glosses")
            .unwrap();
        let glosses: Vec<(i64, i64, i64, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(!glosses.is_empty());

        let klld_conn = rusqlite::Connection::open(&klld_p).unwrap();
        let ic_k: String = klld_conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ic_k, "ok");
        let enc_flag: String = klld_conn
            .query_row("SELECT value FROM metadata WHERE key='encoding'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(enc_flag, "1");
        for (start, end, diff, sense_id) in glosses {
            assert!(start >= 100 && end >= start);
            assert!((1..=5).contains(&diff));
            // Execute Kindle 5.20.3 SQLiteGlossDictionary exact JOIN query!
            let (lemma, short_def_b64, pos_lbl, src_lbl): (String, String, String, String) =
                klld_conn
                    .query_row(
                        "SELECT lemmas.lemma, s.short_def, pos_types.label, sources.label \
                         FROM (SELECT * FROM senses WHERE id = ?1) s \
                         INNER JOIN lemmas ON s.display_lemma_id = lemmas.id \
                         INNER JOIN pos_types ON s.pos_type = pos_types.id \
                         INNER JOIN sources ON s.source_id = sources.id",
                        [sense_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .unwrap();
            let expected_b64 = base64_encode_standard(
                wordwise_glossary::entry_at((sense_id - 1) as usize)
                    .1
                    .as_bytes(),
            );
            assert_eq!(short_def_b64, expected_b64);
            assert_eq!(short_def_b64.len() % 4, 0);
            assert!(!lemma.is_empty() && !pos_lbl.is_empty());
            assert_eq!(src_lbl, "Kindle Thing");
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sqlite3_handles_multibyte_utf8_truncation_and_large_multilevel_btree() {
    let huge_utf8 = "漢字📚✨".repeat(500);
    assert!(huge_utf8.len() > 2800);

    let mut rows = Vec::with_capacity(1200);
    for i in 1..=1200i64 {
        let text = if i == 1 {
            huge_utf8.clone()
        } else {
            format!("Row {i}: Kaladin Stormblessed & Dalinar Kholin entry payload")
        };
        rows.push((
            i,
            vec![
                SqlVal::Int(i),
                SqlVal::Text(text),
                SqlVal::Blob(vec![1, 2, 3, 4]),
            ],
        ));
    }
    let db = build_sqlite3(&[
        SqlTable {
            name: "big_table".into(),
            create_sql: "CREATE TABLE big_table(id INTEGER PRIMARY KEY, body TEXT, raw BLOB)"
                .into(),
            rows,
        },
        SqlTable {
            name: "empty_table".into(),
            create_sql: "CREATE TABLE empty_table(id INTEGER PRIMARY KEY)".into(),
            rows: Vec::new(),
        },
    ])
    .unwrap();
    assert_eq!(&db[0..16], b"SQLite format 3\0");
    assert_eq!(db.len() % SQLITE_PAGE_SIZE, 0);
    let page_count = u32::from_be_bytes(db[28..32].try_into().unwrap()) as usize;
    assert_eq!(page_count, db.len() / SQLITE_PAGE_SIZE);
    assert!(page_count >= 15);
}
