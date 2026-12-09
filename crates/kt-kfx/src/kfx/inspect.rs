use super::{
    CoverData, KfxBookMetadata, KfxContainer, KfxInspectResult, MAX_INSPECT_ENTITY_BYTES,
    MAX_INSPECT_HEADER_BYTES, MAX_INSPECT_POS_BYTES, SID_COMPR_TYPE, SID_DOC_SYM_LEN,
    SID_DOC_SYM_OFFSET, SID_DRM_SCHEME, SID_INDEX_LEN, SID_INDEX_OFFSET, SID_RAW_MEDIA,
    detect_image_ext, is_root_entity_fid,
    metadata::{
        apply_content_features_to_metadata, apply_document_data_to_metadata,
        extract_max_pid_from_location_map, extract_max_pid_from_offsets, parse_metadata_ion,
    },
};
use anyhow::{Context, Result, bail};
use kt_ion::{IonSymtabView, IonValue, decode_single};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

impl KfxContainer {
    /// Lightweight O(1)-RAM reader for a single root Ion entity (e.g. `$145` content for preview)
    /// without loading `$417` raw media payloads into RAM.
    pub fn read_root_entity_ion_file(
        path: &Path,
        target_ftype: u32,
        max_entity_bytes: usize,
    ) -> Result<Option<IonValue>> {
        let mut file = File::open(path)
            .with_context(|| format!("Couldn't open KFX file {}", path.display()))?;
        let file_len = file.metadata()?.len();
        if file_len < 18 {
            return Ok(None);
        }
        let mut fixed = [0u8; 18];
        file.read_exact(&mut fixed)?;
        if &fixed[0..4] != b"CONT" {
            return Ok(None);
        }
        let header_len = u32::from_le_bytes([fixed[6], fixed[7], fixed[8], fixed[9]]) as u64;
        if header_len < 18
            || header_len > file_len
            || header_len as usize > MAX_INSPECT_HEADER_BYTES
        {
            return Ok(None);
        }
        let ci_offset = u32::from_le_bytes([fixed[10], fixed[11], fixed[12], fixed[13]]) as u64;
        let ci_len = u32::from_le_bytes([fixed[14], fixed[15], fixed[16], fixed[17]]) as usize;
        if ci_offset.saturating_add(ci_len as u64) > header_len {
            return Ok(None);
        }
        file.seek(SeekFrom::Start(ci_offset))?;
        let mut ci_bytes = vec![0u8; ci_len];
        file.read_exact(&mut ci_bytes)?;
        let ci = decode_single(&ci_bytes)?;
        let idx_off = ci
            .field(SID_INDEX_OFFSET)
            .and_then(IonValue::as_i64)
            .unwrap_or(0) as u64;
        let idx_len = ci
            .field(SID_INDEX_LEN)
            .and_then(IonValue::as_i64)
            .unwrap_or(0) as usize;
        if idx_len == 0
            || !idx_len.is_multiple_of(24)
            || idx_off.saturating_add(idx_len as u64) > header_len
        {
            return Ok(None);
        }
        file.seek(SeekFrom::Start(idx_off))?;
        let mut idx_bytes = vec![0u8; idx_len];
        file.read_exact(&mut idx_bytes)?;
        for chunk in idx_bytes.as_chunks::<24>().0 {
            let fid = u32::from_le_bytes(chunk[0..4].try_into().unwrap());
            let ftype = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
            if ftype != target_ftype || !is_root_entity_fid(fid, target_ftype) {
                continue;
            }
            let rel_off = u64::from_le_bytes(chunk[8..16].try_into().unwrap());
            let len = u64::from_le_bytes(chunk[16..24].try_into().unwrap());
            let Some(start) = header_len.checked_add(rel_off) else {
                continue;
            };
            if len < 10 || len as usize > max_entity_bytes || start.saturating_add(len) > file_len {
                continue;
            }
            file.seek(SeekFrom::Start(start))?;
            let mut raw = vec![0u8; len as usize];
            file.read_exact(&mut raw)?;
            if &raw[0..4] != b"ENTY" {
                continue;
            }
            let e_hlen = u32::from_le_bytes(raw[6..10].try_into().unwrap()) as usize;
            if e_hlen < 10 || e_hlen > raw.len() {
                continue;
            }
            if e_hlen > 10
                && let Ok(einfo) = decode_single(&raw[10..e_hlen])
                && (einfo
                    .field(SID_DRM_SCHEME)
                    .and_then(IonValue::as_i64)
                    .unwrap_or(0)
                    != 0
                    || einfo
                        .field(SID_COMPR_TYPE)
                        .and_then(IonValue::as_i64)
                        .unwrap_or(0)
                        != 0)
            {
                continue;
            }
            return Ok(decode_single(&raw[e_hlen..]).ok());
        }
        Ok(None)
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
}
