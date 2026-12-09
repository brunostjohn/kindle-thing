//! Dedicated single-owner USB/MTP/UMS serial worker for Kindle device operations and transfers.

use crate::{
    clippings,
    device::{self, KindleDevice, scan_connected_kindles, scan_mounted_kindle_volumes},
    event::{Event, emit, emit_connected_device, emit_device_books_batched},
    kfx,
    logging::append_log,
    request::ErrorScope,
    sdr_backup,
    usb_copy::{UsbCopyJob, run_usb_copy},
    usb_watcher::{emit_usb_state, emit_usb_state_with_volumes},
    vocab,
};
use anyhow::{Result, bail};
use async_channel::Sender;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
};

const USB_COPY_QUEUE_CAPACITY: usize = 2;

pub(crate) enum UsbCommand {
    UsbChanged,
    Connect,
    Disconnect,
    LoadClippingsAndVocab,
    BackupDeviceSdrs,
    RestoreDeviceSdrs {
        backup_dir: PathBuf,
    },
    ListDeviceBooks,
    DeleteDeviceBook {
        filename: String,
    },
    DeleteDeviceBooks {
        filenames: Vec<String>,
    },
    CleanUpFinishedDeviceBooks {
        filenames: Vec<String>,
    },
    UpdateDeviceBooksMetadata {
        options: Box<device::DeviceMetadataUpdateOptions>,
    },
    UpdateDeviceBooksMetadataBatch {
        patches: Vec<(String, kfx::KfxMetadataPatch)>,
    },
    SwapDeviceBookCover {
        documents_path: String,
        cover_bytes: Vec<u8>,
    },
    PullDeviceBooksForReprocess {
        targets: Vec<String>,
    },
    InstallDeviceFonts {
        paths: Vec<PathBuf>,
    },
    ExtractDeviceClippings {
        dest_dir: PathBuf,
    },
    Copy(Box<UsbCopyJob>),
}

impl UsbCommand {
    fn log_meta(&self) -> (&'static str, Option<String>, ErrorScope) {
        match self {
            Self::UsbChanged => ("usb_changed", None, ErrorScope::Device),
            Self::Connect => ("connect", None, ErrorScope::Device),
            Self::Disconnect => ("disconnect", None, ErrorScope::Device),
            Self::LoadClippingsAndVocab => {
                ("load_clippings_and_vocab", None, ErrorScope::ReaderNotes)
            }
            Self::BackupDeviceSdrs => ("backup_device_sdrs", None, ErrorScope::Sdr),
            Self::RestoreDeviceSdrs { .. } => ("restore_device_sdrs", None, ErrorScope::Sdr),
            Self::ListDeviceBooks => ("list_device_books", None, ErrorScope::Device),
            Self::DeleteDeviceBook { .. } => ("delete_device_book", None, ErrorScope::Device),
            Self::DeleteDeviceBooks { .. } => ("delete_device_books", None, ErrorScope::Device),
            Self::CleanUpFinishedDeviceBooks { .. } => {
                ("clean_up_finished_device_books", None, ErrorScope::Device)
            }
            Self::UpdateDeviceBooksMetadata { .. } => {
                ("update_device_books_metadata", None, ErrorScope::Device)
            }
            Self::UpdateDeviceBooksMetadataBatch { .. } => (
                "update_device_books_metadata_batch",
                None,
                ErrorScope::Device,
            ),
            Self::SwapDeviceBookCover { .. } => ("swap_device_book_cover", None, ErrorScope::Cover),
            Self::PullDeviceBooksForReprocess { .. } => {
                ("pull_device_books_for_reprocess", None, ErrorScope::Device)
            }
            Self::InstallDeviceFonts { .. } => ("install_device_fonts", None, ErrorScope::Device),
            Self::ExtractDeviceClippings { .. } => {
                ("extract_device_clippings", None, ErrorScope::Device)
            }
            Self::Copy(job) => ("run", Some(job.id.clone()), ErrorScope::Book),
        }
    }
}

fn emit_refreshed_device_books(device: &mut KindleDevice, events: &Sender<Event>) -> Result<()> {
    let books = device.list_books()?;
    let info = device.info();
    let (free_bytes, total_bytes) = (info.free_bytes, info.total_bytes);
    emit_connected_device(events, info);
    emit_device_books_batched(events, books, free_bytes, total_bytes);
    Ok(())
}

fn handle_usb_command(
    cmd: UsbCommand,
    root: &Path,
    device: &mut KindleDevice,
    events: &Sender<Event>,
    log_lock: &Mutex<()>,
    log_path: &Path,
) -> Result<()> {
    match cmd {
        UsbCommand::UsbChanged => {
            let kindles = scan_connected_kindles();
            let volumes = scan_mounted_kindle_volumes();
            if device.info().connected
                && ((kindles.is_empty() && volumes.is_empty()) || !device.is_session_alive())
            {
                let _ = device.disconnect();
            }
            emit_usb_state_with_volumes(device, &kindles, &volumes, events, false);
            Ok(())
        }
        UsbCommand::Connect => {
            let info = device.connect()?;
            emit_connected_device(events, info);
            Ok(())
        }
        UsbCommand::Disconnect => {
            let _ = device.eject();
            let kindles = scan_connected_kindles();
            emit_usb_state(device, &kindles, events, true);
            Ok(())
        }
        UsbCommand::LoadClippingsAndVocab => {
            let info = device.connect()?;
            emit_connected_device(events, info);
            let clippings = match device.read_clippings_text()? {
                Some(raw) => clippings::parse_clippings(&raw),
                None => Vec::new(),
            };
            let vocab = match device.read_vocab_db_with_wal()? {
                Some((bytes, wal_bytes)) => {
                    match vocab::parse_vocab_db_bytes_with_wal(&bytes, wal_bytes.as_deref()) {
                        Ok(entries) => entries,
                        Err(err) => {
                            append_log(
                                log_lock,
                                log_path,
                                &format!("Warning: couldn't parse vocab.db: {err:#}"),
                            );
                            Vec::new()
                        }
                    }
                }
                None => Vec::new(),
            };
            emit(events, Event::ReaderNotesLoaded { clippings, vocab });
            Ok(())
        }
        UsbCommand::BackupDeviceSdrs => {
            let backups_root = root.join("sdr-backups");
            let events_prog = events.clone();
            let summary =
                sdr_backup::backup_device_sdrs(device, &backups_root, move |msg, frac| {
                    emit(
                        &events_prog,
                        Event::TaskProgress {
                            message: msg.to_owned(),
                            progress: frac.clamp(0.0, 1.0),
                        },
                    );
                })?;
            emit_connected_device(events, device.info());
            let all_backups = sdr_backup::list_sdr_backups(&backups_root);
            emit(
                events,
                Event::SdrBackupFinished {
                    summary,
                    all_backups,
                },
            );
            Ok(())
        }
        UsbCommand::RestoreDeviceSdrs { backup_dir } => {
            device.set_defer_sync(true);
            let events_prog = events.clone();
            let restore_res =
                sdr_backup::restore_device_sdrs(device, &backup_dir, move |msg, frac| {
                    emit(
                        &events_prog,
                        Event::TaskProgress {
                            message: msg.to_owned(),
                            progress: frac.clamp(0.0, 1.0),
                        },
                    );
                });
            let flush_res = device.flush_writes();
            device.set_defer_sync(false);
            let (book_count, file_count) = restore_res?;
            flush_res?;
            emit_connected_device(events, device.info());
            emit(
                events,
                Event::DeviceActionDone {
                    message: if file_count == 0 {
                        "That backup did not contain any reading-state files to restore.".into()
                    } else {
                        format!(
                            "Restored reading state for {book_count} book{} ({file_count} file{}) onto your Kindle.",
                            if book_count == 1 { "" } else { "s" },
                            if file_count == 1 { "" } else { "s" },
                        )
                    },
                },
            );
            Ok(())
        }
        UsbCommand::ListDeviceBooks => emit_refreshed_device_books(device, events),
        UsbCommand::DeleteDeviceBook { filename } => {
            device.delete_book(&filename)?;
            emit_refreshed_device_books(device, events)?;
            emit(
                events,
                Event::DeviceActionDone {
                    message: format!("Removed \"{filename}\" from your Kindle."),
                },
            );
            Ok(())
        }
        UsbCommand::DeleteDeviceBooks { filenames } => {
            let removed = device.delete_books(&filenames)?;
            emit_refreshed_device_books(device, events)?;
            emit(
                events,
                Event::DeviceActionDone {
                    message: if removed == 1 {
                        "Removed 1 book from your Kindle.".into()
                    } else {
                        format!("Removed {removed} books from your Kindle.")
                    },
                },
            );
            Ok(())
        }
        UsbCommand::CleanUpFinishedDeviceBooks { filenames } => {
            let backups_root = root.join("sdr-backups");
            let events_prog = events.clone();
            let summary =
                sdr_backup::backup_device_sdrs(device, &backups_root, move |msg, frac| {
                    emit(
                        &events_prog,
                        Event::TaskProgress {
                            message: format!("Backing up notes before cleanup: {msg}"),
                            progress: (frac.clamp(0.0, 1.0)) * 0.65,
                        },
                    );
                })?;
            let all_backups = sdr_backup::list_sdr_backups(&backups_root);
            emit(
                events,
                Event::SdrBackupFinished {
                    summary,
                    all_backups,
                },
            );
            emit(
                events,
                Event::TaskProgress {
                    message: format!("Removing {} finished book(s)…", filenames.len()),
                    progress: 0.80,
                },
            );
            let removed = device.delete_books(&filenames)?;
            emit_refreshed_device_books(device, events)?;
            emit(
                events,
                Event::DeviceActionDone {
                    message: if removed == 1 {
                        "Backed up .sdr notes & removed 1 finished book from your Kindle.".into()
                    } else {
                        format!(
                            "Backed up .sdr notes & removed {removed} finished books from your Kindle."
                        )
                    },
                },
            );
            Ok(())
        }
        UsbCommand::UpdateDeviceBooksMetadata { options } => {
            let events_cb = events.clone();
            let report =
                device.update_books_metadata_in_place(&options, move |done, total, name| {
                    emit(
                        &events_cb,
                        Event::TaskProgress {
                            message: format!(
                                "Updating metadata on Kindle ({done} of {total}): {name}"
                            ),
                            progress: done as f32 / total.max(1) as f32,
                        },
                    );
                })?;
            emit_refreshed_device_books(device, events)?;
            emit(events, Event::DeviceMetadataUpdated { report });
            Ok(())
        }
        UsbCommand::UpdateDeviceBooksMetadataBatch { patches } => {
            let events_cb = events.clone();
            let report =
                device.update_books_metadata_batch(&patches, move |done, total, name| {
                    emit(
                        &events_cb,
                        Event::TaskProgress {
                            message: format!(
                                "Auto-grouping series on Kindle ({done} of {total}): {name}"
                            ),
                            progress: done as f32 / total.max(1) as f32,
                        },
                    );
                })?;
            emit_refreshed_device_books(device, events)?;
            emit(events, Event::DeviceMetadataUpdated { report });
            Ok(())
        }
        UsbCommand::SwapDeviceBookCover {
            documents_path,
            cover_bytes,
        } => {
            emit(
                events,
                Event::TaskProgress {
                    message: "Updating cover & lockscreen thumbnail on Kindle…".into(),
                    progress: 0.4,
                },
            );
            let (cover_jpeg, meta) =
                device.swap_book_cover_in_place(&documents_path, &cover_bytes)?;
            emit_connected_device(events, device.info());
            emit(
                events,
                Event::DeviceBookCoverSwapped {
                    documents_path,
                    cover_jpeg,
                    meta,
                },
            );
            Ok(())
        }
        UsbCommand::PullDeviceBooksForReprocess { targets } => {
            let dest_dir = root.join("device-reprocess");
            let events_cb = events.clone();
            let (books, errors) = device.download_books_for_reprocess(
                &targets,
                &dest_dir,
                move |done, total, name| {
                    emit(
                        &events_cb,
                        Event::TaskProgress {
                            message: format!("Downloading from Kindle ({done} of {total}): {name}"),
                            progress: done as f32 / total.max(1) as f32,
                        },
                    );
                },
            )?;
            emit_connected_device(events, device.info());
            emit(
                events,
                Event::DeviceBooksPulledForReprocess { books, errors },
            );
            Ok(())
        }
        UsbCommand::InstallDeviceFonts { paths } => {
            let count = device.install_fonts(&paths)?;
            emit_connected_device(events, device.info());
            emit(
                events,
                Event::DeviceActionDone {
                    message: if count == 0 {
                        "No new TTF/OTF fonts were installed (already on Kindle or unsupported)."
                            .into()
                    } else {
                        format!(
                            "Installed {count} custom font{} into your Kindle fonts/ folder.",
                            if count == 1 { "" } else { "s" }
                        )
                    },
                },
            );
            Ok(())
        }
        UsbCommand::ExtractDeviceClippings { dest_dir } => {
            let Some(raw) = device.read_clippings_text()? else {
                bail!("No My Clippings.txt file was found in your Kindle's documents/ folder.");
            };
            let parsed = clippings::parse_clippings(&raw);
            if parsed.is_empty() {
                bail!("My Clippings.txt didn't contain any highlights or notes.");
            }
            clippings::export_clippings_to_dir(&parsed, &dest_dir)?;
            let total_entries: usize = parsed.iter().map(|b| b.entries.len()).sum();
            emit(
                events,
                Event::ClippingsExported {
                    count: total_entries,
                    book_count: parsed.len(),
                    dest_dir,
                },
            );
            Ok(())
        }
        UsbCommand::Copy(job) => run_usb_copy(device, events, *job),
    }
}

/// Dedicated single-owner USB I/O & copy worker fed by a bounded channel (capacity 2) so
/// CPU-heavy conversion of Book N+1 overlaps USB copying of Book N while all MTP/UMS
/// operations (copy, list, delete, fonts, clippings/vocab, SDR backup/restore, connect/eject)
/// execute strictly serialized with zero concurrent USB collisions.
pub(crate) fn spawn_usb_worker(
    root: PathBuf,
    mut device: KindleDevice,
    events: Sender<Event>,
    log_lock: Arc<Mutex<()>>,
) -> (
    mpsc::SyncSender<UsbCommand>,
    Option<std::thread::JoinHandle<()>>,
) {
    let (tx, rx) = mpsc::sync_channel::<UsbCommand>(USB_COPY_QUEUE_CAPACITY);
    let log_path = root.join("engine.log");
    let handle = std::thread::Builder::new()
        .name("kindle-thing-usb-copy".into())
        .spawn(move || {
            while let Ok(cmd) = rx.recv() {
                let (op_name, book_id, error_scope) = cmd.log_meta();
                let result =
                    handle_usb_command(cmd, &root, &mut device, &events, &log_lock, &log_path);
                if let Err(error) = result {
                    append_log(
                        &log_lock,
                        &log_path,
                        &format!(
                            "Error during '{op_name}' (id={}): {error:#}",
                            book_id.as_deref().unwrap_or("")
                        ),
                    );
                    let kindles = scan_connected_kindles();
                    emit_usb_state(&device, &kindles, &events, false);
                    emit(
                        &events,
                        Event::Error {
                            id: book_id,
                            scope: error_scope,
                            message: error.to_string(),
                        },
                    );
                }
            }
            let _ = device.disconnect();
        })
        .ok();
    (tx, handle)
}
