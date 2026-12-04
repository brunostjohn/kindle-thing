use crate::engine::{
    images::{PreparedPage, sha256_hex},
    ion::{IonValue, SID_VERSION, SymbolTable, decode_single, encode_doc},
};
use anyhow::{Context, Result, bail};
use sha1::{Digest as _, Sha1};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};
use uuid::Uuid;

// Well-known YJ symbol IDs
const SID_EMPTY_ID: u32 = 348;
const SID_CONTAINER_ID: u32 = 409;
const SID_COMPR_TYPE: u32 = 410;
const SID_DRM_SCHEME: u32 = 411;
const SID_CHUNK_SIZE: u32 = 412;
const SID_INDEX_OFFSET: u32 = 413;
const SID_INDEX_LEN: u32 = 414;
const SID_DOC_SYM_OFFSET: u32 = 415;
const SID_DOC_SYM_LEN: u32 = 416;
const SID_RAW_MEDIA: u32 = 417;
const SID_RAW_FONT: u32 = 418;
const SID_ENTITY_MAP: u32 = 419;
const SID_FORMAT_CAPS: u32 = 593;
const SID_FORMAT_CAPS_OFFSET: u32 = 594;
const SID_FORMAT_CAPS_LEN: u32 = 595;

#[derive(Clone, Debug)]
pub enum EntityPayload {
    Ion(IonValue),
    Raw(Vec<u8>),
}

#[derive(Clone, Debug)]
pub struct KfxEntity {
    pub ftype: u32,
    pub fid: Option<u32>, // None => root entity (SID 348)
    pub payload: EntityPayload,
}

#[derive(Clone, Debug)]
pub struct KfxContainer {
    pub container_id: String,
    pub creator_app: String,
    pub creator_version: String,
    pub symtab: SymbolTable,
    pub format_capabilities: IonValue,
    pub entities: Vec<KfxEntity>,
}

#[derive(Clone, Debug)]
pub struct KfxBookMetadata {
    pub title: String,
    pub authors: Vec<String>,
    pub cde_content_type: String,
    pub cover_resource: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ValidationSummary {
    pub sha256: String,
    pub bytes: u64,
    pub pages: usize,
}

pub(crate) fn make_container_id(seed: &str) -> String {
    // 32-char Kindle ACR container ID: "CR!" + 29 uppercase base32-like characters
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let digest = sha256_hex(seed.as_bytes());
    let raw = hex::decode(digest).unwrap_or_default();
    let mut id = String::with_capacity(32);
    id.push_str("CR!");
    for i in 0..29 {
        let b = raw[i % raw.len()];
        id.push(ALPHABET[(b as usize) % ALPHABET.len()] as char);
    }
    id
}

fn escape_ion_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

// ============================================================================
// CONT v2 Serializer & Deserializer
// ============================================================================

impl KfxContainer {
    pub fn serialize(&self) -> Vec<u8> {
        let entity_info = encode_doc(&IonValue::Struct(vec![
            (SID_COMPR_TYPE, IonValue::Int(0)),
            (SID_DRM_SCHEME, IonValue::Int(0)),
        ]));
        let entity_header_len = (4 + 2 + 4 + entity_info.len()) as u32;

        let mut index_table = Vec::with_capacity(self.entities.len() * 24);
        let mut payload_bytes = Vec::new();

        for entity in &self.entities {
            let offset = payload_bytes.len() as u64;
            let body: Vec<u8> = match &entity.payload {
                EntityPayload::Raw(b) => b.clone(),
                EntityPayload::Ion(v) => encode_doc(v),
            };
            let total_len = (entity_header_len as usize + body.len()) as u64;
            let fid_sid = entity.fid.unwrap_or(SID_EMPTY_ID);

            index_table.extend_from_slice(&fid_sid.to_le_bytes());
            index_table.extend_from_slice(&entity.ftype.to_le_bytes());
            index_table.extend_from_slice(&offset.to_le_bytes());
            index_table.extend_from_slice(&total_len.to_le_bytes());

            payload_bytes.extend_from_slice(b"ENTY");
            payload_bytes.extend_from_slice(&1u16.to_le_bytes());
            payload_bytes.extend_from_slice(&entity_header_len.to_le_bytes());
            payload_bytes.extend_from_slice(&entity_info);
            payload_bytes.extend_from_slice(&body);
        }

        let payload_sha1 = {
            let mut hasher = Sha1::new();
            hasher.update(&payload_bytes);
            hex::encode(hasher.finalize())
        };

        let index_offset: u32 = 18;
        let index_len = index_table.len() as u32;

        let doc_symbols_bytes = encode_doc(&self.symtab.to_ion());
        let doc_symbols_offset = index_offset + index_len;
        let doc_symbols_len = doc_symbols_bytes.len() as u32;

        let format_caps_bytes = encode_doc(&IonValue::Annotated(
            vec![SID_FORMAT_CAPS],
            Box::new(self.format_capabilities.clone()),
        ));
        let format_caps_offset = doc_symbols_offset + doc_symbols_len;
        let format_caps_len = format_caps_bytes.len() as u32;

        let container_info_val = IonValue::Struct(vec![
            (SID_CONTAINER_ID, IonValue::String(self.container_id.clone())),
            (SID_COMPR_TYPE, IonValue::Int(0)),
            (SID_DRM_SCHEME, IonValue::Int(0)),
            (SID_INDEX_OFFSET, IonValue::Int(index_offset as i128)),
            (SID_INDEX_LEN, IonValue::Int(index_len as i128)),
            (SID_DOC_SYM_OFFSET, IonValue::Int(doc_symbols_offset as i128)),
            (SID_DOC_SYM_LEN, IonValue::Int(doc_symbols_len as i128)),
            (SID_CHUNK_SIZE, IonValue::Int(4096)),
            (SID_FORMAT_CAPS_OFFSET, IonValue::Int(format_caps_offset as i128)),
            (SID_FORMAT_CAPS_LEN, IonValue::Int(format_caps_len as i128)),
        ]);
        let container_info_bytes = encode_doc(&container_info_val);
        let container_info_offset = format_caps_offset + format_caps_len;
        let container_info_len = container_info_bytes.len() as u32;

        let kfxgen_trailer = format!(
            "[{{key:\"kfxgen_package_version\",value:\"{}\"}},{{key:\"kfxgen_application_version\",value:\"{}\"}},{{key:\"kfxgen_payload_sha1\",value:\"{}\"}},{{key:\"kfxgen_acr\",value:\"{}\"}}]",
            escape_ion_text(&self.creator_version),
            escape_ion_text(&self.creator_app),
            payload_sha1,
            escape_ion_text(&self.container_id),
        );
        let trailer_bytes = kfxgen_trailer.as_bytes();
        let header_len = container_info_offset + container_info_len + trailer_bytes.len() as u32;

        let mut out = Vec::with_capacity(header_len as usize + payload_bytes.len());
        out.extend_from_slice(b"CONT");
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&header_len.to_le_bytes());
        out.extend_from_slice(&container_info_offset.to_le_bytes());
        out.extend_from_slice(&container_info_len.to_le_bytes());
        out.extend_from_slice(&index_table);
        out.extend_from_slice(&doc_symbols_bytes);
        out.extend_from_slice(&format_caps_bytes);
        out.extend_from_slice(&container_info_bytes);
        out.extend_from_slice(trailer_bytes);
        out.extend_from_slice(&payload_bytes);
        out
    }

    pub fn deserialize(data: &[u8]) -> Result<Self> {
        if data.len() < 18 {
            bail!("KFX file is too short ({} bytes)", data.len());
        }
        if &data[0..4] != b"CONT" {
            bail!("Not a KFX container (missing CONT signature)");
        }
        let version = u16::from_le_bytes([data[4], data[5]]);
        if version != 1 && version != 2 {
            bail!("Unsupported KFX container version {version}");
        }
        let header_len = u32::from_le_bytes(data[6..10].try_into().unwrap()) as usize;
        let ci_offset = u32::from_le_bytes(data[10..14].try_into().unwrap()) as usize;
        let ci_len = u32::from_le_bytes(data[14..18].try_into().unwrap()) as usize;
        if header_len > data.len() || ci_offset + ci_len > header_len {
            bail!("KFX container header bounds are invalid");
        }

        let ci = decode_single(&data[ci_offset..ci_offset + ci_len])
            .context("Failed to decode KFX container info")?;
        let container_id = ci
            .field(SID_CONTAINER_ID)
            .and_then(IonValue::as_str)
            .unwrap_or("")
            .to_owned();
        if ci.field(SID_COMPR_TYPE).and_then(IonValue::as_i64).unwrap_or(0) != 0 {
            bail!("Unsupported compressed KFX container");
        }
        if ci.field(SID_DRM_SCHEME).and_then(IonValue::as_i64).unwrap_or(0) != 0 {
            bail!("DRM-protected KFX books are not supported");
        }

        let index_offset = ci.field(SID_INDEX_OFFSET).and_then(IonValue::as_i64).unwrap_or(18) as usize;
        let index_len = ci.field(SID_INDEX_LEN).and_then(IonValue::as_i64).unwrap_or(0) as usize;
        if index_offset + index_len > header_len || index_len % 24 != 0 {
            bail!("Invalid KFX entity index table");
        }

        let doc_sym_offset = ci.field(SID_DOC_SYM_OFFSET).and_then(IonValue::as_i64).unwrap_or(0) as usize;
        let doc_sym_len = ci.field(SID_DOC_SYM_LEN).and_then(IonValue::as_i64).unwrap_or(0) as usize;
        let symtab = if doc_sym_len > 0 {
            if doc_sym_offset + doc_sym_len > header_len {
                bail!("Invalid KFX document symbol table bounds");
            }
            let st_val = decode_single(&data[doc_sym_offset..doc_sym_offset + doc_sym_len])
                .context("Failed to decode KFX document symbol table")?;
            SymbolTable::from_ion(&st_val)?
        } else {
            SymbolTable::new()
        };

        let format_capabilities = if version >= 2 {
            let fc_off = ci
                .field(SID_FORMAT_CAPS_OFFSET)
                .and_then(IonValue::as_i64)
                .unwrap_or(0) as usize;
            let fc_len = ci
                .field(SID_FORMAT_CAPS_LEN)
                .and_then(IonValue::as_i64)
                .unwrap_or(0) as usize;
            if fc_len > 0 && fc_off + fc_len <= header_len {
                match decode_single(&data[fc_off..fc_off + fc_len])? {
                    IonValue::Annotated(_, inner) => *inner,
                    other => other,
                }
            } else {
                IonValue::List(Vec::new())
            }
        } else {
            IonValue::List(Vec::new())
        };

        // Check payload SHA-1 if present in trailer
        let trailer = std::str::from_utf8(&data[ci_offset + ci_len..header_len]).unwrap_or("");
        if let Some(pos) = trailer.find("kfxgen_payload_sha1") {
            if let Some(vpos) = trailer[pos..].find("value:\"") {
                let start = pos + vpos + 7;
                if let Some(end_rel) = trailer[start..].find('"') {
                    let expected_sha1 = &trailer[start..start + end_rel];
                    let actual_sha1 = {
                        let mut hasher = Sha1::new();
                        hasher.update(&data[header_len..]);
                        hex::encode(hasher.finalize())
                    };
                    if actual_sha1 != expected_sha1 {
                        bail!("KFX payload SHA-1 verification failed");
                    }
                }
            }
        }

        let mut entities = Vec::with_capacity(index_len / 24);
        for chunk in data[index_offset..index_offset + index_len].chunks_exact(24) {
            let fid_sid = u32::from_le_bytes(chunk[0..4].try_into().unwrap());
            let ftype = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
            let rel_off = u64::from_le_bytes(chunk[8..16].try_into().unwrap()) as usize;
            let len = u64::from_le_bytes(chunk[16..24].try_into().unwrap()) as usize;

            let start = header_len
                .checked_add(rel_off)
                .ok_or_else(|| anyhow::anyhow!("Entity offset overflow"))?;
            let end = start
                .checked_add(len)
                .ok_or_else(|| anyhow::anyhow!("Entity length overflow"))?;
            if end > data.len() || len < 10 {
                bail!("KFX entity out of bounds");
            }
            let raw = &data[start..end];
            if &raw[0..4] != b"ENTY" {
                bail!("Invalid KFX entity header signature");
            }
            let e_hlen = u32::from_le_bytes(raw[6..10].try_into().unwrap()) as usize;
            if e_hlen > raw.len() {
                bail!("Invalid KFX entity header length");
            }
            if e_hlen > 10 {
                let einfo = decode_single(&raw[10..e_hlen])?;
                if einfo.field(SID_COMPR_TYPE).and_then(IonValue::as_i64).unwrap_or(0) != 0
                    || einfo.field(SID_DRM_SCHEME).and_then(IonValue::as_i64).unwrap_or(0) != 0
                {
                    bail!("Compressed or DRM-protected KFX entities are not supported");
                }
            }
            let body = &raw[e_hlen..];
            let payload = if ftype == SID_RAW_MEDIA || ftype == SID_RAW_FONT {
                EntityPayload::Raw(body.to_vec())
            } else {
                EntityPayload::Ion(
                    decode_single(body)
                        .with_context(|| format!("Failed to decode Ion entity ${ftype}"))?,
                )
            };
            entities.push(KfxEntity {
                ftype,
                fid: if fid_sid == SID_EMPTY_ID {
                    None
                } else {
                    Some(fid_sid)
                },
                payload,
            });
        }

        Ok(Self {
            container_id,
            creator_app: String::new(),
            creator_version: String::new(),
            symtab,
            format_capabilities,
            entities,
        })
    }

    pub fn root_ion(&self, ftype: u32) -> Option<&IonValue> {
        self.entities.iter().find_map(|e| {
            if e.ftype == ftype && e.fid.is_none() {
                match &e.payload {
                    EntityPayload::Ion(v) => Some(v),
                    EntityPayload::Raw(_) => None,
                }
            } else {
                None
            }
        })
    }

    pub fn entity_ion(&self, ftype: u32, fid: u32) -> Option<&IonValue> {
        self.entities.iter().find_map(|e| {
            if e.ftype == ftype && e.fid == Some(fid) {
                match &e.payload {
                    EntityPayload::Ion(v) => Some(v),
                    EntityPayload::Raw(_) => None,
                }
            } else {
                None
            }
        })
    }

    pub fn entity_raw(&self, ftype: u32, fid: u32) -> Option<&[u8]> {
        self.entities.iter().find_map(|e| {
            if e.ftype == ftype && e.fid == Some(fid) {
                match &e.payload {
                    EntityPayload::Raw(b) => Some(b.as_slice()),
                    EntityPayload::Ion(_) => None,
                }
            } else {
                None
            }
        })
    }

    pub fn extract_metadata(&self) -> KfxBookMetadata {
        let mut title = String::new();
        let mut authors = Vec::new();
        let mut cde_content_type = String::new();
        let mut cover_resource = None;

        if let Some(md) = self.root_ion(490) {
            if let Some(cats) = md.field(491).and_then(IonValue::as_list) {
                for cat in cats {
                    if cat.field(495).and_then(IonValue::as_str) == Some("kindle_title_metadata") {
                        if let Some(entries) = cat.field(258).and_then(IonValue::as_list) {
                            for entry in entries {
                                let key = entry.field(492).and_then(IonValue::as_str).unwrap_or("");
                                let val = entry.field(307).and_then(IonValue::as_str).unwrap_or("");
                                match key {
                                    "title" => title = val.to_owned(),
                                    "author" if !val.is_empty() => authors.push(val.to_owned()),
                                    "cde_content_type" => cde_content_type = val.to_owned(),
                                    "cover_image" if !val.is_empty() => {
                                        cover_resource = Some(val.to_owned())
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
        }
        KfxBookMetadata {
            title,
            authors,
            cde_content_type,
            cover_resource,
        }
    }

    pub fn extract_cover_bytes(&self) -> Option<(&'static str, Vec<u8>)> {
        let meta = self.extract_metadata();
        let res_name = meta.cover_resource?;
        let res_sid = self.symtab.lookup(&res_name)?;
        let res = self.entity_ion(164, res_sid)?;
        let loc = res.field(165).and_then(IonValue::as_str)?;
        let raw_sid = self.symtab.lookup(loc)?;
        let raw = self.entity_raw(SID_RAW_MEDIA, raw_sid)?;
        let ext = match res.field(161).and_then(IonValue::as_symbol) {
            Some(284) => "png",
            Some(286) => "gif",
            _ => "jpg",
        };
        Some((ext, raw.to_vec()))
    }
}

// ============================================================================
// Pure-Rust Fixed-Layout Comic KFX Writer & Validator
// ============================================================================

pub fn write_comic_with_progress<F>(
    pages: &[PreparedPage],
    output: &Path,
    title: &str,
    author: &str,
    direction: &str,
    identity: &str,
    mut progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    if pages.is_empty() {
        bail!("A comic needs at least one image.");
    }
    if direction != "rtl" && direction != "ltr" {
        bail!("Unknown reading direction.");
    }
    let total_pages = pages.len();
    progress(
        &format!("Building the comic · packing page 1 of {total_pages}"),
        0.02,
    );

    let id_uuid = Uuid::parse_str(identity).context("Invalid comic book identity")?;
    let content_id = id_uuid.simple().to_string().to_uppercase();
    let container_id = make_container_id(&format!("comic:{identity}"));

    let mut symtab = SymbolTable::new();
    let nav_id = symtab.intern(&Uuid::new_v5(&id_uuid, b"nav").to_string());
    let section_ids: Vec<u32> = (0..pages.len())
        .map(|i| symtab.intern(&format!("c{i}")))
        .collect();
    let resource_ids: Vec<u32> = (0..pages.len())
        .map(|i| symtab.intern(&format!("e{i}")))
        .collect();
    let story_ids: Vec<u32> = (0..pages.len())
        .map(|i| symtab.intern(&format!("l{i}")))
        .collect();
    let raw_ids: Vec<u32> = (0..pages.len())
        .map(|i| symtab.intern(&format!("resource/rsrc{i}")))
        .collect();

    let reading_order = IonValue::List(vec![IonValue::Struct(vec![
        (178, IonValue::Symbol(351)),
        (
            170,
            IonValue::List(section_ids.iter().copied().map(IonValue::Symbol).collect()),
        ),
    ])]);

    let mut entities: Vec<KfxEntity> = Vec::new();

    // $585 content_features
    let feature_entry = |ns: &str, name: &str| {
        IonValue::Struct(vec![
            (586, IonValue::String(ns.into())),
            (492, IonValue::String(name.into())),
            (
                589,
                IonValue::Struct(vec![(
                    SID_VERSION,
                    IonValue::Struct(vec![(587, IonValue::Int(2)), (588, IonValue::Int(0))]),
                )]),
            ),
        ])
    };
    entities.push(KfxEntity {
        ftype: 585,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(
            590,
            IonValue::List(vec![
                feature_entry("com.amazon.yjconversion", "yj_non_pdf_fixed_layout"),
                feature_entry("com.amazon.yjconversion", "yj_publisher_panels"),
                feature_entry("SDK.Marker", "CanonicalFormat"),
            ]),
        )])),
    });

    // $490 book_metadata
    let kv = |k: &str, v: IonValue| {
        IonValue::Struct(vec![(492, IonValue::String(k.into())), (307, v)])
    };
    let mut title_entries = vec![
        kv("ASIN", IonValue::String(content_id.clone())),
        kv("asset_id", IonValue::String(container_id.clone())),
        kv("book_id", IonValue::String(identity.into())),
        kv("cde_content_type", IonValue::String("PDOC".into())),
        kv("content_id", IonValue::String(content_id)),
        kv("cover_image", IonValue::String("e0".into())),
        kv("is_sample", IonValue::Bool(false)),
        kv("language", IonValue::String("en-US".into())),
        kv("override_kindle_font", IonValue::Bool(false)),
        kv("title", IonValue::String(title.into())),
    ];
    for name in author.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        title_entries.push(kv("author", IonValue::String(name.into())));
    }
    entities.push(KfxEntity {
        ftype: 490,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(
            491,
            IonValue::List(vec![
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_capability_metadata".into())),
                    (
                        258,
                        IonValue::List(vec![
                            kv("yj_publisher_panels", IonValue::Int(1)),
                            kv("yj_fixed_layout", IonValue::Int(1)),
                        ]),
                    ),
                ]),
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_title_metadata".into())),
                    (258, IonValue::List(title_entries)),
                ]),
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_ebook_metadata".into())),
                    (258, IonValue::List(vec![kv("selection", IonValue::String("enabled".into()))])),
                ]),
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_audit_metadata".into())),
                    (
                        258,
                        IonValue::List(vec![
                            kv("file_creator", IonValue::String("Kindle Thing".into())),
                            kv("creator_version", IonValue::String(env!("CARGO_PKG_VERSION").into())),
                        ]),
                    ),
                ]),
            ]),
        )])),
    });

    // $258 metadata
    entities.push(KfxEntity {
        ftype: 258,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(169, reading_order.clone())])),
    });

    // $538 document_data
    let dir_sid = if direction == "rtl" { 375 } else { 376 };
    entities.push(KfxEntity {
        ftype: 538,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (16, IonValue::dec_int(16)),
            (560, IonValue::Symbol(557)),
            (8, IonValue::Int(1000 + pages.len() as i128 * 3)), // max_id
            (192, IonValue::Symbol(dir_sid)),
            (581, IonValue::Symbol(441)),
            (169, reading_order),
        ])),
    });

    // $389 book_navigation
    let nav_unit = IonValue::Annotated(
        vec![393],
        Box::new(IonValue::Struct(vec![
            (238, IonValue::Symbol(233)),
            (241, IonValue::Struct(vec![(244, IonValue::String("cover-nav-unit".into()))])),
            (
                246,
                IonValue::Struct(vec![(155, IonValue::Int(1000)), (143, IonValue::Int(0))]),
            ),
        ])),
    );
    let nav_container = IonValue::Annotated(
        vec![391],
        Box::new(IonValue::Struct(vec![
            (235, IonValue::Symbol(236)),
            (239, IonValue::Symbol(nav_id)),
            (247, IonValue::List(vec![nav_unit])),
        ])),
    );
    entities.push(KfxEntity {
        ftype: 389,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(vec![IonValue::Struct(vec![
            (178, IonValue::Symbol(351)),
            (392, IonValue::List(vec![nav_container])),
        ])])),
    });

    let mut positions = Vec::with_capacity(pages.len());
    let mut offsets = Vec::with_capacity(pages.len() * 3 + 1);
    let mut locations = Vec::with_capacity(pages.len());
    let mut contains = Vec::with_capacity(pages.len() * 4);
    let mut dependencies = Vec::with_capacity(pages.len() * 2);

    let mut last_pack_report = Instant::now() - Duration::from_secs(1);
    for (index, page) in pages.iter().enumerate() {
        let w = page.width as i128;
        let h = page.height as i128;
        let section = section_ids[index];
        let story = story_ids[index];
        let resource = resource_ids[index];
        let raw_id = raw_ids[index];
        let eid = 1000 + index as i128 * 3;

        // $260 section
        entities.push(KfxEntity {
            ftype: 260,
            fid: Some(section),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (174, IonValue::Symbol(section)),
                (
                    141,
                    IonValue::List(vec![IonValue::Struct(vec![
                        (155, IonValue::Int(eid)),
                        (176, IonValue::Symbol(story)),
                        (66, IonValue::Int(w)),
                        (67, IonValue::Int(h)),
                        (156, IonValue::Symbol(326)),
                        (140, IonValue::Symbol(320)),
                        (159, IonValue::Symbol(270)),
                    ])]),
                ),
            ])),
        });

        // $259 storyline
        entities.push(KfxEntity {
            ftype: 259,
            fid: Some(story),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (176, IonValue::Symbol(story)),
                (
                    146,
                    IonValue::List(vec![IonValue::Struct(vec![
                        (155, IonValue::Int(eid + 1)),
                        (56, IonValue::Int(w)),
                        (57, IonValue::Int(h)),
                        (546, IonValue::Symbol(377)),
                        (156, IonValue::Symbol(323)),
                        (159, IonValue::Symbol(270)),
                        (
                            146,
                            IonValue::List(vec![IonValue::Struct(vec![
                                (155, IonValue::Int(eid + 2)),
                                (56, IonValue::Int(w)),
                                (57, IonValue::Int(h)),
                                (175, IonValue::Symbol(resource)),
                                (546, IonValue::Symbol(377)),
                                (159, IonValue::Symbol(271)),
                                (183, IonValue::Symbol(324)),
                            ])]),
                        ),
                    ])]),
                ),
            ])),
        });

        // $164 external_resource ($284 = PNG, $285 = JPEG)
        let format_sid = if page.format == "png" { 284 } else { 285 };
        entities.push(KfxEntity {
            ftype: 164,
            fid: Some(resource),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (161, IonValue::Symbol(format_sid)),
                (165, IonValue::String(format!("resource/rsrc{index}"))),
                (422, IonValue::dec_int(w)),
                (423, IonValue::dec_int(h)),
                (175, IonValue::Symbol(resource)),
            ])),
        });

        // $417 bcRawMedia
        let image_bytes = fs::read(&page.path)
            .with_context(|| format!("Couldn't read prepared page {}", page.path.display()))?;
        if sha256_hex(&image_bytes) != page.sha256 {
            bail!("A prepared image changed during conversion.");
        }
        entities.push(KfxEntity {
            ftype: SID_RAW_MEDIA,
            fid: Some(raw_id),
            payload: EntityPayload::Raw(image_bytes),
        });

        positions.push(IonValue::Struct(vec![
            (
                181,
                IonValue::List(vec![
                    IonValue::Int(eid),
                    IonValue::Int(eid + 1),
                    IonValue::Int(eid + 2),
                ]),
            ),
            (174, IonValue::Symbol(section)),
        ]));
        for off in 0..3i128 {
            offsets.push(IonValue::Struct(vec![
                (184, IonValue::Int(index as i128 * 3 + off)),
                (185, IonValue::Int(eid + off)),
            ]));
        }
        locations.push(IonValue::Struct(vec![
            (155, IonValue::Int(eid)),
            (143, IonValue::Int(0)),
        ]));
        contains.extend([
            IonValue::Symbol(section),
            IonValue::Symbol(story),
            IonValue::Symbol(resource),
            IonValue::Symbol(raw_id),
        ]);
        dependencies.push(IonValue::Struct(vec![
            (155, IonValue::Symbol(section)),
            (254, IonValue::List(vec![IonValue::Symbol(resource)])),
        ]));
        dependencies.push(IonValue::Struct(vec![
            (155, IonValue::Symbol(resource)),
            (254, IonValue::List(vec![IonValue::Symbol(raw_id)])),
        ]));

        let done = index + 1;
        if done == total_pages || last_pack_report.elapsed() >= Duration::from_millis(60) {
            progress(
                &format!("Building the comic · packing page {done} of {total_pages}"),
                0.02 + 0.43 * (done as f32 / total_pages as f32),
            );
            last_pack_report = Instant::now();
        }
    }
    offsets.push(IonValue::Struct(vec![
        (184, IonValue::Int(pages.len() as i128 * 3)),
        (185, IonValue::Int(0)),
    ]));

    // $264, $265, $550, $395, $419
    entities.push(KfxEntity {
        ftype: 264,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(positions)),
    });
    entities.push(KfxEntity {
        ftype: 265,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(offsets)),
    });
    entities.push(KfxEntity {
        ftype: 550,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(vec![IonValue::Struct(vec![(
            182,
            IonValue::List(locations),
        )])])),
    });
    entities.push(KfxEntity {
        ftype: 395,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(247, IonValue::List(Vec::new()))])),
    });
    entities.push(KfxEntity {
        ftype: SID_ENTITY_MAP,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (
                252,
                IonValue::List(vec![IonValue::Struct(vec![
                    (155, IonValue::String(container_id.clone())),
                    (181, IonValue::List(contains)),
                ])]),
            ),
            (253, IonValue::List(dependencies)),
        ])),
    });

    progress("Building the comic · encoding KFX container", 0.48);
    let container = KfxContainer {
        container_id,
        creator_app: "Kindle Thing".into(),
        creator_version: env!("CARGO_PKG_VERSION").into(),
        symtab,
        format_capabilities: IonValue::List(Vec::new()),
        entities,
    };
    let encoded = container.serialize();
    if encoded.is_empty() {
        bail!("The KFX encoder produced no output.");
    }
    progress(
        &format!(
            "Building the comic · writing KFX ({:.1} MB)",
            encoded.len() as f64 / 1_048_576.0
        ),
        0.56,
    );
    fs::write(output, &encoded)?;
    validate_comic_with_progress(output, pages, title, direction, |msg, frac| {
        progress(msg, 0.62 + 0.38 * frac.clamp(0.0, 1.0));
    })
}

#[cfg(test)]
pub fn validate_comic(
    output: &Path,
    pages: &[PreparedPage],
    title: &str,
    direction: &str,
) -> Result<ValidationSummary> {
    validate_comic_with_progress(output, pages, title, direction, |_, _| {})
}

pub fn validate_comic_with_progress<F>(
    output: &Path,
    pages: &[PreparedPage],
    title: &str,
    direction: &str,
    mut progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    progress("Validating KFX · reading container", 0.05);
    let data = fs::read(output)?;
    let container = KfxContainer::deserialize(&data)?;

    let reading_orders = container
        .root_ion(258)
        .and_then(|m| m.field(169))
        .and_then(IonValue::as_list)
        .ok_or_else(|| anyhow::anyhow!("KFX reading order is missing."))?;
    let section_list = reading_orders
        .first()
        .and_then(|ro| ro.field(170))
        .and_then(IonValue::as_list)
        .ok_or_else(|| anyhow::anyhow!("KFX section list is missing."))?;
    if section_list.len() != pages.len() {
        bail!("The converted page count does not match the source.");
    }

    let total = pages.len();
    let mut last_report = Instant::now() - Duration::from_secs(1);
    for (idx, (section_sym, expected)) in section_list.iter().zip(pages.iter()).enumerate() {
        let section_sid = section_sym
            .as_symbol()
            .ok_or_else(|| anyhow::anyhow!("Invalid section symbol"))?;
        let section = container
            .entity_ion(260, section_sid)
            .ok_or_else(|| anyhow::anyhow!("Missing section entity"))?;
        let story_sid = section
            .field(141)
            .and_then(IonValue::as_list)
            .and_then(|l| l.first())
            .and_then(|p| p.field(176))
            .and_then(IonValue::as_symbol)
            .ok_or_else(|| anyhow::anyhow!("Missing storyline reference"))?;
        let story = container
            .entity_ion(259, story_sid)
            .ok_or_else(|| anyhow::anyhow!("Missing storyline entity"))?;
        let res_sid = story
            .field(146)
            .and_then(IonValue::as_list)
            .and_then(|l| l.first())
            .and_then(|p| p.field(146))
            .and_then(IonValue::as_list)
            .and_then(|l| l.first())
            .and_then(|p| p.field(175))
            .and_then(IonValue::as_symbol)
            .ok_or_else(|| anyhow::anyhow!("Missing resource reference"))?;
        let resource = container
            .entity_ion(164, res_sid)
            .ok_or_else(|| anyhow::anyhow!("Missing external_resource entity"))?;
        let loc = resource
            .field(165)
            .and_then(IonValue::as_str)
            .ok_or_else(|| anyhow::anyhow!("Missing resource location"))?;
        let raw_sid = container
            .symtab
            .lookup(loc)
            .ok_or_else(|| anyhow::anyhow!("Unknown raw media symbol {loc}"))?;
        let raw = container
            .entity_raw(SID_RAW_MEDIA, raw_sid)
            .ok_or_else(|| anyhow::anyhow!("Missing raw media entity"))?;
        if sha256_hex(raw) != expected.sha256 {
            bail!("A converted page is missing or out of order.");
        }
        let expected_fmt = if expected.format == "png" { 284 } else { 285 };
        if resource.field(161).and_then(IonValue::as_symbol) != Some(expected_fmt) {
            bail!("A converted page format did not match.");
        }
        let w = resource.field(422).and_then(IonValue::as_i64).unwrap_or(0) as u32;
        let h = resource.field(423).and_then(IonValue::as_i64).unwrap_or(0) as u32;
        if (w, h) != (expected.width, expected.height) {
            bail!("A converted page changed dimensions.");
        }
        let done = idx + 1;
        if done == total || last_report.elapsed() >= Duration::from_millis(60) {
            progress(
                &format!("Validating KFX · page {done} of {total}"),
                0.10 + 0.82 * (done as f32 / total as f32),
            );
            last_report = Instant::now();
        }
    }

    let meta = container.extract_metadata();
    if meta.title != title || meta.cde_content_type != "PDOC" {
        bail!("The converted book metadata is incorrect.");
    }
    let expected_dir = if direction == "rtl" { 375 } else { 376 };
    let actual_dir = container
        .root_ion(538)
        .and_then(|d| d.field(192))
        .and_then(IonValue::as_symbol);
    if actual_dir != Some(expected_dir) {
        bail!("The converted reading direction is incorrect.");
    }

    progress("Validating KFX · computing checksum", 0.96);
    let summary = ValidationSummary {
        sha256: sha256_hex(&data),
        bytes: data.len() as u64,
        pages: pages.len(),
    };
    progress("Validating KFX · complete", 1.0);
    Ok(summary)
}

pub(crate) fn fragment_order(ftype: u32) -> usize {
    const ORDER: &[u32] = &[
        585, 490, 258, 538, 389, 390, 260, 259, 145, 756, 692, 157, 391, 266, 394, 264, 265, 550,
        597, 395, 262, 164, 418, 417, 419,
    ];
    ORDER.iter().position(|&t| t == ftype).unwrap_or(ORDER.len())
}

pub fn validate_reflowable(output: &Path, title: &str) -> Result<ValidationSummary> {
    let data = fs::read(output)?;
    let container = KfxContainer::deserialize(&data)?;
    let meta = container.extract_metadata();
    if meta.cde_content_type != "PDOC" || meta.title != title {
        bail!("The converted book did not pass KFX validation.");
    }
    let has_sections = container
        .root_ion(258)
        .and_then(|m| m.field(169))
        .and_then(IonValue::as_list)
        .and_then(|ros| ros.first())
        .and_then(|ro| ro.field(170))
        .and_then(IonValue::as_list)
        .is_some_and(|secs| !secs.is_empty());
    if !has_sections {
        bail!("The converted book contains no readable sections.");
    }
    Ok(ValidationSummary {
        sha256: sha256_hex(&data),
        bytes: data.len() as u64,
        pages: 0,
    })
}
