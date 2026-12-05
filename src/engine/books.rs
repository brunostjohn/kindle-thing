use crate::{
    engine::{
        archives::{
            CbtArchiveIndex, ComicArchiveKind, detect_comic_archive_kind,
            extract_cbr_or_cb7_to_dir_with_progress, inspect_cbr_or_cb7, list_cbt_image_entries,
            read_cbr_or_cb7_sample_page, read_cbt_comic_info,
        },
        calibre::{
            CalibreBookEntry, find_sibling_calibre_sidecar, is_calibre_book_folder,
            parse_calibre_book_folder,
        },
        covers::{generate_typographic_cover_jpeg, load_custom_cover_jpeg},
        doc_formats::{compile_doc_to_kfx_with_overrides, detect_doc_format, inspect_doc_file},
        epub_kfx::{EpubCompileOverrides, compile_epub_to_kfx_with_overrides},
        epub_rich::parse_opf_rich_metadata,
        images::{
            ComicPageInputs, ImageOptions, MediaSpool, OriginalRecord, cbz_image_entries,
            image_paths, into_flatten_to_rgb, is_bw_page, is_comic_source,
            prepare_comic_into_spool, read_cbz_entry, save_cover_thumbnail_from_bytes,
            save_cover_thumbnail_from_file, source_fingerprint,
        },
        kfx::{CoverData, KfxContainer},
        kfx_comic::{
            ComicExtraMetadata, ComicKfxOptions, ComicPageAnnotations, SpreadSide,
            write_comic_kfx_with_options,
        },
        metadata::{extract_asin_from_url, extract_isbn_from_text, normalize_asin, normalize_isbn},
        mobi_kfx::compile_mobi_to_kfx_with_overrides,
        pdf_kfx::{
            compile_pdf_reflow_to_kfx_with_overrides, compile_pdf_to_kfx, extract_pdf_cover_jpeg,
            inspect_pdf_with_cover,
        },
        sidecars::{KindleSidecarBundle, generate_sidecar_bundle},
        typography::TypographyConfig,
    },
    settings::{ComicPanelMode, SpreadMode},
};
use anyhow::{Context, Result, bail};
use image::{ColorType as ImgColorType, DynamicImage, ImageDecoder as _, ImageReader};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{Cursor, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Instant,
};
use uuid::Uuid;

struct PendingFileGuard(Option<PathBuf>);

impl PendingFileGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for PendingFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

struct TempDirGuard(Option<PathBuf>);

impl TempDirGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn path(&self) -> Option<&Path> {
        self.0.as_deref()
    }

    fn cleanup(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_dir_all(path);
        }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[derive(Clone, Debug)]
pub struct InspectedSource {
    pub kind: String,
    pub title: String,
    pub author: String,
    pub series: String,
    pub series_index: String,
    pub isbn: String,
    pub asin: String,
    pub direction: String,
    pub pages: usize,
    pub source_bytes: u64,
    pub cover: String,
    pub custom_cover: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ConvertJob {
    pub id: String,
    pub source: PathBuf,
    pub title: String,
    pub author: String,
    #[serde(default)]
    pub series: String,
    #[serde(default)]
    pub series_index: String,
    #[serde(default)]
    pub isbn: String,
    #[serde(default)]
    pub asin: String,
    #[serde(default)]
    pub custom_cover: Option<PathBuf>,
    pub direction: String,
    pub compress: bool,
    #[serde(default)]
    pub spread_mode: SpreadMode,
    #[serde(default)]
    pub crop_margins: bool,
    #[serde(default)]
    pub slice_webtoons: bool,
    #[serde(default)]
    pub rainbow_eraser: bool,
    #[serde(default)]
    pub panel_mode: ComicPanelMode,
    #[serde(default)]
    pub facing_pages: bool,
    #[serde(default)]
    pub webtoon_scroll: bool,
    #[serde(default)]
    pub hdv_tiles: bool,
    #[serde(default)]
    pub thumbnails: bool,
    #[serde(default)]
    pub auto_contrast: bool,
    #[serde(default)]
    pub pdf_reflow: bool,
    #[serde(default = "default_true")]
    pub auto_generate_covers: bool,
    #[serde(default)]
    pub typography: TypographyConfig,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ConversionResult {
    pub output: String,
    pub sha256: String,
    pub bytes: u64,
    pub pages: usize,
    pub validated: bool,
    pub fingerprint: String,
    pub originals: Vec<OriginalRecord>,
    pub title: String,
    pub elapsed_seconds: f64,
    pub source_unchanged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_source_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_output_bytes: Option<u64>,
    #[serde(skip)]
    pub cached: bool,
}

fn enrich_inspected_with_calibre(
    info: &mut InspectedSource,
    entry: &CalibreBookEntry,
    folder: &Path,
    prefer_calibre_all: bool,
    fallback_title: Option<&str>,
    has_embedded_cover: bool,
) {
    if !entry.title.trim().is_empty()
        && (prefer_calibre_all
            || info.title.trim().is_empty()
            || fallback_title.is_some_and(|ft| info.title == ft))
    {
        info.title = entry.title.trim().to_owned();
    }
    let author_disp = entry.author_display();
    if !author_disp.is_empty() && (prefer_calibre_all || info.author.trim().is_empty()) {
        info.author = author_disp;
    }
    if let Some(ref series) = entry.series
        && !series.trim().is_empty()
        && (prefer_calibre_all || info.series.trim().is_empty())
    {
        info.series = series.trim().to_owned();
    }
    if let Some(ref si) = entry.series_index
        && !si.trim().is_empty()
        && (prefer_calibre_all || info.series_index.trim().is_empty())
    {
        info.series_index = si.trim().to_owned();
    }
    if let Some(ref isbn) = entry.isbn
        && !isbn.trim().is_empty()
        && (prefer_calibre_all || info.isbn.trim().is_empty())
    {
        info.isbn = isbn.trim().to_owned();
    }
    if let Some(ref asin) = entry.asin
        && !asin.trim().is_empty()
        && (prefer_calibre_all || info.asin.trim().is_empty())
    {
        info.asin = asin.trim().to_owned();
    }
    if let Some(ref cov_path) = entry.cover_path
        && (prefer_calibre_all || !has_embedded_cover)
    {
        let _ = fs::create_dir_all(folder);
        let thumb_path = folder.join("cover-thumb.jpg");
        if save_cover_thumbnail_from_file(cov_path, &thumb_path).is_ok() {
            info.cover = thumb_path.to_string_lossy().into_owned();
        }
        info.custom_cover = Some(cov_path.clone());
    }
}

pub fn inspect_source(source: &Path, folder: &Path) -> Result<InspectedSource> {
    let path = source
        .canonicalize()
        .with_context(|| format!("Couldn't read {}", source.display()))?;
    if path.is_dir() {
        if is_calibre_book_folder(&path) {
            let entry = parse_calibre_book_folder(&path)?;
            let mut info = inspect_source(&entry.primary_file, folder)?;
            enrich_inspected_with_calibre(&mut info, &entry, folder, true, None, false);
            return Ok(info);
        }
        let pages = image_paths(&path)?;
        let mut total = 0u64;
        for p in &pages {
            total += fs::metadata(p)?.len();
        }
        let title = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let comic_info = read_comic_info_folder(&path);
        let direction = detect_comic_direction_folder(&path, &pages, &comic_info);
        let thumb_path = folder.join("cover-thumb.jpg");
        let cover = if save_cover_thumbnail_from_file(&pages[0], &thumb_path).is_ok() {
            thumb_path.to_string_lossy().into_owned()
        } else {
            pages[0].to_string_lossy().into_owned()
        };
        return Ok(InspectedSource {
            kind: "comic".into(),
            title,
            author: comic_info.writer.unwrap_or_default(),
            series: comic_info.series.unwrap_or_default(),
            series_index: comic_info.series_index.unwrap_or_default(),
            isbn: comic_info.isbn.unwrap_or_default(),
            asin: comic_info.asin.unwrap_or_default(),
            direction,
            pages: pages.len(),
            source_bytes: total,
            cover,
            custom_cover: None,
        });
    }

    if let Some(archive_kind) = detect_comic_archive_kind(&path) {
        let source_bytes = fs::metadata(&path)?.len();
        let title = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let mut info = match archive_kind {
            ComicArchiveKind::Cbz => {
                let entries = cbz_image_entries(&path)?;
                let comic_info = read_comic_info_cbz(&path);
                let direction = detect_comic_direction_cbz(&path, &entries, &comic_info);
                let mut cover = String::new();
                if let Ok(first_bytes) = read_cbz_entry(&path, &entries[0])
                    && !first_bytes.is_empty()
                {
                    fs::create_dir_all(folder)?;
                    let thumb_path = folder.join("cover-thumb.jpg");
                    if save_cover_thumbnail_from_bytes(&first_bytes, &thumb_path).is_ok() {
                        cover = thumb_path.to_string_lossy().into_owned();
                    }
                }
                InspectedSource {
                    kind: "comic".into(),
                    title: title.clone(),
                    author: comic_info.writer.unwrap_or_default(),
                    series: comic_info.series.unwrap_or_default(),
                    series_index: comic_info.series_index.unwrap_or_default(),
                    isbn: comic_info.isbn.unwrap_or_default(),
                    asin: comic_info.asin.unwrap_or_default(),
                    direction,
                    pages: entries.len(),
                    source_bytes,
                    cover,
                    custom_cover: None,
                }
            }
            ComicArchiveKind::Cbt => {
                let cbt_index = CbtArchiveIndex::open(&path)?;
                let entries = cbt_index.image_entries()?;
                let mut cbt_file = File::open(&path)?;
                let comic_info = cbt_index
                    .read_comic_info_with_file(&mut cbt_file)
                    .map(|raw| parse_comic_info_xml(&raw))
                    .unwrap_or_default();
                let sample_names: Vec<String> = entries.iter().take(16).cloned().collect();
                let direction = detect_comic_direction_common(
                    &path,
                    entries.len(),
                    &sample_names,
                    &comic_info,
                    |idx| {
                        cbt_index
                            .read_entry_with_file(&mut cbt_file, &entries[idx])
                            .ok()
                    },
                );
                let mut cover = String::new();
                if let Ok(first_bytes) = cbt_index.read_entry_with_file(&mut cbt_file, &entries[0])
                    && !first_bytes.is_empty()
                {
                    fs::create_dir_all(folder)?;
                    let thumb_path = folder.join("cover-thumb.jpg");
                    if save_cover_thumbnail_from_bytes(&first_bytes, &thumb_path).is_ok() {
                        cover = thumb_path.to_string_lossy().into_owned();
                    }
                }
                InspectedSource {
                    kind: "comic".into(),
                    title: title.clone(),
                    author: comic_info.writer.unwrap_or_default(),
                    series: comic_info.series.unwrap_or_default(),
                    series_index: comic_info.series_index.unwrap_or_default(),
                    isbn: comic_info.isbn.unwrap_or_default(),
                    asin: comic_info.asin.unwrap_or_default(),
                    direction,
                    pages: entries.len(),
                    source_bytes,
                    cover,
                    custom_cover: None,
                }
            }
            ComicArchiveKind::Cbr | ComicArchiveKind::Cb7 => {
                let inspected = inspect_cbr_or_cb7(&path)?;
                let comic_info = inspected
                    .comic_info_xml
                    .as_deref()
                    .map(parse_comic_info_xml)
                    .unwrap_or_default();
                let sample_names: Vec<String> =
                    inspected.entries.iter().take(16).cloned().collect();
                let direction = detect_comic_direction_common(
                    &path,
                    inspected.entries.len(),
                    &sample_names,
                    &comic_info,
                    |idx| {
                        if idx == 0 {
                            inspected.first_image_bytes.clone()
                        } else if inspected.is_solid {
                            // Avoid decompressing an entire solid RAR/7z just for direction sampling
                            None
                        } else {
                            read_cbr_or_cb7_sample_page(&path, &inspected.entries[idx])
                        }
                    },
                );
                let mut cover = String::new();
                if let Some(first_bytes) = inspected.first_image_bytes.as_deref()
                    && !first_bytes.is_empty()
                {
                    fs::create_dir_all(folder)?;
                    let thumb_path = folder.join("cover-thumb.jpg");
                    if save_cover_thumbnail_from_bytes(first_bytes, &thumb_path).is_ok() {
                        cover = thumb_path.to_string_lossy().into_owned();
                    }
                }
                InspectedSource {
                    kind: "comic".into(),
                    title: title.clone(),
                    author: comic_info.writer.unwrap_or_default(),
                    series: comic_info.series.unwrap_or_default(),
                    series_index: comic_info.series_index.unwrap_or_default(),
                    isbn: comic_info.isbn.unwrap_or_default(),
                    asin: comic_info.asin.unwrap_or_default(),
                    direction,
                    pages: inspected.entries.len(),
                    source_bytes,
                    cover,
                    custom_cover: None,
                }
            }
        };
        if let Some(calibre_entry) = find_sibling_calibre_sidecar(&path) {
            let has_cover = !info.cover.is_empty();
            enrich_inspected_with_calibre(
                &mut info,
                &calibre_entry,
                folder,
                false,
                Some(&title),
                has_cover,
            );
        }
        return Ok(info);
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let source_bytes = fs::metadata(&path)?.len();
    let fallback_title = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .trim_end_matches(".fb2")
        .to_owned();

    if ext == "pdf" {
        let (pdf_meta, extracted_pdf_cov) = inspect_pdf_with_cover(&path, &fallback_title)?;
        let mut cover = String::new();
        let has_embedded_cover = extracted_pdf_cov.is_some();
        let pdf_cov = extracted_pdf_cov.or_else(|| {
            generate_typographic_cover_jpeg(&pdf_meta.title, &pdf_meta.author, None).ok()
        });
        if let Some(bytes) = pdf_cov
            && !bytes.is_empty()
        {
            fs::create_dir_all(folder)?;
            let thumb_path = folder.join("cover-thumb.jpg");
            if save_cover_thumbnail_from_bytes(&bytes, &thumb_path).is_ok() {
                cover = thumb_path.to_string_lossy().into_owned();
            }
        }
        let mut info = InspectedSource {
            kind: "book".into(),
            title: pdf_meta.title,
            author: pdf_meta.author,
            series: String::new(),
            series_index: String::new(),
            isbn: String::new(),
            asin: String::new(),
            direction: "ltr".into(),
            pages: pdf_meta.page_count,
            source_bytes,
            cover,
            custom_cover: None,
        };
        if let Some(calibre_entry) = find_sibling_calibre_sidecar(&path) {
            enrich_inspected_with_calibre(
                &mut info,
                &calibre_entry,
                folder,
                false,
                Some(&fallback_title),
                has_embedded_cover,
            );
        }
        return Ok(info);
    }

    let parsed = if detect_doc_format(&path).is_some() {
        let doc = inspect_doc_file(&path, &fallback_title)?;
        ParsedBookMetadata {
            title: doc.title,
            author: doc.author,
            series: doc.series,
            series_index: doc.series_index,
            isbn: doc.isbn,
            asin: doc.asin,
            direction: doc.direction,
            cover: doc.cover,
        }
    } else {
        match ext.as_str() {
            "epub" => inspect_epub(&path, &fallback_title)?,
            "mobi" | "azw3" | "azw" | "prc" => inspect_mobi(&path, &fallback_title)?,
            "kfx" => inspect_kfx(&path, &fallback_title)?,
            _ => bail!(
                "Choose a folder of images, or a CBZ, CBR, CB7, CBT, EPUB, FB2, DOCX, ODT, MD, HTML, RTF, TXT, TEX, ORG, ADOC, PDF, MOBI, AZW3, or KFX file."
            ),
        }
    };

    let has_embedded_cover = parsed.cover.is_some();
    let mut cover = String::new();
    let cover_payload = parsed.cover.or_else(|| {
        let series_lbl = if parsed.series.is_empty() {
            None
        } else if parsed.series_index.is_empty() {
            Some(parsed.series.clone())
        } else {
            Some(format!("{} · Book {}", parsed.series, parsed.series_index))
        };
        generate_typographic_cover_jpeg(&parsed.title, &parsed.author, series_lbl.as_deref())
            .ok()
            .map(|b| ("jpg", b))
    });
    if let Some((cover_ext, bytes)) = cover_payload
        && !bytes.is_empty()
    {
        fs::create_dir_all(folder)?;
        let thumb_path = folder.join("cover-thumb.jpg");
        if save_cover_thumbnail_from_bytes(&bytes, &thumb_path).is_ok() {
            cover = thumb_path.to_string_lossy().into_owned();
        } else {
            let cover_path = folder.join(format!("source-cover.{cover_ext}"));
            fs::write(&cover_path, bytes)?;
            cover = cover_path.to_string_lossy().into_owned();
        }
    }

    let mut info = InspectedSource {
        kind: "book".into(),
        title: parsed.title,
        author: parsed.author,
        series: parsed.series,
        series_index: parsed.series_index,
        isbn: parsed.isbn,
        asin: parsed.asin,
        direction: parsed.direction,
        pages: 0,
        source_bytes,
        cover,
        custom_cover: None,
    };
    if let Some(calibre_entry) = find_sibling_calibre_sidecar(&path) {
        enrich_inspected_with_calibre(
            &mut info,
            &calibre_entry,
            folder,
            false,
            Some(&fallback_title),
            has_embedded_cover,
        );
    }
    Ok(info)
}

pub fn convert<F>(job: &ConvertJob, folder: &Path, mut raw_progress: F) -> Result<ConversionResult>
where
    F: FnMut(&str, &str, f32) + Send,
{
    let mut high_water = 0.0f32;
    let mut progress = move |stage: &str, msg: &str, frac: f32| {
        let clamped = frac.clamp(0.0, 1.0).max(high_water);
        high_water = clamped;
        raw_progress(stage, msg, clamped);
    };
    let raw_source = job
        .source
        .canonicalize()
        .with_context(|| format!("Couldn't read {}", job.source.display()))?;
    let (source, calibre_fallback_cover) =
        if raw_source.is_dir() && is_calibre_book_folder(&raw_source) {
            let entry = parse_calibre_book_folder(&raw_source)?;
            let primary = entry
                .primary_file
                .canonicalize()
                .with_context(|| format!("Couldn't read {}", entry.primary_file.display()))?;
            (primary, entry.cover_path)
        } else {
            (raw_source, None)
        };
    fs::create_dir_all(folder)?;

    let effective_custom_cover = job
        .custom_cover
        .as_deref()
        .or(calibre_fallback_cover.as_deref());
    let normalized_asin = normalize_asin(&job.asin);
    let custom_cover_sig = effective_custom_cover.map(|p| {
        let len = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        format!("{}:{len}", p.display())
    });
    let typography_fp = job.typography.fingerprint();
    let settings = serde_json::json!({
        "asin": normalized_asin.as_deref().unwrap_or(""),
        "author": job.author,
        "auto_contrast": job.auto_contrast,
        "auto_generate_covers": job.auto_generate_covers,
        "compress": job.compress,
        "crop_margins": job.crop_margins,
        "custom_cover": custom_cover_sig.as_deref().unwrap_or(""),
        "direction": job.direction,
        "engine_version": 8,
        "facing_pages": job.facing_pages,
        "hdv_tiles": job.hdv_tiles,
        "panel_mode": job.panel_mode.as_str(),
        "pdf_reflow": job.pdf_reflow,
        "rainbow_eraser": job.rainbow_eraser,
        "series": job.series,
        "series_index": job.series_index,
        "slice_webtoons": job.slice_webtoons,
        "spread_mode": job.spread_mode.as_str(),
        "thumbnails": job.thumbnails,
        "title": job.title,
        "typography": typography_fp,
        "webtoon_scroll": job.webtoon_scroll,
    });
    let settings_json = serde_json::to_string(&settings)?;

    progress("converting", "Scanning original files…", 0.01);
    let (paths, root) = if source.is_dir() {
        (image_paths(&source)?, source.as_path())
    } else {
        (
            vec![source.clone()],
            source.parent().unwrap_or(Path::new("/")),
        )
    };
    let (fingerprint, originals) = source_fingerprint(&paths, root, &settings_json)?;

    let manifest_path = folder.join("manifest.json");
    if manifest_path.exists()
        && let Ok(raw) = fs::read_to_string(&manifest_path)
        && let Ok(mut manifest) = serde_json::from_str::<ConversionResult>(&raw)
    {
        let cached_output = PathBuf::from(&manifest.output);
        let size_ok = fs::metadata(&cached_output)
            .map(|m| m.is_file() && m.len() == manifest.bytes && m.len() > 0)
            .unwrap_or(false);
        let magic_ok = if cached_output
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("kfx"))
        {
            File::open(&cached_output)
                .and_then(|mut f| {
                    let mut hdr = [0u8; 4];
                    f.read_exact(&mut hdr)?;
                    Ok(&hdr == b"CONT")
                })
                .unwrap_or(false)
        } else {
            true
        };
        if manifest.fingerprint == fingerprint && size_ok && magic_ok {
            manifest.cached = true;
            progress("ready", "Using already converted book", 1.0);
            return Ok(manifest);
        }
    }

    let started = Instant::now();
    let (final_output, pending, result_hash, result_bytes, result_pages, cover, img_src, img_out);
    let mut pending_guard;

    if is_comic_source(&source) {
        let archive_kind = detect_comic_archive_kind(&source);
        let mut temp_extract_guard = TempDirGuard(None);
        let mut extracted_paths: Vec<PathBuf> = Vec::new();
        let cbz_entries = if archive_kind == Some(ComicArchiveKind::Cbz) {
            Some(cbz_image_entries(&source)?)
        } else {
            None
        };
        let cbt_entries = if archive_kind == Some(ComicArchiveKind::Cbt) {
            Some(list_cbt_image_entries(&source)?)
        } else {
            None
        };
        let mut prep_base = 0.03f32;
        if matches!(
            archive_kind,
            Some(ComicArchiveKind::Cbr | ComicArchiveKind::Cb7)
        ) {
            progress("converting", "Unpacking comic archive…", 0.02);
            let tmp = folder.join(format!("extract-{}", Uuid::new_v4()));
            temp_extract_guard = TempDirGuard::new(tmp.clone());
            extract_cbr_or_cb7_to_dir_with_progress(&source, &tmp, |done, total| {
                let frac = done as f32 / total.max(1) as f32;
                progress(
                    "converting",
                    &format!("Unpacking archive ({done} of {total})…"),
                    0.02 + 0.13 * frac,
                );
            })?;
            extracted_paths = image_paths(&tmp)?;
            prep_base = 0.15;
        }

        let comic_info = match archive_kind {
            Some(ComicArchiveKind::Cbz) => read_comic_info_cbz(&source),
            Some(ComicArchiveKind::Cbt) => read_cbt_comic_info(&source)
                .map(|raw| parse_comic_info_xml(&raw))
                .unwrap_or_default(),
            Some(ComicArchiveKind::Cbr | ComicArchiveKind::Cb7) => temp_extract_guard
                .path()
                .map(read_comic_info_folder)
                .unwrap_or_default(),
            None => read_comic_info_folder(&source),
        };

        let total_pages = cbz_entries.as_ref().or(cbt_entries.as_ref()).map_or_else(
            || {
                if !extracted_paths.is_empty() {
                    extracted_paths.len()
                } else {
                    paths.len()
                }
            },
            Vec::len,
        );
        progress(
            "converting",
            &format!("Preparing page 1 of {total_pages}…"),
            prep_base,
        );
        let compress = job.compress;
        let img_options = ImageOptions {
            compress,
            direction: job.direction.clone(),
            spread_mode: job.spread_mode,
            crop_margins: job.crop_margins,
            slice_webtoons: job.slice_webtoons && !job.webtoon_scroll,
            rainbow_eraser: job.rainbow_eraser,
        };
        let comic_inputs = if let Some(entries) = &cbz_entries {
            ComicPageInputs::Cbz {
                archive_path: &source,
                entries,
            }
        } else if let Some(entries) = &cbt_entries {
            ComicPageInputs::Cbt {
                archive_path: &source,
                entries,
            }
        } else if let Some(tmp) = temp_extract_guard.path() {
            ComicPageInputs::Folder {
                root: tmp,
                paths: &extracted_paths,
            }
        } else {
            ComicPageInputs::Folder {
                root: &source,
                paths: &paths,
            }
        };
        let spool = Mutex::new(MediaSpool::new(folder.join("pages.spool")));
        let prep_span = 0.70 - prep_base;
        let mut pages =
            prepare_comic_into_spool(comic_inputs, &img_options, Some(&spool), |stats| {
                let pct_note = if compress
                    && stats.source_bytes > 0
                    && stats.output_bytes < stats.source_bytes
                {
                    let saved =
                        ((stats.source_bytes - stats.output_bytes) * 100) / stats.source_bytes;
                    if saved >= 2 {
                        format!(" · {saved}% smaller")
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                };
                progress(
                    "converting",
                    &format!("Preparing page {} of {}{pct_note}", stats.done, stats.total),
                    prep_base + prep_span * (stats.done as f32 / stats.total.max(1) as f32),
                );
            })?;
        temp_extract_guard.cleanup();

        // Save a lightweight UI cover thumbnail + Kindle system/thumbnails sidecar (custom cover overrides page 0)
        let cover_path = folder.join("cover.jpg");
        let custom_cov_bytes = effective_custom_cover.and_then(|p| load_custom_cover_jpeg(p).ok());
        let cover_bytes = match custom_cov_bytes {
            Some(bytes) => bytes,
            None => pages[0].blob.read_bytes()?,
        };
        if save_cover_thumbnail_from_bytes(&cover_bytes, &cover_path).is_err() {
            fs::write(&cover_path, &cover_bytes)?;
        }
        img_src = Some(pages.iter().map(|p| p.source_bytes).sum());
        img_out = Some(pages.iter().map(|p| p.bytes).sum());

        let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
        let identity = Uuid::new_v5(&job_uuid, fingerprint.as_bytes()).to_string();
        let (eff_asin, eff_cde) = match normalized_asin.as_deref() {
            Some(a) => (a.to_owned(), "EBOK"),
            None => (
                Uuid::parse_str(&identity)
                    .unwrap_or(job_uuid)
                    .simple()
                    .to_string()
                    .to_uppercase(),
                "PDOC",
            ),
        };
        let sidecar_bundle =
            generate_sidecar_bundle("book", &eff_asin, eff_cde, Some(&cover_bytes), &[]);
        drop(cover_bytes);
        write_sidecar_bundle(folder, &sidecar_bundle);

        let mut page_annotations: Vec<ComicPageAnnotations> = (0..pages.len())
            .map(|i| ComicPageAnnotations {
                spread_side: comic_info.page_spread_sides.get(&i).copied(),
                ..Default::default()
            })
            .collect();
        if page_annotations.iter().all(|a| a.spread_side.is_none()) {
            page_annotations.clear();
        }
        let eff_series = if !job.series.trim().is_empty() {
            Some(job.series.trim().to_owned())
        } else {
            comic_info.series
        };
        let eff_series_pos = if !job.series_index.trim().is_empty() {
            Some(job.series_index.trim().to_owned())
        } else {
            comic_info.series_index
        };
        let facing = job.facing_pages && !job.webtoon_scroll;
        let comic_opts = ComicKfxOptions {
            panel_mode: job.panel_mode,
            facing_pages: facing,
            webtoon_scroll: job.webtoon_scroll,
            hdv_tiles: job.hdv_tiles,
            thumbnails: job.thumbnails,
            auto_crop: job.crop_margins,
            auto_contrast: job.auto_contrast,
            conditional_orientation: facing,
            page_annotations,
            extra_metadata: ComicExtraMetadata {
                language: comic_info.language,
                publisher: comic_info.publisher,
                description: comic_info.summary,
                issue_date: comic_info.issue_date,
                illustrator: comic_info.illustrator,
                series_name: eff_series,
                series_position: eff_series_pos,
                ..Default::default()
            },
            ..Default::default()
        };

        final_output = folder.join("book.kfx");
        pending = folder.join("book.pending.kfx");
        pending_guard = PendingFileGuard::new(pending.clone());
        let summary = write_comic_kfx_with_options(
            &mut pages,
            &pending,
            &job.title,
            &job.author,
            &job.direction,
            &identity,
            normalized_asin.as_deref(),
            &comic_opts,
            |msg, frac| {
                progress("converting", msg, 0.70 + 0.28 * frac.clamp(0.0, 1.0));
            },
        )?;
        drop(pages);
        drop(spool);
        result_hash = summary.content_hash;
        result_bytes = summary.bytes;
        result_pages = summary.pages;
        cover = Some(cover_path.to_string_lossy().into_owned());
    } else {
        let ext = source
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let custom_cov_bytes = effective_custom_cover.and_then(|p| load_custom_cover_jpeg(p).ok());
        let override_css = job.typography.build_override_css();
        let overrides = EpubCompileOverrides {
            series: (!job.series.trim().is_empty()).then_some(job.series.trim()),
            series_index: (!job.series_index.trim().is_empty()).then_some(job.series_index.trim()),
            custom_cover_jpeg: custom_cov_bytes.as_deref(),
            auto_generate_cover: job.auto_generate_covers,
            override_css: (!override_css.is_empty()).then_some(override_css.as_str()),
            auto_drop_caps: job.typography.drop_caps,
        };
        let mut updated_cover: Option<String> = None;
        if let Some(ref bytes) = custom_cov_bytes {
            let cov_path = folder.join("cover.jpg");
            if save_cover_thumbnail_from_bytes(bytes, &cov_path).is_ok() {
                updated_cover = Some(cov_path.to_string_lossy().into_owned());
            }
        }
        img_src = None;
        img_out = None;

        if detect_doc_format(&source).is_some() {
            final_output = folder.join("book.kfx");
            pending = folder.join("book.pending.kfx");
            pending_guard = PendingFileGuard::new(pending.clone());
            let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
            let identity = Uuid::new_v5(&job_uuid, fingerprint.as_bytes()).to_string();
            let (summary, sidecars) = compile_doc_to_kfx_with_overrides(
                &source,
                &pending,
                &job.title,
                &job.author,
                &identity,
                normalized_asin.as_deref(),
                &overrides,
                |msg, frac| {
                    progress("converting", msg, 0.03 + 0.94 * frac.clamp(0.0, 1.0));
                },
            )?;
            write_sidecar_bundle(folder, &sidecars);
            result_hash = summary.content_hash;
            result_bytes = summary.bytes;
            result_pages = summary.pages;
        } else {
            match ext.as_str() {
                "epub" => {
                    final_output = folder.join("book.kfx");
                    pending = folder.join("book.pending.kfx");
                    pending_guard = PendingFileGuard::new(pending.clone());
                    let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
                    let identity = Uuid::new_v5(&job_uuid, fingerprint.as_bytes()).to_string();
                    let (summary, sidecars) = compile_epub_to_kfx_with_overrides(
                        &source,
                        &pending,
                        &job.title,
                        &job.author,
                        &identity,
                        normalized_asin.as_deref(),
                        &overrides,
                        |msg, frac| {
                            progress("converting", msg, 0.03 + 0.94 * frac.clamp(0.0, 1.0));
                        },
                    )?;
                    write_sidecar_bundle(folder, &sidecars);
                    result_hash = summary.content_hash;
                    result_bytes = summary.bytes;
                    result_pages = summary.pages;
                }
                "pdf" => {
                    final_output = folder.join("book.kfx");
                    pending = folder.join("book.pending.kfx");
                    pending_guard = PendingFileGuard::new(pending.clone());
                    let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
                    let identity = Uuid::new_v5(&job_uuid, fingerprint.as_bytes()).to_string();
                    let reflow_result = if job.pdf_reflow {
                        compile_pdf_reflow_to_kfx_with_overrides(
                            &source,
                            &pending,
                            &job.title,
                            &job.author,
                            &identity,
                            normalized_asin.as_deref(),
                            &overrides,
                            |msg, frac| {
                                progress("converting", msg, 0.03 + 0.94 * frac.clamp(0.0, 1.0));
                            },
                        )
                        .ok()
                    } else {
                        None
                    };
                    if let Some((summary, sidecars)) = reflow_result {
                        write_sidecar_bundle(folder, &sidecars);
                        result_hash = summary.content_hash;
                        result_bytes = summary.bytes;
                        result_pages = summary.pages;
                    } else {
                        let summary = compile_pdf_to_kfx(
                            &source,
                            &pending,
                            &job.title,
                            &job.author,
                            &identity,
                            normalized_asin.as_deref(),
                            |msg, frac| {
                                progress("converting", msg, 0.03 + 0.94 * frac.clamp(0.0, 1.0));
                            },
                        )?;
                        let pdf_cov = custom_cov_bytes
                            .clone()
                            .or_else(|| extract_pdf_cover_jpeg(&source))
                            .or_else(|| {
                                job.auto_generate_covers
                                    .then(|| {
                                        generate_typographic_cover_jpeg(
                                            &job.title,
                                            &job.author,
                                            overrides.series,
                                        )
                                        .ok()
                                    })
                                    .flatten()
                            });
                        if let Some(ref cov_bytes) = pdf_cov {
                            let (eff_asin, eff_cde) = match normalized_asin.as_deref() {
                                Some(a) => (a.to_owned(), "EBOK"),
                                None => (
                                    Uuid::parse_str(&identity)
                                        .unwrap_or(job_uuid)
                                        .simple()
                                        .to_string()
                                        .to_uppercase(),
                                    "PDOC",
                                ),
                            };
                            let sidecars = generate_sidecar_bundle(
                                "book",
                                &eff_asin,
                                eff_cde,
                                Some(cov_bytes),
                                &[],
                            );
                            write_sidecar_bundle(folder, &sidecars);
                        }
                        result_hash = summary.content_hash;
                        result_bytes = summary.bytes;
                        result_pages = summary.pages;
                    }
                }
                "kfx" => {
                    progress("converting", "Checking KFX structure…", 0.25);
                    let (kfx_meta, kfx_cover) = KfxContainer::inspect_file(&source)?;
                    let cov_bytes = custom_cov_bytes
                        .as_deref()
                        .or_else(|| kfx_cover.as_ref().map(|(_, b)| b.as_slice()));
                    if let Some(cov_bytes) = cov_bytes
                        && !kfx_meta.asin.is_empty()
                    {
                        let cde = if kfx_meta.cde_content_type.is_empty() {
                            "PDOC"
                        } else {
                            &kfx_meta.cde_content_type
                        };
                        let sidecars = generate_sidecar_bundle(
                            "book",
                            &kfx_meta.asin,
                            cde,
                            Some(cov_bytes),
                            &[],
                        );
                        write_sidecar_bundle(folder, &sidecars);
                    }
                    final_output = folder.join("book.kfx");
                    pending = folder.join("book.pending.kfx");
                    pending_guard = PendingFileGuard::new(pending.clone());
                    progress("converting", "Staging KFX book…", 0.72);
                    result_bytes = fs::copy(&source, &pending)?;
                    result_hash = fingerprint.clone();
                    result_pages = 0;
                }
                "mobi" | "azw3" | "azw" | "prc" => {
                    progress("converting", "Checking DRM-free Kindle book…", 0.10);
                    verify_drm_free_mobi_file(&source)?;
                    let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
                    let identity = Uuid::new_v5(&job_uuid, fingerprint.as_bytes()).to_string();
                    let pending_kfx = folder.join("book.pending.kfx");
                    if let Ok((summary, sidecars)) = compile_mobi_to_kfx_with_overrides(
                        &source,
                        &pending_kfx,
                        &job.title,
                        &job.author,
                        &identity,
                        normalized_asin.as_deref(),
                        &overrides,
                        |msg, frac| {
                            progress("converting", msg, 0.12 + 0.85 * frac.clamp(0.0, 1.0));
                        },
                    ) {
                        write_sidecar_bundle(folder, &sidecars);
                        final_output = folder.join("book.kfx");
                        pending = pending_kfx;
                        pending_guard = PendingFileGuard::new(pending.clone());
                        result_hash = summary.content_hash;
                        result_bytes = summary.bytes;
                        result_pages = 0;
                    } else {
                        let _ = fs::remove_file(&pending_kfx);
                        final_output = folder.join(format!("book.{ext}"));
                        pending = folder.join(format!("book.pending.{ext}"));
                        pending_guard = PendingFileGuard::new(pending.clone());
                        progress("converting", "Staging Kindle book…", 0.72);
                        result_bytes = fs::copy(&source, &pending)?;
                        result_hash = fingerprint.clone();
                        result_pages = 0;
                    }
                }
                _ => bail!("Unsupported book format: .{ext}"),
            }
        }
        cover = updated_cover;
    }

    // Fast metadata-only check that source files didn't change mid-conversion (<1 ms)
    let current_paths = if source.is_dir() {
        image_paths(&source)?
    } else {
        vec![source.clone()]
    };
    let (after, _) = source_fingerprint(&current_paths, root, &settings_json)?;
    if after != fingerprint {
        bail!("The source changed while converting. Try again once the files stop changing.");
    }

    pending_guard.disarm();
    crate::platform::replace_file(&pending, &final_output)?;
    let elapsed_seconds = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
    let result = ConversionResult {
        output: crate::platform::clean_path(final_output)
            .to_string_lossy()
            .into_owned(),
        sha256: result_hash,
        bytes: result_bytes,
        pages: result_pages,
        validated: true,
        fingerprint,
        originals,
        title: job.title.clone(),
        elapsed_seconds,
        source_unchanged: true,
        cover,
        image_source_bytes: img_src,
        image_output_bytes: img_out,
        cached: false,
    };

    let tmp_manifest = manifest_path.with_extension("tmp");
    fs::write(&tmp_manifest, serde_json::to_vec_pretty(&result)?)?;
    crate::platform::replace_file(&tmp_manifest, &manifest_path)?;
    progress("ready", "Conversion ready", 1.0);
    Ok(result)
}

/// Export a converted `.kfx` (or `.mobi`/`.azw3`) book along with its matching `.sdr/`
/// (X-Ray & Word Wise sidecars) and lockscreen `thumbnail_*.jpg` into a user-chosen folder.
pub fn export_book_bundle(output_kfx: &Path, dest_dir: &Path, title: &str) -> Result<PathBuf> {
    if !output_kfx.is_file() {
        bail!("Convert this book first before exporting.");
    }
    fs::create_dir_all(dest_dir)
        .with_context(|| format!("Couldn't create export folder {}", dest_dir.display()))?;
    let slug = sanitize_export_stem(title);
    let ext = output_kfx
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("kfx");
    let dest_book = dest_dir.join(format!("{slug}.{ext}"));
    fs::copy(output_kfx, &dest_book)
        .with_context(|| format!("Couldn't export {}", dest_book.display()))?;

    if let Some(sidecars_dir) = output_kfx.parent().map(|p| p.join("sidecars"))
        && sidecars_dir.is_dir()
    {
        let sdr_dir = dest_dir.join(format!("{slug}.sdr"));
        let mut created_sdr = false;
        if let Ok(entries) = fs::read_dir(&sidecars_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if fname.starts_with("XRAY.") || fname.starts_with("LanguageLayer.") {
                    if !created_sdr {
                        let _ = fs::create_dir_all(&sdr_dir);
                        created_sdr = true;
                    }
                    let _ = fs::copy(&path, sdr_dir.join(fname));
                } else if fname.starts_with("thumbnail_") && fname.ends_with(".jpg") {
                    let _ = fs::copy(&path, dest_dir.join(fname));
                }
            }
        }
    }
    Ok(dest_book)
}

fn sanitize_export_stem(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim()
        .trim_matches('.')
        .to_owned();
    if cleaned.is_empty() {
        "Kindle Book".into()
    } else {
        cleaned.chars().take(120).collect()
    }
}

// ============================================================================
// Pure-Rust EPUB Metadata & Cover Inspector
// ============================================================================

struct ParsedBookMetadata {
    title: String,
    author: String,
    series: String,
    series_index: String,
    isbn: String,
    asin: String,
    direction: String,
    cover: Option<CoverData>,
}

const MAX_COPYRIGHT_SCAN_BYTES: u64 = 64 * 1024;

fn inspect_epub(path: &Path, fallback_title: &str) -> Result<ParsedBookMetadata> {
    let file = File::open(path)?;
    let mut archive = zip::ZipArchive::new(file).context("Couldn't open EPUB archive.")?;

    if archive.by_name("META-INF/encryption.xml").is_ok() {
        let mut enc_xml = String::new();
        let _ = archive
            .by_name("META-INF/encryption.xml")
            .map(|mut f| f.read_to_string(&mut enc_xml).ok());
        // Font obfuscation uses idpf/adobe font algorithms; real DRM encrypts content documents.
        if enc_xml.contains("EncryptedData")
            && !enc_xml.contains("http://www.idpf.org/2008/embedding")
            && !enc_xml.contains("http://ns.adobe.com/pdf/enc#RC")
        {
            bail!("DRM-protected books are not supported.");
        }
    }

    let mut container_xml = String::new();
    archive
        .by_name("META-INF/container.xml")
        .context("Invalid EPUB: missing META-INF/container.xml")?
        .read_to_string(&mut container_xml)?;

    let container_doc =
        roxmltree::Document::parse(&container_xml).context("Invalid EPUB container.xml")?;
    let opf_path = container_doc
        .descendants()
        .find(|n| n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))
        .ok_or_else(|| anyhow::anyhow!("Invalid EPUB: missing OPF rootfile path"))?
        .to_owned();

    let mut opf_xml = String::new();
    archive
        .by_name(&opf_path)
        .with_context(|| format!("Invalid EPUB: missing {opf_path}"))?
        .read_to_string(&mut opf_xml)?;

    let opf_doc = roxmltree::Document::parse(&opf_xml).context("Invalid EPUB OPF metadata")?;

    let mut title = String::new();
    let mut authors = Vec::new();
    let mut language = String::new();
    let mut isbn = String::new();
    let mut asin = String::new();
    let mut asin_explicit = false;
    let mut meta_cover_id: Option<String> = None;

    if let Some(meta_node) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "metadata")
    {
        for child in meta_node.children().filter(|n| n.is_element()) {
            match child.tag_name().name() {
                "title" if title.is_empty() => {
                    if let Some(t) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        title = t.to_owned();
                    }
                }
                "creator" => {
                    if let Some(a) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        authors.push(a.to_owned());
                    }
                }
                "language" if language.is_empty() => {
                    if let Some(l) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        language = l.to_ascii_lowercase();
                    }
                }
                "identifier" => {
                    if let Some(raw_id) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        let scheme = child
                            .attributes()
                            .find(|a| a.name() == "scheme")
                            .map(|a| a.value().to_ascii_lowercase())
                            .unwrap_or_default();
                        let id_attr = child
                            .attribute("id")
                            .map(str::to_ascii_lowercase)
                            .unwrap_or_default();

                        let raw_lower = raw_id.to_ascii_lowercase();
                        let explicit_asin = scheme.contains("asin")
                            || scheme.contains("amazon")
                            || id_attr.contains("asin")
                            || raw_lower.starts_with("amazon:")
                            || raw_lower.starts_with("mobi-asin:")
                            || raw_lower.starts_with("asin:");

                        if let Some(found) = normalize_asin(raw_id)
                            && (asin.is_empty() || (explicit_asin && !asin_explicit))
                        {
                            asin = found;
                            asin_explicit = explicit_asin;
                        }

                        if let Some(found_isbn) = normalize_isbn(raw_id)
                            && (isbn.is_empty() || (isbn.len() == 10 && found_isbn.len() == 13))
                        {
                            isbn = found_isbn;
                        }
                    }
                }
                "meta" => {
                    if child.attribute("name") == Some("cover")
                        && let Some(c) = child.attribute("content")
                    {
                        meta_cover_id = Some(c.to_owned());
                    }
                }
                _ => {}
            }
        }
    }

    let spine_node = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "spine");
    let spine_dir = spine_node
        .and_then(|s| s.attribute("page-progression-direction"))
        .map(|v| v.trim().to_ascii_lowercase());
    let direction = match spine_dir.as_deref() {
        Some("rtl") => "rtl".into(),
        Some("ltr") => "ltr".into(),
        _ if is_rtl_language(&language) => "rtl".into(),
        _ => "ltr".into(),
    };

    let mut manifest_by_id: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut cover_href: Option<String> = None;
    let mut fallback_cover_href: Option<String> = None;
    if let Some(manifest) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "manifest")
    {
        for item in manifest
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "item")
        {
            let props = item.attribute("properties").unwrap_or("");
            let id = item.attribute("id").unwrap_or("");
            let href = item.attribute("href").unwrap_or("");
            let media_type = item.attribute("media-type").unwrap_or("");
            if !id.is_empty() && !href.is_empty() {
                manifest_by_id.insert(id.to_owned(), href.to_owned());
            }
            let is_image = media_type.starts_with("image/");
            let is_cover_prop = props.split_whitespace().any(|p| p == "cover-image");
            let matches_meta_cover = cover_href.is_none()
                && meta_cover_id
                    .as_deref()
                    .is_some_and(|mc| mc == id || mc == href);
            if is_image && !href.is_empty() && (is_cover_prop || matches_meta_cover) {
                cover_href = Some(href.to_owned());
            }
            if fallback_cover_href.is_none()
                && is_image
                && (id.to_ascii_lowercase().contains("cover")
                    || href.to_ascii_lowercase().contains("cover"))
            {
                fallback_cover_href = Some(href.to_owned());
            }
        }
    }

    // Fallback: scan first few front-matter XHTML documents (copyright page) if ISBN is missing.
    if isbn.is_empty()
        && let Some(spine) = spine_node
    {
        for itemref in spine
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "itemref")
            .take(4)
        {
            let Some(idref) = itemref.attribute("idref") else {
                continue;
            };
            let Some(href) = manifest_by_id.get(idref) else {
                continue;
            };
            let resolved = resolve_zip_relative(&opf_path, href);
            let decoded = percent_decode(&resolved);
            let mut text = String::new();
            let read_ok = if let Ok(mut f) = archive.by_name(&resolved) {
                f.size() <= MAX_COPYRIGHT_SCAN_BYTES && f.read_to_string(&mut text).is_ok()
            } else if let Ok(mut f) = archive.by_name(&decoded) {
                f.size() <= MAX_COPYRIGHT_SCAN_BYTES && f.read_to_string(&mut text).is_ok()
            } else {
                false
            };
            if read_ok && let Some(found) = extract_isbn_from_text(&text) {
                isbn = found;
                break;
            }
        }
    }

    let cover = cover_href.or(fallback_cover_href).and_then(|href| {
        let resolved = resolve_zip_relative(&opf_path, &href);
        let decoded = percent_decode(&resolved);
        let mut buf = Vec::new();
        let ok = if let Ok(mut f) = archive.by_name(&resolved) {
            f.read_to_end(&mut buf).is_ok()
        } else if let Ok(mut f) = archive.by_name(&decoded) {
            f.read_to_end(&mut buf).is_ok()
        } else {
            false
        };
        if ok && !buf.is_empty() {
            Some((detect_image_ext(&buf), buf))
        } else {
            None
        }
    });

    let rich_meta = parse_opf_rich_metadata(&opf_doc);

    Ok(ParsedBookMetadata {
        title: if title.is_empty() {
            fallback_title.to_owned()
        } else {
            title
        },
        author: authors.join("; "),
        series: rich_meta.series_name.unwrap_or_default(),
        series_index: rich_meta.series_position.unwrap_or_default(),
        isbn,
        asin,
        direction,
        cover,
    })
}

// ============================================================================
// Manga vs Western Comic / Manhwa Reading-Direction Auto-Detection
// ============================================================================

const MAX_COMIC_INFO_BYTES: u64 = 1024 * 1024;
const MAX_INSPECT_SAMPLE_PIXELS: u64 = 40_000_000;

fn write_sidecar_bundle(folder: &Path, bundle: &KindleSidecarBundle) {
    let has_any = bundle.thumbnail_jpeg.is_some()
        || bundle.xray_bytes.is_some()
        || bundle.wordwise_bytes.is_some();
    if !has_any {
        return;
    }
    let dir = folder.join("sidecars");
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

#[derive(Default)]
struct ComicInfo {
    direction: Option<&'static str>,
    writer: Option<String>,
    series: Option<String>,
    series_index: Option<String>,
    isbn: Option<String>,
    asin: Option<String>,
    publisher: Option<String>,
    summary: Option<String>,
    issue_date: Option<String>,
    illustrator: Option<String>,
    language: Option<String>,
    page_spread_sides: std::collections::HashMap<usize, SpreadSide>,
}

fn is_rtl_language(lang: &str) -> bool {
    let base = lang.split(['-', '_']).next().unwrap_or("");
    matches!(
        base,
        "ja" | "jpn" | "ar" | "ara" | "he" | "heb" | "fa" | "ur"
    )
}

fn parse_comic_info_xml(raw: &str) -> ComicInfo {
    let Ok(doc) = roxmltree::Document::parse(raw) else {
        return ComicInfo::default();
    };
    let mut info = ComicInfo::default();
    let mut lang_dir: Option<&'static str> = None;
    let (mut year, mut month, mut day): (Option<u32>, Option<u32>, Option<u32>) =
        (None, None, None);

    for node in doc.descendants().filter(|n| n.is_element()) {
        if node.tag_name().name() == "Page"
            && let Some(idx) = node
                .attribute("Image")
                .and_then(|v| v.trim().parse::<usize>().ok())
        {
            if node
                .attribute("DoublePage")
                .is_some_and(|v| v.eq_ignore_ascii_case("true"))
            {
                info.page_spread_sides.insert(idx, SpreadSide::Center);
            } else if let Some(pt) = node.attribute("Type") {
                match pt.trim().to_ascii_lowercase().as_str() {
                    "doublepage" => {
                        info.page_spread_sides.insert(idx, SpreadSide::Center);
                    }
                    "frontcover" | "innercover" | "backcover" => {
                        info.page_spread_sides.insert(idx, SpreadSide::Single);
                    }
                    _ => {}
                }
            }
            continue;
        }
        let Some(text) = node.text().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        match node.tag_name().name() {
            "Manga" => match text.to_ascii_lowercase().as_str() {
                "yes" | "yesandrighttoleft" => info.direction = Some("rtl"),
                "no" => info.direction = Some("ltr"),
                _ => {}
            },
            "LanguageISO" => {
                let lower = text.to_ascii_lowercase();
                if info.language.is_none() {
                    info.language = Some(text.to_owned());
                }
                if is_rtl_language(&lower) {
                    lang_dir = Some("rtl");
                } else if matches!(lower.split(['-', '_']).next(), Some("ko" | "kor")) {
                    lang_dir = Some("ltr");
                }
            }
            "Writer" if info.writer.is_none() => {
                info.writer = Some(text.to_owned());
            }
            "Series" if info.series.is_none() => {
                info.series = Some(text.to_owned());
            }
            "Number" | "Volume" if info.series_index.is_none() => {
                info.series_index = Some(text.to_owned());
            }
            "Publisher" if info.publisher.is_none() => {
                info.publisher = Some(text.to_owned());
            }
            "Summary" if info.summary.is_none() => {
                info.summary = Some(text.to_owned());
            }
            "Penciller" | "Inker" | "CoverArtist" if info.illustrator.is_none() => {
                info.illustrator = Some(text.to_owned());
            }
            "Year" => year = text.parse::<u32>().ok(),
            "Month" => month = text.parse::<u32>().ok(),
            "Day" => day = text.parse::<u32>().ok(),
            "GTIN" if info.isbn.is_none() => {
                info.isbn = normalize_isbn(text);
            }
            "Web" if info.asin.is_none() => {
                for token in text.split_whitespace() {
                    if let Some(found) = extract_asin_from_url(token) {
                        info.asin = Some(found);
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(y) = year {
        info.issue_date = Some(match (month, day) {
            (Some(m), Some(d)) => format!("{y:04}-{m:02}-{d:02}"),
            (Some(m), None) => format!("{y:04}-{m:02}"),
            _ => format!("{y:04}"),
        });
    }
    if info.direction.is_none() {
        info.direction = lang_dir;
    }
    info
}

fn read_comic_info_folder(folder: &Path) -> ComicInfo {
    let Ok(entries) = fs::read_dir(folder) else {
        return ComicInfo::default();
    };
    let xml_path = entries.flatten().map(|e| e.path()).find(|p| {
        p.is_file()
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("ComicInfo.xml"))
    });
    let Some(xml_path) = xml_path else {
        return ComicInfo::default();
    };
    if fs::metadata(&xml_path)
        .map(|m| m.len() > MAX_COMIC_INFO_BYTES)
        .unwrap_or(true)
    {
        return ComicInfo::default();
    }
    fs::read_to_string(&xml_path)
        .map(|raw| parse_comic_info_xml(&raw))
        .unwrap_or_default()
}

fn read_comic_info_cbz(cbz_path: &Path) -> ComicInfo {
    let Ok(file) = File::open(cbz_path) else {
        return ComicInfo::default();
    };
    let Ok(mut archive) = zip::ZipArchive::new(file) else {
        return ComicInfo::default();
    };
    let mut xml_name = None;
    for i in 0..archive.len() {
        let Ok(entry) = archive.by_index(i) else {
            continue;
        };
        if entry.is_dir() || entry.size() > MAX_COMIC_INFO_BYTES {
            continue;
        }
        let Ok(raw_name) = entry.name() else {
            continue;
        };
        let norm = raw_name.replace('\\', "/");
        if norm
            .rsplit('/')
            .next()
            .is_some_and(|f| f.eq_ignore_ascii_case("ComicInfo.xml"))
        {
            xml_name = Some(raw_name.into_owned());
            break;
        }
    }
    let Some(name) = xml_name else {
        return ComicInfo::default();
    };
    let Ok(mut entry) = archive.by_name(&name) else {
        return ComicInfo::default();
    };
    let mut raw = String::new();
    if entry.read_to_string(&mut raw).is_ok() {
        parse_comic_info_xml(&raw)
    } else {
        ComicInfo::default()
    }
}

fn contains_ascii_phrase(haystack: &str, phrase: &str) -> bool {
    let bytes = haystack.as_bytes();
    let needle = phrase.as_bytes();
    if needle.is_empty() || needle.len() > bytes.len() {
        return false;
    }
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(phrase) {
        let pos = start + rel;
        let before_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
        let after = pos + needle.len();
        let after_ok = after == bytes.len() || !bytes[after].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

fn contains_japanese_kana(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c, '\u{3040}'..='\u{309F}' | '\u{30A0}'..='\u{30FF}'))
}

fn contains_korean_hangul(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c, '\u{AC00}'..='\u{D7AF}' | '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}'))
}

fn has_western_issue_pattern(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'#' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            return true;
        }
    }
    contains_ascii_phrase(lower, "issue")
}

fn detect_comic_direction_folder(
    folder: &Path,
    pages: &[PathBuf],
    comic_info: &ComicInfo,
) -> String {
    let filenames: Vec<String> = pages
        .iter()
        .take(16)
        .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned))
        .collect();
    detect_comic_direction_common(folder, pages.len(), &filenames, comic_info, |idx| {
        fs::read(&pages[idx]).ok()
    })
}

fn detect_comic_direction_cbz(
    cbz_path: &Path,
    entries: &[String],
    comic_info: &ComicInfo,
) -> String {
    let filenames: Vec<String> = entries
        .iter()
        .take(16)
        .map(|e| e.replace('\\', "/"))
        .collect();
    let mut archive = File::open(cbz_path)
        .ok()
        .and_then(|f| zip::ZipArchive::new(f).ok());
    detect_comic_direction_common(cbz_path, entries.len(), &filenames, comic_info, |idx| {
        let arch = archive.as_mut()?;
        let mut entry = arch.by_name(&entries[idx]).ok()?;
        let mut buf = Vec::with_capacity(entry.size().min(32 * 1024 * 1024) as usize);
        entry.read_to_end(&mut buf).ok()?;
        Some(buf)
    })
}

fn detect_comic_direction_common<F>(
    source: &Path,
    page_count: usize,
    sample_filenames: &[String],
    comic_info: &ComicInfo,
    mut load_page_bytes: F,
) -> String
where
    F: FnMut(usize) -> Option<Vec<u8>>,
{
    // Tier 1: Explicit ComicInfo.xml metadata
    if let Some(dir) = comic_info.direction {
        return dir.into();
    }

    // Collect source name (stem for CBZ, dir name for folder) + immediate parent folder name
    let mut path_labels = Vec::new();
    let own_name = if source.is_file() {
        source.file_stem()
    } else {
        source.file_name()
    };
    if let Some(name) = own_name.and_then(|n| n.to_str()) {
        path_labels.push(name.to_owned());
    }
    if let Some(parent) = source
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
    {
        path_labels.push(parent.to_owned());
    }
    let joined_lower = path_labels.join(" ").to_ascii_lowercase();

    // Tier 2a: Explicit RTL / LTR overrides in folder or parent name
    const EXPLICIT_RTL: &[&str] = &["rtl", "right-to-left", "right to left"];
    const EXPLICIT_LTR: &[&str] = &["ltr", "left-to-right", "left to right"];
    let explicit_rtl = EXPLICIT_RTL
        .iter()
        .any(|p| contains_ascii_phrase(&joined_lower, p));
    let explicit_ltr = EXPLICIT_LTR
        .iter()
        .any(|p| contains_ascii_phrase(&joined_lower, p));
    if explicit_rtl && !explicit_ltr {
        return "rtl".into();
    }
    if explicit_ltr && !explicit_rtl {
        return "ltr".into();
    }

    // Tier 2b: Strong manga vs western/manhwa keywords
    const STRONG_MANGA: &[&str] = &[
        "manga",
        "tankobon",
        "tankoubon",
        "doujin",
        "doujinshi",
        "shonen",
        "shounen",
        "shojo",
        "shoujo",
        "seinen",
        "josei",
        "isekai",
        "kodansha",
        "shueisha",
        "shogakukan",
        "hakusensha",
        "kadokawa",
        "viz",
        "yen press",
        "seven seas",
        "tokyopop",
        "danke-empire",
        "jpn",
    ];
    const STRONG_LTR: &[&str] = &[
        "manhwa",
        "webtoon",
        "webtoons",
        "manhua",
        "western",
        "marvel",
        "dc comics",
        "image comics",
        "vertigo",
        "idw",
        "boom studios",
        "dynamite",
        "valiant",
        "archie",
        "franco-belge",
        "graphic novel",
        "graphic novels",
    ];
    let strong_manga = STRONG_MANGA
        .iter()
        .any(|p| contains_ascii_phrase(&joined_lower, p));
    let strong_ltr = STRONG_LTR
        .iter()
        .any(|p| contains_ascii_phrase(&joined_lower, p));
    if strong_manga && !strong_ltr {
        return "rtl".into();
    }
    if strong_ltr && !strong_manga {
        return "ltr".into();
    }

    // Tier 2c: Japanese Kana (RTL) vs Korean Hangul (LTR) in folder or page filenames
    let mut script_samples: Vec<&str> = path_labels.iter().map(String::as_str).collect();
    for name in sample_filenames {
        script_samples.push(name.as_str());
    }
    if script_samples.iter().any(|s| contains_japanese_kana(s)) {
        return "rtl".into();
    }
    if script_samples.iter().any(|s| contains_korean_hangul(s)) {
        return "ltr".into();
    }

    // Weak path tie-breakers for B&W western comics (e.g. Comics/The Walking Dead #001)
    let has_comics_label = contains_ascii_phrase(&joined_lower, "comics")
        || contains_ascii_phrase(&joined_lower, "comic");
    let has_issue_tag = path_labels
        .first()
        .is_some_and(|s| has_western_issue_pattern(&s.to_ascii_lowercase()));

    // Tier 3: Visual sampling of up to 7 evenly spaced interior pages
    let start = if page_count >= 10 {
        3
    } else if page_count >= 4 {
        1
    } else {
        0
    };
    let end = if page_count >= 8 {
        page_count - 1
    } else {
        page_count
    };
    let interior_len = end.max(start + 1).min(page_count).saturating_sub(start);
    let sample_count = interior_len.min(7);
    let mut sampled_webtoon = 0usize;
    let mut sampled_dims = 0usize;
    let mut bw_pages = 0usize;
    let mut color_pages = 0usize;

    for i in 0..sample_count {
        let rel_idx = if sample_count <= 1 {
            0
        } else {
            i * (interior_len - 1) / (sample_count - 1)
        };
        let Some(bytes) = load_page_bytes(start + rel_idx) else {
            continue;
        };
        let Ok(reader) = ImageReader::new(Cursor::new(&bytes)).with_guessed_format() else {
            continue;
        };
        let Ok(decoder) = reader.into_decoder() else {
            continue;
        };
        let (w, h) = decoder.dimensions();
        if w == 0 || h == 0 {
            continue;
        }
        sampled_dims += 1;
        if (h as f32) / (w as f32) >= 2.0 {
            sampled_webtoon += 1;
        }
        if matches!(
            decoder.color_type(),
            ImgColorType::L8 | ImgColorType::La8 | ImgColorType::L16 | ImgColorType::La16
        ) {
            bw_pages += 1;
            continue;
        }
        if (w as u64).saturating_mul(h as u64) > MAX_INSPECT_SAMPLE_PIXELS {
            continue;
        }
        if let Ok(img) = DynamicImage::from_decoder(decoder) {
            let rgb = into_flatten_to_rgb(img);
            if is_bw_page(&rgb) {
                bw_pages += 1;
            } else {
                color_pages += 1;
            }
        }
    }

    // Vertical strip webtoons / manhwa are always LTR
    if sampled_dims > 0 && sampled_webtoon * 2 >= sampled_dims {
        return "ltr".into();
    }

    let color_checked = bw_pages + color_pages;
    if color_checked > 0 {
        if bw_pages * 2 >= color_checked {
            if has_comics_label && has_issue_tag {
                return "ltr".into();
            }
            return "rtl".into();
        }
        return "ltr".into();
    }

    if has_comics_label || has_issue_tag {
        "ltr".into()
    } else {
        "rtl".into()
    }
}

pub(crate) fn resolve_zip_relative(base_file: &str, href: &str) -> String {
    let clean_href = href.split('#').next().unwrap_or(href);
    let mut parts: Vec<&str> = base_file
        .rsplit_once('/')
        .map(|(dir, _)| dir.split('/').filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    for seg in clean_href.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

pub(crate) fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn detect_image_ext(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if bytes.starts_with(b"GIF8") {
        "gif"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else {
        "jpg"
    }
}

// ============================================================================
// Pure-Rust O(1)-RAM MOBI / AZW3 (PalmDB + MOBI + EXTH) Inspector
// ============================================================================

const MAX_MOBI_RECORD_READ: u64 = 64 * 1024 * 1024;

struct PdbHeaderInfo {
    pdb_name: String,
    records: Vec<(u64, u64)>,
}

fn read_pdb_header(file: &mut File) -> Result<PdbHeaderInfo> {
    let file_len = file.metadata()?.len();
    if file_len < 78 {
        bail!("File is too short to be a MOBI/AZW3 book.");
    }
    let mut header = [0u8; 78];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut header)?;

    let pdb_name = header[0..32]
        .split(|&b| b == 0)
        .next()
        .map(|s| String::from_utf8_lossy(s).trim().to_owned())
        .unwrap_or_default();

    let num_records = u16::from_be_bytes([header[76], header[77]]) as usize;
    let table_bytes = (num_records as u64) * 8;
    if num_records == 0 || 78 + table_bytes > file_len {
        bail!("Invalid MOBI/AZW3 PalmDB record table.");
    }

    let mut table = vec![0u8; num_records * 8];
    file.read_exact(&mut table)?;
    let mut offsets = Vec::with_capacity(num_records);
    for i in 0..num_records {
        let base = i * 8;
        let off = u32::from_be_bytes(table[base..base + 4].try_into().unwrap()) as u64;
        offsets.push(off);
    }

    let mut records = Vec::with_capacity(num_records);
    for i in 0..num_records {
        let start = offsets[i];
        let end = if i + 1 < num_records {
            offsets[i + 1]
        } else {
            file_len
        };
        if start > end || end > file_len {
            bail!("Corrupt MOBI/AZW3 record offsets.");
        }
        records.push((start, end));
    }
    Ok(PdbHeaderInfo { pdb_name, records })
}

fn read_pdb_record(file: &mut File, range: (u64, u64)) -> Result<Vec<u8>> {
    let len = range.1.saturating_sub(range.0);
    if len > MAX_MOBI_RECORD_READ {
        bail!("MOBI/AZW3 record is unexpectedly large ({len} bytes).");
    }
    let mut buf = vec![0u8; len as usize];
    file.seek(SeekFrom::Start(range.0))?;
    file.read_exact(&mut buf)?;
    Ok(buf)
}

fn verify_drm_free_mobi_file(path: &Path) -> Result<()> {
    let mut file = File::open(path)?;
    let pdb = read_pdb_header(&mut file)?;
    let rec0 = read_pdb_record(&mut file, pdb.records[0])?;
    if rec0.len() < 32 || &rec0[16..20] != b"MOBI" {
        bail!("Invalid MOBI/AZW3 header.");
    }
    let encryption = u16::from_be_bytes([rec0[12], rec0[13]]);
    if encryption != 0 {
        bail!("DRM-protected books are not supported.");
    }
    Ok(())
}

fn inspect_mobi(path: &Path, fallback_title: &str) -> Result<ParsedBookMetadata> {
    let mut file = File::open(path)?;
    let pdb = read_pdb_header(&mut file)?;
    let rec0 = read_pdb_record(&mut file, pdb.records[0])?;
    if rec0.len() < 32 || &rec0[16..20] != b"MOBI" {
        bail!("Invalid MOBI/AZW3 header.");
    }
    let encryption = u16::from_be_bytes([rec0[12], rec0[13]]);
    if encryption != 0 {
        bail!("DRM-protected books are not supported.");
    }

    let mobi_hdr_len = u32::from_be_bytes(rec0[20..24].try_into().unwrap()) as usize;
    let mut title = String::new();
    let mut authors = Vec::new();
    let mut isbn = String::new();
    let mut asin = String::new();
    let mut cover_offset: Option<u32> = None;

    if rec0.len() >= 92 {
        let fn_off = u32::from_be_bytes(rec0[84..88].try_into().unwrap()) as usize;
        let fn_len = u32::from_be_bytes(rec0[88..92].try_into().unwrap()) as usize;
        if fn_len > 0 && fn_off.saturating_add(fn_len) <= rec0.len() {
            title = String::from_utf8_lossy(&rec0[fn_off..fn_off + fn_len])
                .trim()
                .to_owned();
        }
    }

    let first_image_index = if rec0.len() >= 112 {
        u32::from_be_bytes(rec0[108..112].try_into().unwrap())
    } else {
        u32::MAX
    };

    // Parse EXTH header if flag bit 0x40 is set (at offset 128)
    let exth_flags = if rec0.len() >= 132 {
        u32::from_be_bytes(rec0[128..132].try_into().unwrap())
    } else {
        0
    };
    let exth_start = 16usize.saturating_add(mobi_hdr_len);
    if exth_flags & 0x40 != 0
        && exth_start.saturating_add(12) <= rec0.len()
        && &rec0[exth_start..exth_start + 4] == b"EXTH"
    {
        let count =
            u32::from_be_bytes(rec0[exth_start + 8..exth_start + 12].try_into().unwrap()) as usize;
        let mut pos = exth_start + 12;
        for _ in 0..count {
            if pos + 8 > rec0.len() {
                break;
            }
            let rtype = u32::from_be_bytes(rec0[pos..pos + 4].try_into().unwrap());
            let rlen = u32::from_be_bytes(rec0[pos + 4..pos + 8].try_into().unwrap()) as usize;
            if rlen < 8 || pos.saturating_add(rlen) > rec0.len() {
                break;
            }
            let payload = &rec0[pos + 8..pos + rlen];
            match rtype {
                100 => {
                    let a = String::from_utf8_lossy(payload).trim().to_owned();
                    if !a.is_empty() {
                        authors.push(a);
                    }
                }
                104 if isbn.is_empty() => {
                    let raw = String::from_utf8_lossy(payload);
                    if let Some(found) = normalize_isbn(&raw) {
                        isbn = found;
                    }
                }
                113 | 504 if asin.is_empty() => {
                    let raw = String::from_utf8_lossy(payload);
                    if let Some(found) = normalize_asin(&raw) {
                        asin = found;
                    }
                }
                201 if payload.len() >= 4 => {
                    cover_offset = Some(u32::from_be_bytes(payload[0..4].try_into().unwrap()));
                }
                503 => {
                    let t = String::from_utf8_lossy(payload).trim().to_owned();
                    if !t.is_empty() {
                        title = t;
                    }
                }
                _ => {}
            }
            pos += rlen;
        }
    }

    if title.is_empty() {
        title = if pdb.pdb_name.is_empty() {
            fallback_title.to_owned()
        } else {
            pdb.pdb_name
        };
    }

    let cover = cover_offset.and_then(|off| {
        let rec_idx = first_image_index.checked_add(off)? as usize;
        let &range = pdb.records.get(rec_idx)?;
        let bytes = read_pdb_record(&mut file, range).ok()?;
        if bytes.len() > 16 {
            Some((detect_image_ext(&bytes), bytes))
        } else {
            None
        }
    });

    Ok(ParsedBookMetadata {
        title,
        author: authors.join("; "),
        series: String::new(),
        series_index: String::new(),
        isbn,
        asin,
        direction: "ltr".into(),
        cover,
    })
}

fn inspect_kfx(path: &Path, fallback_title: &str) -> Result<ParsedBookMetadata> {
    let (meta, cover) = KfxContainer::inspect_file(path)?;
    let title = if meta.title.is_empty() {
        fallback_title.to_owned()
    } else {
        meta.title
    };
    let author = meta.authors.join("; ");
    let asin = normalize_asin(&meta.asin).unwrap_or_default();
    Ok(ParsedBookMetadata {
        title,
        author,
        series: String::new(),
        series_index: String::new(),
        isbn: String::new(),
        asin,
        direction: "ltr".into(),
        cover,
    })
}
