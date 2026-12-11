//! USB hotplug watcher, passive Kindle model detection, and device status emission.

use crate::{
    device::{
        KindleDevice, is_kindle_usb_device, kindle_device_name, kindle_device_serial,
        scan_mounted_kindle_volumes, volume_storage_info,
    },
    event::{Event, emit},
    request::Request,
};
use async_channel::{Receiver, Sender};
use futures::{StreamExt as _, future::Either};
use kt_core::settings::KindleModel;
use nusb::{MaybeFuture as _, hotplug::HotplugEvent};
use std::{collections::HashMap, fs, path::PathBuf, sync::mpsc};

pub(crate) fn spawn_usb_watcher(
    initial: Vec<(nusb::DeviceId, String, Option<String>)>,
    notify: mpsc::Sender<Request>,
    stop_rx: Receiver<()>,
) {
    let Ok(watch) = nusb::watch_devices() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("kindle-thing-usb".into())
        .spawn(move || {
            let mut tracked: HashMap<nusb::DeviceId, String> = initial
                .into_iter()
                .map(|(id, name, _)| (id, name))
                .collect();
            let mut watch = watch;
            smol::block_on(async move {
                loop {
                    let next_evt = watch.next();
                    let stop = stop_rx.recv();
                    match futures::future::select(Box::pin(next_evt), Box::pin(stop)).await {
                        Either::Left((Some(HotplugEvent::Connected(info)), _)) => {
                            if is_kindle_usb_device(&info) {
                                tracked.insert(info.id(), kindle_device_name(&info));
                                if notify.send(Request::UsbChanged).is_err() {
                                    break;
                                }
                            }
                        }
                        Either::Left((Some(HotplugEvent::Disconnected(id)), _)) => {
                            if tracked.remove(&id).is_some()
                                && notify.send(Request::UsbChanged).is_err()
                            {
                                break;
                            }
                        }
                        Either::Left((None, _)) | Either::Right(_) => break,
                    }
                }
            });
        });
}

fn detect_passive_kindle_model(
    volumes: &[(PathBuf, String)],
    kindles: &[(nusb::DeviceId, String, Option<String>)],
) -> Option<KindleModel> {
    let version_txt = volumes.first().and_then(|(vol_path, _)| {
        fs::read_to_string(vol_path.join("system").join("version.txt")).ok()
    });
    let first_serial = kindles.first().and_then(|(_, _, s)| s.as_deref());
    if let Some((_, vol_name)) = volumes.first()
        && let Some(model) = KindleModel::detect_from_device_info(
            vol_name,
            version_txt.as_deref(),
            None,
            first_serial,
        )
    {
        return Some(model);
    }
    if let Ok(list) = nusb::list_devices().wait() {
        for dev in list {
            if is_kindle_usb_device(&dev) {
                let product = kindle_device_name(&dev);
                let serial = kindle_device_serial(&dev);
                if let Some(model) = KindleModel::detect_from_device_info(
                    &product,
                    version_txt.as_deref(),
                    Some(dev.product_id()),
                    serial.as_deref(),
                ) {
                    return Some(model);
                }
            }
        }
    }
    kindles.first().and_then(|(_, usb_name, serial)| {
        KindleModel::detect_from_device_info(
            usb_name,
            version_txt.as_deref(),
            None,
            serial.as_deref(),
        )
    })
}

pub(crate) fn emit_usb_state(
    device: &KindleDevice,
    kindles: &[(nusb::DeviceId, String, Option<String>)],
    events: &Sender<Event>,
    released: bool,
) {
    let volumes = scan_mounted_kindle_volumes();
    emit_usb_state_with_volumes(device, kindles, &volumes, events, released);
}

pub(crate) fn emit_usb_state_with_volumes(
    device: &KindleDevice,
    kindles: &[(nusb::DeviceId, String, Option<String>)],
    volumes: &[(PathBuf, String)],
    events: &Sender<Event>,
    released: bool,
) {
    let info = device.info();
    let detected = !kindles.is_empty() || !volumes.is_empty() || info.connected;
    let name = if info.connected {
        info.name
    } else if let Some((_, vol_name)) = volumes.first() {
        vol_name.clone()
    } else if let Some((_, usb_name, _)) = kindles.first() {
        usb_name.clone()
    } else {
        "Your Kindle".into()
    };
    let serial = if info.connected {
        info.serial
            .or_else(|| kindles.first().and_then(|(_, _, s)| s.clone()))
    } else if detected && !released {
        kindles.first().and_then(|(_, _, s)| s.clone())
    } else {
        None
    };
    let (free_bytes, total_bytes) = if info.connected {
        (info.free_bytes, info.total_bytes)
    } else if !released && let Some((vol_path, _)) = volumes.first() {
        let st = volume_storage_info(vol_path);
        (st.map(|s| s.free_bytes), st.map(|s| s.total_bytes))
    } else {
        (None, None)
    };
    let detected_model = if info.connected {
        info.detected_model
    } else if detected && !released {
        detect_passive_kindle_model(volumes, kindles)
    } else {
        None
    };
    emit(
        events,
        Event::Device {
            detected,
            connected: info.connected,
            name,
            serial,
            released,
            free_bytes,
            total_bytes,
            detected_model,
            supports_system_thumbnails: if info.connected {
                info.supports_system_thumbnails
            } else {
                None
            },
        },
    );
}
