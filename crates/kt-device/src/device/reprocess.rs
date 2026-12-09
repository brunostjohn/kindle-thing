//! Download books from a connected Kindle for local reprocessing (extracting fixed-layout KFX
//! comics losslessly into `.cbz` archives).

use super::{
    KindleDevice, PulledDeviceBook, RemoteBookEntry,
    scanner::{collect_all_book_locations, find_matching_location},
    session::{parse_hash_prefix_from_filename, sanitize_slug},
};
use anyhow::Result;
use kt_core::text::clean_filename_stem;
use kt_kfx::kfx::extract_kfx_comic_to_cbz;
use rustc_hash::FxHashSet;
use std::{fs, path::Path};

impl KindleDevice {
    /// Download one or more books from the connected Kindle into `dest_dir` for reprocessing in
    /// Kindle Thing. DRM-free fixed-layout comic `.kfx` files are extracted losslessly into `.cbz`
    /// archives (reconstructing HDV tiles if present); `.epub`, `.pdf`, `.azw3`, `.mobi`, `.txt`
    /// are saved directly.
    pub fn download_books_for_reprocess<F>(
        &mut self,
        targets: &[String],
        dest_dir: &Path,
        mut on_progress: F,
    ) -> Result<(Vec<PulledDeviceBook>, Vec<String>)>
    where
        F: FnMut(usize, usize, &str),
    {
        if targets.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        fs::create_dir_all(dest_dir)?;
        self.connect()?;
        let res = (|| -> Result<(Vec<PulledDeviceBook>, Vec<String>)> {
            let session = self
                .session
                .as_deref_mut()
                .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
            session.begin_book_listing();
            let pull_res = (|| -> Result<(Vec<PulledDeviceBook>, Vec<String>)> {
                let (locations, _siblings_by_folder) = collect_all_book_locations(session)?;

                let mut pulled = Vec::new();
                let mut errors = Vec::new();
                let mut seen: FxHashSet<u64> = FxHashSet::default();
                let total = targets.len();

                for (idx, target) in targets.iter().enumerate() {
                    let Some(matched) = find_matching_location(&locations, &seen, target) else {
                        errors.push(format!("Couldn't find '{target}' on Kindle."));
                        continue;
                    };
                    seen.insert(matched.handle);
                    on_progress(idx + 1, total, &matched.filename);

                    let inspected = session.inspect_remote_book(
                        matched.handle,
                        &matched.filename,
                        matched.size,
                    );
                    if inspected.as_ref().is_some_and(|m| m.is_drm_protected) {
                        errors.push(format!(
                            "{}: DRM-protected Amazon store books cannot be reprocessed.",
                            matched.filename
                        ));
                        continue;
                    }

                    let ext = Path::new(&matched.filename)
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(str::to_ascii_lowercase)
                        .unwrap_or_default();
                    let bytes = match session.download_object(matched.handle) {
                        Ok(b) => b,
                        Err(err) => {
                            errors.push(format!(
                                "{}: couldn't download from Kindle ({err}).",
                                matched.filename
                            ));
                            continue;
                        }
                    };

                    let clean_stem = sanitize_slug(&clean_filename_stem(&matched.filename));
                    let unique = &uuid::Uuid::new_v4().simple().to_string()[..8];

                    let (local_path, mut entry_meta) = if ext == "kfx" {
                        let cbz_path = dest_dir.join(format!("{clean_stem}-{unique}.cbz"));
                        match extract_kfx_comic_to_cbz(&bytes, &cbz_path) {
                            Ok(extracted) => {
                                let kfx_m = extracted.meta;
                                let meta = RemoteBookEntry {
                                    handle: matched.handle,
                                    filename: matched.filename.clone(),
                                    size: matched.size,
                                    relative_path: matched.relative_path.clone(),
                                    documents_path: matched.documents_path.clone(),
                                    in_kindle_thing: matched.in_kindle_thing,
                                    title: if kfx_m.title.trim().is_empty() {
                                        clean_filename_stem(&matched.filename)
                                    } else {
                                        kfx_m.title
                                    },
                                    author: kfx_m.authors.join("; "),
                                    series: kfx_m.series,
                                    series_index: kfx_m.series_index,
                                    tags: kfx_m.tags,
                                    publisher: kfx_m.publisher,
                                    description: kfx_m.description,
                                    pub_date: kfx_m.pub_date,
                                    language: kfx_m.language,
                                    format: "KFX".into(),
                                    asin: (!kfx_m.asin.trim().is_empty()).then_some(kfx_m.asin),
                                    cde_content_type: kfx_m.cde_content_type,
                                    hash_prefix: parse_hash_prefix_from_filename(&matched.filename),
                                    is_comic: true,
                                    direction: if kfx_m.direction.is_empty() {
                                        "ltr".into()
                                    } else {
                                        kfx_m.direction
                                    },
                                    is_drm_protected: false,
                                    reading_progress_pct: None,
                                    is_finished: false,
                                    has_opened: false,
                                    last_read_epoch_ms: None,
                                    has_sdr: false,
                                    cover_jpeg: None,
                                };
                                (cbz_path, meta)
                            }
                            Err(err) => {
                                let msg = err.to_string();
                                if msg.contains("reflowable") {
                                    errors.push(format!(
                                        "{}: reflowable KFX metadata can be edited in-place; full reprocessing is available for KFX comics, EPUB, PDF, AZW3, and MOBI.",
                                        matched.filename
                                    ));
                                } else {
                                    errors.push(format!("{}: {msg}", matched.filename));
                                }
                                continue;
                            }
                        }
                    } else if matches!(
                        ext.as_str(),
                        "epub" | "pdf" | "azw3" | "mobi" | "azw" | "prc" | "txt"
                    ) {
                        let out_path = dest_dir.join(format!("{clean_stem}-{unique}.{ext}"));
                        if let Err(err) = fs::write(&out_path, &bytes) {
                            errors.push(format!(
                                "{}: couldn't save locally ({err}).",
                                matched.filename
                            ));
                            continue;
                        }
                        let meta = RemoteBookEntry {
                            handle: matched.handle,
                            filename: matched.filename.clone(),
                            size: matched.size,
                            relative_path: matched.relative_path.clone(),
                            documents_path: matched.documents_path.clone(),
                            in_kindle_thing: matched.in_kindle_thing,
                            title: inspected
                                .as_ref()
                                .and_then(|m| m.title.clone())
                                .unwrap_or_else(|| clean_filename_stem(&matched.filename)),
                            author: inspected
                                .as_ref()
                                .and_then(|m| m.author.clone())
                                .unwrap_or_default(),
                            series: inspected
                                .as_ref()
                                .and_then(|m| m.series.clone())
                                .unwrap_or_default(),
                            series_index: inspected
                                .as_ref()
                                .and_then(|m| m.series_index.clone())
                                .unwrap_or_default(),
                            tags: inspected
                                .as_ref()
                                .map(|m| m.tags.clone())
                                .unwrap_or_default(),
                            publisher: inspected
                                .as_ref()
                                .and_then(|m| m.publisher.clone())
                                .unwrap_or_default(),
                            description: inspected
                                .as_ref()
                                .and_then(|m| m.description.clone())
                                .unwrap_or_default(),
                            pub_date: inspected
                                .as_ref()
                                .and_then(|m| m.pub_date.clone())
                                .unwrap_or_default(),
                            language: inspected
                                .as_ref()
                                .and_then(|m| m.language.clone())
                                .unwrap_or_default(),
                            format: ext.to_ascii_uppercase(),
                            asin: inspected.as_ref().and_then(|m| m.asin.clone()),
                            cde_content_type: inspected
                                .as_ref()
                                .map(|m| m.cde_content_type.clone())
                                .unwrap_or_default(),
                            hash_prefix: parse_hash_prefix_from_filename(&matched.filename),
                            is_comic: false,
                            direction: "ltr".into(),
                            is_drm_protected: false,
                            reading_progress_pct: None,
                            is_finished: false,
                            has_opened: false,
                            last_read_epoch_ms: None,
                            has_sdr: false,
                            cover_jpeg: None,
                        };
                        (out_path, meta)
                    } else {
                        errors.push(format!(
                            "{}: unsupported format for reprocessing.",
                            matched.filename
                        ));
                        continue;
                    };

                    if let Some(ref insp) = inspected
                        && entry_meta.cover_jpeg.is_none()
                    {
                        entry_meta.cover_jpeg = insp.cover_jpeg.clone();
                    }
                    pulled.push(PulledDeviceBook {
                        local_path,
                        origin_documents_path: matched.documents_path.clone(),
                        meta: entry_meta,
                    });
                }

                Ok((pulled, errors))
            })();
            session.end_book_listing();
            pull_res
        })();
        if res.is_err() {
            let _ = self.disconnect();
        }
        res
    }
}
