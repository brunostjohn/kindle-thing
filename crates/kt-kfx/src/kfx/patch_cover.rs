use super::{
    KfxBookMetadata, SID_COMPR_TYPE, SID_DOC_SYM_LEN, SID_DOC_SYM_OFFSET, SID_DRM_SCHEME,
    SID_FORMAT_CAPS_LEN, SID_FORMAT_CAPS_OFFSET, SID_INDEX_LEN, SID_INDEX_OFFSET, SID_RAW_MEDIA,
    is_root_entity_fid,
    metadata::{
        apply_content_features_to_metadata, apply_document_data_to_metadata, parse_metadata_ion,
    },
    patch_cover_helpers::{
        CoverPatchContext, RawEntitySlice, build_cover_resource_ion,
        collect_all_non_zoom_resource_sids, patch_cover_case_b,
    },
    patch_meta::splice_trailer_sha1,
};
use anyhow::{Context, Result, bail};
use kt_ion::{IonEncoder, IonValue, SymbolTable, decode_single};
use sha1::{Digest as _, Sha1};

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
        kt_media::covers::normalize_cover_bytes_to_jpeg_with_dims(new_cover_bytes)?;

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

    let mut new_index = Vec::with_capacity(index_len + 48);
    let mut updated_meta = existing_meta;

    if let Some((cover_res_sid, cover_raw_sid, cover_loc)) = case_a_targets {
        // Case A: write entities directly after the reserved header into a single `out` buffer
        // (eliminates `new_payload` triple-buffering + 1.8 GB memcpy on large KFX files!).
        let mut out = Vec::with_capacity(
            kfx_bytes
                .len()
                .saturating_add(jpeg_bytes.len())
                .saturating_add(1024),
        );
        out.extend_from_slice(&kfx_bytes[..header_len]);
        let updated_res_body = enc.encode_doc(&build_cover_resource_ion(
            cover_res_sid,
            &cover_loc,
            cover_w,
            cover_h,
        ));
        for ent in &parsed_entities {
            let new_rel_off = (out.len() - header_len) as u64;
            if ent.ftype == 164 && ent.fid_sid == cover_res_sid {
                out.extend_from_slice(&ent.raw[..ent.e_hlen]);
                out.extend_from_slice(&updated_res_body);
                let new_len = (ent.e_hlen + updated_res_body.len()) as u64;
                new_index.extend_from_slice(&ent.fid_sid.to_le_bytes());
                new_index.extend_from_slice(&ent.ftype.to_le_bytes());
                new_index.extend_from_slice(&new_rel_off.to_le_bytes());
                new_index.extend_from_slice(&new_len.to_le_bytes());
            } else if ent.ftype == SID_RAW_MEDIA && ent.fid_sid == cover_raw_sid {
                out.extend_from_slice(&ent.raw[..ent.e_hlen]);
                out.extend_from_slice(&jpeg_bytes);
                let new_len = (ent.e_hlen + jpeg_bytes.len()) as u64;
                new_index.extend_from_slice(&ent.fid_sid.to_le_bytes());
                new_index.extend_from_slice(&ent.ftype.to_le_bytes());
                new_index.extend_from_slice(&new_rel_off.to_le_bytes());
                new_index.extend_from_slice(&new_len.to_le_bytes());
            } else {
                out.extend_from_slice(ent.raw);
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
            hasher.update(&out[header_len..]);
            hex::encode(hasher.finalize())
        };
        out[index_offset..index_offset + index_len].copy_from_slice(&new_index);
        let trailer_start = ci_offset + ci_len;
        if trailer_start < header_len {
            splice_trailer_sha1(&mut out[trailer_start..header_len], &payload_sha1);
        }
        return Ok(PatchedKfxCover {
            bytes: out,
            meta: updated_meta,
            normalized_cover_jpeg: jpeg_bytes,
        });
    }

    let new_payload = Vec::with_capacity(
        kfx_bytes
            .len()
            .saturating_sub(header_len)
            .saturating_add(jpeg_bytes.len())
            .saturating_add(1024),
    );

    patch_cover_case_b(
        CoverPatchContext {
            version,
            ci: &ci,
            md: &md,
            doc_data_ion: doc_data_ion.as_ref(),
            features_ion: features_ion.as_ref(),
            parsed_entities: &parsed_entities,
            enty_prefix: &enty_prefix,
            format_caps_raw,
            orig_trailer_bytes,
            cover_w,
            cover_h,
            jpeg_bytes,
        },
        &mut symtab,
        &mut enc,
        new_index,
        new_payload,
    )
}
