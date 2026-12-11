//! Offline Fake UI engine worker for UI prototyping, visual regression, and interactive demos.

mod calibre;
mod covers;
mod device_ops;
mod device_seed;
mod inspect;
mod library_ops;
mod metadata;
mod online;
mod preview;
mod reader_notes;
mod run_job;
mod sdr_notes_ops;
mod seed;

pub use seed::{create_extra_sample_source, seed_sample_books};

use crate::{
    device::RemoteBookEntry,
    event::{Event, emit},
    request::{ErrorScope, Request},
};
use async_channel::Sender;
use covers::FAKE_DEVICE_NAME;
use device_ops::{
    handle_cleanup_finished_books, handle_delete_device_book, handle_delete_device_books,
    handle_extract_device_clippings, handle_install_device_fonts, handle_list_device_books,
    handle_prepare_pdoc_upgrade, handle_pull_device_books, handle_swap_device_book_cover,
    handle_update_device_metadata, handle_update_device_metadata_batch,
};
use device_seed::seed_fake_device_books;
use kt_core::settings::KindleModel;
use library_ops::try_handle_library_request;
use online::try_handle_online_request;
use preview::{handle_preview_book_page, handle_preview_comic_page};
use run_job::handle_run_job;
use sdr_notes_ops::try_handle_sdr_notes_request;
use std::{collections::VecDeque, path::PathBuf, sync::mpsc, thread, time::Duration};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WaitOutcome {
    Completed,
    Cancelled,
    Shutdown,
}

pub(super) struct FakeWorkerState {
    pub(super) detected: bool,
    pub(super) connected: bool,
    pub(super) cover_seq: usize,
    pub(super) next_device_handle: u64,
    pub(super) backlog: VecDeque<Request>,
    pub(super) device_books: Vec<RemoteBookEntry>,
}

impl FakeWorkerState {
    pub(super) fn emit_device(&self, events: &Sender<Event>, released: bool) {
        emit(
            events,
            Event::Device {
                detected: self.detected,
                connected: self.connected,
                name: if self.detected {
                    FAKE_DEVICE_NAME.into()
                } else {
                    "Your Kindle".into()
                },
                serial: self.detected.then(|| "G0920X0123456789".to_owned()),
                released,
                free_bytes: self.connected.then_some(11_400_000_000),
                total_bytes: self.connected.then_some(14_500_000_000),
                detected_model: self.detected.then_some(KindleModel::Paperwhite12),
                supports_system_thumbnails: self.connected.then_some(true),
            },
        );
    }

    pub(super) fn sleep_or_cancel(
        &mut self,
        ms: u64,
        active_id: Option<&str>,
        requests: &mpsc::Receiver<Request>,
        events: &Sender<Event>,
    ) -> WaitOutcome {
        let steps = (ms / 25).max(1);
        for _ in 0..steps {
            thread::sleep(Duration::from_millis(25));
            while let Ok(req) = requests.try_recv() {
                match req {
                    Request::Shutdown => return WaitOutcome::Shutdown,
                    Request::Cancel { id } if active_id == Some(id.as_str()) => {
                        return WaitOutcome::Cancelled;
                    }
                    Request::FakeSetPlugged(plugged) => {
                        self.detected = plugged;
                        if !plugged {
                            self.connected = false;
                        }
                        self.emit_device(events, false);
                    }
                    other => self.backlog.push_back(other),
                }
            }
        }
        WaitOutcome::Completed
    }
}

pub fn run_fake_worker(root: PathBuf, requests: mpsc::Receiver<Request>, events: Sender<Event>) {
    let mut state = FakeWorkerState {
        detected: true,
        connected: false,
        cover_seq: 1,
        next_device_handle: 200,
        backlog: VecDeque::new(),
        device_books: seed_fake_device_books(),
    };

    emit(&events, Event::Hello);
    state.emit_device(&events, false);

    loop {
        let request = match state.backlog.pop_front() {
            Some(req) => req,
            None => match requests.recv() {
                Ok(req) => req,
                Err(_) => break,
            },
        };
        let Some(request) = try_handle_library_request(request, &root, &mut state, &events) else {
            continue;
        };
        let Some(request) = try_handle_sdr_notes_request(request, &root, &mut state, &events)
        else {
            continue;
        };
        let Some(request) = try_handle_online_request(request, &events) else {
            continue;
        };

        match request {
            Request::Shutdown => break,
            Request::UsbChanged => {}
            Request::FakeSetPlugged(plugged) => {
                state.detected = plugged;
                if !plugged {
                    state.connected = false;
                }
                state.emit_device(&events, false);
            }
            Request::Connect => {
                thread::sleep(Duration::from_millis(220));
                if !state.detected {
                    state.emit_device(&events, false);
                    emit(
                        &events,
                        Event::Error {
                            id: None,
                            scope: ErrorScope::Device,
                            message: "Connect your Kindle with a USB data cable, then try again."
                                .into(),
                        },
                    );
                    continue;
                }
                state.connected = true;
                state.emit_device(&events, false);
            }
            Request::Disconnect => {
                thread::sleep(Duration::from_millis(180));
                state.connected = false;
                state.emit_device(&events, true);
            }
            Request::Cancel { id } => {
                let before = state.backlog.len();
                state.backlog.retain(|queued| match queued {
                    Request::Run { job, .. } => job.id != id,
                    Request::SplitComicVolume { id: split_id, .. } => *split_id != id,
                    _ => true,
                });
                if state.backlog.len() < before {
                    emit(&events, Event::Cancelled { id });
                }
            }
            Request::PreviewComicPage {
                book_id,
                request_id,
                source,
                request,
            } => handle_preview_comic_page(&root, &events, book_id, request_id, &source, &request),
            Request::PreviewBookPage {
                book_id,
                request_id,
                source,
                request,
            } => handle_preview_book_page(&root, &events, book_id, request_id, &source, &request),
            Request::ListDeviceBooks => handle_list_device_books(&mut state, &events),
            Request::DeleteDeviceBook { filename } => {
                handle_delete_device_book(&mut state, &events, filename);
            }
            Request::DeleteDeviceBooks { filenames } => {
                handle_delete_device_books(&mut state, &events, filenames);
            }
            Request::CleanUpFinishedDeviceBooks { filenames } => {
                handle_cleanup_finished_books(&mut state, &events, filenames);
            }
            Request::UpdateDeviceBooksMetadata { options } => {
                handle_update_device_metadata(&mut state, &events, options);
            }
            Request::UpdateDeviceBooksMetadataBatch { patches } => {
                handle_update_device_metadata_batch(&mut state, &events, patches);
            }
            Request::PreparePdocToEbokUpgrade {
                request_id,
                books,
                target_paths,
                local_hints,
                ..
            } => handle_prepare_pdoc_upgrade(&events, request_id, books, target_paths, local_hints),
            Request::SwapDeviceBookCover {
                documents_path,
                cover_bytes,
            } => handle_swap_device_book_cover(&mut state, &events, documents_path, cover_bytes),
            Request::PullDeviceBooksForReprocess { targets } => {
                handle_pull_device_books(&root, &state, &events, targets);
            }
            Request::InstallDeviceFonts { paths } => {
                handle_install_device_fonts(&state, &events, paths);
            }
            Request::ExtractDeviceClippings { dest_dir } => {
                handle_extract_device_clippings(&state, &events, dest_dir);
            }
            Request::ScanCalibreLibrary {
                scan_id,
                root: lib_root,
            } => calibre::handle_scan_calibre_library(&root, &events, scan_id, lib_root),
            Request::Run {
                job,
                copy,
                folder_layout,
            } => {
                if handle_run_job(
                    &root,
                    job,
                    copy,
                    folder_layout,
                    &mut state,
                    &requests,
                    &events,
                ) {
                    break;
                }
            }
            // Handled by `try_handle_*_request` above.
            _ => {}
        }
    }

    emit(&events, Event::Closed);
}
