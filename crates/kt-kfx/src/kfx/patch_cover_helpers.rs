use super::{
    KfxBookMetadata, SID_CHUNK_SIZE, SID_COMPR_TYPE, SID_CONTAINER_ID, SID_DOC_SYM_LEN,
    SID_DOC_SYM_OFFSET, SID_DRM_SCHEME, SID_ENTITY_MAP, SID_FORMAT_CAPS_LEN,
    SID_FORMAT_CAPS_OFFSET, SID_INDEX_LEN, SID_INDEX_OFFSET, SID_RAW_MEDIA, is_root_entity_fid,
    metadata::{
        apply_content_features_to_metadata, apply_document_data_to_metadata, parse_metadata_ion,
    },
    patch_cover::PatchedKfxCover,
    patch_meta::splice_trailer_sha1,
};
use anyhow::{Context, Result};
use kt_ion::{IonEncoder, IonValue, SymbolTable, decode_single};
use sha1::{Digest as _, Sha1};

pub(super) struct RawEntitySlice<'a> {
    pub(super) fid_sid: u32,
    pub(super) ftype: u32,
    pub(super) e_hlen: usize,
    pub(super) raw: &'a [u8],
}

pub(super) struct CoverPatchContext<'a> {
    pub(super) version: u16,
    pub(super) ci: &'a IonValue,
    pub(super) md: &'a IonValue,
    pub(super) doc_data_ion: Option<&'a IonValue>,
    pub(super) features_ion: Option<&'a IonValue>,
    pub(super) parsed_entities: &'a [RawEntitySlice<'a>],
    pub(super) enty_prefix: &'a [u8],
    pub(super) format_caps_raw: Vec<u8>,
    pub(super) orig_trailer_bytes: Vec<u8>,
    pub(super) cover_w: u32,
    pub(super) cover_h: u32,
    pub(super) jpeg_bytes: Vec<u8>,
}

pub(super) fn build_cover_resource_ion(
    res_sid: u32,
    loc: &str,
    cover_w: u32,
    cover_h: u32,
) -> IonValue {
    IonValue::Struct(vec![
        (161, IonValue::Symbol(285)), // format: jpg
        (162, IonValue::String("image/jpg".into())),
        (165, IonValue::String(loc.to_owned())),
        (422, IonValue::Int(i128::from(cover_w))),
        (423, IonValue::Int(i128::from(cover_h))),
        (175, IonValue::Symbol(res_sid)),
    ])
}

pub(super) fn patch_cover_case_b(
    ctx: CoverPatchContext<'_>,
    symtab: &mut SymbolTable,
    enc: &mut IonEncoder,
    mut new_index: Vec<u8>,
    mut new_payload: Vec<u8>,
) -> Result<PatchedKfxCover> {
    let CoverPatchContext {
        version,
        ci,
        md,
        doc_data_ion,
        features_ion,
        parsed_entities,
        enty_prefix,
        format_caps_raw,
        orig_trailer_bytes,
        cover_w,
        cover_h,
        jpeg_bytes,
    } = ctx;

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

    let (updated_md_ion, mut patched_meta) = set_cover_image_in_metadata_ion(md, &new_res_name);
    if let Some(dd) = doc_data_ion {
        apply_document_data_to_metadata(dd, &mut patched_meta);
    }
    if let Some(cf) = features_ion {
        apply_content_features_to_metadata(cf, &mut patched_meta);
    }
    let updated_md_body = enc.encode_doc(&updated_md_ion);
    let new_res_body = enc.encode_doc(&build_cover_resource_ion(
        new_res_sid,
        &new_raw_name,
        cover_w,
        cover_h,
    ));

    for ent in parsed_entities {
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
    new_payload.extend_from_slice(enty_prefix);
    new_payload.extend_from_slice(&new_res_body);
    let res_ent_len = (enty_prefix.len() + new_res_body.len()) as u64;
    new_index.extend_from_slice(&new_res_sid.to_le_bytes());
    new_index.extend_from_slice(&164u32.to_le_bytes());
    new_index.extend_from_slice(&res_rel_off.to_le_bytes());
    new_index.extend_from_slice(&res_ent_len.to_le_bytes());

    // Append new `$417` raw JPEG blob entity
    let raw_rel_off = new_payload.len() as u64;
    new_payload.extend_from_slice(enty_prefix);
    new_payload.extend_from_slice(&jpeg_bytes);
    let raw_ent_len = (enty_prefix.len() + jpeg_bytes.len()) as u64;
    new_index.extend_from_slice(&new_raw_sid.to_le_bytes());
    new_index.extend_from_slice(&SID_RAW_MEDIA.to_le_bytes());
    new_index.extend_from_slice(&raw_rel_off.to_le_bytes());
    new_index.extend_from_slice(&raw_ent_len.to_le_bytes());

    // Rebuild CONT header cleanly with updated symbol table, entity index, container_info, and SHA-1
    let new_doc_sym_bytes = symtab.encode_ion_doc(enc);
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

pub(super) fn collect_all_non_zoom_resource_sids(val: &IonValue, out: &mut Vec<u32>) {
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
