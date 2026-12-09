//! Bounded sliding-window parallel PDF chapter streaming into a merged CBZ archive.

use crate::common::extract_pdf_page_bytes;
use anyhow::Result;
use kt_core::progress::ProgressThrottler;
use kt_pdf::pdf_comic::PdfComicDocument;
use std::{
    collections::HashMap,
    fs::File,
    io::{BufWriter, Write as _},
    sync::{Condvar, Mutex, PoisonError, mpsc},
};

pub(super) fn write_pdf_chapter_into_cbz<F>(
    doc: &PdfComicDocument,
    ch_dir: &str,
    zip: &mut zip::ZipWriter<BufWriter<File>>,
    stored: zip::write::SimpleFileOptions,
    mut on_page: F,
) -> Result<usize>
where
    F: FnMut(usize, usize),
{
    let count = doc.page_count();
    if count == 0 {
        return Ok(0);
    }

    let write_one =
        |p_idx: usize, bytes: &[u8], zip: &mut zip::ZipWriter<BufWriter<File>>| -> Result<()> {
            let ext = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                "png"
            } else {
                "jpg"
            };
            zip.start_file(format!("{ch_dir}/{:04}.{ext}", p_idx + 1), stored)?;
            zip.write_all(bytes)?;
            Ok(())
        };

    let mut page_throttler = ProgressThrottler::default_cadence();
    if count < 4 {
        let mut session = doc.new_worker_session()?;
        for p_idx in 0..count {
            let bytes = extract_pdf_page_bytes(doc, p_idx, &mut session)?;
            write_one(p_idx, &bytes, zip)?;
            let done = p_idx + 1;
            if page_throttler.should_emit(done, count) {
                on_page(done, count);
            }
        }
        return Ok(count);
    }

    const CHANNEL_CAP: usize = 8;
    const WINDOW: usize = 8;

    doc.prewarm_all_pages();

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8)
        .min(count);

    struct WindowState {
        next_claim: usize,
        next_write: usize,
        stop: bool,
        startup_error: Option<anyhow::Error>,
    }

    let state = Mutex::new(WindowState {
        next_claim: 0,
        next_write: 0,
        stop: false,
        startup_error: None,
    });
    let cvar = Condvar::new();
    let (tx, rx) = mpsc::sync_channel::<(usize, Result<Vec<u8>>)>(CHANNEL_CAP);

    let res: Result<()> = std::thread::scope(|s| {
        for _ in 0..workers {
            let tx = tx.clone();
            let state = &state;
            let cvar = &cvar;
            s.spawn(move || {
                let mut session = match doc.new_worker_session() {
                    Ok(sess) => sess,
                    Err(err) => {
                        let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                        st.stop = true;
                        if st.startup_error.is_none() {
                            st.startup_error = Some(err);
                        }
                        cvar.notify_all();
                        return;
                    }
                };

                loop {
                    let p_idx = {
                        let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                        loop {
                            if st.stop || st.next_claim >= count {
                                return;
                            }
                            if st.next_claim < st.next_write + WINDOW {
                                let idx = st.next_claim;
                                st.next_claim += 1;
                                break idx;
                            }
                            st = cvar.wait(st).unwrap_or_else(PoisonError::into_inner);
                        }
                    };

                    let page_res = extract_pdf_page_bytes(doc, p_idx, &mut session);
                    let failed = page_res.is_err();
                    if failed {
                        let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                        st.stop = true;
                        cvar.notify_all();
                    }
                    if tx.send((p_idx, page_res)).is_err() || failed {
                        break;
                    }
                }
            });
        }
        drop(tx);

        let mut pending: HashMap<usize, Vec<u8>> = HashMap::new();
        let mut next_write = 0usize;
        let mut loop_res: Result<()> = Ok(());

        while next_write < count {
            while let Some(bytes) = pending.remove(&next_write) {
                if let Err(e) = write_one(next_write, &bytes, zip) {
                    loop_res = Err(e);
                    break;
                }
                next_write += 1;
                if page_throttler.should_emit(next_write, count) {
                    on_page(next_write, count);
                }
                {
                    let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                    st.next_write = next_write;
                    cvar.notify_all();
                }
            }
            if loop_res.is_err() || next_write >= count {
                break;
            }

            match rx.recv() {
                Ok((idx, Ok(bytes))) => {
                    if idx == next_write {
                        if let Err(e) = write_one(next_write, &bytes, zip) {
                            loop_res = Err(e);
                            break;
                        }
                        next_write += 1;
                        if page_throttler.should_emit(next_write, count) {
                            on_page(next_write, count);
                        }
                        {
                            let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                            st.next_write = next_write;
                            cvar.notify_all();
                        }
                    } else {
                        pending.insert(idx, bytes);
                    }
                }
                Ok((_, Err(err))) => {
                    loop_res = Err(err);
                    break;
                }
                Err(_) => {
                    let startup_err = state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .startup_error
                        .take();
                    loop_res = Err(startup_err.unwrap_or_else(|| {
                        anyhow::anyhow!(
                            "PDF worker exited unexpectedly before completing page {}",
                            next_write + 1
                        )
                    }));
                    break;
                }
            }
        }

        {
            let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
            st.stop = true;
            cvar.notify_all();
        }
        drop(rx);

        loop_res
    });

    res?;
    Ok(count)
}
