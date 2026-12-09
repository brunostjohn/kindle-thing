//! Public `Engine` handle, startup/shutdown lifecycle, and worker thread loop.

use crate::{
    cancel::CancelMap,
    device::{KindleDevice, scan_connected_kindles},
    downloads,
    event::{Event, emit},
    fast_lane::FastLane,
    inspect_pool::{MetadataLookupJob, spawn_inspect_pool, spawn_metadata_lookup_worker},
    logging::append_log,
    online_bridge::online_event_sink,
    preview_mailbox::PreviewMailbox,
    request::Request,
    usb_watcher::{emit_usb_state, spawn_usb_watcher},
    usb_worker::spawn_usb_worker,
    worker_dispatch::WorkerDispatch,
};
use anyhow::{Context, Result, bail};
use async_channel::{Receiver, Sender, unbounded};
use kt_core::settings::Settings;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::AtomicBool, mpsc},
};

pub struct Engine {
    input: mpsc::Sender<Request>,
    fast_lane: Option<FastLane>,
    cancel_flags: CancelMap,
}

impl Engine {
    pub fn start(root: &Path) -> Result<(Self, Receiver<Event>)> {
        Self::start_with_device(root, KindleDevice::new())
    }

    pub(crate) fn start_with_device(
        root: &Path,
        device: KindleDevice,
    ) -> Result<(Self, Receiver<Event>)> {
        let root = root.to_path_buf();
        fs::create_dir_all(&root)?;
        fs::create_dir_all(root.join("books"))?;

        let (req_tx, req_rx) = mpsc::channel::<Request>();
        let (evt_tx, evt_rx) = unbounded::<Event>();
        let watcher_tx = req_tx.clone();
        let log_lock = Arc::new(Mutex::new(()));
        let cancel_flags: CancelMap = Arc::new(Mutex::new(HashMap::new()));
        let preview = Arc::new(PreviewMailbox::new(evt_tx.clone()));
        let saved_settings = Settings::load(&root).unwrap_or_default();
        let online = downloads::OnlineManager::start_with_sink(
            root.clone(),
            saved_settings.zlib_domain,
            saved_settings.max_parallel_downloads,
            online_event_sink(evt_tx.clone()),
        )
        .context("Couldn't start the online search & download manager.")?;
        let lookup_tx = spawn_metadata_lookup_worker(evt_tx.clone());
        let inspect_tx = spawn_inspect_pool(
            root.clone(),
            evt_tx.clone(),
            lookup_tx.clone(),
            Arc::clone(&log_lock),
        );

        let worker_ctx = WorkerContext {
            root: root.clone(),
            device,
            requests: req_rx,
            notify_tx: watcher_tx,
            events: evt_tx.clone(),
            lookup_tx: lookup_tx.clone(),
            log_lock,
            cancel_flags: Arc::clone(&cancel_flags),
            preview: Arc::clone(&preview),
        };
        std::thread::Builder::new()
            .name("kindle-thing-engine".into())
            .spawn(move || run_worker(worker_ctx))
            .context("Couldn't start the conversion engine thread.")?;

        Ok((
            Self {
                input: req_tx,
                fast_lane: Some(FastLane {
                    root,
                    events: evt_tx,
                    inspect_tx,
                    lookup_tx,
                    preview,
                    online,
                    pdoc_upgrade_cancel: Arc::new(Mutex::new(None)),
                }),
                cancel_flags,
            },
            evt_rx,
        ))
    }

    #[cfg(feature = "fake-ui")]
    pub fn start_fake(root: &Path) -> Result<(Self, Receiver<Event>)> {
        let root = root.to_path_buf();
        fs::create_dir_all(&root)?;
        fs::create_dir_all(root.join("books"))?;

        let (req_tx, req_rx) = mpsc::channel::<Request>();
        let (evt_tx, evt_rx) = unbounded::<Event>();

        std::thread::Builder::new()
            .name("kindle-thing-fake-engine".into())
            .spawn(move || crate::fake::run_fake_worker(root, req_rx, evt_tx))
            .context("Couldn't start the fake UI engine thread.")?;

        Ok((
            Self {
                input: req_tx,
                fast_lane: None,
                cancel_flags: Arc::new(Mutex::new(HashMap::new())),
            },
            evt_rx,
        ))
    }

    pub fn send(&self, request: Request) -> Result<()> {
        if let Some(lane) = self.fast_lane.as_ref() {
            let Some(other) = lane.try_dispatch(request, &self.cancel_flags)? else {
                return Ok(());
            };
            let cancellable_id = match &other {
                Request::Run { job, .. } => Some(job.id.clone()),
                Request::SplitComicVolume { id, .. } => Some(id.clone()),
                _ => None,
            };
            let registered_flag = cancellable_id.as_ref().map(|job_id| {
                let flag = Arc::new(AtomicBool::new(false));
                let mut map = self
                    .cancel_flags
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                map.insert(job_id.clone(), Arc::clone(&flag));
                flag
            });
            if self.input.send(other).is_err() {
                if let (Some(job_id), Some(flag)) = (cancellable_id, registered_flag) {
                    let mut map = self
                        .cancel_flags
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if map.get(&job_id).is_some_and(|cur| Arc::ptr_eq(cur, &flag)) {
                        map.remove(&job_id);
                    }
                }
                bail!("The conversion engine is unavailable.");
            }
            return Ok(());
        }
        self.input
            .send(request)
            .map_err(|_| anyhow::anyhow!("The conversion engine is unavailable."))
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(lane) = self.fast_lane.take() {
            lane.shutdown();
        }
        let _ = self.input.send(Request::Shutdown);
    }
}

struct WorkerContext {
    root: PathBuf,
    device: KindleDevice,
    requests: mpsc::Receiver<Request>,
    notify_tx: mpsc::Sender<Request>,
    events: Sender<Event>,
    lookup_tx: Sender<MetadataLookupJob>,
    log_lock: Arc<Mutex<()>>,
    cancel_flags: CancelMap,
    preview: Arc<PreviewMailbox>,
}

fn run_worker(ctx: WorkerContext) {
    let WorkerContext {
        root,
        device,
        requests,
        notify_tx,
        events,
        lookup_tx,
        log_lock,
        cancel_flags,
        preview,
    } = ctx;
    let log_path = root.join("engine.log");

    append_log(
        &log_lock,
        &log_path,
        &format!("Standalone Rust engine started (root={})", root.display()),
    );

    emit(&events, Event::Hello);

    let initial_kindles = scan_connected_kindles();
    emit_usb_state(&device, &initial_kindles, &events, false);
    let (_stop_tx, stop_rx) = unbounded::<()>();
    spawn_usb_watcher(initial_kindles, notify_tx, stop_rx);

    let (usb_tx, usb_handle) =
        spawn_usb_worker(root.clone(), device, events.clone(), Arc::clone(&log_lock));
    let dispatch = WorkerDispatch {
        root: &root,
        log_path: &log_path,
        events: &events,
        lookup_tx: &lookup_tx,
        log_lock: &log_lock,
        cancel_flags: &cancel_flags,
        preview: &preview,
        usb_tx: &usb_tx,
    };

    let mut gpu_dirty = false;
    loop {
        let request = if gpu_dirty {
            match requests.recv_timeout(std::time::Duration::from_secs(3)) {
                Ok(req) => req,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    #[cfg(not(test))]
                    {
                        crate::gpu::release_idle_buffers();
                        kt_core::fs_util::release_unused_heap_memory();
                    }
                    gpu_dirty = false;
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match requests.recv() {
                Ok(req) => req,
                Err(_) => break,
            }
        };
        if matches!(request, Request::Shutdown) {
            break;
        }
        if matches!(request, Request::Run { .. }) {
            gpu_dirty = true;
        }
        let (op_name, book_id, error_scope) = request.log_meta();
        if let Err(error) = dispatch.handle(request) {
            append_log(
                &log_lock,
                &log_path,
                &format!(
                    "Error during '{op_name}' (id={}): {error:#}",
                    book_id.as_deref().unwrap_or("")
                ),
            );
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

    preview.close();
    drop(usb_tx);
    if let Some(handle) = usb_handle {
        let _ = handle.join();
    }
    emit(&events, Event::Closed);
}
