use super::{
    PidTextRun,
    sqlite::{SqlTable, SqlVal, build_sqlite3_with_user_version},
    wordwise_glossary,
    xray::chapters_to_pid_runs,
};
use anyhow::Result;
use std::{
    collections::{BTreeMap, HashMap},
    sync::OnceLock,
};

fn wordwise_dict_map() -> &'static HashMap<&'static str, (i64, &'static str, i64)> {
    static MAP: OnceLock<HashMap<&'static str, (i64, &'static str, i64)>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut m = HashMap::with_capacity(wordwise_glossary::total_len());
        for (idx, &(word, gloss, _pos, diff)) in wordwise_glossary::iter_all().enumerate() {
            m.insert(word, ((idx + 1) as i64, gloss, diff));
        }
        m
    })
}

fn lookup_wordwise_stem(
    lower: &str,
    dict_map: &HashMap<&'static str, (i64, &'static str, i64)>,
) -> Option<(i64, &'static str, i64)> {
    if let Some(&hit) = dict_map.get(lower) {
        return Some(hit);
    }
    let candidates: [Option<&str>; 6] = [
        lower.strip_suffix("es"),
        lower.strip_suffix('s'),
        lower.strip_suffix("ed"),
        lower.strip_suffix('d'),
        lower.strip_suffix("ing"),
        lower.strip_suffix("ly"),
    ];
    for cand in candidates.into_iter().flatten() {
        if cand.len() >= 4
            && let Some(&hit) = dict_map.get(cand)
        {
            return Some(hit);
        }
    }
    // Handle silent-e verb/adj inflections (e.g. "abating" -> "abate", "placating" -> "placate")
    if let Some(stem) = lower.strip_suffix("ing")
        && stem.len() >= 3
        && stem.len() < 28
    {
        let mut buf = [0u8; 32];
        buf[..stem.len()].copy_from_slice(stem.as_bytes());
        buf[stem.len()] = b'e';
        if let Ok(with_e) = std::str::from_utf8(&buf[..=stem.len()])
            && let Some(&hit) = dict_map.get(with_e)
        {
            return Some(hit);
        }
    }
    if let Some(stem) = lower.strip_suffix("ies")
        && stem.len() >= 3
        && stem.len() < 28
    {
        let mut buf = [0u8; 32];
        buf[..stem.len()].copy_from_slice(stem.as_bytes());
        buf[stem.len()] = b'y';
        if let Ok(with_y) = std::str::from_utf8(&buf[..=stem.len()])
            && let Some(&hit) = dict_map.get(with_y)
        {
            return Some(hit);
        }
    }
    None
}

/// Build a genuine Kindle Word Wise SQLite 3 database (`LanguageLayer.en.<ASIN>.kll`) when
/// matching vocabulary terms appear in the book's text.
pub fn build_wordwise_sidecar(
    asin: &str,
    chapters: &[(String, String)],
) -> Result<Option<Vec<u8>>> {
    let runs = chapters_to_pid_runs(chapters);
    build_wordwise_sidecar_from_pid_runs(asin, asin, &runs, 5, None)
}

/// Build a Kindle 5.x–5.20.x spec-exact Word Wise SQLite 3 sidecar (`LanguageLayer.en.<ASIN>.kll`)
/// using exact KFX PIDs from `PidTextRun`s and the full `SQLiteGlossSidecar` metadata schema.
pub fn build_wordwise_sidecar_from_pid_runs(
    asin: &str,
    acr: &str,
    runs: &[PidTextRun],
    max_difficulty: u8,
    progress: Option<&kt_core::progress::ParallelProgress>,
) -> Result<Option<Vec<u8>>> {
    let dict_map = wordwise_dict_map();
    let max_diff = i64::from(max_difficulty.clamp(1, 5));

    let mut gloss_rows: Vec<(i64, Vec<SqlVal>)> = Vec::new();
    let mut used_defs: BTreeMap<i64, (&str, &str)> = BTreeMap::new();
    let mut row_id = 1i64;
    let mut lower_buf = [0u8; 32];

    for run in runs {
        let text = run.text.as_str();
        let bytes = text.as_bytes();
        let mut i = 0usize;
        let mut char_idx = 0i64;

        while i < bytes.len() {
            // Advance past non-ASCII-alphabetic characters while tracking exact Unicode scalar offset
            while i < bytes.len() {
                let b = bytes[i];
                if b < 0x80 {
                    if b.is_ascii_alphabetic() {
                        break;
                    }
                    i += 1;
                    char_idx += 1;
                } else {
                    let ch = text[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                    char_idx += 1;
                }
            }
            let start_byte = i;
            let start_char = char_idx;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
                char_idx += 1;
            }
            let wlen = i.saturating_sub(start_byte);
            if (4..=lower_buf.len()).contains(&wlen) {
                for (dst, &src) in lower_buf[..wlen].iter_mut().zip(&bytes[start_byte..i]) {
                    *dst = src.to_ascii_lowercase();
                }
                let lower = std::str::from_utf8(&lower_buf[..wlen]).unwrap();
                if let Some((sense_id, gloss, diff)) = lookup_wordwise_stem(lower, dict_map)
                    && diff <= max_diff
                {
                    used_defs.insert(
                        sense_id,
                        (
                            wordwise_glossary::entry_at((sense_id - 1) as usize).0,
                            gloss,
                        ),
                    );
                    gloss_rows.push((
                        row_id,
                        vec![
                            SqlVal::Int(run.start_pid + start_char),
                            // Kindle's Word Wise `glosses.end` is INCLUSIVE (last character PID of the word).
                            SqlVal::Int(run.start_pid + char_idx - 1),
                            SqlVal::Int(diff),
                            SqlVal::Int(sense_id),
                            SqlVal::Int(0),
                        ],
                    ));
                    row_id += 1;
                }
            }
        }
        if let Some(p) = progress {
            p.inc();
        }
    }

    if gloss_rows.is_empty() {
        return Ok(None);
    }

    let def_rows: Vec<(i64, Vec<SqlVal>)> = used_defs
        .into_iter()
        .map(|(id, (word, gloss))| {
            (
                id,
                vec![
                    SqlVal::Int(id),
                    SqlVal::Text(word.to_owned()),
                    SqlVal::Text(gloss.to_owned()),
                ],
            )
        })
        .collect();

    let eff_acr = if acr.trim().is_empty() { asin } else { acr };

    let tables = vec![
        SqlTable {
            name: "metadata".into(),
            create_sql: "CREATE TABLE metadata(key TEXT, value TEXT)".into(),
            rows: vec![
                (1, vec![SqlVal::Text("acr".into()), SqlVal::Text(eff_acr.to_owned())]),
                (2, vec![SqlVal::Text("asin".into()), SqlVal::Text(asin.to_owned())]),
                (3, vec![SqlVal::Text("bookRevision".into()), SqlVal::Text("1".into())]),
                (4, vec![SqlVal::Text("format".into()), SqlVal::Text("1.0".into())]),
                (5, vec![SqlVal::Text("sidecarRevision".into()), SqlVal::Text("1".into())]),
                (6, vec![SqlVal::Text("sourceLanguage".into()), SqlVal::Text("en".into())]),
                (7, vec![SqlVal::Text("targetLanguages".into()), SqlVal::Text("en".into())]),
                (8, vec![SqlVal::Text("enDictionaryId".into()), SqlVal::Text("kll.en.en".into())]),
                (9, vec![SqlVal::Text("enDictionaryVersion".into()), SqlVal::Text("1".into())]),
                (10, vec![SqlVal::Text("enDictionaryRevision".into()), SqlVal::Text("1".into())]),
            ],
        },
        SqlTable {
            name: "glosses".into(),
            create_sql: "CREATE TABLE glosses(start INTEGER, end INTEGER, difficulty INTEGER, sense_id INTEGER, low_confidence BOOLEAN)".into(),
            rows: gloss_rows,
        },
        SqlTable {
            name: "definitions".into(),
            create_sql: "CREATE TABLE definitions(id INTEGER PRIMARY KEY, word TEXT, short_def TEXT)".into(),
            rows: def_rows,
        },
    ];

    Ok(Some(build_sqlite3_with_user_version(&tables, 0)?))
}

/// Build an offline Kindle Word Wise companion dictionary (`kll.en.en.klld` or `cn-kll.en.en.klld`)
/// matching Kindle 5.20.3's `SQLiteGlossDictionary` exact schema (`metadata`, `lemmas`, `pos_types`,
/// `sources`, `senses`) so Word Wise hints resolve completely offline with zero Amazon downloads.
pub(super) fn base64_encode_standard(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let triple = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub fn build_wordwise_dictionary_klld(dict_id: &str) -> Result<Vec<u8>> {
    let mut lemma_rows = Vec::with_capacity(wordwise_glossary::total_len());
    let mut sense_rows = Vec::with_capacity(wordwise_glossary::total_len());

    for (idx, &(word, short_def, pos_type, _diff)) in wordwise_glossary::iter_all().enumerate() {
        let id = (idx + 1) as i64;
        // Kindle's SQLiteGlossDictionary (Java with metadata encoding="1") and Kindle 5.20+
        // C++ WordWisePlugin unconditionally Base64-decode short_def / full_def / example_sentence.
        let encoded_def = base64_encode_standard(short_def.as_bytes());
        lemma_rows.push((id, vec![SqlVal::Int(id), SqlVal::Text(word.to_owned())]));
        sense_rows.push((
            id,
            vec![
                SqlVal::Int(id),                   // id
                SqlVal::Int(id),                   // term_id
                SqlVal::Int(id),                   // term_lemma_id
                SqlVal::Int(id),                   // display_lemma_id
                SqlVal::Int(pos_type),             // pos_type
                SqlVal::Int(1),                    // source_id
                SqlVal::Int(id),                   // synset_id
                SqlVal::Int(1),                    // sense_number
                SqlVal::Int(100),                  // corpus_count
                SqlVal::Text(encoded_def.clone()), // short_def (Base64 UTF-8)
                SqlVal::Text(encoded_def),         // full_def (Base64 UTF-8)
                SqlVal::Text(String::new()),       // example_sentence (empty == valid Base64)
            ],
        ));
    }

    let tables = vec![
        SqlTable {
            name: "metadata".into(),
            create_sql: "CREATE TABLE metadata(key TEXT, value TEXT)".into(),
            rows: vec![
                (1, vec![SqlVal::Text("id".into()), SqlVal::Text(dict_id.to_owned())]),
                (2, vec![SqlVal::Text("version".into()), SqlVal::Text("1".into())]),
                (3, vec![SqlVal::Text("revision".into()), SqlVal::Text("1".into())]),
                (4, vec![SqlVal::Text("definitionLanguage".into()), SqlVal::Text("en".into())]),
                (5, vec![SqlVal::Text("lemmaLanguage".into()), SqlVal::Text("en".into())]),
                (6, vec![SqlVal::Text("encoding".into()), SqlVal::Text("1".into())]),
            ],
        },
        SqlTable {
            name: "lemmas".into(),
            create_sql: "CREATE TABLE lemmas(id INTEGER PRIMARY KEY, lemma TEXT)".into(),
            rows: lemma_rows,
        },
        SqlTable {
            name: "pos_types".into(),
            create_sql: "CREATE TABLE pos_types(id INTEGER PRIMARY KEY, label TEXT)".into(),
            rows: vec![
                (1, vec![SqlVal::Int(1), SqlVal::Text("noun".into())]),
                (2, vec![SqlVal::Int(2), SqlVal::Text("verb".into())]),
                (3, vec![SqlVal::Int(3), SqlVal::Text("adjective".into())]),
                (4, vec![SqlVal::Int(4), SqlVal::Text("adverb".into())]),
            ],
        },
        SqlTable {
            name: "sources".into(),
            create_sql: "CREATE TABLE sources(id INTEGER PRIMARY KEY, label TEXT)".into(),
            rows: vec![(1, vec![SqlVal::Int(1), SqlVal::Text("Kindle Thing".into())])],
        },
        SqlTable {
            name: "senses".into(),
            create_sql: "CREATE TABLE senses(id INTEGER PRIMARY KEY, term_id INTEGER, term_lemma_id INTEGER, display_lemma_id INTEGER, pos_type INTEGER, source_id INTEGER, synset_id INTEGER, sense_number INTEGER, corpus_count INTEGER, short_def TEXT, full_def TEXT, example_sentence TEXT)".into(),
            rows: sense_rows,
        },
    ];

    build_sqlite3_with_user_version(&tables, 0)
}
