//! Simulated book/comic KFX conversion and USB transfer progress for Fake UI mode.

use super::{
    FakeWorkerState, WaitOutcome,
    covers::{
        fake_hash_prefix, fake_meta_key, generate_fake_cover_jpeg, sanitize_fake_filename_stem,
    },
};
use crate::{
    books::ConvertJob,
    device::RemoteBookEntry,
    event::{Event, Stage, emit},
    images::is_comic_source,
    metadata::{normalize_asin, resolve_series_kfx_metadata},
    request::{ErrorScope, Request},
};
use async_channel::Sender;
use kt_core::settings::DeviceFolderLayout;
use std::{fs, path::Path, sync::mpsc};

/// Returns `true` if the fake worker received `Request::Shutdown` mid-run and should exit.
pub(super) fn handle_run_job(
    root: &Path,
    job: ConvertJob,
    copy: bool,
    folder_layout: DeviceFolderLayout,
    state: &mut FakeWorkerState,
    requests: &mpsc::Receiver<Request>,
    events: &Sender<Event>,
) -> bool {
    let id = job.id.clone();
    let lower_title = job.title.to_ascii_lowercase();
    if lower_title.contains("drm") || lower_title.contains("fail") {
        match state.sleep_or_cancel(250, Some(&id), requests, events) {
            WaitOutcome::Shutdown => return true,
            WaitOutcome::Cancelled => {
                emit(events, Event::Cancelled { id });
                return false;
            }
            WaitOutcome::Completed => {}
        }
        emit(
            events,
            Event::Error {
                id: Some(id),
                scope: ErrorScope::Book,
                message: "DRM-protected books are not supported.".into(),
            },
        );
        return false;
    }

    let is_comic = is_comic_source(&job.source) || job.pdf_comic;
    let folder = root.join("books").join(&id);
    let _ = fs::create_dir_all(&folder);
    let output = folder.join("book.kfx");
    let meta_path = folder.join(".fake-meta");
    let meta_key = fake_meta_key(&job);
    let cached = output.is_file() && fs::read_to_string(&meta_path).is_ok_and(|s| s == meta_key);

    let fake_bytes: u64 = if is_comic {
        if job.compress {
            72_351_744
        } else {
            192_937_984
        }
    } else {
        2_411_724
    };

    let mut wait_outcome = WaitOutcome::Completed;
    if cached {
        if copy {
            emit(
                events,
                Event::Progress {
                    id: id.clone(),
                    stage: Stage::Copying,
                    message: "Using converted book · preparing copy…".into(),
                    progress: 0.03,
                },
            );
            wait_outcome = state.sleep_or_cancel(160, Some(&id), requests, events);
        }
    } else {
        let conv_scale = if copy { 0.70 } else { 1.0 };
        let steps: &[(&str, f32)] = if is_comic {
            &[
                ("Scanning original files…", 0.02),
                ("Preparing page 1 of 24…", 0.06),
                ("Preparing page 4 of 24 · 48% smaller", 0.18),
                ("Preparing page 9 of 24 · 54% smaller", 0.34),
                ("Preparing page 15 of 24 · 59% smaller", 0.52),
                ("Preparing page 20 of 24 · 61% smaller", 0.68),
                ("Preparing page 24 of 24 · 62% smaller", 0.80),
                ("Building the comic · packing page 24 of 24", 0.90),
                ("Building the comic · streaming KFX to disk", 0.97),
            ]
        } else {
            &[
                ("Scanning original files…", 0.03),
                ("Opening EPUB archive", 0.10),
                ("Reading EPUB metadata and table of contents", 0.18),
                ("Converting chapter 1 of 12", 0.30),
                ("Converting chapter 5 of 12", 0.48),
                ("Converting chapter 9 of 12", 0.66),
                ("Converting chapter 12 of 12", 0.80),
                ("Assembling reflowable KFX (13 sections)", 0.90),
                ("Streaming KFX file to disk", 0.97),
            ]
        };

        for &(msg, frac) in steps {
            emit(
                events,
                Event::Progress {
                    id: id.clone(),
                    stage: Stage::Converting,
                    message: msg.into(),
                    progress: frac * conv_scale,
                },
            );
            wait_outcome = state.sleep_or_cancel(130, Some(&id), requests, events);
            if wait_outcome != WaitOutcome::Completed {
                break;
            }
        }
    }

    match wait_outcome {
        WaitOutcome::Shutdown => return true,
        WaitOutcome::Cancelled => {
            emit(events, Event::Cancelled { id });
            return false;
        }
        WaitOutcome::Completed => {}
    }

    if !cached {
        let _ = fs::write(&output, b"FAKE_KFX_OUTPUT");
        let _ = fs::write(&meta_path, &meta_key);
    }

    emit(
        events,
        Event::Converted {
            id: id.clone(),
            output,
            bytes: fake_bytes,
            cover: None,
            volume_count: 1,
            split_notice: None,
        },
    );

    if !copy {
        emit(events, Event::Finished { id, copied: false });
        return false;
    }

    let copy_start = if cached { 0.03f32 } else { 0.72f32 };

    if !state.detected {
        emit(
            events,
            Event::Error {
                id: Some(id),
                scope: ErrorScope::Book,
                message: "Connect your Kindle with a USB data cable, then try again.".into(),
            },
        );
        return false;
    }

    if !state.connected {
        emit(
            events,
            Event::Progress {
                id: id.clone(),
                stage: Stage::Copying,
                message: "Connecting to Kindle over USB…".into(),
                progress: copy_start,
            },
        );
        match state.sleep_or_cancel(200, Some(&id), requests, events) {
            WaitOutcome::Shutdown => return true,
            WaitOutcome::Cancelled => {
                emit(events, Event::Cancelled { id });
                return false;
            }
            WaitOutcome::Completed => {}
        }
        if !state.detected {
            emit(
                events,
                Event::Error {
                    id: Some(id),
                    scope: ErrorScope::Book,
                    message: "Kindle was unplugged while connecting.".into(),
                },
            );
            return false;
        }
        state.connected = true;
        state.emit_device(events, false);
    }

    let total_mb = fake_bytes as f64 / 1_048_576.0;
    let mut unplugged_mid_copy = false;
    let mut copy_outcome = WaitOutcome::Completed;
    for step in 1..=8 {
        if !state.detected {
            unplugged_mid_copy = true;
            break;
        }
        let frac = step as f32 / 8.0;
        let done_mb = total_mb * frac as f64;
        let speed = 26.4 + (step % 3) as f64 * 1.3;
        emit(
            events,
            Event::Progress {
                id: id.clone(),
                stage: Stage::Copying,
                message: format!(
                    "Copying to Kindle · {done_mb:.1} / {total_mb:.1} MB ({speed:.1} MB/s)"
                ),
                progress: copy_start + (1.0 - copy_start) * frac,
            },
        );
        copy_outcome = state.sleep_or_cancel(125, Some(&id), requests, events);
        if copy_outcome != WaitOutcome::Completed {
            break;
        }
    }
    match copy_outcome {
        WaitOutcome::Shutdown => return true,
        WaitOutcome::Cancelled => {
            emit(events, Event::Cancelled { id });
            return false;
        }
        WaitOutcome::Completed => {}
    }
    if unplugged_mid_copy || !state.detected {
        state.connected = false;
        emit(
            events,
            Event::Error {
                id: Some(id),
                scope: ErrorScope::Book,
                message: "Kindle was unplugged during transfer.".into(),
            },
        );
        return false;
    }

    let (effective_title, _) = resolve_series_kfx_metadata(
        &job.title,
        &job.sort_title,
        &job.series,
        &job.series_index,
        job.series_title_format,
    );
    let slug = sanitize_fake_filename_stem(&effective_title);
    let hash_prefix = fake_hash_prefix(&id, &effective_title);
    let filename = format!("{slug}-{hash_prefix}.kfx");
    let subfolders = folder_layout.subfolders(&job.author, &job.series);
    let relative_path = if subfolders.is_empty() {
        filename.clone()
    } else {
        format!("{}/{filename}", subfolders.join("/"))
    };
    let cover_jpeg = generate_fake_cover_jpeg(state.cover_seq);
    state.cover_seq += 1;
    let remote_entry = RemoteBookEntry {
        handle: state.next_device_handle,
        filename,
        size: fake_bytes,
        relative_path: relative_path.clone(),
        documents_path: format!("Kindle Thing/{relative_path}"),
        in_kindle_thing: true,
        title: effective_title,
        author: job.author.clone(),
        series: job.series.clone(),
        series_index: job.series_index.clone(),
        tags: job.tags.clone(),
        publisher: job.publisher.clone(),
        description: job.description.clone(),
        pub_date: job.pub_date.clone(),
        language: job.language.clone(),
        format: "KFX".into(),
        asin: normalize_asin(&job.asin),
        cde_content_type: if normalize_asin(&job.asin).is_some() {
            "EBOK".into()
        } else {
            "PDOC".into()
        },
        hash_prefix: Some(hash_prefix),
        cover_jpeg,
        ..Default::default()
    };
    state.next_device_handle += 1;
    if let Some(existing) = state
        .device_books
        .iter_mut()
        .find(|b| b.relative_path == relative_path)
    {
        *existing = remote_entry;
    } else {
        state.device_books.push(remote_entry);
    }

    emit(events, Event::Finished { id, copied: true });
    false
}
