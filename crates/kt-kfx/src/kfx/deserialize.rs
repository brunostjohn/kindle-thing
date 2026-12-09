use super::{
    EntityPayload, KfxBookMetadata, KfxContainer, KfxEntity, SID_COMPR_TYPE, SID_CONTAINER_ID,
    SID_DOC_SYM_LEN, SID_DOC_SYM_OFFSET, SID_DRM_SCHEME, SID_FORMAT_CAPS_LEN,
    SID_FORMAT_CAPS_OFFSET, SID_INDEX_LEN, SID_INDEX_OFFSET, SID_RAW_FONT, SID_RAW_MEDIA,
    detect_image_ext, is_root_entity_fid,
    metadata::{
        apply_content_features_to_metadata, apply_document_data_to_metadata,
        extract_max_pid_from_location_map, extract_max_pid_from_offsets, parse_metadata_ion,
    },
};
use anyhow::{Context, Result, bail};
use kt_ion::{IonValue, SymbolTable, decode_single};
use kt_media::images::MediaBlob;
use sha1::{Digest as _, Sha1};

impl KfxContainer {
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
