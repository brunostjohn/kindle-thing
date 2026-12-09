//! Comic volume CBZ download orchestrator, ComicInfo.xml builder, and chapter staging.

use super::{
    cbz_fetch::{
        download_chapter_pages_from_fallback, fetch_chapter_pages_with_fallback,
        fetch_image_with_retry,
    },
    cbz_writer::{
        ImagePayload, StagedPage, StreamingCbzWriter, ZipPageMsg, ZipWriterCmd,
        abort_and_join_writer, spawn_streaming_cbz_writer,
    },
    cdn::referer_for_image_url,
    types::{
        ComicChapter, ComicSeriesResult, ComicVolume, ComicVolumeProgress, HiddenComicProvider,
        MAX_CONCURRENT_CHAPTER_MANIFEST_FETCHES, MAX_CONCURRENT_PAGE_FETCHES,
    },
};
use crate::zlibrary::sanitize_filename;
use anyhow::{Result, bail};
use futures::stream::{self, StreamExt as _};
use kt_core::{
    comic_info::{ComicInfoSpec, build_comic_info_xml},
    fs_util::replace_file,
    text::collapse_whitespace,
};
use reqwest::Client;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering as AtomicOrdering},
    },
};
use uuid::Uuid;

/// Download every chapter in `volume` (prefetching chapter page lists in parallel and pipelining
/// all volume page images 32-way concurrently in bounded order into an off-thread streaming CBZ
/// writer) and package them into an atomic `.cbz` archive with per-chapter subfolders + official
/// cover + `ComicInfo.xml`.
pub async fn download_comic_volume_to_cbz<F>(
    client: &Client,
    series: &ComicSeriesResult,
    volume: &ComicVolume,
    dest_root: &Path,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(ComicVolumeProgress),
{
    if volume.chapters.is_empty() {
        bail!("Volume \"{}\" has no chapters to download.", volume.title);
    }

    let series_folder = dest_root.join(sanitize_filename(&series.title));
    let series_folder_create = series_folder.clone();
    tokio::task::spawn_blocking(move || fs::create_dir_all(&series_folder_create))
        .await
        .map_err(|_| anyhow::anyhow!("Couldn't prepare destination folder."))??;

    let cbz_name = sanitize_filename(&format!("{}.cbz", volume.title));
    let final_path = series_folder.join(&cbz_name);
    let pending_path = series_folder.join(format!(
        ".{cbz_name}.{}.part",
        &Uuid::new_v4().simple().to_string()[..8]
    ));

    let result = assemble_volume_cbz(
        client,
        series,
        volume,
        &pending_path,
        cancel,
        &mut on_progress,
    )
    .await;

    match result {
        Ok(()) => {
            let src = pending_path.clone();
            let dst = final_path.clone();
            tokio::task::spawn_blocking(move || replace_file(&src, &dst))
                .await
                .map_err(|_| anyhow::anyhow!("Couldn't finalize comic volume."))??;
            Ok(final_path)
        }
        Err(err) => {
            let rm_path = pending_path.clone();
            let _ = tokio::task::spawn_blocking(move || fs::remove_file(&rm_path)).await;
            Err(err)
        }
    }
}

async fn assemble_volume_cbz<F>(
    client: &Client,
    series: &ComicSeriesResult,
    volume: &ComicVolume,
    pending_path: &Path,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<()>
where
    F: FnMut(ComicVolumeProgress),
{
    let total_chapters = volume.chapters.len();

    // Step 1: Fetch official volume cover AND pre-fetch all chapter page manifests concurrently.
    on_progress(ComicVolumeProgress {
        frac: 0.01,
        pages_done: 0,
        pages_total: 0,
        bytes_delta: 0,
        detail: format!("Preparing {total_chapters} chapters…"),
    });

    let cover_url_owned = volume.cover_url.clone();
    let cover_client = client.clone();
    let cover_fut = async move {
        let cov_url = cover_url_owned?;
        let referer = referer_for_image_url(&cov_url)
            .unwrap_or_else(|| HiddenComicProvider::MangaDex.referer());
        fetch_image_with_retry(&cover_client, &cov_url, referer, cancel)
            .await
            .ok()
    };

    type ChapterManifestOutcome = (usize, Result<(HiddenComicProvider, Vec<String>)>);
    let chapters_owned = volume.chapters.clone();
    let manifest_client = client.clone();
    let manifests_fut = async move {
        let mut manifests: Vec<ChapterManifestOutcome> =
            stream::iter(chapters_owned.into_iter().enumerate())
                .map(|(ch_idx, chapter)| {
                    let client = manifest_client.clone();
                    async move {
                        if cancel.load(AtomicOrdering::Relaxed) {
                            return (ch_idx, Err(anyhow::anyhow!("Download cancelled.")));
                        }
                        let res = fetch_chapter_pages_with_fallback(&client, &chapter, &[]).await;
                        (ch_idx, res)
                    }
                })
                .buffer_unordered(MAX_CONCURRENT_CHAPTER_MANIFEST_FETCHES)
                .collect()
                .await;
        manifests.sort_by_key(|(idx, _)| *idx);
        manifests
    };

    let (cover_bytes, manifests) = tokio::join!(cover_fut, manifests_fut);

    if cancel.load(AtomicOrdering::Relaxed) {
        bail!("Download cancelled.");
    }

    let mut chapter_manifests: Vec<(usize, HiddenComicProvider, Vec<String>)> =
        Vec::with_capacity(total_chapters);
    for (ch_idx, res) in manifests {
        let (provider_used, page_urls) = res?;
        chapter_manifests.push((ch_idx, provider_used, page_urls));
    }

    let total_pages: usize = chapter_manifests.iter().map(|(_, _, u)| u.len()).sum();
    if total_pages == 0 {
        bail!("No comic pages found for {}.", volume.title);
    }

    let cover_byte_len = cover_bytes.as_ref().map_or(0, |(b, _)| b.len() as u64);
    on_progress(ComicVolumeProgress {
        frac: 0.05,
        pages_done: 0,
        pages_total: total_pages,
        bytes_delta: cover_byte_len,
        detail: format!("0/{total_pages} pages"),
    });

    // Step 2: Launch dedicated off-thread streaming CBZ writer.
    let has_front_cover = cover_bytes.is_some();
    let comic_info_xml = build_volume_comic_info_xml(series, volume, has_front_cover);
    let chapter_folders: Vec<String> = volume
        .chapters
        .iter()
        .enumerate()
        .map(|(ch_idx, ch)| {
            format!(
                "{:03} - {}",
                ch_idx + 1,
                sanitize_chapter_folder_name(&ch.display_title)
            )
        })
        .collect();
    let chapter_labels: Vec<String> = volume
        .chapters
        .iter()
        .map(|ch| ch.key.display_number())
        .collect();
    let mut chapter_page_counts = vec![0usize; total_chapters];
    let mut chapter_providers = vec![HiddenComicProvider::MangaDex; total_chapters];

    struct PageDownloadJob {
        ch_idx: usize,
        p_idx: usize,
        url: String,
        referer: &'static str,
    }
    let mut jobs: Vec<PageDownloadJob> = Vec::with_capacity(total_pages);
    for (ch_idx, provider_used, page_urls) in chapter_manifests {
        chapter_page_counts[ch_idx] = page_urls.len();
        chapter_providers[ch_idx] = provider_used;
        let fallback_referer = provider_used.referer();
        for (p_idx, url) in page_urls.into_iter().enumerate() {
            let page_referer = referer_for_image_url(&url).unwrap_or(fallback_referer);
            jobs.push(PageDownloadJob {
                ch_idx,
                p_idx,
                url,
                referer: page_referer,
            });
        }
    }

    let writer_abort = Arc::new(AtomicBool::new(false));
    let StreamingCbzWriter { tx, abort, handle } = spawn_streaming_cbz_writer(
        pending_path.to_path_buf(),
        cover_bytes,
        comic_info_xml,
        chapter_folders,
        chapter_page_counts.clone(),
        writer_abort,
    )?;

    // Step 3: Pipeline all pages across all chapters in a 32-way concurrent ordered stream.
    let mut page_stream = stream::iter(jobs)
        .map(|job| {
            let client = client.clone();
            async move {
                let res = fetch_image_with_retry(&client, &job.url, job.referer, cancel).await;
                (job.ch_idx, job.p_idx, res)
            }
        })
        .buffered(MAX_CONCURRENT_PAGE_FETCHES);

    let mut pages_done = 0usize;
    let mut current_ch: Option<usize> = None;
    let mut staged_chapter: Vec<StagedPage> = Vec::new();

    while let Some((ch_idx, p_idx, res)) = page_stream.next().await {
        if cancel.load(AtomicOrdering::Relaxed) {
            abort_and_join_writer(tx, &abort, handle).await;
            bail!("Download cancelled.");
        }
        pages_done += 1;
        let bytes_delta = res.as_ref().map_or(0, |(b, _)| b.len() as u64);
        let frac = 0.05 + 0.93 * (pages_done as f32 / total_pages.max(1) as f32);
        let ch_label = chapter_labels.get(ch_idx).map_or("", String::as_str);
        on_progress(ComicVolumeProgress {
            frac,
            pages_done,
            pages_total: total_pages,
            bytes_delta,
            detail: format!("Ch. {ch_label} · {pages_done}/{total_pages} pages"),
        });

        current_ch = Some(ch_idx);
        staged_chapter.push((p_idx, res));

        if staged_chapter.len() >= chapter_page_counts[ch_idx] {
            let pages_to_send = match resolve_staged_chapter(
                client,
                &volume.chapters[ch_idx],
                chapter_providers[ch_idx],
                std::mem::take(&mut staged_chapter),
                cancel,
            )
            .await
            {
                Ok(pages) => pages,
                Err(err) => {
                    abort_and_join_writer(tx, &abort, handle).await;
                    return Err(err);
                }
            };
            if pages_to_send.len() != chapter_page_counts[ch_idx]
                && tx
                    .send(ZipWriterCmd::SetChapterPageCount {
                        ch_idx,
                        count: pages_to_send.len(),
                    })
                    .await
                    .is_err()
            {
                abort_and_join_writer(tx, &abort, handle).await;
                bail!("CBZ writer closed unexpectedly.");
            }
            for (out_p_idx, data) in pages_to_send.into_iter().enumerate() {
                if tx
                    .send(ZipWriterCmd::Page(ZipPageMsg {
                        ch_idx,
                        p_idx: out_p_idx,
                        data: Some(data),
                    }))
                    .await
                    .is_err()
                {
                    drop(tx);
                    let writer_res = tokio::task::spawn_blocking(move || handle.join())
                        .await
                        .map_err(|e| anyhow::anyhow!("CBZ writer join error: {e}"))?
                        .map_err(|_| anyhow::anyhow!("CBZ writer thread panicked"))?;
                    writer_res?;
                    bail!("CBZ writer closed unexpectedly.");
                }
            }
            current_ch = None;
        }
    }

    if let Some(ch_idx) = current_ch
        && !staged_chapter.is_empty()
    {
        let pages_to_send = match resolve_staged_chapter(
            client,
            &volume.chapters[ch_idx],
            chapter_providers[ch_idx],
            std::mem::take(&mut staged_chapter),
            cancel,
        )
        .await
        {
            Ok(pages) => pages,
            Err(err) => {
                abort_and_join_writer(tx, &abort, handle).await;
                return Err(err);
            }
        };
        for (out_p_idx, data) in pages_to_send.into_iter().enumerate() {
            if tx
                .send(ZipWriterCmd::Page(ZipPageMsg {
                    ch_idx,
                    p_idx: out_p_idx,
                    data: Some(data),
                }))
                .await
                .is_err()
            {
                abort_and_join_writer(tx, &abort, handle).await;
                bail!("CBZ writer closed unexpectedly.");
            }
        }
    }

    if cancel.load(AtomicOrdering::Relaxed) {
        abort_and_join_writer(tx, &abort, handle).await;
        bail!("Download cancelled.");
    }

    on_progress(ComicVolumeProgress {
        frac: 0.99,
        pages_done: total_pages,
        pages_total: total_pages,
        bytes_delta: 0,
        detail: "Finalizing CBZ volume…".to_owned(),
    });

    drop(tx);
    let (total_pages_written, per_chapter_written) =
        tokio::task::spawn_blocking(move || handle.join())
            .await
            .map_err(|e| anyhow::anyhow!("CBZ writer join error: {e}"))?
            .map_err(|_| anyhow::anyhow!("CBZ writer thread panicked"))??;

    for (ch_idx, written) in per_chapter_written.into_iter().enumerate() {
        if written == 0 {
            let chapter = &volume.chapters[ch_idx];
            bail!(
                "Couldn't download any pages for {} ({}).",
                volume.title,
                chapter.display_title
            );
        }
    }

    if total_pages_written == 0 {
        bail!("No comic pages were downloaded for {}.", volume.title);
    }

    Ok(())
}

async fn resolve_staged_chapter(
    client: &Client,
    chapter: &ComicChapter,
    provider_used: HiddenComicProvider,
    staged: Vec<StagedPage>,
    cancel: &AtomicBool,
) -> Result<Vec<ImagePayload>> {
    let mut failed_idx: Option<(usize, String)> = None;
    let mut ok_pages = Vec::with_capacity(staged.len());
    for (p_idx, res) in staged {
        match res {
            Ok(data) => ok_pages.push(data),
            Err(err) => {
                if failed_idx.is_none() {
                    failed_idx = Some((p_idx, err.to_string()));
                }
            }
        }
    }
    let Some((bad_page, reason)) = failed_idx else {
        return Ok(ok_pages);
    };
    if cancel.load(AtomicOrdering::Relaxed) {
        bail!("Download cancelled.");
    }
    if !chapter.fallback_sources.is_empty()
        && let Ok(fallback_pages) =
            download_chapter_pages_from_fallback(client, chapter, provider_used, cancel).await
    {
        return Ok(fallback_pages);
    }
    bail!(
        "Couldn't download page {} of {} ({reason}).",
        bad_page + 1,
        chapter.display_title
    )
}

fn build_volume_comic_info_xml(
    series: &ComicSeriesResult,
    volume: &ComicVolume,
    has_front_cover: bool,
) -> String {
    let vol_num = volume.volume_number.trim();
    let manga_tag = if series.direction.eq_ignore_ascii_case("rtl") {
        "YesAndRightToLeft"
    } else {
        "No"
    };
    build_comic_info_xml(&ComicInfoSpec {
        include_xsd_ns: false,
        title: volume.title.trim(),
        series: series.title.trim(),
        number: vol_num,
        volume: (!vol_num.is_empty()).then_some(vol_num),
        writer: series.author.trim(),
        summary: series.description.trim(),
        publisher: "",
        year: series.year.trim().parse::<u32>().ok(),
        language_iso: series.language.trim(),
        genres: (!series.tags.is_empty()).then(|| series.tags.join(", ")),
        manga: Some(manga_tag),
        front_cover_page0: has_front_cover,
        ..Default::default()
    })
}

fn sanitize_chapter_folder_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => ' ',
            _ => c,
        })
        .collect();
    let collapsed = collapse_whitespace(&cleaned);
    let truncated: String = collapsed.chars().take(64).collect();
    let trimmed = truncated.trim().trim_matches('.');
    if trimmed.is_empty() {
        "Chapter".to_owned()
    } else {
        trimmed.to_owned()
    }
}
