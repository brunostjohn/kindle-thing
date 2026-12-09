//! Fake worker handlers for Kindle Reader Notes (clippings/vocab) and `.sdr` backups/restores.

use super::{
    FakeWorkerState,
    device_seed::create_fake_sdr_backup,
    reader_notes::{fake_sample_clippings, fake_sample_vocab},
};
use crate::{
    clippings::export_clippings_to_dir,
    event::{Event, emit},
    request::{ErrorScope, Request},
    sdr_backup::list_sdr_backups,
    vocab::export_vocab_bundle_to_dir,
};
use async_channel::Sender;
use std::path::Path;

pub(super) fn try_handle_sdr_notes_request(
    request: Request,
    root: &Path,
    state: &mut FakeWorkerState,
    events: &Sender<Event>,
) -> Option<Request> {
    match request {
        Request::LoadClippingsAndVocab => {
            if !state.detected {
                emit(
                    events,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::ReaderNotes,
                        message: "Connect your Kindle first.".into(),
                    },
                );
                return None;
            }
            state.connected = true;
            state.emit_device(events, false);
            emit(
                events,
                Event::ReaderNotesLoaded {
                    clippings: fake_sample_clippings(),
                    vocab: fake_sample_vocab(),
                },
            );
            None
        }
        Request::ExportVocab { entries, dest_dir } => {
            let count = entries.len();
            match export_vocab_bundle_to_dir(&entries, &dest_dir) {
                Ok(_) => emit(events, Event::VocabExported { count, dest_dir }),
                Err(err) => emit(
                    events,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::ReaderNotes,
                        message: err.to_string(),
                    },
                ),
            }
            None
        }
        Request::ExportClippingsData { books, dest_dir } => {
            let count: usize = books.iter().map(|b| b.entries.len()).sum();
            let book_count = books.len();
            match export_clippings_to_dir(&books, &dest_dir) {
                Ok(_) => emit(
                    events,
                    Event::ClippingsExported {
                        count,
                        book_count,
                        dest_dir,
                    },
                ),
                Err(err) => emit(
                    events,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::ReaderNotes,
                        message: err.to_string(),
                    },
                ),
            }
            None
        }
        Request::BackupDeviceSdrs => {
            if !state.detected {
                emit(
                    events,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::Sdr,
                        message: "Connect your Kindle first.".into(),
                    },
                );
                return None;
            }
            state.connected = true;
            state.emit_device(events, false);
            match create_fake_sdr_backup(root, &state.device_books) {
                Ok((summary, all_backups)) => emit(
                    events,
                    Event::SdrBackupFinished {
                        summary,
                        all_backups,
                    },
                ),
                Err(err) => emit(
                    events,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::Sdr,
                        message: err.to_string(),
                    },
                ),
            }
            None
        }
        Request::RestoreDeviceSdrs { backup_dir } => {
            if !state.detected {
                emit(
                    events,
                    Event::Error {
                        id: None,
                        scope: ErrorScope::Sdr,
                        message: "Connect your Kindle first.".into(),
                    },
                );
                return None;
            }
            state.connected = true;
            state.emit_device(events, false);
            let label = backup_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("backup");
            emit(
                events,
                Event::DeviceActionDone {
                    message: format!("Restored reading state from {label} to Fake Kindle."),
                },
            );
            None
        }
        Request::ListSdrBackups => {
            let backups = list_sdr_backups(&root.join("sdr-backups"));
            emit(events, Event::SdrBackupsListed { backups });
            None
        }
        other => Some(other),
    }
}
