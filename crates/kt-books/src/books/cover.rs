//! Custom cover normalization, single-decode dual thumbnail staging, and sidecar bundle I/O.

use anyhow::{Context, Result, bail};
use image::{DynamicImage, ImageDecoder as _, ImageReader};
use kt_core::fs_util::replace_file;
use kt_media::{
    covers::crop_cover_to_kindle_ratio,
    filters::resize_rgb_fast,
    images::{
        decode_cover_to_rgb, encode_cover_thumbnail_from_rgb, encode_opaque_jpeg_rgb,
        into_flatten_to_rgb,
    },
};
use kt_sidecars::{KindleSidecarBundle, kindle_thumbnail_filename};
use pic_scale::ResamplingFunction;
use std::{
    fs,
    io::Cursor,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const MAX_CUSTOM_COVER_BYTES: usize = 32 * 1024 * 1024;

/// Normalize raw cover image bytes (optionally center-cropping to the 2:3 Kindle
/// aspect ratio) and save as an opaque baseline JPEG at `folder/custom-cover-*.jpg`.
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
        let reader = ImageReader::new(Cursor::new(raw_bytes))
            .with_guessed_format()
            .context("Unsupported cover image format.")?;
        let mut decoder = reader.into_decoder().context("Invalid cover image.")?;
        let orientation = decoder
            .orientation()
            .unwrap_or(image::metadata::Orientation::NoTransforms);
        let mut img = DynamicImage::from_decoder(decoder)?;
        if orientation != image::metadata::Orientation::NoTransforms {
            img.apply_orientation(orientation);
        }
        let mut rgb = into_flatten_to_rgb(img);
        if rgb.width() == 0 || rgb.height() == 0 {
            bail!("Cover image has zero dimensions.");
        }
        if rgb.width() > 1200 || rgb.height() > 1800 {
            let sx = 1200.0 / f64::from(rgb.width());
            let sy = 1800.0 / f64::from(rgb.height());
            let scale = sx.min(sy);
            let nw = ((f64::from(rgb.width()) * scale).round() as u32).max(1);
            let nh = ((f64::from(rgb.height()) * scale).round() as u32).max(1);
            rgb = resize_rgb_fast(&rgb, nw, nh, ResamplingFunction::Lanczos3);
        }
        encode_opaque_jpeg_rgb(&rgb, 88)?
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

/// Decode `cover_bytes` ONCE to build BOTH the Kindle lockscreen sidecar thumbnail (330×495, Q=85)
/// and the desktop UI cover thumbnail (280×400, Q=82), avoiding decoding multi-megapixel covers twice.
pub(super) fn build_cover_thumbnails_once(
    cover_bytes: &[u8],
    asin: &str,
    cde_content_type: &str,
) -> (KindleSidecarBundle, Option<Vec<u8>>) {
    let mut bundle = KindleSidecarBundle::default();
    let Ok(rgb) = decode_cover_to_rgb(cover_bytes) else {
        return (bundle, None);
    };
    if let Ok(sidecar_jpg) = encode_cover_thumbnail_from_rgb(&rgb, 330, 495, 85) {
        bundle.thumbnail_filename = Some(kindle_thumbnail_filename(asin, cde_content_type));
        bundle.thumbnail_jpeg = Some(sidecar_jpg);
    }
    let ui_jpg = encode_cover_thumbnail_from_rgb(&rgb, 280, 400, 82).ok();
    (bundle, ui_jpg)
}

pub(super) fn write_sidecar_bundle(folder: &Path, bundle: &KindleSidecarBundle) {
    let dir = folder.join("sidecars");
    // Always clear stale sidecars (e.g., after changing an ASIN or removing a cover)
    // so old thumbnails / X-Ray / WordWise files cannot contaminate future exports or transfers.
    if dir.exists() {
        let _ = fs::remove_dir_all(&dir);
    }
    let has_any = bundle.thumbnail_jpeg.is_some()
        || bundle.xray_bytes.is_some()
        || bundle.wordwise_bytes.is_some();
    if !has_any {
        return;
    }
    if fs::create_dir_all(&dir).is_err() {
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
