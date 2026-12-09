//! Persistent on-disk compiled GPU pipeline cache with SHA-256 envelope integrity checks.

use super::{
    enhance_shader::ENHANCE_WGSL, fft_screentone_shader::FFT_SCREENTONE_WGSL,
    kaleido_opt_shader::KALEIDO_OPT_WGSL, luma_polish_shader::LUMA_POLISH_WGSL,
    mega_shader::MEGA_WGSL, palette_shader::PALETTE_MAP_WGSL, resize_shader::RESIZE_WGSL,
    screentone_shader::SCREENTONE_WGSL, shader::RAINBOW_FFT_WGSL, upscale_shader::UPSCALE_WGSL,
};
use kt_core::fs_util::replace_file;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

const PIPELINE_CACHE_MAGIC: &[u8; 8] = b"KTGPU001";
const MAX_PIPELINE_CACHE_BYTES: usize = 64 * 1024 * 1024;

pub(super) fn shader_source_digest() -> [u8; 32] {
    let mut hasher = Sha256::new();
    for src in [
        RAINBOW_FFT_WGSL,
        ENHANCE_WGSL,
        RESIZE_WGSL,
        MEGA_WGSL,
        KALEIDO_OPT_WGSL,
        FFT_SCREENTONE_WGSL,
        LUMA_POLISH_WGSL,
        UPSCALE_WGSL,
        PALETTE_MAP_WGSL,
        SCREENTONE_WGSL,
    ] {
        hasher.update(src.as_bytes());
        hasher.update(b"\0");
    }
    hasher.finalize().into()
}

pub(super) fn pipeline_cache_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("KINDLE_THING_SHADER_CACHE_DIR")
        && !dir.is_empty()
    {
        return Some(PathBuf::from(dir));
    }
    directories::ProjectDirs::from("com", "kindlething", "KindleThing")
        .map(|dirs| dirs.cache_dir().join("shader-cache"))
}

pub(super) fn pipeline_cache_filename(cache_key: &str, shader_digest: &[u8; 32]) -> String {
    let safe_key: String = cache_key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let short_hash = hex::encode(&shader_digest[..8]);
    format!("{safe_key}_{short_hash}.bin")
}

pub(super) fn encode_pipeline_cache_envelope(shader_digest: &[u8; 32], payload: &[u8]) -> Vec<u8> {
    let payload_digest: [u8; 32] = Sha256::digest(payload).into();
    let mut out = Vec::with_capacity(8 + 32 + 32 + payload.len());
    out.extend_from_slice(PIPELINE_CACHE_MAGIC);
    out.extend_from_slice(shader_digest);
    out.extend_from_slice(&payload_digest);
    out.extend_from_slice(payload);
    out
}

pub(super) fn decode_pipeline_cache_envelope(
    raw: &[u8],
    expected_shader_digest: &[u8; 32],
) -> Option<Vec<u8>> {
    const HEADER_LEN: usize = 8 + 32 + 32;
    if raw.len() <= HEADER_LEN || raw.len() - HEADER_LEN > MAX_PIPELINE_CACHE_BYTES {
        return None;
    }
    if &raw[..8] != PIPELINE_CACHE_MAGIC {
        return None;
    }
    if &raw[8..40] != expected_shader_digest {
        return None;
    }
    let payload = &raw[HEADER_LEN..];
    let actual_digest: [u8; 32] = Sha256::digest(payload).into();
    if actual_digest.as_slice() != &raw[40..72] {
        return None;
    }
    Some(payload.to_vec())
}

pub(super) fn load_pipeline_cache_bytes(
    cache_path: &Path,
    shader_digest: &[u8; 32],
) -> Option<Vec<u8>> {
    let meta = fs::metadata(cache_path).ok()?;
    if !meta.is_file() || meta.len() > (MAX_PIPELINE_CACHE_BYTES as u64 + 72) {
        return None;
    }
    let raw = fs::read(cache_path).ok()?;
    decode_pipeline_cache_envelope(&raw, shader_digest)
}

pub(super) fn save_pipeline_cache_bytes(
    cache_dir: &Path,
    cache_key: &str,
    cache_path: &Path,
    shader_digest: &[u8; 32],
    payload: &[u8],
) {
    if payload.is_empty() || payload.len() > MAX_PIPELINE_CACHE_BYTES {
        return;
    }
    if fs::create_dir_all(cache_dir).is_err() {
        return;
    }
    let encoded = encode_pipeline_cache_envelope(shader_digest, payload);
    let tmp_path = cache_path.with_extension(format!("tmp.{}", std::process::id()));
    if fs::write(&tmp_path, &encoded).is_ok() {
        if replace_file(&tmp_path, cache_path).is_err() {
            let _ = fs::remove_file(&tmp_path);
        } else {
            // Prune stale cache files for this adapter key from older WGSL shader revisions.
            let prefix = format!(
                "{}_",
                cache_key
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect::<String>()
            );
            let keep_name = cache_path.file_name();
            if let Ok(entries) = fs::read_dir(cache_dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if Some(name.as_os_str()) == keep_name {
                        continue;
                    }
                    let s = name.to_string_lossy();
                    if s.starts_with(&prefix) && s.ends_with(".bin") {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipeline_cache_envelope_validates_integrity_and_prunes_stale_entries() {
        let digest_a = shader_source_digest();
        let mut digest_b = digest_a;
        digest_b[0] ^= 0xFF;

        let payload = b"vulkan-pipeline-cache-binary-blob-v1";
        let encoded = encode_pipeline_cache_envelope(&digest_a, payload);
        assert_eq!(
            decode_pipeline_cache_envelope(&encoded, &digest_a).as_deref(),
            Some(payload.as_slice())
        );

        // Reject shader source mismatch
        assert!(decode_pipeline_cache_envelope(&encoded, &digest_b).is_none());

        // Reject corrupted payload byte
        let mut corrupted = encoded.clone();
        *corrupted.last_mut().unwrap() ^= 0x01;
        assert!(decode_pipeline_cache_envelope(&corrupted, &digest_a).is_none());

        // Reject bad magic & truncated file
        let mut bad_magic = encoded.clone();
        bad_magic[0] = b'X';
        assert!(decode_pipeline_cache_envelope(&bad_magic, &digest_a).is_none());
        assert!(decode_pipeline_cache_envelope(&encoded[..40], &digest_a).is_none());

        // Disk save + load + stale-revision pruning
        let dir =
            std::env::temp_dir().join(format!("kt-shader-cache-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let key = "wgpu_pipeline_cache_vulkan_4318_9999";
        let old_path = dir.join(pipeline_cache_filename(key, &digest_b));
        let new_path = dir.join(pipeline_cache_filename(key, &digest_a));
        fs::write(&old_path, b"stale").unwrap();

        save_pipeline_cache_bytes(&dir, key, &new_path, &digest_a, payload);
        assert!(!old_path.exists(), "stale cache file should be pruned");
        assert_eq!(
            load_pipeline_cache_bytes(&new_path, &digest_a).as_deref(),
            Some(payload.as_slice())
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
