//! Serialized USB copy execution and atomic `transfer.json` receipt persistence.

use crate::{
    cancel::{CancelFlagGuard, is_cancelled_error},
    device::{CopyOptions, KindleDevice, scan_connected_kindles},
    event::{Event, Stage, emit, emit_connected_device},
    usb_watcher::emit_usb_state,
};
use anyhow::Result;
use async_channel::Sender;
use kt_core::settings::DeviceFolderLayout;
use std::{
    fs,
    io::Write,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use uuid::Uuid;

pub(crate) struct UsbCopyJob {
    pub(crate) id: String,
    pub(crate) folder: PathBuf,
    pub(crate) output: PathBuf,
    pub(crate) sha256: String,
    pub(crate) bytes: u64,
    pub(crate) cached: bool,
    pub(crate) title: String,
    pub(crate) author: String,
    pub(crate) series: String,
    pub(crate) folder_layout: DeviceFolderLayout,
    pub(crate) replace_documents_path: Option<String>,
    pub(crate) cancel_flag: Arc<AtomicBool>,
    pub(crate) _cancel_guard: CancelFlagGuard,
}

pub(crate) fn run_usb_copy(
    device: &mut KindleDevice,
    events: &Sender<Event>,
    job: UsbCopyJob,
) -> Result<()> {
    let UsbCopyJob {
        id,
        folder,
        output,
        sha256,
        bytes,
        cached,
        title,
        author,
        series,
        folder_layout,
        replace_documents_path,
        cancel_flag,
        _cancel_guard,
    } = job;
    if cancel_flag.load(Ordering::Relaxed) {
        emit(events, Event::Cancelled { id });
        return Ok(());
    }
    let copy_start = if cached { 0.03 } else { 0.70 };
    let mut copy_last = copy_start;
    if !device.info().connected {
        emit(
            events,
            Event::Progress {
                id: id.clone(),
                stage: Stage::Copying,
                message: "Connecting to Kindle over USB…".into(),
                progress: copy_start,
            },
        );
    }
    if let Err(err) = device.connect() {
        if is_cancelled_error(&err, &cancel_flag) {
            emit(events, Event::Cancelled { id });
            return Ok(());
        }
        return Err(err);
    }
    emit_connected_device(events, device.info());
    if cancel_flag.load(Ordering::Relaxed) {
        emit(events, Event::Cancelled { id });
        return Ok(());
    }
    let copy_opts = CopyOptions {
        folder_layout,
        author: &author,
        series: &series,
        cancel: Some(cancel_flag.as_ref()),
        replace_documents_path: replace_documents_path.as_deref(),
    };
    let receipt = {
        let events_cb = events.clone();
        let id_cb = id.clone();
        let cancel_cb = Arc::clone(&cancel_flag);
        match device.copy_with_options(
            &output,
            &sha256,
            bytes,
            &title,
            copy_opts,
            move |stage, message, fraction| {
                if cancel_cb.load(Ordering::Relaxed) {
                    return;
                }
                let scaled = copy_start + (1.0 - copy_start) * fraction.clamp(0.0, 1.0);
                let clamped = scaled.max(copy_last).min(1.0);
                copy_last = clamped;
                emit(
                    &events_cb,
                    Event::Progress {
                        id: id_cb.clone(),
                        stage: Stage::from_label(stage),
                        message: message.to_owned(),
                        progress: clamped,
                    },
                );
            },
        ) {
            Ok(receipt) => receipt,
            Err(err) if is_cancelled_error(&err, &cancel_flag) => {
                let kindles = scan_connected_kindles();
                emit_usb_state(device, &kindles, events, false);
                emit(events, Event::Cancelled { id });
                return Ok(());
            }
            Err(err) => return Err(err),
        }
    };
    let tmp_receipt = folder.join(format!(
        "transfer.{}.tmp",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    let receipt_bytes = serde_json::to_vec_pretty(&receipt)?;
    let write_res = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp_receipt)?;
        file.write_all(&receipt_bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_receipt);
        return Err(err.into());
    }
    if let Err(err) = kt_core::fs_util::replace_file(&tmp_receipt, &folder.join("transfer.json")) {
        let _ = fs::remove_file(&tmp_receipt);
        return Err(err.into());
    }

    emit(events, Event::Finished { id, copied: true });
    Ok(())
}
