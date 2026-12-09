//! Simulated Z-Library auth, unified online search, series details, and download queue handlers.

use crate::{
    comics_online::{
        ChapterKey, ComicChapter, ComicSeriesDetails, ComicSeriesResult, ComicVolume,
        HiddenComicProvider,
    },
    downloads::{
        DownloadItemKind, DownloadQueueSnapshot, DownloadTaskSnapshot, DownloadTaskStatus,
        UnifiedSearchResults,
    },
    event::{Event, emit},
    request::Request,
    zlibrary::{
        BookSeriesGroup, ZlibBook, ZlibDomainProbe, ZlibSession, extract_book_series_groups,
    },
};
use async_channel::Sender;
use uuid::Uuid;

pub(super) fn try_handle_online_request(
    request: Request,
    events: &Sender<Event>,
) -> Option<Request> {
    match request {
        Request::ZlibConfigure { .. } => None,
        Request::ZlibRefreshProfile => {
            emit(
                events,
                Event::ZlibSessionUpdated {
                    session: ZlibSession {
                        domain: "https://z-lib.by".into(),
                        email: "reader@example.com".into(),
                        name: "Fake Reader".into(),
                        user_id: "fake-123".into(),
                        user_key: "fake-key".into(),
                        daily_used: Some(2),
                        daily_limit: Some(10),
                        personal_domains: Vec::new(),
                    },
                    notice: Some("2/10 daily downloads used (Fake UI)".into()),
                },
            );
            None
        }
        Request::CancelOnlineDownload { .. }
        | Request::CancelAllOnlineDownloads
        | Request::RetryOnlineDownload { .. }
        | Request::ClearFinishedOnlineDownloads => {
            emit(
                events,
                Event::DownloadQueueUpdated {
                    snapshot: DownloadQueueSnapshot::default(),
                },
            );
            None
        }
        Request::ZlibLogin { email, domain, .. } => {
            emit(
                events,
                Event::ZlibSessionUpdated {
                    session: ZlibSession {
                        domain: if domain.trim().is_empty() {
                            "https://z-lib.by".into()
                        } else {
                            domain
                        },
                        email: email.clone(),
                        name: "Fake Reader".into(),
                        user_id: "fake-123".into(),
                        user_key: "fake-key".into(),
                        daily_used: Some(2),
                        daily_limit: Some(10),
                        personal_domains: Vec::new(),
                    },
                    notice: Some(format!("Signed in to Z-Library as {email} (Fake UI)")),
                },
            );
            None
        }
        Request::ZlibLoginSessionKeys {
            user_id,
            user_key,
            domain,
        } => {
            emit(
                events,
                Event::ZlibSessionUpdated {
                    session: ZlibSession {
                        domain: if domain.trim().is_empty() {
                            "https://z-lib.by".into()
                        } else {
                            domain
                        },
                        email: "session@example.com".into(),
                        name: "Session User".into(),
                        user_id,
                        user_key,
                        daily_used: Some(1),
                        daily_limit: Some(10),
                        personal_domains: Vec::new(),
                    },
                    notice: Some("Connected Z-Library session (Fake UI)".into()),
                },
            );
            None
        }
        Request::ZlibLogout => {
            emit(
                events,
                Event::ZlibSessionUpdated {
                    session: ZlibSession::default(),
                    notice: Some("Signed out of Z-Library.".into()),
                },
            );
            None
        }
        Request::ZlibProbeDomains { .. } => {
            emit(
                events,
                Event::ZlibDomainProbesReady {
                    probes: vec![ZlibDomainProbe {
                        domain: "https://z-lib.by".into(),
                        healthy: true,
                        detail: "EAPI reachable (Fake UI)".into(),
                    }],
                },
            );
            None
        }
        Request::OnlineSearch { search_id, query } => {
            let sample_books = vec![ZlibBook {
                id: "1001".into(),
                hash: "a1b2c3".into(),
                title: format!("{query} (Sample Book)"),
                author: "Frank Herbert".into(),
                series: "Dune Saga".into(),
                volume: "1".into(),
                year: "1965".into(),
                publisher: "Ace Books".into(),
                language: "English".into(),
                extension: "epub".into(),
                filesize_bytes: 1_900_000,
                filesize_label: "1.8 MB".into(),
                description: "Sample Z-Library search result in Fake UI mode.".into(),
                categories: vec!["Science Fiction".into()],
                rating: "5.0".into(),
                quality: "5.0".into(),
                ..Default::default()
            }];
            let book_series = extract_book_series_groups(&sample_books);
            let comics = vec![ComicSeriesResult {
                id: "comic:fake:1".into(),
                title: format!("{query} (Sample Manga)"),
                author: "Kentaro Miura".into(),
                description: "Sample comic series result in Fake UI mode.".into(),
                year: "1989".into(),
                status: "Ongoing".into(),
                media_type: "Manga".into(),
                direction: "rtl".into(),
                language: "en".into(),
                tags: vec!["Action".into(), "Fantasy".into()],
                ..Default::default()
            }];
            emit(
                events,
                Event::OnlineSearchReady {
                    results: UnifiedSearchResults {
                        search_id,
                        query,
                        books: sample_books,
                        book_series,
                        comics,
                        zlib_notice: None,
                        zlib_domain: Some("https://z-lib.by".into()),
                        done: true,
                        completed_sources: 10,
                        total_sources: 10,
                        status_text: String::new(),
                    },
                },
            );
            None
        }
        Request::LoadComicSeriesDetails { request_id, series } => {
            let chapters: Vec<ComicChapter> = (1..=10)
                .map(|n| ComicChapter {
                    provider: HiddenComicProvider::MangaDex,
                    chapter_id: format!("fake-ch-{n}"),
                    chapter_url: format!("https://example.test/ch/{n}"),
                    raw_title: format!("Chapter {n}"),
                    display_title: format!("Chapter {n}"),
                    key: ChapterKey {
                        major: n,
                        minor_milli: 0,
                        sub_part: 0,
                        is_extra: false,
                    },
                    explicit_volume: Some("1".into()),
                    language: "en".into(),
                    page_count_hint: 20,
                    fallback_sources: Vec::new(),
                })
                .collect();
            let volumes = vec![ComicVolume {
                volume_number: "1".into(),
                title: format!("{} Vol. 1", series.title),
                chapter_range_label: "Ch. 1–10 · 10 chapters".into(),
                is_estimated: false,
                cover_url: None,
                chapters,
            }];
            emit(
                events,
                Event::ComicSeriesDetailsReady {
                    request_id,
                    details: ComicSeriesDetails {
                        series,
                        volumes,
                        total_chapters: 10,
                    },
                },
            );
            None
        }
        Request::LoadBookSeriesDetails {
            request_id,
            series_name,
            author,
            language,
            seed_books,
        } => {
            emit(
                events,
                Event::BookSeriesDetailsReady {
                    request_id,
                    series: BookSeriesGroup {
                        series_name,
                        author,
                        cover_url: None,
                        language,
                        sample_count: seed_books.len(),
                        books: seed_books,
                    },
                },
            );
            None
        }
        Request::DownloadBook { book } => {
            let task = fake_book_task(&book, book.series.clone());
            emit(
                events,
                Event::DownloadQueueUpdated {
                    snapshot: DownloadQueueSnapshot {
                        tasks: vec![task],
                        max_parallel: 2,
                        completed_count: 1,
                        finished_count: 1,
                        aggregate_progress: 1.0,
                        batch_completed: 1,
                        batch_total: 1,
                        ..Default::default()
                    },
                },
            );
            None
        }
        Request::DownloadBookSeries {
            series_name,
            seed_books,
            ..
        } => {
            let tasks: Vec<DownloadTaskSnapshot> = seed_books
                .into_iter()
                .map(|book| fake_book_task(&book, series_name.clone()))
                .collect();
            let count = tasks.len();
            emit(
                events,
                Event::DownloadQueueUpdated {
                    snapshot: DownloadQueueSnapshot {
                        tasks,
                        max_parallel: 2,
                        completed_count: count,
                        finished_count: count,
                        aggregate_progress: if count > 0 { 1.0 } else { 0.0 },
                        batch_completed: count,
                        batch_total: count,
                        ..Default::default()
                    },
                },
            );
            None
        }
        Request::DownloadComicVolume { series, volume } => {
            let task = fake_comic_task(&series, &volume);
            emit(
                events,
                Event::DownloadQueueUpdated {
                    snapshot: DownloadQueueSnapshot {
                        tasks: vec![task],
                        max_parallel: 2,
                        completed_count: 1,
                        finished_count: 1,
                        aggregate_progress: 1.0,
                        batch_completed: 1,
                        batch_total: 1,
                        ..Default::default()
                    },
                },
            );
            None
        }
        Request::DownloadComicSeries {
            series, volumes, ..
        } => {
            let tasks: Vec<DownloadTaskSnapshot> = volumes
                .unwrap_or_else(|| {
                    vec![ComicVolume {
                        volume_number: "1".into(),
                        title: format!("{} Vol. 1", series.title),
                        cover_url: series.cover_url.clone(),
                        chapters: Vec::new(),
                        chapter_range_label: "Ch. 1–6".into(),
                        is_estimated: true,
                    }]
                })
                .into_iter()
                .map(|volume| fake_comic_task(&series, &volume))
                .collect();
            let count = tasks.len();
            emit(
                events,
                Event::DownloadQueueUpdated {
                    snapshot: DownloadQueueSnapshot {
                        tasks,
                        max_parallel: 2,
                        completed_count: count,
                        finished_count: count,
                        aggregate_progress: if count > 0 { 1.0 } else { 0.0 },
                        batch_completed: count,
                        batch_total: count,
                        ..Default::default()
                    },
                },
            );
            None
        }
        other => Some(other),
    }
}

fn fake_book_task(book: &ZlibBook, series_title: String) -> DownloadTaskSnapshot {
    DownloadTaskSnapshot {
        id: Uuid::new_v4().to_string(),
        dedupe_key: format!("book:{}", book.dedupe_key()),
        kind: DownloadItemKind::Book,
        title: book.title.clone(),
        subtitle: format!("{} · {}", book.author, book.display_extension()),
        series_title,
        cover_url: book.cover_url.clone(),
        fallback_isbn: (!book.isbn.trim().is_empty()).then(|| book.isbn.clone()),
        status: DownloadTaskStatus::Completed,
        progress: 1.0,
        detail: "Added to queue (Fake UI)".into(),
        output_path: None,
        rate_limited: false,
        auth_required: false,
        bytes_downloaded: book.filesize_bytes,
        bytes_total: Some(book.filesize_bytes),
        speed_bps: 0,
        eta_secs: None,
        pages_done: 0,
        pages_total: 0,
    }
}

fn fake_comic_task(series: &ComicSeriesResult, volume: &ComicVolume) -> DownloadTaskSnapshot {
    DownloadTaskSnapshot {
        id: Uuid::new_v4().to_string(),
        dedupe_key: format!("comic:{}:vol:{}", series.id, volume.volume_number),
        kind: DownloadItemKind::ComicVolume,
        title: volume.title.clone(),
        subtitle: volume.chapter_range_label.clone(),
        series_title: series.title.clone(),
        cover_url: volume
            .cover_url
            .clone()
            .or_else(|| series.cover_url.clone()),
        fallback_isbn: None,
        status: DownloadTaskStatus::Completed,
        progress: 1.0,
        detail: "Added to queue (Fake UI)".into(),
        output_path: None,
        rate_limited: false,
        auth_required: false,
        bytes_downloaded: 0,
        bytes_total: None,
        speed_bps: 0,
        eta_secs: None,
        pages_done: 0,
        pages_total: 0,
    }
}
