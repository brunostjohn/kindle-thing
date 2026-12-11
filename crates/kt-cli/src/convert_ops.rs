//! `ConvertJob` assembly, single/batch conversion with live rate/ETA progress,
//! and Kindle transfer helpers.

pub use crate::util::{
    collect_input_paths, load_json_arg, load_settings, require_confirmation, resolve_data_dir,
    sha256_file,
};
use crate::{
    args::ConvertFlags,
    error::{CliError, CliResult},
    progress::{ProgressMetrics, ProgressReporter},
};
use kt_books::books::{ConversionResult, convert_cancellable, export_book_bundle, inspect_source};
use kt_core::{
    model::{Book, BookOverrides, ConvertJob, InspectedSource},
    settings::{DeviceFolderLayout, KindleModel, Settings},
};
use kt_device::device::{CopyOptions, KindleDevice, TransferReceipt};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

/// Build a deterministic per-source work folder inside `work_root` so unchanged conversions reuse
/// Kindle Thing's SHA-fingerprinted manifest cache automatically.
pub fn work_folder_for_source(work_root: &Path, source: &Path) -> PathBuf {
    let canonical = source
        .canonicalize()
        .unwrap_or_else(|_| source.to_path_buf());
    let mut h = Sha256::new();
    h.update(canonical.to_string_lossy().as_bytes());
    let digest = hex::encode(h.finalize());
    work_root.join(&digest[..16])
}

pub fn apply_inspected_to_book(book: &mut Book, info: &InspectedSource) {
    book.kind = info.kind.clone();
    book.title = info.title.clone();
    book.author = info.author.clone();
    book.series = info.series.clone();
    book.series_index = info.series_index.clone();
    book.isbn = info.isbn.clone();
    book.asin = info.asin.clone();
    book.description = info.description.clone();
    book.publisher = info.publisher.clone();
    book.pub_date = info.pub_date.clone();
    book.language = info.language.clone();
    book.tags = info.tags.clone();
    book.sort_title = info.sort_title.clone();
    book.author_sort = info.author_sort.clone();
    book.direction = info.direction.clone();
    book.pages = info.pages;
    book.source_bytes = info.source_bytes;
    book.pdf_detected_comic = info.pdf_detected_comic;
    if !info.cover.is_empty() {
        book.cover = Some(PathBuf::from(&info.cover));
    }
    if info.custom_cover.is_some() {
        book.custom_cover = info.custom_cover.clone();
    }
}

/// Apply CLI `ConvertFlags` and optional `--params-json` overrides onto a `Book` + `Settings`.
pub fn apply_convert_flags(
    book: &mut Book,
    settings: &mut Settings,
    flags: &ConvertFlags,
    single_input: bool,
) -> CliResult<()> {
    if let Some(raw_json) = &flags.params_json {
        let val = load_json_arg(raw_json, "--params-json")?;
        if let Some(ov_val) = val.get("overrides").or(Some(&val))
            && let Ok(ov) = serde_json::from_value::<BookOverrides>(ov_val.clone())
        {
            book.overrides = ov;
        }
        if let Some(t) = val.get("title").and_then(Value::as_str) {
            book.title = t.to_owned();
        }
        if let Some(a) = val.get("author").and_then(Value::as_str) {
            book.author = a.to_owned();
        }
        if let Some(s) = val.get("series").and_then(Value::as_str) {
            book.series = s.to_owned();
        }
        if let Some(si) = val.get("series_index").and_then(Value::as_str) {
            book.series_index = si.to_owned();
        }
    }

    if let Some(m) = flags.model {
        book.overrides.kindle_model = Some(m.into());
    }
    if let Some(p) = flags.profile {
        book.overrides.smart_compression_profile = Some(p.into());
    }
    if let Some(c) = flags.color_profile {
        book.overrides.color_profile = Some(c.into());
    }
    if let Some(u) = flags.upscale {
        book.overrides.comic_upscale = Some(u.into());
    }
    if let Some(am) = flags.ai_model {
        book.overrides.comic_ai_model = Some(am.into());
    }
    if let Some(s) = flags.spread {
        book.overrides.spread_mode = Some(s.into());
    }
    if let Some(pm) = flags.panel_mode {
        book.panel_mode = Some(pm.into());
    }
    if let Some(iw) = flags.ink_weight {
        book.overrides.ink_weight = Some(iw.into());
    }
    if let Some(sh) = flags.sharpen {
        book.overrides.comic_sharpen = Some(sh.into());
    }
    if let Some(g) = flags.gamma {
        book.overrides.comic_gamma_pct = Some(g);
    }
    if let Some(pm) = flags.pdf_mode {
        book.overrides.pdf_mode = Some(pm.into());
    }
    if let Some(sf) = flags.series_format {
        settings.series_title_format = sf.into();
    }
    if let Some(dir) = &flags.direction {
        let norm = dir.trim().to_ascii_lowercase();
        if norm != "ltr" && norm != "rtl" {
            return Err(CliError::usage(
                format!("Invalid --direction '{dir}'."),
                "Use `--direction ltr` or `--direction rtl`.",
            ));
        }
        book.direction = norm;
    }
    if single_input && let Some(t) = &flags.title {
        book.title = t.clone();
    }
    if let Some(a) = &flags.author {
        book.author = a.clone();
    }
    if let Some(s) = &flags.series {
        book.series = s.clone();
    }
    if let Some(si) = &flags.series_index {
        book.series_index = si.clone();
    }
    if let Some(asin) = &flags.asin {
        book.asin = asin.clone();
    }
    if let Some(isbn) = &flags.isbn {
        book.isbn = isbn.clone();
    }
    if let Some(lang) = &flags.language {
        book.language = lang.clone();
    }
    if let Some(pub_name) = &flags.publisher {
        book.publisher = pub_name.clone();
    }
    if let Some(desc) = &flags.description {
        book.description = desc.clone();
    }
    if let Some(pd) = &flags.pub_date {
        book.pub_date = pd.clone();
    }
    if let Some(tags) = &flags.tags {
        book.tags = tags
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
    }
    if let Some(cov) = &flags.cover {
        book.custom_cover = Some(cov.clone());
    }
    if let Some(n) = flags.trim_start {
        book.trim_leading_pages = n;
    }
    if let Some(n) = flags.trim_end {
        book.trim_trailing_pages = n;
    }
    if flags.no_crop {
        book.overrides.crop_margins = Some(false);
    }
    if flags.no_clean {
        book.overrides.clean_scans = Some(false);
    }
    if flags.no_deskew {
        book.overrides.auto_deskew = Some(false);
    }
    if flags.no_hdv {
        book.overrides.hdv_tiles = Some(false);
    }
    if flags.no_xray {
        book.overrides.generate_xray = Some(false);
    }
    if flags.no_wordwise {
        book.overrides.generate_wordwise = Some(false);
    }
    if flags.one_bit {
        book.overrides.one_bit_bw = Some(true);
    }
    if flags.four_bit {
        book.overrides.four_bit_png = Some(true);
    }
    if flags.no_smart_bw {
        book.overrides.smart_bw_compression = Some(false);
    }
    Ok(())
}

/// Extract `(current, total)` counts from engine progress messages like `"Processing page 42 of 227"`
/// or `"Encoding 12/50"` so NDJSON & TTY progress bars report live `pages/s`.
pub fn parse_message_counts(msg: &str) -> Option<(u64, u64)> {
    let tokens: Vec<&str> = msg.split_whitespace().collect();
    for win in tokens.windows(3) {
        if win[1].eq_ignore_ascii_case("of")
            && let (Ok(a), Ok(b)) = (
                win[0]
                    .trim_matches(|c: char| !c.is_ascii_digit())
                    .parse::<u64>(),
                win[2]
                    .trim_matches(|c: char| !c.is_ascii_digit())
                    .parse::<u64>(),
            )
            && b > 0
        {
            return Some((a, b));
        }
    }
    for tok in tokens {
        if let Some((l, r)) = tok.split_once('/')
            && let (Ok(a), Ok(b)) = (
                l.trim_matches(|c: char| !c.is_ascii_digit()).parse::<u64>(),
                r.trim_matches(|c: char| !c.is_ascii_digit()).parse::<u64>(),
            )
            && b > 0
        {
            return Some((a, b));
        }
    }
    None
}

#[derive(Clone, Debug, Serialize)]
pub struct ConvertedItemReport {
    pub source: String,
    pub title: String,
    pub author: String,
    pub series: String,
    pub kind: String,
    pub output: String,
    pub bytes: u64,
    pub total_bytes: u64,
    pub pages: usize,
    pub volume_count: usize,
    pub cached: bool,
    pub elapsed_seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exported_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub split_notice: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub transfers: Vec<TransferReceipt>,
}

impl ConvertedItemReport {
    pub fn from_conversion(
        source: &Path,
        job: &ConvertJob,
        res: ConversionResult,
        exported: Option<PathBuf>,
        transfers: Vec<TransferReceipt>,
    ) -> Self {
        let total_bytes = res.total_bytes();
        let volume_count = res.volume_count();
        Self {
            source: source.display().to_string(),
            title: res.title,
            author: job.author.clone(),
            series: job.series.clone(),
            kind: if res.pages > 0 { "comic" } else { "book" }.to_owned(),
            output: res.output,
            bytes: res.bytes,
            total_bytes,
            pages: res.pages,
            volume_count,
            cached: res.cached,
            elapsed_seconds: res.elapsed_seconds,
            exported_path: exported.map(|p| p.display().to_string()),
            split_notice: res.split_notice,
            transfers,
        }
    }
}

/// Inspect, build `ConvertJob`, convert (with live progress), and optionally export one source.
#[allow(clippy::too_many_arguments)]
pub fn convert_single_source(
    source: &Path,
    work_root: &Path,
    settings: &Settings,
    flags: &ConvertFlags,
    detected_model: Option<KindleModel>,
    export_to: Option<&Path>,
    single_input: bool,
    item_idx: usize,
    item_total: usize,
    progress: &ProgressReporter,
) -> CliResult<(ConvertJob, ConversionResult, Option<PathBuf>)> {
    let label = source
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| source.display().to_string());
    progress.item_start(item_idx, item_total, &label, "inspect");
    progress.update(
        "inspect",
        &format!("Inspecting {label}…"),
        0.02,
        ProgressMetrics::default(),
    );

    let folder = work_folder_for_source(work_root, source);
    if flags.force {
        let _ = fs::remove_file(folder.join("manifest.json"));
    }
    let inspected = inspect_source(source, &folder)
        .map_err(|e| CliError::from_anyhow(e, format!("inspecting {}", source.display())))?;
    let mut book = Book::new(source.to_path_buf());
    apply_inspected_to_book(&mut book, &inspected);
    let mut eff_settings = settings.clone();
    apply_convert_flags(&mut book, &mut eff_settings, flags, single_input)?;
    let job = book.to_convert_job_for_model(&eff_settings, detected_model);

    let conv_started = Instant::now();
    let total_pages = book.pages as u64;
    let res = convert_cancellable(&job, &folder, None, |stage, msg, frac| {
        let elapsed = conv_started.elapsed().as_secs_f64();
        let (cur, tot, rate, unit) = if let Some((c, t)) = parse_message_counts(msg) {
            let r = (elapsed > 0.05 && c > 0).then(|| c as f64 / elapsed);
            (Some(c), Some(t), r, Some("pages/s".to_owned()))
        } else if total_pages > 0 && frac > 0.02 {
            let est_p = ((frac as f64) * (total_pages as f64)).round() as u64;
            let r = (elapsed > 0.05 && est_p > 0).then(|| est_p as f64 / elapsed);
            (
                Some(est_p),
                Some(total_pages),
                r,
                Some("pages/s".to_owned()),
            )
        } else {
            (None, None, None, None)
        };
        progress.update(
            stage,
            msg,
            frac,
            ProgressMetrics {
                current: cur,
                total: tot,
                rate,
                rate_unit: unit,
                detail: None,
            },
        );
    })
    .map_err(|e| CliError::from_anyhow(e, format!("converting {}", source.display())))?;

    let exported = if let Some(dest_dir) = export_to {
        progress.update(
            "export",
            "Exporting KFX bundle & sidecars…",
            0.99,
            ProgressMetrics::default(),
        );
        let p = export_book_bundle(Path::new(&res.output), dest_dir, &res.title)
            .map_err(|e| CliError::from_anyhow(e, format!("exporting {}", res.title)))?;
        Some(p)
    } else {
        None
    };

    progress.item_done(
        item_idx,
        item_total,
        &res.title,
        true,
        Some(json!({
            "output": res.output,
            "bytes": res.total_bytes(),
            "pages": res.pages,
            "volumes": res.volume_count(),
            "cached": res.cached,
        })),
    );
    Ok((job, res, exported))
}

/// Transfer a converted book (including any auto-split companion volumes) onto `device` with live progress.
pub fn send_conversion_to_device(
    device: &mut KindleDevice,
    job: &ConvertJob,
    res: &ConversionResult,
    folder_layout: DeviceFolderLayout,
    replace_path: Option<&str>,
    progress: &ProgressReporter,
) -> CliResult<Vec<TransferReceipt>> {
    let mut receipts = Vec::with_capacity(res.volume_count());
    let total_vols = res.volume_count();
    let copy_one = |dev: &mut KindleDevice,
                    path: &Path,
                    sha: &str,
                    bytes: u64,
                    title: &str,
                    sidecars_dir: Option<&Path>,
                    replace: Option<&str>,
                    vol_i: usize|
     -> CliResult<TransferReceipt> {
        let prog = progress.clone();
        let started = Instant::now();
        let opts = CopyOptions {
            folder_layout,
            author: &job.author,
            series: &job.series,
            cancel: None,
            replace_documents_path: replace,
            sidecars_dir,
        };
        dev.copy_with_options(path, sha, bytes, title, opts, move |stage, msg, frac| {
            let secs = started.elapsed().as_secs_f64();
            let done_b = ((frac as f64) * (bytes as f64)) as u64;
            let rate = (secs > 0.05 && done_b > 0).then(|| (done_b as f64 / 1_048_576.0) / secs);
            let overall = ((vol_i as f32) + frac.clamp(0.0, 1.0)) / (total_vols as f32);
            prog.update(
                stage,
                msg,
                overall,
                ProgressMetrics {
                    current: Some(done_b),
                    total: Some(bytes),
                    rate,
                    rate_unit: Some("MB/s".to_owned()),
                    detail: None,
                },
            );
        })
        .map_err(|e| CliError::from_anyhow(e, format!("copying '{title}' to Kindle")))
    };

    receipts.push(copy_one(
        device,
        Path::new(&res.output),
        &res.sha256,
        res.bytes,
        &res.title,
        None,
        replace_path,
        0,
    )?);
    for (idx, extra) in res.extra_volumes.iter().enumerate() {
        receipts.push(copy_one(
            device,
            Path::new(&extra.output),
            &extra.sha256,
            extra.bytes,
            &extra.title,
            extra.sidecars_dir.as_deref().map(Path::new),
            None,
            idx + 1,
        )?);
    }
    Ok(receipts)
}
