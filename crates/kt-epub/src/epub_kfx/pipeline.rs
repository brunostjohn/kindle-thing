use super::CssCache;
use super::builder::{EpubBuilder, transcode_epub_image};
use super::css_sheet::{ChapterCss, CssLayer, CssSheet, collect_chapter_css};
use super::dom_walk::walk_dom_blocks;
use super::types::{BlockContext, DraftChapter, DraftWalkState};
use anyhow::{Context, Result, bail};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink};
use kt_core::progress::{DEFAULT_PROGRESS_INTERVAL, ParallelProgress, ProgressThrottler};
use kt_core::zip_util::read_zip_entry;
use kt_kvg::PathBundleBuilder;
use kt_media::images::{
    DecodeBudget, MAX_INFLIGHT_DECODE_BYTES, MediaBlob, jpeg_scan_has_restart_marker,
};
use markup5ever_rcdom::RcDom;
use rustc_hash::FxHashSet;
use std::{
    fs::File,
    io::Cursor,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering as AtomicOrdering},
    },
};

pub(super) fn parse_chapter_draft(
    doc_path: &str,
    archive: &mut zip::ZipArchive<File>,
    css_cache: &CssCache,
    override_sheet: Option<&CssSheet>,
    auto_drop_caps: bool,
) -> Result<Option<DraftChapter>> {
    let Some(html_bytes) = read_zip_entry(archive, doc_path) else {
        return Ok(None);
    };
    let dom = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(html_bytes.as_slice()))
        .context("Failed to parse EPUB HTML document")?;

    // Build zero-copy ChapterCss borrowing cached sheets and parsing only inline <style> or unlisted CSS.
    let mut chapter_css = ChapterCss::default();
    let mut font_specs = Vec::new();
    collect_chapter_css(
        &dom.document,
        doc_path,
        archive,
        css_cache,
        &mut chapter_css,
        &mut font_specs,
    );
    if let Some(ov) = override_sheet
        && !ov.is_empty()
    {
        chapter_css.layers.push(CssLayer::Borrowed(ov));
    }

    let mut doc_state = DraftWalkState {
        doc_path: doc_path.to_owned(),
        sheet: &chapter_css,
        items: Vec::new(),
        referenced_images: Vec::new(),
        local_paths: PathBundleBuilder::default(),
        plain_text_buf: String::new(),
        chapter_heading: None,
        auto_drop_caps,
        just_saw_heading: false,
        has_vertical_writing: false,
        has_horizontal_writing: false,
        body_writing_mode_sid: None,
        has_mathml: false,
        has_ruby: false,
        has_footnotes: false,
    };
    walk_dom_blocks(&dom.document, &mut doc_state, BlockContext::default());

    Ok(Some(DraftChapter {
        doc_path: doc_state.doc_path,
        items: doc_state.items,
        referenced_images: doc_state.referenced_images,
        local_paths: doc_state.local_paths,
        font_specs,
        plain_text_buf: doc_state.plain_text_buf,
        chapter_heading: doc_state.chapter_heading,
        has_vertical_writing: doc_state.has_vertical_writing,
        has_horizontal_writing: doc_state.has_horizontal_writing,
        body_writing_mode_sid: doc_state.body_writing_mode_sid,
        has_mathml: doc_state.has_mathml,
        has_ruby: doc_state.has_ruby,
        has_footnotes: doc_state.has_footnotes,
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn parse_spine_chapters<F>(
    epub_path: &Path,
    spine_files: &[String],
    archive: &mut zip::ZipArchive<File>,
    extra_zips: &mut Vec<zip::ZipArchive<File>>,
    css_cache: &Arc<CssCache>,
    override_sheet: Option<&CssSheet>,
    auto_drop_caps: bool,
    max_workers: usize,
    progress: &mut F,
) -> Result<Vec<Option<DraftChapter>>>
where
    F: FnMut(&str, f32),
{
    let total_chapters = spine_files.len().max(1);
    if spine_files.len() >= 4 && max_workers > 1 {
        let workers = max_workers.min(spine_files.len());
        extra_zips.reserve(workers - 1);
        for _ in 1..workers {
            extra_zips.push(zip::ZipArchive::new(File::open(epub_path)?)?);
        }

        let next_idx = AtomicUsize::new(0);
        let phase1_progress = ParallelProgress::new(spine_files.len(), workers);
        let slots: Vec<Mutex<Option<DraftChapter>>> =
            (0..spine_files.len()).map(|_| Mutex::new(None)).collect();
        let first_err: Mutex<Option<anyhow::Error>> = Mutex::new(None);
        let mut worker_panicked = false;

        progress(&format!("Converting chapter 1 of {total_chapters}"), 0.10);
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            let mut zip_refs: Vec<&mut zip::ZipArchive<File>> = Vec::with_capacity(workers);
            zip_refs.push(archive);
            for z in extra_zips.iter_mut() {
                zip_refs.push(z);
            }

            for worker_zip in zip_refs {
                let next_ref = &next_idx;
                let prog_ref = &phase1_progress;
                let slots_ref = &slots;
                let err_ref = &first_err;
                let spine_ref = spine_files;
                let cache_arc = Arc::clone(css_cache);
                handles.push(scope.spawn(move || {
                    let _guard = prog_ref.worker_guard();
                    loop {
                        let idx = next_ref.fetch_add(1, AtomicOrdering::Relaxed);
                        if idx >= spine_ref.len() {
                            break;
                        }
                        if err_ref.lock().is_ok_and(|e| e.is_some()) {
                            break;
                        }
                        let doc_path = &spine_ref[idx];
                        match parse_chapter_draft(
                            doc_path,
                            worker_zip,
                            &cache_arc,
                            override_sheet,
                            auto_drop_caps,
                        ) {
                            Ok(Some(draft)) => {
                                if let Ok(mut slot) = slots_ref[idx].lock() {
                                    *slot = Some(draft);
                                }
                            }
                            Ok(None) => {}
                            Err(e) => {
                                if let Ok(mut err_slot) = err_ref.lock()
                                    && err_slot.is_none()
                                {
                                    *err_slot = Some(e);
                                }
                                break;
                            }
                        }
                        prog_ref.inc();
                    }
                }));
            }

            phase1_progress.wait_and_report(None, DEFAULT_PROGRESS_INTERVAL, |done, tot| {
                progress(
                    &format!("Converting chapter {done} of {tot}"),
                    0.10 + 0.46 * (done as f32 / tot as f32),
                );
            });

            for h in handles {
                if h.join().is_err() {
                    worker_panicked = true;
                }
            }
        });

        if worker_panicked {
            bail!("A background EPUB chapter worker panicked unexpectedly.");
        }
        if let Some(err) = first_err.into_inner().ok().flatten() {
            return Err(err);
        }
        Ok(slots
            .into_iter()
            .map(|s| s.into_inner().ok().flatten())
            .collect())
    } else {
        let mut out = Vec::with_capacity(spine_files.len());
        let mut chapter_throttler = ProgressThrottler::default_cadence();
        for (idx, doc_path) in spine_files.iter().enumerate() {
            let done = idx + 1;
            if chapter_throttler.should_emit(done, total_chapters) {
                progress(
                    &format!("Converting chapter {done} of {total_chapters}"),
                    0.10 + 0.46 * (done as f32 / total_chapters as f32),
                );
            }
            out.push(parse_chapter_draft(
                doc_path,
                archive,
                css_cache,
                override_sheet,
                auto_drop_caps,
            )?);
        }
        Ok(out)
    }
}

pub(super) fn transcode_referenced_images<F>(
    epub_path: &Path,
    drafts: &[Option<DraftChapter>],
    builder: &mut EpubBuilder<'_>,
    archive: &mut zip::ZipArchive<File>,
    extra_zips: &mut Vec<zip::ZipArchive<File>>,
    max_workers: usize,
    progress: &mut F,
) -> Result<()>
where
    F: FnMut(&str, f32),
{
    let mut unique_images: Vec<String> = Vec::new();
    {
        let mut seen_img_paths: FxHashSet<&str> = FxHashSet::default();
        for ch in drafts.iter().flatten() {
            for path in &ch.referenced_images {
                if !builder.image_by_path.contains_key(path.as_str())
                    && seen_img_paths.insert(path.as_str())
                {
                    unique_images.push(path.clone());
                }
            }
        }
    }

    if unique_images.len() >= 2 && max_workers > 1 {
        let img_count = unique_images.len();
        progress(&format!("Optimizing image 1 of {img_count}"), 0.56);
        let img_workers = max_workers.min(img_count);
        while extra_zips.len() + 1 < img_workers {
            extra_zips.push(zip::ZipArchive::new(File::open(epub_path)?)?);
        }

        struct PreparedImage {
            width: u32,
            height: u32,
            has_rst_marker: bool,
            blob: MediaBlob,
        }
        let budget = DecodeBudget::new(MAX_INFLIGHT_DECODE_BYTES);
        let spool_mtx = Mutex::new(&mut *builder.spool);
        let next_img = AtomicUsize::new(0);
        let img_progress = ParallelProgress::new(img_count, img_workers);
        let img_slots: Vec<Mutex<Option<PreparedImage>>> =
            (0..img_count).map(|_| Mutex::new(None)).collect();
        let mut img_panicked = false;

        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(img_workers);
            let mut zip_refs: Vec<&mut zip::ZipArchive<File>> = Vec::with_capacity(img_workers);
            zip_refs.push(archive);
            for z in extra_zips.iter_mut().take(img_workers - 1) {
                zip_refs.push(z);
            }

            for worker_zip in zip_refs {
                let next_ref = &next_img;
                let prog_ref = &img_progress;
                let slots_ref = &img_slots;
                let paths_ref = &unique_images;
                let budget_ref = &budget;
                let spool_ref = &spool_mtx;
                handles.push(scope.spawn(move || {
                    let _guard = prog_ref.worker_guard();
                    loop {
                        let idx = next_ref.fetch_add(1, AtomicOrdering::Relaxed);
                        if idx >= img_count {
                            break;
                        }
                        if let Some(raw) = read_zip_entry(worker_zip, &paths_ref[idx])
                            && let Some((w, h, encoded)) =
                                transcode_epub_image(raw, Some(budget_ref))
                        {
                            let has_rst_marker = jpeg_scan_has_restart_marker(&encoded);
                            if let Ok(mut sp) = spool_ref.lock()
                                && let Ok(blob) = sp.store(encoded)
                                && let Ok(mut slot) = slots_ref[idx].lock()
                            {
                                *slot = Some(PreparedImage {
                                    width: w,
                                    height: h,
                                    has_rst_marker,
                                    blob,
                                });
                            }
                        }
                        prog_ref.inc();
                    }
                }));
            }

            img_progress.wait_and_report(None, DEFAULT_PROGRESS_INTERVAL, |done, tot| {
                progress(
                    &format!("Optimizing image {done} of {tot}"),
                    0.56 + 0.12 * (done as f32 / tot as f32),
                );
            });

            for h in handles {
                if h.join().is_err() {
                    img_panicked = true;
                }
            }
        });

        if img_panicked {
            bail!("A background EPUB image worker panicked unexpectedly.");
        }

        for (path, slot) in unique_images.into_iter().zip(img_slots) {
            if let Some(img) = slot.into_inner().ok().flatten() {
                builder.register_prepared_image(
                    &path,
                    img.width,
                    img.height,
                    img.has_rst_marker,
                    img.blob,
                );
            }
        }
    } else if !unique_images.is_empty() {
        let img_count = unique_images.len();
        let mut img_throttler = ProgressThrottler::default_cadence();
        for (idx, path) in unique_images.into_iter().enumerate() {
            let done = idx + 1;
            if img_throttler.should_emit(done, img_count) {
                progress(
                    &format!("Optimizing image {done} of {img_count}"),
                    0.56 + 0.12 * (done as f32 / img_count as f32),
                );
            }
            builder.register_image(archive, &path);
        }
    }
    Ok(())
}
