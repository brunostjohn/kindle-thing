use super::{
    sqlite::{SqlTable, SqlVal, build_sqlite3_with_user_version},
    xray::XRayEntityInput,
};
use anyhow::Result;

/// Build a genuine Kindle 5.x–5.20.x X-Ray SQLite 3 database (`XRAY.entities.<ASIN>.asc`).
///
/// Sets `PRAGMA user_version = 1` (mandatory for Kindle's `SidecarDatabaseAdapter`), emits all
/// required `book_metadata`, `entity`, `entity_description`, `occurrence` (sorted by `start ASC`),
/// `excerpt`, `entity_excerpt`, `type`, `source`, and `string` tables with `preview_images = ""`.
pub fn build_xray_sidecar(_asin: &str, erl: i64, entities: &[XRayEntityInput]) -> Result<Vec<u8>> {
    let num_people = entities.iter().filter(|e| e.kind == 1).count() as i64;
    let num_terms = entities.iter().filter(|e| e.kind != 1).count() as i64;
    let top_people: String = entities
        .iter()
        .filter(|e| e.kind == 1)
        .take(10)
        .map(|e| e.id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let top_terms: String = entities
        .iter()
        .filter(|e| e.kind != 1)
        .take(10)
        .map(|e| e.id.to_string())
        .collect::<Vec<_>>()
        .join(",");

    let mut entity_rows = Vec::with_capacity(entities.len());
    let mut desc_rows = Vec::with_capacity(entities.len());
    let mut raw_occs: Vec<(i64, i64, i64)> = Vec::new();
    let mut excerpt_rows: Vec<(i64, Vec<SqlVal>)> = Vec::new();
    let mut entity_excerpt_rows: Vec<(i64, Vec<SqlVal>)> = Vec::new();
    let mut next_excerpt_id = 1i64;
    let mut next_ee_rowid = 1i64;

    for e in entities {
        entity_rows.push((
            e.id,
            vec![
                SqlVal::Int(e.id),
                SqlVal::Text(e.label.clone()),
                SqlVal::Null,
                SqlVal::Int(e.kind),
                SqlVal::Int(e.occurrences.len() as i64),
                SqlVal::Int(1),
            ],
        ));
        desc_rows.push((
            e.id,
            vec![
                SqlVal::Text(e.description.clone()),
                SqlVal::Text(e.label.clone()),
                SqlVal::Int(1),
                SqlVal::Int(e.id),
            ],
        ));
        for &(start, len) in e.occurrences.iter().take(60) {
            raw_occs.push((start.max(0), len.max(1), e.id));
        }
        if excerpt_rows.len() < 40
            && let Some((ex_start, ex_len)) = e.first_excerpt
        {
            let ex_id = next_excerpt_id;
            next_excerpt_id += 1;
            excerpt_rows.push((
                ex_id,
                vec![
                    SqlVal::Int(ex_id),
                    SqlVal::Int(ex_start.max(0)),
                    SqlVal::Int(ex_len.max(1)),
                    SqlVal::Text(String::new()),
                    SqlVal::Text(e.id.to_string()),
                    SqlVal::Int(0),
                ],
            ));
            entity_excerpt_rows.push((next_ee_rowid, vec![SqlVal::Int(e.id), SqlVal::Int(ex_id)]));
            next_ee_rowid += 1;
        }
    }

    // Kindle X-Ray range queries expect occurrences ordered by `start ASC`.
    raw_occs.sort_unstable_by_key(|&(start, _, eid)| (start, eid));
    let occ_rows: Vec<(i64, Vec<SqlVal>)> = raw_occs
        .into_iter()
        .enumerate()
        .map(|(i, (start, len, eid))| {
            (
                (i + 1) as i64,
                vec![SqlVal::Int(eid), SqlVal::Int(start), SqlVal::Int(len)],
            )
        })
        .collect();

    let has_excerpts = i64::from(!excerpt_rows.is_empty());

    let tables = vec![
        SqlTable {
            name: "book_metadata".into(),
            create_sql: "CREATE TABLE book_metadata(srl INTEGER, erl INTEGER, has_images TINYINT, has_excerpts TINYINT, show_spoilers_default TINYINT, num_people INTEGER, num_terms INTEGER, num_images INTEGER, preview_images TEXT)".into(),
            rows: vec![(
                1,
                vec![
                    SqlVal::Int(0),
                    SqlVal::Int(erl.max(1)),
                    SqlVal::Int(0),
                    SqlVal::Int(has_excerpts),
                    SqlVal::Int(0),
                    SqlVal::Int(num_people),
                    SqlVal::Int(num_terms),
                    SqlVal::Int(0),
                    SqlVal::Text(String::new()),
                ],
            )],
        },
        SqlTable {
            name: "entity".into(),
            create_sql: "CREATE TABLE entity(id INTEGER PRIMARY KEY, label TEXT, loc_label INTEGER, type INTEGER, count INTEGER, has_info_card TINYINT)".into(),
            rows: entity_rows,
        },
        SqlTable {
            name: "entity_description".into(),
            create_sql: "CREATE TABLE entity_description(text TEXT, source_wildcard TEXT, source INTEGER, entity INTEGER)".into(),
            rows: desc_rows,
        },
        SqlTable {
            name: "occurrence".into(),
            create_sql: "CREATE TABLE occurrence(entity INTEGER, start INTEGER, length INTEGER)".into(),
            rows: occ_rows,
        },
        SqlTable {
            name: "excerpt".into(),
            create_sql: "CREATE TABLE excerpt(id INTEGER PRIMARY KEY, start INTEGER, length INTEGER, image TEXT, related_entities TEXT, goto INTEGER)".into(),
            rows: excerpt_rows,
        },
        SqlTable {
            name: "entity_excerpt".into(),
            create_sql: "CREATE TABLE entity_excerpt(entity INTEGER, excerpt INTEGER)".into(),
            rows: entity_excerpt_rows,
        },
        SqlTable {
            name: "type".into(),
            create_sql: "CREATE TABLE type(id INTEGER PRIMARY KEY, label INTEGER, singular_label INTEGER, icon INTEGER, top_mentioned_entities TEXT)".into(),
            rows: vec![
                (1, vec![SqlVal::Int(1), SqlVal::Int(1), SqlVal::Int(2), SqlVal::Int(1), SqlVal::Text(top_people)]),
                (2, vec![SqlVal::Int(2), SqlVal::Int(3), SqlVal::Int(4), SqlVal::Int(2), SqlVal::Text(top_terms)]),
            ],
        },
        SqlTable {
            name: "source".into(),
            create_sql: "CREATE TABLE source(id INTEGER PRIMARY KEY, label INTEGER, url TEXT, license_label INTEGER, license_url TEXT)".into(),
            rows: vec![(
                1,
                vec![
                    SqlVal::Int(1),
                    SqlVal::Int(5),
                    SqlVal::Text(String::new()),
                    SqlVal::Null,
                    SqlVal::Null,
                ],
            )],
        },
        SqlTable {
            name: "string".into(),
            create_sql: "CREATE TABLE string(id INTEGER, language TEXT, text TEXT)".into(),
            rows: vec![
                (1, vec![SqlVal::Int(1), SqlVal::Text("en".into()), SqlVal::Text("People".into())]),
                (2, vec![SqlVal::Int(2), SqlVal::Text("en".into()), SqlVal::Text("Person".into())]),
                (3, vec![SqlVal::Int(3), SqlVal::Text("en".into()), SqlVal::Text("Terms".into())]),
                (4, vec![SqlVal::Int(4), SqlVal::Text("en".into()), SqlVal::Text("Term".into())]),
                (5, vec![SqlVal::Int(5), SqlVal::Text("en".into()), SqlVal::Text("Kindle Thing".into())]),
            ],
        },
    ];

    build_sqlite3_with_user_version(&tables, 1)
}
