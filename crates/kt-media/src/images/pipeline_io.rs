use super::page_decode::prepare_single_page_bytes;
use super::page_rgb::prepare_single_page_rgb;
use super::spool::{DecodeBudget, MediaSpool};
use super::stitch::run_parallel_auto_stitch;
use super::types::{
    ComicPageInputs, CustomPageSession, ImageOptions, PassthroughSourceRef, PrepareStats,
    PreparedPage, RenderedPageSource, check_cancelled,
};
use crate::archives::CbtArchiveIndex;
use crate::tiles::PrecomputedPageAssets;
use anyhow::{Context, Result};
use image::RgbImage;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Mutex, atomic::AtomicBool},
};

#[derive(Clone, Copy, Debug)]
pub(super) struct CbzEntryIndex {
    pub(super) zip_index: usize,
    /// Exact `(data_offset, len)` inside the `.cbz` file when the entry is `Stored` and unencrypted,
    /// enabling O(1) direct `File` seeks across all workers and zero-copy KFX passthrough.
    pub(super) stored_span: Option<(u64, u64)>,
}

/// Single-parse CBZ central-directory index built ONCE before spawning image workers.
pub(super) struct CbzFastIndex {
    pub(super) entries: Vec<CbzEntryIndex>,
    pub(super) has_compressed: bool,
}

impl CbzFastIndex {
    pub(super) fn open(
        archive_path: &Path,
        entries: &[String],
    ) -> Result<(Self, Option<zip::ZipArchive<File>>)> {
        let file = File::open(archive_path)
            .with_context(|| format!("Couldn't open CBZ archive {}", archive_path.display()))?;
        let mut archive = zip::ZipArchive::new(file)
            .with_context(|| format!("Couldn't read CBZ archive {}", archive_path.display()))?;
        let mut by_name: HashMap<String, usize> = HashMap::with_capacity(archive.len());
        for i in 0..archive.len() {
            if let Some(Ok(name)) = archive.name_for_index(i) {
                by_name.entry(name.into_owned()).or_insert(i);
            }
        }
        let mut indexed = Vec::with_capacity(entries.len());
        let mut has_compressed = false;
        for name in entries {
            let &zip_index = by_name
                .get(name)
                .with_context(|| format!("Couldn't find {name} in CBZ archive"))?;
            let is_stored = archive.by_index_data(zip_index).is_ok_and(|meta| {
                meta.compression() == zip::CompressionMethod::Stored && !meta.encrypted()
            });
            let stored_span = if is_stored {
                archive
                    .by_index_raw(zip_index)
                    .ok()
                    .and_then(|raw| raw.data_start().map(|off| (off, raw.compressed_size())))
            } else {
                None
            };
            if stored_span.is_none() {
                has_compressed = true;
            }
            indexed.push(CbzEntryIndex {
                zip_index,
                stored_span,
            });
        }
        let seed_archive = has_compressed.then_some(archive);
        Ok((
            Self {
                entries: indexed,
                has_compressed,
            },
            seed_archive,
        ))
    }
}

pub(super) struct CbzWorkerState {
    raw_file: File,
    archive: Option<zip::ZipArchive<File>>,
}

pub(super) enum WorkerReaderSeed {
    Folder,
    Cbz(CbzWorkerState),
    Cbt(File),
    Custom,
}

pub(super) enum WorkerReader<'w> {
    Folder,
    Cbz(CbzWorkerState),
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

pub(super) fn open_worker_seed(
    inputs: &ComicPageInputs<'_>,
    cbz_index: Option<&CbzFastIndex>,
    preopened_cbz: Option<zip::ZipArchive<File>>,
) -> Result<WorkerReaderSeed> {
    match inputs {
        ComicPageInputs::Folder { .. } => Ok(WorkerReaderSeed::Folder),
        ComicPageInputs::Cbz { archive_path, .. } => {
            let raw_file = File::open(archive_path)
                .with_context(|| format!("Couldn't open CBZ archive {}", archive_path.display()))?;
            let need_zip = cbz_index.is_none_or(|idx| idx.has_compressed);
            let archive = if let Some(existing) = preopened_cbz {
                Some(existing)
            } else if need_zip {
                let zf = File::open(archive_path).with_context(|| {
                    format!("Couldn't open CBZ archive {}", archive_path.display())
                })?;
                Some(zip::ZipArchive::new(zf).with_context(|| {
                    format!("Couldn't read CBZ archive {}", archive_path.display())
                })?)
            } else {
                None
            };
            Ok(WorkerReaderSeed::Cbz(CbzWorkerState { raw_file, archive }))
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
        (WorkerReaderSeed::Cbz(state), _) => WorkerReader::Cbz(state),
        (WorkerReaderSeed::Cbt(file), _) => WorkerReader::Cbt(file),
        (WorkerReaderSeed::Custom, ComicPageInputs::Custom { source, .. }) => {
            WorkerReader::Custom((*source).create_worker_session())
        }
        _ => unreachable!(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn read_worker_entry<'a>(
    inputs: &ComicPageInputs<'a>,
    reader: &mut WorkerReader<'a>,
    idx: usize,
    trim_start: usize,
    cbz_index_ref: Option<&CbzFastIndex>,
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
        (
            ComicPageInputs::Cbz {
                archive_path,
                entries,
            },
            WorkerReader::Cbz(state),
        ) => {
            let name = &entries[idx];
            if let Some(entry_meta) = cbz_index_ref.and_then(|ci| ci.entries.get(idx)) {
                if let Some((offset, len)) = entry_meta.stored_span {
                    let size =
                        usize::try_from(len).context("CBZ page exceeds addressable memory")?;
                    let mut buf = vec![0u8; size];
                    state.raw_file.seek(SeekFrom::Start(offset))?;
                    state.raw_file.read_exact(&mut buf)?;
                    return Ok(WorkerPageInput::RawBytes {
                        label: PathBuf::from(name),
                        bytes: buf,
                        passthrough_ref: Some(PassthroughSourceRef {
                            path: archive_path.to_path_buf(),
                            offset,
                            len,
                        }),
                    });
                }
                let archive = state
                    .archive
                    .as_mut()
                    .context("Missing ZipArchive handle for compressed CBZ entry")?;
                let mut entry = archive
                    .by_index(entry_meta.zip_index)
                    .with_context(|| format!("Couldn't read {name} from CBZ archive"))?;
                let mut buf = Vec::with_capacity(entry.size().min(128 * 1024 * 1024) as usize);
                entry.read_to_end(&mut buf)?;
                return Ok(WorkerPageInput::RawBytes {
                    label: PathBuf::from(name),
                    bytes: buf,
                    passthrough_ref: None,
                });
            }
            let archive = state
                .archive
                .as_mut()
                .context("Missing ZipArchive handle for CBZ entry")?;
            let mut entry = archive
                .by_name(name)
                .with_context(|| format!("Couldn't read {name} from CBZ archive"))?;
            let mut buf = Vec::with_capacity(entry.size().min(128 * 1024 * 1024) as usize);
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
    cbz_index_ref: Option<&CbzFastIndex>,
    preopened_cbz: Option<zip::ZipArchive<File>>,
    cbt_index_ref: Option<&CbtArchiveIndex>,
    options: &ImageOptions,
    budget: &DecodeBudget,
    spool: Option<&Mutex<MediaSpool>>,
    cancel: Option<&AtomicBool>,
    progress: F,
) -> Result<(Vec<PreparedPage>, Vec<PrecomputedPageAssets>)>
where
    F: FnMut(PrepareStats) + Send,
{
    let mut worker_reader = init_worker_reader(
        open_worker_seed(inputs, cbz_index_ref, preopened_cbz)?,
        inputs,
    );
    let (pages, precomputed, ()) = run_parallel_auto_stitch(
        total,
        options,
        budget,
        spool,
        cancel,
        progress,
        |emitter, _| {
            for (idx, chapter) in chapters.iter().enumerate().take(total) {
                check_cancelled(cancel)?;
                if emitter.is_stopped() {
                    break;
                }
                let page_input = read_worker_entry(
                    inputs,
                    &mut worker_reader,
                    idx,
                    trim_start,
                    cbz_index_ref,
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
                    } => emitter.push_raw(
                        idx,
                        label,
                        bytes,
                        passthrough_ref,
                        chapter.clone(),
                        is_chapter_boundary,
                        options,
                    )?,
                    WorkerPageInput::DecodedRgb { label, rgb } => emitter.push_rgb(
                        idx,
                        label,
                        rgb,
                        chapter.clone(),
                        is_chapter_boundary,
                        options,
                    ),
                }
            }
            Ok(())
        },
    )?;
    Ok((pages, precomputed))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_single_threaded_comic<'a, F>(
    inputs: &ComicPageInputs<'a>,
    chapters: &[Option<String>],
    total: usize,
    trim_start: usize,
    cbz_index_ref: Option<&CbzFastIndex>,
    preopened_cbz: Option<zip::ZipArchive<File>>,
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
    let mut worker_reader = init_worker_reader(
        open_worker_seed(inputs, cbz_index_ref, preopened_cbz)?,
        inputs,
    );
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
            cbz_index_ref,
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
