use anyhow::{Result, bail};

pub(super) const SQLITE_PAGE_SIZE: usize = 4096;
const MAX_LEAF_CELL_PAYLOAD: usize = 3600;

#[derive(Clone, Debug)]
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

struct RecordScratch {
    header_types: Vec<u8>,
    body: Vec<u8>,
}

impl RecordScratch {
    fn new() -> Self {
        Self {
            header_types: Vec::with_capacity(64),
            body: Vec::with_capacity(256),
        }
    }
}

fn encode_leaf_cell(rowid: i64, values: &[SqlVal], s: &mut RecordScratch) -> Result<Vec<u8>> {
    s.header_types.clear();
    s.body.clear();
    for v in values {
        match v {
            SqlVal::Null => encode_sqlite_varint(0, &mut s.header_types),
            SqlVal::Int(0) => encode_sqlite_varint(8, &mut s.header_types),
            SqlVal::Int(1) => encode_sqlite_varint(9, &mut s.header_types),
            SqlVal::Int(n) => {
                let n = *n;
                if (-128..=127).contains(&n) {
                    encode_sqlite_varint(1, &mut s.header_types);
                    s.body.push(n as i8 as u8);
                } else if (-32768..=32767).contains(&n) {
                    encode_sqlite_varint(2, &mut s.header_types);
                    s.body.extend_from_slice(&(n as i16).to_be_bytes());
                } else if (-8_388_608..=8_388_607).contains(&n) {
                    encode_sqlite_varint(3, &mut s.header_types);
                    let b = (n as i32).to_be_bytes();
                    s.body.extend_from_slice(&b[1..4]);
                } else if (i32::MIN as i64..=i32::MAX as i64).contains(&n) {
                    encode_sqlite_varint(4, &mut s.header_types);
                    s.body.extend_from_slice(&(n as i32).to_be_bytes());
                } else if (-140_737_488_355_328..=140_737_488_355_327).contains(&n) {
                    encode_sqlite_varint(5, &mut s.header_types);
                    let b = n.to_be_bytes();
                    s.body.extend_from_slice(&b[2..8]);
                } else {
                    encode_sqlite_varint(6, &mut s.header_types);
                    s.body.extend_from_slice(&n.to_be_bytes());
                }
            }
            SqlVal::Real(f) => {
                encode_sqlite_varint(7, &mut s.header_types);
                s.body.extend_from_slice(&f.to_be_bytes());
            }
            SqlVal::Blob(b) => {
                encode_sqlite_varint(12 + 2 * (b.len() as u64), &mut s.header_types);
                s.body.extend_from_slice(b);
            }
            SqlVal::Text(txt) => {
                let bytes = txt.as_bytes();
                let capped = if bytes.len() > 2800 {
                    let mut end = 2800;
                    while !txt.is_char_boundary(end) {
                        end -= 1;
                    }
                    &bytes[..end]
                } else {
                    bytes
                };
                encode_sqlite_varint(13 + 2 * (capped.len() as u64), &mut s.header_types);
                s.body.extend_from_slice(capped);
            }
        }
    }

    let mut hdr_len = s.header_types.len() + 1;
    let mut tmp = [0u8; 9];
    let tmp_len = loop {
        let n = encode_sqlite_varint_stack(hdr_len as u64, &mut tmp);
        let needed = n + s.header_types.len();
        if needed == hdr_len {
            break n;
        }
        hdr_len = needed;
    };
    let payload_len = hdr_len + s.body.len();
    if payload_len > MAX_LEAF_CELL_PAYLOAD {
        bail!("SQLite row payload ({payload_len} bytes) exceeded single-page local limit.");
    }
    let mut cell = Vec::with_capacity(payload_len + 16);
    encode_sqlite_varint(payload_len as u64, &mut cell);
    encode_sqlite_varint(rowid as u64, &mut cell);
    cell.extend_from_slice(&tmp[..tmp_len]);
    cell.extend_from_slice(&s.header_types);
    cell.extend_from_slice(&s.body);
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
    let mut rec_scratch = RecordScratch::new();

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
            let cell = encode_leaf_cell(*rowid, vals, &mut rec_scratch)?;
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
        master_cells.push(encode_leaf_cell(*rid, vals, &mut rec_scratch)?);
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
