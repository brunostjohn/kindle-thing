use crate::engine::{
    images::{PreparedPage, sha256_hex},
    ion::{
        IonValue, SID_NAME, SID_VERSION, SymbolTable, YJ_SYMBOLS_MAX_ID, decode_doc, decode_single,
        encode_doc,
    },
};
use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use sha1::{Digest as _, Sha1};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    io::Read,
    path::Path,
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

const ROOT_FRAGMENT_TYPES: &[u32] = &[
    258, 262, 264, 265, 270, 389, 390, 395, 419, 490, 538, 550, 585, 593, 611, 621,
];

const EID_REF_FIELDS: &[u32] = &[155, 163, 185, 474, 598, 754];

const MAX_CONTENT_FRAGMENT_SIZE: usize = 8192;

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

fn is_root_type(ftype: u32) -> bool {
    ROOT_FRAGMENT_TYPES.contains(&ftype)
}

fn make_container_id(seed: &str) -> String {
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

pub fn write_comic(
    pages: &[PreparedPage],
    output: &Path,
    title: &str,
    author: &str,
    direction: &str,
    identity: &str,
) -> Result<ValidationSummary> {
    if pages.is_empty() {
        bail!("A comic needs at least one image.");
    }
    if direction != "rtl" && direction != "ltr" {
        bail!("Unknown reading direction.");
    }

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

        // $164 external_resource
        entities.push(KfxEntity {
            ftype: 164,
            fid: Some(resource),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (161, IonValue::Symbol(285)), // JPEG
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
    fs::write(output, &encoded)?;
    validate_comic(output, pages, title, direction)
}

pub fn validate_comic(
    output: &Path,
    pages: &[PreparedPage],
    title: &str,
    direction: &str,
) -> Result<ValidationSummary> {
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

    for (section_sym, expected) in section_list.iter().zip(pages.iter()) {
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
        let w = resource.field(422).and_then(IonValue::as_i64).unwrap_or(0) as u32;
        let h = resource.field(423).and_then(IonValue::as_i64).unwrap_or(0) as u32;
        if (w, h) != (expected.width, expected.height) {
            bail!("A converted page changed dimensions.");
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

    Ok(ValidationSummary {
        sha256: sha256_hex(&data),
        bytes: data.len() as u64,
        pages: pages.len(),
    })
}

// ============================================================================
// Pure-Rust KPF (Kindle Previewer output) → Reflowable KFX Repackager
// ============================================================================

fn unwrap_kdf_fingerprints(raw: &[u8]) -> Vec<u8> {
    const FINGERPRINT_OFFSET: usize = 1024;
    const FINGERPRINT_LEN: usize = 1024;
    const STRIDE: usize = 1024 * 1024;
    const SIG: [u8; 4] = [0xFA, 0x50, 0x0A, 0x5F];

    if raw.len() < FINGERPRINT_OFFSET + FINGERPRINT_LEN
        || raw[FINGERPRINT_OFFSET..FINGERPRINT_OFFSET + 4] != SIG
    {
        return raw.to_vec();
    }
    let mut data = raw.to_vec();
    let mut offset = FINGERPRINT_OFFSET;
    while data.len() >= offset + FINGERPRINT_LEN && data[offset..offset + 4] == SIG {
        data.drain(offset..offset + FINGERPRINT_LEN);
        offset += STRIDE;
    }
    data
}

fn normalize_resource_location(loc: &str) -> String {
    let trimmed = loc.trim_start_matches("res/").trim_start_matches('/');
    if trimmed.starts_with("resource/") {
        trimmed.to_owned()
    } else {
        format!("resource/{trimmed}")
    }
}

fn is_font_bytes(data: &[u8]) -> bool {
    if data.len() < 4 {
        return false;
    }
    matches!(
        &data[0..4],
        b"OTTO" | b"true" | b"ttcf" | b"wOFF" | b"wOF2" | [0x00, 0x01, 0x00, 0x00]
    )
}

fn format_string_to_sid(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "png" => Some(284),
        "jpg" | "jpeg" => Some(285),
        "gif" => Some(286),
        "pobject" => Some(287),
        "pbm" => Some(420),
        "jxr" => Some(548),
        "pdf" => Some(565),
        "bmp" => Some(599),
        "tiff" | "tif" => Some(600),
        "bpg" => Some(612),
        _ => None,
    }
}

struct KpfConverter {
    kdf_symtab: SymbolTable,
    out_symtab: SymbolTable,
    kfxid_translation: HashMap<i64, String>,
    structures: HashMap<String, IonValue>,
    eid_map: HashMap<String, i64>,
    next_eid: i64,
}

impl KpfConverter {
    fn new(kdf_symtab: SymbolTable, kfxid_translation: HashMap<i64, String>) -> Self {
        Self {
            kdf_symtab,
            out_symtab: SymbolTable::new(),
            kfxid_translation,
            structures: HashMap::new(),
            eid_map: HashMap::new(),
            next_eid: 1000,
        }
    }

    fn assign_eid(&mut self, name: &str) -> i64 {
        if let Some(&eid) = self.eid_map.get(name) {
            return eid;
        }
        let eid = self.next_eid;
        self.next_eid += 1;
        self.eid_map.insert(name.to_owned(), eid);
        eid
    }

    fn resolve_kfx_id_name(&self, val: &IonValue) -> Option<String> {
        match val {
            IonValue::Annotated(annots, inner) if annots.contains(&598) => match inner.as_ref() {
                IonValue::String(s) => Some(s.clone()),
                IonValue::Int(n) => self.kfxid_translation.get(&(*n as i64)).cloned(),
                IonValue::Symbol(sid) => self.kdf_symtab.local_name(*sid).map(str::to_owned),
                _ => None,
            },
            IonValue::Symbol(sid) => self.kdf_symtab.local_name(*sid).map(str::to_owned),
            IonValue::String(s) => Some(s.clone()),
            _ => None,
        }
    }

    fn collect_eids_from_value(&mut self, val: &IonValue, ftype: u32) {
        match val {
            IonValue::Annotated(annots, inner) => {
                if annots.contains(&598) {
                    return;
                }
                self.collect_eids_from_value(inner, ftype);
            }
            IonValue::List(items) | IonValue::SExp(items) => {
                for item in items {
                    self.collect_eids_from_value(item, ftype);
                }
            }
            IonValue::Struct(fields) => {
                for (k, v) in fields {
                    if *k > self.kdf_symtab.yj_max_id {
                        continue;
                    }
                    if ftype != 597 && EID_REF_FIELDS.contains(k) {
                        if let Some(name) = self.resolve_kfx_id_name(v) {
                            self.assign_eid(&name);
                            continue;
                        }
                    }
                    self.collect_eids_from_value(v, ftype);
                }
            }
            _ => {}
        }
    }

    fn transform_value(&mut self, val: &IonValue, ftype: u32, parent_key: Option<u32>, depth: usize) -> IonValue {
        if depth > 64 {
            return val.clone();
        }
        match val {
            IonValue::Annotated(annots, inner) => {
                if annots.contains(&608) {
                    return self.transform_value(inner, ftype, parent_key, depth + 1);
                }
                if annots.contains(&598) {
                    if let Some(name) = self.resolve_kfx_id_name(val) {
                        if let Some(pk) = parent_key {
                            if ftype != 597 && EID_REF_FIELDS.contains(&pk) {
                                if let Some(&eid) = self.eid_map.get(&name) {
                                    return IonValue::Int(eid as i128);
                                }
                            }
                        }
                        return IonValue::Symbol(self.out_symtab.intern(&name));
                    }
                }
                let remapped_annots: Vec<u32> = annots
                    .iter()
                    .filter(|&&a| a <= YJ_SYMBOLS_MAX_ID)
                    .copied()
                    .collect();
                let transformed = self.transform_value(inner, ftype, parent_key, depth + 1);
                if remapped_annots.is_empty() {
                    transformed
                } else {
                    IonValue::Annotated(remapped_annots, Box::new(transformed))
                }
            }
            IonValue::Float(f) => IonValue::dec_from_f64(*f),
            IonValue::Symbol(sid) => {
                if *sid > self.kdf_symtab.yj_max_id {
                    if let Some(name) = self.kdf_symtab.local_name(*sid).map(str::to_owned) {
                        if let Some(pk) = parent_key {
                            if ftype != 597 && EID_REF_FIELDS.contains(&pk) {
                                if let Some(&eid) = self.eid_map.get(&name) {
                                    return IonValue::Int(eid as i128);
                                }
                            }
                        }
                        return IonValue::Symbol(self.out_symtab.intern(&name));
                    }
                }
                IonValue::Symbol(*sid)
            }
            IonValue::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    if parent_key == Some(146) {
                        // Inline $608 structure references inside content_list ($146)
                        if let Some(name) = self.resolve_kfx_id_name(item) {
                            if let Some(structure) = self.structures.get(&name).cloned() {
                                out.push(self.transform_value(&structure, ftype, Some(146), depth + 1));
                                continue;
                            }
                        }
                    }
                    out.push(self.transform_value(item, ftype, parent_key, depth + 1));
                }
                IonValue::List(out)
            }
            IonValue::SExp(items) => IonValue::SExp(
                items
                    .iter()
                    .map(|item| self.transform_value(item, ftype, parent_key, depth + 1))
                    .collect(),
            ),
            IonValue::Struct(fields) => {
                let mut out = Vec::with_capacity(fields.len());
                for (k, v) in fields {
                    // Strip KDF-local debug/source-map fields (outside YJ_symbols)
                    if *k > self.kdf_symtab.yj_max_id {
                        continue;
                    }
                    // Strip KDF-only fields in specific fragments
                    if ftype == 585 && *k == 598 {
                        continue;
                    }
                    if ftype == 538 && *k == 597 {
                        continue;
                    }
                    if ftype == 550 && *k == 178 {
                        continue;
                    }
                    // Map $598 (kfx_id) -> $155 (id) everywhere except $597 (auxiliary_data)
                    let out_key = if *k == 598 && ftype != 597 { 155 } else { *k };

                    // Map string image format in $164.$161 to YJ symbol
                    if *k == 161 {
                        if let Some(fmt) = v.as_str() {
                            if let Some(sid) = format_string_to_sid(fmt) {
                                out.push((out_key, IonValue::Symbol(sid)));
                                continue;
                            }
                        }
                    }
                    // Normalize external resource path in $165
                    if *k == 165 {
                        if let Some(loc) = v.as_str() {
                            out.push((out_key, IonValue::String(normalize_resource_location(loc))));
                            continue;
                        }
                    }

                    let mut new_val = self.transform_value(v, ftype, Some(*k), depth + 1);
                    // In $266 (anchor), remove zero offset ($143 == 0) inside $183
                    if ftype == 266 && out_key == 183 {
                        if new_val.field(143).and_then(IonValue::as_i64) == Some(0) {
                            new_val.remove_field(143);
                        }
                    }
                    out.push((out_key, new_val));
                }
                IonValue::Struct(out)
            }
            other => other.clone(),
        }
    }
}

fn extract_inline_content_strings(
    val: &mut IonValue,
    symtab: &mut SymbolTable,
    content_fragments: &mut Vec<(u32, Vec<String>)>,
    current_bytes: &mut usize,
) {
    match val {
        IonValue::Annotated(_, inner) => {
            extract_inline_content_strings(inner, symtab, content_fragments, current_bytes);
        }
        IonValue::List(items) | IonValue::SExp(items) => {
            for item in items {
                extract_inline_content_strings(item, symtab, content_fragments, current_bytes);
            }
        }
        IonValue::Struct(fields) => {
            for (k, v) in fields.iter_mut() {
                if *k == 145 {
                    if let IonValue::String(text) = v {
                        let s = std::mem::take(text);
                        let s_len = s.len();
                        if content_fragments.is_empty()
                            || *current_bytes >= MAX_CONTENT_FRAGMENT_SIZE
                        {
                            let name = format!("content_{}", content_fragments.len() + 1);
                            let sid = symtab.intern(&name);
                            content_fragments.push((sid, Vec::new()));
                            *current_bytes = 0;
                        }
                        let (frag_sid, strings) = content_fragments.last_mut().unwrap();
                        let idx = strings.len() as i128;
                        strings.push(s);
                        *current_bytes += s_len;
                        *v = IonValue::Struct(vec![
                            (SID_NAME, IonValue::Symbol(*frag_sid)),
                            (403, IonValue::Int(idx)),
                        ]);
                        continue;
                    }
                }
                extract_inline_content_strings(v, symtab, content_fragments, current_bytes);
            }
        }
        _ => {}
    }
}

fn collect_referenced_symbols(val: &IonValue, key_filter: u32, out: &mut BTreeSet<u32>) {
    match val {
        IonValue::Annotated(_, inner) => collect_referenced_symbols(inner, key_filter, out),
        IonValue::List(items) | IonValue::SExp(items) => {
            for item in items {
                collect_referenced_symbols(item, key_filter, out);
            }
        }
        IonValue::Struct(fields) => {
            for (k, v) in fields {
                if *k == key_filter {
                    if let Some(sid) = v.as_symbol() {
                        out.insert(sid);
                    }
                }
                collect_referenced_symbols(v, key_filter, out);
            }
        }
        _ => {}
    }
}

pub fn convert_kpf_to_kfx(
    kpf_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    work_dir: &Path,
) -> Result<ValidationSummary> {
    let file = fs::File::open(kpf_path)
        .with_context(|| format!("Couldn't open KPF {}", kpf_path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("KPF file is not a valid ZIP archive")?;

    // Find book.kdf and optional book.kcb
    let mut kdf_entry_name: Option<String> = None;
    let mut kcb_version: Option<String> = None;
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        let name = entry.name()?.into_owned();
        if name.ends_with(".kdf") {
            kdf_entry_name = Some(name);
        }
    }
    let kdf_name = kdf_entry_name.ok_or_else(|| anyhow::anyhow!("KPF contains no .kdf database"))?;
    let kdf_dir = Path::new(&kdf_name)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    if let Ok(mut kcb_file) = archive.by_name("book.kcb") {
        let mut s = String::new();
        if kcb_file.read_to_string(&mut s).is_ok() {
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&s) {
                if let Some(ver) = json["metadata"]["tool_version"].as_str() {
                    kcb_version = Some(ver.to_owned());
                }
            }
        }
    }

    let mut raw_kdf = Vec::new();
    archive.by_name(&kdf_name)?.read_to_end(&mut raw_kdf)?;
    let unwrapped = unwrap_kdf_fingerprints(&raw_kdf);

    let temp_db = work_dir.join(format!("kdf-{}.sqlite", Uuid::new_v4()));
    fs::write(&temp_db, &unwrapped)?;
    let db_result = (|| -> Result<KfxContainer> {
        let conn = Connection::open(&temp_db).context("Couldn't open unwrapped KDF SQLite database")?;

        let tables: HashSet<String> = {
            let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type='table'")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<HashSet<_>>>()?
        };

        let mut kfxid_translation = HashMap::new();
        if tables.contains("kfxid_translation") {
            let mut stmt = conn.prepare("SELECT eid, kfxid FROM kfxid_translation")?;
            let rows = stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?;
            for row in rows {
                let (eid, kfxid) = row?;
                kfxid_translation.insert(eid, kfxid);
            }
        }

        // Load KDF symbol table
        let kdf_symtab = {
            let raw: Option<Vec<u8>> = conn
                .query_row(
                    "SELECT payload_value FROM fragments WHERE id = '$ion_symbol_table'",
                    [],
                    |row| row.get(0),
                )
                .ok();
            if let Some(bytes) = raw {
                SymbolTable::from_ion(&decode_single(&bytes)?)?
            } else {
                SymbolTable::new()
            }
        };

        // Load fragments (applying local_delta_fragments if present)
        let mut raw_rows: BTreeMap<String, (String, Vec<u8>)> = BTreeMap::new();
        {
            let mut stmt = conn.prepare("SELECT id, payload_type, payload_value FROM fragments")?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })?;
            for row in rows {
                let (id, ptype, pval) = row?;
                raw_rows.insert(id, (ptype, pval));
            }
        }
        if tables.contains("local_delta_fragments") {
            let mut stmt = conn.prepare(
                "SELECT id, payload_type, payload_value, deleted FROM local_delta_fragments",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?;
            for row in rows {
                let (id, ptype, pval, deleted) = row?;
                if deleted != 0 {
                    raw_rows.remove(&id);
                } else {
                    raw_rows.insert(id, (ptype, pval));
                }
            }
        }

        let mut converter = KpfConverter::new(kdf_symtab, kfxid_translation);
        let mut raw_resources: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut parsed_blobs: Vec<(String, u32, IonValue)> = Vec::new();
        let mut spm_by_section: HashMap<String, Vec<(i64, String)>> = HashMap::new();
        let mut pid_counts: HashMap<String, i64> = HashMap::new();
        let mut dropped_aux_ids: HashSet<String> = HashSet::new();

        for (id, (ptype, pval)) in raw_rows {
            if id == "$ion_symbol_table" || id == "max_id" {
                continue;
            }
            if ptype == "path" {
                let rel_path = String::from_utf8(pval).context("Invalid KDF resource path")?;
                let zip_path = if kdf_dir.is_empty() {
                    rel_path.clone()
                } else {
                    format!("{kdf_dir}/{rel_path}")
                };
                let mut data = Vec::new();
                archive
                    .by_name(&zip_path)
                    .with_context(|| format!("Missing KPF resource {zip_path}"))?
                    .read_to_end(&mut data)?;
                raw_resources.insert(id, data);
                continue;
            }
            if ptype != "blob" {
                continue;
            }
            let docs = decode_doc(&pval)
                .with_context(|| format!("Failed to decode KDF fragment {id}"))?;
            if docs.is_empty() {
                continue;
            }
            let doc = docs.into_iter().next().unwrap();
            let (ftype, inner) = match doc {
                IonValue::Annotated(annots, inner) if !annots.is_empty() => (annots[0], *inner),
                _ => continue,
            };

            if ftype == 608 {
                converter.structures.insert(id, inner);
                continue;
            }
            if ftype == 609 {
                // section_position_id_map: {$174: section, $181: [[pid, eid_sym], ...]}
                if let Some(sec_name) = inner.field(174).and_then(|v| converter.resolve_kfx_id_name(v)) {
                    let mut entries = Vec::new();
                    if let Some(list) = inner.field(181).and_then(IonValue::as_list) {
                        for pair in list {
                            if let Some(pair_items) = pair.as_list() {
                                if pair_items.len() >= 2 {
                                    if let (Some(pid), Some(eid_name)) = (
                                        pair_items[0].as_i64(),
                                        converter.resolve_kfx_id_name(&pair_items[1]),
                                    ) {
                                        converter.assign_eid(&eid_name);
                                        entries.push((pid, eid_name));
                                    }
                                }
                            }
                        }
                    }
                    spm_by_section.insert(sec_name, entries);
                }
                continue;
            }
            if ftype == 611 {
                // yj.section_pid_count_map: {$181: [{$174: sec, $144: count}, ...]}
                if let Some(list) = inner.field(181).and_then(IonValue::as_list) {
                    for entry in list {
                        if let (Some(sec), Some(cnt)) = (
                            entry.field(174).and_then(|v| converter.resolve_kfx_id_name(v)),
                            entry.field(144).and_then(IonValue::as_i64),
                        ) {
                            pid_counts.insert(sec, cnt);
                        }
                    }
                }
                continue;
            }
            if ftype == 610 {
                // eidbucket — not needed in final KFX
                continue;
            }
            if ftype == 538 {
                // Record conversion-internal aux_data IDs referenced from document_data.$597
                if let Some(aux) = inner.field(597) {
                    if let Some(fields) = aux.as_struct() {
                        for (_, v) in fields {
                            if let Some(name) = converter.resolve_kfx_id_name(v) {
                                dropped_aux_ids.insert(name);
                            }
                        }
                    } else if let Some(name) = converter.resolve_kfx_id_name(aux) {
                        dropped_aux_ids.insert(name);
                    }
                }
            }
            parsed_blobs.push((id, ftype, inner));
        }

        // Pass 1: collect all EIDs from structures and blobs
        let struct_vals: Vec<IonValue> = converter.structures.values().cloned().collect();
        for sv in &struct_vals {
            converter.collect_eids_from_value(sv, 608);
        }
        for (_, ftype, val) in &parsed_blobs {
            converter.collect_eids_from_value(val, *ftype);
        }

        // Pass 2: transform kept blobs
        let mut entities: Vec<KfxEntity> = Vec::new();
        let mut content_fragments: Vec<(u32, Vec<String>)> = Vec::new();
        let mut current_content_bytes = 0usize;
        let mut font_resource_locs: HashSet<String> = HashSet::new();

        for (id, ftype, val) in parsed_blobs {
            if ftype == 597 && dropped_aux_ids.contains(&id) {
                continue;
            }
            if ftype == 270 || ftype == 593 || ftype == 419 || ftype == 264 || ftype == 265 {
                continue;
            }

            let fid = if is_root_type(ftype) {
                None
            } else {
                Some(converter.out_symtab.intern(&id))
            };

            let mut transformed = converter.transform_value(&val, ftype, None, 0);

            if ftype == 157 {
                if let Some(fid_sid) = fid {
                    transformed.set_field(173, IonValue::Symbol(fid_sid));
                }
            }
            if ftype == 259 {
                extract_inline_content_strings(
                    &mut transformed,
                    &mut converter.out_symtab,
                    &mut content_fragments,
                    &mut current_content_bytes,
                );
            }
            if ftype == 262 {
                // Collect font resource locations if present
                if let Some(loc) = transformed.field(165).and_then(IonValue::as_str) {
                    font_resource_locs.insert(normalize_resource_location(loc));
                }
            }
            if ftype == 164 {
                if let Some(mime) = transformed.field(162).and_then(IonValue::as_str) {
                    if mime.contains("font") {
                        if let Some(loc) = transformed.field(165).and_then(IonValue::as_str) {
                            font_resource_locs.insert(loc.to_owned());
                        }
                    }
                }
            }

            entities.push(KfxEntity {
                ftype,
                fid,
                payload: EntityPayload::Ion(transformed),
            });
        }

        // Add extracted $145 content fragments
        for (sid, strings) in content_fragments {
            entities.push(KfxEntity {
                ftype: 145,
                fid: Some(sid),
                payload: EntityPayload::Ion(IonValue::Struct(vec![
                    (SID_NAME, IonValue::Symbol(sid)),
                    (
                        146,
                        IonValue::List(strings.into_iter().map(IonValue::String).collect()),
                    ),
                ])),
            });
        }

        // Add raw media ($417) and raw font ($418) resources
        for (id, bytes) in raw_resources {
            let loc = normalize_resource_location(&id);
            let ftype = if font_resource_locs.contains(&loc) || is_font_bytes(&bytes) {
                SID_RAW_FONT
            } else {
                SID_RAW_MEDIA
            };
            let fid = converter.out_symtab.intern(&loc);
            entities.push(KfxEntity {
                ftype,
                fid: Some(fid),
                payload: EntityPayload::Raw(bytes),
            });
        }

        // Determine section reading order from $258 (metadata) or $538 (document_data)
        let section_order_sids: Vec<u32> = entities
            .iter()
            .find(|e| e.ftype == 258 && e.fid.is_none())
            .or_else(|| entities.iter().find(|e| e.ftype == 538 && e.fid.is_none()))
            .and_then(|e| match &e.payload {
                EntityPayload::Ion(v) => v
                    .field(169)
                    .and_then(IonValue::as_list)
                    .and_then(|ros| ros.first())
                    .and_then(|ro| ro.field(170))
                    .and_then(IonValue::as_list)
                    .map(|secs| secs.iter().filter_map(IonValue::as_symbol).collect()),
                _ => None,
            })
            .unwrap_or_default();

        // Build $264 (position_map) and $265 (position_id_offset)
        let mut pos_map_entries = Vec::new();
        let mut pid_offsets = Vec::new();
        let mut base_pid: i64 = 0;

        for &sec_sid in &section_order_sids {
            let sec_name = converter
                .out_symtab
                .local_name(sec_sid)
                .unwrap_or("")
                .to_owned();
            let mut sec_eids: Vec<i64> = Vec::new();
            let mut seen = HashSet::new();
            if let Some(spm) = spm_by_section.get(&sec_name) {
                let mut sorted = spm.clone();
                sorted.sort_by_key(|(pid, _)| *pid);
                for (pid_1based, eid_name) in &sorted {
                    if let Some(&eid) = converter.eid_map.get(eid_name) {
                        if seen.insert(eid) {
                            sec_eids.push(eid);
                        }
                        let pid = base_pid + (*pid_1based - 1).max(0);
                        pid_offsets.push(IonValue::Struct(vec![
                            (184, IonValue::Int(pid as i128)),
                            (185, IonValue::Int(eid as i128)),
                        ]));
                    }
                }
                let count = pid_counts
                    .get(&sec_name)
                    .copied()
                    .unwrap_or_else(|| sorted.last().map(|(p, _)| *p).unwrap_or(1));
                base_pid += count.max(1);
            }
            if !sec_eids.is_empty() {
                pos_map_entries.push(IonValue::Struct(vec![
                    (
                        181,
                        IonValue::List(sec_eids.into_iter().map(|e| IonValue::Int(e as i128)).collect()),
                    ),
                    (174, IonValue::Symbol(sec_sid)),
                ]));
            }
        }
        pid_offsets.push(IonValue::Struct(vec![
            (184, IonValue::Int(base_pid as i128)),
            (185, IonValue::Int(0)),
        ]));

        entities.push(KfxEntity {
            ftype: 264,
            fid: None,
            payload: EntityPayload::Ion(IonValue::List(pos_map_entries)),
        });
        entities.push(KfxEntity {
            ftype: 265,
            fid: None,
            payload: EntityPayload::Ion(IonValue::List(pid_offsets.clone())),
        });

        // Ensure $550 (location_map) exists
        if !entities.iter().any(|e| e.ftype == 550 && e.fid.is_none()) {
            let mut locs = Vec::new();
            let mut next_loc_pid = 0i64;
            for item in &pid_offsets {
                let pid = item.field(184).and_then(IonValue::as_i64).unwrap_or(0);
                let eid = item.field(185).and_then(IonValue::as_i64).unwrap_or(0);
                if eid > 0 && pid >= next_loc_pid {
                    locs.push(IonValue::Struct(vec![
                        (155, IonValue::Int(eid as i128)),
                        (143, IonValue::Int(0)),
                    ]));
                    next_loc_pid = pid + 128;
                }
            }
            entities.push(KfxEntity {
                ftype: 550,
                fid: None,
                payload: EntityPayload::Ion(IonValue::List(vec![IonValue::Struct(vec![(
                    182,
                    IonValue::List(locs),
                )])])),
            });
        }

        // Ensure $395 (resource_path) exists
        if !entities.iter().any(|e| e.ftype == 395 && e.fid.is_none()) {
            entities.push(KfxEntity {
                ftype: 395,
                fid: None,
                payload: EntityPayload::Ion(IonValue::Struct(vec![(
                    247,
                    IonValue::List(Vec::new()),
                )])),
            });
        }

        // Ensure $585 (content_features) has CanonicalFormat SDK.Marker
        if let Some(cf) = entities.iter_mut().find(|e| e.ftype == 585 && e.fid.is_none()) {
            if let EntityPayload::Ion(v) = &mut cf.payload {
                if let Some(IonValue::List(features)) = v.field_mut(590) {
                    let has_marker = features.iter().any(|f| {
                        f.field(586).and_then(IonValue::as_str) == Some("SDK.Marker")
                    });
                    if !has_marker {
                        features.push(IonValue::Struct(vec![
                            (586, IonValue::String("SDK.Marker".into())),
                            (492, IonValue::String("CanonicalFormat".into())),
                            (
                                589,
                                IonValue::Struct(vec![(
                                    SID_VERSION,
                                    IonValue::Struct(vec![
                                        (587, IonValue::Int(1)),
                                        (588, IonValue::Int(0)),
                                    ]),
                                )]),
                            ),
                        ]));
                    }
                }
            }
        }

        // Update $538.max_id
        if let Some(dd) = entities.iter_mut().find(|e| e.ftype == 538 && e.fid.is_none()) {
            if let EntityPayload::Ion(v) = &mut dd.payload {
                let current_max = v.field(8).and_then(IonValue::as_i64).unwrap_or(0);
                if converter.next_eid > current_max {
                    v.set_field(8, IonValue::Int(converter.next_eid as i128));
                }
            }
        }

        // Patch $490 (book_metadata) with user title/author + PDOC + IDs
        let id_uuid = Uuid::parse_str(identity).unwrap_or_else(|_| Uuid::new_v4());
        let content_id = id_uuid.simple().to_string().to_uppercase();
        let container_id = make_container_id(&format!("book:{identity}"));

        patch_book_metadata(
            &mut entities,
            &container_id,
            &content_id,
            identity,
            title,
            author,
            kcb_version.as_deref(),
        );

        // Build $419 (container_entity_map) with contains list & section->resource->raw dependencies
        let story_resources: HashMap<u32, BTreeSet<u32>> = entities
            .iter()
            .filter_map(|e| {
                if e.ftype == 259 {
                    let sid = e.fid?;
                    let EntityPayload::Ion(v) = &e.payload else {
                        return None;
                    };
                    let mut refs = BTreeSet::new();
                    collect_referenced_symbols(v, 175, &mut refs);
                    Some((sid, refs))
                } else {
                    None
                }
            })
            .collect();

        let mut dependencies = Vec::new();
        for e in &entities {
            if e.ftype == 260 {
                if let (Some(sec_sid), EntityPayload::Ion(v)) = (e.fid, &e.payload) {
                    let mut stories = BTreeSet::new();
                    collect_referenced_symbols(v, 176, &mut stories);
                    let mut res_refs = BTreeSet::new();
                    for st_sid in stories {
                        if let Some(r) = story_resources.get(&st_sid) {
                            res_refs.extend(r.iter().copied());
                        }
                    }
                    if !res_refs.is_empty() {
                        dependencies.push(IonValue::Struct(vec![
                            (155, IonValue::Symbol(sec_sid)),
                            (
                                254,
                                IonValue::List(res_refs.into_iter().map(IonValue::Symbol).collect()),
                            ),
                        ]));
                    }
                }
            } else if e.ftype == 164 {
                if let (Some(res_sid), EntityPayload::Ion(v)) = (e.fid, &e.payload) {
                    if let Some(loc) = v.field(165).and_then(IonValue::as_str) {
                        if let Some(raw_sid) = converter.out_symtab.lookup(loc) {
                            dependencies.push(IonValue::Struct(vec![
                                (155, IonValue::Symbol(res_sid)),
                                (254, IonValue::List(vec![IonValue::Symbol(raw_sid)])),
                            ]));
                        }
                    }
                }
            }
        }

        let contains: Vec<IonValue> = entities
            .iter()
            .filter_map(|e| e.fid.map(IonValue::Symbol))
            .collect();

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

        // Sort entities in canonical KFX order
        entities.sort_by_key(|e| (fragment_order(e.ftype), e.fid.unwrap_or(0)));

        let format_capabilities = IonValue::List(vec![IonValue::Struct(vec![
            (492, IonValue::String("kfxgen.textBlock".into())),
            (SID_VERSION, IonValue::Int(1)),
        ])]);

        Ok(KfxContainer {
            container_id,
            creator_app: "Kindle Thing".into(),
            creator_version: env!("CARGO_PKG_VERSION").into(),
            symtab: converter.out_symtab,
            format_capabilities,
            entities,
        })
    })();
    let _ = fs::remove_file(&temp_db);

    let container = db_result?;
    let encoded = container.serialize();
    fs::write(output, &encoded)?;
    validate_reflowable(output, title)
}

fn patch_book_metadata(
    entities: &mut Vec<KfxEntity>,
    container_id: &str,
    content_id: &str,
    book_id: &str,
    title: &str,
    author: &str,
    kcb_version: Option<&str>,
) {
    let kv = |k: &str, v: IonValue| {
        IonValue::Struct(vec![(492, IonValue::String(k.into())), (307, v)])
    };
    let set_kv = |list: &mut Vec<IonValue>, key: &str, val: IonValue| {
        if let Some(existing) = list
            .iter_mut()
            .find(|e| e.field(492).and_then(IonValue::as_str) == Some(key))
        {
            existing.set_field(307, val);
        } else {
            list.push(kv(key, val));
        }
    };

    if !entities.iter().any(|e| e.ftype == 490 && e.fid.is_none()) {
        entities.push(KfxEntity {
            ftype: 490,
            fid: None,
            payload: EntityPayload::Ion(IonValue::Struct(vec![(491, IonValue::List(Vec::new()))])),
        });
    }
    let Some(md_ent) = entities.iter_mut().find(|e| e.ftype == 490 && e.fid.is_none()) else {
        return;
    };
    let EntityPayload::Ion(md) = &mut md_ent.payload else {
        return;
    };
    if md.field(491).is_none() {
        md.set_field(491, IonValue::List(Vec::new()));
    }
    let Some(IonValue::List(categories)) = md.field_mut(491) else {
        return;
    };

    for cat_name in [
        "kindle_audit_metadata",
        "kindle_ebook_metadata",
        "kindle_title_metadata",
        "kindle_capability_metadata",
    ] {
        if !categories
            .iter()
            .any(|c| c.field(495).and_then(IonValue::as_str) == Some(cat_name))
        {
            categories.push(IonValue::Struct(vec![
                (495, IonValue::String(cat_name.into())),
                (258, IonValue::List(Vec::new())),
            ]));
        }
    }

    for cat in categories.iter_mut() {
        let name = cat.field(495).and_then(IonValue::as_str).unwrap_or("").to_owned();
        let Some(IonValue::List(entries)) = cat.field_mut(258) else {
            continue;
        };
        match name.as_str() {
            "kindle_title_metadata" => {
                set_kv(entries, "ASIN", IonValue::String(content_id.into()));
                set_kv(entries, "asset_id", IonValue::String(container_id.into()));
                set_kv(entries, "book_id", IonValue::String(book_id.into()));
                set_kv(entries, "cde_content_type", IonValue::String("PDOC".into()));
                set_kv(entries, "content_id", IonValue::String(content_id.into()));
                set_kv(entries, "is_sample", IonValue::Bool(false));
                set_kv(entries, "override_kindle_font", IonValue::Bool(false));
                set_kv(entries, "title", IonValue::String(title.into()));
                let authors: Vec<&str> = author
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                if !authors.is_empty() {
                    entries.retain(|e| e.field(492).and_then(IonValue::as_str) != Some("author"));
                    for a in authors {
                        entries.push(kv("author", IonValue::String(a.into())));
                    }
                }
            }
            "kindle_audit_metadata" => {
                let creator = entries
                    .iter()
                    .find(|e| e.field(492).and_then(IonValue::as_str) == Some("file_creator"))
                    .and_then(|e| e.field(307))
                    .and_then(IonValue::as_str)
                    .unwrap_or("");
                if creator.is_empty() || creator == "KC" || creator == "KPR" {
                    set_kv(entries, "file_creator", IonValue::String("KPR".into()));
                    if let Some(ver) = kcb_version {
                        set_kv(entries, "creator_version", IonValue::String(ver.into()));
                    }
                }
            }
            _ => {}
        }
    }
}

fn fragment_order(ftype: u32) -> usize {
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
