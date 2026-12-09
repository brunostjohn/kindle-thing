//! In-place KFX cover replacement and lockscreen thumbnail refresh on a connected Kindle.

use super::{
    KindleDevice,
    cover_extract::normalize_cover_jpeg,
    scanner::{collect_all_book_locations, find_matching_location},
};
use anyhow::{Context, Result, bail};
use kt_kfx::kfx::{KfxBookMetadata, patch_kfx_cover};
use kt_sidecars::{generate_kindle_cover_thumbnail, kindle_thumbnail_filename};
use rustc_hash::FxHashSet;
use std::path::Path;

impl KindleDevice {
    /// Replace the embedded cover inside a DRM-free `.kfx` file on the connected Kindle in-place
    /// (preserving comic page 0 and `.sdr` reading progress) AND overwrite Kindle's lockscreen
    /// thumbnail in `system/thumbnails/`. Returns `(ui_cover_jpeg, updated_meta)`.
    pub fn swap_book_cover_in_place(
        &mut self,
        target: &str,
        cover_bytes: &[u8],
    ) -> Result<(Vec<u8>, KfxBookMetadata)> {
        if cover_bytes.is_empty() {
            bail!("Cover image is empty.");
        }
        self.connect()?;
        let res = (|| -> Result<(Vec<u8>, KfxBookMetadata)> {
            let session = self
                .session
                .as_deref_mut()
                .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
            let (locations, _siblings_by_folder) = collect_all_book_locations(session)?;

            let empty_excluded = FxHashSet::default();
            let matched = find_matching_location(&locations, &empty_excluded, target)
                .ok_or_else(|| anyhow::anyhow!("Couldn't find '{target}' on your Kindle."))?;

            let is_kfx = Path::new(&matched.filename)
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("kfx"));
            if !is_kfx {
                bail!("In-place cover swapping supports DRM-free KFX books.");
            }

            let raw_bytes = session
                .download_object(matched.handle)
                .with_context(|| format!("Couldn't read '{}' from Kindle.", matched.filename))?;
            let patched = patch_kfx_cover(&raw_bytes, cover_bytes)?;
            session
                .replace_bytes(matched.parent_folder, &matched.filename, &patched.bytes)
                .with_context(|| format!("Couldn't save '{}' to Kindle.", matched.filename))?;

            // Unconditionally overwrite Kindle lockscreen cover thumbnail in system/thumbnails/.
            let asin_trimmed = patched.meta.asin.trim();
            if !asin_trimmed.is_empty()
                && let Ok(Some(thumbs_folder)) = session.ensure_system_thumbnails_folder()
            {
                let cde = if patched.meta.cde_content_type.eq_ignore_ascii_case("EBOK") {
                    "EBOK"
                } else {
                    "PDOC"
                };
                let thumb_name = kindle_thumbnail_filename(asin_trimmed, cde);
                let thumb_jpg = generate_kindle_cover_thumbnail(&patched.normalized_cover_jpeg)
                    .unwrap_or_else(|_| patched.normalized_cover_jpeg.clone());
                let _ = session.replace_bytes(thumbs_folder, &thumb_name, &thumb_jpg);
            }

            let _ = session.flush_writes();
            self.storage = session.storage_info().ok().flatten();
            let ui_cover = normalize_cover_jpeg(patched.normalized_cover_jpeg.clone())
                .unwrap_or(patched.normalized_cover_jpeg);
            Ok((ui_cover, patched.meta))
        })();
        if res.is_err() {
            let _ = self.disconnect();
        }
        res
    }
}
