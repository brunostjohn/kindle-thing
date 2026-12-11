//! Conversion orchestration: fingerprinting, cache reuse, atomic staging, and manifest persistence.

use super::{
    comic_info::{
        comic_dir_fingerprint_paths, comic_dir_fingerprint_paths_from, file_fingerprint_paths,
    },
    convert_comic::convert_comic_source,
    convert_doc::convert_non_comic_source,
    cover::{write_sidecar_bundle, write_sidecar_bundle_to_dir},
};
use anyhow::{Context, Result, bail};
use kt_core::{
    fs_util::{TempFileGuard, clean_path, replace_file},
    model::ConvertJob,
};
use kt_kfx::kfx::is_valid_pdoc_id;
use kt_media::images::{
    OriginalRecord, check_cancelled, image_paths, is_comic_source, is_pdf_path,
    save_cover_thumbnail_from_bytes, source_fingerprint,
};
use kt_metadata::normalize_asin;
use kt_online::calibre::{is_calibre_book_folder, parse_calibre_book_folder};
use kt_sidecars::KindleSidecarBundle;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::Read as _,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{Instant, UNIX_EPOCH},
};

/// An additional Kindle-safe `.kfx` volume emitted when a huge comic (`> 2 GiB`) is automatically
/// partitioned into multiple volumes so every file opens cleanly on 32-bit Kindle firmware.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ConvertedVolume {
    pub output: String,
    pub sha256: String,
    pub bytes: u64,
    pub pages: usize,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidecars_dir: Option<String>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_volumes: Vec<ConvertedVolume>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_notice: Option<String>,
    #[serde(skip)]
    pub cached: bool,
}

impl ConversionResult {
    /// Total converted bytes across Part 1 and any auto-split companion volumes.
    pub fn total_bytes(&self) -> u64 {
        self.bytes
            .saturating_add(self.extra_volumes.iter().map(|v| v.bytes).sum::<u64>())
    }

    /// Total number of converted output volumes (`1` normally, `> 1` when auto-split).
    pub fn volume_count(&self) -> usize {
        1 + self.extra_volumes.len()
    }
}

pub(super) struct PendingExtraVolume {
    pub(super) final_output: PathBuf,
    pub(super) pending: PathBuf,
    pub(super) pending_guard: TempFileGuard,
    pub(super) sha256: String,
    pub(super) bytes: u64,
    pub(super) pages: usize,
    pub(super) title: String,
    pub(super) sidecars_dir: PathBuf,
    pub(super) sidecars: KindleSidecarBundle,
}

pub(super) struct ConvertContext<'a> {
    pub(super) job: &'a ConvertJob,
    pub(super) source: &'a Path,
    pub(super) folder: &'a Path,
    pub(super) fingerprint: &'a str,
    pub(super) normalized_asin: Option<&'a str>,
    pub(super) effective_custom_cover: Option<&'a Path>,
    pub(super) cancel: Option<&'a AtomicBool>,
}

pub(super) struct ConversionOutcome {
    pub(super) final_output: PathBuf,
    pub(super) pending: PathBuf,
    pub(super) pending_guard: TempFileGuard,
    pub(super) result_hash: String,
    pub(super) result_bytes: u64,
    pub(super) result_pages: usize,
    pub(super) result_title: String,
    pub(super) cover: Option<String>,
    pub(super) img_src: Option<u64>,
    pub(super) img_out: Option<u64>,
    pub(super) pending_cover_bytes: Option<Vec<u8>>,
    pub(super) pending_ui_cover_jpeg: Option<Vec<u8>>,
    pub(super) pending_sidecars: Option<KindleSidecarBundle>,
    pub(super) pending_extra_volumes: Vec<PendingExtraVolume>,
    pub(super) split_notice: Option<String>,
}

#[derive(Serialize)]
struct ConversionFingerprintSettings<'a> {
    asin: &'a str,
    author: &'a str,
    author_sort: &'a str,
    auto_contrast: bool,
    auto_deskew: bool,
    auto_generate_covers: bool,
    auto_stitch_spreads: bool,
    clean_scans: bool,
    color_profile: &'a str,
    comic_ai_model: &'a str,
    comic_gamma_pct: u16,
    comic_sharpen: &'a str,
    comic_upscale: &'a str,
    compress: bool,
    crop_margins: bool,
    custom_cover: &'a str,
    description: &'a str,
    direction: &'a str,
    engine_version: u32,
    facing_pages: bool,
    four_bit_png: bool,
    generate_wordwise: bool,
    generate_xray: bool,
    hdv_tiles: bool,
    ink_weight: &'a str,
    kindle_model: &'a str,
    language: &'a str,
    local_contrast: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_kfx_bytes: Option<u64>,
    one_bit_bw: bool,
    panel_mode: &'a str,
    pdf_comic: bool,
    pdf_reflow: bool,
    pub_date: &'a str,
    publisher: &'a str,
    rainbow_eraser: bool,
    series: &'a str,
    series_index: &'a str,
    series_title_format: &'a str,
    slice_webtoons: bool,
    smart_bw_compression: bool,
    smart_compression_profile: &'a str,
    sort_title: &'a str,
    spread_mode: &'a str,
    tags: &'a [String],
    thumbnails: bool,
    title: &'a str,
    trim_leading_pages: usize,
    trim_trailing_pages: usize,
    typography: &'a str,
    webtoon_scroll: bool,
    wordwise_difficulty: u8,
}

fn build_settings_json(
    job: &ConvertJob,
    normalized_asin: Option<&str>,
    effective_custom_cover: Option<&Path>,
) -> Result<String> {
    let custom_cover_sig = effective_custom_cover.map(|p| {
        let meta = fs::metadata(p).ok();
        let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let mtime = meta
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{}:{len}:{mtime}", p.display())
    });
    let typography_fp = job.typography.fingerprint();
    let settings = ConversionFingerprintSettings {
        asin: normalized_asin.unwrap_or(""),
        author: &job.author,
        author_sort: &job.author_sort,
        auto_contrast: job.auto_contrast,
        auto_deskew: job.auto_deskew,
        auto_generate_covers: job.auto_generate_covers,
        auto_stitch_spreads: job.auto_stitch_spreads,
        clean_scans: job.clean_scans,
        color_profile: job.color_profile.as_str(),
        comic_ai_model: job.comic_ai_model.as_str(),
        comic_gamma_pct: job.comic_gamma_pct,
        comic_sharpen: job.comic_sharpen.as_str(),
        comic_upscale: job.comic_upscale.as_str(),
        compress: job.compress,
        crop_margins: job.crop_margins,
        custom_cover: custom_cover_sig.as_deref().unwrap_or(""),
        description: &job.description,
        direction: &job.direction,
        engine_version: 16,
        facing_pages: job.facing_pages,
        four_bit_png: job.four_bit_png,
        generate_wordwise: job.generate_wordwise,
        generate_xray: job.generate_xray,
        hdv_tiles: job.hdv_tiles,
        ink_weight: job.ink_weight.as_str(),
        kindle_model: job.kindle_model.as_str(),
        language: &job.language,
        local_contrast: job.local_contrast,
        max_kfx_bytes: job.max_kfx_bytes,
        one_bit_bw: job.one_bit_bw,
        panel_mode: job.panel_mode.as_str(),
        pdf_comic: job.pdf_comic,
        pdf_reflow: job.pdf_reflow,
        pub_date: &job.pub_date,
        publisher: &job.publisher,
        rainbow_eraser: job.rainbow_eraser,
        series: &job.series,
        series_index: &job.series_index,
        series_title_format: job.series_title_format.as_str(),
        slice_webtoons: job.slice_webtoons,
        smart_bw_compression: job.smart_bw_compression,
        smart_compression_profile: job.smart_compression_profile.as_str(),
        sort_title: &job.sort_title,
        spread_mode: job.spread_mode.as_str(),
        tags: &job.tags,
        thumbnails: job.thumbnails,
        title: &job.title,
        trim_leading_pages: job.trim_leading_pages,
        trim_trailing_pages: job.trim_trailing_pages,
        typography: &typography_fp,
        webtoon_scroll: job.webtoon_scroll,
        wordwise_difficulty: job.wordwise_difficulty,
    };
    Ok(serde_json::to_string(&settings)?)
}

fn try_load_cached_manifest(manifest_path: &Path, fingerprint: &str) -> Option<ConversionResult> {
    let raw = fs::read_to_string(manifest_path).ok()?;
    let mut manifest = serde_json::from_str::<ConversionResult>(&raw).ok()?;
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
    let extra_ok = manifest.extra_volumes.iter().all(|v| {
        let p = Path::new(&v.output);
        fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == v.bytes && m.len() > 0)
    });
    if manifest.fingerprint == fingerprint && size_ok && magic_ok && extra_ok {
        manifest.cached = true;
        Some(manifest)
    } else {
        None
    }
}

fn prune_stale_split_artifacts(
    folder: &Path,
    keep_part_files: &[PathBuf],
    keep_sidecar_dirs: &[PathBuf],
) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with("part-") && name.ends_with(".kfx") && !keep_part_files.contains(&path) {
            let _ = fs::remove_file(&path);
        } else if name.starts_with("sidecars_part_") && !keep_sidecar_dirs.contains(&path) {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

pub fn convert<F>(job: &ConvertJob, folder: &Path, progress: F) -> Result<ConversionResult>
where
    F: FnMut(&str, &str, f32),
{
    convert_cancellable(job, folder, None, progress)
}

pub fn convert_cancellable<F>(
    job: &ConvertJob,
    folder: &Path,
    cancel: Option<&AtomicBool>,
    mut raw_progress: F,
) -> Result<ConversionResult>
where
    F: FnMut(&str, &str, f32),
{
    check_cancelled(cancel)?;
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
    let normalized_asin = normalize_asin(&job.asin).or_else(|| {
        let trimmed = job.asin.trim().to_ascii_uppercase();
        is_valid_pdoc_id(&trimmed).then_some(trimmed)
    });
    let settings_json =
        build_settings_json(job, normalized_asin.as_deref(), effective_custom_cover)?;

    progress("converting", "Scanning original files…", 0.01);
    let folder_image_paths = if source.is_dir() {
        image_paths(&source)?
    } else {
        Vec::new()
    };
    let (paths, root) = if source.is_dir() {
        (
            comic_dir_fingerprint_paths_from(&source, &folder_image_paths),
            source.as_path(),
        )
    } else {
        (
            file_fingerprint_paths(&source),
            source.parent().unwrap_or(Path::new("/")),
        )
    };
    let (fingerprint, originals) = source_fingerprint(&paths, root, &settings_json)?;
    check_cancelled(cancel)?;

    let manifest_path = folder.join("manifest.json");
    if let Some(manifest) = try_load_cached_manifest(&manifest_path, &fingerprint) {
        progress("ready", "Using already converted book", 1.0);
        return Ok(manifest);
    }

    check_cancelled(cancel)?;
    let started = Instant::now();
    let ctx = ConvertContext {
        job,
        source: &source,
        folder,
        fingerprint: &fingerprint,
        normalized_asin: normalized_asin.as_deref(),
        effective_custom_cover,
        cancel,
    };

    let is_pdf_comic = is_pdf_path(&source) && job.pdf_comic;
    let treat_as_comic = is_comic_source(&source) || is_pdf_comic;
    let mut outcome = if treat_as_comic {
        convert_comic_source(&ctx, is_pdf_comic, &folder_image_paths, &mut progress)?
    } else {
        convert_non_comic_source(&ctx, &mut progress)?
    };

    // Fast metadata-only check that source files didn't change mid-conversion (<1 ms)
    let current_paths = if source.is_dir() {
        comic_dir_fingerprint_paths(&source)?
    } else {
        file_fingerprint_paths(&source)
    };
    let (after, _) = source_fingerprint(&current_paths, root, &settings_json)?;
    if after != fingerprint {
        bail!("The source changed while converting. Try again once the files stop changing.");
    }

    check_cancelled(cancel)?;
    progress("converting", "Finalizing book & sidecars…", 0.99);
    replace_file(&outcome.pending, &outcome.final_output)?;
    outcome.pending_guard.disarm();

    let mut committed_extras: Vec<ConvertedVolume> =
        Vec::with_capacity(outcome.pending_extra_volumes.len());
    let mut keep_part_files: Vec<PathBuf> = Vec::with_capacity(outcome.pending_extra_volumes.len());
    let mut keep_sidecar_dirs: Vec<PathBuf> =
        Vec::with_capacity(outcome.pending_extra_volumes.len());
    for mut extra in outcome.pending_extra_volumes {
        replace_file(&extra.pending, &extra.final_output)?;
        extra.pending_guard.disarm();
        write_sidecar_bundle_to_dir(&extra.sidecars_dir, &extra.sidecars);
        keep_part_files.push(extra.final_output.clone());
        keep_sidecar_dirs.push(extra.sidecars_dir.clone());
        committed_extras.push(ConvertedVolume {
            output: clean_path(extra.final_output)
                .to_string_lossy()
                .into_owned(),
            sha256: extra.sha256,
            bytes: extra.bytes,
            pages: extra.pages,
            title: extra.title,
            sidecars_dir: extra.sidecars_dir.is_dir().then(|| {
                clean_path(extra.sidecars_dir)
                    .to_string_lossy()
                    .into_owned()
            }),
        });
    }
    prune_stale_split_artifacts(folder, &keep_part_files, &keep_sidecar_dirs);

    // Commit cover thumbnail & sidecars ONLY after the new book output is atomically in place.
    if let Some(ui_jpeg) = outcome.pending_ui_cover_jpeg {
        let cov_path = folder.join("cover.jpg");
        let tmp = cov_path.with_extension("thumb.tmp");
        if fs::write(&tmp, &ui_jpeg).is_ok() {
            let _ = replace_file(&tmp, &cov_path);
        }
    } else if let Some(cov_bytes) = outcome.pending_cover_bytes {
        let cov_path = folder.join("cover.jpg");
        if save_cover_thumbnail_from_bytes(&cov_bytes, &cov_path).is_err() {
            let _ = fs::write(&cov_path, &cov_bytes);
        }
    }
    write_sidecar_bundle(
        folder,
        outcome
            .pending_sidecars
            .as_ref()
            .unwrap_or(&KindleSidecarBundle::default()),
    );
    let elapsed_seconds = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
    let total_pages =
        outcome.result_pages + committed_extras.iter().map(|v| v.pages).sum::<usize>();
    let result = ConversionResult {
        output: clean_path(outcome.final_output)
            .to_string_lossy()
            .into_owned(),
        sha256: outcome.result_hash,
        bytes: outcome.result_bytes,
        pages: total_pages,
        validated: true,
        fingerprint,
        originals,
        title: outcome.result_title,
        elapsed_seconds,
        source_unchanged: true,
        cover: outcome.cover,
        image_source_bytes: outcome.img_src,
        image_output_bytes: outcome.img_out,
        extra_volumes: committed_extras,
        split_notice: outcome.split_notice,
        cached: false,
    };

    let tmp_manifest = manifest_path.with_extension("tmp");
    fs::write(&tmp_manifest, serde_json::to_vec_pretty(&result)?)?;
    replace_file(&tmp_manifest, &manifest_path)?;
    progress("ready", "Conversion ready", 1.0);
    Ok(result)
}
