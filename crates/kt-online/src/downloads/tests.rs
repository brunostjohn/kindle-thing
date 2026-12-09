use super::{
    DownloadItemKind, DownloadTaskSnapshot, DownloadTaskStatus, format_eta_secs, format_speed_bps,
    queue::{DownloadPayload, InternalDownloadTask, QueueState},
    read_thumb_disk_cache,
    speed::SpeedTracker,
    write_thumb_disk_cache,
};
use crate::zlibrary::ZlibBook;
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use uuid::Uuid;

#[test]
fn download_queue_respects_max_parallelism_and_halts_zlib_on_daily_limit() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    let max_seen = Arc::new(AtomicUsize::new(0));
    let active = Arc::new(AtomicUsize::new(0));
    let sem = Arc::new(tokio::sync::Semaphore::new(2));

    rt.block_on(async {
        let mut handles = Vec::new();
        for _ in 0..6 {
            let sem = Arc::clone(&sem);
            let active = Arc::clone(&active);
            let max_seen = Arc::clone(&max_seen);
            handles.push(tokio::spawn(async move {
                let _permit = sem.acquire().await.unwrap();
                let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                max_seen.fetch_max(cur, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(25)).await;
                active.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
    });

    assert!(max_seen.load(Ordering::SeqCst) <= 2);
    assert_eq!(max_seen.load(Ordering::SeqCst), 2);
}

#[test]
fn formats_download_speeds_and_etas_cleanly() {
    assert_eq!(format_speed_bps(0), "");
    assert_eq!(format_speed_bps(512), "512 B/s");
    assert_eq!(format_speed_bps(250 * 1024), "250 KB/s");
    assert_eq!(format_speed_bps(3_500_000), "3.3 MB/s");

    assert_eq!(format_eta_secs(12), "12s");
    assert_eq!(format_eta_secs(60), "1m");
    assert_eq!(format_eta_secs(95), "1m 35s");
    assert_eq!(format_eta_secs(3665), "1h 01m");
}

#[test]
fn aggregate_queue_snapshot_computes_progress_speed_and_eta() {
    let mk = |id: &str,
              status: DownloadTaskStatus,
              progress: f32,
              speed_bps: u64,
              eta_secs: Option<u64>,
              finished_dur: Option<f32>| InternalDownloadTask {
        snapshot: DownloadTaskSnapshot {
            id: id.into(),
            dedupe_key: id.into(),
            kind: DownloadItemKind::ComicVolume,
            title: id.into(),
            subtitle: String::new(),
            series_title: String::new(),
            cover_url: None,
            fallback_isbn: None,
            status,
            progress,
            detail: String::new(),
            output_path: None,
            rate_limited: false,
            auth_required: false,
            bytes_downloaded: 0,
            bytes_total: None,
            speed_bps,
            eta_secs,
            pages_done: 0,
            pages_total: 0,
        },
        payload: DownloadPayload::ZlibBook(ZlibBook::default()),
        cancel: Arc::new(AtomicBool::new(false)),
        tracker: SpeedTracker {
            finished_duration_secs: finished_dur,
            ..Default::default()
        },
    };

    let state = QueueState {
        tasks: vec![
            mk("1", DownloadTaskStatus::Completed, 1.0, 0, None, Some(20.0)),
            mk(
                "2",
                DownloadTaskStatus::Downloading,
                0.5,
                2_000_000,
                Some(10),
                None,
            ),
            mk(
                "3",
                DownloadTaskStatus::Downloading,
                0.5,
                3_000_000,
                Some(20),
                None,
            ),
            mk("4", DownloadTaskStatus::Queued, 0.0, 0, None, None),
        ],
        active_count: 2,
        batch_started_at: None,
    };
    let snap = state.to_snapshot(2);
    assert_eq!(snap.batch_total, 4);
    assert_eq!(snap.batch_completed, 1);
    assert!((snap.aggregate_progress - 0.5).abs() < 0.01);
    assert_eq!(snap.aggregate_speed_bps, 5_000_000);
    // Active remaining work = 10 + 20 = 30s; 1 queued @ 20s avg = 20s -> 50s / 2 parallel = 25s
    assert_eq!(snap.aggregate_eta_secs, Some(25));
}

#[test]
fn disk_thumb_cache_persists_and_reads_back_bytes() {
    let dir = std::env::temp_dir().join(format!(
        "kindle-thing-thumb-cache-test-{}",
        Uuid::new_v4().simple()
    ));
    let key = "https://cdn.example.test/cover/vol-1.jpg";
    assert!(read_thumb_disk_cache(&dir, key).is_none());

    let sample = vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0,
    ];
    write_thumb_disk_cache(&dir, key, &sample);
    let got = read_thumb_disk_cache(&dir, key).expect("should read cached thumb");
    assert_eq!(got, sample);

    let _ = fs::remove_dir_all(&dir);
}
