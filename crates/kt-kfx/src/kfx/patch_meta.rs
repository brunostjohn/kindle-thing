use super::{
    KfxBookMetadata, SID_COMPR_TYPE, SID_DRM_SCHEME, SID_INDEX_LEN, SID_INDEX_OFFSET,
    is_root_entity_fid, is_valid_pdoc_id,
    metadata::{
        apply_content_features_to_metadata, apply_document_data_to_metadata,
        build_kindle_thing_metadata_category, parse_metadata_ion,
    },
};
use anyhow::{Context, Result, bail};
use kt_ion::{IonEncoder, IonValue, decode_single};
use serde::{Deserialize, Serialize};
use sha1::{Digest as _, Sha1};
use uuid::Uuid;

/// Metadata updates to apply in-place to a DRM-free `.kfx` container's `$490` entity without
/// re-encoding any images, storylines, fonts, or pages.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct KfxMetadataPatch {
    pub title: Option<String>,
    pub author: Option<String>,
    pub series: Option<String>,
    pub series_index: Option<String>,
    pub series_title_format: Option<kt_core::settings::SeriesTitleFormat>,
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

pub(super) fn splice_trailer_sha1(trailer: &mut [u8], payload_sha1: &str) {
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
            .unwrap_or(kt_core::settings::SeriesTitleFormat::SortOnly);
        let (t, tp) = kt_metadata::resolve_series_kfx_metadata(
            &effective_base_title,
            "",
            &effective_series,
            &effective_series_index,
            fmt,
        );
        let sort = tp.or_else(|| {
            let s = kt_metadata::compute_sort_title(&t);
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
        let s = kt_metadata::compute_author_sort(&joined);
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
        if let Some(real) = kt_metadata::normalize_asin(trimmed) {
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
