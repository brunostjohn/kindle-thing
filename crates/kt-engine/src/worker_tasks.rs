//! Conversion, splitting, exporting, web-article import, and merge handlers for the engine worker.

use crate::{
    books::{ConvertJob, convert_cancellable, export_book_bundle},
    cancel::{CancelMap, acquire_cancel_flag, is_cancelled_error},
    doc_formats,
    event::{Event, Stage, emit},
    logging::append_log,
    merger, progress,
    request::ErrorScope,
    splitter,
    usb_copy::UsbCopyJob,
    usb_worker::UsbCommand,
    web_article,
};
use anyhow::{Context, Result};
use async_channel::Sender;
use kt_core::settings::DeviceFolderLayout;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::Ordering, mpsc},
};
use uuid::Uuid;

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_split_comic_volume(
    id: String,
    source: PathBuf,
    dest_dir: PathBuf,
    base_name: String,
    mode: splitter::SplitMode,
    trim_leading: usize,
    trim_trailing: usize,
    cancel_flags: &CancelMap,
    events: &Sender<Event>,
    log_lock: &Arc<Mutex<()>>,
    log_path: &Path,
) -> Result<()> {
    let Some((cancel_flag, cancel_guard)) = acquire_cancel_flag(cancel_flags, &id) else {
        emit(events, Event::Cancelled { id });
        return Ok(());
    };
    let events_bg = events.clone();
    let log_lock_bg = Arc::clone(log_lock);
    let log_path_bg = log_path.to_path_buf();
    std::thread::Builder::new()
        .name("kindle-thing-split".into())
        .spawn(move || {
            let _cancel_guard = cancel_guard;
            let mut split_throttler = progress::ProgressThrottler::default_cadence();
            let events_split = events_bg.clone();
            match splitter::split_comic_into_cbz_volumes(
                &source,
                &dest_dir,
                &base_name,
                mode,
                trim_leading,
                trim_trailing,
                Some(cancel_flag.as_ref()),
                move |done, total| {
                    if split_throttler.should_emit(done, total.max(1)) {
                        emit(
                            &events_split,
                            Event::TaskProgress {
                                message: format!(
                                    "Splitting comic volume · page {done} of {}",
                                    total.max(done)
                                ),
                                progress: (done as f32 / total.max(1) as f32).clamp(0.0, 1.0),
                            },
                        );
                    }
                },
            ) {
                Ok(split) => {
                    emit(
                        &events_bg,
                        Event::SplitFinished {
                            id,
                            output_paths: split.output_paths,
                            part_page_counts: split.part_page_counts,
                        },
                    );
                }
                Err(err) if is_cancelled_error(&err, &cancel_flag) => {
                    emit(&events_bg, Event::Cancelled { id });
                }
                Err(err) => {
                    append_log(
                        &log_lock_bg,
                        &log_path_bg,
                        &format!("Error during 'split_comic_volume' (id={id}): {err:#}"),
                    );
                    emit(
                        &events_bg,
                        Event::Error {
                            id: Some(id),
                            scope: ErrorScope::Split,
                            message: err.to_string(),
                        },
                    );
                }
            }
        })
        .context("Couldn't start comic volume splitter thread.")?;
    Ok(())
}

pub(crate) fn handle_export_book(
    id: String,
    output: PathBuf,
    dest_dir: PathBuf,
    title: String,
    events: &Sender<Event>,
    log_lock: &Arc<Mutex<()>>,
    log_path: &Path,
) -> Result<()> {
    let events_bg = events.clone();
    let log_lock_bg = Arc::clone(log_lock);
    let log_path_bg = log_path.to_path_buf();
    std::thread::Builder::new()
        .name("kindle-thing-export".into())
        .spawn(
            move || match export_book_bundle(&output, &dest_dir, &title) {
                Ok(exported_path) => {
                    emit(&events_bg, Event::ExportFinished { exported_path });
                }
                Err(err) => {
                    append_log(
                        &log_lock_bg,
                        &log_path_bg,
                        &format!("Error during 'export' (id={id}): {err:#}"),
                    );
                    emit(
                        &events_bg,
                        Event::Error {
                            id: Some(id),
                            scope: ErrorScope::Book,
                            message: err.to_string(),
                        },
                    );
                }
            },
        )
        .context("Couldn't start book export thread.")?;
    Ok(())
}

pub(crate) fn handle_import_web_article(root: &Path, events: &Sender<Event>, url: String) {
    let events_bg = events.clone();
    let staging_dir = root.join("staged");
    let _ = std::thread::Builder::new()
        .name("kindle-thing-web".into())
        .spawn(move || {
            let res = (|| -> Result<(PathBuf, String)> {
                let events_web = events_bg.clone();
                let book = web_article::fetch_web_article_as_book(&url, move |msg, frac| {
                    emit(
                        &events_web,
                        Event::TaskProgress {
                            message: msg.to_owned(),
                            progress: 0.90 * frac.clamp(0.0, 1.0),
                        },
                    );
                })?;
                emit(
                    &events_bg,
                    Event::TaskProgress {
                        message: "Packaging web article as EPUB…".into(),
                        progress: 0.94,
                    },
                );
                fs::create_dir_all(&staging_dir)?;
                let slug = staging_slug(&book.title);
                let fname = format!(
                    "{}-{}.epub",
                    if slug.is_empty() { "Article" } else { &slug },
                    &Uuid::new_v4().simple().to_string()[..6]
                );
                let dest = staging_dir.join(fname);
                doc_formats::write_normalized_book_as_epub(&book, &dest, "", "")?;
                Ok((dest, format!("Imported web article \"{}\".", book.title)))
            })();
            match res {
                Ok((path, notice)) => {
                    emit(&events_bg, Event::StagedSourceReady { path, notice });
                }
                Err(err) => {
                    emit(
                        &events_bg,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::UrlImport,
                            message: err.to_string(),
                        },
                    );
                }
            }
        });
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_merge_books(
    root: &Path,
    events: &Sender<Event>,
    paths: Vec<PathBuf>,
    title: String,
    author: String,
    series: String,
    volume: String,
    direction: String,
    is_comic: bool,
) {
    let events_bg = events.clone();
    let staging_dir = root.join("staged");
    let _ = std::thread::Builder::new()
        .name("kindle-thing-merge".into())
        .spawn(move || {
            let res = (|| -> Result<(PathBuf, String)> {
                fs::create_dir_all(&staging_dir)?;
                let slug = staging_slug(&title);
                let stem = if slug.is_empty() {
                    "Merged Volume"
                } else {
                    &slug
                };
                let uid = &Uuid::new_v4().simple().to_string()[..6];
                if is_comic {
                    let dest = staging_dir.join(format!("{stem}-{uid}.cbz"));
                    let events_merge = events_bg.clone();
                    let pages = merger::merge_comic_chapters_to_cbz(
                        &paths,
                        &dest,
                        &title,
                        &author,
                        (!series.trim().is_empty()).then_some(series.as_str()),
                        (!volume.trim().is_empty()).then_some(volume.as_str()),
                        &direction,
                        move |msg, frac| {
                            emit(
                                &events_merge,
                                Event::TaskProgress {
                                    message: msg.to_owned(),
                                    progress: frac.clamp(0.0, 1.0),
                                },
                            );
                        },
                    )?;
                    Ok((
                        dest,
                        format!(
                            "Merged {} comic chapters ({pages} pages) into \"{title}\".",
                            paths.len()
                        ),
                    ))
                } else {
                    let dest = staging_dir.join(format!("{stem}-{uid}.epub"));
                    let events_merge = events_bg.clone();
                    let chs = merger::merge_documents_to_epub(
                        &paths,
                        &dest,
                        &title,
                        &author,
                        move |msg, frac| {
                            emit(
                                &events_merge,
                                Event::TaskProgress {
                                    message: msg.to_owned(),
                                    progress: frac.clamp(0.0, 1.0),
                                },
                            );
                        },
                    )?;
                    Ok((
                        dest,
                        format!(
                            "Merged {} documents ({chs} chapters) into \"{title}\".",
                            paths.len()
                        ),
                    ))
                }
            })();
            match res {
                Ok((path, notice)) => {
                    emit(&events_bg, Event::StagedSourceReady { path, notice });
                }
                Err(err) => {
                    emit(
                        &events_bg,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Merge,
                            message: err.to_string(),
                        },
                    );
                }
            }
        });
}

pub(crate) fn handle_run_conversion(
    root: &Path,
    job: ConvertJob,
    copy: bool,
    folder_layout: DeviceFolderLayout,
    cancel_flags: &CancelMap,
    events: &Sender<Event>,
    usb_tx: &mpsc::SyncSender<UsbCommand>,
) -> Result<()> {
    Uuid::parse_str(&job.id).context("Invalid book identity.")?;
    let id = job.id.clone();
    let Some((cancel_flag, cancel_guard)) = acquire_cancel_flag(cancel_flags, &id) else {
        emit(events, Event::Cancelled { id });
        return Ok(());
    };
    let folder = root.join("books").join(&id);
    let mut last_progress = 0.0f32;
    let result = {
        let events_cb = events.clone();
        let id_cb = id.clone();
        let cancel_cb = Arc::clone(&cancel_flag);
        let mut emit_convert = move |stage: &str, message: &str, fraction: f32| {
            if cancel_cb.load(Ordering::Relaxed) {
                return;
            }
            let (out_stage, out_msg, scaled) = if copy {
                if stage == "ready" && message.starts_with("Using already converted") {
                    (
                        Stage::Copying,
                        "Using converted book · preparing copy…",
                        0.03,
                    )
                } else {
                    (
                        Stage::from_label(stage),
                        message,
                        0.70 * fraction.clamp(0.0, 1.0),
                    )
                }
            } else {
                (Stage::from_label(stage), message, fraction.clamp(0.0, 1.0))
            };
            let clamped = scaled.max(last_progress).min(1.0);
            last_progress = clamped;
            emit(
                &events_cb,
                Event::Progress {
                    id: id_cb.clone(),
                    stage: out_stage,
                    message: out_msg.to_owned(),
                    progress: clamped,
                },
            );
        };
        match convert_cancellable(&job, &folder, Some(cancel_flag.as_ref()), &mut emit_convert) {
            Ok(res) => res,
            Err(err) if is_cancelled_error(&err, &cancel_flag) => {
                emit(events, Event::Cancelled { id });
                return Ok(());
            }
            Err(err) => return Err(err),
        }
    };
    let total_output_bytes = result.total_bytes();
    let volume_count = result.volume_count();
    emit(
        events,
        Event::Converted {
            id: id.clone(),
            output: PathBuf::from(&result.output),
            bytes: total_output_bytes,
            cover: result
                .cover
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
            volume_count,
            split_notice: result.split_notice.clone(),
        },
    );

    if cancel_flag.load(Ordering::Relaxed) {
        emit(events, Event::Cancelled { id });
        return Ok(());
    }

    if copy {
        // Hand off to the dedicated bounded USB copy worker while keeping `cancel_guard`
        // alive until the USB transfer finishes or is cancelled, so Book N+1 can start
        // converting immediately on all CPU cores.
        usb_tx
            .send(UsbCommand::Copy(Box::new(UsbCopyJob {
                id,
                folder,
                output: PathBuf::from(result.output),
                sha256: result.sha256,
                bytes: result.bytes,
                cached: result.cached,
                title: result.title,
                author: job.author,
                series: job.series,
                folder_layout,
                replace_documents_path: job.replace_documents_path,
                extra_volumes: result.extra_volumes,
                cancel_flag,
                _cancel_guard: cancel_guard,
            })))
            .map_err(|_| anyhow::anyhow!("The Kindle USB transfer worker is unavailable."))?;
    } else {
        drop(cancel_guard);
        emit(events, Event::Finished { id, copied: false });
    }
    Ok(())
}

fn staging_slug(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim()
        .chars()
        .take(64)
        .collect()
}
