//! Custom cover normalization, single-decode dual thumbnail staging, and sidecar bundle I/O.

use anyhow::{Context, Result, bail};
use kt_core::{fs_util::replace_file, settings::ColorProfile};
use kt_media::{
    covers::{crop_cover_to_kindle_ratio, load_custom_cover_jpeg},
    filters::{resize_rgb_linear_fast, sharpen_rgb},
    images::{
        decode_cover_to_rgb, encode_cover_thumbnail_enhanced_from_rgb,
        encode_cover_thumbnail_from_rgb, encode_opaque_jpeg_rgb_444, enhance_embedded_cover_bytes,
        trim_cover_borders,
    },
};
use kt_sidecars::{KINDLE_THUMB_H, KINDLE_THUMB_W, KindleSidecarBundle, kindle_thumbnail_filename};
use pic_scale::ResamplingFunction;
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const MAX_CUSTOM_COVER_BYTES: usize = 32 * 1024 * 1024;

/// Normalize raw cover image bytes (ICC -> sRGB, optional thin scanner-border trim, optional
/// 2:3 Kindle aspect center-crop, linear Lanczos3 fit <= 1200×1800) and save as a crisp
/// `4:4:4` opaque baseline JPEG at `folder/custom-cover-*.jpg`.
pub fn apply_custom_cover_bytes(
    folder: &Path,
    raw_bytes: &[u8],
    crop_to_kindle: bool,
) -> Result<PathBuf> {
    if raw_bytes.is_empty() {
        bail!("Cover image data is empty.");
    }
    if raw_bytes.len() > MAX_CUSTOM_COVER_BYTES {
        bail!("Cover image exceeds 32 MB limit.");
    }
    let normalized = if crop_to_kindle {
        crop_cover_to_kindle_ratio(raw_bytes)?
    } else {
        let decoded =
            decode_cover_to_rgb(raw_bytes).context("Unsupported or invalid cover image.")?;
        let (mut rgb, _) = trim_cover_borders(&decoded);
        if rgb.width() == 0 || rgb.height() == 0 {
            bail!("Cover image has zero dimensions.");
        }
        if rgb.width() > 1200 || rgb.height() > 1800 {
            let sx = 1200.0 / f64::from(rgb.width());
            let sy = 1800.0 / f64::from(rgb.height());
            let scale = sx.min(sy);
            let nw = ((f64::from(rgb.width()) * scale).round() as u32).max(1);
            let nh = ((f64::from(rgb.height()) * scale).round() as u32).max(1);
            rgb = resize_rgb_linear_fast(&rgb, nw, nh, ResamplingFunction::Lanczos3);
            sharpen_rgb(&mut rgb, 0.24);
        }
        encode_opaque_jpeg_rgb_444(&rgb, 90)?
    };
    fs::create_dir_all(folder)
        .with_context(|| format!("Couldn't create book folder {}", folder.display()))?;
    // Use a unique filename so CachedBookCoverView always detects replacements/crops immediately,
    // and prune prior `custom-cover*.jpg` files after committing the new cover.
    let short_id = &Uuid::new_v4().simple().to_string()[..8];
    let dest = folder.join(format!("custom-cover-{short_id}.jpg"));
    let tmp = folder.join(format!("custom-cover-{short_id}.tmp"));
    fs::write(&tmp, &normalized)
        .with_context(|| format!("Couldn't write custom cover {}", dest.display()))?;
    replace_file(&tmp, &dest)?;
    if let Ok(entries) = fs::read_dir(folder) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p == dest {
                continue;
            }
            if let Some(name) = p.file_name().and_then(|n| n.to_str())
                && name.starts_with("custom-cover")
                && name.ends_with(".jpg")
            {
                let _ = fs::remove_file(&p);
            }
        }
    }
    Ok(dest)
}

/// Load an optional custom cover and apply Kaleido 3 / Clarity enhancement when active.
pub(super) fn load_enhanced_custom_cover(
    path: Option<&Path>,
    color_profile: ColorProfile,
    local_contrast: bool,
) -> Option<Vec<u8>> {
    let bytes = path.and_then(|p| load_custom_cover_jpeg(p).ok())?;
    if color_profile.is_boosted() || local_contrast {
        enhance_embedded_cover_bytes(&bytes, color_profile, local_contrast)
            .map(|(enhanced, _, _)| enhanced)
            .ok()
            .or(Some(bytes))
    } else {
        Some(bytes)
    }
}

/// Decode `cover_bytes` ONCE to build BOTH the high-DPI Kindle lockscreen sidecar thumbnail
/// (540×810, Q=88, 4:4:4 linear Lanczos3 + optional Kaleido/Clarity) and the desktop UI cover
/// thumbnail (280×400, Q=84, 4:4:4).
pub(super) fn build_cover_thumbnails_once(
    cover_bytes: &[u8],
    asin: &str,
    cde_content_type: &str,
    color_profile: ColorProfile,
    local_contrast: bool,
) -> (KindleSidecarBundle, Option<Vec<u8>>) {
    let mut bundle = KindleSidecarBundle::default();
    let Ok(rgb) = decode_cover_to_rgb(cover_bytes) else {
        return (bundle, None);
    };
    if let Ok(sidecar_jpg) = encode_cover_thumbnail_enhanced_from_rgb(
        &rgb,
        KINDLE_THUMB_W,
        KINDLE_THUMB_H,
        88,
        color_profile,
        local_contrast,
    ) {
        bundle.thumbnail_filename = Some(kindle_thumbnail_filename(asin, cde_content_type));
        bundle.thumbnail_jpeg = Some(sidecar_jpg);
    }
    let ui_jpg = encode_cover_thumbnail_from_rgb(&rgb, 280, 400, 84).ok();
    (bundle, ui_jpg)
}

pub(super) fn write_sidecar_bundle(folder: &Path, bundle: &KindleSidecarBundle) {
    write_sidecar_bundle_to_dir(&folder.join("sidecars"), bundle);
}

pub(super) fn write_sidecar_bundle_to_dir(dir: &Path, bundle: &KindleSidecarBundle) {
    // Always clear stale sidecars (e.g., after changing an ASIN or removing a cover)
    // so old thumbnails / X-Ray / WordWise files cannot contaminate future exports or transfers.
    if dir.exists() {
        let _ = fs::remove_dir_all(dir);
    }
    let has_any = bundle.thumbnail_jpeg.is_some()
        || bundle.xray_bytes.is_some()
        || bundle.wordwise_bytes.is_some();
    if !has_any {
        return;
    }
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    if let (Some(name), Some(bytes)) = (&bundle.thumbnail_filename, &bundle.thumbnail_jpeg) {
        let _ = fs::write(dir.join(name), bytes);
    }
    if let (Some(name), Some(bytes)) = (&bundle.xray_filename, &bundle.xray_bytes) {
        let _ = fs::write(dir.join(name), bytes);
    }
    if let (Some(name), Some(bytes)) = (&bundle.wordwise_filename, &bundle.wordwise_bytes) {
        let _ = fs::write(dir.join(name), bytes);
    }
}
