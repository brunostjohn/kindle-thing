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

/// Exact KFX text run with its starting Position ID (`cur_pid` in `epub_kfx.rs`), where each
/// Unicode scalar value in `text` occupies 1 PID (`start_pid + char_idx`).
#[derive(Clone, Debug)]
pub struct PidTextRun {
    pub start_pid: i64,
    pub text: String,
}

/// Controls which offline Kindle sidecars are generated during reflowable KFX conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SidecarOptions {
    pub generate_xray: bool,
    pub generate_wordwise: bool,
    /// Word Wise hint density (`1` = fewest/rarest words only, `5` = all glossed vocabulary).
    pub wordwise_difficulty: u8,
}

impl Default for SidecarOptions {
    fn default() -> Self {
        Self {
            generate_xray: true,
            generate_wordwise: true,
            wordwise_difficulty: 5,
        }
    }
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

/// Build a valid, `PRAGMA integrity_check`-clean SQLite 3 database file in memory with
/// `PRAGMA user_version = 0`.
#[allow(dead_code)]
pub fn build_sqlite3(tables: &[SqlTable]) -> Result<Vec<u8>> {
    build_sqlite3_with_user_version(tables, 0)
}

/// Build a valid, `PRAGMA integrity_check`-clean SQLite 3 database file in memory with an
/// explicit `PRAGMA user_version` header field (required `user_version = 1` for Kindle X-Ray
/// `.asc` files; Kindle `SidecarDatabaseAdapter` deletes any `.asc` whose `user_version != 1`!).
pub fn build_sqlite3_with_user_version(tables: &[SqlTable], user_version: u32) -> Result<Vec<u8>> {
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
            // Single interior root page supports up to 280 leaf children (~25,000+ rows).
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
    page1[60..64].copy_from_slice(&user_version.to_be_bytes()); // PRAGMA user_version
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
    pub occurrences: Vec<(i64, i64)>, // (start_pid, length_chars)
    /// Optional first-mention sentence span `(start_pid, length_chars)` for Kindle's `excerpt` table.
    pub first_excerpt: Option<(i64, i64)>,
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
    "Six",
    "Seven",
    "Eight",
    "Nine",
    "Ten",
    "Chapter",
    "Part",
    "Book",
    "Prologue",
    "Epilogue",
    "Section",
    "Figure",
    "Table",
    "Page",
    "Volume",
    "Appendix",
    "Preface",
    "Contents",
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
    "Still",
    "Please",
    "Thank",
    "Thanks",
    "Sorry",
    "Hello",
    "Goodbye",
    "Good",
    "Great",
    "Little",
    "First",
    "Second",
    "Third",
    "Last",
    "Next",
    "Back",
    "Down",
    "Away",
    "Right",
    "Left",
    "Long",
    "Much",
    "Still",
    "Indeed",
    "Perhaps",
    "Surely",
    "Truly",
    "Anyway",
    "Besides",
    "Meanwhile",
    "Instead",
    "Otherwise",
    "Therefore",
    "Furthermore",
    "Moreover",
    "Nevertheless",
    "Nonetheless",
    "Finally",
    "Actually",
    "Certainly",
    "Possibly",
    "Probably",
    "Apparently",
    "Obviously",
    "Clearly",
    "Simply",
    "Merely",
    "Barely",
    "Hardly",
    "Nearly",
    "Scarcely",
    "Mostly",
    "Mainly",
    "Partly",
    "Wholly",
    "Entirely",
    "Completely",
    "Totally",
    "Fully",
    "Quietly",
    "Slowly",
    "Quickly",
    "Softly",
    "Loudly",
    "Gently",
    "Firmly",
    "Deeply",
    "Highly",
    "Widely",
    "Closely",
    "Directly",
];

const PERSON_TITLES: &[&str] = &[
    "Mr",
    "Mrs",
    "Ms",
    "Miss",
    "Dr",
    "Doctor",
    "Prof",
    "Professor",
    "Lord",
    "Lady",
    "Sir",
    "Dame",
    "King",
    "Queen",
    "Prince",
    "Princess",
    "Emperor",
    "Empress",
    "Duke",
    "Duchess",
    "Count",
    "Countess",
    "Baron",
    "Baroness",
    "Captain",
    "Commander",
    "General",
    "Admiral",
    "Colonel",
    "Major",
    "Lieutenant",
    "Sergeant",
    "Inspector",
    "Detective",
    "Master",
    "Mistress",
    "Father",
    "Mother",
    "Brother",
    "Sister",
    "Uncle",
    "Aunt",
    "Grandfather",
    "Grandmother",
    "Senator",
    "President",
    "Chancellor",
    "Minister",
    "Governor",
    "Judge",
    "Justice",
    "Saint",
];

const PLACE_OR_ORG_MARKERS: &[&str] = &[
    "Kingdom",
    "Empire",
    "Republic",
    "City",
    "Town",
    "Village",
    "House",
    "Order",
    "Guild",
    "Council",
    "Academy",
    "University",
    "College",
    "Institute",
    "Ministry",
    "Church",
    "Temple",
    "Cathedral",
    "Abbey",
    "Tower",
    "Castle",
    "Palace",
    "Fortress",
    "Citadel",
    "Keep",
    "Hall",
    "Manor",
    "Estate",
    "Street",
    "Road",
    "Avenue",
    "Square",
    "Bridge",
    "Gate",
    "Harbor",
    "Port",
    "Bay",
    "Sea",
    "Ocean",
    "River",
    "Lake",
    "Mountain",
    "Mountains",
    "Peak",
    "Valley",
    "Forest",
    "Woods",
    "Desert",
    "Plains",
    "Island",
    "Islands",
    "Isle",
    "Continent",
    "Land",
    "Lands",
    "Realm",
    "World",
    "Planet",
    "Star",
    "System",
    "Station",
    "Ship",
    "Company",
    "Corporation",
    "Society",
    "Brotherhood",
    "League",
    "Alliance",
    "Federation",
    "Legion",
    "Army",
    "Guard",
    "Fleet",
    "Court",
    "Parliament",
    "Senate",
    "War",
    "Battle",
    "Treaty",
    "Age",
    "Era",
    "Book",
];

const DIALOGUE_ACTION_VERBS: &[&str] = &[
    "said",
    "asked",
    "replied",
    "answered",
    "whispered",
    "murmured",
    "muttered",
    "shouted",
    "yelled",
    "cried",
    "called",
    "laughed",
    "smiled",
    "grinned",
    "frowned",
    "sighed",
    "nodded",
    "shook",
    "thought",
    "knew",
    "felt",
    "saw",
    "looked",
    "watched",
    "stared",
    "turned",
    "walked",
    "stepped",
    "ran",
    "sat",
    "stood",
    "spoke",
    "told",
    "heard",
    "wanted",
    "needed",
    "tried",
    "began",
    "continued",
    "added",
    "explained",
    "agreed",
    "refused",
    "insisted",
    "warned",
    "promised",
    "paused",
    "hesitated",
    "glanced",
    "gazed",
];

fn stopword_set() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| STOPWORDS.iter().copied().collect())
}

fn person_title_set() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| PERSON_TITLES.iter().copied().collect())
}

fn place_marker_set() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| PLACE_OR_ORG_MARKERS.iter().copied().collect())
}

fn dialogue_verb_set() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| DIALOGUE_ACTION_VERBS.iter().copied().collect())
}

fn strip_possessive(s: &str) -> &str {
    s.strip_suffix("'s")
        .or_else(|| s.strip_suffix("\u{2019}s"))
        .or_else(|| s.strip_suffix('\''))
        .or_else(|| s.strip_suffix('\u{2019}'))
        .unwrap_or(s)
}

fn char_offset_for_byte(s: &str, byte_idx: usize) -> i64 {
    let clamped = byte_idx.min(s.len());
    s[..clamped].chars().count() as i64
}

fn chapters_to_pid_runs(chapters: &[(String, String)]) -> Vec<PidTextRun> {
    let mut runs = Vec::with_capacity(chapters.len());
    let mut cur_pid = 0i64;
    for (_, text) in chapters {
        let char_len = text.chars().count().max(1) as i64;
        runs.push(PidTextRun {
            start_pid: cur_pid,
            text: text.clone(),
        });
        cur_pid += char_len + 1;
    }
    runs
}

/// Extract recurring proper-noun characters, places, and terms from chapter texts with
/// context sentences and offsets for Kindle's X-Ray drawer.
#[allow(dead_code)]
pub fn extract_xray_entities_from_chapters(chapters: &[(String, String)]) -> Vec<XRayEntityInput> {
    let runs = chapters_to_pid_runs(chapters);
    extract_xray_entities_from_pid_runs(&runs, None)
}

/// Extract recurring characters, places, and terms directly from exact KFX `PidTextRun`s
/// so every `occurrence(start, length)` and `excerpt(start, length)` maps 1:1 to Kindle's
/// `YJPosition` PID space.
pub fn extract_xray_entities_from_pid_runs(
    runs: &[PidTextRun],
    progress: Option<&crate::engine::progress::ParallelProgress>,
) -> Vec<XRayEntityInput> {
    let stopwords = stopword_set();
    let person_titles = person_title_set();
    let place_markers = place_marker_set();
    let dialogue_verbs = dialogue_verb_set();

    struct RawEntityStats<'a> {
        occurrences: Vec<(i64, i64)>,
        first_ctx: (&'a str, i64, usize, usize), // (run_text, run_start_pid, sentence_start_byte, phrase_end_byte)
        person_votes: usize,
        term_votes: usize,
    }

    let mut stats: HashMap<String, RawEntityStats<'_>> = HashMap::new();

    for run in runs {
        let text = run.text.as_str();
        let bytes = text.as_bytes();
        let mut sentence_start = 0usize;
        let mut i = 0usize;

        while i < bytes.len() {
            // Find next alphabetic word token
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
            let at_sentence_start = text[sentence_start..word_start]
                .trim_matches(|c: char| {
                    c.is_whitespace()
                        || matches!(c, '"' | '\'' | '\u{201C}' | '\u{2018}' | '(' | '[')
                })
                .is_empty();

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
                    if ch.is_alphabetic() || ch == '\u{2019}' {
                        i += ch.len_utf8();
                    } else {
                        break;
                    }
                }
            }

            let raw_first = &text[word_start..i];
            let first_clean = strip_possessive(raw_first.trim_matches(['\'', '-', '\u{2019}']));
            let Some(first_ch) = first_clean.chars().next() else {
                continue;
            };
            let is_honorific = person_titles.contains(first_clean.trim_end_matches('.'));
            if !first_ch.is_uppercase()
                || (!is_honorific && first_clean.chars().count() < 3)
                || first_clean
                    .chars()
                    .all(|c| c.is_uppercase() || !c.is_alphabetic())
                || (!is_honorific && stopwords.contains(first_clean))
            {
                continue;
            }

            // Greedily combine up to 3 consecutive capitalized words (handling "Mr. Darcy", "Kaladin Stormblessed")
            let mut phrase_end = i;
            let mut words_in_phrase = 1usize;
            let mut look = i;
            if is_honorific && look < bytes.len() && bytes[look] == b'.' {
                look += 1;
            }
            while words_in_phrase < 3 && look < bytes.len() && bytes[look] == b' ' {
                let next_start = look + 1;
                if next_start >= bytes.len() {
                    break;
                }
                let mut next_end = next_start;
                while next_end < bytes.len() {
                    let b = bytes[next_end];
                    if b < 0x80 {
                        if b.is_ascii_alphabetic() || b == b'-' || b == b'\'' {
                            next_end += 1;
                        } else {
                            break;
                        }
                    } else {
                        let ch = text[next_end..].chars().next().unwrap();
                        if ch.is_alphabetic() || ch == '\u{2019}' {
                            next_end += ch.len_utf8();
                        } else {
                            break;
                        }
                    }
                }
                let next_raw = &text[next_start..next_end];
                let next_clean = strip_possessive(next_raw.trim_matches(['\'', '-', '\u{2019}']));
                if next_clean.chars().count() >= 2
                    && next_clean.chars().next().is_some_and(char::is_uppercase)
                    && !stopwords.contains(next_clean)
                {
                    phrase_end = next_end;
                    look = next_end;
                    words_in_phrase += 1;
                } else {
                    break;
                }
            }
            i = phrase_end;

            // Skip bare honorific with no following name (e.g. "Doctor" alone at sentence start)
            if is_honorific && words_in_phrase == 1 {
                continue;
            }
            // Skip isolated single-word mentions at the start of a sentence (too noisy unless seen mid-sentence)
            if words_in_phrase == 1 && at_sentence_start {
                continue;
            }

            let raw_phrase = &text[word_start..phrase_end];
            let label = strip_possessive(raw_phrase.trim_matches(['\'', '-', '\u{2019}']))
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if label.chars().count() < 3 {
                continue;
            }

            // Inspect immediate following word to detect dialogue/action verbs ("Kaladin said", "Elizabeth smiled")
            let mut after_ws = phrase_end;
            while after_ws < bytes.len() && bytes[after_ws].is_ascii_whitespace() {
                after_ws += 1;
            }
            let mut next_tok_end = after_ws;
            while next_tok_end < bytes.len() && bytes[next_tok_end].is_ascii_alphabetic() {
                next_tok_end += 1;
            }
            let next_word = &text[after_ws..next_tok_end];
            let followed_by_action = !next_word.is_empty()
                && dialogue_verbs.contains(next_word.to_ascii_lowercase().as_str());

            // Check preceding preposition ("in Roshar", "to Arrakis", "from Gondor")
            let prev_slice = text[sentence_start..word_start].trim_end();
            let prev_word = prev_slice
                .rsplit_once(char::is_whitespace)
                .map_or(prev_slice, |(_, w)| w);
            let preceded_by_loc_prep = matches!(
                prev_word.to_ascii_lowercase().as_str(),
                "in" | "into" | "across" | "through" | "toward" | "towards" | "inside" | "within"
            );

            let has_place_marker = label
                .split_whitespace()
                .any(|w| place_markers.contains(w.trim_end_matches('.')));

            let occ_start = run.start_pid + char_offset_for_byte(text, word_start);
            let occ_len = label.chars().count().max(1) as i64;

            let entry = stats.entry(label).or_insert_with(|| RawEntityStats {
                occurrences: Vec::new(),
                first_ctx: (text, run.start_pid, sentence_start, phrase_end),
                person_votes: 0,
                term_votes: 0,
            });
            entry.occurrences.push((occ_start, occ_len));
            if is_honorific {
                entry.person_votes += 3;
            }
            if followed_by_action {
                entry.person_votes += 2;
            }
            if words_in_phrase >= 2 && !has_place_marker {
                entry.person_votes += 1;
            }
            if has_place_marker {
                entry.term_votes += 4;
            }
            if preceded_by_loc_prep && words_in_phrase == 1 {
                entry.term_votes += 1;
            }
        }
        if let Some(p) = progress {
            p.inc();
        }
    }

    // Merge unambiguous single-word mentions into their canonical multi-word person name
    // (e.g. "Kaladin" -> "Kaladin Stormblessed" when only one multi-word entity starts/ends with "Kaladin").
    let multi_word_keys: Vec<String> = stats
        .iter()
        .filter(|(k, v)| k.contains(' ') && v.occurrences.len() >= 2)
        .map(|(k, _)| k.clone())
        .collect();
    let single_word_keys: Vec<String> =
        stats.keys().filter(|k| !k.contains(' ')).cloned().collect();

    let mut merge_targets: Vec<(String, String)> = Vec::new();
    for single in single_word_keys {
        let mut matches = multi_word_keys.iter().filter(|multi| {
            multi
                .split_whitespace()
                .any(|part| part.eq_ignore_ascii_case(&single))
        });
        if let Some(first_match) = matches.next()
            && matches.next().is_none()
        {
            // Only fold into person-like multi-word names, not places like "Tower" -> "Dark Tower"
            if let Some(target_stats) = stats.get(first_match)
                && target_stats.person_votes >= target_stats.term_votes
            {
                merge_targets.push((single, first_match.clone()));
            }
        }
    }
    for (single, target) in merge_targets {
        if let Some(single_stats) = stats.remove(&single)
            && let Some(target_stats) = stats.get_mut(&target)
        {
            target_stats.occurrences.extend(single_stats.occurrences);
            target_stats.person_votes += single_stats.person_votes;
            target_stats.term_votes += single_stats.term_votes;
        }
    }

    let min_occ = if runs.iter().map(|r| r.text.len()).sum::<usize>() < 6_000 {
        2usize
    } else {
        3usize
    };

    let mut ranked: Vec<(String, RawEntityStats<'_>)> = stats
        .into_iter()
        .filter(|(_, s)| s.occurrences.len() >= min_occ)
        .collect();
    ranked.sort_by(|a, b| {
        b.1.occurrences
            .len()
            .cmp(&a.1.occurrences.len())
            .then_with(|| a.0.cmp(&b.0))
    });
    ranked.truncate(80);

    ranked
        .into_iter()
        .enumerate()
        .map(|(idx, (label, mut st))| {
            st.occurrences.sort_unstable_by_key(|&(start, _)| start);
            st.occurrences.dedup();
            let has_place = label
                .split_whitespace()
                .any(|w| place_markers.contains(w.trim_end_matches('.')));
            let kind = if !has_place && (st.person_votes > st.term_votes || label.contains(' ')) {
                1 // Person
            } else {
                2 // Term / Place
            };

            let (run_text, run_start_pid, sentence_start, phrase_end) = st.first_ctx;
            let s_start = sentence_start.min(run_text.len());
            let mut trim_start = s_start;
            while trim_start < run_text.len()
                && run_text.as_bytes()[trim_start].is_ascii_whitespace()
            {
                trim_start += 1;
            }
            let s_end = run_text[phrase_end.min(run_text.len())..]
                .find(['.', '!', '?', '\n'])
                .map(|rel| phrase_end + rel + 1)
                .unwrap_or_else(|| (phrase_end + 160).min(run_text.len()));
            let mut end = s_end.min(trim_start + 260).min(run_text.len());
            while end > trim_start && !run_text.is_char_boundary(end) {
                end -= 1;
            }
            let excerpt_slice = &run_text[trim_start.min(end)..end];
            let description = excerpt_slice
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let description = if description.is_empty() {
                format!("Mentioned {} times in this book.", st.occurrences.len())
            } else {
                description
            };
            let excerpt_char_len = excerpt_slice.chars().count() as i64;
            let first_excerpt = if excerpt_char_len >= 8 {
                Some((
                    run_start_pid + char_offset_for_byte(run_text, trim_start),
                    excerpt_char_len,
                ))
            } else {
                None
            };

            XRayEntityInput {
                id: (idx + 1) as i64,
                label,
                kind,
                description,
                occurrences: st.occurrences,
                first_excerpt,
            }
        })
        .collect()
}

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

// ============================================================================
// 4. Kindle Word Wise Sidecar (.kll) & Offline Companion Dictionary (.klld)
// ============================================================================

/// Curated offline Word Wise vocabulary: `(lemma, short_def, pos_type, difficulty)`.
/// - `pos_type`: `1 = noun`, `2 = verb`, `3 = adjective`, `4 = adverb`
/// - `difficulty`: Kindle native Word Wise scale `1..=5` (`1` = rarest/hardest, always shown even
///   at "Fewer Hints"; `5` = accessible literary words shown at "More Hints").
const WORD_WISE_GLOSSARY: &[(&str, &str, i64, i64)] = &[
    ("abate", "become less intense", 2, 3),
    ("abdicate", "give up power or throne", 2, 3),
    ("aberration", "something unusual or unexpected", 1, 2),
    ("abeyance", "temporary pause or suspension", 1, 1),
    ("abhor", "feel intense hatred for", 2, 3),
    ("abject", "extremely bad or degrading", 3, 2),
    ("abjure", "formally give up a belief", 2, 1),
    ("ablution", "ritual washing or cleansing", 1, 2),
    ("abnegation", "self-denial; giving something up", 1, 1),
    ("abominable", "causing moral disgust; very bad", 3, 3),
    ("abrade", "scrape or wear away by friction", 2, 2),
    ("abridge", "shorten without losing the sense", 2, 3),
    ("abscond", "leave hurriedly and secretly", 2, 2),
    ("absolve", "declare free from guilt or blame", 2, 3),
    ("abstain", "restrain oneself from doing something", 2, 4),
    ("abstemious", "moderate in eating and drinking", 3, 1),
    ("abstruse", "difficult to understand", 3, 1),
    ("abyss", "deep or seemingly bottomless chasm", 1, 4),
    ("accede", "agree to a request or demand", 2, 2),
    ("acclaim", "praise enthusiastically and publicly", 2, 4),
    ("accolade", "award or expression of high praise", 1, 3),
    ("accretion", "gradual growth by adding layers", 1, 2),
    ("acerbic", "sharp and biting in tone", 3, 2),
    ("acquiesce", "accept reluctantly without protest", 2, 2),
    ("acrid", "unpleasantly bitter or pungent", 3, 3),
    ("acrimonious", "angry and bitter", 3, 2),
    ("acumen", "ability to make sharp judgments", 1, 2),
    ("acute", "sharp, severe, or keen", 3, 4),
    ("adamant", "refusing to change one's mind", 3, 3),
    ("adept", "very skilled or proficient", 3, 4),
    ("adhere", "stick firmly to a surface or rule", 2, 4),
    ("admonish", "warn or reprimand firmly", 2, 2),
    ("adroit", "clever or skillful in action", 3, 2),
    ("adulation", "excessive admiration or praise", 1, 2),
    ("adulterate", "make impure by adding inferior stuff", 2, 2),
    ("adversary", "opponent in a contest or conflict", 1, 4),
    ("adversity", "difficulties or misfortune", 1, 4),
    ("advocate", "publicly support or recommend", 2, 5),
    ("aesthetic", "concerned with beauty or art", 3, 4),
    ("affable", "friendly, warm, and easy to talk to", 3, 2),
    ("affliction", "cause of pain or suffering", 1, 3),
    ("affluent", "having abundant wealth", 3, 4),
    ("affront", "action or remark causing offense", 1, 3),
    ("aggrandize", "increase power, status, or wealth", 2, 1),
    ("aggravate", "make a problem worse; annoy", 2, 5),
    ("aghast", "filled with horror or shock", 3, 3),
    ("alacrity", "eager and cheerful readiness", 1, 2),
    ("alchemy", "seemingly magical transformation", 1, 4),
    ("alias", "false or assumed identity", 1, 5),
    ("alienate", "cause to feel isolated or estranged", 2, 4),
    ("allay", "diminish or put to rest fear", 2, 2),
    ("allegiance", "loyalty to a person or cause", 1, 4),
    ("allegory", "story with a hidden symbolic meaning", 1, 3),
    ("alleviate", "make suffering or pain less severe", 2, 4),
    ("allocate", "distribute for a particular purpose", 2, 5),
    ("allude", "hint at or mention indirectly", 2, 3),
    ("allure", "power to attract or fascinate", 1, 4),
    ("aloof", "cool, distant, and uninvolved", 3, 3),
    ("altercation", "noisy argument or disagreement", 1, 3),
    ("altruistic", "unselfishly concerned for others", 3, 3),
    ("amalgamate", "combine or unite into one", 2, 2),
    ("amass", "gather together in large amounts", 2, 4),
    ("ambiguous", "open to more than one meaning", 3, 4),
    ("ambivalent", "having mixed or conflicting feelings", 3, 3),
    ("amble", "walk at a slow, relaxed pace", 2, 3),
    ("ameliorate", "make something bad better", 2, 2),
    ("amenable", "open and responsive to suggestion", 3, 2),
    ("amiable", "friendly and pleasant in manner", 3, 3),
    ("amicable", "characterized by friendliness", 3, 3),
    ("amity", "friendly and peaceful relations", 1, 2),
    ("amnesty", "official pardon for offenses", 1, 4),
    ("amorphous", "without a clearly defined shape", 3, 2),
    ("anachronism", "something out of its proper time", 1, 2),
    ("analogy", "comparison showing similarity", 1, 5),
    ("anarchy", "absence of government or order", 1, 4),
    ("anathema", "something intensely disliked", 1, 1),
    ("ancillary", "providing necessary secondary support", 3, 2),
    ("anecdote", "short amusing or interesting story", 1, 4),
    ("anguish", "severe mental or physical pain", 1, 4),
    ("animosity", "strong hostility or resentment", 1, 3),
    ("annals", "historical records year by year", 1, 3),
    ("annex", "add territory or building as extra", 2, 3),
    ("annihilate", "destroy utterly; wipe out", 2, 4),
    ("anomalous", "deviating from what is normal", 3, 2),
    ("anomaly", "something unusual or out of place", 1, 4),
    ("antagonism", "active hostility or opposition", 1, 3),
    ("antecedent", "thing that existed before another", 1, 2),
    ("antediluvian", "ridiculously old-fashioned", 3, 1),
    ("antipathy", "strong dislike or hostility", 1, 2),
    ("antiquated", "old-fashioned or outdated", 3, 3),
    ("antithesis", "exact opposite of something", 1, 2),
    ("apathy", "lack of interest or concern", 1, 4),
    ("aperture", "opening, hole, or gap", 1, 3),
    ("apex", "top or highest point", 1, 4),
    ("aphorism", "short witty statement of truth", 1, 2),
    ("aplomb", "calm self-confidence under pressure", 1, 2),
    ("apocryphal", "of doubtful truth or authenticity", 3, 1),
    ("apotheosis", "highest point or ideal example", 1, 1),
    ("appall", "greatly dismay or horrify", 2, 4),
    ("apparition", "ghost or ghostlike image", 1, 3),
    ("appease", "calm by giving in to demands", 2, 3),
    ("appellation", "identifying name or title", 1, 1),
    ("apposite", "apt and well suited to context", 3, 1),
    (
        "apprehension",
        "anxious fear something bad will happen",
        1,
        3,
    ),
    ("apprise", "inform or tell someone", 2, 2),
    ("approbation", "official approval or praise", 1, 1),
    ("aptitude", "natural ability to do something", 1, 4),
    ("arbiter", "person with power to settle a dispute", 1, 2),
    ("arbitrary", "based on random choice, not reason", 3, 4),
    ("arcane", "understood by few; mysterious", 3, 2),
    ("archaic", "very old or old-fashioned", 3, 3),
    ("archetype", "very typical example or original model", 1, 3),
    ("ardent", "enthusiastic or passionate", 3, 3),
    ("ardor", "great enthusiasm or passion", 1, 2),
    ("arduous", "requiring great effort", 3, 3),
    ("aristocracy", "highest ruling social class", 1, 4),
    ("armistice", "formal agreement to stop fighting", 1, 3),
    ("arrogant", "having an exaggerated sense of worth", 3, 5),
    ("articulate", "express thoughts clearly in words", 2, 5),
    ("artifice", "clever tricks used to deceive", 1, 2),
    ("artisan", "skilled craftsperson making by hand", 1, 4),
    ("ascendancy", "position of power or dominance", 1, 2),
    ("ascetic", "practicing severe self-discipline", 3, 2),
    ("ascribe", "regard something as caused by", 2, 2),
    ("askance", "with an attitude of suspicion", 4, 1),
    ("asperity", "harshness of tone or manner", 1, 1),
    ("aspersion", "attack on someone's reputation", 1, 2),
    ("aspire", "direct hopes toward achieving a goal", 2, 4),
    ("assail", "make a concerted violent attack on", 2, 3),
    ("assent", "expression of approval or agreement", 1, 3),
    ("assertive", "confident and forceful in personality", 3, 5),
    ("assiduous", "showing constant, careful effort", 3, 2),
    ("assuage", "make an unpleasant feeling less intense", 2, 2),
    ("astute", "having sharp judgment; shrewd", 3, 3),
    ("asunder", "apart; into pieces", 4, 2),
    ("atone", "make amends for a wrong", 2, 3),
    ("atrocity", "extremely wicked or cruel act", 1, 4),
    ("atrophy", "gradually decline or waste away", 2, 3),
    ("attenuate", "reduce the force or value of", 2, 2),
    ("audacious", "boldly willing to take risks", 3, 3),
    ("augment", "make greater by adding to it", 2, 3),
    ("augur", "be a sign of a future outcome", 2, 1),
    ("august", "respected and impressive", 3, 2),
    ("auspicious", "giving good signs for future success", 3, 2),
    ("austere", "severe, plain, without luxury", 3, 3),
    ("avarice", "extreme greed for wealth", 1, 2),
    ("avenge", "inflict harm in return for a wrong", 2, 5),
    ("aver", "state or assert to be the case", 2, 1),
    ("averse", "having a strong dislike of", 3, 3),
    ("aversion", "strong dislike or disinclination", 1, 4),
    ("avert", "turn away or prevent from happening", 2, 4),
    ("avid", "showing keen interest or enthusiasm", 3, 4),
    ("avow", "assert or confess openly", 2, 2),
    ("axiom", "self-evident accepted truth", 1, 3),
    ("baleful", "threatening harm; menacing", 3, 2),
    ("banal", "so lacking originality as to be boring", 3, 2),
    ("bane", "cause of great distress or annoyance", 1, 3),
    ("banish", "send someone away officially", 2, 4),
    ("baroque", "highly ornate and extravagant", 3, 3),
    ("barrage", "overwhelming concentrated outpouring", 1, 4),
    ("barren", "too poor to produce life or crops", 3, 4),
    ("bastion", "stronghold defending a place or idea", 1, 3),
    ("beguile", "charm or enchant, often deceptively", 2, 2),
    ("behemoth", "huge or monstrous creature or thing", 1, 3),
    ("beholden", "owing thanks or duty to someone", 3, 2),
    ("belabor", "argue or explain in excessive detail", 2, 2),
    ("beleaguer", "beset with difficulties; besiege", 2, 2),
    ("belie", "fail to give a true impression of", 2, 2),
    ("belittle", "make someone seem less important", 2, 4),
    ("bellicose", "eager to fight or argue", 3, 2),
    ("belligerent", "hostile and aggressive", 3, 3),
    ("bemoan", "express discontent or sorrow over", 2, 3),
    ("benediction", "utterance of a blessing", 1, 2),
    ("benefactor", "person who gives money or help", 1, 4),
    ("benevolent", "kind and generous", 3, 3),
    ("benign", "gentle, kindly, and harmless", 3, 4),
    ("bequeath", "leave property to someone by will", 2, 2),
    ("berate", "scold or criticize angrily", 2, 3),
    ("bereft", "deprived of or lacking something", 3, 2),
    ("beseech", "ask urgently and fervently", 2, 2),
    ("besiege", "surround with armed forces or requests", 2, 4),
    ("besmirch", "damage the reputation of", 2, 2),
    ("bestow", "confer or present an honor or gift", 2, 3),
    ("betroth", "formally engage to be married", 2, 2),
    ("bewilder", "cause to become perplexed or confused", 2, 4),
    ("blanch", "grow pale from shock or fear", 2, 2),
    ("blandishment", "flattering statement to persuade", 1, 1),
    ("blasphemy", "irreverent talk about sacred things", 1, 3),
    ("blatant", "done openly and unashamedly", 3, 4),
    ("bleak", "cold, miserable, and without hope", 3, 5),
    ("blight", "thing that spoils or damages", 1, 3),
    ("blithe", "showing casual, cheerful indifference", 3, 2),
    ("boisterous", "noisy, energetic, and cheerful", 3, 3),
    ("bolster", "support or strengthen", 2, 4),
    ("bombastic", "high-sounding but with little meaning", 3, 2),
    ("boon", "thing that is helpful or beneficial", 1, 3),
    ("boorish", "rough and bad-mannered", 3, 2),
    ("bourgeois", "conventional middle-class attitudes", 3, 3),
    ("brazen", "bold and without shame", 3, 3),
    ("breach", "act of breaking a rule or wall", 1, 4),
    ("brevity", "concise and exact use of words", 1, 3),
    ("brusque", "abrupt or offhand in speech", 3, 2),
    ("bucolic", "relating to pleasant countryside", 3, 2),
    ("bulwark", "defensive wall or strong support", 1, 2),
    ("burgeon", "begin to grow or increase rapidly", 2, 2),
    ("burnish", "polish by rubbing; enhance luster", 2, 2),
    ("cabal", "secret political clique or faction", 1, 2),
    ("cacophony", "harsh, discordant mixture of sounds", 1, 2),
    ("cadence", "rhythmic rise and fall of voice", 1, 3),
    ("cajole", "persuade by flattery or coaxing", 2, 2),
    ("calamity", "event causing great sudden damage", 1, 4),
    ("callous", "insensitive and uncaring", 3, 3),
    ("calumny", "false statement to damage reputation", 1, 1),
    ("candor", "quality of being open and honest", 1, 3),
    ("canny", "having sharp judgment; shrewd", 3, 2),
    ("cantankerous", "bad-tempered and argumentative", 3, 2),
    ("capacious", "having a lot of space; roomy", 3, 2),
    ("capitulate", "cease to resist; surrender", 2, 2),
    ("capricious", "changing mood suddenly", 3, 2),
    ("captious", "tending to find petty faults", 3, 1),
    ("caricature", "exaggerated comic portrait", 1, 4),
    ("carnage", "killing of a large number of people", 1, 4),
    ("carouse", "drink and celebrate noisily", 2, 2),
    ("castigate", "criticize or punish severely", 2, 1),
    ("cataclysm", "large-scale violent upheaval", 1, 3),
    ("catalyst", "thing that triggers rapid change", 1, 4),
    ("catharsis", "release of strong pent-up emotions", 1, 3),
    ("caustic", "bitterly sarcastic or corrosive", 3, 2),
    ("cavalier", "showing lack of proper concern", 3, 2),
    ("caveat", "warning or condition to consider", 1, 3),
    ("cavil", "make petty or unnecessary objections", 2, 1),
    ("celerity", "swiftness of movement", 1, 1),
    ("censure", "express severe disapproval of", 2, 2),
    ("chagrin", "distress or embarrassment at failure", 1, 2),
    ("charlatan", "person falsely claiming special skill", 1, 2),
    ("chasm", "deep fissure or profound difference", 1, 4),
    ("chastise", "rebuke or reprimand severely", 2, 3),
    ("chicanery", "trickery or deception", 1, 1),
    ("chide", "scold or rebuke mildly", 2, 2),
    ("chimera", "hoped-for thing that is impossible", 1, 2),
    ("chivalry", "courteous, gallant, honorable conduct", 1, 4),
    ("choleric", "bad-tempered or easily angered", 3, 1),
    ("chronic", "persisting for a long time", 3, 5),
    (
        "circumlocution",
        "using many words where few would do",
        1,
        1,
    ),
    ("circumscribe", "restrict within limits", 2, 2),
    ("circumspect", "cautious and unwilling to take risks", 3, 2),
    ("circumvent", "find a way around an obstacle", 2, 3),
    ("citadel", "fortress protecting a city", 1, 4),
    ("clamor", "loud and confused noise or outcry", 1, 3),
    ("clandestine", "kept secret or done secretly", 3, 3),
    ("clemency", "mercy or leniency toward an offender", 1, 2),
    ("coalesce", "come together to form one whole", 2, 2),
    ("coerce", "persuade using force or threats", 2, 4),
    ("cogent", "clear, logical, and convincing", 3, 2),
    ("cognizant", "having knowledge or awareness of", 3, 2),
    ("coherent", "logical and consistent", 3, 5),
    ("cohesion", "action of forming a united whole", 1, 4),
    ("colloquial", "used in ordinary informal conversation", 3, 3),
    ("collusion", "secret illegal cooperation", 1, 3),
    ("comely", "pleasant to look at; attractive", 3, 2),
    ("commensurate", "corresponding in size or degree", 3, 2),
    ("commiserate", "express sympathy and pity", 2, 2),
    ("commodious", "roomy and comfortable", 3, 2),
    ("compendium", "collection of concise detailed info", 1, 2),
    ("complacent", "self-satisfied and unconcerned", 3, 3),
    ("complaisant", "willing to please others eagerly", 3, 1),
    ("complicity", "involvement in a wrongful act", 1, 3),
    (
        "compunction",
        "feeling of guilt preventing wrongdoing",
        1,
        2,
    ),
    ("concede", "admit something is true after resistance", 2, 4),
    ("conciliatory", "intended to placate or make peace", 3, 2),
    ("concise", "giving much info in few words", 3, 5),
    ("conclave", "private or secret meeting", 1, 2),
    ("concord", "agreement or harmony between people", 1, 2),
    ("concur", "be of the same opinion; agree", 2, 3),
    ("condescend", "show feelings of superiority", 2, 3),
    ("condone", "accept or overlook wrong behavior", 2, 4),
    ("conducive", "helping produce a good outcome", 3, 3),
    ("conflagration", "large destructive fire", 1, 2),
    ("confluence", "junction where rivers or forces meet", 1, 2),
    ("confound", "cause surprise or confusion in", 2, 3),
    ("congeal", "solidify or thicken, especially cold", 2, 3),
    ("congenial", "pleasant because sharing interests", 3, 2),
    ("conjecture", "opinion formed on incomplete info", 1, 3),
    ("conjure", "summon or bring to mind as if magic", 2, 4),
    ("connive", "secretly allow or plot wrongdoing", 2, 2),
    ("connoisseur", "expert judge in matters of taste", 1, 3),
    ("consecrate", "make or declare sacred", 2, 2),
    ("consensus", "general agreement among a group", 1, 5),
    ("consternation", "feelings of anxiety or dismay", 1, 2),
    ("constrain", "severely restrict the scope of", 2, 4),
    ("construe", "interpret in a particular way", 2, 2),
    ("consummate", "showing supreme skill; complete", 3, 2),
    ("contempt", "feeling that something is worthless", 1, 5),
    ("contentious", "causing or likely to cause argument", 3, 3),
    ("contiguous", "sharing a common border; touching", 3, 2),
    ("contingency", "future event that is possible", 1, 4),
    ("contrite", "feeling deep regret or guilt", 3, 2),
    ("contrived", "deliberately created; artificial", 3, 3),
    ("contumacious", "stubbornly disobedient to authority", 3, 1),
    ("conundrum", "confusing and difficult problem", 1, 3),
    ("convalesce", "recover health after illness", 2, 2),
    ("convene", "come or bring together for a meeting", 2, 4),
    ("convivial", "friendly, lively, and enjoyable", 3, 2),
    ("convoluted", "extremely complex and hard to follow", 3, 3),
    ("copious", "abundant in quantity", 3, 3),
    ("coquette", "person who flirts playfully", 1, 2),
    ("cordial", "warm and friendly", 3, 3),
    ("corollary", "direct natural consequence or result", 1, 2),
    ("corporeal", "relating to a physical body", 3, 2),
    ("corroborate", "confirm or give support to a claim", 2, 3),
    ("corrosive", "tending to eat away or destroy", 3, 4),
    (
        "cosmopolitan",
        "familiar with many countries/cultures",
        3,
        4,
    ),
    ("countenance", "person's face or facial expression", 1, 2),
    ("coup", "sudden seizure of power or triumph", 1, 4),
    ("covenant", "formal solemn agreement or pledge", 1, 3),
    ("covert", "not openly acknowledged; secret", 3, 4),
    ("covet", "yearn to possess something of another's", 2, 3),
    ("cower", "crouch down in fear", 2, 4),
    ("craven", "contemptibly lacking in courage", 3, 2),
    ("credence", "belief in or acceptance as true", 1, 2),
    ("credulous", "too ready to believe things", 3, 2),
    ("creed", "system of beliefs or principles", 1, 4),
    ("crescendo", "gradual increase in loudness/force", 1, 4),
    ("crestfallen", "sad and disappointed", 3, 3),
    ("cryptic", "having a hidden or obscure meaning", 3, 3),
    ("culminate", "reach a climax or highest point", 2, 4),
    ("culpable", "deserving blame for a wrong", 3, 2),
    ("cumbersome", "large, heavy, and hard to manage", 3, 4),
    ("cupidity", "greed for money or possessions", 1, 1),
    ("curmudgeon", "bad-tempered, stubborn older person", 1, 2),
    ("cursory", "hasty and not thorough", 3, 2),
    ("curtail", "reduce in extent or cut short", 2, 3),
    ("cynical", "distrustful of human sincerity", 3, 5),
    ("daunt", "make someone feel intimidated", 2, 3),
    ("dearth", "a scarcity or lack of something", 1, 2),
    ("debacle", "sudden ignominious failure; fiasco", 1, 3),
    ("debase", "reduce in quality, value, or dignity", 2, 2),
    ("debilitate", "make someone very weak", 2, 3),
    ("debonair", "confident, stylish, and charming", 3, 2),
    ("decadent", "luxuriously self-indulgent; declining", 3, 3),
    ("decimate", "destroy a large proportion of", 2, 4),
    ("decorum", "behavior in keeping with good taste", 1, 2),
    ("decree", "official order with force of law", 1, 4),
    ("decrepit", "worn out or ruined by age/neglect", 3, 3),
    ("decry", "publicly denounce or criticize", 2, 2),
    ("deference", "humble submission and respect", 1, 2),
    ("defiant", "showing bold disobedience", 3, 5),
    ("defile", "spoil the purity or sacredness of", 2, 3),
    ("deft", "neatly skillful and quick in movement", 3, 3),
    ("defunct", "no longer existing or functioning", 3, 3),
    (
        "degenerate",
        "decline or deteriorate physically/morally",
        2,
        4,
    ),
    ("deign", "do something considered beneath oneself", 2, 2),
    ("dejected", "sad and depressed; dispirited", 3, 3),
    ("deleterious", "causing harm or damage", 3, 1),
    ("deliberate", "done consciously and intentionally", 3, 5),
    ("delineate", "describe or portray precisely", 2, 2),
    ("deluge", "severe flood or overwhelming amount", 1, 3),
    ("demagogue", "leader appealing to popular prejudice", 1, 2),
    ("demeanor", "outward behavior or bearing", 1, 4),
    ("demise", "person's death or end of something", 1, 4),
    ("demure", "reserved, modest, and shy", 3, 2),
    ("denigrate", "criticize unfairly; disparage", 2, 2),
    ("denizen", "inhabitant or occupant of a place", 1, 2),
    ("denouement", "final outcome of a story's plot", 1, 2),
    ("denounce", "publicly declare to be wrong", 2, 4),
    ("depict", "show or represent by art or words", 2, 5),
    ("deplore", "feel or express strong disapproval", 2, 3),
    ("depravity", "moral corruption; wickedness", 1, 2),
    ("deprecate", "express disapproval of", 2, 2),
    ("deride", "express contempt for; ridicule", 2, 2),
    ("derision", "contemptuous ridicule or mockery", 1, 2),
    ("derogatory", "showing a disrespectful attitude", 3, 4),
    ("desecrate", "treat a sacred place disrespectfully", 2, 3),
    ("desiccated", "completely dried out; lacking vitality", 3, 2),
    ("desolate", "bleak, empty, and miserably lonely", 3, 4),
    ("despicable", "deserving hatred and contempt", 3, 4),
    ("despondent", "in low spirits from loss of hope", 3, 3),
    ("despot", "ruler with absolute cruel power", 1, 3),
    ("destitute", "without basic necessities of life", 3, 3),
    ("desultory", "lacking a plan, purpose, or enthusiasm", 3, 1),
    ("deter", "discourage someone from doing something", 2, 5),
    ("detrimental", "tending to cause harm", 3, 4),
    ("devious", "showing skillful use of underhand tactics", 3, 4),
    ("devoid", "entirely lacking or free from", 3, 4),
    ("devout", "having deep religious commitment", 3, 4),
    (
        "diabolical",
        "disgracefully bad; characteristic of devil",
        3,
        3,
    ),
    ("diaphanous", "light, delicate, and translucent", 3, 1),
    ("diatribe", "forceful bitter verbal attack", 1, 2),
    ("dichotomy", "contrast between two opposing things", 1, 3),
    ("didactic", "intended to teach or preach", 3, 2),
    ("diffident", "modest or shy from low confidence", 3, 2),
    ("digress", "leave the main subject temporarily", 2, 3),
    ("dilapidated", "in a state of disrepair or ruin", 3, 3),
    ("dilatory", "slow to act; causing delay", 3, 1),
    ("diligent", "having steady, careful effort", 3, 4),
    ("diminutive", "extremely or unusually small", 3, 3),
    ("dirge", "mournful song for the dead", 1, 2),
    ("disaffected", "dissatisfied with those in authority", 3, 2),
    ("disarray", "state of disorganization or untidiness", 1, 4),
    ("disavow", "deny any responsibility or support for", 2, 2),
    ("discern", "perceive or recognize clearly", 2, 3),
    ("discomfit", "make someone feel uneasy or embarrassed", 2, 2),
    ("disconcert", "disturb the composure of; unsettle", 2, 3),
    ("discord", "disagreement or lack of harmony", 1, 4),
    ("discourse", "written or spoken communication/debate", 1, 4),
    ("discreet", "careful to avoid attracting attention", 3, 4),
    (
        "discrepancy",
        "illogical difference between two facts",
        1,
        4,
    ),
    ("discretion", "freedom to decide; careful judgment", 1, 4),
    ("disdain", "feeling someone is unworthy of respect", 1, 4),
    ("disgruntled", "angry or dissatisfied", 3, 4),
    ("disingenuous", "not candid or sincere; pretending", 3, 2),
    ("dismal", "depressing, dreary, or very poor", 3, 4),
    ("dismay", "consternation and distress", 1, 4),
    ("disparage", "regard or represent as of little worth", 2, 2),
    ("disparate", "fundamentally different in kind", 3, 2),
    ("disparity", "great difference or inequality", 1, 4),
    ("dispassionate", "not influenced by strong emotion", 3, 3),
    ("dispel", "make a doubt or feeling disappear", 2, 4),
    ("dispense", "distribute or manage without", 2, 4),
    ("disperse", "distribute or spread over a wide area", 2, 4),
    ("disposition", "person's inherent qualities of mind", 1, 4),
    ("disquiet", "feeling of anxiety or worry", 1, 3),
    ("dissemble", "conceal true motives or feelings", 2, 1),
    ("disseminate", "spread information widely", 2, 3),
    ("dissent", "hold opinions different from official", 2, 4),
    ("dissipate", "disperse or scatter; squander", 2, 3),
    ("dissolute", "lax in morals; overindulgent", 3, 2),
    ("dissonance", "lack of harmony among sounds or ideas", 1, 3),
    ("dissuade", "persuade someone not to do something", 2, 4),
    ("distend", "swell or cause to swell by pressure", 2, 2),
    ("diurnal", "of or during the daytime", 3, 2),
    ("diverge", "separate and go in different directions", 2, 4),
    ("divulge", "make known private or secret info", 2, 3),
    ("docile", "ready to accept control; submissive", 3, 3),
    ("doctrine", "set of beliefs taught by a group", 1, 4),
    ("dogged", "showing tenacity and grim persistence", 3, 3),
    ("dogmatic", "inclined to lay down principles as truth", 3, 3),
    ("doleful", "expressing sorrow; mournful", 3, 2),
    ("dolorous", "feeling or expressing great sorrow", 3, 1),
    ("dormant", "temporarily inactive or asleep", 3, 4),
    ("dour", "relentlessly severe, stern, or gloomy", 3, 2),
    ("draconian", "excessively harsh and severe", 3, 3),
    ("droll", "curious or unusual in an amusing way", 3, 2),
    ("dubious", "hesitating or doubting; not reliable", 3, 4),
    ("duplicity", "deceitfulness; double-dealing", 1, 2),
    ("duress", "threats or constraints used to force", 1, 3),
    ("dwindle", "diminish gradually in size or amount", 2, 4),
    ("earnest", "resulting from sincere conviction", 3, 4),
    ("ebullient", "cheerful and full of energy", 3, 2),
    ("eccentric", "unconventional and slightly strange", 3, 4),
    ("eclectic", "drawn from many diverse sources", 3, 3),
    ("eclipse", "obscure or surpass in importance", 2, 5),
    ("edifice", "a large, imposing building", 1, 3),
    ("edify", "instruct or improve morally/mentally", 2, 2),
    ("efface", "erase a mark from a surface", 2, 2),
    ("effervescent", "vivacious and enthusiastic; fizzy", 3, 2),
    (
        "efficacious",
        "effective at producing the intended result",
        3,
        2,
    ),
    ("effigy", "sculpture or model of a person", 1, 3),
    ("effrontery", "insolent or impertinent behavior", 1, 1),
    (
        "effusive",
        "expressing gratitude/pleasure unrestrainedly",
        3,
        2,
    ),
    ("egalitarian", "believing all people are equal", 3, 3),
    ("egregious", "shockingly bad", 3, 2),
    ("elated", "ecstatically happy", 3, 4),
    ("elegy", "poem of serious reflection or lament", 1, 2),
    ("elicit", "draw out a response or reaction", 2, 4),
    ("eloquent", "fluent and persuasive in speech", 3, 4),
    ("elucidate", "make clear; explain", 2, 2),
    ("elusive", "difficult to find, catch, or achieve", 3, 4),
    ("emaciated", "abnormally thin or weak", 3, 3),
    ("emanate", "issue or spread out from a source", 2, 3),
    ("emancipate", "set free from legal or social limits", 2, 3),
    ("embellish", "make more attractive by adding detail", 2, 3),
    ("embezzle", "steal money placed in one's trust", 2, 4),
    ("embolden", "give someone courage or confidence", 2, 4),
    ("embroil", "involve deeply in conflict or argument", 2, 3),
    ("emend", "make corrections to a text", 2, 1),
    ("eminent", "famous and respected within a sphere", 3, 3),
    ("emissary", "person sent on a special mission", 1, 3),
    ("empathy", "ability to understand another's feelings", 1, 5),
    ("empirical", "based on observation or experience", 3, 3),
    ("emulate", "match or surpass by imitation", 2, 4),
    ("enamored", "filled with love or admiration for", 3, 3),
    ("enclave", "distinct territory enclosed in another", 1, 3),
    ("encomium", "speech or piece of high praise", 1, 1),
    ("encompass", "surround and hold within; include", 2, 5),
    ("encroach", "intrude gradually on territory/rights", 2, 3),
    ("encumber", "restrict or burden so movement is hard", 2, 3),
    ("endemic", "regularly found among particular people", 3, 3),
    ("endow", "provide with a quality or income", 2, 4),
    ("enervate", "drain of energy or vitality", 2, 1),
    ("engender", "cause or give rise to a feeling", 2, 2),
    ("engross", "absorb all the attention of", 2, 4),
    ("enigma", "person or thing that is mysterious", 1, 4),
    ("enigmatic", "mysterious and hard to interpret", 3, 3),
    ("enmity", "state of active opposition or hostility", 1, 3),
    ("ennui", "feeling of listlessness and boredom", 1, 2),
    ("enormity", "extreme scale of something bad", 1, 3),
    ("ensconce", "establish or settle comfortably", 2, 2),
    ("ensue", "happen or occur afterward as a result", 2, 4),
    ("enthrall", "capture the fascinated attention of", 2, 3),
    ("entice", "attract or tempt by offering pleasure", 2, 4),
    ("entreat", "ask someone earnestly or anxiously", 2, 2),
    ("entrench", "establish an attitude firmly", 2, 3),
    ("ephemeral", "lasting for a very short time", 3, 2),
    ("epicure", "person who enjoys fine food and drink", 1, 2),
    ("epigram", "concise witty saying or remark", 1, 2),
    ("epiphany", "moment of sudden profound realization", 1, 4),
    ("epitaph", "phrase written in memory of the dead", 1, 3),
    ("epithet", "descriptive phrase or term of abuse", 1, 2),
    ("epitome", "person or thing that is a perfect example", 1, 3),
    ("equanimity", "calmness and composure under stress", 1, 2),
    ("equitable", "fair and impartial", 3, 3),
    ("equivocal", "open to more than one meaning", 3, 2),
    ("equivocate", "use ambiguous language to hide truth", 2, 2),
    ("eradicate", "destroy completely; put an end to", 2, 4),
    ("erratic", "not even or regular; unpredictable", 3, 4),
    ("erroneous", "wrong; incorrect", 3, 3),
    ("erstwhile", "former; of times past", 3, 1),
    ("erudite", "having great scholarly knowledge", 3, 2),
    ("eschew", "deliberately avoid using or doing", 2, 2),
    ("esoteric", "understood by only a small group", 3, 2),
    ("espouse", "adopt or support a cause or belief", 2, 2),
    ("estranged", "no longer close or affectionate", 3, 4),
    ("ethereal", "extremely delicate and light; heavenly", 3, 3),
    ("eulogy", "speech praising someone who died", 1, 4),
    ("euphemism", "mild word used for a harsh one", 1, 4),
    ("euphoria", "feeling of intense excitement and joy", 1, 4),
    ("evanescent", "soon passing out of sight or memory", 3, 1),
    ("evasive", "tending to avoid commitment or truth", 3, 4),
    ("evince", "reveal the presence of a quality", 2, 1),
    ("evoke", "bring or recall to the conscious mind", 2, 4),
    ("exacerbate", "make a bad problem worse", 2, 3),
    ("exacting", "making great demands on skill/care", 3, 3),
    ("exalt", "hold in very high regard; praise", 2, 3),
    ("exasperate", "irritate intensely; infuriate", 2, 4),
    ("excoriate", "criticize severely", 2, 1),
    ("excruciating", "intensely painful", 3, 5),
    ("exculpate", "clear someone from guilt or blame", 2, 1),
    ("execrable", "extremely bad or unpleasant", 3, 1),
    ("exemplary", "serving as a desirable model", 3, 4),
    ("exhort", "strongly encourage or urge someone", 2, 2),
    ("exigent", "pressing; demanding immediate action", 3, 1),
    ("exonerate", "absolve from blame for wrongdoing", 2, 3),
    ("exorbitant", "unreasonably high in price or amount", 3, 3),
    ("expatriate", "person living outside native country", 1, 4),
    ("expedient", "convenient and practical, though unfair", 3, 2),
    ("expedite", "make an action happen sooner", 2, 4),
    ("expiate", "atone for guilt or sin", 2, 1),
    ("explicit", "stated clearly and in detail", 3, 5),
    ("expound", "present and explain in detail", 2, 2),
    ("expunge", "erase or remove completely", 2, 2),
    ("extant", "still in existence; surviving", 3, 2),
    ("extemporaneous", "spoken or done without preparation", 3, 2),
    ("extenuate", "make guilt or offense seem less", 2, 2),
    ("extol", "praise enthusiastically", 2, 2),
    ("extort", "obtain by force or threats", 2, 4),
    ("extraneous", "irrelevant or unrelated to the subject", 3, 3),
    ("extricate", "free someone from a constraint", 2, 3),
    (
        "exuberant",
        "filled with lively energy and excitement",
        3,
        4,
    ),
    ("exude", "display an emotion or quality strongly", 2, 4),
    ("facade", "deceptive outward appearance or front", 1, 4),
    ("facetious", "treating serious issues with humor", 3, 2),
    ("facile", "ignoring true complexities; superficial", 3, 2),
    ("faction", "small organized dissenting group", 1, 4),
    ("fallacious", "based on a mistaken belief", 3, 2),
    ("fallacy", "mistaken belief or unsound argument", 1, 4),
    ("fallible", "capable of making mistakes", 3, 3),
    ("falter", "start to lose strength or momentum", 2, 4),
    ("fanatic", "person filled with excessive zeal", 1, 4),
    ("fastidious", "very attentive to small details", 3, 2),
    ("fathom", "understand after much thought", 2, 4),
    ("fatuous", "silly and pointless", 3, 1),
    ("fawning", "displaying exaggerated flattery", 3, 2),
    ("fealty", "sworn loyalty to a lord or cause", 1, 2),
    ("feasible", "possible to do easily or conveniently", 3, 5),
    (
        "feckless",
        "lacking strength of character; ineffective",
        3,
        1,
    ),
    ("fecund", "fertile; producing abundant new ideas", 3, 1),
    ("feign", "pretend to be affected by", 2, 3),
    ("feint", "deceptive or pretended blow or move", 1, 3),
    ("felicitous", "well chosen or suited to circumstances", 3, 2),
    ("felicity", "intense happiness or apt expression", 1, 2),
    ("fervent", "having passionate intensity", 3, 3),
    ("fervor", "intense and passionate feeling", 1, 3),
    ("fester", "become worse or more intense", 2, 4),
    ("fetid", "smelling extremely unpleasant", 3, 2),
    ("fetter", "restrain with chains or limits", 2, 2),
    ("fiasco", "complete ludicrous failure", 1, 4),
    ("fiat", "formal authorization or arbitrary order", 1, 2),
    ("fickle", "changing frequently in loyalties", 3, 4),
    ("fidelity", "faithfulness to a person or cause", 1, 4),
    ("filial", "relating to a son or daughter", 3, 2),
    ("finesse", "intricate and refined delicacy", 1, 4),
    ("flagrant", "openly and shockingly wrong", 3, 3),
    ("flamboyant", "tending to attract attention boldly", 3, 4),
    ("flaunt", "display ostentatiously to provoke", 2, 4),
    ("flippant", "not showing a serious attitude", 3, 3),
    ("florid", "elaborately ornate or rosy-faced", 3, 2),
    ("flounder", "struggle helplessly in confusion", 2, 4),
    ("flout", "openly disregard a rule or law", 2, 3),
    ("fluctuate", "rise and fall irregularly", 2, 5),
    ("foible", "minor weakness or eccentricity", 1, 2),
    ("foment", "instigate or stir up unrest", 2, 2),
    ("forbear", "politely or patiently restrain oneself", 2, 2),
    (
        "forbidding",
        "unfriendly or threatening in appearance",
        3,
        4,
    ),
    ("foreboding", "fearful apprehension of future evil", 1, 3),
    ("forlorn", "pitifully sad and lonely", 3, 3),
    (
        "formidable",
        "inspiring fear or respect through power",
        3,
        4,
    ),
    ("forsake", "abandon or give up completely", 2, 3),
    ("forte", "thing at which someone excels", 1, 4),
    ("forthright", "direct and outspoken", 3, 3),
    ("fortitude", "courage in pain or adversity", 1, 3),
    ("fortuitous", "happening by lucky chance", 3, 2),
    ("fractious", "irritable and hard to control", 3, 2),
    ("fraught", "filled with or likely to cause anxiety", 3, 3),
    ("frenetic", "fast and energetic in a wild way", 3, 3),
    ("frivolous", "not having any serious purpose", 3, 4),
    ("frugal", "sparing or economical with money", 3, 4),
    ("fulminate", "express vehement protest", 2, 1),
    ("fulsome", "complimentary to an excessive degree", 3, 2),
    ("furtive", "attempting to avoid notice; sneaky", 3, 3),
    ("futile", "incapable of producing any useful result", 3, 4),
    ("gainsay", "deny or contradict a fact", 2, 1),
    ("gallant", "brave, heroic, and politely attentive", 3, 4),
    ("galvanize", "shock or excite into taking action", 2, 3),
    ("gambit", "calculated opening move or tactic", 1, 3),
    ("garish", "obtrusively bright and showy", 3, 3),
    ("garner", "gather or collect information/support", 2, 3),
    ("garrulous", "excessively talkative", 3, 2),
    ("gauche", "lacking ease or grace; awkward", 3, 2),
    ("gaunt", "lean and haggard from hunger/age", 3, 4),
    ("genial", "friendly and cheerful", 3, 3),
    ("genteel", "polite, refined, or respectable", 3, 3),
    ("germane", "relevant to a subject under review", 3, 2),
    ("ghastly", "causing great horror or fear", 3, 4),
    ("gibe", "insulting or mocking remark", 1, 2),
    ("glib", "fluent and voluble but insincere", 3, 2),
    ("gloat", "dwell on one's success smugly", 2, 4),
    ("gluttony", "habitual greed or excess in eating", 1, 4),
    ("goad", "provoke or annoy to stimulate action", 2, 3),
    ("gossamer", "used to refer to something very light", 3, 2),
    ("grandiloquent", "pompous or extravagant in speech", 3, 1),
    ("grandiose", "impressive or magnificent in style", 3, 3),
    ("gratuitous", "uncalled for; lacking good reason", 3, 3),
    ("gregarious", "fond of company; sociable", 3, 3),
    ("grievance", "real or imagined cause for complaint", 1, 4),
    ("grimace", "twisted expression of disgust or pain", 1, 4),
    ("grotesque", "comically or repulsively ugly", 3, 4),
    ("grovel", "lie or crawl abjectly to beg favor", 2, 3),
    ("guile", "sly or cunning intelligence", 1, 2),
    ("guileless", "devoid of deceit; innocent", 3, 2),
    ("gullible", "easily persuaded to believe something", 3, 5),
    ("hackneyed", "lacking significance from overuse", 3, 2),
    ("haggard", "looking exhausted and unwell", 3, 4),
    ("halcyon", "peacefully happy and idyllic", 3, 1),
    ("hallowed", "made holy; greatly revered", 3, 3),
    ("hapless", "unfortunate; unlucky", 3, 3),
    ("harangue", "a long, aggressive speech", 1, 2),
    (
        "harbinger",
        "person or thing announcing what's to come",
        1,
        2,
    ),
    ("haughty", "arrogantly superior and disdainful", 3, 3),
    ("havoc", "widespread destruction or chaos", 1, 5),
    ("hedonism", "pursuit of pleasure as highest good", 1, 3),
    ("heed", "pay close attention to", 2, 4),
    ("hegemony", "dominance by one group over others", 1, 2),
    ("heinous", "utterly odious or wicked", 3, 3),
    ("herald", "be a sign that something is approaching", 2, 3),
    ("heresy", "belief at odds with accepted doctrine", 1, 3),
    ("heretic", "person holding unorthodox beliefs", 1, 3),
    ("hermetic", "airtight; insulated from outside", 3, 2),
    ("heterogeneous", "diverse in character or content", 3, 3),
    ("hiatus", "pause or gap in a sequence", 1, 4),
    ("hierarchy", "system ranking people by authority", 1, 5),
    ("hinder", "create difficulties causing delay", 2, 5),
    ("histrionic", "overly theatrical or melodramatic", 3, 2),
    ("hoary", "gray or white with age; ancient", 3, 1),
    ("homage", "special honor or respect shown publicly", 1, 4),
    ("homogeneous", "of the same kind; alike", 3, 3),
    ("hubris", "excessive pride or self-confidence", 1, 3),
    ("humdrum", "lacking excitement; dull", 3, 3),
    ("hypocrisy", "claiming virtues one does not have", 1, 5),
    ("iconoclast", "one who attacks cherished traditions", 1, 2),
    (
        "idiosyncrasy",
        "quirky habit peculiar to an individual",
        1,
        2,
    ),
    ("idyllic", "extremely happy, peaceful, picturesque", 3, 3),
    ("ignoble", "not honorable in character or purpose", 3, 2),
    ("ignominious", "deserving public disgrace or shame", 3, 1),
    ("ignominy", "public shame or disgrace", 1, 2),
    ("illicit", "forbidden by law, rules, or custom", 3, 4),
    ("imbibe", "drink alcohol or absorb ideas", 2, 2),
    ("imbroglio", "extremely confused or tangled situation", 1, 1),
    ("imbue", "inspire or permeate with a quality", 2, 2),
    ("immaculate", "perfectly clean, neat, or tidy", 3, 4),
    ("imminent", "about to happen very soon", 3, 4),
    ("immutable", "unchanging over time", 3, 3),
    ("impair", "weaken or damage something", 2, 4),
    ("impartial", "treating all rivals or sides equally", 3, 4),
    ("impasse", "situation where no progress is possible", 1, 3),
    ("impassive", "not feeling or showing emotion", 3, 3),
    ("impeach", "call into question or charge officially", 2, 4),
    ("impeccable", "in accordance with highest standards", 3, 4),
    ("impecunious", "having little or no money", 3, 1),
    ("impede", "delay or prevent by obstructing", 2, 4),
    ("impending", "about to happen; looming", 3, 4),
    ("imperious", "arrogantly domineering", 3, 2),
    ("impermeable", "not allowing fluid to pass through", 3, 3),
    ("impertinent", "not showing proper respect; rude", 3, 3),
    ("imperturbable", "unable to be upset or excited; calm", 3, 2),
    ("impervious", "unable to be affected by", 3, 3),
    ("impetuous", "acting quickly without thought", 3, 3),
    ("impetus", "force that makes something happen", 1, 3),
    ("impious", "showing lack of respect for religion", 3, 2),
    ("implacable", "unable to be calmed or appeased", 3, 2),
    ("implausible", "not seeming reasonable or probable", 3, 4),
    ("implicit", "implied though not plainly expressed", 3, 4),
    ("implore", "beg someone earnestly or desperately", 2, 4),
    ("importune", "harass someone persistently for favors", 2, 1),
    ("imposing", "grand and impressive in appearance", 3, 4),
    ("impoverish", "make poor or exhaust strength of", 2, 4),
    ("imprecate", "utter a curse against", 2, 1),
    ("impregnable", "unable to be captured or broken into", 3, 3),
    ("impromptu", "done without being planned or rehearsed", 3, 4),
    ("improvident", "not providing for future needs", 3, 2),
    ("impudent", "not showing due respect; cheeky", 3, 2),
    ("impugn", "dispute the truth or honesty of", 2, 2),
    ("impunity", "exemption from punishment or harm", 1, 2),
    ("impute", "attribute an action to a source", 2, 2),
    ("inane", "silly, stupid, or lacking sense", 3, 2),
    (
        "inauspicious",
        "not conducive to success; unpromising",
        3,
        2,
    ),
    ("incandescent", "emitting light from heat; passionate", 3, 3),
    ("incantation", "series of words said as a magic spell", 1, 4),
    ("incapacitate", "prevent from functioning normally", 2, 4),
    ("incarcerate", "imprison or confine", 2, 4),
    (
        "incendiary",
        "designed to cause fires or stir conflict",
        3,
        3,
    ),
    ("incense", "make very angry", 2, 3),
    ("incessant", "continuing without pause", 3, 4),
    ("inchoate", "just begun; not fully formed", 3, 1),
    ("incipient", "in an initial stage; beginning", 3, 2),
    ("incisive", "intelligently analytical and clear", 3, 3),
    ("incite", "encourage or stir up violent behavior", 2, 4),
    ("inclement", "unpleasantly cold or wet weather", 3, 3),
    ("incognito", "having one's true identity concealed", 4, 4),
    ("incoherent", "expressed in an incomprehensible way", 3, 4),
    ("incongruous", "not in harmony with surroundings", 3, 3),
    ("inconsequential", "not important or significant", 3, 4),
    ("incorrigible", "not able to be corrected or reformed", 3, 2),
    ("incredulous", "unwilling or unable to believe", 3, 3),
    ("incumbent", "necessary as a duty; current holder", 3, 3),
    ("incursion", "sudden invasion or attack", 1, 3),
    ("indefatigable", "persisting tirelessly", 3, 2),
    ("indelible", "making marks that cannot be removed", 3, 3),
    ("indigent", "poor; needy", 3, 2),
    ("indignant", "feeling anger at unfair treatment", 3, 4),
    (
        "indiscriminate",
        "done at random without careful judgment",
        3,
        4,
    ),
    ("indolent", "wanting to avoid work; lazy", 3, 2),
    ("indomitable", "impossible to subdue or defeat", 3, 2),
    ("indubitable", "impossible to doubt; unquestionable", 3, 2),
    ("induce", "succeed in persuading or bringing about", 2, 4),
    ("indulge", "allow oneself to enjoy a pleasure", 2, 5),
    ("ineffable", "too great to be expressed in words", 3, 2),
    ("inept", "having or showing no skill; clumsy", 3, 4),
    ("inert", "lacking the ability or strength to move", 3, 4),
    ("inexorable", "impossible to stop or prevent", 3, 2),
    (
        "inextricable",
        "impossible to disentangle or separate",
        3,
        3,
    ),
    ("infallible", "incapable of making mistakes", 3, 3),
    ("infamous", "well known for some bad quality", 3, 5),
    ("infer", "deduce from evidence and reasoning", 2, 5),
    ("infidel", "person who does not share a religion", 1, 3),
    ("infinitesimal", "extremely small", 3, 3),
    ("infirmity", "physical or mental weakness", 1, 3),
    ("ingenuous", "innocent and unsuspecting", 3, 2),
    ("ingratiate", "bring oneself into favor by flattery", 2, 2),
    ("inherent", "existing as a permanent essential part", 3, 4),
    ("inhibit", "hinder, restrain, or prevent", 2, 4),
    ("inimical", "tending to obstruct or harm; hostile", 3, 1),
    ("iniquity", "immoral or grossly unfair behavior", 1, 2),
    ("innate", "inborn; natural", 3, 4),
    ("innocuous", "not harmful or offensive", 3, 3),
    ("inordinate", "unusually or disproportionately large", 3, 2),
    ("inquisitive", "curious or inquiring", 3, 4),
    ("insatiable", "impossible to satisfy", 3, 3),
    ("inscrutable", "impossible to understand or interpret", 3, 2),
    ("insidious", "proceeding subtly but harmfully", 3, 2),
    ("insinuate", "suggest something bad indirectly", 2, 3),
    ("insipid", "lacking flavor, vigor, or interest", 3, 2),
    ("insolent", "showing a rude lack of respect", 3, 3),
    ("insouciant", "showing casual lack of concern", 3, 1),
    ("instigate", "bring about or initiate an action", 2, 4),
    ("insular", "ignorant of or uninterested in outside", 3, 2),
    ("insuperable", "impossible to overcome", 3, 2),
    ("insurgent", "rebel or revolutionary", 1, 4),
    ("insurrection", "violent uprising against authority", 1, 3),
    ("intangible", "unable to be touched or grasped", 3, 4),
    ("integral", "necessary to make a whole complete", 3, 5),
    ("intercede", "intervene on behalf of another", 2, 3),
    ("interloper", "person who intrudes where not wanted", 1, 2),
    ("interminable", "endless or apparently endless", 3, 3),
    ("intermittent", "occurring at irregular intervals", 3, 4),
    ("intimate", "closely acquainted; hint indirectly", 3, 5),
    ("intractable", "hard to control or deal with", 3, 2),
    ("intransigent", "unwilling to change views or agree", 3, 1),
    ("intrepid", "fearless and adventurous", 3, 3),
    ("intrinsic", "belonging naturally; essential", 3, 4),
    (
        "introspective",
        "examining one's own thoughts/feelings",
        3,
        4,
    ),
    ("inundate", "overwhelm with things to deal with", 2, 3),
    ("inure", "accustom someone to something unpleasant", 2, 1),
    ("invective", "insulting or abusive language", 1, 2),
    ("inveigh", "speak or write about with hostility", 2, 1),
    ("inveigle", "persuade by cleverness or flattery", 2, 1),
    ("inveterate", "having a long-established habit", 3, 2),
    ("invidious", "likely to arouse resentment or anger", 3, 1),
    ("invigorate", "give strength or energy to", 2, 4),
    ("inviolable", "never to be broken or dishonored", 3, 2),
    ("irascible", "easily angered", 3, 2),
    ("irate", "feeling or characterized by great anger", 3, 4),
    ("ire", "anger", 1, 3),
    ("irksome", "irritating; annoying", 3, 3),
    ("ironic", "happening in the opposite way expected", 3, 5),
    ("irrefutable", "impossible to deny or disprove", 3, 4),
    ("irresolute", "showing or feeling hesitancy", 3, 2),
    (
        "irreverent",
        "showing lack of respect for serious things",
        3,
        3,
    ),
    ("irrevocable", "not able to be changed or reversed", 3, 3),
    ("itinerant", "traveling from place to place", 3, 2),
    ("jaded", "tired, bored, or lacking enthusiasm", 3, 4),
    ("jargon", "special words used by a profession", 1, 5),
    ("jaundiced", "affected by bitterness or resentment", 3, 2),
    ("jaunty", "having a lively, cheerful manner", 3, 3),
    ("jeopardize", "put into a situation of danger", 2, 5),
    ("jettison", "throw or drop from a ship or plan", 2, 3),
    ("jingoism", "extreme aggressive patriotism", 1, 2),
    ("jocular", "fond of or characterized by joking", 3, 2),
    ("jocund", "cheerful and lighthearted", 3, 1),
    ("jovial", "cheerful and friendly", 3, 3),
    ("jubilant", "feeling or expressing great triumph", 3, 4),
    ("judicious", "having or showing good judgment", 3, 2),
    ("juggernaut", "huge, powerful, overwhelming force", 1, 4),
    ("juncture", "particular point in events or time", 1, 3),
    ("juxtapose", "place side by side for contrast", 2, 3),
    ("keen", "eager, sharp, or highly developed", 3, 5),
    ("kinship", "blood relationship or close bond", 1, 4),
    ("kudos", "praise and honor for an achievement", 1, 4),
    ("labyrinthine", "complicated like a maze", 3, 2),
    ("lacerate", "tear or make deep cuts in", 2, 3),
    ("lachrymose", "tearful or given to weeping", 3, 1),
    (
        "lackadaisical",
        "lacking enthusiasm and determination",
        3,
        2,
    ),
    ("lackluster", "lacking in vitality, force, or shine", 3, 4),
    ("laconic", "using very few words", 3, 2),
    ("laggard", "person who falls behind others", 1, 2),
    ("lament", "passionate expression of grief", 2, 4),
    ("lampoon", "publicly criticize using ridicule", 2, 2),
    ("languid", "slow and relaxed; lacking energy", 3, 2),
    ("languish", "grow weak or lose vitality", 2, 3),
    ("languor", "tiredness or inactivity, often pleasant", 1, 2),
    ("largesse", "generosity in giving money or gifts", 1, 2),
    ("lassitude", "physical or mental weariness", 1, 2),
    ("latent", "existing but not yet developed/visible", 3, 3),
    ("laud", "praise highly, especially publicly", 2, 2),
    ("laudable", "deserving praise and commendation", 3, 2),
    ("lavish", "sumptuously rich, elaborate, or generous", 3, 4),
    ("lax", "not sufficiently strict or careful", 3, 4),
    ("legerdemain", "skillful use of hands for deception", 1, 1),
    ("lenient", "permissive, merciful, or tolerant", 3, 4),
    ("lethargic", "sluggish and apathetic", 3, 4),
    ("levity", "humor or lack of seriousness", 1, 2),
    ("levy", "impose a tax, fee, or fine", 2, 4),
    ("liable", "responsible by law; likely to", 3, 5),
    ("liaison", "communication or secret relationship", 1, 4),
    ("libel", "published false damaging statement", 1, 3),
    ("libertine", "person without moral restraint", 1, 2),
    ("licentious", "promiscuous and unprincipled", 3, 2),
    ("limpid", "completely clear and transparent", 3, 2),
    ("lineage", "lineal descent from an ancestor", 1, 4),
    ("linger", "stay in a place longer than needed", 2, 5),
    ("listless", "lacking energy or enthusiasm", 3, 3),
    ("litany", "tedious recital or repetitive series", 1, 3),
    ("lithe", "thin, supple, and graceful", 3, 3),
    ("livid", "furiously angry; dark bluish gray", 3, 4),
    ("loathe", "feel intense dislike or disgust for", 2, 4),
    ("lofty", "of imposing height; noble or haughty", 3, 4),
    ("loquacious", "tending to talk a great deal", 3, 2),
    ("lucid", "expressed clearly; easy to understand", 3, 3),
    ("lucrative", "producing a great deal of profit", 3, 4),
    ("ludicrous", "so foolish as to be amusing", 3, 4),
    ("lugubrious", "looking or sounding sad and dismal", 3, 1),
    ("lull", "calm or send to sleep; brief pause", 2, 4),
    ("luminous", "bright or shining, especially in dark", 3, 4),
    ("lurid", "unpleasantly bright or shockingly vivid", 3, 3),
    ("luster", "gentle sheen or soft glow", 1, 4),
    ("macabre", "disturbing because concerned with death", 3, 3),
    ("machination", "crafty scheme or plot", 1, 2),
    ("magnanimous", "generous and forgiving", 3, 2),
    ("magnate", "wealthy and influential businessperson", 1, 3),
    ("malaise", "general feeling of discomfort or unease", 1, 3),
    ("malcontent", "person dissatisfied and rebellious", 1, 2),
    (
        "malediction",
        "magical word or phrase uttered as curse",
        1,
        1,
    ),
    ("malefactor", "person who commits a crime or wrong", 1, 2),
    ("malevolent", "wishing evil to others", 3, 3),
    ("malice", "intention or desire to do evil", 1, 4),
    ("malign", "evil in nature; speak ill of", 2, 2),
    ("malinger", "exaggerate illness to escape duty", 2, 2),
    ("malleable", "easily shaped or influenced", 3, 3),
    ("mandate", "official order or commission to act", 1, 5),
    ("manifest", "clear or obvious to the eye or mind", 3, 4),
    ("manifold", "many and various", 3, 2),
    ("maraud", "roam in search of things to steal", 2, 3),
    ("marginal", "minor and not important; near an edge", 3, 5),
    ("martial", "of or appropriate to war", 3, 4),
    ("martinet", "strict disciplinarian", 1, 1),
    ("maudlin", "self-pityingly or tearfully sentimental", 3, 2),
    ("maverick", "unorthodox or independent-minded person", 1, 4),
    ("mawkish", "sentimental in a feeble or sickly way", 3, 2),
    ("maxim", "short statement expressing a general rule", 1, 3),
    ("meager", "lacking in quantity or quality", 3, 4),
    ("meander", "follow a winding course; wander", 2, 4),
    ("meddle", "interfere in something not one's concern", 2, 4),
    ("mediocre", "of only moderate quality; not very good", 3, 5),
    ("melancholy", "deep, pensive sadness", 1, 4),
    ("melee", "confused fight or scuffle", 1, 4),
    ("mellifluous", "sweet or musical; pleasant to hear", 3, 2),
    ("mendacious", "not telling the truth; lying", 3, 1),
    ("mendicant", "given to begging; a beggar", 1, 1),
    ("menial", "not requiring much skill; lowly", 3, 3),
    ("mercenary", "primarily concerned with making money", 3, 4),
    ("mercurial", "subject to sudden mood changes", 3, 2),
    ("meritorious", "deserving reward or praise", 3, 2),
    ("metamorphosis", "change of form or nature completely", 1, 4),
    ("meticulous", "showing great attention to detail", 3, 3),
    ("mettle", "person's ability to cope with difficulty", 1, 3),
    ("miasma", "unpleasant or unhealthy smell/atmosphere", 1, 2),
    ("milieu", "person's social environment", 1, 2),
    ("militant", "favoring confrontational methods", 3, 4),
    ("mirth", "amusement, especially expressed in laughter", 1, 3),
    ("misanthrope", "person who dislikes humankind", 1, 2),
    ("misconstrue", "interpret wrongly", 2, 3),
    ("miscreant", "person who behaves badly or unlawfully", 1, 2),
    ("miserly", "reluctant to spend money; stingy", 3, 3),
    ("misgiving", "feeling of doubt or apprehension", 1, 4),
    ("mitigate", "make less severe or painful", 2, 3),
    ("modicum", "small quantity of a desirable thing", 1, 2),
    ("mollify", "appease the anger of", 2, 2),
    ("molten", "liquefied by heat", 3, 4),
    ("momentous", "of great importance or significance", 3, 4),
    (
        "monolith",
        "large single upright block or massive force",
        1,
        3,
    ),
    ("monotonous", "dull, tedious, and repetitious", 3, 4),
    ("morbid", "abnormally interested in death/disease", 3, 4),
    ("mordant", "having a sharp or critical humor", 3, 2),
    ("mores", "essential customs of a community", 1, 2),
    ("moribund", "at the point of death; in decline", 3, 2),
    ("morose", "sullen and ill-tempered", 3, 3),
    ("mortify", "cause to feel embarrassed or ashamed", 2, 4),
    ("motley", "incongruously varied in appearance", 3, 3),
    ("muddle", "bring into a disordered state", 2, 4),
    ("mundane", "lacking interest; dull and ordinary", 3, 4),
    ("munificent", "more generous than usual", 3, 1),
    ("myopic", "lacking foresight or intellectual insight", 3, 2),
    ("myriad", "countless or extremely great number", 1, 4),
    ("nadir", "lowest point in fortunes of a person", 1, 2),
    ("naive", "showing lack of experience or wisdom", 3, 5),
    ("narcissism", "excessive interest in oneself", 1, 4),
    ("nascent", "just coming into existence", 3, 2),
    ("nebulous", "vague or ill-defined", 3, 2),
    ("nefarious", "wicked or criminal", 3, 2),
    ("negate", "nullify; make ineffective", 2, 4),
    (
        "negligible",
        "so small as to be not worth considering",
        3,
        4,
    ),
    ("nemesis", "inescapable agent of someone's downfall", 1, 4),
    ("neophyte", "person who is new to a subject", 1, 2),
    ("nettle", "irritate or annoy someone", 2, 2),
    ("nexus", "central connection linking things", 1, 3),
    ("nihilism", "rejection of all religious/moral values", 1, 3),
    ("nimble", "quick and light in movement or mind", 3, 4),
    ("nocturnal", "done, occurring, or active at night", 3, 4),
    ("noisome", "having an extremely offensive smell", 3, 1),
    ("nomadic", "wandering from place to place", 3, 4),
    ("nominal", "existing in name only; very small", 3, 3),
    ("nonchalant", "feeling or appearing casually calm", 3, 4),
    ("nonplussed", "surprised and confused", 3, 2),
    ("nostalgia", "sentimental longing for the past", 1, 5),
    ("notorious", "famous for some bad quality or deed", 3, 5),
    ("novelty", "quality of being new or unusual", 1, 5),
    ("noxious", "harmful, poisonous, or very unpleasant", 3, 3),
    ("nuance", "subtle difference in meaning or tone", 1, 4),
    ("obdurate", "stubbornly refusing to change", 3, 1),
    ("obeisance", "deferential respect or bow", 1, 1),
    ("obfuscate", "make unclear or hard to understand", 2, 2),
    ("oblique", "neither parallel nor straight; indirect", 3, 3),
    ("obliterate", "destroy utterly; wipe out", 2, 4),
    ("oblivion", "state of being unaware or forgotten", 1, 4),
    ("obloquy", "strong public criticism or disgrace", 1, 1),
    ("obnoxious", "extremely unpleasant", 3, 5),
    ("obscure", "not discovered or known; unclear", 3, 4),
    ("obsequious", "excessively obedient or flattering", 3, 1),
    ("obsolete", "no longer produced or used; out of date", 3, 5),
    ("obstinate", "stubbornly refusing to yield", 3, 3),
    ("obstreperous", "noisy and difficult to control", 3, 1),
    ("obtrusive", "noticeable in an unwelcome way", 3, 3),
    ("obtuse", "annoyingly insensitive or slow to grasp", 3, 3),
    ("obviate", "remove a need or difficulty", 2, 2),
    ("occlude", "stop, close up, or obstruct", 2, 2),
    ("occult", "supernatural, mystical, or hidden", 3, 4),
    ("odious", "extremely unpleasant; repulsive", 3, 2),
    (
        "officious",
        "assertive of authority in an annoying way",
        3,
        2,
    ),
    ("olfactory", "relating to the sense of smell", 3, 3),
    ("oligarchy", "small group controlling a country", 1, 3),
    (
        "ominous",
        "giving the impression something bad will happen",
        3,
        4,
    ),
    ("omnipotent", "having unlimited power", 3, 3),
    ("omniscient", "knowing everything", 3, 3),
    ("onerous", "involving heavy effort or difficulty", 3, 2),
    ("onus", "used to refer to one's duty or burden", 1, 3),
    ("opaque", "not transparent; hard to understand", 3, 4),
    ("opprobrium", "harsh criticism or censure", 1, 1),
    ("opulent", "ostentatiously rich and luxurious", 3, 3),
    ("orator", "public speaker, especially a skilled one", 1, 4),
    ("ordain", "make someone a priest; order officially", 2, 3),
    ("ornate", "made in an intricate shape or decorated", 3, 4),
    ("orthodox", "conforming to traditional rules", 3, 4),
    ("oscillate", "move or swing back and forth regularly", 2, 3),
    ("ossify", "turn into bone; become rigid", 2, 2),
    (
        "ostensible",
        "stated as true, though not necessarily so",
        3,
        2,
    ),
    (
        "ostentatious",
        "designed to impress or attract notice",
        3,
        2,
    ),
    ("ostracize", "exclude someone from a society or group", 2, 3),
    ("oust", "drive out or expel from a position", 2, 4),
    ("overt", "done or shown openly", 3, 4),
    ("pacify", "quell the anger or agitation of", 2, 4),
    ("paean", "song of praise or triumph", 1, 1),
    ("painstaking", "done with great care and thoroughness", 3, 4),
    ("palatable", "pleasant to taste or acceptable", 3, 3),
    ("palatial", "resembling a palace in being spacious", 3, 3),
    ("pall", "dark cloud of gloom or smoke", 1, 3),
    ("palliate", "make less severe without curing", 2, 1),
    ("pallid", "pale, typically from poor health", 3, 3),
    ("palpable", "able to be touched or clearly felt", 3, 3),
    ("paltry", "small or meager; trivial", 3, 3),
    ("panacea", "a solution or remedy for all difficulties", 1, 2),
    ("panache", "flamboyant confidence of style", 1, 2),
    ("pandemic", "prevalent over a whole country/world", 3, 5),
    ("pandemonium", "wild and noisy disorder or confusion", 1, 4),
    ("panegyric", "public speech or text in praise of", 1, 1),
    ("paradigm", "a typical example or pattern", 1, 3),
    ("paradox", "seemingly contradictory true statement", 1, 5),
    ("paragon", "person or thing regarded as perfect", 1, 3),
    ("paramount", "more important than anything else", 3, 4),
    ("pariah", "an outcast", 1, 3),
    ("parity", "state of being equal", 1, 4),
    ("parochial", "having a limited or narrow outlook", 3, 2),
    ("parody", "imitation for comic effect", 1, 5),
    ("paroxysm", "sudden attack or violent expression", 1, 2),
    ("parsimonious", "unwilling to spend money; stingy", 3, 1),
    ("partisan", "strong supporter of a party or cause", 1, 4),
    ("pastiche", "artistic work imitating another style", 1, 2),
    ("patent", "easily recognizable; obvious", 3, 4),
    ("pathos", "quality that evokes pity or sadness", 1, 3),
    ("patrician", "aristocrat or nobleman", 1, 2),
    (
        "patronize",
        "treat with apparent kindness but superiority",
        2,
        4,
    ),
    ("paucity", "presence in small or insufficient amounts", 1, 2),
    ("peccadillo", "small, relatively unimportant offense", 1, 1),
    ("pecuniary", "relating to or consisting of money", 3, 2),
    ("pedantic", "excessively concerned with minor rules", 3, 2),
    (
        "pedestrian",
        "lacking inspiration or excitement; dull",
        3,
        4,
    ),
    ("pejorative", "expressing contempt or disapproval", 3, 2),
    ("pellucid", "translucently clear", 3, 1),
    ("penchant", "strong or habitual liking for", 1, 2),
    ("penitent", "feeling sorrow and regret for wrongdoing", 3, 3),
    ("pensive", "engaged in deep or serious thought", 3, 3),
    ("penurious", "extremely poor; poverty-stricken", 3, 1),
    ("penury", "extreme poverty; destitution", 1, 2),
    (
        "peremptory",
        "insisting on immediate attention/obedience",
        3,
        2,
    ),
    ("perennial", "lasting or existing for a long time", 3, 3),
    ("perfidious", "deceitful and untrustworthy", 3, 1),
    ("perfidy", "deceitfulness; untrustworthiness", 1, 2),
    ("perfunctory", "carried out with minimum effort", 3, 2),
    ("perilous", "full of danger or risk", 3, 4),
    ("peripheral", "relating to the edge; minor importance", 3, 4),
    ("perjury", "willfully telling an untruth under oath", 1, 4),
    ("permeate", "spread throughout something", 2, 4),
    ("pernicious", "having a gradual harmful effect", 3, 2),
    ("perpetrate", "carry out a harmful or illegal act", 2, 4),
    ("perpetual", "never ending or changing", 3, 4),
    ("perplex", "cause to feel completely baffled", 2, 4),
    ("perquisite", "benefit enjoyed from a job; perk", 1, 2),
    ("perspicacious", "having ready insight into things", 3, 1),
    ("perspicuous", "clearly expressed and lucid", 3, 1),
    (
        "pertinacious",
        "holding firmly to an opinion or course",
        3,
        1,
    ),
    ("pertinent", "relevant or applicable to a matter", 3, 4),
    ("perturb", "make anxious or unsettled", 2, 3),
    ("peruse", "read or examine carefully", 2, 3),
    ("pervasive", "spreading widely throughout an area", 3, 4),
    ("petulant", "childishly sulky or bad-tempered", 3, 2),
    ("phantasm", "figment of imagination; illusion", 1, 2),
    ("philanthropy", "desire to promote welfare of others", 1, 4),
    (
        "philistine",
        "person hostile or indifferent to culture",
        1,
        2,
    ),
    (
        "phlegmatic",
        "having an unemotional, calm disposition",
        3,
        1,
    ),
    ("pious", "devoutly religious", 3, 3),
    ("piquant", "pleasantly sharp or stimulating", 3, 2),
    ("pique", "stimulate interest; arouse resentment", 2, 3),
    ("pithy", "concise and forcefully expressive", 3, 2),
    ("pittance", "very small or inadequate amount of money", 1, 3),
    ("placate", "make someone less angry", 2, 3),
    ("placid", "not easily upset; calm and peaceful", 3, 3),
    ("plaintive", "sounding sad and mournful", 3, 2),
    (
        "platitude",
        "a remark used too often to be meaningful",
        1,
        2,
    ),
    ("plausible", "seeming reasonable or probable", 3, 4),
    ("plebeian", "of or belonging to commoners", 3, 2),
    ("plenary", "unqualified; absolute; attended by all", 3, 2),
    ("plethora", "large or excessive amount of", 1, 3),
    ("pliable", "easily bent or influenced", 3, 4),
    ("plight", "dangerous, difficult situation", 1, 4),
    ("plucky", "having or showing determined courage", 3, 3),
    ("plunder", "steal goods forcefully in war/riot", 2, 4),
    ("poignant", "evoking a keen sense of sadness/regret", 3, 3),
    ("polemic", "strong verbal or written attack", 1, 2),
    ("politic", "seeming sensible and judicious", 3, 2),
    ("pompous", "affectedly and irritatingly grand", 3, 4),
    ("ponderous", "slow and clumsy from great weight; dull", 3, 2),
    ("pontificate", "express opinions in a pompous way", 2, 2),
    ("portend", "be a sign or warning of something", 2, 2),
    ("portent", "sign or warning something momentous looms", 1, 2),
    ("posterity", "all future generations of people", 1, 4),
    (
        "postulate",
        "suggest or assume as a basis for reasoning",
        2,
        3,
    ),
    ("potent", "having great power, influence, or effect", 3, 4),
    ("potentate", "monarch or ruler with autocratic power", 1, 2),
    (
        "pragmatic",
        "dealing with things sensibly and realistically",
        3,
        4,
    ),
    ("prattle", "talk at length in a foolish way", 2, 2),
    (
        "precarious",
        "not securely held; dangerously uncertain",
        3,
        4,
    ),
    ("precedent", "earlier event serving as an example", 1, 4),
    (
        "precept",
        "general rule intended to regulate behavior",
        1,
        2,
    ),
    (
        "precipice",
        "very steep rock face or brink of disaster",
        1,
        4,
    ),
    ("precipitate", "cause to happen suddenly or rashly", 2, 3),
    ("precipitous", "dangerously high or hasty", 3, 2),
    ("preclude", "prevent from happening; make impossible", 2, 3),
    ("precocious", "having abilities earlier than usual", 3, 3),
    ("precursor", "person or thing coming before another", 1, 4),
    ("predilection", "preference or special liking for", 1, 2),
    (
        "preeminent",
        "surpassing all others; very distinguished",
        3,
        3,
    ),
    (
        "preempt",
        "take action to prevent something happening",
        2,
        4,
    ),
    ("premonition", "strong feeling something will happen", 1, 4),
    (
        "preponderance",
        "greater in number, weight, or importance",
        1,
        2,
    ),
    ("preposterous", "contrary to reason; utterly absurd", 3, 4),
    (
        "prerogative",
        "right or privilege exclusive to a rank",
        1,
        3,
    ),
    ("presage", "be a sign or warning of a future event", 2, 2),
    (
        "prescient",
        "having knowledge of events before they happen",
        3,
        2,
    ),
    (
        "presumptuous",
        "failing to observe limits of politeness",
        3,
        3,
    ),
    (
        "pretentious",
        "attempting to impress with false importance",
        3,
        4,
    ),
    ("pretext", "reason given to hide the real one", 1, 3),
    ("prevalent", "widespread in a particular area or time", 3, 4),
    ("prevaricate", "speak or act evasively", 2, 1),
    (
        "primordial",
        "existing at or from the beginning of time",
        3,
        3,
    ),
    ("pristine", "in its original unspoiled condition", 3, 5),
    (
        "privation",
        "state where essentials of life are lacking",
        1,
        2,
    ),
    ("probity", "quality of having strong moral principles", 1, 1),
    ("proclivity", "tendency to choose or do regularly", 1, 2),
    ("procrastinate", "delay or postpone action", 2, 5),
    ("prodigal", "spending resources recklessly", 3, 2),
    ("prodigious", "remarkably great in extent or size", 3, 3),
    ("profane", "not respectful of religious practice", 3, 3),
    ("proffer", "hold out something to someone to accept", 2, 2),
    ("profligate", "recklessly extravagant", 3, 1),
    ("profuse", "especially plentiful; abundant", 3, 3),
    (
        "progenitor",
        "person or thing from which another originates",
        1,
        2,
    ),
    ("progeny", "descendant or offspring", 1, 2),
    ("prognosis", "likely course of a medical condition", 1, 4),
    ("proliferate", "increase rapidly in numbers; multiply", 2, 3),
    ("prolific", "producing much fruit or many works", 3, 3),
    ("prolix", "using too many words; tediously lengthy", 3, 1),
    ("promulgate", "promote or make widely known", 2, 2),
    (
        "propensity",
        "inclination or natural tendency to behave",
        1,
        3,
    ),
    ("propitious", "giving a good chance of success", 3, 2),
    (
        "proponent",
        "person who advocates a theory or proposal",
        1,
        4,
    ),
    (
        "propriety",
        "conforming to conventionally accepted standards",
        1,
        3,
    ),
    ("prosaic", "lacking poetic beauty; commonplace", 3, 2),
    ("proscribe", "forbid, especially by law", 2, 2),
    (
        "proselytize",
        "convert someone from one belief to another",
        2,
        2,
    ),
    (
        "prostrate",
        "lying stretched out on ground; exhausted",
        3,
        3,
    ),
    ("protagonist", "leading character in a drama or story", 1, 5),
    ("protean", "tending or able to change frequently", 3, 1),
    ("protract", "prolong or draw out in time", 2, 2),
    ("providence", "protective care of God or nature", 1, 3),
    ("provincial", "of a province; unsophisticated", 3, 3),
    (
        "provisional",
        "arranged for the present, possibly changing",
        3,
        4,
    ),
    ("prowess", "skill or expertise in a field", 1, 3),
    (
        "proximity",
        "nearness in space, time, or relationship",
        1,
        5,
    ),
    (
        "prudent",
        "acting with care and thought for the future",
        3,
        3,
    ),
    ("prudish", "having an exaggerated sense of propriety", 3, 3),
    ("puerile", "childishly silly and trivial", 3, 2),
    ("pugnacious", "eager or quick to argue or fight", 3, 2),
    ("puissant", "having great power or influence", 3, 1),
    ("pulchritude", "physical beauty", 1, 1),
    (
        "punctilious",
        "showing great attention to correct behavior",
        3,
        1,
    ),
    ("pungent", "having a sharply strong taste or smell", 3, 4),
    ("punitive", "inflicting or intended as punishment", 3, 3),
    ("purport", "appear or claim to be or do", 2, 3),
    ("pusillanimous", "showing a lack of courage; timid", 3, 1),
    ("putative", "generally considered or reputed to be", 3, 2),
    (
        "quagmire",
        "soft boggy land; awkward complex situation",
        1,
        3,
    ),
    ("quail", "feel or show fear or apprehension", 2, 2),
    ("quaint", "attractively unusual or old-fashioned", 3, 4),
    ("qualm", "uneasy feeling of doubt or fear", 1, 3),
    ("quandary", "state of perplexity over what to do", 1, 3),
    ("quarry", "thing or animal being pursued; prey", 1, 3),
    ("quell", "put an end to or suppress", 2, 3),
    (
        "querulous",
        "complaining in a petulant or whining way",
        3,
        2,
    ),
    ("quibble", "slight objection or trivial criticism", 1, 3),
    ("quiescent", "in a state of inactivity or dormancy", 3, 2),
    (
        "quintessential",
        "representing the most perfect example",
        3,
        3,
    ),
    ("quip", "witty remark", 1, 4),
    ("quixotic", "exceedingly idealistic and impractical", 3, 2),
    ("quotidian", "of or occurring every day; ordinary", 3, 1),
    ("raconteur", "person who tells anecdotes skillfully", 1, 2),
    ("ramification", "complex or unwelcome consequence", 1, 4),
    ("rampant", "flourishing or spreading unchecked", 3, 4),
    ("rancid", "smelling or tasting unpleasant as stale", 3, 4),
    ("rancor", "bitterness or resentfulness", 1, 2),
    ("rapacious", "aggressively greedy or grasping", 3, 2),
    ("rapport", "close and harmonious relationship", 1, 4),
    ("rapt", "completely fascinated by what one sees", 3, 3),
    ("rapture", "feeling of intense pleasure or joy", 1, 4),
    ("ratify", "sign or give formal consent to", 2, 4),
    ("raucous", "making a disturbingly harsh loud noise", 3, 3),
    ("ravenous", "extremely hungry", 3, 4),
    ("raze", "completely destroy a building or town", 2, 3),
    ("rebuff", "reject in an abrupt or ungracious way", 2, 3),
    ("rebuke", "express sharp disapproval or criticism", 2, 3),
    ("recalcitrant", "uncooperatively defiant of authority", 3, 1),
    ("recant", "say one no longer holds an opinion", 2, 2),
    (
        "recapitulate",
        "summarize and state again main points",
        2,
        3,
    ),
    ("receptive", "willing to consider new suggestions", 3, 5),
    ("reclusive", "avoiding the company of other people", 3, 3),
    ("reconcile", "restore friendly relations between", 2, 5),
    ("recondite", "little known; obscure", 3, 1),
    (
        "reconnoiter",
        "make a military observation of a region",
        2,
        2,
    ),
    ("recourse", "source of help in a difficult situation", 1, 3),
    (
        "recrimination",
        "accusation in response to one from another",
        1,
        2,
    ),
    ("rectify", "put something right; correct", 2, 4),
    ("rectitude", "morally correct behavior or thinking", 1, 2),
    ("recumbent", "lying down", 3, 2),
    ("redolent", "strongly reminiscent or fragrant of", 3, 2),
    ("redoubtable", "formidable, especially as an opponent", 3, 2),
    ("redress", "remedy or set right an undesirable wrong", 2, 3),
    ("redundant", "not or no longer needed; superfluous", 3, 5),
    ("refractory", "stubborn or unmanageable", 3, 2),
    ("refute", "prove a statement or theory to be wrong", 2, 4),
    ("regale", "entertain or amuse with talk", 2, 2),
    ("relegate", "consign or dismiss to an inferior rank", 2, 3),
    ("relentless", "oppressively constant; unceasing", 3, 5),
    ("relinquish", "voluntarily cease to keep or claim", 2, 4),
    ("relish", "great enjoyment", 2, 4),
    ("remedial", "giving or intended as a remedy", 3, 4),
    ("remiss", "lacking care or attention to duty", 3, 2),
    ("remonstrate", "make a forcefully reproachful protest", 2, 1),
    ("remorse", "deep regret or guilt for a wrong", 1, 5),
    ("renounce", "formally declare abandonment of a claim", 2, 4),
    ("renowned", "known or talked about by many; famous", 3, 5),
    ("reparation", "making of amends for a wrong done", 1, 4),
    (
        "repartee",
        "conversation characterized by quick witty replies",
        1,
        2,
    ),
    ("repeal", "revoke or annul a law", 2, 4),
    ("repent", "feel or express sincere regret", 2, 4),
    ("replete", "filled or well-supplied with something", 3, 2),
    ("repose", "state of rest, sleep, or tranquility", 1, 3),
    ("reprehensible", "deserving censure or condemnation", 3, 3),
    ("reprieve", "cancel or postpone punishment of", 1, 3),
    ("reprimand", "formal expression of disapproval", 2, 4),
    ("reprisal", "act of retaliation", 1, 3),
    (
        "reproach",
        "address in such a way as to express disapproval",
        2,
        3,
    ),
    ("reprobate", "unprincipled person", 1, 2),
    ("reprove", "reprimand or censure someone", 2, 2),
    ("repudiate", "refuse to accept or be associated with", 2, 2),
    ("repugnant", "extremely distasteful; unacceptable", 3, 3),
    ("requite", "make appropriate return for favor/wrong", 2, 2),
    ("rescind", "revoke, cancel, or repeal a law/order", 2, 3),
    ("resilient", "able to withstand or recover quickly", 3, 5),
    ("resolute", "admirably purposeful and unwavering", 3, 4),
    ("respite", "short period of rest or relief", 1, 3),
    ("resplendent", "attractive and impressive in richness", 3, 2),
    ("restive", "unable to keep still or silent; restless", 3, 2),
    ("reticent", "not revealing one's thoughts readily", 3, 2),
    ("retinue", "group of advisers or attendants", 1, 3),
    ("retort", "say something in answer sharply or wittily", 2, 4),
    ("retract", "draw or be drawn back; withdraw", 2, 4),
    ("retribution", "punishment inflicted as vengeance", 1, 4),
    ("revelry", "lively and noisy festivities", 1, 3),
    ("revere", "feel deep respect or admiration for", 2, 4),
    ("reverie", "state of being pleasantly lost in thought", 1, 3),
    ("revile", "criticize in an abusive or angry manner", 2, 2),
    ("revoke", "put an end to the validity of", 2, 4),
    ("rhetoric", "art of effective or persuasive speaking", 1, 4),
    ("ribald", "referring to coarse or irreverent humor", 3, 2),
    ("rife", "of common occurrence; widespread", 3, 3),
    ("rigorous", "extremely thorough and careful", 3, 4),
    ("robust", "strong and healthy; vigorous", 3, 5),
    ("rote", "mechanical or habitual repetition", 1, 3),
    (
        "rudimentary",
        "involving or limited to basic principles",
        3,
        3,
    ),
    ("rue", "bitterly regret an action", 2, 3),
    ("ruminate", "think deeply about something", 2, 3),
    ("ruse", "action intended to deceive; trick", 1, 3),
    ("rustic", "relating to the countryside; simple", 3, 4),
    ("sacrilege", "violation or misuse of what is sacred", 1, 3),
    (
        "sacrosanct",
        "regarded as too important to interfere with",
        3,
        2,
    ),
    ("sagacious", "having keen mental discernment; wise", 3, 2),
    ("sage", "profoundly wise person", 1, 4),
    ("salient", "most noticeable or important", 3, 3),
    ("sallow", "of an unhealthy yellow or pale brown color", 3, 2),
    ("salubrious", "health-giving; healthy", 3, 1),
    ("salutary", "producing good effects; beneficial", 3, 2),
    (
        "sanctimonious",
        "making a show of being morally superior",
        3,
        2,
    ),
    (
        "sanction",
        "official permission or threatened penalty",
        1,
        4,
    ),
    ("sanguine", "optimistic even in difficulty", 3, 2),
    ("sapient", "wise, or attempting to appear wise", 3, 1),
    ("sardonic", "grimly mocking or cynical", 3, 2),
    ("satiate", "satisfy a desire to the full", 2, 2),
    ("satire", "use of humor/irony to expose folly", 1, 5),
    ("saturnine", "slow and gloomy", 3, 1),
    ("saunter", "walk in a slow, relaxed manner", 2, 4),
    ("savant", "learned person, especially a scientist", 1, 3),
    ("savor", "taste good food or enjoy completely", 2, 5),
    ("scant", "barely sufficient or adequate", 3, 4),
    ("scathing", "witheringly scornful; severely critical", 3, 3),
    ("schism", "split or division between opposing parties", 1, 3),
    ("scintillating", "sparkling or brilliantly clever", 3, 2),
    ("scoff", "speak in a scornfully derisive way", 2, 4),
    ("scourge", "person or thing causing great trouble", 1, 3),
    (
        "scrupulous",
        "diligent, thorough, and extremely careful",
        3,
        3,
    ),
    ("scrutinize", "examine or inspect closely", 2, 4),
    (
        "scurrilous",
        "making scandalous claims to damage reputation",
        3,
        1,
    ),
    ("secluded", "not seen or visited by many; sheltered", 3, 4),
    ("sedentary", "tending to spend much time seated", 3, 4),
    ("sedition", "conduct inciting rebellion against state", 1, 3),
    ("sedulous", "showing dedication and diligence", 3, 1),
    ("semblance", "outward appearance of something", 1, 3),
    ("senile", "having weaknesses of old age", 3, 4),
    ("sentient", "able to perceive or feel things", 3, 4),
    ("serendipity", "finding good things by chance", 1, 3),
    ("serene", "calm, peaceful, and untroubled", 3, 5),
    ("servile", "having excessive willingness to serve", 3, 2),
    ("shackle", "chain or restrain freedom of action", 2, 4),
    ("shrewd", "having sharp powers of judgment; astute", 3, 4),
    ("shun", "persistently avoid, ignore, or reject", 2, 4),
    ("sinecure", "position requiring little work for pay", 1, 1),
    ("singular", "exceptionally good or remarkable", 3, 4),
    (
        "sinister",
        "giving the impression something evil looms",
        3,
        5,
    ),
    (
        "skeptic",
        "person inclined to question accepted truth",
        1,
        5,
    ),
    ("skirmish", "episode of irregular or brief fighting", 1, 4),
    ("skulk", "keep out of sight, typically cowardly", 2, 3),
    ("slander", "make false spoken damaging statements", 1, 4),
    ("sloth", "reluctance to work or make effort", 1, 3),
    ("slovenly", "messy and dirty", 3, 2),
    ("smug", "having excessive pride in oneself", 3, 5),
    ("snide", "derogatory or mocking in an indirect way", 3, 4),
    ("sobriety", "state of being sober or serious", 1, 4),
    ("sojourn", "temporary stay", 1, 2),
    ("solace", "comfort or consolation in distress", 1, 3),
    ("solicit", "ask for or try to obtain from someone", 2, 4),
    (
        "solicitous",
        "characterized by showing interest/concern",
        3,
        2,
    ),
    ("soliloquy", "speaking one's thoughts aloud alone", 1, 3),
    ("somber", "dark or dull in color or tone; gloomy", 3, 4),
    ("somnolent", "sleepy; drowsy", 3, 1),
    ("sonorous", "imposingly deep and full in sound", 3, 2),
    ("sophistry", "use of fallacious arguments to deceive", 1, 2),
    ("soporific", "tending to induce drowsiness or sleep", 3, 1),
    ("sordid", "involving ignoble actions; dirty", 3, 3),
    ("sovereign", "supreme ruler; possessing supreme power", 1, 4),
    ("spartan", "showing indifference to comfort; austere", 3, 3),
    ("spasmodic", "occurring in brief irregular bursts", 3, 3),
    ("specious", "superficially plausible but wrong", 3, 1),
    ("specter", "ghost; something widely feared", 1, 3),
    ("spendthrift", "person who spends money extravagantly", 1, 3),
    ("splenetic", "bad-tempered; spiteful", 3, 1),
    ("sporadic", "occurring at irregular intervals", 3, 4),
    ("spurious", "not genuine; false", 3, 2),
    ("spurn", "reject with disdain or contempt", 2, 3),
    ("squalid", "extremely dirty and unpleasant", 3, 3),
    ("squander", "waste something in a reckless manner", 2, 4),
    ("stagnant", "showing no activity; dull and sluggish", 3, 4),
    ("staid", "sedate, respectable, and unadventurous", 3, 2),
    ("stalwart", "loyal, reliable, and hardworking", 3, 3),
    ("stanch", "stop or restrict a flow of blood", 2, 2),
    ("stark", "severe or bare in appearance; sharp", 3, 5),
    ("static", "lacking in movement, action, or change", 3, 5),
    ("staunch", "loyal and committed in attitude", 3, 3),
    ("steadfast", "resolutely or dutifully firm", 3, 4),
    ("stealth", "cautious and surreptitious action", 1, 5),
    ("stentorian", "loud and powerful in voice", 3, 1),
    ("stifle", "make unable to breathe; restrain", 2, 4),
    ("stigma", "mark of disgrace associated with something", 1, 4),
    ("stint", "person's fixed period of work; limit", 1, 3),
    ("stipulate", "demand or specify as a requirement", 2, 4),
    ("stoic", "enduring pain without showing feelings", 3, 4),
    ("stolid", "calm, dependable, showing little emotion", 3, 2),
    ("stratagem", "plan or scheme to outwit an opponent", 1, 2),
    ("strident", "loud and harsh; grating", 3, 2),
    ("stringent", "strict, precise, and exacting", 3, 4),
    ("stupefy", "make unable to think or feel properly", 2, 3),
    ("stymie", "prevent or hinder the progress of", 2, 3),
    ("suave", "charming, confident, and elegant", 3, 3),
    ("subdue", "overcome, quieten, or bring under control", 2, 4),
    ("sublime", "of such excellence as to inspire awe", 3, 3),
    ("subordinate", "lower in rank or position", 3, 5),
    ("suborn", "bribe or induce to commit an unlawful act", 2, 1),
    ("subsequent", "coming after something in time", 3, 5),
    (
        "subservient",
        "prepared to obey others unquestioningly",
        3,
        3,
    ),
    ("subside", "become less intense, violent, or severe", 2, 4),
    ("subsidize", "support financially", 2, 5),
    (
        "substantiate",
        "provide evidence to prove the truth of",
        2,
        4,
    ),
    ("subterfuge", "deceit used to achieve one's goal", 1, 2),
    (
        "subtle",
        "so delicate or precise as to be hard to see",
        3,
        5,
    ),
    ("subvert", "undermine the power and authority of", 2, 3),
    ("succinct", "briefly and clearly expressed", 3, 3),
    (
        "succor",
        "assistance and support in times of hardship",
        1,
        2,
    ),
    ("succumb", "fail to resist pressure or temptation", 2, 4),
    ("suffrage", "right to vote in political elections", 1, 4),
    ("sullen", "bad-tempered and sulky; gloomy", 3, 4),
    ("sully", "damage the purity or integrity of", 2, 2),
    ("sumptuous", "splendid and expensive-looking", 3, 3),
    ("sunder", "split apart", 2, 2),
    ("sundry", "of various kinds; several", 3, 2),
    (
        "supercilious",
        "behaving as though superior to others",
        3,
        1,
    ),
    (
        "superficial",
        "existing or occurring at the surface only",
        3,
        5,
    ),
    (
        "superfluous",
        "unnecessary, especially through being more than enough",
        3,
        3,
    ),
    ("supersede", "take the place of something older", 2, 3),
    ("supine", "lying face upward; failing to act", 3, 2),
    ("supplant", "supersede and replace", 2, 3),
    ("supple", "bending and moving easily and gracefully", 3, 4),
    ("suppliant", "person making a humble plea", 1, 2),
    ("supplicate", "ask or beg for something earnestly", 2, 2),
    ("surfeit", "excessive amount of something", 1, 2),
    ("surly", "bad-tempered and unfriendly", 3, 3),
    (
        "surmise",
        "suppose something is true without evidence",
        2,
        3,
    ),
    ("surmount", "overcome a difficulty or obstacle", 2, 4),
    ("surreptitious", "kept secret because improper", 3, 2),
    ("surrogate", "substitute, especially a person", 1, 4),
    (
        "susceptible",
        "likely or liable to be influenced/harmed",
        3,
        5,
    ),
    ("sustenance", "food and drink as source of strength", 1, 4),
    ("swarthy", "dark-skinned", 3, 2),
    ("sybarite", "person self-indulgently fond of luxury", 1, 1),
    ("sycophant", "person who flatters to gain advantage", 1, 2),
    (
        "symmetry",
        "quality of being made of exact similar parts",
        1,
        5,
    ),
    ("synopsis", "brief summary or general survey", 1, 4),
    ("synthesis", "combination of components into a whole", 1, 4),
    ("tacit", "understood or implied without being stated", 3, 3),
    ("taciturn", "reserved or uncommunicative in speech", 3, 2),
    (
        "tact",
        "adroitness and sensitivity in dealing with others",
        1,
        4,
    ),
    ("tactile", "connected with the sense of touch", 3, 4),
    (
        "taint",
        "contaminate or pollute; trace of bad quality",
        2,
        4,
    ),
    ("talisman", "object thought to have magic powers", 1, 4),
    ("tangential", "hardly touching a matter; peripheral", 3, 3),
    ("tangible", "perceptible by touch; clear and definite", 3, 4),
    (
        "tantalize",
        "torment or tease with sight of unobtainable",
        2,
        3,
    ),
    ("tantamount", "equivalent in seriousness to", 3, 3),
    ("tarnish", "lose luster; make less valuable/respected", 2, 4),
    ("taut", "stretched or pulled tight; not slack", 3, 4),
    ("tawdry", "showy but cheap and of poor quality", 3, 2),
    ("tedious", "too long, slow, or dull; tiresome", 3, 5),
    ("temerity", "excessive confidence or boldness", 1, 2),
    ("temperament", "person's nature affecting behavior", 1, 5),
    (
        "temperate",
        "relating to mild climate; self-restrained",
        3,
        3,
    ),
    (
        "tempestuous",
        "characterized by strong turbulent emotion",
        3,
        3,
    ),
    (
        "temporal",
        "relating to worldly rather than spiritual",
        3,
        3,
    ),
    ("tenacious", "holding firmly; persistent", 3, 3),
    ("tenet", "principle or belief of a philosophy", 1, 3),
    ("tentative", "not certain or fixed; provisional", 3, 5),
    ("tenuous", "very weak or slight", 3, 3),
    (
        "tepid",
        "only slightly warm; showing little enthusiasm",
        3,
        3,
    ),
    ("terse", "sparing in the use of words; abrupt", 3, 3),
    ("tether", "tie with a rope to restrict movement", 2, 4),
    ("thrall", "state of being in someone's power", 1, 2),
    (
        "thwart",
        "prevent someone from accomplishing something",
        2,
        4,
    ),
    (
        "timorous",
        "showing or suffering from nervousness/fear",
        3,
        2,
    ),
    ("tirade", "long angry speech of criticism", 1, 3),
    (
        "toady",
        "person who behaves obsequiously to gain favor",
        1,
        2,
    ),
    ("torpid", "mentally or physically inactive; lethargic", 3, 2),
    ("torpor", "a state of physical or mental inactivity", 1, 2),
    ("torrent", "strong and fast-moving stream", 1, 4),
    ("torrid", "very hot and dry; full of passion", 3, 3),
    (
        "tortuous",
        "full of twists and turns; excessively complex",
        3,
        2,
    ),
    ("tout", "attempt to sell or praise persistently", 2, 3),
    ("tractable", "easy to control or influence", 3, 2),
    ("traduce", "speak badly of so as to harm reputation", 2, 1),
    ("tranquil", "free from disturbance; calm", 3, 5),
    ("transcend", "be or go beyond the range or limits of", 2, 4),
    ("transgress", "infringe or go beyond bounds of a rule", 2, 3),
    ("transient", "lasting only for a short time", 3, 3),
    ("translucent", "allowing light but not shapes to pass", 3, 4),
    ("travail", "painful or laborious effort", 1, 2),
    (
        "travesty",
        "false, absurd, or distorted representation",
        1,
        3,
    ),
    ("treacherous", "guilty of betrayal; hazardous", 3, 4),
    ("trenchant", "vigorous or incisive in expression", 3, 2),
    (
        "trepidation",
        "feeling of fear or agitation about something",
        1,
        3,
    ),
    ("tribute", "act or gift showing gratitude or respect", 1, 5),
    (
        "trite",
        "overused and consequently lacking originality",
        3,
        3,
    ),
    ("trivial", "of little value or importance", 3, 5),
    ("truculent", "eager or quick to argue aggressively", 3, 1),
    ("truncate", "shorten by cutting off the top or end", 2, 4),
    ("tryst", "private romantic rendezvous between lovers", 1, 3),
    ("tumult", "loud confused noise; state of confusion", 1, 3),
    (
        "turbid",
        "cloudy, opaque, or thick with suspended matter",
        3,
        2,
    ),
    ("turbulent", "characterized by conflict or disorder", 3, 5),
    ("turgid", "swollen and distended; pompous in style", 3, 2),
    ("turmoil", "state of great disturbance or uncertainty", 1, 5),
    ("turpitude", "depravity; wickedness", 1, 1),
    ("tyro", "beginner or novice", 1, 1),
    ("ubiquitous", "present or found everywhere", 3, 3),
    ("ulterior", "existing beyond what is obvious; hidden", 3, 4),
    ("umbrage", "offense or annoyance", 1, 2),
    ("unanimous", "fully in agreement", 3, 4),
    ("unassuming", "not pretentious or arrogant; modest", 3, 4),
    ("unbridled", "uncontrolled; unconstrained", 3, 3),
    (
        "uncanny",
        "strange or mysterious in an unsettling way",
        3,
        4,
    ),
    ("unconscionable", "not right or reasonable; excessive", 3, 2),
    ("unctuous", "excessively flattering or oily", 3, 1),
    ("undermine", "erode the base or weaken gradually", 2, 5),
    ("undulate", "move with a smooth wavelike motion", 2, 3),
    ("unequivocal", "leaving no doubt; unambiguous", 3, 3),
    ("unfathomable", "incapable of being fully understood", 3, 4),
    ("unfettered", "unrestrained or uninhibited", 3, 3),
    ("ungainly", "awkward; clumsy", 3, 3),
    ("uniform", "remaining the same in all cases", 3, 5),
    (
        "unilateral",
        "performed by or affecting only one side",
        3,
        4,
    ),
    (
        "unimpeachable",
        "not able to be doubted or questioned",
        3,
        2,
    ),
    ("unmitigated", "absolute; unqualified", 3, 3),
    (
        "unobtrusive",
        "not conspicuous or attracting attention",
        3,
        4,
    ),
    ("unprecedented", "never done or known before", 3, 5),
    ("unravel", "undo twisted threads; investigate/solve", 2, 5),
    ("unruly", "disorderly and disruptive", 3, 4),
    (
        "unscrupulous",
        "having or showing no moral principles",
        3,
        3,
    ),
    ("unseemly", "not proper or appropriate", 3, 3),
    ("untenable", "not able to be maintained or defended", 3, 3),
    ("untoward", "unexpected and inappropriate", 3, 2),
    (
        "unwieldy",
        "difficult to carry or move because of size",
        3,
        3,
    ),
    ("unwitting", "not done on purpose; unintentional", 3, 3),
    ("upbraid", "find fault with someone; scold", 2, 2),
    ("urbane", "suave, courteous, and refined in manner", 3, 2),
    ("usurp", "take a position of power illegally/by force", 2, 3),
    (
        "utilitarian",
        "designed to be useful rather than attractive",
        3,
        3,
    ),
    ("utopia", "imagined place where everything is perfect", 1, 5),
    ("vacillate", "waver between different opinions", 2, 2),
    ("vacuous", "having or showing lack of thought", 3, 2),
    ("vagrant", "person without a settled home", 1, 4),
    (
        "vainglorious",
        "excessively proud of oneself; boastful",
        3,
        2,
    ),
    ("valiant", "possessing or showing courage", 3, 4),
    ("valor", "great courage in the face of danger", 1, 4),
    ("vanguard", "group of people leading new developments", 1, 3),
    ("vanquish", "defeat thoroughly", 2, 3),
    ("vapid", "offering nothing stimulating or challenging", 3, 2),
    ("variegated", "exhibiting different colors or patches", 3, 2),
    ("vaunt", "boast about or praise excessively", 2, 2),
    ("vehement", "showing strong feeling; forceful", 3, 3),
    ("venal", "showing susceptibility to bribery", 3, 1),
    ("vendetta", "prolonged bitter quarrel or feud", 1, 4),
    ("veneer", "attractive appearance covering true nature", 1, 4),
    ("venerable", "accorded great respect due to age", 3, 3),
    ("venerate", "regard with great respect; revere", 2, 3),
    ("venial", "denoting a slight and pardonable fault", 3, 1),
    ("veracious", "speaking or representing the truth", 3, 2),
    ("veracity", "conformity to facts; accuracy", 1, 2),
    ("verbatim", "in exactly the same words as originally", 4, 4),
    ("verbose", "using more words than needed", 3, 3),
    ("verdant", "green with grass or rich vegetation", 3, 2),
    (
        "verisimilitude",
        "the appearance of being true or real",
        1,
        1,
    ),
    ("veritable", "used as intensifier; truly genuine", 3, 3),
    ("vernacular", "language spoken by ordinary people", 1, 3),
    (
        "versatile",
        "able to adapt to many different functions",
        3,
        5,
    ),
    ("vertigo", "sensation of whirling and loss of balance", 1, 4),
    ("verve", "vigor, spirit, and enthusiasm", 1, 2),
    ("vestige", "trace of something disappearing or gone", 1, 3),
    ("vex", "make someone feel annoyed or worried", 2, 3),
    ("viable", "capable of working successfully", 3, 5),
    ("vicarious", "experienced through another's feelings", 3, 3),
    (
        "vicissitude",
        "change of circumstances, typically unwelcome",
        1,
        1,
    ),
    ("vigilant", "keeping careful watch for danger", 3, 4),
    ("vigor", "physical strength and good health", 1, 4),
    ("vile", "extremely unpleasant; morally bad", 3, 4),
    (
        "vilify",
        "speak or write about in an abusively bad way",
        2,
        3,
    ),
    ("vindicate", "clear of blame or suspicion", 2, 3),
    ("vindictive", "having a strong desire for revenge", 3, 4),
    ("virile", "having strength, energy, and drive", 3, 3),
    ("virtuoso", "person highly skilled in music or art", 1, 3),
    (
        "virulent",
        "extremely severe, harmful, or bitterly hostile",
        3,
        3,
    ),
    ("visage", "person's face or facial expression", 1, 2),
    ("visceral", "relating to deep inward feelings", 3, 3),
    ("viscous", "having a thick, sticky consistency", 3, 4),
    ("vitiate", "spoil or impair the quality of", 2, 1),
    ("vitriolic", "filled with bitter criticism", 3, 2),
    ("vituperative", "bitter and abusive", 3, 1),
    ("vivacious", "attractively lively and animated", 3, 3),
    ("vivid", "producing powerful clear mental images", 3, 5),
    ("vociferous", "expressing feelings vehemently", 3, 2),
    (
        "volatile",
        "liable to change rapidly and unpredictably",
        3,
        4,
    ),
    ("volition", "faculty or power of using one's will", 1, 3),
    ("voluble", "speaking fluently, incessantly, easily", 3, 2),
    (
        "voluminous",
        "occupying or containing much space; vast",
        3,
        3,
    ),
    ("voracious", "wanting great quantities of something", 3, 3),
    ("vouchsafe", "give or grant in a gracious manner", 2, 1),
    ("vulnerable", "exposed to possibility of being harmed", 3, 5),
    ("waft", "pass gently through the air", 2, 4),
    ("wan", "pale and giving the impression of illness", 3, 2),
    ("wane", "decrease in vigor, power, or extent", 2, 4),
    ("wanton", "deliberate and unprovoked; cruel", 3, 3),
    ("wary", "feeling or showing caution about danger", 3, 5),
    ("wayward", "difficult to control or predict; willful", 3, 3),
    ("weary", "feeling or showing extreme tiredness", 3, 5),
    ("wheedle", "use flattery or coaxing to persuade", 2, 2),
    ("whet", "sharpen a blade or stimulate appetite", 2, 3),
    ("whimsical", "playfully quaint or fanciful", 3, 4),
    ("wily", "skilled at gaining advantage deceitfully", 3, 3),
    ("winsome", "attractive or appealing in a fresh way", 3, 2),
    (
        "wistful",
        "having a feeling of vague regretful longing",
        3,
        3,
    ),
    ("wither", "become dry and shriveled; decline", 2, 5),
    ("wizened", "shriveled or wrinkled with age", 3, 2),
    (
        "woeful",
        "characterized by expressive sorrow; very bad",
        3,
        4,
    ),
    ("wrath", "extreme anger", 1, 4),
    ("wrest", "forcibly pull something from a grasp", 2, 3),
    ("wretched", "in a very unhappy or unfortunate state", 3, 4),
    ("wry", "using or expressing dry mocking humor", 3, 4),
    ("zeal", "great energy or enthusiasm for a cause", 1, 4),
    (
        "zealot",
        "person who is fanatical in pursuit of ideals",
        1,
        3,
    ),
    ("zealous", "having great energy or enthusiasm", 3, 3),
    ("zenith", "time at which something is most powerful", 1, 3),
    ("zephyr", "soft gentle breeze", 1, 2),
];

fn wordwise_dict_map() -> &'static HashMap<&'static str, (i64, &'static str, i64)> {
    static MAP: OnceLock<HashMap<&'static str, (i64, &'static str, i64)>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut m = HashMap::with_capacity(WORD_WISE_GLOSSARY.len());
        for (idx, &(word, gloss, _pos, diff)) in WORD_WISE_GLOSSARY.iter().enumerate() {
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
#[allow(dead_code)]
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
    progress: Option<&crate::engine::progress::ParallelProgress>,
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
                        (WORD_WISE_GLOSSARY[(sense_id - 1) as usize].0, gloss),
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
fn base64_encode_standard(input: &[u8]) -> String {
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
    let mut lemma_rows = Vec::with_capacity(WORD_WISE_GLOSSARY.len());
    let mut sense_rows = Vec::with_capacity(WORD_WISE_GLOSSARY.len());

    for (idx, &(word, short_def, pos_type, _diff)) in WORD_WISE_GLOSSARY.iter().enumerate() {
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
    let runs = chapters_to_pid_runs(chapters);
    let max_pid = runs
        .last()
        .map_or(1, |r| r.start_pid + r.text.chars().count() as i64);
    generate_sidecar_bundle_from_pid_runs_with_progress(
        book_stem,
        asin,
        asin,
        cde_content_type,
        cover_bytes,
        &runs,
        max_pid,
        SidecarOptions::default(),
        |_, _| {},
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn generate_sidecar_bundle_from_pid_runs_with_progress<F>(
    book_stem: &str,
    asin: &str,
    acr: &str,
    cde_content_type: &str,
    cover_bytes: Option<&[u8]>,
    pid_runs: &[PidTextRun],
    max_pid: i64,
    options: SidecarOptions,
    mut on_progress: F,
) -> KindleSidecarBundle
where
    F: FnMut(usize, usize),
{
    let mut bundle = KindleSidecarBundle::default();
    let want_xray = options.generate_xray && !pid_runs.is_empty() && !asin.is_empty();
    let want_ww = options.generate_wordwise && !pid_runs.is_empty() && !asin.is_empty();

    if !want_xray && !want_ww {
        if let Some(cov) = cover_bytes
            && let Ok(thumb) = generate_kindle_cover_thumbnail(cov)
        {
            bundle.thumbnail_filename = Some(kindle_thumbnail_filename(asin, cde_content_type));
            bundle.thumbnail_jpeg = Some(thumb);
        }
        on_progress(1, 1);
        return bundle;
    }

    let worker_count =
        usize::from(want_xray) + usize::from(want_ww) + usize::from(cover_bytes.is_some());
    let total_steps = (usize::from(want_xray) * (pid_runs.len() + 1))
        + (usize::from(want_ww) * (pid_runs.len() + 1))
        + usize::from(cover_bytes.is_some());
    let tracker = crate::engine::progress::ParallelProgress::new(total_steps.max(1), worker_count);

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
        let xray_h = want_xray.then(|| {
            scope.spawn(move || {
                let _g = tracker_ref.worker_guard();
                let entities = extract_xray_entities_from_pid_runs(pid_runs, Some(tracker_ref));
                let res = if entities.is_empty() {
                    None
                } else {
                    build_xray_sidecar(asin, max_pid.max(1), &entities).ok()
                };
                tracker_ref.inc();
                res
            })
        });
        let ww_h = want_ww.then(|| {
            scope.spawn(move || {
                let _g = tracker_ref.worker_guard();
                let res = build_wordwise_sidecar_from_pid_runs(
                    asin,
                    acr,
                    pid_runs,
                    options.wordwise_difficulty,
                    Some(tracker_ref),
                )
                .ok()
                .flatten();
                tracker_ref.inc();
                res
            })
        });
        tracker.wait_and_report(
            None,
            crate::engine::progress::DEFAULT_PROGRESS_INTERVAL,
            on_progress,
        );
        let thumb_opt = thumb_h.and_then(|h| h.join().ok().flatten());
        let xray_opt = xray_h.and_then(|h| h.join().ok().flatten());
        let ww_opt = ww_h.and_then(|h| h.join().ok().flatten());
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
                    WORD_WISE_GLOSSARY[(sense_id - 1) as usize].1.as_bytes(),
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
}
