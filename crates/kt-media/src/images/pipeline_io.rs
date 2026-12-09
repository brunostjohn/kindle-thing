use super::page_decode::prepare_single_page_bytes;
use super::page_rgb::prepare_single_page_rgb;
use super::spool::{DecodeBudget, MediaSpool};
use super::stitch::AutoStitchPipeline;
use super::types::{
    ComicPageInputs, CustomPageSession, ImageOptions, PassthroughSourceRef, PrepareStats,
    PreparedPage, RenderedPageSource, check_cancelled,
};
use crate::archives::CbtArchiveIndex;
use crate::tiles::PrecomputedPageAssets;
use anyhow::{Context, Result};
use image::RgbImage;
use std::{
    fs::{self, File},
    io::Read,
    path::PathBuf,
    sync::{Mutex, atomic::AtomicBool},
};

pub(super) enum WorkerReaderSeed {
    Folder,
    Cbz(zip::ZipArchive<File>),
    Cbt(File),
    Custom,
}

pub(super) enum WorkerReader<'w> {
    Folder,
    Cbz(zip::ZipArchive<File>),
    Cbt(File),
    Custom(Box<dyn CustomPageSession + 'w>),
}

pub(super) enum WorkerPageInput {
    RawBytes {
        label: PathBuf,
        bytes: Vec<u8>,
        passthrough_ref: Option<PassthroughSourceRef>,
    },
    DecodedRgb {
        label: PathBuf,
        rgb: RgbImage,
    },
}

pub(super) fn open_worker_seed(inputs: &ComicPageInputs<'_>) -> Result<WorkerReaderSeed> {
    match inputs {
        ComicPageInputs::Folder { .. } => Ok(WorkerReaderSeed::Folder),
        ComicPageInputs::Cbz { archive_path, .. } => {
            let file = File::open(archive_path)
                .with_context(|| format!("Couldn't open CBZ archive {}", archive_path.display()))?;
            let archive = zip::ZipArchive::new(file)
                .with_context(|| format!("Couldn't read CBZ archive {}", archive_path.display()))?;
            Ok(WorkerReaderSeed::Cbz(archive))
        }
        ComicPageInputs::Cbt { archive_path, .. }
        | ComicPageInputs::CbtIndexed { archive_path, .. } => {
            let file = File::open(archive_path)
                .with_context(|| format!("Couldn't open CBT archive {}", archive_path.display()))?;
            Ok(WorkerReaderSeed::Cbt(file))
        }
        ComicPageInputs::Custom { .. } => Ok(WorkerReaderSeed::Custom),
    }
}

pub(super) fn init_worker_reader<'a>(
    seed: WorkerReaderSeed,
    inputs: &ComicPageInputs<'a>,
) -> WorkerReader<'a> {
    match (seed, inputs) {
        (WorkerReaderSeed::Folder, _) => WorkerReader::Folder,
        (WorkerReaderSeed::Cbz(archive), _) => WorkerReader::Cbz(archive),
        (WorkerReaderSeed::Cbt(file), _) => WorkerReader::Cbt(file),
        (WorkerReaderSeed::Custom, ComicPageInputs::Custom { source, .. }) => {
            WorkerReader::Custom((*source).create_worker_session())
        }
        _ => unreachable!(),
    }
}

pub(super) fn read_worker_entry<'a>(
    inputs: &ComicPageInputs<'a>,
    reader: &mut WorkerReader<'a>,
    idx: usize,
    trim_start: usize,
    cbt_index_ref: Option<&CbtArchiveIndex>,
    budget: &DecodeBudget,
) -> Result<WorkerPageInput> {
    match (inputs, reader) {
        (ComicPageInputs::Folder { paths, .. }, WorkerReader::Folder) => {
            let p = &paths[idx];
            let bytes = fs::read(p).with_context(|| format!("Couldn't read {}", p.display()))?;
            let passthrough_ref = Some(PassthroughSourceRef {
                path: p.clone(),
                offset: 0,
                len: bytes.len() as u64,
            });
            Ok(WorkerPageInput::RawBytes {
                label: p.clone(),
                bytes,
                passthrough_ref,
            })
        }
        (ComicPageInputs::Cbz { entries, .. }, WorkerReader::Cbz(archive)) => {
            let name = &entries[idx];
            let mut entry = archive
                .by_name(name)
                .with_context(|| format!("Couldn't read {name} from CBZ archive"))?;
            let mut buf = Vec::with_capacity(entry.size().min(64 * 1024 * 1024) as usize);
            entry.read_to_end(&mut buf)?;
            Ok(WorkerPageInput::RawBytes {
                label: PathBuf::from(name),
                bytes: buf,
                passthrough_ref: None,
            })
        }
        (
            ComicPageInputs::Cbt {
                archive_path,
                entries,
            }
            | ComicPageInputs::CbtIndexed {
                archive_path,
                entries,
                ..
            },
            WorkerReader::Cbt(file),
        ) => {
            let name = &entries[idx];
            let idx_ref = cbt_index_ref.unwrap();
            let buf = idx_ref.read_entry_with_file(file, name)?;
            let passthrough_ref =
                idx_ref
                    .entry_span(name)
                    .map(|(offset, len)| PassthroughSourceRef {
                        path: archive_path.to_path_buf(),
                        offset,
                        len,
                    });
            Ok(WorkerPageInput::RawBytes {
                label: PathBuf::from(name),
                bytes: buf,
                passthrough_ref,
            })
        }
        (
            ComicPageInputs::Custom {
                source,
                target_max_dim,
            },
            WorkerReader::Custom(session),
        ) => {
            let raw_idx = trim_start + idx;
            let label = PathBuf::from(source.page_label(raw_idx));
            let est = (*target_max_dim as usize)
                .saturating_mul(*target_max_dim as usize)
                .saturating_mul(4)
                .min(32 * 1024 * 1024);
            let _permit = budget.acquire(est);
            match session.extract_page(raw_idx, *target_max_dim)? {
                RenderedPageSource::RawJpeg(bytes) => Ok(WorkerPageInput::RawBytes {
                    label,
                    bytes,
                    passthrough_ref: None,
                }),
                RenderedPageSource::Rgb(rgb) => Ok(WorkerPageInput::DecodedRgb { label, rgb }),
            }
        }
        _ => unreachable!(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_auto_stitch_comic<'a, F>(
    inputs: &ComicPageInputs<'a>,
    chapters: &[Option<String>],
    total: usize,
    trim_start: usize,
    cbt_index_ref: Option<&CbtArchiveIndex>,
    options: &ImageOptions,
    budget: &DecodeBudget,
    spool: Option<&Mutex<MediaSpool>>,
    cancel: Option<&AtomicBool>,
    mut progress: F,
) -> Result<(Vec<PreparedPage>, Vec<PrecomputedPageAssets>)>
where
    F: FnMut(PrepareStats),
{
    let mut worker_reader = init_worker_reader(open_worker_seed(inputs)?, inputs);
    let mut pipe = AutoStitchPipeline::new(total);
    for (idx, chapter) in chapters.iter().enumerate().take(total) {
        check_cancelled(cancel)?;
        let page_input = read_worker_entry(
            inputs,
            &mut worker_reader,
            idx,
            trim_start,
            cbt_index_ref,
            budget,
        )?;
        check_cancelled(cancel)?;
        let is_chapter_boundary = chapter.is_some()
            || options
                .chapter_starts
                .contains(&idx.saturating_add(trim_start));
        match page_input {
            WorkerPageInput::RawBytes {
                label,
                bytes,
                passthrough_ref,
            } => pipe.push_raw(
                idx,
                label,
                bytes,
                passthrough_ref,
                chapter.clone(),
                is_chapter_boundary,
                options,
                budget,
                spool,
                &mut progress,
            )?,
            WorkerPageInput::DecodedRgb { label, rgb } => pipe.push_rgb(
                idx,
                label,
                rgb,
                chapter.clone(),
                is_chapter_boundary,
                options,
                budget,
                spool,
                &mut progress,
            )?,
        }
    }
    check_cancelled(cancel)?;
    pipe.finish(options, spool, &mut progress)?;
    if let Some(spool_lock) = spool {
        spool_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Media spool lock poisoned."))?
            .flush()?;
    }
    Ok((pipe.pages, pipe.precomputed))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_single_threaded_comic<'a, F>(
    inputs: &ComicPageInputs<'a>,
    chapters: &[Option<String>],
    total: usize,
    trim_start: usize,
    cbt_index_ref: Option<&CbtArchiveIndex>,
    options: &ImageOptions,
    budget: &DecodeBudget,
    spool: Option<&Mutex<MediaSpool>>,
    cancel: Option<&AtomicBool>,
    mut progress: F,
) -> Result<(Vec<PreparedPage>, Vec<PrecomputedPageAssets>)>
where
    F: FnMut(PrepareStats),
{
    let mut worker_reader = init_worker_reader(open_worker_seed(inputs)?, inputs);
    let mut decode_buf = Vec::new();
    let mut pages = Vec::with_capacity(total);
    let mut precomputed = Vec::with_capacity(total);
    let mut src_acc = 0u64;
    let mut out_acc = 0u64;
    for (idx, chapter) in chapters.iter().enumerate().take(total) {
        check_cancelled(cancel)?;
        let page_input = read_worker_entry(
            inputs,
            &mut worker_reader,
            idx,
            trim_start,
            cbt_index_ref,
            budget,
        )?;
        check_cancelled(cancel)?;
        let (batch, batch_pre) = match page_input {
            WorkerPageInput::RawBytes {
                label,
                bytes,
                passthrough_ref,
            } => prepare_single_page_bytes(
                idx,
                &label,
                bytes,
                passthrough_ref.as_ref(),
                chapter.clone(),
                options,
                budget,
                spool,
                &mut decode_buf,
            )?,
            WorkerPageInput::DecodedRgb { label, rgb } => prepare_single_page_rgb(
                idx,
                &label,
                rgb,
                chapter.clone(),
                options,
                budget,
                spool,
                &mut decode_buf,
            )?,
        };
        for p in &batch {
            src_acc += p.source_bytes;
            out_acc += p.bytes;
        }
        pages.extend(batch);
        precomputed.extend(batch_pre);
        progress(PrepareStats {
            done: idx + 1,
            total,
            source_bytes: src_acc,
            output_bytes: out_acc,
        });
    }
    check_cancelled(cancel)?;
    if let Some(spool_lock) = spool {
        spool_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Media spool lock poisoned."))?
            .flush()?;
    }
    Ok((pages, precomputed))
}
