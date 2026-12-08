use crate::engine::{
    images::MediaBlob,
    ion::{IonEncoder, IonSymtabView, IonValue, SymbolTable, decode_single},
};
#[cfg(test)]
use crate::engine::{
    images::{PreparedPage, sha256_hex},
    ion::SID_VERSION,
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest as _, Sha256};
#[cfg(test)]
use std::time::{Duration, Instant};
use std::{
    fs::{self, File},
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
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

const MAX_INSPECT_HEADER_BYTES: usize = 64 * 1024 * 1024;
const MAX_INSPECT_ENTITY_BYTES: usize = 64 * 1024 * 1024;
const MAX_INSPECT_POS_BYTES: u64 = 512 * 1024;

#[inline]
fn is_root_entity_fid(fid_sid: u32, ftype: u32) -> bool {
    fid_sid == SID_EMPTY_ID || fid_sid == ftype
}

/// Detect image extension from raw media magic bytes first, falling back to `$161` format symbol.
fn detect_image_ext(raw: &[u8], fallback_format_sid: Option<u32>) -> &'static str {
    if raw.len() >= 3 && raw[0] == 0xFF && raw[1] == 0xD8 && raw[2] == 0xFF {
        return "jpg";
    }
    if raw.len() >= 8 && &raw[0..8] == b"\x89PNG\r\n\x1a\n" {
        return "png";
    }
    if raw.len() >= 6 && (&raw[0..6] == b"GIF87a" || &raw[0..6] == b"GIF89a") {
        return "gif";
    }
    if raw.len() >= 12 && &raw[0..4] == b"RIFF" && &raw[8..12] == b"WEBP" {
        return "webp";
    }
    if raw.len() >= 4 && raw[0] == 0x49 && raw[1] == 0x49 && raw[2] == 0xBC && raw[3] == 0x01 {
        return "jxr";
    }
    match fallback_format_sid {
        Some(284) => "png",
        Some(286) => "gif",
        _ => "jpg",
    }
}

/// Returns `true` for 32-character alphanumeric personal document IDs (`PDOC`) emitted by Amazon
/// Kindle Create / Send-to-Kindle / Kindle Thing (e.g. `X29CAADMF8H0CZO0NF1PI9QERM58XQIL`).
pub(crate) fn is_valid_pdoc_id(raw: &str) -> bool {
    let s = raw.trim();
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Resolve an optional user/source identifier into `(effective_asin, cde_content_type)`.
/// - Valid 10-char Amazon ASIN -> `(asin, ebok_cde)` (e.g. `"EBOK"` or `"MAGZ"`)
/// - Valid 32-char alphanumeric PDOC ID (preserved when reconverting a pulled Kindle KFX) -> `(id, pdoc_cde)`
/// - Otherwise -> `(synthetic_id, pdoc_cde)`
pub(crate) fn resolve_asin_and_cde(
    raw_asin: Option<&str>,
    synthetic_id: String,
    ebok_cde: &'static str,
    pdoc_cde: &'static str,
) -> (String, &'static str) {
    if let Some(real) = raw_asin.and_then(crate::engine::metadata::normalize_asin) {
        return (real, ebok_cde);
    }
    if let Some(raw) = raw_asin {
        let trimmed = raw.trim().to_ascii_uppercase();
        if is_valid_pdoc_id(&trimmed) {
            return (trimmed, pdoc_cde);
        }
    }
    (synthetic_id, pdoc_cde)
}

#[derive(Clone, Debug)]
pub enum EntityPayload {
    Ion(IonValue),
    /// Pre-encoded Binary Ion 1.0 document bytes (including 4-byte BVM),
    /// allowing builders to drop large `IonValue` ASTs before streaming out.
    #[cfg_attr(not(test), allow(dead_code))]
    EncodedIon(Vec<u8>),
    #[cfg_attr(not(test), allow(dead_code))]
    Raw(Vec<u8>),
    RawBlob(MediaBlob),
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KfxBookMetadata {
    pub title: String,
    pub authors: Vec<String>,
    pub asin: String,
    pub cde_content_type: String,
    pub cover_resource: Option<String>,
    pub title_pronunciation: Option<String>,
    pub author_pronunciation: Option<String>,
    pub publisher: String,
    pub description: String,
    pub pub_date: String,
    pub language: String,
    pub series: String,
    pub series_index: String,
    pub tags: Vec<String>,
    pub is_comic: bool,
    pub direction: String,
    /// Maximum KFX Position ID (`$265` / `$550` / `$260` count) for exact `.sdr/*.yjf` reading progress.
    pub max_pid: Option<i64>,
    /// Total section/page count (populated for fixed-layout comics from `$260` section count).
    pub page_count: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct KfxInspectResult {
    pub meta: KfxBookMetadata,
    pub cover: Option<CoverData>,
    pub is_drm_protected: bool,
}

#[derive(Clone, Debug)]
pub struct ValidationSummary {
    pub content_hash: String,
    pub bytes: u64,
    pub pages: usize,
}

pub(crate) fn make_container_id(seed: &str) -> String {
    // 32-char Kindle ACR container ID: "CR!" + 29 uppercase base32-like characters
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let raw = Sha256::digest(seed.as_bytes());
    let mut id = String::with_capacity(32);
    id.push_str("CR!");
    for &b in &raw[..29] {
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

pub type CoverData = (&'static str, Vec<u8>);

impl KfxContainer {
    /// Stream this CONT v2 KFX container straight to a `Write + Seek` destination in a single
    /// pass without buffering the full payload or container in RAM, computing `kfxgen_payload_sha1`
    /// on the fly and backpatching the fixed-length header at offset 0.
    #[allow(dead_code)]
    pub fn write_to_writer<W: Write + Seek>(&mut self, writer: &mut W) -> Result<(u64, String)> {
        self.write_to_writer_with_progress(writer, |_, _| {})
    }

    /// Stream this CONT v2 KFX container with throttled byte-level progress callbacks
    /// `on_progress(written_bytes, estimated_total_bytes)` (100% byte-identical to [`Self::write_to_writer`]).
    pub fn write_to_writer_with_progress<W: Write + Seek, F>(
        &mut self,
        writer: &mut W,
        mut on_progress: F,
    ) -> Result<(u64, String)>
    where
        F: FnMut(u64, u64),
    {
        let mut ion_encoder = IonEncoder::with_capacity(4096);

        let entity_info = ion_encoder.encode_doc(&IonValue::Struct(vec![
            (SID_COMPR_TYPE, IonValue::Int(0)),
            (SID_DRM_SCHEME, IonValue::Int(0)),
        ]));
        let entity_header_len = u32::try_from(4 + 2 + 4 + entity_info.len())
            .context("KFX entity header length overflow")?;

        let index_offset: u32 = 18;
        let index_len = u32::try_from(self.entities.len().saturating_mul(24))
            .context("KFX entity index exceeds 4 GiB header limit")?;

        let doc_symbols_bytes = self.symtab.encode_ion_doc(&mut ion_encoder);
        let doc_symbols_offset = index_offset
            .checked_add(index_len)
            .context("KFX header offset overflow")?;
        let doc_symbols_len = u32::try_from(doc_symbols_bytes.len())
            .context("KFX symbol table exceeds 4 GiB header limit")?;

        let mut format_caps_bytes = Vec::new();
        ion_encoder.encode_annotated_doc_into(
            &[SID_FORMAT_CAPS],
            &self.format_capabilities,
            &mut format_caps_bytes,
        );
        let format_caps_offset = doc_symbols_offset
            .checked_add(doc_symbols_len)
            .context("KFX header offset overflow")?;
        let format_caps_len = u32::try_from(format_caps_bytes.len())
            .context("KFX format capabilities exceed 4 GiB header limit")?;

        let container_info_val = IonValue::Struct(vec![
            (
                SID_CONTAINER_ID,
                IonValue::String(self.container_id.clone()),
            ),
            (SID_COMPR_TYPE, IonValue::Int(0)),
            (SID_DRM_SCHEME, IonValue::Int(0)),
            (SID_INDEX_OFFSET, IonValue::Int(index_offset as i128)),
            (SID_INDEX_LEN, IonValue::Int(index_len as i128)),
            (
                SID_DOC_SYM_OFFSET,
                IonValue::Int(doc_symbols_offset as i128),
            ),
            (SID_DOC_SYM_LEN, IonValue::Int(doc_symbols_len as i128)),
            (SID_CHUNK_SIZE, IonValue::Int(4096)),
            (
                SID_FORMAT_CAPS_OFFSET,
                IonValue::Int(format_caps_offset as i128),
            ),
            (SID_FORMAT_CAPS_LEN, IonValue::Int(format_caps_len as i128)),
        ]);
        let container_info_bytes = ion_encoder.encode_doc(&container_info_val);
        let container_info_offset = format_caps_offset
            .checked_add(format_caps_len)
            .context("KFX header offset overflow")?;
        let container_info_len = u32::try_from(container_info_bytes.len())
            .context("KFX container info exceeds 4 GiB header limit")?;

        let format_trailer = |sha1_hex: &str| {
            format!(
                "[{{key:\"kfxgen_package_version\",value:\"{}\"}},{{key:\"kfxgen_application_version\",value:\"{}\"}},{{key:\"kfxgen_payload_sha1\",value:\"{}\"}},{{key:\"kfxgen_acr\",value:\"{}\"}}]",
                escape_ion_text(&self.creator_version),
                escape_ion_text(&self.creator_app),
                sha1_hex,
                escape_ion_text(&self.container_id),
            )
        };
        let placeholder_trailer = format_trailer(&"0".repeat(40));
        let trailer_len = u32::try_from(placeholder_trailer.len())
            .context("KFX trailer exceeds 4 GiB header limit")?;
        let header_len = container_info_offset
            .checked_add(container_info_len)
            .and_then(|v| v.checked_add(trailer_len))
            .context("KFX header length overflow")?;

        // Reserve space for the fixed-length header and stream ENTY payloads starting at header_len
        writer.seek(SeekFrom::Start(header_len as u64))?;

        let mut index_table = Vec::with_capacity(self.entities.len() * 24);
        let mut hasher = Sha1::new();
        let mut payload_offset: u64 = 0;
        let mut enty_prefix = Vec::with_capacity(entity_header_len as usize);
        enty_prefix.extend_from_slice(b"ENTY");
        enty_prefix.extend_from_slice(&1u16.to_le_bytes());
        enty_prefix.extend_from_slice(&entity_header_len.to_le_bytes());
        enty_prefix.extend_from_slice(&entity_info);

        const MAX_SPOOL_HANDLES: usize = 4;
        let mut spool_handles: Vec<(PathBuf, File, u64)> = Vec::with_capacity(MAX_SPOOL_HANDLES);
        let mut copy_buf: Vec<u8> = Vec::new();

        // Compute total byte estimate in O(entities) so streaming progress tracks MB accurately.
        let est_total_bytes: u64 = (header_len as u64)
            .saturating_add(
                self.entities
                    .iter()
                    .map(|e| {
                        let body = match &e.payload {
                            EntityPayload::Ion(_) => 512u64,
                            EntityPayload::EncodedIon(b) | EntityPayload::Raw(b) => b.len() as u64,
                            EntityPayload::RawBlob(MediaBlob::Memory(b)) => b.len() as u64,
                            EntityPayload::RawBlob(MediaBlob::Spool { len, .. }) => *len,
                        };
                        (entity_header_len as u64).saturating_add(body)
                    })
                    .sum::<u64>(),
            )
            .max(1);
        let mut streamed_bytes: u64 = 0;
        let mut progress_throttler = crate::engine::progress::ProgressThrottler::default_cadence();
        let total_entities = self.entities.len();

        for (ent_idx, entity) in self.entities.iter_mut().enumerate() {
            let offset = payload_offset;
            writer.write_all(&enty_prefix)?;
            hasher.update(&enty_prefix);
            streamed_bytes = streamed_bytes.saturating_add(entity_header_len as u64);

            let body_len: u64 = match &mut entity.payload {
                EntityPayload::Ion(v) => {
                    let bytes = ion_encoder.encode_doc_slice(v);
                    writer.write_all(bytes)?;
                    hasher.update(bytes);
                    let len = bytes.len() as u64;
                    streamed_bytes = streamed_bytes.saturating_add(len);
                    // Release the Ion AST immediately after encoding so RAM declines as entities stream out.
                    *v = IonValue::Null(0);
                    len
                }
                EntityPayload::EncodedIon(b) => {
                    let bytes = std::mem::take(b);
                    writer.write_all(&bytes)?;
                    hasher.update(&bytes);
                    let len = bytes.len() as u64;
                    streamed_bytes = streamed_bytes.saturating_add(len);
                    len
                }
                EntityPayload::Raw(b) => {
                    let bytes = std::mem::take(b);
                    writer.write_all(&bytes)?;
                    hasher.update(&bytes);
                    let len = bytes.len() as u64;
                    streamed_bytes = streamed_bytes.saturating_add(len);
                    len
                }
                EntityPayload::RawBlob(blob) => match blob {
                    MediaBlob::Memory(b) => {
                        let bytes = std::mem::take(b);
                        writer.write_all(&bytes)?;
                        hasher.update(&bytes);
                        let len = bytes.len() as u64;
                        streamed_bytes = streamed_bytes.saturating_add(len);
                        len
                    }
                    MediaBlob::Spool {
                        path,
                        offset: file_off,
                        len,
                    } => {
                        if copy_buf.is_empty() {
                            copy_buf = vec![0u8; 256 * 1024];
                        }
                        let handle_idx = if let Some(idx) = spool_handles
                            .iter()
                            .position(|(p, _, _)| p.as_path() == path.as_path())
                        {
                            idx
                        } else {
                            let f = File::open(&*path).with_context(|| {
                                format!("Couldn't read media spool {}", path.display())
                            })?;
                            if spool_handles.len() >= MAX_SPOOL_HANDLES {
                                spool_handles.remove(0);
                            }
                            spool_handles.push((path.clone(), f, 0));
                            spool_handles.len() - 1
                        };
                        let (_, file, cur_off) = &mut spool_handles[handle_idx];
                        if *cur_off != *file_off {
                            file.seek(SeekFrom::Start(*file_off))?;
                            *cur_off = *file_off;
                        }
                        let mut remaining = *len;
                        while remaining > 0 {
                            let to_read = (remaining as usize).min(copy_buf.len());
                            file.read_exact(&mut copy_buf[..to_read])?;
                            *cur_off += to_read as u64;
                            writer.write_all(&copy_buf[..to_read])?;
                            hasher.update(&copy_buf[..to_read]);
                            remaining -= to_read as u64;
                            streamed_bytes = streamed_bytes.saturating_add(to_read as u64);
                            if progress_throttler.should_emit_u64(streamed_bytes, est_total_bytes) {
                                on_progress(streamed_bytes.min(est_total_bytes), est_total_bytes);
                            }
                        }
                        *len
                    }
                },
            };

            let total_len = entity_header_len as u64 + body_len;
            let fid_sid = entity.fid.unwrap_or(SID_EMPTY_ID);
            index_table.extend_from_slice(&fid_sid.to_le_bytes());
            index_table.extend_from_slice(&entity.ftype.to_le_bytes());
            index_table.extend_from_slice(&offset.to_le_bytes());
            index_table.extend_from_slice(&total_len.to_le_bytes());
            payload_offset += total_len;

            if ((ent_idx + 1).is_multiple_of(32) || ent_idx + 1 == total_entities)
                && progress_throttler.should_emit_u64(streamed_bytes, est_total_bytes)
            {
                on_progress(streamed_bytes.min(est_total_bytes), est_total_bytes);
            }
        }
        drop(spool_handles);

        let payload_sha1 = hex::encode(hasher.finalize());
        let real_trailer = format_trailer(&payload_sha1);
        debug_assert_eq!(real_trailer.len(), placeholder_trailer.len());

        // Seek back to offset 0 and write the finalized CONT v2 header
        writer.seek(SeekFrom::Start(0))?;
        writer.write_all(b"CONT")?;
        writer.write_all(&2u16.to_le_bytes())?;
        writer.write_all(&header_len.to_le_bytes())?;
        writer.write_all(&container_info_offset.to_le_bytes())?;
        writer.write_all(&container_info_len.to_le_bytes())?;
        writer.write_all(&index_table)?;
        writer.write_all(&doc_symbols_bytes)?;
        writer.write_all(&format_caps_bytes)?;
        writer.write_all(&container_info_bytes)?;
        writer.write_all(real_trailer.as_bytes())?;
        writer.flush()?;

        let final_len = header_len as u64 + payload_offset;
        on_progress(final_len, final_len);
        Ok((final_len, payload_sha1))
    }

    #[allow(dead_code)]
    pub fn write_to_file(&mut self, output: &Path) -> Result<(u64, String)> {
        self.write_to_file_with_progress(output, |_, _| {})
    }

    /// Stream this CONT v2 KFX container to `output` with throttled byte progress callbacks.
    pub fn write_to_file_with_progress<F>(
        &mut self,
        output: &Path,
        on_progress: F,
    ) -> Result<(u64, String)>
    where
        F: FnMut(u64, u64),
    {
        let file = File::create(output)
            .with_context(|| format!("Couldn't create KFX output {}", output.display()))?;
        let mut writer = BufWriter::with_capacity(1024 * 1024, file);
        let (expected_len, payload_sha1) =
            self.write_to_writer_with_progress(&mut writer, on_progress)?;
        writer.flush()?;
        drop(writer);
        if fs::metadata(output)?.len() != expected_len {
            bail!("The KFX file size on disk did not match what was written.");
        }
        Ok((expected_len, payload_sha1))
    }

    /// Lightweight O(1)-RAM KFX inspector: reads only the CONT header, symbol table, index bounds,
    /// `$490` metadata entity, `$585` content features (for comic/RTL detection), and optional
    /// cover image entity without loading the full book into RAM.
    pub fn inspect_file(path: &Path) -> Result<(KfxBookMetadata, Option<CoverData>)> {
        let res = Self::inspect_file_with_drm(path)?;
        if res.is_drm_protected {
            bail!("DRM-protected KFX books are not supported");
        }
        Ok((res.meta, res.cover))
    }

    /// Lightweight O(1)-RAM KFX inspector that reports `is_drm_protected` cleanly instead of
    /// failing on Amazon store DRM books (used by Device Manager for full `documents/` scanning).
    pub fn inspect_file_with_drm(path: &Path) -> Result<KfxInspectResult> {
        let mut file = File::open(path)
            .with_context(|| format!("Couldn't open KFX file {}", path.display()))?;
        let file_len = file.metadata()?.len();
        Self::inspect_from_range(file_len, &mut |offset, len| {
            file.seek(SeekFrom::Start(offset))?;
            let mut buf = vec![0u8; len];
            file.read_exact(&mut buf)?;
            Ok(buf)
        })
    }

    /// Transport-agnostic O(1)-RAM KFX inspector backed by arbitrary byte-range reads
    /// (works identically on local `File` / USB Mass Storage AND MTP `Storage::read_range`
    /// so even a 150 MB comic on a Kindle Scribe is inspected in ~5–10 ms!).
    pub fn inspect_from_range<F>(file_len: u64, read_range: &mut F) -> Result<KfxInspectResult>
    where
        F: FnMut(u64, usize) -> Result<Vec<u8>>,
    {
        if file_len < 18 {
            bail!("KFX file is too short ({file_len} bytes)");
        }
        let fixed = read_range(0, 18)?;
        if fixed.len() < 18 {
            bail!("Short read on KFX container header");
        }
        if &fixed[0..4] != b"CONT" {
            bail!("Not a KFX container (missing CONT signature)");
        }
        let version = u16::from_le_bytes([fixed[4], fixed[5]]);
        if version != 1 && version != 2 {
            bail!("Unsupported KFX container version {version}");
        }
        let header_len = u32::from_le_bytes(fixed[6..10].try_into().unwrap()) as usize;
        let ci_offset = u32::from_le_bytes(fixed[10..14].try_into().unwrap()) as usize;
        let ci_len = u32::from_le_bytes(fixed[14..18].try_into().unwrap()) as usize;
        if !(18..=MAX_INSPECT_HEADER_BYTES).contains(&header_len) {
            bail!("KFX container header length is invalid ({header_len} bytes)");
        }
        if (header_len as u64) > file_len
            || ci_offset.checked_add(ci_len).is_none_or(|e| e > header_len)
        {
            bail!("KFX container header bounds are invalid");
        }

        let mut header = vec![0u8; header_len];
        header[..18].copy_from_slice(&fixed[..18]);
        if header_len > 18 {
            let tail = read_range(18, header_len - 18)?;
            if tail.len() < header_len - 18 {
                bail!("Short read on KFX header body");
            }
            header[18..].copy_from_slice(&tail[..header_len - 18]);
        }

        let ci = decode_single(&header[ci_offset..ci_offset + ci_len])
            .context("Failed to decode KFX container info")?;
        if ci
            .field(SID_COMPR_TYPE)
            .and_then(IonValue::as_i64)
            .unwrap_or(0)
            != 0
        {
            bail!("Unsupported compressed KFX container");
        }
        if ci
            .field(SID_DRM_SCHEME)
            .and_then(IonValue::as_i64)
            .unwrap_or(0)
            != 0
        {
            return Ok(KfxInspectResult {
                is_drm_protected: true,
                ..Default::default()
            });
        }

        let index_offset = ci
            .field(SID_INDEX_OFFSET)
            .and_then(IonValue::as_i64)
            .unwrap_or(18) as usize;
        let index_len = ci
            .field(SID_INDEX_LEN)
            .and_then(IonValue::as_i64)
            .unwrap_or(0) as usize;
        if index_offset
            .checked_add(index_len)
            .is_none_or(|e| e > header_len)
            || !index_len.is_multiple_of(24)
        {
            bail!("Invalid KFX entity index table");
        }

        let doc_sym_offset = ci
            .field(SID_DOC_SYM_OFFSET)
            .and_then(IonValue::as_i64)
            .unwrap_or(0) as usize;
        let doc_sym_len = ci
            .field(SID_DOC_SYM_LEN)
            .and_then(IonValue::as_i64)
            .unwrap_or(0) as usize;
        if doc_sym_len > 0
            && doc_sym_offset
                .checked_add(doc_sym_len)
                .is_none_or(|e| e > header_len)
        {
            bail!("Invalid KFX document symbol table bounds");
        }

        // Validate index bounds directly over the 24-byte chunks without allocating a Vec,
        // and capture `$490` metadata, `$585` content_features, `$538` document_data (for RTL),
        // `$265` position_id_offset / `$550` location_map (for O(1) max_pid), and `$260` count.
        let index_chunks = header[index_offset..index_offset + index_len]
            .as_chunks::<24>()
            .0;
        let mut meta_entry: Option<(u64, u64)> = None;
        let mut features_entry: Option<(u64, u64)> = None;
        let mut doc_data_entry: Option<(u64, u64)> = None;
        let mut pid_offset_entry: Option<(u64, u64)> = None;
        let mut location_map_entry: Option<(u64, u64)> = None;
        let mut symtab_entity_entry: Option<(u64, u64)> = None;
        let mut section_count: u32 = 0;
        let mut has_drm_voucher = false;
        for chunk in index_chunks {
            let fid_sid = u32::from_le_bytes(chunk[0..4].try_into().unwrap());
            let ftype = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
            let rel_off = u64::from_le_bytes(chunk[8..16].try_into().unwrap());
            let len = u64::from_le_bytes(chunk[16..24].try_into().unwrap());
            let start = (header_len as u64)
                .checked_add(rel_off)
                .ok_or_else(|| anyhow::anyhow!("Entity offset overflow"))?;
            let end = start
                .checked_add(len)
                .ok_or_else(|| anyhow::anyhow!("Entity length overflow"))?;
            if end > file_len || len < 10 {
                bail!("KFX entity out of bounds");
            }
            if ftype == 411 {
                has_drm_voucher = true;
            }
            if ftype == 260 {
                section_count = section_count.saturating_add(1);
            }
            if meta_entry.is_none() && ftype == 490 && is_root_entity_fid(fid_sid, 490) {
                meta_entry = Some((start, len));
            }
            if features_entry.is_none() && ftype == 585 && is_root_entity_fid(fid_sid, 585) {
                features_entry = Some((start, len));
            }
            if doc_data_entry.is_none() && ftype == 538 && is_root_entity_fid(fid_sid, 538) {
                doc_data_entry = Some((start, len));
            }
            if pid_offset_entry.is_none() && ftype == 265 && is_root_entity_fid(fid_sid, 265) {
                pid_offset_entry = Some((start, len));
            }
            if location_map_entry.is_none() && ftype == 550 && is_root_entity_fid(fid_sid, 550) {
                location_map_entry = Some((start, len));
            }
            if symtab_entity_entry.is_none() && ftype == 3 && is_root_entity_fid(fid_sid, 3) {
                symtab_entity_entry = Some((start, len));
            }
        }

        let find_entry = |target_ftype: u32, target_fid: u32| -> Option<(u64, u64)> {
            for chunk in index_chunks {
                let fid_sid = u32::from_le_bytes(chunk[0..4].try_into().unwrap());
                let ftype = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
                if ftype == target_ftype && fid_sid == target_fid {
                    let rel_off = u64::from_le_bytes(chunk[8..16].try_into().unwrap());
                    let len = u64::from_le_bytes(chunk[16..24].try_into().unwrap());
                    let start = (header_len as u64).checked_add(rel_off)?;
                    return Some((start, len));
                }
            }
            None
        };

        enum EntityRead {
            Body(Vec<u8>),
            DrmProtected,
        }

        let mut read_entity_body = |start: u64, len: u64| -> Result<EntityRead> {
            let len_usize = usize::try_from(len).context("KFX entity length overflow")?;
            if len_usize > MAX_INSPECT_ENTITY_BYTES {
                bail!("KFX metadata/cover entity is too large ({len_usize} bytes)");
            }
            if len_usize < 10 {
                bail!("Invalid KFX entity header length");
            }
            // Fetch the whole entity in a single range read (avoids 3 separate MTP roundtrips!).
            let raw = read_range(start, len_usize)?;
            if raw.len() < len_usize {
                bail!("Short read on KFX entity");
            }
            if &raw[0..4] != b"ENTY" {
                bail!("Invalid KFX entity header signature");
            }
            let e_hlen = u32::from_le_bytes(raw[6..10].try_into().unwrap()) as usize;
            if e_hlen < 10 || e_hlen > len_usize {
                bail!("Invalid KFX entity header length");
            }
            if e_hlen > 10 {
                let einfo = decode_single(&raw[10..e_hlen])?;
                if einfo
                    .field(SID_DRM_SCHEME)
                    .and_then(IonValue::as_i64)
                    .unwrap_or(0)
                    != 0
                {
                    return Ok(EntityRead::DrmProtected);
                }
                if einfo
                    .field(SID_COMPR_TYPE)
                    .and_then(IonValue::as_i64)
                    .unwrap_or(0)
                    != 0
                {
                    bail!("Compressed KFX entities are not supported");
                }
            }
            Ok(EntityRead::Body(raw[e_hlen..].to_vec()))
        };

        // Read $490 book_metadata (root entity)
        let mut is_drm_protected = has_drm_voucher;
        let mut meta = if let Some((start, len)) = meta_entry {
            match read_entity_body(start, len)? {
                EntityRead::Body(body) => {
                    let md = decode_single(&body).context("Failed to decode KFX $490 metadata")?;
                    parse_metadata_ion(&md)
                }
                EntityRead::DrmProtected => {
                    is_drm_protected = true;
                    KfxBookMetadata::default()
                }
            }
        } else {
            KfxBookMetadata::default()
        };

        // Read tiny `$538` document_data entity (when present) BEFORE `$585` fallback so
        // Amazon Kindle Create comics (which set `$192: $375` RTL in `$538` without `yj_direction_rtl`
        // in `$585`) accurately report `"rtl"`!
        if let Some((start, len)) = doc_data_entry
            && len <= 256 * 1024
            && let Ok(EntityRead::Body(body)) = read_entity_body(start, len)
            && let Ok(dd) = decode_single(&body)
        {
            apply_document_data_to_metadata(&dd, &mut meta);
        }

        // Read tiny $585 content_features entity (when present) to detect comic/fixed-layout & RTL
        if let Some((start, len)) = features_entry
            && len <= 64 * 1024
            && let Ok(EntityRead::Body(body)) = read_entity_body(start, len)
            && let Ok(cf) = decode_single(&body)
        {
            apply_content_features_to_metadata(&cf, &mut meta);
        }

        if meta.is_comic && section_count > 0 {
            meta.page_count = Some(section_count);
        }

        // Extract O(1) max_pid from `$265` (exact PID offsets) or `$550` (location map) so
        // Device Manager can compute exact `.sdr/*.yjf` reading progress percentages.
        if !is_drm_protected {
            if let Some((start, len)) = pid_offset_entry
                && len <= MAX_INSPECT_POS_BYTES
                && let Ok(EntityRead::Body(body)) = read_entity_body(start, len)
                && let Ok(val) = decode_single(&body)
            {
                meta.max_pid = extract_max_pid_from_offsets(&val);
            }
            if meta.max_pid.is_none()
                && let Some((start, len)) = location_map_entry
                && len <= MAX_INSPECT_POS_BYTES
                && let Ok(EntityRead::Body(body)) = read_entity_body(start, len)
                && let Ok(val) = decode_single(&body)
            {
                meta.max_pid = extract_max_pid_from_location_map(&val, meta.is_comic);
            }
            if meta.max_pid.is_none() && meta.is_comic && section_count > 0 {
                meta.max_pid = Some(i64::from(section_count));
            }
        }

        // Defer doc_symbols lookup until cover_resource is present, scanning the
        // Ion symbol table slice directly without constructing a full HashMap.
        let cover = if let Some(res_name) = meta.cover_resource.as_deref() {
            let symtab_fallback_bytes = if doc_sym_len == 0
                && let Some((start, len)) = symtab_entity_entry
                && len <= 2 * 1024 * 1024
                && let Ok(EntityRead::Body(body)) = read_entity_body(start, len)
            {
                Some(body)
            } else {
                None
            };
            let symtab_slice: Option<&[u8]> = if doc_sym_len > 0 {
                Some(&header[doc_sym_offset..doc_sym_offset + doc_sym_len])
            } else {
                symtab_fallback_bytes.as_deref()
            };
            if let Some(st_bytes) = symtab_slice {
                let symtab = IonSymtabView::parse(st_bytes)
                    .context("Failed to decode KFX document symbol table")?;
                (|| -> Option<(&'static str, Vec<u8>)> {
                    let res_sid = symtab.lookup(res_name)?;
                    let (res_start, res_len) = find_entry(164, res_sid)?;
                    let EntityRead::Body(res_body) = read_entity_body(res_start, res_len).ok()?
                    else {
                        return None;
                    };
                    let res = decode_single(&res_body).ok()?;
                    let loc = res.field(165).and_then(IonValue::as_str)?;
                    let raw_sid = symtab.lookup(loc)?;
                    let (raw_start, raw_len) = find_entry(SID_RAW_MEDIA, raw_sid)?;
                    let EntityRead::Body(raw) = read_entity_body(raw_start, raw_len).ok()? else {
                        return None;
                    };
                    let ext = detect_image_ext(&raw, res.field(161).and_then(IonValue::as_symbol));
                    Some((ext, raw))
                })()
            } else {
                None
            }
        } else {
            None
        };

        // Probe `$260` for entity-level DRM when the container header was not itself encrypted.
        if !is_drm_protected
            && let Some(chunk) = index_chunks
                .iter()
                .find(|c| u32::from_le_bytes(c[4..8].try_into().unwrap()) == 260)
        {
            let rel_off = u64::from_le_bytes(chunk[8..16].try_into().unwrap());
            let len = u64::from_le_bytes(chunk[16..24].try_into().unwrap());
            if let Some(start) = (header_len as u64).checked_add(rel_off) {
                let probe_len = (len as usize).min(64);
                if probe_len >= 10
                    && let Ok(raw) = read_range(start, probe_len)
                    && raw.len() >= 10
                    && &raw[0..4] == b"ENTY"
                {
                    let e_hlen = u32::from_le_bytes(raw[6..10].try_into().unwrap()) as usize;
                    if e_hlen > 10
                        && e_hlen <= raw.len()
                        && let Ok(einfo) = decode_single(&raw[10..e_hlen])
                        && einfo
                            .field(SID_DRM_SCHEME)
                            .and_then(IonValue::as_i64)
                            .unwrap_or(0)
                            != 0
                    {
                        is_drm_protected = true;
                    }
                }
            }
        }

        Ok(KfxInspectResult {
            meta,
            cover,
            is_drm_protected,
        })
    }

    #[cfg_attr(not(test), allow(dead_code))]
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
        if header_len < 18
            || header_len > data.len()
            || ci_offset.checked_add(ci_len).is_none_or(|e| e > header_len)
        {
            bail!("KFX container header bounds are invalid");
        }

        let ci = decode_single(&data[ci_offset..ci_offset + ci_len])
            .context("Failed to decode KFX container info")?;
        let container_id = ci
            .field(SID_CONTAINER_ID)
            .and_then(IonValue::as_str)
            .unwrap_or("")
            .to_owned();
        if ci
            .field(SID_COMPR_TYPE)
            .and_then(IonValue::as_i64)
            .unwrap_or(0)
            != 0
        {
            bail!("Unsupported compressed KFX container");
        }
        if ci
            .field(SID_DRM_SCHEME)
            .and_then(IonValue::as_i64)
            .unwrap_or(0)
            != 0
        {
            bail!("DRM-protected KFX books are not supported");
        }

        let ion_usize = |sid: u32, default: usize| -> Result<usize> {
            match ci.field(sid).and_then(IonValue::as_i64) {
                Some(v) => usize::try_from(v)
                    .map_err(|_| anyhow::anyhow!("Invalid negative KFX header field ${sid}")),
                None => Ok(default),
            }
        };

        let index_offset = ion_usize(SID_INDEX_OFFSET, 18)?;
        let index_len = ion_usize(SID_INDEX_LEN, 0)?;
        if index_offset
            .checked_add(index_len)
            .is_none_or(|e| e > header_len)
            || !index_len.is_multiple_of(24)
        {
            bail!("Invalid KFX entity index table");
        }

        let doc_sym_offset = ion_usize(SID_DOC_SYM_OFFSET, 0)?;
        let doc_sym_len = ion_usize(SID_DOC_SYM_LEN, 0)?;
        let symtab = if doc_sym_len > 0 {
            let Some(doc_sym_end) = doc_sym_offset.checked_add(doc_sym_len) else {
                bail!("Invalid KFX document symbol table bounds");
            };
            if doc_sym_end > header_len {
                bail!("Invalid KFX document symbol table bounds");
            }
            let st_val = decode_single(&data[doc_sym_offset..doc_sym_end])
                .context("Failed to decode KFX document symbol table")?;
            SymbolTable::from_ion(&st_val)?
        } else {
            SymbolTable::new()
        };

        let format_capabilities = if version >= 2 {
            let fc_off = ion_usize(SID_FORMAT_CAPS_OFFSET, 0)?;
            let fc_len = ion_usize(SID_FORMAT_CAPS_LEN, 0)?;
            if fc_len > 0
                && let Some(fc_end) = fc_off.checked_add(fc_len)
                && fc_end <= header_len
            {
                match decode_single(&data[fc_off..fc_end])? {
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
        if let Some(pos) = trailer.find("kfxgen_payload_sha1")
            && let Some(vpos) = trailer[pos..].find("value:\"")
        {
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

        let mut entities = Vec::with_capacity(index_len / 24);
        for chunk in data[index_offset..index_offset + index_len]
            .as_chunks::<24>()
            .0
        {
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
            if e_hlen < 10 || e_hlen > raw.len() {
                bail!("Invalid KFX entity header length");
            }
            if e_hlen > 10 {
                let einfo = decode_single(&raw[10..e_hlen])?;
                if einfo
                    .field(SID_COMPR_TYPE)
                    .and_then(IonValue::as_i64)
                    .unwrap_or(0)
                    != 0
                    || einfo
                        .field(SID_DRM_SCHEME)
                        .and_then(IonValue::as_i64)
                        .unwrap_or(0)
                        != 0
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
                fid: if is_root_entity_fid(fid_sid, ftype) {
                    None
                } else {
                    Some(fid_sid)
                },
                payload,
            });
        }

        let symtab = if doc_sym_len == 0
            && let Some(st_val) = entities.iter().find_map(|e| {
                if e.ftype == 3
                    && e.fid.is_none()
                    && let EntityPayload::Ion(ref v) = e.payload
                {
                    Some(v)
                } else {
                    None
                }
            })
            && let Ok(parsed) = SymbolTable::from_ion(st_val)
        {
            parsed
        } else {
            symtab
        };

        Ok(Self {
            container_id,
            creator_app: String::new(),
            creator_version: String::new(),
            symtab,
            format_capabilities,
            entities,
        })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn root_ion(&self, ftype: u32) -> Option<&IonValue> {
        self.entities.iter().find_map(|e| {
            if e.ftype == ftype && e.fid.is_none() {
                match &e.payload {
                    EntityPayload::Ion(v) => Some(v),
                    EntityPayload::EncodedIon(_)
                    | EntityPayload::Raw(_)
                    | EntityPayload::RawBlob(_) => None,
                }
            } else {
                None
            }
        })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn entity_ion(&self, ftype: u32, fid: u32) -> Option<&IonValue> {
        self.entities.iter().find_map(|e| {
            if e.ftype == ftype && e.fid == Some(fid) {
                match &e.payload {
                    EntityPayload::Ion(v) => Some(v),
                    EntityPayload::EncodedIon(_)
                    | EntityPayload::Raw(_)
                    | EntityPayload::RawBlob(_) => None,
                }
            } else {
                None
            }
        })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn entity_raw(&self, ftype: u32, fid: u32) -> Option<&[u8]> {
        self.entities.iter().find_map(|e| {
            if e.ftype == ftype && e.fid == Some(fid) {
                match &e.payload {
                    EntityPayload::Raw(b) => Some(b.as_slice()),
                    EntityPayload::RawBlob(MediaBlob::Memory(b)) => Some(b.as_slice()),
                    EntityPayload::Ion(_)
                    | EntityPayload::EncodedIon(_)
                    | EntityPayload::RawBlob(MediaBlob::Spool { .. }) => None,
                }
            } else {
                None
            }
        })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn extract_metadata(&self) -> KfxBookMetadata {
        let mut meta = if let Some(md) = self.root_ion(490) {
            parse_metadata_ion(md)
        } else {
            KfxBookMetadata::default()
        };
        if let Some(dd) = self.root_ion(538) {
            apply_document_data_to_metadata(dd, &mut meta);
        }
        if let Some(cf) = self.root_ion(585) {
            apply_content_features_to_metadata(cf, &mut meta);
        }
        let section_count = self.entities.iter().filter(|e| e.ftype == 260).count() as u32;
        if meta.is_comic && section_count > 0 {
            meta.page_count = Some(section_count);
        }
        meta.max_pid = self
            .root_ion(265)
            .and_then(extract_max_pid_from_offsets)
            .or_else(|| {
                self.root_ion(550)
                    .and_then(|lm| extract_max_pid_from_location_map(lm, meta.is_comic))
            })
            .or_else(|| (meta.is_comic && section_count > 0).then_some(i64::from(section_count)));
        meta
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn extract_cover_bytes(&self) -> Option<(&'static str, Vec<u8>)> {
        let meta = self.extract_metadata();
        let res_name = meta.cover_resource?;
        let res_sid = self.symtab.lookup(&res_name)?;
        let res = self.entity_ion(164, res_sid)?;
        let loc = res.field(165).and_then(IonValue::as_str)?;
        let raw_sid = self.symtab.lookup(loc)?;
        let raw = self.entity_raw(SID_RAW_MEDIA, raw_sid)?;
        let ext = detect_image_ext(raw, res.field(161).and_then(IonValue::as_symbol));
        Some((ext, raw.to_vec()))
    }
}

fn parse_metadata_ion(md: &IonValue) -> KfxBookMetadata {
    let mut meta = KfxBookMetadata::default();
    let mut has_fixed_layout_cap = false;
    let mut has_textbook_cap = false;

    if let Some(cats) = md.field(491).and_then(IonValue::as_list) {
        for cat in cats {
            let cat_name = cat.field(495).and_then(IonValue::as_str).unwrap_or("");
            let Some(entries) = cat.field(258).and_then(IonValue::as_list) else {
                continue;
            };
            match cat_name {
                "kindle_title_metadata" => {
                    for entry in entries {
                        let key = entry.field(492).and_then(IonValue::as_str).unwrap_or("");
                        let val = entry.field(307).and_then(IonValue::as_str).unwrap_or("");
                        match key {
                            "title" => meta.title = val.to_owned(),
                            "author" if !val.is_empty() => meta.authors.push(val.to_owned()),
                            "ASIN" if !val.is_empty() => meta.asin = val.to_owned(),
                            "cde_content_type" => meta.cde_content_type = val.to_owned(),
                            "cover_image" if !val.is_empty() => {
                                meta.cover_resource = Some(val.to_owned());
                            }
                            "title_pronunciation" if !val.is_empty() => {
                                meta.title_pronunciation = Some(val.to_owned());
                            }
                            "author_pronunciation" if !val.is_empty() => {
                                meta.author_pronunciation = Some(val.to_owned());
                            }
                            "publisher" if !val.is_empty() => meta.publisher = val.to_owned(),
                            "description" if !val.is_empty() => meta.description = val.to_owned(),
                            "issue_date" if !val.is_empty() => meta.pub_date = val.to_owned(),
                            "language" if !val.is_empty() => meta.language = val.to_owned(),
                            _ => {}
                        }
                    }
                }
                "kindle_capability_metadata" => {
                    for entry in entries {
                        let key = entry.field(492).and_then(IonValue::as_str).unwrap_or("");
                        match key {
                            "yj_non_pdf_fixed_layout" | "yj_fixed_layout" | "yj_virtual_panels" => {
                                has_fixed_layout_cap = true;
                            }
                            "yj_textbook" => {
                                has_textbook_cap = true;
                            }
                            _ => {}
                        }
                    }
                }
                "kindle_thing_metadata" => {
                    for entry in entries {
                        let key = entry.field(492).and_then(IonValue::as_str).unwrap_or("");
                        let val = entry
                            .field(307)
                            .and_then(IonValue::as_str)
                            .unwrap_or("")
                            .trim();
                        if val.is_empty() {
                            continue;
                        }
                        match key {
                            "series" => meta.series = val.to_owned(),
                            "series_index" => meta.series_index = val.to_owned(),
                            "tag" if !meta.tags.iter().any(|t| t.eq_ignore_ascii_case(val)) => {
                                meta.tags.push(val.to_owned());
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if has_fixed_layout_cap && !has_textbook_cap {
        meta.is_comic = true;
    }
    meta
}

fn apply_document_data_to_metadata(dd: &IonValue, meta: &mut KfxBookMetadata) {
    match dd.field(192).and_then(IonValue::as_symbol) {
        Some(375) => meta.direction = "rtl".into(),
        Some(376) if meta.direction.is_empty() => meta.direction = "ltr".into(),
        _ => {}
    }
}

fn extract_max_pid_from_offsets(val: &IonValue) -> Option<i64> {
    let entries = val.as_list()?;
    let mut max_pid = 0i64;
    for entry in entries.iter().rev().take(8) {
        if let Some(pid) = entry.field(184).and_then(IonValue::as_i64)
            && pid > max_pid
        {
            max_pid = pid;
        }
    }
    (max_pid > 0).then_some(max_pid)
}

fn extract_max_pid_from_location_map(val: &IonValue, is_comic: bool) -> Option<i64> {
    let groups = val.as_list()?;
    let total_locs: usize = groups
        .iter()
        .filter_map(|g| g.field(182).and_then(IonValue::as_list).map(<[_]>::len))
        .sum();
    if total_locs == 0 {
        return None;
    }
    if is_comic {
        Some(total_locs as i64)
    } else {
        Some((total_locs as i64).saturating_mul(128))
    }
}

fn apply_content_features_to_metadata(cf: &IonValue, meta: &mut KfxBookMetadata) {
    let Some(features) = cf.field(590).and_then(IonValue::as_list) else {
        return;
    };
    let mut has_non_pdf_fxl = false;
    let mut has_textbook = false;
    for feat in features {
        let name = feat.field(492).and_then(IonValue::as_str).unwrap_or("");
        match name {
            "yj_non_pdf_fixed_layout" | "yj_publisher_panels" | "yj_virtual_panels" => {
                has_non_pdf_fxl = true;
            }
            "yj_textbook" => has_textbook = true,
            "yj_direction_rtl" => meta.direction = "rtl".into(),
            _ => {}
        }
    }
    if has_non_pdf_fxl && !has_textbook {
        meta.is_comic = true;
    }
    if meta.is_comic && meta.direction.is_empty() {
        meta.direction = "ltr".into();
    }
}

/// Build an optional `$490` `kindle_thing_metadata` category holding structured `series`,
/// `series_index`, and `tag` entries while keeping `kindle_title_metadata` 100% M7-compliant.
pub(crate) fn build_kindle_thing_metadata_category(
    series: &str,
    series_index: &str,
    tags: &[String],
) -> Option<IonValue> {
    let kv =
        |k: &str, v: IonValue| IonValue::Struct(vec![(492, IonValue::String(k.into())), (307, v)]);
    let mut entries = Vec::new();
    let s = series.trim();
    if !s.is_empty() {
        entries.push(kv("series", IonValue::String(s.to_owned())));
    }
    let idx = series_index.trim();
    if !idx.is_empty() {
        entries.push(kv("series_index", IonValue::String(idx.to_owned())));
    }
    let mut seen_tags: Vec<String> = Vec::new();
    for raw in tags {
        let t = raw.trim();
        if !t.is_empty() && !seen_tags.iter().any(|e| e.eq_ignore_ascii_case(t)) {
            seen_tags.push(t.to_owned());
            entries.push(kv("tag", IonValue::String(t.to_owned())));
        }
    }
    if entries.is_empty() {
        None
    } else {
        Some(IonValue::Struct(vec![
            (495, IonValue::String("kindle_thing_metadata".into())),
            (258, IonValue::List(entries)),
        ]))
    }
}

/// Metadata updates to apply in-place to a DRM-free `.kfx` container's `$490` entity without
/// re-encoding any images, storylines, fonts, or pages.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct KfxMetadataPatch {
    pub title: Option<String>,
    pub author: Option<String>,
    pub series: Option<String>,
    pub series_index: Option<String>,
    pub series_title_format: Option<crate::settings::SeriesTitleFormat>,
    pub tags: Option<Vec<String>>,
    pub publisher: Option<String>,
    pub description: Option<String>,
    pub pub_date: Option<String>,
    pub language: Option<String>,
    pub asin: Option<String>,
}

#[derive(Clone, Debug)]
pub struct PatchedKfxResult {
    pub bytes: Vec<u8>,
    pub meta: KfxBookMetadata,
}

/// Patch `$490` metadata inside any DRM-free CONT v1/v2 `.kfx` container in-place while copying
/// every other entity verbatim byte-for-byte (zero image or content re-encoding).
pub fn patch_kfx_metadata(kfx_bytes: &[u8], patch: &KfxMetadataPatch) -> Result<PatchedKfxResult> {
    if kfx_bytes.len() < 18 || &kfx_bytes[0..4] != b"CONT" {
        bail!("Not a valid KFX container.");
    }
    let version = u16::from_le_bytes([kfx_bytes[4], kfx_bytes[5]]);
    if version != 1 && version != 2 {
        bail!("Unsupported KFX container version {version}.");
    }
    let header_len = u32::from_le_bytes(kfx_bytes[6..10].try_into().unwrap()) as usize;
    let ci_offset = u32::from_le_bytes(kfx_bytes[10..14].try_into().unwrap()) as usize;
    let ci_len = u32::from_le_bytes(kfx_bytes[14..18].try_into().unwrap()) as usize;
    if header_len < 18
        || header_len > kfx_bytes.len()
        || ci_offset.checked_add(ci_len).is_none_or(|e| e > header_len)
    {
        bail!("KFX container header bounds are invalid.");
    }

    let ci = decode_single(&kfx_bytes[ci_offset..ci_offset + ci_len])
        .context("Failed to decode KFX container info.")?;
    if ci
        .field(SID_DRM_SCHEME)
        .and_then(IonValue::as_i64)
        .unwrap_or(0)
        != 0
    {
        bail!("This KFX book is DRM-protected and cannot be modified.");
    }
    if ci
        .field(SID_COMPR_TYPE)
        .and_then(IonValue::as_i64)
        .unwrap_or(0)
        != 0
    {
        bail!("Compressed KFX containers cannot be patched in-place.");
    }

    let index_offset = ci
        .field(SID_INDEX_OFFSET)
        .and_then(IonValue::as_i64)
        .unwrap_or(18) as usize;
    let index_len = ci
        .field(SID_INDEX_LEN)
        .and_then(IonValue::as_i64)
        .unwrap_or(0) as usize;
    if index_offset
        .checked_add(index_len)
        .is_none_or(|e| e > header_len)
        || !index_len.is_multiple_of(24)
    {
        bail!("Invalid KFX entity index table.");
    }

    let index_chunks = kfx_bytes[index_offset..index_offset + index_len]
        .as_chunks::<24>()
        .0;

    let mut new_index = Vec::with_capacity(index_len);
    let mut new_payload = Vec::with_capacity(kfx_bytes.len().saturating_sub(header_len) + 512);
    let mut patched_meta: Option<KfxBookMetadata> = None;
    let mut features_ion: Option<IonValue> = None;
    let mut doc_data_ion: Option<IonValue> = None;

    for chunk in index_chunks {
        let fid_sid = u32::from_le_bytes(chunk[0..4].try_into().unwrap());
        let ftype = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
        let rel_off = u64::from_le_bytes(chunk[8..16].try_into().unwrap()) as usize;
        let len = u64::from_le_bytes(chunk[16..24].try_into().unwrap()) as usize;

        let start = header_len
            .checked_add(rel_off)
            .ok_or_else(|| anyhow::anyhow!("Entity offset overflow."))?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| anyhow::anyhow!("Entity length overflow."))?;
        if end > kfx_bytes.len() || len < 10 {
            bail!("KFX entity out of bounds.");
        }
        let raw_entity = &kfx_bytes[start..end];
        if &raw_entity[0..4] != b"ENTY" {
            bail!("Invalid KFX entity signature.");
        }
        let e_hlen = u32::from_le_bytes(raw_entity[6..10].try_into().unwrap()) as usize;
        if e_hlen < 10 || e_hlen > raw_entity.len() {
            bail!("Invalid KFX entity header length.");
        }
        if e_hlen > 10 {
            let einfo = decode_single(&raw_entity[10..e_hlen])?;
            if einfo
                .field(SID_DRM_SCHEME)
                .and_then(IonValue::as_i64)
                .unwrap_or(0)
                != 0
            {
                bail!("This KFX book is DRM-protected and cannot be modified.");
            }
            if ftype == 490
                && is_root_entity_fid(fid_sid, 490)
                && einfo
                    .field(SID_COMPR_TYPE)
                    .and_then(IonValue::as_i64)
                    .unwrap_or(0)
                    != 0
            {
                bail!("Compressed metadata entities cannot be patched in-place.");
            }
        }

        let new_rel_off = new_payload.len() as u64;
        if ftype == 490 && is_root_entity_fid(fid_sid, 490) {
            let md = decode_single(&raw_entity[e_hlen..])
                .context("Failed to decode KFX $490 metadata.")?;
            let (updated_ion, updated_meta) = apply_patch_to_metadata_ion(&md, patch);
            let mut enc = IonEncoder::new();
            let encoded_body = enc.encode_doc(&updated_ion);

            // Preserve original ENTY header (typically 10 bytes, zero compression/DRM)
            new_payload.extend_from_slice(&raw_entity[..e_hlen]);
            new_payload.extend_from_slice(&encoded_body);
            let new_len = (e_hlen + encoded_body.len()) as u64;
            new_index.extend_from_slice(&fid_sid.to_le_bytes());
            new_index.extend_from_slice(&ftype.to_le_bytes());
            new_index.extend_from_slice(&new_rel_off.to_le_bytes());
            new_index.extend_from_slice(&new_len.to_le_bytes());
            patched_meta = Some(updated_meta);
        } else {
            if ftype == 538 && is_root_entity_fid(fid_sid, 538) && doc_data_ion.is_none() {
                doc_data_ion = decode_single(&raw_entity[e_hlen..]).ok();
            } else if ftype == 585 && is_root_entity_fid(fid_sid, 585) && features_ion.is_none() {
                features_ion = decode_single(&raw_entity[e_hlen..]).ok();
            }
            new_payload.extend_from_slice(raw_entity);
            new_index.extend_from_slice(&fid_sid.to_le_bytes());
            new_index.extend_from_slice(&ftype.to_le_bytes());
            new_index.extend_from_slice(&new_rel_off.to_le_bytes());
            new_index.extend_from_slice(&(raw_entity.len() as u64).to_le_bytes());
        }
    }

    let mut meta = patched_meta
        .ok_or_else(|| anyhow::anyhow!("KFX file does not contain a $490 metadata entity."))?;
    if let Some(ref dd) = doc_data_ion {
        apply_document_data_to_metadata(dd, &mut meta);
    }
    if let Some(ref cf) = features_ion {
        apply_content_features_to_metadata(cf, &mut meta);
    }

    // Recompute payload SHA-1 and splice into the trailer (preserving exact header_len so every
    // header offset in `ci` stays 100% valid!).
    let payload_sha1 = {
        let mut hasher = Sha1::new();
        hasher.update(&new_payload);
        hex::encode(hasher.finalize())
    };
    let mut new_header = kfx_bytes[..header_len].to_vec();
    new_header[index_offset..index_offset + index_len].copy_from_slice(&new_index);

    let trailer_start = ci_offset + ci_len;
    if trailer_start < header_len {
        splice_trailer_sha1(&mut new_header[trailer_start..header_len], &payload_sha1);
    }

    let mut out = Vec::with_capacity(new_header.len() + new_payload.len());
    out.extend_from_slice(&new_header);
    out.extend_from_slice(&new_payload);

    Ok(PatchedKfxResult { bytes: out, meta })
}

fn splice_trailer_sha1(trailer: &mut [u8], payload_sha1: &str) {
    if payload_sha1.len() != 40 {
        return;
    }
    let Ok(trailer_str) = std::str::from_utf8(trailer) else {
        return;
    };
    let Some(pos) = trailer_str.find("kfxgen_payload_sha1") else {
        return;
    };
    let rest = &trailer_str[pos..];
    let Some(vkey) = rest.find("value") else {
        return;
    };
    let after_key = &rest[vkey + 5..];
    let Some(colon) = after_key.find(':') else {
        return;
    };
    let after_colon = &after_key[colon + 1..];
    let Some(qopen) = after_colon.find('"') else {
        return;
    };
    let sha_start = pos + vkey + 5 + colon + 1 + qopen + 1;
    if sha_start + 40 <= trailer.len() && trailer[sha_start + 40] == b'"' {
        trailer[sha_start..sha_start + 40].copy_from_slice(payload_sha1.as_bytes());
    }
}

#[derive(Clone, Debug)]
pub struct PatchedKfxCover {
    pub bytes: Vec<u8>,
    pub meta: KfxBookMetadata,
    pub normalized_cover_jpeg: Vec<u8>,
}

/// Swap the cover image inside any DRM-free CONT v1/v2 `.kfx` file in-place while leaving
/// every comic page, storyline, font, and untouched entity verbatim byte-for-byte.
///
/// - If the existing `cover_image` resource is dedicated (never referenced by a non-`$439`
///   storyline `$259`, not in `$635` variants, and not sharing its `$165` location with another
///   `$164` resource), replaces its `$417` raw blob and updates `$164` dimensions/MIME in-place.
/// - Otherwise (including aliased comic covers like `e0` or Kindle Create `e7`, or coverless
///   books), allocates a fresh dedicated `$164` + `$417` resource pair (`e_cover` /
///   `resource/rsrc_cover.jpg`), updates `$490` `cover_image` and `$419` `container_entity_map`,
///   and rebuilds only the CONT header so comic page 0 is NEVER overwritten.
pub fn patch_kfx_cover(kfx_bytes: &[u8], new_cover_bytes: &[u8]) -> Result<PatchedKfxCover> {
    let (jpeg_bytes, cover_w, cover_h) =
        crate::engine::covers::normalize_cover_bytes_to_jpeg_with_dims(new_cover_bytes)?;

    if kfx_bytes.len() < 18 || &kfx_bytes[0..4] != b"CONT" {
        bail!("Not a valid KFX container.");
    }
    let version = u16::from_le_bytes([kfx_bytes[4], kfx_bytes[5]]);
    if version != 1 && version != 2 {
        bail!("Unsupported KFX container version {version}.");
    }
    let header_len = u32::from_le_bytes(kfx_bytes[6..10].try_into().unwrap()) as usize;
    let ci_offset = u32::from_le_bytes(kfx_bytes[10..14].try_into().unwrap()) as usize;
    let ci_len = u32::from_le_bytes(kfx_bytes[14..18].try_into().unwrap()) as usize;
    if header_len < 18
        || header_len > kfx_bytes.len()
        || ci_offset.checked_add(ci_len).is_none_or(|e| e > header_len)
    {
        bail!("KFX container header bounds are invalid.");
    }

    let ci = decode_single(&kfx_bytes[ci_offset..ci_offset + ci_len])
        .context("Failed to decode KFX container info.")?;
    if ci
        .field(SID_DRM_SCHEME)
        .and_then(IonValue::as_i64)
        .unwrap_or(0)
        != 0
    {
        bail!("This KFX book is DRM-protected and cannot be modified.");
    }
    if ci
        .field(SID_COMPR_TYPE)
        .and_then(IonValue::as_i64)
        .unwrap_or(0)
        != 0
    {
        bail!("Compressed KFX containers cannot be patched in-place.");
    }

    let index_offset = ci
        .field(SID_INDEX_OFFSET)
        .and_then(IonValue::as_i64)
        .unwrap_or(18) as usize;
    let index_len = ci
        .field(SID_INDEX_LEN)
        .and_then(IonValue::as_i64)
        .unwrap_or(0) as usize;
    if index_offset
        .checked_add(index_len)
        .is_none_or(|e| e > header_len)
        || !index_len.is_multiple_of(24)
    {
        bail!("Invalid KFX entity index table.");
    }

    let doc_sym_offset = ci
        .field(SID_DOC_SYM_OFFSET)
        .and_then(IonValue::as_i64)
        .unwrap_or(0) as usize;
    let doc_sym_len = ci
        .field(SID_DOC_SYM_LEN)
        .and_then(IonValue::as_i64)
        .unwrap_or(0) as usize;
    if doc_sym_len > 0
        && doc_sym_offset
            .checked_add(doc_sym_len)
            .is_none_or(|e| e > header_len)
    {
        bail!("Invalid KFX document symbol table bounds.");
    }

    let mut symtab = if doc_sym_len > 0 {
        let st_val = decode_single(&kfx_bytes[doc_sym_offset..doc_sym_offset + doc_sym_len])
            .context("Failed to decode KFX document symbol table.")?;
        SymbolTable::from_ion(&st_val)?
    } else {
        SymbolTable::new()
    };

    let format_caps_raw: Vec<u8> = if version >= 2 {
        let fc_off = ci
            .field(SID_FORMAT_CAPS_OFFSET)
            .and_then(IonValue::as_i64)
            .unwrap_or(0) as usize;
        let fc_len = ci
            .field(SID_FORMAT_CAPS_LEN)
            .and_then(IonValue::as_i64)
            .unwrap_or(0) as usize;
        if fc_len > 0 && fc_off.checked_add(fc_len).is_some_and(|e| e <= header_len) {
            kfx_bytes[fc_off..fc_off + fc_len].to_vec()
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let orig_trailer_bytes: Vec<u8> = if ci_offset + ci_len < header_len {
        kfx_bytes[ci_offset + ci_len..header_len].to_vec()
    } else {
        Vec::new()
    };

    // Pass 1: validate all entities, inspect `$490`, `$585`, `$538`, `$164`, `$259`, and `$3` symtab fallback.
    struct RawEntitySlice<'a> {
        fid_sid: u32,
        ftype: u32,
        e_hlen: usize,
        raw: &'a [u8],
    }

    let index_chunks = kfx_bytes[index_offset..index_offset + index_len]
        .as_chunks::<24>()
        .0;
    let mut parsed_entities: Vec<RawEntitySlice<'_>> = Vec::with_capacity(index_chunks.len());
    let mut meta_ion: Option<IonValue> = None;
    let mut features_ion: Option<IonValue> = None;
    let mut doc_data_ion: Option<IonValue> = None;
    let mut sample_enty_prefix: Option<Vec<u8>> = None;

    for chunk in index_chunks {
        let fid_sid = u32::from_le_bytes(chunk[0..4].try_into().unwrap());
        let ftype = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
        let rel_off = u64::from_le_bytes(chunk[8..16].try_into().unwrap()) as usize;
        let len = u64::from_le_bytes(chunk[16..24].try_into().unwrap()) as usize;

        let start = header_len
            .checked_add(rel_off)
            .ok_or_else(|| anyhow::anyhow!("Entity offset overflow."))?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| anyhow::anyhow!("Entity length overflow."))?;
        if end > kfx_bytes.len() || len < 10 {
            bail!("KFX entity out of bounds.");
        }
        let raw = &kfx_bytes[start..end];
        if &raw[0..4] != b"ENTY" {
            bail!("Invalid KFX entity signature.");
        }
        let e_hlen = u32::from_le_bytes(raw[6..10].try_into().unwrap()) as usize;
        if e_hlen < 10 || e_hlen > raw.len() {
            bail!("Invalid KFX entity header length.");
        }
        if e_hlen > 10 {
            let einfo = decode_single(&raw[10..e_hlen])?;
            if einfo
                .field(SID_DRM_SCHEME)
                .and_then(IonValue::as_i64)
                .unwrap_or(0)
                != 0
            {
                bail!("This KFX book is DRM-protected and cannot be modified.");
            }
            if einfo
                .field(SID_COMPR_TYPE)
                .and_then(IonValue::as_i64)
                .unwrap_or(0)
                != 0
            {
                bail!("Compressed KFX entities cannot be patched in-place.");
            }
        }
        if sample_enty_prefix.is_none() {
            sample_enty_prefix = Some(raw[..e_hlen].to_vec());
        }
        if ftype == 490 && is_root_entity_fid(fid_sid, 490) && meta_ion.is_none() {
            meta_ion =
                Some(decode_single(&raw[e_hlen..]).context("Failed to decode KFX $490 metadata.")?);
        } else if ftype == 538 && is_root_entity_fid(fid_sid, 538) && doc_data_ion.is_none() {
            doc_data_ion = decode_single(&raw[e_hlen..]).ok();
        } else if ftype == 585 && is_root_entity_fid(fid_sid, 585) && features_ion.is_none() {
            features_ion = decode_single(&raw[e_hlen..]).ok();
        } else if doc_sym_len == 0
            && ftype == 3
            && is_root_entity_fid(fid_sid, 3)
            && let Ok(st_val) = decode_single(&raw[e_hlen..])
            && let Ok(parsed) = SymbolTable::from_ion(&st_val)
        {
            symtab = parsed;
        }
        parsed_entities.push(RawEntitySlice {
            fid_sid,
            ftype,
            e_hlen,
            raw,
        });
    }

    let md = meta_ion
        .ok_or_else(|| anyhow::anyhow!("KFX file does not contain a $490 metadata entity."))?;
    let existing_meta = parse_metadata_ion(&md);

    // Determine whether existing `cover_image` is unaliased (Case A) or aliased/missing (Case B).
    let mut case_a_targets: Option<(u32, u32, String)> = None;
    if let Some(ref cover_res_name) = existing_meta.cover_resource
        && let Some(cover_res_sid) = symtab.lookup(cover_res_name)
        && let Some(cover_res_ent) = parsed_entities
            .iter()
            .find(|e| e.ftype == 164 && e.fid_sid == cover_res_sid)
        && let Ok(cover_res_ion) = decode_single(&cover_res_ent.raw[cover_res_ent.e_hlen..])
        && let Some(loc) = cover_res_ion.field(165).and_then(IonValue::as_str)
        && let Some(cover_raw_sid) = symtab.lookup(loc)
        && parsed_entities
            .iter()
            .any(|e| e.ftype == SID_RAW_MEDIA && e.fid_sid == cover_raw_sid)
    {
        let mut aliased = false;
        // 1. Check all `$259` storylines for any non-`$439` `$175` reference to `cover_res_sid`.
        for ent in &parsed_entities {
            if ent.ftype == 259
                && let Ok(story) = decode_single(&ent.raw[ent.e_hlen..])
            {
                let mut refs = Vec::new();
                collect_all_non_zoom_resource_sids(&story, &mut refs);
                if refs.contains(&cover_res_sid) {
                    aliased = true;
                    break;
                }
            }
        }
        // 2. Check all other `$164` resources for shared `$165` location or `$635` variant reference.
        if !aliased {
            for ent in &parsed_entities {
                if ent.ftype == 164
                    && ent.fid_sid != cover_res_sid
                    && let Ok(other_res) = decode_single(&ent.raw[ent.e_hlen..])
                {
                    if other_res.field(165).and_then(IonValue::as_str) == Some(loc) {
                        aliased = true;
                        break;
                    }
                    if let Some(variants) = other_res.field(635).and_then(IonValue::as_list)
                        && variants
                            .iter()
                            .any(|v| v.as_symbol() == Some(cover_res_sid))
                    {
                        aliased = true;
                        break;
                    }
                }
            }
        }
        if !aliased {
            case_a_targets = Some((cover_res_sid, cover_raw_sid, loc.to_owned()));
        }
    }

    let mut enc = IonEncoder::new();
    let enty_prefix = sample_enty_prefix.unwrap_or_else(|| {
        let einfo = enc.encode_doc(&IonValue::Struct(vec![
            (SID_COMPR_TYPE, IonValue::Int(0)),
            (SID_DRM_SCHEME, IonValue::Int(0)),
        ]));
        let hlen = (4 + 2 + 4 + einfo.len()) as u32;
        let mut p = Vec::with_capacity(hlen as usize);
        p.extend_from_slice(b"ENTY");
        p.extend_from_slice(&1u16.to_le_bytes());
        p.extend_from_slice(&hlen.to_le_bytes());
        p.extend_from_slice(&einfo);
        p
    });

    let build_cover_resource_ion = |res_sid: u32, loc: &str| -> IonValue {
        IonValue::Struct(vec![
            (161, IonValue::Symbol(285)), // format: jpg
            (162, IonValue::String("image/jpg".into())),
            (165, IonValue::String(loc.to_owned())),
            (422, IonValue::Int(i128::from(cover_w))),
            (423, IonValue::Int(i128::from(cover_h))),
            (175, IonValue::Symbol(res_sid)),
        ])
    };

    let mut new_index = Vec::with_capacity(index_len + 48);
    let mut new_payload = Vec::with_capacity(
        kfx_bytes
            .len()
            .saturating_sub(header_len)
            .saturating_add(jpeg_bytes.len())
            .saturating_add(1024),
    );
    let mut updated_meta = existing_meta;

    if let Some((cover_res_sid, cover_raw_sid, cover_loc)) = case_a_targets {
        // Case A: replace dedicated cover `$164` and `$417` in-place (header offsets unchanged!).
        let updated_res_body = enc.encode_doc(&build_cover_resource_ion(cover_res_sid, &cover_loc));
        for ent in &parsed_entities {
            let new_rel_off = new_payload.len() as u64;
            if ent.ftype == 164 && ent.fid_sid == cover_res_sid {
                new_payload.extend_from_slice(&ent.raw[..ent.e_hlen]);
                new_payload.extend_from_slice(&updated_res_body);
                let new_len = (ent.e_hlen + updated_res_body.len()) as u64;
                new_index.extend_from_slice(&ent.fid_sid.to_le_bytes());
                new_index.extend_from_slice(&ent.ftype.to_le_bytes());
                new_index.extend_from_slice(&new_rel_off.to_le_bytes());
                new_index.extend_from_slice(&new_len.to_le_bytes());
            } else if ent.ftype == SID_RAW_MEDIA && ent.fid_sid == cover_raw_sid {
                new_payload.extend_from_slice(&ent.raw[..ent.e_hlen]);
                new_payload.extend_from_slice(&jpeg_bytes);
                let new_len = (ent.e_hlen + jpeg_bytes.len()) as u64;
                new_index.extend_from_slice(&ent.fid_sid.to_le_bytes());
                new_index.extend_from_slice(&ent.ftype.to_le_bytes());
                new_index.extend_from_slice(&new_rel_off.to_le_bytes());
                new_index.extend_from_slice(&new_len.to_le_bytes());
            } else {
                new_payload.extend_from_slice(ent.raw);
                new_index.extend_from_slice(&ent.fid_sid.to_le_bytes());
                new_index.extend_from_slice(&ent.ftype.to_le_bytes());
                new_index.extend_from_slice(&new_rel_off.to_le_bytes());
                new_index.extend_from_slice(&(ent.raw.len() as u64).to_le_bytes());
            }
        }

        if let Some(ref dd) = doc_data_ion {
            apply_document_data_to_metadata(dd, &mut updated_meta);
        }
        if let Some(ref cf) = features_ion {
            apply_content_features_to_metadata(cf, &mut updated_meta);
        }

        let payload_sha1 = {
            let mut hasher = Sha1::new();
            hasher.update(&new_payload);
            hex::encode(hasher.finalize())
        };
        let mut new_header = kfx_bytes[..header_len].to_vec();
        new_header[index_offset..index_offset + index_len].copy_from_slice(&new_index);
        let trailer_start = ci_offset + ci_len;
        if trailer_start < header_len {
            splice_trailer_sha1(&mut new_header[trailer_start..header_len], &payload_sha1);
        }
        let mut out = Vec::with_capacity(new_header.len() + new_payload.len());
        out.extend_from_slice(&new_header);
        out.extend_from_slice(&new_payload);
        return Ok(PatchedKfxCover {
            bytes: out,
            meta: updated_meta,
            normalized_cover_jpeg: jpeg_bytes,
        });
    }

    // Case B: cover is aliased with a comic/book page (e.g. `e0` or Kindle Create `e7`) or missing.
    // Allocate fresh unique local symbols so interior page 0 is NEVER touched!
    let mut suffix = 0usize;
    let new_res_name = loop {
        let candidate = if suffix == 0 {
            "e_cover".to_owned()
        } else {
            format!("e_cover_{suffix}")
        };
        if symtab.lookup(&candidate).is_none() {
            break candidate;
        }
        suffix += 1;
    };
    let mut raw_suffix = 0usize;
    let new_raw_name = loop {
        let candidate = if raw_suffix == 0 {
            "resource/rsrc_cover.jpg".to_owned()
        } else {
            format!("resource/rsrc_cover_{raw_suffix}.jpg")
        };
        if symtab.lookup(&candidate).is_none() {
            break candidate;
        }
        raw_suffix += 1;
    };

    let new_res_sid = symtab.intern(&new_res_name);
    let new_raw_sid = symtab.intern(&new_raw_name);

    let (updated_md_ion, mut patched_meta) = set_cover_image_in_metadata_ion(&md, &new_res_name);
    if let Some(ref dd) = doc_data_ion {
        apply_document_data_to_metadata(dd, &mut patched_meta);
    }
    if let Some(ref cf) = features_ion {
        apply_content_features_to_metadata(cf, &mut patched_meta);
    }
    let updated_md_body = enc.encode_doc(&updated_md_ion);
    let new_res_body = enc.encode_doc(&build_cover_resource_ion(new_res_sid, &new_raw_name));

    for ent in &parsed_entities {
        let new_rel_off = new_payload.len() as u64;
        if ent.ftype == 490 && is_root_entity_fid(ent.fid_sid, 490) {
            new_payload.extend_from_slice(&ent.raw[..ent.e_hlen]);
            new_payload.extend_from_slice(&updated_md_body);
            let new_len = (ent.e_hlen + updated_md_body.len()) as u64;
            new_index.extend_from_slice(&ent.fid_sid.to_le_bytes());
            new_index.extend_from_slice(&ent.ftype.to_le_bytes());
            new_index.extend_from_slice(&new_rel_off.to_le_bytes());
            new_index.extend_from_slice(&new_len.to_le_bytes());
        } else if ent.ftype == SID_ENTITY_MAP && is_root_entity_fid(ent.fid_sid, SID_ENTITY_MAP) {
            let patched_map_body = decode_single(&ent.raw[ent.e_hlen..])
                .ok()
                .map(|em| append_cover_to_entity_map(&em, new_res_sid, new_raw_sid))
                .map(|updated| enc.encode_doc(&updated));
            if let Some(body) = patched_map_body {
                new_payload.extend_from_slice(&ent.raw[..ent.e_hlen]);
                new_payload.extend_from_slice(&body);
                let new_len = (ent.e_hlen + body.len()) as u64;
                new_index.extend_from_slice(&ent.fid_sid.to_le_bytes());
                new_index.extend_from_slice(&ent.ftype.to_le_bytes());
                new_index.extend_from_slice(&new_rel_off.to_le_bytes());
                new_index.extend_from_slice(&new_len.to_le_bytes());
            } else {
                new_payload.extend_from_slice(ent.raw);
                new_index.extend_from_slice(&ent.fid_sid.to_le_bytes());
                new_index.extend_from_slice(&ent.ftype.to_le_bytes());
                new_index.extend_from_slice(&new_rel_off.to_le_bytes());
                new_index.extend_from_slice(&(ent.raw.len() as u64).to_le_bytes());
            }
        } else {
            new_payload.extend_from_slice(ent.raw);
            new_index.extend_from_slice(&ent.fid_sid.to_le_bytes());
            new_index.extend_from_slice(&ent.ftype.to_le_bytes());
            new_index.extend_from_slice(&new_rel_off.to_le_bytes());
            new_index.extend_from_slice(&(ent.raw.len() as u64).to_le_bytes());
        }
    }

    // Append new `$164` cover external_resource entity
    let res_rel_off = new_payload.len() as u64;
    new_payload.extend_from_slice(&enty_prefix);
    new_payload.extend_from_slice(&new_res_body);
    let res_ent_len = (enty_prefix.len() + new_res_body.len()) as u64;
    new_index.extend_from_slice(&new_res_sid.to_le_bytes());
    new_index.extend_from_slice(&164u32.to_le_bytes());
    new_index.extend_from_slice(&res_rel_off.to_le_bytes());
    new_index.extend_from_slice(&res_ent_len.to_le_bytes());

    // Append new `$417` raw JPEG blob entity
    let raw_rel_off = new_payload.len() as u64;
    new_payload.extend_from_slice(&enty_prefix);
    new_payload.extend_from_slice(&jpeg_bytes);
    let raw_ent_len = (enty_prefix.len() + jpeg_bytes.len()) as u64;
    new_index.extend_from_slice(&new_raw_sid.to_le_bytes());
    new_index.extend_from_slice(&SID_RAW_MEDIA.to_le_bytes());
    new_index.extend_from_slice(&raw_rel_off.to_le_bytes());
    new_index.extend_from_slice(&raw_ent_len.to_le_bytes());

    // Rebuild CONT header cleanly with updated symbol table, entity index, container_info, and SHA-1
    let new_doc_sym_bytes = symtab.encode_ion_doc(&mut enc);
    let new_index_offset: u32 = 18;
    let new_index_len = u32::try_from(new_index.len()).context("KFX index length overflow.")?;
    let new_doc_sym_offset = new_index_offset
        .checked_add(new_index_len)
        .context("KFX header offset overflow.")?;
    let new_doc_sym_len =
        u32::try_from(new_doc_sym_bytes.len()).context("KFX symbol table length overflow.")?;
    let new_fc_offset = new_doc_sym_offset
        .checked_add(new_doc_sym_len)
        .context("KFX header offset overflow.")?;
    let new_fc_len =
        u32::try_from(format_caps_raw.len()).context("KFX format_capabilities length overflow.")?;

    let container_id = ci
        .field(SID_CONTAINER_ID)
        .and_then(IonValue::as_str)
        .unwrap_or("")
        .to_owned();
    let chunk_size = ci
        .field(SID_CHUNK_SIZE)
        .and_then(IonValue::as_i64)
        .unwrap_or(4096);
    let mut ci_fields = vec![
        (SID_CONTAINER_ID, IonValue::String(container_id)),
        (SID_COMPR_TYPE, IonValue::Int(0)),
        (SID_DRM_SCHEME, IonValue::Int(0)),
        (
            SID_INDEX_OFFSET,
            IonValue::Int(i128::from(new_index_offset)),
        ),
        (SID_INDEX_LEN, IonValue::Int(i128::from(new_index_len))),
        (
            SID_DOC_SYM_OFFSET,
            IonValue::Int(i128::from(new_doc_sym_offset)),
        ),
        (SID_DOC_SYM_LEN, IonValue::Int(i128::from(new_doc_sym_len))),
        (SID_CHUNK_SIZE, IonValue::Int(i128::from(chunk_size))),
    ];
    if version >= 2 {
        ci_fields.push((
            SID_FORMAT_CAPS_OFFSET,
            IonValue::Int(i128::from(new_fc_offset)),
        ));
        ci_fields.push((SID_FORMAT_CAPS_LEN, IonValue::Int(i128::from(new_fc_len))));
    }
    let new_ci_bytes = enc.encode_doc(&IonValue::Struct(ci_fields));
    let new_ci_offset = new_fc_offset
        .checked_add(new_fc_len)
        .context("KFX header offset overflow.")?;
    let new_ci_len =
        u32::try_from(new_ci_bytes.len()).context("KFX container info length overflow.")?;

    let payload_sha1 = {
        let mut hasher = Sha1::new();
        hasher.update(&new_payload);
        hex::encode(hasher.finalize())
    };
    let mut new_trailer = orig_trailer_bytes;
    if !new_trailer.is_empty() {
        splice_trailer_sha1(&mut new_trailer, &payload_sha1);
    }
    let new_header_len = new_ci_offset
        .checked_add(new_ci_len)
        .and_then(|v| v.checked_add(new_trailer.len() as u32))
        .context("KFX header length overflow.")?;

    let mut out = Vec::with_capacity(new_header_len as usize + new_payload.len());
    out.extend_from_slice(b"CONT");
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&new_header_len.to_le_bytes());
    out.extend_from_slice(&new_ci_offset.to_le_bytes());
    out.extend_from_slice(&new_ci_len.to_le_bytes());
    out.extend_from_slice(&new_index);
    out.extend_from_slice(&new_doc_sym_bytes);
    out.extend_from_slice(&format_caps_raw);
    out.extend_from_slice(&new_ci_bytes);
    out.extend_from_slice(&new_trailer);
    out.extend_from_slice(&new_payload);

    Ok(PatchedKfxCover {
        bytes: out,
        meta: patched_meta,
        normalized_cover_jpeg: jpeg_bytes,
    })
}

fn collect_all_non_zoom_resource_sids(val: &IonValue, out: &mut Vec<u32>) {
    match val {
        IonValue::Struct(fields) => {
            if fields
                .iter()
                .any(|(k, v)| *k == 159 && v.as_symbol() == Some(439))
            {
                return;
            }
            for (k, v) in fields {
                if *k == 175
                    && let Some(sid) = v.as_symbol()
                {
                    out.push(sid);
                } else {
                    collect_all_non_zoom_resource_sids(v, out);
                }
            }
        }
        IonValue::List(items) => {
            for item in items {
                collect_all_non_zoom_resource_sids(item, out);
            }
        }
        IonValue::Annotated(_, inner) => collect_all_non_zoom_resource_sids(inner, out),
        _ => {}
    }
}

fn set_cover_image_in_metadata_ion(
    md: &IonValue,
    new_cover_res_name: &str,
) -> (IonValue, KfxBookMetadata) {
    let kv =
        |k: &str, v: IonValue| IonValue::Struct(vec![(492, IonValue::String(k.into())), (307, v)]);
    let mut new_cats: Vec<IonValue> = Vec::new();
    let mut saw_title_cat = false;

    if let Some(cats) = md.field(491).and_then(IonValue::as_list) {
        for cat in cats {
            let cat_name = cat.field(495).and_then(IonValue::as_str).unwrap_or("");
            if cat_name == "kindle_title_metadata" {
                saw_title_cat = true;
                let mut entries: Vec<IonValue> = Vec::new();
                if let Some(orig_entries) = cat.field(258).and_then(IonValue::as_list) {
                    for entry in orig_entries {
                        let key = entry.field(492).and_then(IonValue::as_str).unwrap_or("");
                        if key != "cover_image" {
                            entries.push(entry.clone());
                        }
                    }
                }
                entries.push(kv(
                    "cover_image",
                    IonValue::String(new_cover_res_name.to_owned()),
                ));
                new_cats.push(IonValue::Struct(vec![
                    (495, IonValue::String("kindle_title_metadata".into())),
                    (258, IonValue::List(entries)),
                ]));
            } else {
                new_cats.push(cat.clone());
            }
        }
    }
    if !saw_title_cat {
        new_cats.push(IonValue::Struct(vec![
            (495, IonValue::String("kindle_title_metadata".into())),
            (
                258,
                IonValue::List(vec![kv(
                    "cover_image",
                    IonValue::String(new_cover_res_name.to_owned()),
                )]),
            ),
        ]));
    }
    let updated_ion = IonValue::Struct(vec![(491, IonValue::List(new_cats))]);
    let updated_meta = parse_metadata_ion(&updated_ion);
    (updated_ion, updated_meta)
}

fn append_cover_to_entity_map(em: &IonValue, new_res_sid: u32, new_raw_sid: u32) -> IonValue {
    let Some(fields) = em.as_struct() else {
        return em.clone();
    };
    let mut out_fields: Vec<(u32, IonValue)> = Vec::with_capacity(fields.len() + 1);
    let mut saw_deps = false;
    for (k, v) in fields {
        if *k == 252 {
            if let Some(containers) = v.as_list() {
                let mut updated_containers = Vec::with_capacity(containers.len());
                for (idx, c) in containers.iter().enumerate() {
                    if idx == 0
                        && let Some(cfields) = c.as_struct()
                    {
                        let mut new_cfields = Vec::with_capacity(cfields.len());
                        for (ck, cv) in cfields {
                            if *ck == 181
                                && let Some(items) = cv.as_list()
                            {
                                let mut new_items = items.to_vec();
                                new_items.push(IonValue::Symbol(new_res_sid));
                                new_items.push(IonValue::Symbol(new_raw_sid));
                                new_cfields.push((*ck, IonValue::List(new_items)));
                            } else {
                                new_cfields.push((*ck, cv.clone()));
                            }
                        }
                        updated_containers.push(IonValue::Struct(new_cfields));
                    } else {
                        updated_containers.push(c.clone());
                    }
                }
                out_fields.push((*k, IonValue::List(updated_containers)));
            } else {
                out_fields.push((*k, v.clone()));
            }
        } else if *k == 253 {
            saw_deps = true;
            let mut deps = v.as_list().map(<[_]>::to_vec).unwrap_or_default();
            deps.push(IonValue::Struct(vec![
                (155, IonValue::Symbol(new_res_sid)),
                (254, IonValue::List(vec![IonValue::Symbol(new_raw_sid)])),
            ]));
            out_fields.push((*k, IonValue::List(deps)));
        } else {
            out_fields.push((*k, v.clone()));
        }
    }
    if !saw_deps {
        out_fields.push((
            253,
            IonValue::List(vec![IonValue::Struct(vec![
                (155, IonValue::Symbol(new_res_sid)),
                (254, IonValue::List(vec![IonValue::Symbol(new_raw_sid)])),
            ])]),
        ));
    }
    IonValue::Struct(out_fields)
}

fn apply_patch_to_metadata_ion(
    md: &IonValue,
    patch: &KfxMetadataPatch,
) -> (IonValue, KfxBookMetadata) {
    let existing = parse_metadata_ion(md);
    let kv =
        |k: &str, v: IonValue| IonValue::Struct(vec![(492, IonValue::String(k.into())), (307, v)]);

    let series_changed = patch.series.is_some()
        || patch.series_index.is_some()
        || patch.series_title_format.is_some();
    let effective_series = patch
        .series
        .as_deref()
        .map(str::trim)
        .unwrap_or(existing.series.trim())
        .to_owned();
    let effective_series_index = patch
        .series_index
        .as_deref()
        .map(str::trim)
        .unwrap_or(existing.series_index.trim())
        .to_owned();
    let effective_base_title = patch
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(existing.title.trim())
        .to_owned();

    let (display_title, computed_title_pron) = if patch.title.is_some() || series_changed {
        let fmt = patch
            .series_title_format
            .unwrap_or(crate::settings::SeriesTitleFormat::SortOnly);
        let (t, tp) = crate::engine::metadata::resolve_series_kfx_metadata(
            &effective_base_title,
            "",
            &effective_series,
            &effective_series_index,
            fmt,
        );
        let sort = tp.or_else(|| {
            let s = crate::engine::metadata::compute_sort_title(&t);
            (!s.is_empty()).then_some(s)
        });
        (t, sort)
    } else {
        (existing.title.clone(), existing.title_pronunciation.clone())
    };

    let effective_authors: Vec<String> = if let Some(ref raw_author) = patch.author {
        raw_author
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    } else {
        existing.authors.clone()
    };
    let computed_author_pron = if patch.author.is_some() {
        let joined = effective_authors.join("; ");
        let s = crate::engine::metadata::compute_author_sort(&joined);
        (!s.is_empty()).then_some(s)
    } else {
        existing.author_pronunciation.clone()
    };

    let effective_publisher = patch
        .publisher
        .as_deref()
        .map(str::trim)
        .unwrap_or(existing.publisher.trim())
        .to_owned();
    let effective_description = patch
        .description
        .as_deref()
        .map(str::trim)
        .unwrap_or(existing.description.trim())
        .to_owned();
    let effective_pub_date = patch
        .pub_date
        .as_deref()
        .map(str::trim)
        .unwrap_or(existing.pub_date.trim())
        .to_owned();
    let effective_language = patch
        .language
        .as_deref()
        .map(str::trim)
        .unwrap_or(existing.language.trim())
        .to_owned();
    let effective_tags: Vec<String> = if let Some(ref tags) = patch.tags {
        let mut out = Vec::new();
        for t in tags {
            let trimmed = t.trim();
            if !trimmed.is_empty() && !out.iter().any(|e: &String| e.eq_ignore_ascii_case(trimmed))
            {
                out.push(trimmed.to_owned());
            }
        }
        out
    } else {
        existing.tags.clone()
    };

    let new_asin_pair: Option<(String, &'static str)> = patch.asin.as_deref().map(|raw| {
        let trimmed = raw.trim();
        if let Some(real) = crate::engine::metadata::normalize_asin(trimmed) {
            (real, "EBOK")
        } else if is_valid_pdoc_id(trimmed) {
            (trimmed.to_ascii_uppercase(), "PDOC")
        } else {
            let synthetic = Uuid::new_v4().simple().to_string().to_uppercase();
            (synthetic, "PDOC")
        }
    });

    // Rebuild `$490 -> $491` preserving every untouched category & entry (cover_image, asset_id,
    // book_id, is_sample, override_kindle_font, illustrator, capability, audit, ebook metadata!).
    let mut new_cats: Vec<IonValue> = Vec::new();
    let mut saw_title_cat = false;

    if let Some(cats) = md.field(491).and_then(IonValue::as_list) {
        for cat in cats {
            let cat_name = cat.field(495).and_then(IonValue::as_str).unwrap_or("");
            if cat_name == "kindle_thing_metadata" {
                // Re-emitted cleanly below
                continue;
            }
            if cat_name == "kindle_title_metadata" {
                saw_title_cat = true;
                let mut entries: Vec<IonValue> = Vec::new();
                if let Some(orig_entries) = cat.field(258).and_then(IonValue::as_list) {
                    for entry in orig_entries {
                        let key = entry.field(492).and_then(IonValue::as_str).unwrap_or("");
                        let replaced = matches!(
                            key,
                            "title"
                                | "title_pronunciation"
                                | "author"
                                | "author_pronunciation"
                                | "publisher"
                                | "description"
                                | "issue_date"
                                | "language"
                        ) || (new_asin_pair.is_some()
                            && matches!(key, "ASIN" | "content_id" | "cde_content_type"));
                        if !replaced {
                            entries.push(entry.clone());
                        }
                    }
                }
                if let Some((ref id, cde)) = new_asin_pair {
                    entries.push(kv("ASIN", IonValue::String(id.clone())));
                    entries.push(kv("content_id", IonValue::String(id.clone())));
                    entries.push(kv("cde_content_type", IonValue::String(cde.into())));
                }
                if !effective_language.is_empty() {
                    entries.push(kv("language", IonValue::String(effective_language.clone())));
                }
                if !display_title.is_empty() {
                    entries.push(kv("title", IonValue::String(display_title.clone())));
                }
                for a in &effective_authors {
                    entries.push(kv("author", IonValue::String(a.clone())));
                }
                if !effective_publisher.is_empty() {
                    entries.push(kv(
                        "publisher",
                        IonValue::String(effective_publisher.clone()),
                    ));
                }
                if !effective_description.is_empty() {
                    entries.push(kv(
                        "description",
                        IonValue::String(effective_description.clone()),
                    ));
                }
                if !effective_pub_date.is_empty() {
                    entries.push(kv(
                        "issue_date",
                        IonValue::String(effective_pub_date.clone()),
                    ));
                }
                if let Some(ref tp) = computed_title_pron
                    && !tp.trim().is_empty()
                {
                    entries.push(kv("title_pronunciation", IonValue::String(tp.clone())));
                }
                if let Some(ref ap) = computed_author_pron
                    && !ap.trim().is_empty()
                {
                    entries.push(kv("author_pronunciation", IonValue::String(ap.clone())));
                }
                new_cats.push(IonValue::Struct(vec![
                    (495, IonValue::String("kindle_title_metadata".into())),
                    (258, IonValue::List(entries)),
                ]));
            } else {
                new_cats.push(cat.clone());
            }
        }
    }

    if !saw_title_cat {
        let mut entries = Vec::new();
        if let Some((ref id, cde)) = new_asin_pair {
            entries.push(kv("ASIN", IonValue::String(id.clone())));
            entries.push(kv("content_id", IonValue::String(id.clone())));
            entries.push(kv("cde_content_type", IonValue::String(cde.into())));
        }
        if !display_title.is_empty() {
            entries.push(kv("title", IonValue::String(display_title.clone())));
        }
        for a in &effective_authors {
            entries.push(kv("author", IonValue::String(a.clone())));
        }
        new_cats.push(IonValue::Struct(vec![
            (495, IonValue::String("kindle_title_metadata".into())),
            (258, IonValue::List(entries)),
        ]));
    }

    if let Some(kt_cat) = build_kindle_thing_metadata_category(
        &effective_series,
        &effective_series_index,
        &effective_tags,
    ) {
        new_cats.push(kt_cat);
    }

    let updated_ion = IonValue::Struct(vec![(491, IonValue::List(new_cats))]);
    let updated_meta = parse_metadata_ion(&updated_ion);
    (updated_ion, updated_meta)
}

#[derive(Clone, Debug)]
pub struct ExtractedKfxComic {
    #[allow(dead_code)]
    pub pages: usize,
    pub meta: KfxBookMetadata,
}

fn collect_resource_sids_from_ion(val: &IonValue, out: &mut Vec<u32>) {
    match val {
        IonValue::Struct(fields) => {
            // Skip `$439` Guided View zoom_target overlays (they repeat the page image resource)
            let is_zoom_target = fields
                .iter()
                .any(|(k, v)| *k == 159 && v.as_symbol() == Some(439));
            if is_zoom_target {
                return;
            }
            // Image leaf node (`$159: $271` image with `$175` resource_name)
            let is_image = fields
                .iter()
                .any(|(k, v)| *k == 159 && v.as_symbol() == Some(271));
            if is_image {
                if let Some(sid) = fields
                    .iter()
                    .find(|(k, _)| *k == 175)
                    .and_then(|(_, v)| v.as_symbol())
                {
                    out.push(sid);
                }
                return;
            }
            for (k, v) in fields {
                // Skip `$214` thumbnail links
                if *k == 214 {
                    continue;
                }
                collect_resource_sids_from_ion(v, out);
            }
        }
        IonValue::List(items) => {
            for item in items {
                collect_resource_sids_from_ion(item, out);
            }
        }
        IonValue::Annotated(_, inner) => collect_resource_sids_from_ion(inner, out),
        _ => {}
    }
}

fn xml_escape_simple(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

fn build_comic_info_xml(meta: &KfxBookMetadata, page_count: usize) -> String {
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<ComicInfo>\n");
    if !meta.title.trim().is_empty() {
        xml.push_str(&format!(
            "  <Title>{}</Title>\n",
            xml_escape_simple(meta.title.trim())
        ));
    }
    if !meta.series.trim().is_empty() {
        xml.push_str(&format!(
            "  <Series>{}</Series>\n",
            xml_escape_simple(meta.series.trim())
        ));
    }
    if !meta.series_index.trim().is_empty() {
        xml.push_str(&format!(
            "  <Number>{}</Number>\n",
            xml_escape_simple(meta.series_index.trim())
        ));
    }
    if !meta.authors.is_empty() {
        xml.push_str(&format!(
            "  <Writer>{}</Writer>\n",
            xml_escape_simple(&meta.authors.join("; "))
        ));
    }
    if !meta.publisher.trim().is_empty() {
        xml.push_str(&format!(
            "  <Publisher>{}</Publisher>\n",
            xml_escape_simple(meta.publisher.trim())
        ));
    }
    if let Some(year_str) = meta
        .pub_date
        .trim()
        .get(..4)
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
    {
        xml.push_str(&format!("  <Year>{year_str}</Year>\n"));
    }
    if !meta.description.trim().is_empty() {
        xml.push_str(&format!(
            "  <Summary>{}</Summary>\n",
            xml_escape_simple(meta.description.trim())
        ));
    }
    if !meta.language.trim().is_empty() {
        xml.push_str(&format!(
            "  <LanguageISO>{}</LanguageISO>\n",
            xml_escape_simple(meta.language.trim())
        ));
    }
    if !meta.tags.is_empty() {
        xml.push_str(&format!(
            "  <Tags>{}</Tags>\n",
            xml_escape_simple(&meta.tags.join(", "))
        ));
    }
    if meta.direction.eq_ignore_ascii_case("rtl") {
        xml.push_str("  <Manga>YesAndRightToLeft</Manga>\n");
    }
    xml.push_str(&format!("  <PageCount>{page_count}</PageCount>\n"));
    xml.push_str("</ComicInfo>\n");
    xml
}

fn ion_to_u32(val: &IonValue) -> Option<u32> {
    match val {
        IonValue::Int(n) => u32::try_from(*n).ok(),
        IonValue::Decimal { coeff, exp } => {
            if *coeff < 0 {
                return None;
            }
            if *exp == 0 {
                u32::try_from(*coeff).ok()
            } else if *exp > 0 {
                let mult = 10i128.checked_pow(*exp as u32)?;
                u32::try_from(coeff.checked_mul(mult)?).ok()
            } else {
                let div = 10i128.checked_pow((-*exp) as u32)?;
                u32::try_from(*coeff / div).ok()
            }
        }
        IonValue::Annotated(_, inner) => ion_to_u32(inner),
        _ => None,
    }
}

fn reconstruct_hdv_tiled_image(
    container: &KfxContainer,
    hd_res: &IonValue,
) -> Result<Option<(&'static str, Vec<u8>)>> {
    let Some(rows) = hd_res.field(636).and_then(IonValue::as_list) else {
        return Ok(None);
    };
    let Some(full_w) = hd_res.field(422).and_then(ion_to_u32) else {
        return Ok(None);
    };
    let Some(full_h) = hd_res.field(423).and_then(ion_to_u32) else {
        return Ok(None);
    };
    let Some(tile_w) = hd_res.field(637).and_then(ion_to_u32) else {
        return Ok(None);
    };
    let Some(tile_h) = hd_res.field(638).and_then(ion_to_u32) else {
        return Ok(None);
    };
    if full_w == 0 || full_h == 0 || tile_w == 0 || tile_h == 0 {
        return Ok(None);
    }
    if u64::from(full_w) * u64::from(full_h) > 120_000_000 {
        bail!("KFX HDV image dimensions ({full_w}x{full_h}) exceed safety limit.");
    }
    let padding = hd_res.field(797).and_then(ion_to_u32).unwrap_or(0);

    // Decode all tiles first so a missing/corrupt tile cleanly falls back to SD rather than
    // silently leaving white rectangular holes, and preserve L8 grayscale when every tile is L8.
    let mut decoded_tiles: Vec<(u32, u32, u32, u32, image::DynamicImage)> = Vec::new();
    let mut all_luma = true;
    for (ty, row_val) in rows.iter().enumerate() {
        let Some(cols) = row_val.as_list() else {
            return Ok(None);
        };
        let dst_y = (ty as u32).saturating_mul(tile_h);
        if dst_y >= full_h {
            continue;
        }
        let top_pad = if ty == 0 { 0 } else { padding };
        for (tx, loc_val) in cols.iter().enumerate() {
            let dst_x = (tx as u32).saturating_mul(tile_w);
            if dst_x >= full_w {
                continue;
            }
            let Some(loc) = loc_val.as_str() else {
                return Ok(None);
            };
            let Some(raw_sid) = container.symtab.lookup(loc) else {
                return Ok(None);
            };
            let Some(raw_bytes) = container.entity_raw(SID_RAW_MEDIA, raw_sid) else {
                return Ok(None);
            };
            let tile_img = image::load_from_memory(raw_bytes)
                .with_context(|| format!("Failed to decode KFX HDV tile {loc}"))?;
            if !matches!(tile_img, image::DynamicImage::ImageLuma8(_)) {
                all_luma = false;
            }
            let left_pad = if tx == 0 { 0 } else { padding };
            decoded_tiles.push((dst_x, dst_y, left_pad, top_pad, tile_img));
        }
    }
    if decoded_tiles.is_empty() {
        return Ok(None);
    }

    if all_luma {
        let mut canvas = vec![255u8; (full_w as usize) * (full_h as usize)];
        let full_stride = full_w as usize;
        for (dst_x, dst_y, left_pad, top_pad, tile_img) in decoded_tiles {
            let gray = tile_img.into_luma8();
            let copy_w = tile_w
                .min(full_w - dst_x)
                .min(gray.width().saturating_sub(left_pad)) as usize;
            let copy_h = tile_h
                .min(full_h - dst_y)
                .min(gray.height().saturating_sub(top_pad)) as usize;
            let src_stride = gray.width() as usize;
            let src_raw = gray.as_raw();
            for y in 0..copy_h {
                let s_off = (top_pad as usize + y) * src_stride + left_pad as usize;
                let d_off = (dst_y as usize + y) * full_stride + dst_x as usize;
                canvas[d_off..d_off + copy_w].copy_from_slice(&src_raw[s_off..s_off + copy_w]);
            }
        }
        let jpg = crate::engine::images::encode_opaque_jpeg_luma(&canvas, full_w, full_h, 95)?;
        Ok(Some(("jpg", jpg)))
    } else {
        let mut canvas = image::RgbImage::from_pixel(full_w, full_h, image::Rgb([255, 255, 255]));
        for (dst_x, dst_y, left_pad, top_pad, tile_img) in decoded_tiles {
            let tile_rgb = tile_img.to_rgb8();
            let copy_w = tile_w
                .min(full_w - dst_x)
                .min(tile_rgb.width().saturating_sub(left_pad));
            let copy_h = tile_h
                .min(full_h - dst_y)
                .min(tile_rgb.height().saturating_sub(top_pad));
            for y in 0..copy_h {
                for x in 0..copy_w {
                    let px = *tile_rgb.get_pixel(left_pad + x, top_pad + y);
                    canvas.put_pixel(dst_x + x, dst_y + y, px);
                }
            }
        }
        let jpg = crate::engine::images::encode_opaque_jpeg_rgb(&canvas, 95)?;
        Ok(Some(("jpg", jpg)))
    }
}

/// Extract all full-resolution pages in reading order (reconstructing HDV `$636` tiles when
/// present) + `ComicInfo.xml` from a DRM-free fixed-layout comic `.kfx` into a `.cbz` archive.
pub fn extract_kfx_comic_to_cbz(kfx_bytes: &[u8], out_cbz: &Path) -> Result<ExtractedKfxComic> {
    let container = KfxContainer::deserialize(kfx_bytes)?;
    let meta = container.extract_metadata();
    if !meta.is_comic {
        bail!("This KFX book is reflowable text, not a fixed-layout comic.");
    }

    // Walk primary reading order (`$538` -> `$169` -> first order `$170` sections -> `$260` -> `$259`)
    let mut section_sids: Vec<u32> = Vec::new();
    if let Some(doc_data) = container.root_ion(538).or_else(|| container.root_ion(258))
        && let Some(orders) = doc_data.field(169).and_then(IonValue::as_list)
        && let Some(first_order) = orders.first()
        && let Some(secs) = first_order.field(170).and_then(IonValue::as_list)
    {
        for s in secs {
            if let Some(sid) = s.as_symbol() {
                section_sids.push(sid);
            }
        }
    }

    // Dedup ONLY within each section/storyline (not globally across the book!) so repeated blank
    // spacer pages sharing a resource SID never get dropped and shift double-page spread alignment.
    let mut page_res_sids: Vec<u32> = Vec::new();

    for sec_sid in section_sids {
        let Some(sec) = container.entity_ion(260, sec_sid) else {
            continue;
        };
        let mut story_sids: Vec<u32> = Vec::new();
        if let Some(pts) = sec.field(141).and_then(IonValue::as_list) {
            for pt in pts {
                if let Some(story_sid) = pt.field(176).and_then(IonValue::as_symbol)
                    && !story_sids.contains(&story_sid)
                {
                    story_sids.push(story_sid);
                }
            }
        }
        let mut seen_in_sec: rustc_hash::FxHashSet<u32> = rustc_hash::FxHashSet::default();
        for story_sid in story_sids {
            if let Some(story) = container.entity_ion(259, story_sid) {
                let mut found = Vec::new();
                collect_resource_sids_from_ion(story, &mut found);
                for rsid in found {
                    if seen_in_sec.insert(rsid) {
                        page_res_sids.push(rsid);
                    }
                }
            }
        }
    }

    // Fallback for third-party fixed-layout KFX structures: scan `$259` storylines in order
    if page_res_sids.is_empty() {
        for entity in &container.entities {
            if entity.ftype == 259
                && let EntityPayload::Ion(ref story) = entity.payload
            {
                let mut found = Vec::new();
                collect_resource_sids_from_ion(story, &mut found);
                let mut seen_in_story: rustc_hash::FxHashSet<u32> =
                    rustc_hash::FxHashSet::default();
                for rsid in found {
                    if seen_in_story.insert(rsid) {
                        page_res_sids.push(rsid);
                    }
                }
            }
        }
    }

    if page_res_sids.is_empty() {
        bail!("Couldn't find any comic pages inside this KFX file.");
    }

    if let Some(parent) = out_cbz.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_path = out_cbz.with_extension("cbz.tmp");
    let file = File::create(&tmp_path)
        .with_context(|| format!("Couldn't create {}", tmp_path.display()))?;
    let mut zip = zip::ZipWriter::new(BufWriter::new(file));
    let store_opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);

    let mut extracted_count = 0usize;
    for rsid in page_res_sids {
        let Some(res) = container.entity_ion(164, rsid) else {
            continue;
        };
        // Prefer direct `$636` tiled image or the highest-resolution `$635` HDV variant;
        // otherwise extract lossless raw `$165` media directly.
        let mut page_img: Option<(&'static str, Vec<u8>)> = None;
        if res.field(636).is_some()
            && let Ok(Some(rebuilt)) = reconstruct_hdv_tiled_image(&container, res)
        {
            page_img = Some(rebuilt);
        }
        if page_img.is_none()
            && let Some(variants) = res.field(635).and_then(IonValue::as_list)
        {
            let mut hd_candidates: Vec<(u64, &IonValue)> = variants
                .iter()
                .filter_map(|v| v.as_symbol().and_then(|sid| container.entity_ion(164, sid)))
                .map(|hd_res| {
                    let w = u64::from(hd_res.field(422).and_then(ion_to_u32).unwrap_or(0));
                    let h = u64::from(hd_res.field(423).and_then(ion_to_u32).unwrap_or(0));
                    (w.saturating_mul(h), hd_res)
                })
                .collect();
            hd_candidates.sort_by_key(|b| std::cmp::Reverse(b.0));
            for (_, hd_res) in hd_candidates {
                if let Ok(Some(rebuilt)) = reconstruct_hdv_tiled_image(&container, hd_res) {
                    page_img = Some(rebuilt);
                    break;
                }
            }
        }
        if page_img.is_none()
            && let Some(loc) = res.field(165).and_then(IonValue::as_str)
            && let Some(raw_sid) = container.symtab.lookup(loc)
            && let Some(raw) = container.entity_raw(SID_RAW_MEDIA, raw_sid)
        {
            let ext = detect_image_ext(raw, res.field(161).and_then(IonValue::as_symbol));
            page_img = Some((ext, raw.to_vec()));
        }
        if let Some((ext, bytes)) = page_img {
            extracted_count += 1;
            let entry_name = format!("{extracted_count:04}.{ext}");
            zip.start_file(entry_name, store_opts)?;
            zip.write_all(&bytes)?;
        }
    }

    if extracted_count == 0 {
        drop(zip);
        let _ = fs::remove_file(&tmp_path);
        bail!("Couldn't extract any readable comic pages from this KFX file.");
    }

    let ci_xml = build_comic_info_xml(&meta, extracted_count);
    let deflate_opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("ComicInfo.xml", deflate_opts)?;
    zip.write_all(ci_xml.as_bytes())?;
    zip.finish()?;

    crate::platform::replace_file(&tmp_path, out_cbz)?;
    Ok(ExtractedKfxComic {
        pages: extracted_count,
        meta,
    })
}

// ============================================================================
// Pure-Rust Fixed-Layout Comic KFX Writer & Validator
// ============================================================================

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn write_comic_with_progress<F>(
    pages: &mut [PreparedPage],
    output: &Path,
    title: &str,
    author: &str,
    direction: &str,
    identity: &str,
    asin: Option<&str>,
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
    let synthetic_id = id_uuid.simple().to_string().to_uppercase();
    let real_asin = asin.and_then(crate::engine::metadata::normalize_asin);
    let (effective_id, cde_content_type) = match real_asin {
        Some(real) => (real, "EBOK"),
        None => (synthetic_id, "PDOC"),
    };
    let container_id = make_container_id(&format!("comic:{identity}"));

    let mut symtab = SymbolTable::new();
    let nav_id = symtab.intern(&Uuid::new_v5(&id_uuid, b"nav").to_string());
    let has_chapters = pages.iter().any(|p| p.chapter.is_some());
    let toc_nav_id = has_chapters.then(|| symtab.intern("nav_toc"));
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
    let kv =
        |k: &str, v: IonValue| IonValue::Struct(vec![(492, IonValue::String(k.into())), (307, v)]);
    let mut title_entries = vec![
        kv("ASIN", IonValue::String(effective_id.clone())),
        kv("asset_id", IonValue::String(container_id.clone())),
        kv("book_id", IonValue::String(identity.into())),
        kv(
            "cde_content_type",
            IonValue::String(cde_content_type.into()),
        ),
        kv("content_id", IonValue::String(effective_id)),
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
                    (
                        258,
                        IonValue::List(vec![kv("selection", IonValue::String("enabled".into()))]),
                    ),
                ]),
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_audit_metadata".into())),
                    (
                        258,
                        IonValue::List(vec![
                            kv("file_creator", IonValue::String("Kindle Thing".into())),
                            kv(
                                "creator_version",
                                IonValue::String(env!("CARGO_PKG_VERSION").into()),
                            ),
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

    // $389 book_navigation (landmarks + automatic chapter TOC when subfolders exist)
    let mut nav_containers = Vec::new();
    if let Some(toc_sid) = toc_nav_id {
        let toc_units: Vec<IonValue> = pages
            .iter()
            .enumerate()
            .filter_map(|(index, page)| {
                let label = page.chapter.as_ref()?;
                let eid = 1000 + index as i128 * 3;
                Some(IonValue::Annotated(
                    vec![393],
                    Box::new(IonValue::Struct(vec![
                        (
                            241,
                            IonValue::Struct(vec![(244, IonValue::String(label.clone()))]),
                        ),
                        (
                            246,
                            IonValue::Struct(vec![
                                (155, IonValue::Int(eid)),
                                (143, IonValue::Int(0)),
                            ]),
                        ),
                    ])),
                ))
            })
            .collect();
        if !toc_units.is_empty() {
            nav_containers.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(212)),
                    (239, IonValue::Symbol(toc_sid)),
                    (247, IonValue::List(toc_units)),
                ])),
            ));
        }
    }
    let nav_unit = IonValue::Annotated(
        vec![393],
        Box::new(IonValue::Struct(vec![
            (238, IonValue::Symbol(233)),
            (
                241,
                IonValue::Struct(vec![(244, IonValue::String("cover-nav-unit".into()))]),
            ),
            (
                246,
                IonValue::Struct(vec![(155, IonValue::Int(1000)), (143, IonValue::Int(0))]),
            ),
        ])),
    );
    nav_containers.push(IonValue::Annotated(
        vec![391],
        Box::new(IonValue::Struct(vec![
            (235, IonValue::Symbol(236)),
            (239, IonValue::Symbol(nav_id)),
            (247, IonValue::List(vec![nav_unit])),
        ])),
    ));
    entities.push(KfxEntity {
        ftype: 389,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(vec![IonValue::Struct(vec![
            (178, IonValue::Symbol(351)),
            (392, IonValue::List(nav_containers)),
        ])])),
    });

    let mut positions = Vec::with_capacity(pages.len());
    let mut offsets = Vec::with_capacity(pages.len() * 3 + 1);
    let mut locations = Vec::with_capacity(pages.len());
    let mut contains = Vec::with_capacity(pages.len() * 4);
    let mut dependencies = Vec::with_capacity(pages.len() * 2);

    let mut last_pack_report = Instant::now() - Duration::from_secs(1);
    for (index, page) in pages.iter_mut().enumerate() {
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

        // $417 bcRawMedia (moved directly from RAM or spooled file with zero copies)
        let image_blob = std::mem::take(&mut page.blob);
        if image_blob.is_empty() {
            bail!("A prepared page had no image data.");
        }
        entities.push(KfxEntity {
            ftype: SID_RAW_MEDIA,
            fid: Some(raw_id),
            payload: EntityPayload::RawBlob(image_blob),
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
                0.05 + 0.55 * (done as f32 / total_pages as f32),
            );
            last_pack_report = Instant::now();
        }
    }
    offsets.push(IonValue::Struct(vec![
        (184, IonValue::Int(total_pages as i128 * 3)),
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

    progress("Building the comic · streaming KFX to disk", 0.65);
    let mut container = KfxContainer {
        container_id,
        creator_app: "Kindle Thing".into(),
        creator_version: env!("CARGO_PKG_VERSION").into(),
        symtab,
        format_capabilities: IonValue::List(Vec::new()),
        entities,
    };
    let (expected_len, payload_sha1) = container.write_to_file(output)?;
    if expected_len == 0 {
        bail!("The KFX encoder produced no output.");
    }
    progress("Building the comic · complete", 1.0);
    Ok(ValidationSummary {
        content_hash: payload_sha1,
        bytes: expected_len,
        pages: total_pages,
    })
}

#[cfg(test)]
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
    /// Collect primary page image `$175` resource SIDs from a comic `$259` storyline in exact
    /// reading order (handling single `scale_fit` pages, 2-child `$438 facing_page` spreads,
    /// and 1-child `$656` connected DPS spreads, while skipping `$439 zoom_target` overlays).
    fn collect_story_page_resources(node: &IonValue, out: &mut Vec<u32>) {
        if node.field(159).and_then(IonValue::as_symbol) == Some(439) {
            return;
        }
        if node.field(159).and_then(IonValue::as_symbol) == Some(271)
            && let Some(res_sid) = node.field(175).and_then(IonValue::as_symbol)
        {
            out.push(res_sid);
            return;
        }
        if let Some(children) = node.field(146).and_then(IonValue::as_list) {
            for child in children {
                collect_story_page_resources(child, out);
            }
        }
    }

    let mut actual_res_sids: Vec<u32> = Vec::with_capacity(pages.len());
    for section_sym in section_list {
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
        collect_story_page_resources(story, &mut actual_res_sids);
    }

    if actual_res_sids.len() != pages.len() {
        bail!("The converted page count does not match the source.");
    }

    for (res_sid, expected) in actual_res_sids.into_iter().zip(pages.iter()) {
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
        let expected_bytes = expected.blob.read_bytes()?;
        if raw != expected_bytes.as_slice() {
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
        content_hash: sha256_hex(&data),
        bytes: data.len() as u64,
        pages: pages.len(),
    })
}

pub(crate) fn fragment_order(ftype: u32) -> usize {
    match ftype {
        585 => 0,
        490 => 1,
        258 => 2,
        538 => 3,
        389 => 4,
        390 => 5,
        260 => 6,
        259 => 7,
        145 => 8,
        756 => 9,
        692 => 10,
        263 => 11,
        157 => 12,
        391 => 13,
        266 => 14,
        394 => 15,
        264 => 16,
        265 => 17,
        550 => 18,
        609 => 19,
        611 => 20,
        597 => 21,
        395 => 22,
        262 => 23,
        164 => 24,
        418 => 25,
        417 => 26,
        419 => 27,
        _ => 28,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn rejects_short_header_len_without_panicking() {
        // Build a minimal 24-byte buffer with valid KFX magic + version 2, but header_len = 10 (< 18)
        let mut malformed = vec![0u8; 24];
        malformed[0..4].copy_from_slice(b"CONT");
        malformed[4..6].copy_from_slice(&2u16.to_le_bytes());
        malformed[6..10].copy_from_slice(&10u32.to_le_bytes());

        assert!(KfxContainer::deserialize(&malformed).is_err());

        let tmp =
            std::env::temp_dir().join(format!("kt-kfx-malformed-{}.kfx", uuid::Uuid::new_v4()));
        std::fs::write(&tmp, &malformed).unwrap();
        let res = KfxContainer::inspect_file(&tmp);
        let _ = std::fs::remove_file(&tmp);
        assert!(res.is_err());
    }

    #[test]
    fn encoded_ion_payload_is_byte_identical_and_inspects_cleanly() {
        let mut symtab = SymbolTable::new();
        let res_sid = symtab.intern("e0");
        let raw_sid = symtab.intern("resource/rsrc0");
        let cover_bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46];

        let meta_ion = IonValue::Struct(vec![(
            491,
            IonValue::List(vec![IonValue::Struct(vec![
                (495, IonValue::String("kindle_title_metadata".into())),
                (
                    258,
                    IonValue::List(vec![
                        IonValue::Struct(vec![
                            (492, IonValue::String("title".into())),
                            (307, IonValue::String("EncodedIon Test".into())),
                        ]),
                        IonValue::Struct(vec![
                            (492, IonValue::String("author".into())),
                            (307, IonValue::String("Author One".into())),
                        ]),
                        IonValue::Struct(vec![
                            (492, IonValue::String("cover_image".into())),
                            (307, IonValue::String("e0".into())),
                        ]),
                    ]),
                ),
            ])]),
        )]);
        let res_ion = IonValue::Struct(vec![
            (161, IonValue::Symbol(285)),
            (165, IonValue::String("resource/rsrc0".into())),
            (422, IonValue::dec_int(800)),
            (423, IonValue::dec_int(1200)),
            (175, IonValue::Symbol(res_sid)),
        ]);

        let mut enc = IonEncoder::new();
        let meta_encoded = enc.encode_doc(&meta_ion);
        let res_encoded = enc.encode_doc(&res_ion);

        let mut container_ast = KfxContainer {
            container_id: make_container_id("encoded-ion-seed"),
            creator_app: "Kindle Thing".into(),
            creator_version: "0.2.0".into(),
            symtab: symtab.clone(),
            format_capabilities: IonValue::List(Vec::new()),
            entities: vec![
                KfxEntity {
                    ftype: 490,
                    fid: None,
                    payload: EntityPayload::Ion(meta_ion),
                },
                KfxEntity {
                    ftype: 164,
                    fid: Some(res_sid),
                    payload: EntityPayload::Ion(res_ion),
                },
                KfxEntity {
                    ftype: SID_RAW_MEDIA,
                    fid: Some(raw_sid),
                    payload: EntityPayload::Raw(cover_bytes.clone()),
                },
            ],
        };
        let mut container_pre = KfxContainer {
            container_id: make_container_id("encoded-ion-seed"),
            creator_app: "Kindle Thing".into(),
            creator_version: "0.2.0".into(),
            symtab,
            format_capabilities: IonValue::List(Vec::new()),
            entities: vec![
                KfxEntity {
                    ftype: 490,
                    fid: None,
                    payload: EntityPayload::EncodedIon(meta_encoded),
                },
                KfxEntity {
                    ftype: 164,
                    fid: Some(res_sid),
                    payload: EntityPayload::EncodedIon(res_encoded),
                },
                KfxEntity {
                    ftype: SID_RAW_MEDIA,
                    fid: Some(raw_sid),
                    payload: EntityPayload::Raw(cover_bytes.clone()),
                },
            ],
        };

        let mut bytes_ast = Cursor::new(Vec::new());
        let (len_ast, sha_ast) = container_ast.write_to_writer(&mut bytes_ast).unwrap();
        let mut bytes_pre = Cursor::new(Vec::new());
        let (len_pre, sha_pre) = container_pre.write_to_writer(&mut bytes_pre).unwrap();

        assert_eq!(len_ast, len_pre);
        assert_eq!(sha_ast, sha_pre);
        assert_eq!(bytes_ast.get_ref(), bytes_pre.get_ref());

        // Inspect written file (exercises zero-alloc index scan + IonSymtabView cover lookup + stack einfo)
        let tmp =
            std::env::temp_dir().join(format!("kt-kfx-encoded-ion-{}.kfx", uuid::Uuid::new_v4()));
        std::fs::write(&tmp, bytes_pre.get_ref()).unwrap();
        let (meta, cover) = KfxContainer::inspect_file(&tmp).unwrap();
        let _ = std::fs::remove_file(&tmp);

        assert_eq!(meta.title, "EncodedIon Test");
        assert_eq!(meta.authors, vec!["Author One"]);
        assert_eq!(meta.cover_resource.as_deref(), Some("e0"));
        assert_eq!(cover, Some(("jpg", cover_bytes)));
    }

    #[test]
    fn fragment_order_and_make_container_id_match_reference() {
        const EXPECTED_ORDER: &[u32] = &[
            585, 490, 258, 538, 389, 390, 260, 259, 145, 756, 692, 263, 157, 391, 266, 394, 264,
            265, 550, 609, 611, 597, 395, 262, 164, 418, 417, 419,
        ];
        for (idx, &ftype) in EXPECTED_ORDER.iter().enumerate() {
            assert_eq!(fragment_order(ftype), idx);
        }
        assert_eq!(fragment_order(9999), EXPECTED_ORDER.len());

        // Verify make_container_id matches legacy sha256_hex + hex::decode formula identically
        const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        for seed in ["", "comic:abc", "pdf:12345", "epub:hello-world"] {
            let legacy_raw = hex::decode(sha256_hex(seed.as_bytes())).unwrap();
            let mut expected = String::from("CR!");
            for i in 0..29 {
                let b = legacy_raw[i % legacy_raw.len()];
                expected.push(ALPHABET[(b as usize) % ALPHABET.len()] as char);
            }
            assert_eq!(make_container_id(seed), expected);
        }
    }

    #[test]
    fn multi_spool_cache_matches_memory_byte_for_byte() {
        let dir = std::env::temp_dir().join(format!("kt-kfx-multisp-{}.dir", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        // Create 5 distinct spool files to exercise cache hits, sequential offset skipping, and eviction (>4)
        let mut blobs_mem = Vec::new();
        let mut blobs_spool = Vec::new();
        for f_idx in 0..5usize {
            let path = dir.join(format!("spool_{f_idx}.bin"));
            let chunk_a = vec![(f_idx as u8).wrapping_mul(31).wrapping_add(1); 1024];
            let chunk_b = vec![(f_idx as u8).wrapping_mul(31).wrapping_add(2); 2048];
            let mut file_bytes = Vec::new();
            file_bytes.extend_from_slice(&chunk_a);
            file_bytes.extend_from_slice(&chunk_b);
            fs::write(&path, &file_bytes).unwrap();

            blobs_mem.push(MediaBlob::Memory(chunk_a));
            blobs_mem.push(MediaBlob::Memory(chunk_b));
            blobs_spool.push(MediaBlob::Spool {
                path: path.clone(),
                offset: 0,
                len: 1024,
            });
            blobs_spool.push(MediaBlob::Spool {
                path,
                offset: 1024,
                len: 2048,
            });
        }

        let build = |blobs: Vec<MediaBlob>| -> KfxContainer {
            let mut symtab = SymbolTable::new();
            let entities = blobs
                .into_iter()
                .enumerate()
                .map(|(i, blob)| {
                    let fid = symtab.intern(&format!("resource/rsrc{i}"));
                    KfxEntity {
                        ftype: SID_RAW_MEDIA,
                        fid: Some(fid),
                        payload: EntityPayload::RawBlob(blob),
                    }
                })
                .collect();
            KfxContainer {
                container_id: make_container_id("multisp"),
                creator_app: "Kindle Thing".into(),
                creator_version: "0.2.0".into(),
                symtab,
                format_capabilities: IonValue::List(Vec::new()),
                entities,
            }
        };

        let mut mem_buf = Cursor::new(Vec::new());
        let mut spool_buf = Cursor::new(Vec::new());
        let (mlen, msha) = build(blobs_mem).write_to_writer(&mut mem_buf).unwrap();
        let (slen, ssha) = build(blobs_spool).write_to_writer(&mut spool_buf).unwrap();

        let _ = fs::remove_dir_all(&dir);
        assert_eq!(mlen, slen);
        assert_eq!(msha, ssha);
        assert_eq!(mem_buf.get_ref(), spool_buf.get_ref());
    }
}
