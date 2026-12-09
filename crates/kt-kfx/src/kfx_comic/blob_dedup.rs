//! Size-bucketed lazy SHA-256 deduplication for `$417` raw media blobs (interior pages, HDV
//! 512×512 tiles, SD fallbacks, and `$214` thumbnails).
//!
//! Blobs with a unique `(format_sid, byte_len)` NEVER touch disk or SHA-256 — eliminating ~1 GB
//! of redundant spool reads on large comics while preserving exact byte-identical deduplication
//! whenever repeated blank/gutter tiles or duplicate pages collide on size.

use super::{ComicBuildCtx, SID_RAW_MEDIA};
use crate::kfx::{EntityPayload, KfxEntity};
use kt_ion::IonValue;
use kt_media::images::MediaBlob;
use rustc_hash::FxHashMap;
use std::sync::Arc;

enum DedupBucket {
    Single {
        entity_idx: usize,
        loc: Arc<str>,
        sid: u32,
        hash: Option<[u8; 32]>,
    },
    Multi(Vec<([u8; 32], Arc<str>, u32)>),
}

pub(super) struct BlobDedupState {
    by_size: FxHashMap<(u32, u64), DedupBucket>,
    cached_file: Option<(std::path::PathBuf, std::fs::File)>,
    hash_scratch: Vec<u8>,
}

impl BlobDedupState {
    pub(super) fn new() -> Self {
        Self {
            by_size: FxHashMap::default(),
            cached_file: None,
            hash_scratch: vec![0u8; 64 * 1024],
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn dedup_or_emit_raw_blob(
    ctx: &mut ComicBuildCtx,
    dedup: &mut BlobDedupState,
    format_sid: u32,
    blob: MediaBlob,
    allow_dedup: bool,
    make_loc: impl FnOnce() -> String,
    preinterned_sid: Option<u32>,
) -> (String, u32) {
    let size_key = (format_sid, blob.len());
    if allow_dedup && let Some(bucket) = dedup.by_size.get_mut(&size_key) {
        let new_hash = blob
            .sha256_with_cache(&mut dedup.cached_file, &mut dedup.hash_scratch)
            .ok();
        if let Some(h_new) = new_hash {
            match bucket {
                DedupBucket::Single {
                    entity_idx,
                    loc,
                    sid,
                    hash,
                } => {
                    let h_old = if let Some(h) = *hash {
                        Some(h)
                    } else if let Some(EntityPayload::RawBlob(prev_blob)) =
                        ctx.entities.get(*entity_idx).map(|e| &e.payload)
                    {
                        let h = prev_blob
                            .sha256_with_cache(&mut dedup.cached_file, &mut dedup.hash_scratch)
                            .ok();
                        *hash = h;
                        h
                    } else {
                        None
                    };
                    if h_old == Some(h_new) {
                        return (loc.to_string(), *sid);
                    }
                    let new_loc = make_loc();
                    let new_sid = preinterned_sid.unwrap_or_else(|| ctx.symtab.intern(&new_loc));
                    let new_arc: Arc<str> = Arc::from(new_loc.as_str());
                    let old_loc = Arc::clone(loc);
                    let old_sid = *sid;
                    let mut entries = Vec::with_capacity(2);
                    if let Some(ho) = h_old {
                        entries.push((ho, old_loc, old_sid));
                    }
                    entries.push((h_new, new_arc, new_sid));
                    *bucket = DedupBucket::Multi(entries);
                    ctx.entities.push(KfxEntity {
                        ftype: SID_RAW_MEDIA,
                        fid: Some(new_sid),
                        payload: EntityPayload::RawBlob(blob),
                    });
                    ctx.contains.push(IonValue::Symbol(new_sid));
                    return (new_loc, new_sid);
                }
                DedupBucket::Multi(entries) => {
                    if let Some((_, existing_loc, existing_sid)) =
                        entries.iter().find(|(h, _, _)| *h == h_new)
                    {
                        return (existing_loc.to_string(), *existing_sid);
                    }
                    let new_loc = make_loc();
                    let new_sid = preinterned_sid.unwrap_or_else(|| ctx.symtab.intern(&new_loc));
                    entries.push((h_new, Arc::from(new_loc.as_str()), new_sid));
                    ctx.entities.push(KfxEntity {
                        ftype: SID_RAW_MEDIA,
                        fid: Some(new_sid),
                        payload: EntityPayload::RawBlob(blob),
                    });
                    ctx.contains.push(IonValue::Symbol(new_sid));
                    return (new_loc, new_sid);
                }
            }
        }
    }

    let loc = make_loc();
    let sid = preinterned_sid.unwrap_or_else(|| ctx.symtab.intern(&loc));
    let entity_idx = ctx.entities.len();
    ctx.entities.push(KfxEntity {
        ftype: SID_RAW_MEDIA,
        fid: Some(sid),
        payload: EntityPayload::RawBlob(blob),
    });
    ctx.contains.push(IonValue::Symbol(sid));
    if allow_dedup {
        dedup.by_size.insert(
            size_key,
            DedupBucket::Single {
                entity_idx,
                loc: Arc::from(loc.as_str()),
                sid,
                hash: None,
            },
        );
    }
    (loc, sid)
}
