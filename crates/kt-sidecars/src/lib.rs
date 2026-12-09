mod sqlite;
#[cfg(test)]
mod tests;
mod wordwise;
mod wordwise_glossary;
mod xray;
mod xray_db;
mod xray_tables;

pub use sqlite::{SqlTable, SqlVal, build_sqlite3, build_sqlite3_with_user_version};
pub use wordwise::{
    build_wordwise_dictionary_klld, build_wordwise_sidecar, build_wordwise_sidecar_from_pid_runs,
};
pub use xray::{
    XRayEntityInput, extract_xray_entities_from_chapters, extract_xray_entities_from_pid_runs,
};
pub use xray_db::build_xray_sidecar;

use anyhow::Result;
use image::{GenericImageView as _, imageops::FilterType};
use kt_media::images::{encode_opaque_jpeg_rgb, into_flatten_to_rgb};
use xray::chapters_to_pid_runs;

const KINDLE_THUMB_W: u32 = 330;
const KINDLE_THUMB_H: u32 = 495;

/// Exact KFX text run with its starting Position ID (`cur_pid` in `epub_kfx.rs`), where each
/// Unicode scalar value in `text` occupies 1 PID (`start_pid + char_idx`).
#[derive(Clone, Debug)]
pub struct PidTextRun {
    pub start_pid: i64,
    pub text: String,
}

/// Controls which offline Kindle sidecars are generated during reflowable KFX conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SidecarOptions {
    pub generate_xray: bool,
    pub generate_wordwise: bool,
    /// Word Wise hint density (`1` = fewest/rarest words only, `5` = all glossed vocabulary).
    pub wordwise_difficulty: u8,
}

impl Default for SidecarOptions {
    fn default() -> Self {
        Self {
            generate_xray: true,
            generate_wordwise: true,
            wordwise_difficulty: 5,
        }
    }
}

// ============================================================================
// 2. Kindle Lockscreen / Library Cover Thumbnail (system/thumbnails/)
// ============================================================================

pub fn kindle_thumbnail_filename(asin: &str, cde_content_type: &str) -> String {
    format!("thumbnail_{asin}_{cde_content_type}_portrait.jpg")
}

pub fn generate_kindle_cover_thumbnail(cover_bytes: &[u8]) -> Result<Vec<u8>> {
    let img = image::load_from_memory(cover_bytes)?;
    let (w, h) = img.dimensions();
    let resized = if w > KINDLE_THUMB_W || h > KINDLE_THUMB_H {
        img.resize(KINDLE_THUMB_W, KINDLE_THUMB_H, FilterType::Triangle)
    } else {
        img
    };
    let rgb = into_flatten_to_rgb(resized);
    encode_opaque_jpeg_rgb(&rgb, 85)
}

// ============================================================================
// 5. High-Level Sidecar Bundle Generator
// ============================================================================

#[derive(Clone, Debug, Default)]
pub struct KindleSidecarBundle {
    pub thumbnail_filename: Option<String>,
    pub thumbnail_jpeg: Option<Vec<u8>>,
    pub sdr_folder_name: Option<String>,
    pub xray_filename: Option<String>,
    pub xray_bytes: Option<Vec<u8>>,
    pub wordwise_filename: Option<String>,
    pub wordwise_bytes: Option<Vec<u8>>,
}

pub fn generate_sidecar_bundle(
    book_stem: &str,
    asin: &str,
    cde_content_type: &str,
    cover_bytes: Option<&[u8]>,
    chapters: &[(String, String)],
) -> KindleSidecarBundle {
    let runs = chapters_to_pid_runs(chapters);
    let max_pid = runs
        .last()
        .map_or(1, |r| r.start_pid + r.text.chars().count() as i64);
    generate_sidecar_bundle_from_pid_runs_with_progress(
        book_stem,
        asin,
        asin,
        cde_content_type,
        cover_bytes,
        &runs,
        max_pid,
        SidecarOptions::default(),
        |_, _| {},
    )
}

#[allow(clippy::too_many_arguments)]
pub fn generate_sidecar_bundle_from_pid_runs_with_progress<F>(
    book_stem: &str,
    asin: &str,
    acr: &str,
    cde_content_type: &str,
    cover_bytes: Option<&[u8]>,
    pid_runs: &[PidTextRun],
    max_pid: i64,
    options: SidecarOptions,
    mut on_progress: F,
) -> KindleSidecarBundle
where
    F: FnMut(usize, usize),
{
    let mut bundle = KindleSidecarBundle::default();
    let want_xray = options.generate_xray && !pid_runs.is_empty() && !asin.is_empty();
    let want_ww = options.generate_wordwise && !pid_runs.is_empty() && !asin.is_empty();

    if !want_xray && !want_ww {
        if let Some(cov) = cover_bytes
            && let Ok(thumb) = generate_kindle_cover_thumbnail(cov)
        {
            bundle.thumbnail_filename = Some(kindle_thumbnail_filename(asin, cde_content_type));
            bundle.thumbnail_jpeg = Some(thumb);
        }
        on_progress(1, 1);
        return bundle;
    }

    let worker_count =
        usize::from(want_xray) + usize::from(want_ww) + usize::from(cover_bytes.is_some());
    let total_steps = (usize::from(want_xray) * (pid_runs.len() + 1))
        + (usize::from(want_ww) * (pid_runs.len() + 1))
        + usize::from(cover_bytes.is_some());
    let tracker = kt_core::progress::ParallelProgress::new(total_steps.max(1), worker_count);

    let (thumb_opt, xray_opt, ww_opt) = std::thread::scope(|scope| {
        let tracker_ref = &tracker;
        let thumb_h = cover_bytes.map(|cov| {
            scope.spawn(move || {
                let _g = tracker_ref.worker_guard();
                let res = generate_kindle_cover_thumbnail(cov).ok();
                tracker_ref.inc();
                res
            })
        });
        let xray_h = want_xray.then(|| {
            scope.spawn(move || {
                let _g = tracker_ref.worker_guard();
                let entities = extract_xray_entities_from_pid_runs(pid_runs, Some(tracker_ref));
                let res = if entities.is_empty() {
                    None
                } else {
                    build_xray_sidecar(asin, max_pid.max(1), &entities).ok()
                };
                tracker_ref.inc();
                res
            })
        });
        let ww_h = want_ww.then(|| {
            scope.spawn(move || {
                let _g = tracker_ref.worker_guard();
                let res = build_wordwise_sidecar_from_pid_runs(
                    asin,
                    acr,
                    pid_runs,
                    options.wordwise_difficulty,
                    Some(tracker_ref),
                )
                .ok()
                .flatten();
                tracker_ref.inc();
                res
            })
        });
        tracker.wait_and_report(
            None,
            kt_core::progress::DEFAULT_PROGRESS_INTERVAL,
            on_progress,
        );
        let thumb_opt = thumb_h.and_then(|h| h.join().ok().flatten());
        let xray_opt = xray_h.and_then(|h| h.join().ok().flatten());
        let ww_opt = ww_h.and_then(|h| h.join().ok().flatten());
        (thumb_opt, xray_opt, ww_opt)
    });

    if let Some(thumb) = thumb_opt {
        bundle.thumbnail_filename = Some(kindle_thumbnail_filename(asin, cde_content_type));
        bundle.thumbnail_jpeg = Some(thumb);
    }
    if let Some(xray) = xray_opt {
        bundle.sdr_folder_name = Some(format!("{book_stem}.sdr"));
        bundle.xray_filename = Some(format!("XRAY.entities.{asin}.asc"));
        bundle.xray_bytes = Some(xray);
    }
    if let Some(ww) = ww_opt {
        bundle.sdr_folder_name = Some(format!("{book_stem}.sdr"));
        bundle.wordwise_filename = Some(format!("LanguageLayer.en.{asin}.kll"));
        bundle.wordwise_bytes = Some(ww);
    }

    bundle
}
