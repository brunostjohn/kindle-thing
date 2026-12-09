//! Typed Engine IPC, log rotation, concurrent fast-lane inspect pool, semaphore, and preview coalescing tests.

use super::{fixtures_dir, temp_dir};
use crate::{
    Engine, Event, Request, books::ConvertJob, inspect_pool::LightweightSemaphore,
    logging::MAX_LOG_BYTES, preview,
};
use std::{
    fs,
    sync::{Arc, atomic::Ordering},
};
use uuid::Uuid;

#[test]
fn typed_engine_channel_inspects_converts_and_rotates_oversized_log() {
    let root = temp_dir("engine-ipc");
    let log_path = root.join("engine.log");
    fs::write(&log_path, vec![b'x'; (MAX_LOG_BYTES + 16) as usize]).unwrap();

    let (engine, rx) = Engine::start(&root).unwrap();
    assert!(matches!(rx.recv_blocking().unwrap(), Event::Hello));
    assert!(matches!(rx.recv_blocking().unwrap(), Event::Device { .. }));
    assert!(root.join("engine.log.old").is_file());
    assert!(fs::metadata(&log_path).unwrap().len() < MAX_LOG_BYTES);

    let id = Uuid::new_v4().to_string();
    let source = fixtures_dir().join("ordinary-book.epub");
    engine
        .send(Request::Inspect {
            id: id.clone(),
            source: source.clone(),
        })
        .unwrap();
    let mut saw_lookup = false;
    loop {
        match rx.recv_blocking().unwrap() {
            Event::Device { .. } | Event::TaskProgress { .. } => continue,
            Event::Inspected {
                id: got_id,
                info,
                lookup_started,
            } => {
                assert_eq!(got_id, id);
                assert_eq!(info.kind, "book");
                assert_eq!(info.title, "A Small Book for Kindle Thing");
                assert!(lookup_started);
                break;
            }
            other => panic!("expected Inspected, got {other:?}"),
        }
    }

    engine
        .send(Request::Run {
            job: ConvertJob {
                id: id.clone(),
                source,
                title: "A Small Book for Kindle Thing".into(),
                author: "Kindle Thing".into(),
                direction: "ltr".into(),
                compress: true,
                ..Default::default()
            },
            copy: false,
            folder_layout: kt_core::settings::DeviceFolderLayout::Flat,
        })
        .unwrap();

    let mut saw_converted = false;
    let mut saw_finished = false;
    while let Ok(evt) = rx.recv_blocking() {
        match evt {
            Event::Converted {
                id: got_id,
                output,
                bytes,
                ..
            } => {
                assert_eq!(got_id, id);
                assert!(output.is_file());
                assert!(bytes > 0);
                saw_converted = true;
            }
            Event::Finished { id: got_id, copied } => {
                assert_eq!(got_id, id);
                assert!(!copied);
                saw_finished = true;
                break;
            }
            Event::MetadataLookedUp { id: got_id, .. } => {
                assert_eq!(got_id, id);
                saw_lookup = true;
            }
            Event::Progress { .. } | Event::Device { .. } => {}
            other => panic!("unexpected event: {other:?}"),
        }
    }
    assert!(saw_converted && saw_finished);

    drop(engine);
    loop {
        match rx.recv_blocking().unwrap() {
            Event::Closed => break,
            Event::Device { .. } | Event::TaskProgress { .. } => continue,
            Event::MetadataLookedUp { id: got_id, .. } => {
                assert_eq!(got_id, id);
                saw_lookup = true;
            }
            other => panic!("expected Closed, got {other:?}"),
        }
    }
    assert!(saw_lookup, "expected background MetadataLookedUp event");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn fast_lane_inspects_multiple_sources_concurrently() {
    let root = temp_dir("fast-lane");
    let (engine, events) = Engine::start(&root).unwrap();
    let src = fixtures_dir().join("comic-pages");
    let ids: Vec<String> = (0..4).map(|_| Uuid::new_v4().to_string()).collect();
    for id in &ids {
        engine
            .send(Request::Inspect {
                id: id.clone(),
                source: src.clone(),
            })
            .unwrap();
    }

    let mut inspected = std::collections::HashSet::new();
    while inspected.len() < ids.len() {
        match events.recv_blocking().expect("engine channel closed") {
            Event::Inspected { id, info, .. } => {
                assert_eq!(info.pages, 3);
                inspected.insert(id);
            }
            Event::Error { id, message, .. } => {
                panic!("Inspect failed for {id:?}: {message}");
            }
            _ => {}
        }
    }
    assert_eq!(inspected.len(), ids.len());

    engine.send(Request::Shutdown).unwrap();
    while let Ok(ev) = events.recv_blocking() {
        if matches!(ev, Event::Closed) {
            break;
        }
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn lightweight_semaphore_caps_concurrent_large_inspects() {
    use std::sync::atomic::AtomicUsize;

    let sem = Arc::new(LightweightSemaphore::new(2));
    let active = Arc::new(AtomicUsize::new(0));
    let max_seen = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..6 {
        let s = Arc::clone(&sem);
        let act = Arc::clone(&active);
        let max = Arc::clone(&max_seen);
        handles.push(std::thread::spawn(move || {
            let _permit = s.acquire();
            let cur = act.fetch_add(1, Ordering::SeqCst) + 1;
            max.fetch_max(cur, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(20));
            act.fetch_sub(1, Ordering::SeqCst);
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert!(max_seen.load(Ordering::SeqCst) <= 2);
    assert!(max_seen.load(Ordering::SeqCst) >= 1);
}

#[test]
fn engine_coalesces_rapid_comic_preview_requests_on_single_worker() {
    let root = temp_dir("preview-coalesce");
    let (engine, events) = Engine::start(&root).unwrap();
    assert!(matches!(events.recv_blocking().unwrap(), Event::Hello));

    let book_id = Uuid::new_v4().to_string();
    let comic_src = fixtures_dir().join("comic-pages");
    let total_ticks = 15u64;
    for req_id in 1..=total_ticks {
        engine
            .send(Request::PreviewComicPage {
                book_id: book_id.clone(),
                request_id: req_id,
                source: comic_src.clone(),
                request: preview::ComicPreviewRequest {
                    page_index: (req_id as usize) % 3,
                    ..Default::default()
                },
            })
            .unwrap();
    }

    let mut received_ids = Vec::new();
    loop {
        match events.recv_blocking().expect("engine channel closed") {
            Event::ComicPreviewReady {
                book_id: got_id,
                request_id,
                preview_jpeg,
                ..
            } => {
                assert_eq!(got_id, book_id);
                assert!(preview_jpeg.starts_with(&[0xFF, 0xD8, 0xFF]));
                if let Some(&prev) = received_ids.last() {
                    assert!(
                        request_id > prev,
                        "preview frames arrived out of order: {prev} -> {request_id}"
                    );
                }
                received_ids.push(request_id);
                if request_id == total_ticks {
                    break;
                }
            }
            Event::ComicPreviewError { message, .. } => {
                panic!("unexpected preview error: {message}");
            }
            _ => {}
        }
    }
    assert_eq!(received_ids.last().copied(), Some(total_ticks));

    drop(engine);
    while let Ok(ev) = events.recv_blocking() {
        if matches!(ev, Event::Closed) {
            break;
        }
    }
    let _ = fs::remove_dir_all(root);
}
