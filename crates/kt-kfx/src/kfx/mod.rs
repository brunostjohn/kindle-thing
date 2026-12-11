mod cbz_export;
mod deserialize;
mod inspect;
mod metadata;
mod patch_cover;
mod patch_cover_helpers;
mod patch_meta;
mod progress;
mod simple_comic;
#[cfg(test)]
mod tests;
mod validate;
mod writer;

pub use cbz_export::{ExtractedKfxComic, extract_kfx_comic_to_cbz};
pub use metadata::build_kindle_thing_metadata_category;
pub use patch_cover::{PatchedKfxCover, patch_kfx_cover};
pub use patch_meta::{KfxMetadataPatch, PatchedKfxResult, patch_kfx_metadata};
pub use progress::{
    KfxPidRow, KfxPositionMap, RemappedYjf, encode_yjf_token, parse_yjf_token, remap_yjf_bytes,
};
pub use simple_comic::write_comic_with_progress;
pub use validate::validate_comic;

use kt_ion::{IonValue, SymbolTable};
use kt_media::images::MediaBlob;
use sha2::{Digest as _, Sha256};

// Well-known YJ symbol IDs
pub(super) const SID_EMPTY_ID: u32 = 348;
pub(super) const SID_CONTAINER_ID: u32 = 409;
pub(super) const SID_COMPR_TYPE: u32 = 410;
pub(super) const SID_DRM_SCHEME: u32 = 411;
pub(super) const SID_CHUNK_SIZE: u32 = 412;
pub(super) const SID_INDEX_OFFSET: u32 = 413;
pub(super) const SID_INDEX_LEN: u32 = 414;
pub(super) const SID_DOC_SYM_OFFSET: u32 = 415;
pub(super) const SID_DOC_SYM_LEN: u32 = 416;
pub(super) const SID_RAW_MEDIA: u32 = 417;
pub(super) const SID_RAW_FONT: u32 = 418;
pub(super) const SID_ENTITY_MAP: u32 = 419;
pub(super) const SID_FORMAT_CAPS: u32 = 593;
pub(super) const SID_FORMAT_CAPS_OFFSET: u32 = 594;
pub(super) const SID_FORMAT_CAPS_LEN: u32 = 595;

pub(super) const MAX_INSPECT_HEADER_BYTES: usize = 64 * 1024 * 1024;
pub(super) const MAX_INSPECT_ENTITY_BYTES: usize = 64 * 1024 * 1024;
pub(super) const MAX_INSPECT_POS_BYTES: u64 = 512 * 1024;

/// Hard maximum size of a single `.kfx` file on Amazon Kindle firmware (`2 GiB - 1` bytes).
/// Kindle userspace (`scanner`, `libKindleEinkYJExtractorShared.so`, `libYJSDK-shared.so`,
/// `KPPMainAppV2`) ships as 32-bit `armhf` with 32-bit `off_t` (`stat`/`fstat`/`fseek`/`lseek`),
/// so any `.kfx` file `>= 2,147,483,648` bytes fails with `EOVERFLOW` and cannot be indexed or opened.
pub const KINDLE_KFX_HARD_MAX_BYTES: u64 = i32::MAX as u64;

/// Conservative single-volume KFX threshold (`1.90 GiB`, ~155 MiB below Kindle's 2 GiB hard limit)
/// above which huge comics are automatically split into multiple Kindle-safe `.kfx` volumes.
pub const KINDLE_KFX_SAFE_TARGET_BYTES: u64 = 1_900 * 1024 * 1024;

/// Per-part byte budget (`1.85 GiB`) when auto-splitting an oversized comic into multiple volumes.
pub const KINDLE_KFX_SPLIT_BUDGET_BYTES: u64 = 1_850 * 1024 * 1024;

#[inline]
pub(super) fn is_root_entity_fid(fid_sid: u32, ftype: u32) -> bool {
    fid_sid == SID_EMPTY_ID || fid_sid == ftype
}

/// Detect image extension from raw media magic bytes first, falling back to `$161` format symbol.
pub(super) fn detect_image_ext(raw: &[u8], fallback_format_sid: Option<u32>) -> &'static str {
    if let Some(ext) = kt_core::image_sniff::sniff_image_ext_strict(raw) {
        return ext;
    }
    match fallback_format_sid {
        Some(284) => "png",
        Some(286) => "gif",
        _ => "jpg",
    }
}

/// Returns `true` for 32-character alphanumeric personal document IDs (`PDOC`) emitted by Amazon
/// Kindle Create / Send-to-Kindle / Kindle Thing (e.g. `X29CAADMF8H0CZO0NF1PI9QERM58XQIL`).
pub fn is_valid_pdoc_id(raw: &str) -> bool {
    let s = raw.trim();
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Resolve an optional user/source identifier into `(effective_asin, cde_content_type)`.
/// - Valid 10-char Amazon ASIN -> `(asin, ebok_cde)` (e.g. `"EBOK"` or `"MAGZ"`)
/// - Valid 32-char alphanumeric PDOC ID (preserved when reconverting a pulled Kindle KFX) -> `(id, pdoc_cde)`
/// - Otherwise -> `(synthetic_id, pdoc_cde)`
pub fn resolve_asin_and_cde(
    raw_asin: Option<&str>,
    synthetic_id: String,
    ebok_cde: &'static str,
    pdoc_cde: &'static str,
) -> (String, &'static str) {
    if let Some(real) = raw_asin.and_then(kt_metadata::normalize_asin) {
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
    EncodedIon(Vec<u8>),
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

pub fn make_container_id(seed: &str) -> String {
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

pub(super) fn escape_ion_text(s: &str) -> String {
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

pub fn fragment_order(ftype: u32) -> usize {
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
