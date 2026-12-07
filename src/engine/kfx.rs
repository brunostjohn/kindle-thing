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
use sha1::Sha1;
use sha2::{Digest as _, Sha256};
#[cfg(test)]
use std::time::{Duration, Instant};
use std::{
    fs::{self, File},
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
#[cfg(test)]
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
#[cfg(test)]
const SID_ENTITY_MAP: u32 = 419;
const SID_FORMAT_CAPS: u32 = 593;
const SID_FORMAT_CAPS_OFFSET: u32 = 594;
const SID_FORMAT_CAPS_LEN: u32 = 595;

const MAX_INSPECT_HEADER_BYTES: usize = 64 * 1024 * 1024;
const MAX_INSPECT_ENTITY_BYTES: usize = 64 * 1024 * 1024;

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

#[derive(Clone, Debug, Default)]
pub struct KfxBookMetadata {
    pub title: String,
    pub authors: Vec<String>,
    pub asin: String,
    #[cfg_attr(not(test), allow(dead_code))]
    pub cde_content_type: String,
    pub cover_resource: Option<String>,
    pub title_pronunciation: Option<String>,
    pub author_pronunciation: Option<String>,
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
    /// `$490` metadata entity, and optional cover image entity without loading the full book into RAM.
    pub fn inspect_file(path: &Path) -> Result<(KfxBookMetadata, Option<CoverData>)> {
        let mut file = File::open(path)
            .with_context(|| format!("Couldn't open KFX file {}", path.display()))?;
        let file_len = file.metadata()?.len();
        if file_len < 18 {
            bail!("KFX file is too short ({file_len} bytes)");
        }
        let mut fixed = [0u8; 18];
        file.read_exact(&mut fixed)?;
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
        header[..18].copy_from_slice(&fixed);
        if header_len > 18 {
            file.read_exact(&mut header[18..])?;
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
            bail!("DRM-protected KFX books are not supported");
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
        // and capture the $490 root metadata entry location in the same pass.
        let index_chunks = header[index_offset..index_offset + index_len]
            .as_chunks::<24>()
            .0;
        let mut meta_entry: Option<(u64, u64)> = None;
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
            if meta_entry.is_none() && ftype == 490 && fid_sid == SID_EMPTY_ID {
                meta_entry = Some((start, len));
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

        let read_entity_body = |file: &mut File, start: u64, len: u64| -> Result<Vec<u8>> {
            let len_usize = usize::try_from(len).context("KFX entity length overflow")?;
            if len_usize > MAX_INSPECT_ENTITY_BYTES {
                bail!("KFX metadata/cover entity is too large ({len_usize} bytes)");
            }
            if len_usize < 10 {
                bail!("Invalid KFX entity header length");
            }
            file.seek(SeekFrom::Start(start))?;
            let mut prefix = [0u8; 10];
            file.read_exact(&mut prefix)?;
            if &prefix[0..4] != b"ENTY" {
                bail!("Invalid KFX entity header signature");
            }
            let e_hlen = u32::from_le_bytes(prefix[6..10].try_into().unwrap()) as usize;
            if e_hlen < 10 || e_hlen > len_usize {
                bail!("Invalid KFX entity header length");
            }
            if e_hlen > 10 {
                let einfo_len = e_hlen - 10;
                let einfo = if einfo_len <= 64 {
                    let mut stack_buf = [0u8; 64];
                    let slice = &mut stack_buf[..einfo_len];
                    file.read_exact(slice)?;
                    decode_single(slice)?
                } else {
                    let mut heap_buf = vec![0u8; einfo_len];
                    file.read_exact(&mut heap_buf)?;
                    decode_single(&heap_buf)?
                };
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
            let mut body = vec![0u8; len_usize - e_hlen];
            file.read_exact(&mut body)?;
            Ok(body)
        };

        // Read only $490 book_metadata (root entity)
        let meta = if let Some((start, len)) = meta_entry {
            let body = read_entity_body(&mut file, start, len)?;
            let md = decode_single(&body).context("Failed to decode KFX $490 metadata")?;
            parse_metadata_ion(&md)
        } else {
            KfxBookMetadata::default()
        };

        // Defer doc_symbols lookup until cover_resource is present, scanning the
        // Ion symbol table slice directly without constructing a full HashMap.
        let cover = if let Some(res_name) = meta.cover_resource.as_deref()
            && doc_sym_len > 0
        {
            let symtab =
                IonSymtabView::parse(&header[doc_sym_offset..doc_sym_offset + doc_sym_len])
                    .context("Failed to decode KFX document symbol table")?;
            (|| -> Option<(&'static str, Vec<u8>)> {
                let res_sid = symtab.lookup(res_name)?;
                let (res_start, res_len) = find_entry(164, res_sid)?;
                let res_body = read_entity_body(&mut file, res_start, res_len).ok()?;
                let res = decode_single(&res_body).ok()?;
                let loc = res.field(165).and_then(IonValue::as_str)?;
                let raw_sid = symtab.lookup(loc)?;
                let (raw_start, raw_len) = find_entry(SID_RAW_MEDIA, raw_sid)?;
                let raw = read_entity_body(&mut file, raw_start, raw_len).ok()?;
                let ext = match res.field(161).and_then(IonValue::as_symbol) {
                    Some(284) => "png",
                    Some(286) => "gif",
                    _ => "jpg",
                };
                Some((ext, raw))
            })()
        } else {
            None
        };

        Ok((meta, cover))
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
        if let Some(md) = self.root_ion(490) {
            parse_metadata_ion(md)
        } else {
            KfxBookMetadata::default()
        }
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
        let ext = match res.field(161).and_then(IonValue::as_symbol) {
            Some(284) => "png",
            Some(286) => "gif",
            _ => "jpg",
        };
        Some((ext, raw.to_vec()))
    }
}

fn parse_metadata_ion(md: &IonValue) -> KfxBookMetadata {
    let mut title = String::new();
    let mut authors = Vec::new();
    let mut asin = String::new();
    let mut cde_content_type = String::new();
    let mut cover_resource = None;
    let mut title_pronunciation = None;
    let mut author_pronunciation = None;

    if let Some(cats) = md.field(491).and_then(IonValue::as_list) {
        for cat in cats {
            if cat.field(495).and_then(IonValue::as_str) == Some("kindle_title_metadata")
                && let Some(entries) = cat.field(258).and_then(IonValue::as_list)
            {
                for entry in entries {
                    let key = entry.field(492).and_then(IonValue::as_str).unwrap_or("");
                    let val = entry.field(307).and_then(IonValue::as_str).unwrap_or("");
                    match key {
                        "title" => title = val.to_owned(),
                        "author" if !val.is_empty() => authors.push(val.to_owned()),
                        "ASIN" if !val.is_empty() => asin = val.to_owned(),
                        "cde_content_type" => cde_content_type = val.to_owned(),
                        "cover_image" if !val.is_empty() => cover_resource = Some(val.to_owned()),
                        "title_pronunciation" if !val.is_empty() => {
                            title_pronunciation = Some(val.to_owned());
                        }
                        "author_pronunciation" if !val.is_empty() => {
                            author_pronunciation = Some(val.to_owned());
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    KfxBookMetadata {
        title,
        authors,
        asin,
        cde_content_type,
        cover_resource,
        title_pronunciation,
        author_pronunciation,
    }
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
