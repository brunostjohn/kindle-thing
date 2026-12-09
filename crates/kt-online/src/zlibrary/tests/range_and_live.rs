use crate::zlibrary::{
    ZlibBook, build_http_client, download::try_direct_download, find_healthy_domain, search_books,
};
use std::{
    fs::{self, File},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

#[test]
fn parallel_range_download_matches_bytes_and_falls_back_cleanly() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    // Build a deterministic 3 MiB pseudo-EPUB payload so parallel byte-range kicks in (>= 2 MiB).
    let payload: Arc<Vec<u8>> = Arc::new({
        let mut v = Vec::with_capacity(3 * 1024 * 1024 + 137);
        v.extend_from_slice(b"PK\x03\x04");
        for i in 4usize..(3 * 1024 * 1024 + 137) {
            v.push(((i.wrapping_mul(31) ^ (i >> 7)) & 0xFF) as u8);
        }
        v
    });

    rt.block_on(async {
        for support_ranges in [true, false] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let range_hits = Arc::new(AtomicUsize::new(0));
            let payload_srv = Arc::clone(&payload);
            let hits_srv = Arc::clone(&range_hits);

            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else {
                        break;
                    };
                    let data = Arc::clone(&payload_srv);
                    let hits = Arc::clone(&hits_srv);
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 4096];
                        let Ok(n) = sock.read(&mut buf).await else {
                            return;
                        };
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let range_hdr = req.lines().find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case("range")
                                .then(|| v.trim().to_owned())
                        });

                        if let Some(rh) = range_hdr
                            && let Some(spec) = rh.strip_prefix("bytes=")
                            && let Some((s, e)) = spec.split_once('-')
                            && let (Ok(start), Ok(end)) = (s.parse::<usize>(), e.parse::<usize>())
                            && start <= end
                            && end < data.len()
                        {
                            hits.fetch_add(1, Ordering::Relaxed);
                            if support_ranges {
                                let slice = &data[start..=end];
                                let head = format!(
                                    "HTTP/1.1 206 Partial Content\r\n\
                                     Content-Type: application/epub+zip\r\n\
                                     Accept-Ranges: bytes\r\n\
                                     Content-Range: bytes {start}-{end}/{}\r\n\
                                     Content-Length: {}\r\n\
                                     Connection: close\r\n\r\n",
                                    data.len(),
                                    slice.len()
                                );
                                let _ = sock.write_all(head.as_bytes()).await;
                                let _ = sock.write_all(slice).await;
                                return;
                            }
                        }

                        let head = format!(
                            "HTTP/1.1 200 OK\r\n\
                             Content-Type: application/epub+zip\r\n\
                             Accept-Ranges: bytes\r\n\
                             Content-Disposition: attachment; filename=\"sample.epub\"\r\n\
                             Content-Length: {}\r\n\
                             Connection: close\r\n\r\n",
                            data.len()
                        );
                        let _ = sock.write_all(head.as_bytes()).await;
                        let _ = sock.write_all(&data).await;
                    });
                }
            });

            let tmp_dir = std::env::temp_dir().join(format!(
                "kindle-thing-range-test-{}",
                Uuid::new_v4().simple()
            ));
            let book = ZlibBook {
                title: "Range Test Book".to_owned(),
                extension: "epub".to_owned(),
                ..Default::default()
            };
            let url = format!("http://{addr}/book.epub");
            let domain = format!("http://{addr}");
            let cancel = AtomicBool::new(false);
            let mut progress_calls = 0usize;
            let out_path = try_direct_download(
                &domain,
                None,
                &url,
                &book,
                &tmp_dir,
                &cancel,
                &mut |_, _, _| {
                    progress_calls += 1;
                },
            )
            .await
            .expect("download should succeed");

            let got = fs::read(&out_path).unwrap();
            assert_eq!(
                got.len(),
                payload.len(),
                "length mismatch (ranges={support_ranges})"
            );
            assert_eq!(got, *payload, "byte mismatch (ranges={support_ranges})");
            assert!(progress_calls >= 1);
            if support_ranges {
                assert!(
                    range_hits.load(Ordering::Relaxed) >= 3,
                    "expected multi-segment parallel range requests"
                );
            } else {
                assert_eq!(
                    range_hits.load(Ordering::Relaxed),
                    1,
                    "fallback mode should only send 1 probe range request and reuse original 200 stream"
                );
            }

            server.abort();
            let _ = fs::remove_dir_all(&tmp_dir);
        }
    });
}

#[test]
#[ignore = "live network smoke test against real Z-Library and hidden comic providers"]
fn live_smoke_zlibrary_and_comics() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let client = build_http_client(20).unwrap();

    rt.block_on(async {
        let t0 = Instant::now();
        let domain = find_healthy_domain(&client, None, &[])
            .await
            .expect("should find a healthy Z-Library EAPI domain");
        let t_domain = t0.elapsed();
        let t1 = Instant::now();
        let page = search_books(&client, &domain, None, "Blue Exorcist", 1, 10, &[], &[])
            .await
            .expect("unauthenticated Z-Library EAPI search should succeed");
        let t_zlib_search = t1.elapsed();
        assert!(!page.books.is_empty(), "Z-Library search returned 0 books");
        for b in &page.books {
            assert!(
                !b.description.contains("19 cm") && !b.description.contains("\\\""),
                "description still uncleaned: {:?}",
                b.description
            );
            assert!(
                b.author.is_empty() || !b.author.eq_ignore_ascii_case(&b.title),
                "title duplicated in author: {:?}",
                b.title
            );
        }
        eprintln!(
            "[LIVE ZLIB] domain={domain} ({t_domain:?}) search={t_zlib_search:?} books={} first={:?}",
            page.books.len(),
            page.books[0].title
        );

        let t_search = Instant::now();
        let mut first_comic_at: Option<Duration> = None;
        let mut batches = 0usize;
        let comics = crate::comics_online::search_comics_progressive(
            &client,
            "Fullmetal Alchemist",
            |done, total, ranked| {
                batches += 1;
                if first_comic_at.is_none() && !ranked.is_empty() {
                    first_comic_at = Some(t_search.elapsed());
                }
                eprintln!(
                    "[LIVE PROGRESSIVE +{:?}] {done}/{total} -> {} comics",
                    t_search.elapsed(),
                    ranked.len()
                );
            },
        )
        .await;
        let t_search_total = t_search.elapsed();
        eprintln!(
            "[LIVE COMIC SEARCH] first_results={first_comic_at:?} total={t_search_total:?} batches={batches}"
        );
        assert!(batches >= 3, "expected progressive streaming batches");
        assert!(!comics.is_empty(), "Comic search returned 0 series");
        let fma = comics
            .iter()
            .find(|c| {
                c.title.eq_ignore_ascii_case("Fullmetal Alchemist")
                    && !c.media_type.eq_ignore_ascii_case("webtoon")
            })
            .unwrap_or(&comics[0]);
        let t_detail = Instant::now();
        let details = crate::comics_online::load_comic_series_details(&client, fma)
            .await
            .expect("should load comic series details and reintegrate chapters into volumes");
        eprintln!(
            "[LIVE FMA DETAIL {:?}] title={:?} chapters={} volumes={} first_vol={:?} estimated={}",
            t_detail.elapsed(),
            details.series.title,
            details.total_chapters,
            details.volumes.len(),
            details.volumes[0].title,
            details.volumes[0].is_estimated
        );
        assert_eq!(
            details.volumes.len(),
            27,
            "Fullmetal Alchemist manga should resolve to exactly 27 official volumes, got {}",
            details.volumes.len()
        );
        assert!(
            !details.volumes[0].is_estimated,
            "Vol 1 should be official, not auto-grouped"
        );

        let thumb_client = crate::downloads::shared_thumb_client();
        for v_idx in 0..3 {
            let vol = &details.volumes[v_idx];
            let bytes = crate::downloads::fetch_remote_thumb_bytes_with_fallbacks(
                thumb_client,
                vol.cover_url.as_deref(),
                details.series.cover_url.as_deref(),
                None,
            )
            .await
            .unwrap_or_else(|| {
                panic!(
                    "Volume {} cover should load: {:?}",
                    vol.volume_number, vol.cover_url
                )
            });
            assert!(
                bytes.len() > 2000 && image::load_from_memory(&bytes).is_ok(),
                "Volume {} cover should decode as a real image (got {} bytes from {:?})",
                vol.volume_number,
                bytes.len(),
                vol.cover_url
            );
            eprintln!(
                "[LIVE FMA VOL {} COVER] {} bytes from {:?}",
                vol.volume_number,
                bytes.len(),
                vol.cover_url
            );
        }

        let dl_tmp = std::env::temp_dir().join(format!(
            "kindle-thing-live-cbz-{}",
            Uuid::new_v4().simple()
        ));
        let cancel = AtomicBool::new(false);
        let mut total_pages_dl = 0usize;
        let t_vol = Instant::now();
        let cbz_path = crate::comics_online::download_comic_volume_to_cbz(
            &client,
            &details.series,
            &details.volumes[0],
            &dl_tmp,
            &cancel,
            |prog| {
                total_pages_dl = prog.pages_total;
            },
        )
        .await
        .expect("Vol 1 CBZ download should succeed");
        let vol_elapsed = t_vol.elapsed();
        let cbz_bytes = fs::metadata(&cbz_path).unwrap().len();
        let mb_per_s = (cbz_bytes as f64 / (1024.0 * 1024.0)) / vol_elapsed.as_secs_f64();
        eprintln!(
            "[LIVE FMA VOL 1 CBZ] chapters={} pages={total_pages_dl} size={:.2} MB elapsed={vol_elapsed:?} throughput={mb_per_s:.2} MB/s",
            details.volumes[0].chapters.len(),
            cbz_bytes as f64 / (1024.0 * 1024.0),
        );
        let archive = zip::ZipArchive::new(File::open(&cbz_path).unwrap()).unwrap();
        assert!(
            archive.len() > total_pages_dl,
            "expected pages + ComicInfo.xml in CBZ"
        );
        let _ = fs::remove_dir_all(&dl_tmp);

        let looked = kt_metadata::lookup_open_library(
            "Fullmetal Alchemist Vol. 1",
            "Hiromu Arakawa",
            "",
            "",
        );
        eprintln!("[LIVE OL FMA V1] {looked:?}");
        assert!(
            looked.isbn.is_some(),
            "expected ISBN for Fullmetal Alchemist Vol. 1"
        );
        assert!(
            looked.asin.is_some(),
            "expected ASIN for Fullmetal Alchemist Vol. 1"
        );
    });
}
