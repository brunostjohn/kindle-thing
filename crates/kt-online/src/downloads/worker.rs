//! Download worker execution for Z-Library books and comic CBZ volumes.

use super::{
    events::OnlineEvent,
    manager::OnlineManager,
    queue::DownloadPayload,
    thumbs::{fetch_remote_thumb_bytes_with_fallback, shared_thumb_client},
    types::DownloadedBookPrefill,
};
use crate::{
    comics_online::download_comic_volume_to_cbz,
    zlibrary::{ZlibError, download_book, fetch_book_details, sanitize_filename},
};
use kt_media::images::{decode_cover_to_rgb, encode_opaque_jpeg_rgb};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

impl OnlineManager {
    pub(super) async fn execute_task(
        self: Arc<Self>,
        task_id: String,
        payload: DownloadPayload,
        cancel: Arc<AtomicBool>,
    ) {
        /// RAII guard so even an unexpected panic releases `active_count` and wakes the scheduler.
        struct ActiveTaskGuard {
            mgr: Arc<OnlineManager>,
            task_id: String,
            finished: bool,
        }
        impl Drop for ActiveTaskGuard {
            fn drop(&mut self) {
                if !self.finished {
                    self.mgr.finish_task_error(
                        &self.task_id,
                        "Download worker exited unexpectedly.".to_owned(),
                        false,
                        false,
                    );
                }
            }
        }
        let mut active_guard = ActiveTaskGuard {
            mgr: Arc::clone(&self),
            task_id: task_id.clone(),
            finished: false,
        };

        let mut last_emit = Instant::now() - Duration::from_secs(1);
        let http_client = self.client.clone();

        match payload {
            DownloadPayload::ZlibBook(mut book) => {
                let domain_res = self.resolve_active_domain().await;
                let session = self.current_session();

                let prefetch_cover_url = book.cover_url.clone();
                let prefetch_isbn =
                    (!book.isbn.trim().is_empty()).then(|| book.isbn.trim().to_owned());
                let cover_prefetch = tokio::spawn(async move {
                    fetch_remote_thumb_bytes_with_fallback(
                        shared_thumb_client(),
                        prefetch_cover_url.as_deref(),
                        prefetch_isbn.as_deref(),
                    )
                    .await
                });

                let mut active_domain = String::new();
                let outcome = match domain_res {
                    Ok(domain) => {
                        active_domain = domain.clone();
                        let book_key = if book.id.is_empty() {
                            Uuid::new_v4().simple().to_string()[..8].to_owned()
                        } else {
                            book.id.clone()
                        };
                        let book_dir = self.root.join("downloads").join("books").join(format!(
                            "{}-{}",
                            sanitize_filename(&book.title)
                                .chars()
                                .take(60)
                                .collect::<String>(),
                            book_key
                        ));
                        let mgr_cb = Arc::clone(&self);
                        let tid_cb = task_id.clone();
                        download_book(
                            &http_client,
                            &domain,
                            session.is_authenticated().then_some(&session),
                            &book,
                            &book_dir,
                            &cancel,
                            move |written, total, msg| {
                                let frac = match total {
                                    Some(t) if t > 0 => {
                                        (written as f32 / t as f32).clamp(0.0, 0.99)
                                    }
                                    _ => 0.0,
                                };
                                let force = total.is_some_and(|t| written >= t);
                                if force || last_emit.elapsed() >= Duration::from_millis(100) {
                                    last_emit = Instant::now();
                                    mgr_cb.update_task_progress(
                                        &tid_cb, frac, written, total, 0, 0, msg, force,
                                    );
                                }
                            },
                        )
                        .await
                    }
                    Err(err) => Err(err),
                };

                match outcome {
                    Ok(path) => {
                        let need_details = book.isbn.trim().is_empty()
                            && book.asin.trim().is_empty()
                            && !active_domain.is_empty()
                            && !book.id.is_empty()
                            && !book.hash.is_empty();

                        let details_fut = async {
                            if !need_details {
                                return None;
                            }
                            tokio::time::timeout(
                                Duration::from_secs(3),
                                fetch_book_details(
                                    &http_client,
                                    &active_domain,
                                    session.is_authenticated().then_some(&session),
                                    &book.id,
                                    &book.hash,
                                ),
                            )
                            .await
                            .ok()
                            .and_then(Result::ok)
                        };

                        let (prefetched_cover, detailed_opt) =
                            tokio::join!(cover_prefetch, details_fut);
                        let mut cover_bytes = prefetched_cover.ok().flatten();

                        if let Some(detailed) = detailed_opt {
                            if !detailed.isbn.trim().is_empty() {
                                book.isbn = detailed.isbn;
                            }
                            if !detailed.asin.trim().is_empty() {
                                book.asin = detailed.asin;
                            }
                            if book.description.is_empty() && !detailed.description.is_empty() {
                                book.description = detailed.description;
                            }
                        }

                        if cover_bytes.is_none() && !book.isbn.trim().is_empty() {
                            cover_bytes = fetch_remote_thumb_bytes_with_fallback(
                                shared_thumb_client(),
                                None,
                                Some(book.isbn.trim()),
                            )
                            .await;
                        }

                        let cover_dest = path.parent().unwrap_or(&self.root).join("cover.jpg");
                        let raw_path_for_canon = path.clone();
                        let (cover_path, canon_path) = tokio::task::spawn_blocking(move || {
                            let cov = cover_bytes
                                .and_then(|raw| save_cover_bytes(&raw, &cover_dest).ok());
                            let canon = raw_path_for_canon
                                .canonicalize()
                                .unwrap_or(raw_path_for_canon);
                            (cov, canon)
                        })
                        .await
                        .unwrap_or((None, path));

                        let prefill = DownloadedBookPrefill {
                            title: book.title.clone(),
                            author: book.author.clone(),
                            series: book.series.clone(),
                            series_index: book.volume.clone(),
                            isbn: book.isbn.clone(),
                            asin: book.asin.clone(),
                            description: book.description.clone(),
                            publisher: book.publisher.clone(),
                            pub_date: book.year.clone(),
                            language: book.language.clone(),
                            tags: book.categories.clone(),
                            cover_path,
                            direction: None,
                        };

                        if session.is_authenticated() {
                            let updated_session = self.session.write().ok().map(|mut s| {
                                s.daily_used = Some(s.daily_used.unwrap_or(0).saturating_add(1));
                                s.clone()
                            });
                            if let Some(updated) = updated_session {
                                let save_root = self.root.clone();
                                let save_sess = updated.clone();
                                let _ = tokio::task::spawn_blocking(move || {
                                    let _ = save_sess.save(&save_root);
                                })
                                .await;
                                self.events.emit(OnlineEvent::ZlibSessionUpdated {
                                    session: updated,
                                    notice: None,
                                });
                            }
                        }

                        active_guard.finished = true;
                        self.finish_task_success(&task_id, canon_path.clone());
                        self.events.emit(OnlineEvent::OnlineDownloadCompleted {
                            path: canon_path,
                            prefill: Some(prefill),
                        });
                    }
                    Err(ZlibError::Cancelled) => {
                        cover_prefetch.abort();
                        active_guard.finished = true;
                        self.finish_task_cancelled(&task_id);
                    }
                    Err(err) => {
                        cover_prefetch.abort();
                        let rate_limited = err.is_daily_limit();
                        let auth_required = err.is_auth_required();
                        let msg = err.to_string();
                        active_guard.finished = true;
                        self.finish_task_error(&task_id, msg.clone(), rate_limited, auth_required);
                        if rate_limited || auth_required {
                            self.halt_queued_zlib_tasks(&msg, rate_limited, auth_required);
                        }
                    }
                }
            }
            DownloadPayload::ComicVolume { series, volume } => {
                let dest_root = self.root.join("downloads").join("comics");
                let mut total_bytes_downloaded = 0u64;
                let mgr_cb = Arc::clone(&self);
                let tid_cb = task_id.clone();
                let res = download_comic_volume_to_cbz(
                    &http_client,
                    &series,
                    &volume,
                    &dest_root,
                    &cancel,
                    move |prog| {
                        total_bytes_downloaded =
                            total_bytes_downloaded.saturating_add(prog.bytes_delta);
                        let force_emit = prog.frac >= 0.98 || prog.pages_done <= 1;
                        if force_emit || last_emit.elapsed() >= Duration::from_millis(100) {
                            last_emit = Instant::now();
                            mgr_cb.update_task_progress(
                                &tid_cb,
                                prog.frac,
                                total_bytes_downloaded,
                                None,
                                prog.pages_done,
                                prog.pages_total,
                                &prog.detail,
                                force_emit,
                            );
                        }
                    },
                )
                .await;

                match res {
                    Ok(path) => {
                        let canon_path = tokio::task::spawn_blocking(move || {
                            path.canonicalize().unwrap_or(path)
                        })
                        .await
                        .unwrap_or_default();
                        active_guard.finished = true;
                        self.finish_task_success(&task_id, canon_path.clone());
                        self.events.emit(OnlineEvent::OnlineDownloadCompleted {
                            path: canon_path,
                            prefill: None,
                        });
                    }
                    Err(err) => {
                        active_guard.finished = true;
                        if cancel.load(Ordering::Relaxed)
                            || err.to_string().to_ascii_lowercase().contains("cancelled")
                        {
                            self.finish_task_cancelled(&task_id);
                        } else {
                            self.finish_task_error(&task_id, err.to_string(), false, false);
                        }
                    }
                }
            }
        }
    }
}

fn save_cover_bytes(bytes: &[u8], dest: &Path) -> anyhow::Result<PathBuf> {
    let rgb = decode_cover_to_rgb(bytes)?;
    let jpeg = encode_opaque_jpeg_rgb(&rgb, 88)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(dest, jpeg)?;
    Ok(dest.to_path_buf())
}
