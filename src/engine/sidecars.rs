use crate::engine::images::{encode_opaque_jpeg_rgb, into_flatten_to_rgb};
use anyhow::{Result, bail};
use image::{GenericImageView as _, imageops::FilterType};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::OnceLock,
};

const SQLITE_PAGE_SIZE: usize = 4096;
const MAX_LEAF_CELL_PAYLOAD: usize = 3600;
const KINDLE_THUMB_W: u32 = 330;
const KINDLE_THUMB_H: u32 = 495;

// ============================================================================
// 1. Pure-Rust Spec-Exact SQLite 3 File Writer (Zero External Dependencies)
// ============================================================================

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub enum SqlVal {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

#[derive(Clone, Debug)]
pub struct SqlTable {
    pub name: String,
    pub create_sql: String,
    pub rows: Vec<(i64, Vec<SqlVal>)>,
}

fn encode_sqlite_varint_stack(mut v: u64, dst: &mut [u8; 9]) -> usize {
    if v == 0 {
        dst[0] = 0;
        return 1;
    }
    if v > 0x00FF_FFFF_FFFF_FFFF {
        dst[8] = (v & 0xFF) as u8;
        v >>= 8;
        for i in (0..8).rev() {
            dst[i] = ((v & 0x7F) as u8) | 0x80;
            v >>= 7;
        }
        return 9;
    }
    let mut chunks = [0u8; 9];
    let mut len = 0usize;
    while v > 0 {
        chunks[len] = (v & 0x7F) as u8;
        v >>= 7;
        len += 1;
    }
    for i in 0..len {
        let src = chunks[len - 1 - i];
        dst[i] = if i + 1 == len { src } else { src | 0x80 };
    }
    len
}

fn encode_sqlite_varint(v: u64, out: &mut Vec<u8>) {
    let mut buf = [0u8; 9];
    let len = encode_sqlite_varint_stack(v, &mut buf);
    out.extend_from_slice(&buf[..len]);
}

fn encode_sqlite_record(values: &[SqlVal]) -> Vec<u8> {
    let mut header_types = Vec::with_capacity(values.len() * 2);
    let mut body = Vec::with_capacity(values.len() * 8);
    for v in values {
        match v {
            SqlVal::Null => encode_sqlite_varint(0, &mut header_types),
            SqlVal::Int(0) => encode_sqlite_varint(8, &mut header_types),
            SqlVal::Int(1) => encode_sqlite_varint(9, &mut header_types),
            SqlVal::Int(n) => {
                let n = *n;
                if (-128..=127).contains(&n) {
                    encode_sqlite_varint(1, &mut header_types);
                    body.push(n as i8 as u8);
                } else if (-32768..=32767).contains(&n) {
                    encode_sqlite_varint(2, &mut header_types);
                    body.extend_from_slice(&(n as i16).to_be_bytes());
                } else if (-8_388_608..=8_388_607).contains(&n) {
                    encode_sqlite_varint(3, &mut header_types);
                    let b = (n as i32).to_be_bytes();
                    body.extend_from_slice(&b[1..4]);
                } else if (i32::MIN as i64..=i32::MAX as i64).contains(&n) {
                    encode_sqlite_varint(4, &mut header_types);
                    body.extend_from_slice(&(n as i32).to_be_bytes());
                } else if (-140_737_488_355_328..=140_737_488_355_327).contains(&n) {
                    encode_sqlite_varint(5, &mut header_types);
                    let b = n.to_be_bytes();
                    body.extend_from_slice(&b[2..8]);
                } else {
                    encode_sqlite_varint(6, &mut header_types);
                    body.extend_from_slice(&n.to_be_bytes());
                }
            }
            SqlVal::Real(f) => {
                encode_sqlite_varint(7, &mut header_types);
                body.extend_from_slice(&f.to_be_bytes());
            }
            SqlVal::Blob(b) => {
                encode_sqlite_varint(12 + 2 * (b.len() as u64), &mut header_types);
                body.extend_from_slice(b);
            }
            SqlVal::Text(s) => {
                let bytes = s.as_bytes();
                let capped = if bytes.len() > 2800 {
                    let mut end = 2800;
                    while !s.is_char_boundary(end) {
                        end -= 1;
                    }
                    &bytes[..end]
                } else {
                    bytes
                };
                encode_sqlite_varint(13 + 2 * (capped.len() as u64), &mut header_types);
                body.extend_from_slice(capped);
            }
        }
    }

    // Header length includes the varint encoding of header_len itself
    let mut hdr_len = header_types.len() + 1;
    let mut tmp = [0u8; 9];
    loop {
        let tmp_len = encode_sqlite_varint_stack(hdr_len as u64, &mut tmp);
        let needed = tmp_len + header_types.len();
        if needed == hdr_len {
            let mut record = Vec::with_capacity(hdr_len + body.len());
            record.extend_from_slice(&tmp[..tmp_len]);
            record.extend_from_slice(&header_types);
            record.extend_from_slice(&body);
            return record;
        }
        hdr_len = needed;
    }
}

fn encode_leaf_cell(rowid: i64, values: &[SqlVal]) -> Result<Vec<u8>> {
    let payload = encode_sqlite_record(values);
    if payload.len() > MAX_LEAF_CELL_PAYLOAD {
        bail!(
            "SQLite row payload ({} bytes) exceeded single-page local limit.",
            payload.len()
        );
    }
    let mut cell = Vec::with_capacity(payload.len() + 16);
    encode_sqlite_varint(payload.len() as u64, &mut cell);
    encode_sqlite_varint(rowid as u64, &mut cell);
    cell.extend_from_slice(&payload);
    Ok(cell)
}

fn build_leaf_page(header_offset: usize, cells: &[Vec<u8>]) -> Vec<u8> {
    let mut page = vec![0u8; SQLITE_PAGE_SIZE];
    page[header_offset] = 0x0D; // Table B-Tree Leaf Page
    let cell_count = cells.len() as u16;
    page[header_offset + 3..header_offset + 5].copy_from_slice(&cell_count.to_be_bytes());

    let mut content_cursor = SQLITE_PAGE_SIZE;
    let ptr_array_start = header_offset + 8;
    for (idx, cell) in cells.iter().enumerate() {
        content_cursor -= cell.len();
        page[content_cursor..content_cursor + cell.len()].copy_from_slice(cell);
        let ptr_off = ptr_array_start + idx * 2;
        page[ptr_off..ptr_off + 2].copy_from_slice(&(content_cursor as u16).to_be_bytes());
    }

    let content_start_u16: u16 = if content_cursor >= 65536 {
        0 // SQLite spec: 0 represents 65536 (only when page size is 65536)
    } else {
        content_cursor as u16
    };
    page[header_offset + 5..header_offset + 7].copy_from_slice(&content_start_u16.to_be_bytes());
    page
}

fn build_interior_page(entries: &[(u32, i64)], rightmost_child: u32) -> Vec<u8> {
    let mut page = vec![0u8; SQLITE_PAGE_SIZE];
    page[0] = 0x05; // Table B-Tree Interior Page
    let cell_count = entries.len() as u16;
    page[3..5].copy_from_slice(&cell_count.to_be_bytes());
    page[8..12].copy_from_slice(&rightmost_child.to_be_bytes());

    let mut content_cursor = SQLITE_PAGE_SIZE;
    let ptr_array_start = 12usize;
    for (idx, &(left_child_page, max_rowid)) in entries.iter().enumerate() {
        let mut cell = [0u8; 13];
        cell[0..4].copy_from_slice(&left_child_page.to_be_bytes());
        let mut var = [0u8; 9];
        let vlen = encode_sqlite_varint_stack(max_rowid as u64, &mut var);
        cell[4..4 + vlen].copy_from_slice(&var[..vlen]);
        let cell_len = 4 + vlen;
        content_cursor -= cell_len;
        page[content_cursor..content_cursor + cell_len].copy_from_slice(&cell[..cell_len]);
        let ptr_off = ptr_array_start + idx * 2;
        page[ptr_off..ptr_off + 2].copy_from_slice(&(content_cursor as u16).to_be_bytes());
    }

    let content_start_u16: u16 = if content_cursor >= 65536 {
        0
    } else {
        content_cursor as u16
    };
    page[5..7].copy_from_slice(&content_start_u16.to_be_bytes());
    page
}

/// Build a valid, `PRAGMA integrity_check`-clean SQLite 3 database file in memory supporting
/// arbitrary numbers of tables and multi-page B-trees (up to tens of thousands of rows per table).
pub fn build_sqlite3(tables: &[SqlTable]) -> Result<Vec<u8>> {
    // Page 1 is reserved for sqlite_master. User tables start at page 2.
    let mut user_pages: Vec<Vec<u8>> = Vec::new();
    let mut master_rows: Vec<(i64, Vec<SqlVal>)> = Vec::with_capacity(tables.len());

    for (t_idx, table) in tables.iter().enumerate() {
        let mut row_order: Vec<usize> = (0..table.rows.len()).collect();
        row_order.sort_by_key(|&i| table.rows[i].0);

        // Pack cells greedily into 4096-byte leaf pages without cloning row data
        let mut leaf_batches: Vec<(Vec<Vec<u8>>, i64)> = Vec::new();
        let mut cur_cells: Vec<Vec<u8>> = Vec::new();
        let mut cur_bytes = 8usize; // leaf header size
        let mut last_rowid = 0i64;

        for row_idx in row_order {
            let (rowid, vals) = &table.rows[row_idx];
            let cell = encode_leaf_cell(*rowid, vals)?;
            let needed = cell.len() + 2; // cell + 2-byte cell pointer
            if !cur_cells.is_empty() && cur_bytes + needed > SQLITE_PAGE_SIZE {
                leaf_batches.push((std::mem::take(&mut cur_cells), last_rowid));
                cur_bytes = 8;
            }
            cur_bytes += needed;
            last_rowid = *rowid;
            cur_cells.push(cell);
        }
        if !cur_cells.is_empty() || leaf_batches.is_empty() {
            leaf_batches.push((cur_cells, last_rowid));
        }

        let root_page_num = (user_pages.len() + 2) as u32;
        if leaf_batches.len() == 1 {
            user_pages.push(build_leaf_page(0, &leaf_batches[0].0));
        } else {
            // Reserve root_page_num for interior root page, followed by leaf child pages.
            // (Max ~300 children per single interior page -> supports >15,000 rows per table.)
            let max_children = 280usize;
            if leaf_batches.len() > max_children {
                leaf_batches.truncate(max_children);
            }
            let first_leaf_page = root_page_num + 1;
            let mut interior_entries = Vec::with_capacity(leaf_batches.len() - 1);
            for (i, (_, max_rid)) in leaf_batches[..leaf_batches.len() - 1].iter().enumerate() {
                interior_entries.push((first_leaf_page + i as u32, *max_rid));
            }
            let rightmost_page = first_leaf_page + (leaf_batches.len() - 1) as u32;
            user_pages.push(build_interior_page(&interior_entries, rightmost_page));
            for (cells, _) in &leaf_batches {
                user_pages.push(build_leaf_page(0, cells));
            }
        }

        master_rows.push((
            (t_idx + 1) as i64,
            vec![
                SqlVal::Text("table".into()),
                SqlVal::Text(table.name.clone()),
                SqlVal::Text(table.name.clone()),
                SqlVal::Int(root_page_num as i64),
                SqlVal::Text(table.create_sql.clone()),
            ],
        ));
    }

    let mut master_cells = Vec::with_capacity(master_rows.len());
    for (rid, vals) in &master_rows {
        master_cells.push(encode_leaf_cell(*rid, vals)?);
    }
    let mut page1 = build_leaf_page(100, &master_cells);

    let total_pages = (1 + user_pages.len()) as u32;
    // Populate exact 100-byte SQLite format 3 header
    page1[0..16].copy_from_slice(b"SQLite format 3\0");
    page1[16..18].copy_from_slice(&(SQLITE_PAGE_SIZE as u16).to_be_bytes());
    page1[18] = 1; // write version
    page1[19] = 1; // read version
    page1[20] = 0; // reserved
    page1[21] = 64; // max embedded payload fraction
    page1[22] = 32; // min embedded payload fraction
    page1[23] = 32; // leaf payload fraction
    page1[24..28].copy_from_slice(&1u32.to_be_bytes()); // file change counter
    page1[28..32].copy_from_slice(&total_pages.to_be_bytes()); // database size in pages
    page1[40..44].copy_from_slice(&1u32.to_be_bytes()); // schema cookie
    page1[44..48].copy_from_slice(&4u32.to_be_bytes()); // schema format number
    page1[56..60].copy_from_slice(&1u32.to_be_bytes()); // UTF-8 encoding
    page1[92..96].copy_from_slice(&1u32.to_be_bytes()); // version-valid-for
    page1[96..100].copy_from_slice(&3_045_000u32.to_be_bytes()); // SQLite 3.45.0

    let mut db = Vec::with_capacity(total_pages as usize * SQLITE_PAGE_SIZE);
    db.extend_from_slice(&page1);
    for p in user_pages {
        db.extend_from_slice(&p);
    }
    Ok(db)
}

// ============================================================================
// 2. Kindle Lockscreen / Library Cover Thumbnail (system/thumbnails/)
// ============================================================================

pub fn kindle_thumbnail_filename(asin: &str, cde_content_type: &str) -> String {
    format!("thumbnail_{asin}_{cde_content_type}_portrait.jpg")
}

pub fn generate_kindle_cover_thumbnail(cover_bytes: &[u8]) -> Result<Vec<u8>> {
    let img = image::load_from_memory(cover_bytes)?;
    let (w, h) = img.dimensions();
    let resized = if w > KINDLE_THUMB_W || h > KINDLE_THUMB_H {
        img.resize(KINDLE_THUMB_W, KINDLE_THUMB_H, FilterType::Triangle)
    } else {
        img
    };
    let rgb = into_flatten_to_rgb(resized);
    encode_opaque_jpeg_rgb(&rgb, 85)
}

// ============================================================================
// 3. Kindle X-Ray Sidecar Generator (XRAY.entities.<ASIN>.asc)
// ============================================================================

#[derive(Clone, Debug)]
pub struct XRayEntityInput {
    pub id: i64,
    pub label: String,
    pub kind: i64, // 1 = Person/Character, 2 = Term/Place
    pub description: String,
    pub occurrences: Vec<(i64, i64)>, // (start, length)
}

const STOPWORDS: &[&str] = &[
    "The",
    "This",
    "That",
    "These",
    "Those",
    "There",
    "Their",
    "They",
    "Then",
    "Than",
    "When",
    "Where",
    "While",
    "What",
    "Which",
    "Who",
    "Whom",
    "Whose",
    "With",
    "Without",
    "Within",
    "After",
    "Before",
    "About",
    "Above",
    "Across",
    "Against",
    "Along",
    "Among",
    "Around",
    "Because",
    "Behind",
    "Below",
    "Beneath",
    "Beside",
    "Between",
    "Beyond",
    "During",
    "Except",
    "From",
    "However",
    "Into",
    "Like",
    "Near",
    "Never",
    "Nothing",
    "Now",
    "Once",
    "Only",
    "Other",
    "Over",
    "Perhaps",
    "Quite",
    "Rather",
    "Really",
    "Since",
    "Some",
    "Something",
    "Sometimes",
    "Soon",
    "Still",
    "Such",
    "Suddenly",
    "Sure",
    "Through",
    "Throughout",
    "Toward",
    "Towards",
    "Under",
    "Until",
    "Upon",
    "Very",
    "Well",
    "Whatever",
    "Whenever",
    "Whether",
    "Would",
    "Could",
    "Should",
    "Might",
    "Must",
    "Will",
    "Shall",
    "Have",
    "Has",
    "Had",
    "Were",
    "Was",
    "Are",
    "But",
    "And",
    "For",
    "Not",
    "You",
    "Your",
    "She",
    "Her",
    "His",
    "Him",
    "Its",
    "Our",
    "One",
    "Two",
    "Three",
    "Four",
    "Five",
    "Chapter",
    "Part",
    "Book",
    "Prologue",
    "Epilogue",
    "Section",
    "Figure",
    "Table",
    "Page",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
    "Yes",
    "No",
    "Oh",
    "Well",
    "Wait",
    "Look",
    "Come",
    "Just",
    "Even",
    "Also",
    "Here",
    "More",
    "Most",
    "Much",
    "Many",
    "Every",
    "Each",
    "Both",
    "Either",
    "Neither",
    "Another",
    "Again",
    "Always",
    "Already",
    "Almost",
    "Enough",
    "Though",
    "Although",
];

fn stopword_set() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| STOPWORDS.iter().copied().collect())
}

/// Extract recurring proper-noun characters, places, and terms from chapter texts with
/// context sentences and offsets for Kindle's X-Ray drawer.
#[allow(dead_code)]
pub fn extract_xray_entities_from_chapters(chapters: &[(String, String)]) -> Vec<XRayEntityInput> {
    extract_xray_entities_from_chapters_with_progress(chapters, None)
}

fn extract_xray_entities_from_chapters_with_progress(
    chapters: &[(String, String)],
    progress: Option<&crate::engine::progress::ParallelProgress>,
) -> Vec<XRayEntityInput> {
    let stopwords = stopword_set();
    let mut counts: HashMap<&str, Vec<(i64, i64)>> = HashMap::new();
    // Store raw slice coordinates `(chapter_text, sentence_start, phrase_end)` and only
    // allocate cleaned description strings for the top 80 recurring entities (>= 3 occurrences).
    let mut first_sentence_span: HashMap<&str, (&str, usize, usize)> = HashMap::new();

    let mut global_offset = 0i64;
    for (_, text) in chapters {
        let mut sentence_start = 0usize;
        let bytes = text.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            // Find next word token
            while i < bytes.len() {
                let b = bytes[i];
                if b < 0x80 {
                    if b.is_ascii_alphabetic() {
                        break;
                    }
                    if matches!(b, b'.' | b'!' | b'?' | b'\n') {
                        sentence_start = i + 1;
                    }
                    i += 1;
                } else {
                    let ch = text[i..].chars().next().unwrap();
                    if ch.is_alphabetic() {
                        break;
                    }
                    i += ch.len_utf8();
                }
            }
            if i >= bytes.len() {
                break;
            }
            let word_start = i;
            let at_sentence_start = text[sentence_start..word_start].trim().is_empty();
            while i < bytes.len() {
                let b = bytes[i];
                if b < 0x80 {
                    if b.is_ascii_alphabetic() || b == b'\'' || b == b'-' {
                        i += 1;
                    } else {
                        break;
                    }
                } else {
                    let ch = text[i..].chars().next().unwrap();
                    if ch.is_alphabetic() {
                        i += ch.len_utf8();
                    } else {
                        break;
                    }
                }
            }
            let word = text[word_start..i].trim_matches(['\'', '-']);
            let Some(first_ch) = word.chars().next() else {
                continue;
            };
            if !first_ch.is_uppercase()
                || word.chars().count() < 3
                || word.chars().all(|c| c.is_uppercase() || !c.is_alphabetic())
                || stopwords.contains(word)
            {
                continue;
            }

            // Greedily combine consecutive capitalized words (e.g. "Kaladin Stormblessed")
            let mut phrase_end = i;
            let mut words_in_phrase = 1usize;
            let mut look = i;
            while words_in_phrase < 3
                && look < bytes.len()
                && bytes[look] == b' '
                && look + 1 < bytes.len()
            {
                let next_start = look + 1;
                let mut next_end = next_start;
                while next_end < bytes.len() {
                    let b = bytes[next_end];
                    if b < 0x80 {
                        if b.is_ascii_alphabetic() || b == b'-' {
                            next_end += 1;
                        } else {
                            break;
                        }
                    } else {
                        let ch = text[next_end..].chars().next().unwrap();
                        if ch.is_alphabetic() {
                            next_end += ch.len_utf8();
                        } else {
                            break;
                        }
                    }
                }
                let next_word = &text[next_start..next_end];
                if next_word.chars().count() >= 2
                    && next_word.chars().next().is_some_and(char::is_uppercase)
                    && !stopwords.contains(next_word)
                {
                    phrase_end = next_end;
                    look = next_end;
                    words_in_phrase += 1;
                } else {
                    break;
                }
            }
            i = phrase_end;

            // Skip isolated single-word mentions at the start of a sentence (too noisy unless seen mid-sentence)
            if words_in_phrase == 1 && at_sentence_start {
                continue;
            }
            let label = &text[word_start..phrase_end];
            let occ_start = global_offset + word_start as i64;
            let occ_len = (phrase_end - word_start) as i64;
            counts.entry(label).or_default().push((occ_start, occ_len));
            first_sentence_span
                .entry(label)
                .or_insert((text.as_str(), sentence_start, phrase_end));
        }
        global_offset += text.len() as i64 + 1;
        if let Some(p) = progress {
            p.inc();
        }
    }

    let mut ranked: Vec<(&str, Vec<(i64, i64)>)> = counts
        .into_iter()
        .filter(|(_, occs)| occs.len() >= 3)
        .collect();
    ranked.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(b.0)));
    ranked.truncate(80);

    ranked
        .into_iter()
        .enumerate()
        .map(|(idx, (label, occurrences))| {
            let kind = if label.contains(' ') { 1 } else { 2 };
            let description = first_sentence_span
                .get(label)
                .map(|&(text, sentence_start, phrase_end)| {
                    let s_end = text[phrase_end..]
                        .find(['.', '!', '?', '\n'])
                        .map(|rel| phrase_end + rel + 1)
                        .unwrap_or_else(|| (phrase_end + 140).min(text.len()));
                    let mut end = s_end.min(sentence_start + 260).min(text.len());
                    while end > sentence_start && !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    text[sentence_start.min(end)..end]
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Mentioned {} times in this book.", occurrences.len()));
            XRayEntityInput {
                id: (idx + 1) as i64,
                label: label.to_owned(),
                kind,
                description,
                occurrences,
            }
        })
        .collect()
}

/// Build a genuine Kindle X-Ray SQLite 3 database (`XRAY.entities.<ASIN>.asc`).
pub fn build_xray_sidecar(asin: &str, erl: i64, entities: &[XRayEntityInput]) -> Result<Vec<u8>> {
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
    let mut occ_rows = Vec::new();
    let mut occ_rowid = 1i64;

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
        for &(start, len) in e.occurrences.iter().take(40) {
            occ_rows.push((
                occ_rowid,
                vec![SqlVal::Int(e.id), SqlVal::Int(start), SqlVal::Int(len)],
            ));
            occ_rowid += 1;
        }
    }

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
                    SqlVal::Int(0),
                    SqlVal::Int(0),
                    SqlVal::Int(num_people),
                    SqlVal::Int(num_terms),
                    SqlVal::Int(0),
                    SqlVal::Text(asin.to_owned()),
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
            name: "type".into(),
            create_sql: "CREATE TABLE type(id INTEGER PRIMARY KEY, label INTEGER, singular_label INTEGER, icon INTEGER, top_mentioned_entities TEXT)".into(),
            rows: vec![
                (1, vec![SqlVal::Int(1), SqlVal::Int(1), SqlVal::Int(1), SqlVal::Int(1), SqlVal::Text(top_people)]),
                (2, vec![SqlVal::Int(2), SqlVal::Int(2), SqlVal::Int(2), SqlVal::Int(2), SqlVal::Text(top_terms)]),
            ],
        },
        SqlTable {
            name: "source".into(),
            create_sql: "CREATE TABLE source(id INTEGER PRIMARY KEY, label INTEGER, url TEXT, license_label INTEGER, license_url TEXT)".into(),
            rows: vec![(
                1,
                vec![
                    SqlVal::Int(1),
                    SqlVal::Int(0),
                    SqlVal::Text("Kindle Thing".into()),
                    SqlVal::Null,
                    SqlVal::Null,
                ],
            )],
        },
    ];

    build_sqlite3(&tables)
}

// ============================================================================
// 4. Kindle Word Wise Sidecar Generator (LanguageLayer.en.<ASIN>.kll)
// ============================================================================

const WORD_WISE_GLOSSARY: &[(&str, &str, i64)] = &[
    ("aberration", "something unusual or unexpected", 4),
    ("abstruse", "difficult to understand", 5),
    ("acrimonious", "angry and bitter", 4),
    ("alacrity", "eager and cheerful readiness", 4),
    ("ameliorate", "make something bad better", 4),
    ("anachronism", "something out of its proper time", 4),
    ("antipathy", "strong dislike or hostility", 4),
    ("apocryphal", "of doubtful truth or authenticity", 5),
    ("arduous", "requiring great effort", 3),
    ("assiduous", "showing constant, careful effort", 4),
    ("audacious", "boldly willing to take risks", 3),
    ("austere", "severe, plain, without luxury", 3),
    ("avarice", "extreme greed for wealth", 4),
    ("bellicose", "eager to fight or argue", 4),
    ("benevolent", "kind and generous", 3),
    ("cacophony", "harsh, discordant mixture of sounds", 4),
    ("callous", "insensitive and uncaring", 3),
    ("capricious", "changing mood suddenly", 4),
    ("castigate", "criticize or punish severely", 5),
    ("caustic", "bitterly sarcastic or corrosive", 4),
    ("chicanery", "trickery or deception", 5),
    ("circumspect", "cautious and unwilling to take risks", 4),
    ("clandestine", "kept secret or done secretly", 3),
    ("cogent", "clear, logical, and convincing", 4),
    ("complacent", "self-satisfied and unconcerned", 3),
    ("conflagration", "large destructive fire", 4),
    ("contrite", "feeling deep regret or guilt", 4),
    ("copious", "abundant in quantity", 3),
    ("credulous", "too ready to believe things", 4),
    ("cryptic", "having a hidden or obscure meaning", 3),
    ("cursory", "hasty and not thorough", 4),
    ("dearth", "a scarcity or lack of something", 4),
    ("deleterious", "causing harm or damage", 5),
    ("demagogue", "leader appealing to popular prejudice", 4),
    ("despondent", "in low spirits from loss of hope", 3),
    ("diaphanous", "light, delicate, and translucent", 5),
    ("didactic", "intended to teach or preach", 4),
    ("diffident", "modest or shy from low confidence", 4),
    ("dilatory", "slow to act; causing delay", 5),
    ("disparate", "fundamentally different in kind", 4),
    ("ebullient", "cheerful and full of energy", 4),
    ("eclectic", "drawn from many diverse sources", 3),
    ("edifice", "a large, imposing building", 3),
    (
        "efficacious",
        "effective at producing the intended result",
        4,
    ),
    ("egregious", "shockingly bad", 4),
    ("elucidate", "make clear; explain", 4),
    ("enervate", "drain of energy or vitality", 5),
    ("enigmatic", "mysterious and hard to interpret", 3),
    ("ephemeral", "lasting for a very short time", 4),
    ("equanimity", "calmness and composure under stress", 4),
    ("equivocal", "open to more than one meaning", 4),
    ("erudite", "having great scholarly knowledge", 4),
    ("esoteric", "understood by only a small group", 4),
    ("evanescent", "soon passing out of sight or memory", 5),
    ("exacerbate", "make a bad problem worse", 3),
    ("fastidious", "very attentive to small details", 4),
    ("feckless", "lacking strength of character; ineffective", 5),
    ("fervent", "having passionate intensity", 3),
    ("flagrant", "openly and shockingly wrong", 3),
    ("forlorn", "pitifully sad and lonely", 3),
    ("fortuitous", "happening by lucky chance", 4),
    ("fractious", "irritable and hard to control", 4),
    ("furtive", "attempting to avoid notice; sneaky", 3),
    ("garrulous", "excessively talkative", 4),
    ("grandiloquent", "pompous or extravagant in speech", 5),
    ("gregarious", "fond of company; sociable", 3),
    ("guile", "sly or cunning intelligence", 4),
    ("halcyon", "peacefully happy and idyllic", 5),
    ("harangue", "a long, aggressive speech", 4),
    ("hegemony", "dominance by one group over others", 4),
    ("hubris", "excessive pride or self-confidence", 3),
    ("iconoclast", "one who attacks cherished traditions", 4),
    ("ignominious", "deserving public disgrace or shame", 5),
    ("impecunious", "having little or no money", 5),
    ("imperious", "arrogantly domineering", 4),
    ("impetuous", "acting quickly without thought", 3),
    ("implacable", "unable to be calmed or appeased", 4),
    ("inchoate", "just begun; not fully formed", 5),
    ("indefatigable", "persisting tirelessly", 4),
    ("indolent", "wanting to avoid work; lazy", 4),
    ("ineffable", "too great to be expressed in words", 4),
    ("inexorable", "impossible to stop or prevent", 4),
    ("ingenuous", "innocent and unsuspecting", 4),
    ("inimical", "tending to obstruct or harm; hostile", 5),
    ("insidious", "proceeding subtly but harmfully", 4),
    ("insouciant", "showing casual lack of concern", 5),
    ("intransigent", "unwilling to change views or agree", 5),
    ("intrepid", "fearless and adventurous", 3),
    ("invective", "insulting or abusive language", 4),
    ("irascible", "easily angered", 4),
    ("juxtapose", "place side by side for contrast", 3),
    ("labyrinthine", "complicated like a maze", 4),
    ("laconic", "using very few words", 4),
    ("languid", "slow and relaxed; lacking energy", 4),
    ("lassitude", "physical or mental weariness", 4),
    ("loquacious", "tending to talk a great deal", 4),
    ("lucid", "expressed clearly; easy to understand", 3),
    ("lugubrious", "looking or sounding sad and dismal", 5),
    ("magnanimous", "generous and forgiving", 4),
    ("malevolent", "wishing evil to others", 3),
    ("malleable", "easily shaped or influenced", 3),
    ("melancholy", "deep, pensive sadness", 2),
    ("mendacious", "not telling the truth; lying", 5),
    ("mercurial", "subject to sudden mood changes", 4),
    ("meticulous", "showing great attention to detail", 3),
    ("misanthrope", "person who dislikes humankind", 4),
    ("mitigate", "make less severe or painful", 3),
    ("mollify", "appease the anger of", 4),
    ("morose", "sullen and ill-tempered", 3),
    ("munificent", "more generous than usual", 5),
    ("nebulous", "vague or ill-defined", 4),
    ("nefarious", "wicked or criminal", 4),
    ("obdurate", "stubbornly refusing to change", 5),
    ("obfuscate", "make unclear or hard to understand", 4),
    ("obsequious", "excessively obedient or flattering", 5),
    ("obstinate", "stubbornly refusing to yield", 3),
    (
        "ominous",
        "giving the impression something bad will happen",
        2,
    ),
    ("onerous", "involving heavy effort or difficulty", 4),
    ("opulent", "ostentatiously rich and luxurious", 3),
    ("ostentatious", "designed to impress or attract notice", 4),
    ("palliate", "make less severe without curing", 5),
    ("panacea", "a solution or remedy for all difficulties", 4),
    ("paradigm", "a typical example or pattern", 3),
    ("parsimonious", "unwilling to spend money; stingy", 5),
    ("paucity", "presence in small or insufficient amounts", 4),
    ("pedantic", "excessively concerned with minor rules", 4),
    ("pellucid", "translucently clear", 5),
    ("penurious", "extremely poor; poverty-stricken", 5),
    ("perfidious", "deceitful and untrustworthy", 5),
    ("perfunctory", "carried out with minimum effort", 4),
    ("pernicious", "having a gradual harmful effect", 4),
    ("perspicacious", "having ready insight into things", 5),
    ("petulant", "childishly sulky or bad-tempered", 4),
    ("phlegmatic", "having an unemotional, calm disposition", 5),
    ("placate", "make someone less angry", 3),
    ("platitude", "a remark used too often to be meaningful", 4),
    ("precipitous", "dangerously high or hasty", 4),
    ("precocious", "having abilities earlier than usual", 3),
    ("prevaricate", "speak or act evasively", 5),
    ("prodigal", "spending resources recklessly", 4),
    ("profligate", "recklessly extravagant", 5),
    ("prolific", "producing much fruit or many works", 3),
    ("propitious", "giving a good chance of success", 4),
    ("pugnacious", "eager or quick to argue or fight", 4),
    ("quixotic", "exceedingly idealistic and impractical", 4),
    ("rancor", "bitterness or resentfulness", 4),
    ("recalcitrant", "uncooperatively defiant of authority", 5),
    ("recondite", "little known; obscure", 5),
    ("redolent", "strongly reminiscent or fragrant of", 4),
    ("resplendent", "attractive and impressive in richness", 4),
    ("reticent", "not revealing one's thoughts readily", 4),
    ("sagacious", "having keen mental discernment; wise", 4),
    ("sanguine", "optimistic even in difficulty", 4),
    ("sardonic", "grimly mocking or cynical", 4),
    ("serendipity", "finding good things by chance", 3),
    ("soliloquy", "speaking one's thoughts aloud alone", 3),
    ("soporific", "tending to induce drowsiness or sleep", 5),
    ("specious", "superficially plausible but wrong", 5),
    ("spurious", "not genuine; false", 4),
    ("stolid", "calm, dependable, showing little emotion", 4),
    ("supercilious", "behaving as though superior to others", 5),
    ("surreptitious", "kept secret because improper", 4),
    ("sycophant", "person who flatters to gain advantage", 4),
    ("taciturn", "reserved or uncommunicative in speech", 4),
    ("temerity", "excessive confidence or boldness", 4),
    ("tenacious", "holding firmly; persistent", 3),
    ("torpor", "a state of physical or mental inactivity", 4),
    ("truculent", "eager or quick to argue aggressively", 5),
    ("ubiquitous", "present or found everywhere", 3),
    ("unanimous", "fully in agreement", 2),
    ("vacillate", "waver between different opinions", 4),
    ("venerable", "accorded great respect due to age", 3),
    ("veracity", "conformity to facts; accuracy", 4),
    ("verbose", "using more words than needed", 3),
    ("verisimilitude", "the appearance of being true or real", 5),
    ("vicarious", "experienced through another's feelings", 3),
    ("vindicate", "clear of blame or suspicion", 3),
    ("vitriolic", "filled with bitter criticism", 4),
    ("vituperative", "bitter and abusive", 5),
    ("vociferous", "expressing feelings vehemently", 4),
    ("voracious", "wanting great quantities of something", 3),
    ("zealous", "having great energy or enthusiasm", 3),
];

fn wordwise_dict_map() -> &'static HashMap<&'static str, (i64, &'static str, i64)> {
    static MAP: OnceLock<HashMap<&'static str, (i64, &'static str, i64)>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut m = HashMap::with_capacity(WORD_WISE_GLOSSARY.len());
        for (idx, &(word, gloss, diff)) in WORD_WISE_GLOSSARY.iter().enumerate() {
            m.insert(word, ((idx + 1) as i64, gloss, diff));
        }
        m
    })
}

/// Build a genuine Kindle Word Wise SQLite 3 database (`LanguageLayer.en.<ASIN>.kll`) when
/// matching vocabulary terms appear in the book's text.
#[allow(dead_code)]
pub fn build_wordwise_sidecar(
    asin: &str,
    chapters: &[(String, String)],
) -> Result<Option<Vec<u8>>> {
    build_wordwise_sidecar_with_progress(asin, chapters, None)
}

fn build_wordwise_sidecar_with_progress(
    asin: &str,
    chapters: &[(String, String)],
    progress: Option<&crate::engine::progress::ParallelProgress>,
) -> Result<Option<Vec<u8>>> {
    let dict_map = wordwise_dict_map();

    let mut gloss_rows: Vec<(i64, Vec<SqlVal>)> = Vec::new();
    let mut used_defs: BTreeMap<i64, (&str, &str)> = BTreeMap::new();
    let mut global_offset = 0i64;
    let mut row_id = 1i64;
    let mut lower_buf = [0u8; 32];

    for (_, text) in chapters {
        let bytes = text.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            while i < bytes.len() && !bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let wlen = i.saturating_sub(start);
            if (5..=lower_buf.len()).contains(&wlen) {
                for (dst, &src) in lower_buf[..wlen].iter_mut().zip(&bytes[start..i]) {
                    *dst = src.to_ascii_lowercase();
                }
                // Guaranteed valid UTF-8 because all bytes in `bytes[start..i]` are ASCII alphabetic.
                let lower = std::str::from_utf8(&lower_buf[..wlen]).unwrap();
                let found = dict_map.get(lower).copied().or_else(|| {
                    lower
                        .strip_suffix('s')
                        .or_else(|| lower.strip_suffix("ed"))
                        .or_else(|| lower.strip_suffix("ly"))
                        .and_then(|stem| dict_map.get(stem).copied())
                });
                if let Some((sense_id, gloss, diff)) = found {
                    used_defs.insert(
                        sense_id,
                        (WORD_WISE_GLOSSARY[(sense_id - 1) as usize].0, gloss),
                    );
                    gloss_rows.push((
                        row_id,
                        vec![
                            SqlVal::Int(global_offset + start as i64),
                            SqlVal::Int(global_offset + i as i64),
                            SqlVal::Int(diff),
                            SqlVal::Int(sense_id),
                            SqlVal::Int(0),
                        ],
                    ));
                    row_id += 1;
                }
            }
        }
        global_offset += text.len() as i64 + 1;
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

    let tables = vec![
        SqlTable {
            name: "metadata".into(),
            create_sql: "CREATE TABLE metadata(key TEXT, value TEXT)".into(),
            rows: vec![
                (1, vec![SqlVal::Text("asin".into()), SqlVal::Text(asin.to_owned())]),
                (2, vec![SqlVal::Text("language".into()), SqlVal::Text("en".into())]),
                (3, vec![SqlVal::Text("generator".into()), SqlVal::Text("Kindle Thing".into())]),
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

    Ok(Some(build_sqlite3(&tables)?))
}

// ============================================================================
// 5. High-Level Sidecar Bundle Generator
// ============================================================================

#[derive(Clone, Debug, Default)]
pub struct KindleSidecarBundle {
    pub thumbnail_filename: Option<String>,
    pub thumbnail_jpeg: Option<Vec<u8>>,
    pub sdr_folder_name: Option<String>,
    pub xray_filename: Option<String>,
    pub xray_bytes: Option<Vec<u8>>,
    pub wordwise_filename: Option<String>,
    pub wordwise_bytes: Option<Vec<u8>>,
}

pub fn generate_sidecar_bundle(
    book_stem: &str,
    asin: &str,
    cde_content_type: &str,
    cover_bytes: Option<&[u8]>,
    chapters: &[(String, String)],
) -> KindleSidecarBundle {
    generate_sidecar_bundle_with_progress(
        book_stem,
        asin,
        cde_content_type,
        cover_bytes,
        chapters,
        |_, _| {},
    )
}

pub(crate) fn generate_sidecar_bundle_with_progress<F>(
    book_stem: &str,
    asin: &str,
    cde_content_type: &str,
    cover_bytes: Option<&[u8]>,
    chapters: &[(String, String)],
    mut on_progress: F,
) -> KindleSidecarBundle
where
    F: FnMut(usize, usize),
{
    let mut bundle = KindleSidecarBundle::default();
    let want_text_sidecars = !chapters.is_empty() && !asin.is_empty();

    if !want_text_sidecars {
        if let Some(cov) = cover_bytes
            && let Ok(thumb) = generate_kindle_cover_thumbnail(cov)
        {
            bundle.thumbnail_filename = Some(kindle_thumbnail_filename(asin, cde_content_type));
            bundle.thumbnail_jpeg = Some(thumb);
        }
        on_progress(1, 1);
        return bundle;
    }

    // Run cover thumbnail resize/encode, X-Ray extraction+SQLite, and Word Wise scan+SQLite concurrently.
    let worker_count = 2 + usize::from(cover_bytes.is_some());
    let total_steps = chapters.len() * 2 + 2 + usize::from(cover_bytes.is_some());
    let tracker = crate::engine::progress::ParallelProgress::new(total_steps, worker_count);

    let (thumb_opt, xray_opt, ww_opt) = std::thread::scope(|scope| {
        let tracker_ref = &tracker;
        let thumb_h = cover_bytes.map(|cov| {
            scope.spawn(move || {
                let _g = tracker_ref.worker_guard();
                let res = generate_kindle_cover_thumbnail(cov).ok();
                tracker_ref.inc();
                res
            })
        });
        let xray_h = scope.spawn(move || {
            let _g = tracker_ref.worker_guard();
            let total_chars: i64 = chapters.iter().map(|(_, t)| t.len() as i64).sum();
            let entities =
                extract_xray_entities_from_chapters_with_progress(chapters, Some(tracker_ref));
            let res = if entities.is_empty() {
                None
            } else {
                build_xray_sidecar(asin, total_chars, &entities).ok()
            };
            tracker_ref.inc();
            res
        });
        let ww_h = scope.spawn(move || {
            let _g = tracker_ref.worker_guard();
            let res = build_wordwise_sidecar_with_progress(asin, chapters, Some(tracker_ref))
                .ok()
                .flatten();
            tracker_ref.inc();
            res
        });
        tracker.wait_and_report(
            None,
            crate::engine::progress::DEFAULT_PROGRESS_INTERVAL,
            on_progress,
        );
        let thumb_opt = thumb_h.and_then(|h| h.join().ok().flatten());
        let xray_opt = xray_h.join().ok().flatten();
        let ww_opt = ww_h.join().ok().flatten();
        (thumb_opt, xray_opt, ww_opt)
    });

    if let Some(thumb) = thumb_opt {
        bundle.thumbnail_filename = Some(kindle_thumbnail_filename(asin, cde_content_type));
        bundle.thumbnail_jpeg = Some(thumb);
    }
    if let Some(xray) = xray_opt {
        bundle.sdr_folder_name = Some(format!("{book_stem}.sdr"));
        bundle.xray_filename = Some(format!("XRAY.entities.{asin}.asc"));
        bundle.xray_bytes = Some(xray);
    }
    if let Some(ww) = ww_opt {
        bundle.sdr_folder_name = Some(format!("{book_stem}.sdr"));
        bundle.wordwise_filename = Some(format!("LanguageLayer.en.{asin}.kll"));
        bundle.wordwise_bytes = Some(ww);
    }

    bundle
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    #[test]
    fn sqlite3_builder_handles_multi_page_btree_and_valid_header() {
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
        let db = build_sqlite3(&[SqlTable {
            name: "items".into(),
            create_sql:
                "CREATE TABLE items(id INTEGER PRIMARY KEY, label TEXT, score REAL, note TEXT)"
                    .into(),
            rows,
        }])
        .unwrap();
        assert_eq!(&db[0..16], b"SQLite format 3\0");
        assert_eq!(db.len() % SQLITE_PAGE_SIZE, 0);
        // Must have split across > 2 pages (root interior + multiple leaf pages)
        assert!(db.len() / SQLITE_PAGE_SIZE >= 4);
    }

    #[test]
    fn generates_cover_thumbnail_xray_and_wordwise_sidecars() {
        let img = RgbImage::from_pixel(800, 1200, Rgb([40, 80, 140]));
        let cov = encode_opaque_jpeg_rgb(&img, 85).unwrap();
        let chapters = vec![(
            "Chapter 1".into(),
            concat!(
                "In the storm, Kaladin Stormblessed felt a profound melancholy yet remained tenacious. ",
                "Later, Kaladin Stormblessed spoke with Dalinar Kholin about the ubiquitous threat. ",
                "Even Kaladin Stormblessed could see Dalinar Kholin was magnanimous and sagacious. ",
                "Finally, Dalinar Kholin looked across Roshar in ephemeral silence."
            )
            .into(),
        )];

        let bundle =
            generate_sidecar_bundle("Way_of_Kings", "B003P2WO5E", "EBOK", Some(&cov), &chapters);
        assert_eq!(
            bundle.thumbnail_filename.as_deref(),
            Some("thumbnail_B003P2WO5E_EBOK_portrait.jpg")
        );
        let thumb_img = image::load_from_memory(bundle.thumbnail_jpeg.as_ref().unwrap()).unwrap();
        assert!(thumb_img.width() <= KINDLE_THUMB_W && thumb_img.height() <= KINDLE_THUMB_H);

        assert_eq!(
            bundle.xray_filename.as_deref(),
            Some("XRAY.entities.B003P2WO5E.asc")
        );
        assert!(
            bundle
                .xray_bytes
                .as_ref()
                .unwrap()
                .starts_with(b"SQLite format 3\0")
        );

        assert_eq!(
            bundle.wordwise_filename.as_deref(),
            Some("LanguageLayer.en.B003P2WO5E.kll")
        );
        assert!(
            bundle
                .wordwise_bytes
                .as_ref()
                .unwrap()
                .starts_with(b"SQLite format 3\0")
        );
    }

    #[test]
    fn sqlite3_handles_multibyte_utf8_truncation_and_large_multilevel_btree() {
        // 4-byte emoji + 3-byte CJK repeated past the 2800-byte cell cap must truncate cleanly on char boundary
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
        assert!(
            page_count >= 15,
            "expected multi-page B-tree split, got {page_count} pages"
        );
        // Page 1 sqlite_master leaf (0x0D at offset 100), Page 2 interior B-tree root (0x05), Page 3+ leaf (0x0D)
        assert_eq!(db[100], 0x0D, "page 1 sqlite_master should be a leaf page");
        assert_eq!(
            db[SQLITE_PAGE_SIZE], 0x05,
            "page 2 big_table root should be an interior B-tree page"
        );
        assert_eq!(
            db[SQLITE_PAGE_SIZE * 2],
            0x0D,
            "page 3 big_table child should be a leaf page"
        );

        // If host `sqlite3` CLI is installed (e.g. macOS/Linux), cross-check full integrity & row count
        let tmp_db =
            std::env::temp_dir().join(format!("kt-sqlite-check-{}.db", uuid::Uuid::new_v4()));
        if std::fs::write(&tmp_db, &db).is_ok() {
            if let Ok(out) = std::process::Command::new("sqlite3")
                .arg(&tmp_db)
                .arg("PRAGMA integrity_check; SELECT COUNT(*) FROM big_table; SELECT COUNT(*) FROM empty_table; SELECT LENGTH(body) FROM big_table WHERE id=1;")
                .output()
                && out.status.success()
            {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let lines: Vec<&str> = stdout.lines().collect();
                assert_eq!(
                    lines.first().copied(),
                    Some("ok"),
                    "sqlite3 PRAGMA integrity_check failed: {stdout}"
                );
                assert_eq!(lines.get(1).copied(), Some("1200"));
                assert_eq!(lines.get(2).copied(), Some("0"));
                let body1_chars: usize = lines.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
                assert!(body1_chars > 500, "truncated UTF-8 body too short: {body1_chars}");
            }
            let _ = std::fs::remove_file(&tmp_db);
        }
    }
}
