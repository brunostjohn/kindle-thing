//! Engine cancellation, fast-lane concurrency, volume splitting, and Fake UI simulation tests.

use super::{fixtures_dir, temp_dir};
#[cfg(feature = "fake-ui")]
use crate::fake;
use crate::{Engine, Event, Request, books::ConvertJob, clippings, metadata, splitter, vocab};
use std::fs;
#[cfg(feature = "fake-ui")]
use std::path::Path;
use uuid::Uuid;

#[cfg(feature = "fake-ui")]
#[test]
fn fake_engine_seeds_books_and_simulates_usb_and_transfers() {
    let root = temp_dir("fake-ui");
    let seeded = fake::seed_sample_books(&root);
    assert_eq!(seeded.len(), 6);
    for book in &seeded {
        assert!(
            book.cover.as_ref().is_some_and(|p| p.is_file()),
            "expected cover thumbnail for {}",
            book.title
        );
    }

    let (engine, rx) = Engine::start_fake(&root).unwrap();
    assert!(matches!(rx.recv_blocking().unwrap(), Event::Hello));
    match rx.recv_blocking().unwrap() {
        Event::Device {
            detected,
            connected,
            ..
        } => {
            assert!(detected);
            assert!(!connected);
        }
        other => panic!("expected initial Device event, got {other:?}"),
    }

    // Unplug fake Kindle -> copy fails cleanly
    engine.send(Request::FakeSetPlugged(false)).unwrap();
    match rx.recv_blocking().unwrap() {
        Event::Device {
            detected,
            connected,
            ..
        } => {
            assert!(!detected);
            assert!(!connected);
        }
        other => panic!("expected unplugged Device event, got {other:?}"),
    }

    let ready_book = seeded
        .iter()
        .find(|b| b.status == kt_core::model::Status::Ready)
        .expect("expected seeded Ready book");
    engine
        .send(Request::Run {
            job: ready_book.to_convert_job_for_model(&kt_core::settings::Settings::default(), None),
            copy: true,
            folder_layout: kt_core::settings::DeviceFolderLayout::Flat,
        })
        .unwrap();
    let mut saw_unplugged_err = false;
    while let Ok(evt) = rx.recv_blocking() {
        if let Event::Error { id, message, .. } = evt {
            assert_eq!(id.as_deref(), Some(ready_book.id.as_str()));
            assert!(message.contains("USB"), "unexpected error: {message}");
            saw_unplugged_err = true;
            break;
        }
    }
    assert!(saw_unplugged_err);

    // Plug fake Kindle back in -> cached Ready book copies cleanly to Finished(copied: true)
    engine.send(Request::FakeSetPlugged(true)).unwrap();
    match rx.recv_blocking().unwrap() {
        Event::Device { detected: true, .. } => {}
        other => panic!("expected plugged Device event, got {other:?}"),
    }
    engine
        .send(Request::Run {
            job: ready_book.to_convert_job_for_model(&kt_core::settings::Settings::default(), None),
            copy: true,
            folder_layout: kt_core::settings::DeviceFolderLayout::Flat,
        })
        .unwrap();
    let mut saw_finished = false;
    while let Ok(evt) = rx.recv_blocking() {
        if let Event::Finished { id, copied } = evt {
            assert_eq!(id, ready_book.id);
            assert!(copied);
            saw_finished = true;
            break;
        }
    }
    assert!(saw_finished);

    // Extra sample book inspects cleanly via fake worker (even with canonicalized path)
    let extra = fake::create_extra_sample_source(&root, 0)
        .canonicalize()
        .unwrap();
    let extra_id = Uuid::new_v4().to_string();
    engine
        .send(Request::Inspect {
            id: extra_id.clone(),
            source: extra,
        })
        .unwrap();
    match rx.recv_blocking().unwrap() {
        Event::Inspected {
            id,
            info,
            lookup_started,
        } => {
            assert_eq!(id, extra_id);
            assert_eq!(info.kind, "comic");
            assert!(Path::new(&info.cover).is_file());
            assert!(lookup_started);
        }
        other => panic!("expected Inspected event, got {other:?}"),
    }
    match rx.recv_blocking().unwrap() {
        Event::MetadataLookedUp { id, isbn, asin, .. } => {
            assert_eq!(id, extra_id);
            assert_eq!(isbn.as_deref(), Some("9781974709939"));
            assert_eq!(asin.as_deref(), Some("B08K8X4X52"));
        }
        other => panic!("expected MetadataLookedUp event, got {other:?}"),
    }

    drop(engine);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn engine_handles_cancellation_fast_lane_and_split_requests() {
    let root = temp_dir("engine-wave2b");
    let (engine, events) = Engine::start(&root).unwrap();
    assert!(matches!(events.recv_blocking().unwrap(), Event::Hello));

    // 1. A stale Cancel sent *before* Run must NOT poison a subsequent Run/Retry for that id,
    //    while cancelling queued Run & SplitComicVolume jobs behind an active job cancels them
    //    cleanly without producing output.
    let retry_run_id = Uuid::new_v4().to_string();
    let cancelled_run_id = Uuid::new_v4().to_string();
    let cancelled_split_id = Uuid::new_v4().to_string();
    let cancelled_split_dir = root.join("split-cancelled");

    // Stale cancel before Run (simulates a late cancel arriving after an earlier attempt ended)
    engine
        .send(Request::Cancel {
            id: retry_run_id.clone(),
        })
        .unwrap();
    // Start retry_run_id on the worker thread, then immediately queue & cancel the next two jobs
    engine
        .send(Request::Run {
            job: ConvertJob {
                id: retry_run_id.clone(),
                source: fixtures_dir().join("ordinary-book.epub"),
                title: "Retried Book".into(),
                author: "Tester".into(),
                direction: "ltr".into(),
                compress: true,
                ..Default::default()
            },
            copy: false,
            folder_layout: kt_core::settings::DeviceFolderLayout::Flat,
        })
        .unwrap();
    engine
        .send(Request::Run {
            job: ConvertJob {
                id: cancelled_run_id.clone(),
                source: fixtures_dir().join("ordinary-book.epub"),
                title: "Cancelled Book".into(),
                author: "Tester".into(),
                direction: "ltr".into(),
                compress: true,
                ..Default::default()
            },
            copy: false,
            folder_layout: kt_core::settings::DeviceFolderLayout::Flat,
        })
        .unwrap();
    engine
        .send(Request::Cancel {
            id: cancelled_run_id.clone(),
        })
        .unwrap();
    engine
        .send(Request::SplitComicVolume {
            id: cancelled_split_id.clone(),
            source: fixtures_dir().join("comic-pages"),
            dest_dir: cancelled_split_dir.clone(),
            base_name: "Cancelled Comic".into(),
            mode: splitter::SplitMode::MaxPages(2),
            trim_leading: 0,
            trim_trailing: 0,
        })
        .unwrap();
    engine
        .send(Request::Cancel {
            id: cancelled_split_id.clone(),
        })
        .unwrap();

    let mut retry_done = false;
    let mut run_cancelled = false;
    let mut split_cancelled = false;
    while !(retry_done && run_cancelled && split_cancelled) {
        match events.recv_blocking().expect("engine channel closed") {
            Event::Device { .. } | Event::Progress { .. } => continue,
            Event::Converted { id, .. } if id == retry_run_id => continue,
            Event::Finished { id, .. } if id == retry_run_id => retry_done = true,
            Event::Cancelled { id } if id == cancelled_run_id => run_cancelled = true,
            Event::Cancelled { id } if id == cancelled_split_id => split_cancelled = true,
            other => panic!("unexpected event while verifying cancellation: {other:?}"),
        }
    }
    assert!(
        root.join("books")
            .join(&retry_run_id)
            .join("book.kfx")
            .exists()
    );
    assert!(
        !root
            .join("books")
            .join(&cancelled_run_id)
            .join("book.kfx")
            .exists()
    );
    assert!(!cancelled_split_dir.exists());

    // 3. Active SplitComicVolume splits comic fixture into two CBZ volumes
    let split_id = Uuid::new_v4().to_string();
    let split_dir = root.join("split-out");
    engine
        .send(Request::SplitComicVolume {
            id: split_id.clone(),
            source: fixtures_dir().join("comic-pages"),
            dest_dir: split_dir,
            base_name: "Test Comic".into(),
            mode: splitter::SplitMode::MaxPages(2),
            trim_leading: 0,
            trim_trailing: 0,
        })
        .unwrap();
    loop {
        match events.recv_blocking().expect("engine channel closed") {
            Event::SplitFinished {
                id,
                output_paths,
                part_page_counts,
            } if id == split_id => {
                assert_eq!(output_paths.len(), 2);
                assert_eq!(part_page_counts, vec![2, 1]);
                assert!(output_paths.iter().all(|p| p.is_file()));
                break;
            }
            Event::Device { .. } | Event::TaskProgress { .. } => continue,
            other => panic!("expected SplitFinished, got {other:?}"),
        }
    }

    // 4. FastLane TOC inspection, SDR listing, sidecar write, and vocab/clippings exports
    let toc_id = Uuid::new_v4().to_string();
    let sidecar_src = root.join("sidecar-book.epub");
    fs::write(&sidecar_src, b"placeholder").unwrap();
    let vocab_dir = root.join("vocab-export");
    let clip_dir = root.join("clip-export");

    engine
        .send(Request::InspectBookToc {
            id: toc_id.clone(),
            source: fixtures_dir().join("ordinary-book.epub"),
        })
        .unwrap();
    engine.send(Request::ListSdrBackups).unwrap();
    engine
        .send(Request::WriteMetadataSidecar {
            id: Uuid::new_v4().to_string(),
            source: sidecar_src,
            is_comic: false,
            meta: metadata::SidecarMetadata {
                title: "Sidecar Test".into(),
                author: "Test Author".into(),
                ..Default::default()
            },
        })
        .unwrap();
    engine
        .send(Request::ExportVocab {
            entries: vec![vocab::VocabEntry {
                id: "v1".into(),
                word: "ephemeral".into(),
                stem: "ephemeral".into(),
                lang: "en".into(),
                usage: "An ephemeral moment.".into(),
                book_title: "Dune".into(),
                authors: "Frank Herbert".into(),
                timestamp_ms: 1_700_000_000_000,
                mastered: false,
            }],
            dest_dir: vocab_dir.clone(),
        })
        .unwrap();
    engine
        .send(Request::ExportClippingsData {
            books: vec![clippings::BookClippings {
                title: "Dune".into(),
                author: "Frank Herbert".into(),
                entries: vec![clippings::ClippingEntry {
                    book_title: "Dune".into(),
                    author: "Frank Herbert".into(),
                    kind: clippings::ClippingKind::Highlight,
                    page: Some("10".into()),
                    location: Some("100-102".into()),
                    location_start: Some(100),
                    added_on: None,
                    body: "Fear is the mind-killer.".into(),
                }],
            }],
            dest_dir: clip_dir.clone(),
        })
        .unwrap();

    let mut saw_toc = false;
    let mut saw_sdrs = false;
    let mut saw_sidecar = false;
    let mut saw_vocab = false;
    let mut saw_clippings = false;
    while !(saw_toc && saw_sdrs && saw_sidecar && saw_vocab && saw_clippings) {
        match events.recv_blocking().expect("engine channel closed") {
            Event::BookTocReady { id, toc, .. } if id == toc_id => {
                assert!(!toc.is_empty());
                saw_toc = true;
            }
            Event::SdrBackupsListed { backups } => {
                assert!(backups.is_empty());
                saw_sdrs = true;
            }
            Event::SidecarWritten { path, .. } => {
                assert!(
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n == "sidecar-book.opf"),
                    "unexpected sidecar path: {}",
                    path.display()
                );
                assert!(root.join("sidecar-book.opf").is_file());
                saw_sidecar = true;
            }
            Event::VocabExported { count, dest_dir } => {
                assert_eq!(count, 1);
                assert_eq!(dest_dir, vocab_dir);
                assert!(vocab_dir.join("Kindle Vocabulary (Anki).tsv").is_file());
                saw_vocab = true;
            }
            Event::ClippingsExported {
                count,
                book_count,
                dest_dir,
            } => {
                assert_eq!(count, 1);
                assert_eq!(book_count, 1);
                assert_eq!(dest_dir, clip_dir);
                assert!(clip_dir.join("Kindle Highlights (Readwise).csv").is_file());
                saw_clippings = true;
            }
            Event::Device { .. } => {}
            other => panic!("unexpected event: {other:?}"),
        }
    }

    engine.send(Request::Shutdown).unwrap();
    while let Ok(ev) = events.recv_blocking() {
        if matches!(ev, Event::Closed) {
            break;
        }
    }
    let _ = fs::remove_dir_all(root);
}
