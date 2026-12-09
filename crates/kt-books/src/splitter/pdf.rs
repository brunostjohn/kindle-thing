//! Bounded sliding-window parallel PDF range streaming and size estimation for CBZ splitting.

use super::source::clean_zip_entry_name;
use crate::common::extract_pdf_page_bytes;
use anyhow::Result;
use kt_media::images::{check_cancelled, is_cancelled};
use kt_pdf::pdf_comic::{PdfComicDocument, PdfWorkerSession};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufWriter, Write as _},
    ops::Range,
    sync::{Condvar, Mutex, PoisonError, atomic::AtomicBool, mpsc},
};

fn write_pdf_page_bytes(
    src_idx: usize,
    local_idx: usize,
    bytes: &[u8],
    used_names: &mut HashSet<String>,
    out_zip: &mut zip::ZipWriter<BufWriter<File>>,
    opts: zip::write::SimpleFileOptions,
) -> Result<()> {
    let ext = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else {
        "jpg"
    };
    let raw_name = format!("{:04}.{ext}", src_idx + 1);
    let zip_entry_name = clean_zip_entry_name(&raw_name, local_idx, used_names);
    out_zip.start_file(&zip_entry_name, opts)?;
    out_zip.write_all(bytes)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn write_pdf_range_into_zip<F>(
    doc: &PdfComicDocument,
    cached_pages: &mut HashMap<usize, Vec<u8>>,
    src_range: Range<usize>,
    used_names: &mut HashSet<String>,
    out_zip: &mut zip::ZipWriter<BufWriter<File>>,
    opts: zip::write::SimpleFileOptions,
    cancel: Option<&AtomicBool>,
    written_pages: &mut usize,
    kept_total: usize,
    progress: &mut F,
) -> Result<()>
where
    F: FnMut(usize, usize),
{
    let page_count = src_range.len();
    let src_start = src_range.start;

    if page_count < 4 {
        let mut session_opt: Option<PdfWorkerSession<'_>> = None;
        for local_idx in 0..page_count {
            check_cancelled(cancel)?;
            let src_idx = src_start + local_idx;
            let bytes = if let Some(cached) = cached_pages.remove(&src_idx) {
                cached
            } else {
                let session = match session_opt.as_mut() {
                    Some(s) => s,
                    None => session_opt.insert(doc.new_worker_session()?),
                };
                extract_pdf_page_bytes(doc, src_idx, session)?
            };
            write_pdf_page_bytes(src_idx, local_idx, &bytes, used_names, out_zip, opts)?;
            *written_pages += 1;
            progress(*written_pages, kept_total);
        }
        return Ok(());
    }

    const CHANNEL_CAP: usize = 8;
    const WINDOW: usize = 8;

    let mut pending: HashMap<usize, Vec<u8>> = HashMap::new();
    let mut cached_offsets: HashSet<usize> = HashSet::new();
    for local_idx in 0..page_count {
        let src_idx = src_start + local_idx;
        if let Some(bytes) = cached_pages.remove(&src_idx) {
            pending.insert(local_idx, bytes);
            cached_offsets.insert(local_idx);
        }
    }

    let uncached_count = page_count - cached_offsets.len();
    if uncached_count == 0 {
        for local_idx in 0..page_count {
            check_cancelled(cancel)?;
            let bytes = pending.remove(&local_idx).unwrap();
            write_pdf_page_bytes(
                src_start + local_idx,
                local_idx,
                &bytes,
                used_names,
                out_zip,
                opts,
            )?;
            *written_pages += 1;
            progress(*written_pages, kept_total);
        }
        return Ok(());
    }

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8)
        .min(uncached_count);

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

    std::thread::scope(|s| {
        for _ in 0..workers {
            let tx = tx.clone();
            let state = &state;
            let cvar = &cvar;
            let cached_offsets = &cached_offsets;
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
                    if is_cancelled(cancel) {
                        let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                        st.stop = true;
                        cvar.notify_all();
                        break;
                    }

                    let local_idx = {
                        let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                        loop {
                            if st.stop {
                                return;
                            }
                            while st.next_claim < page_count
                                && cached_offsets.contains(&st.next_claim)
                            {
                                st.next_claim += 1;
                            }
                            if st.next_claim >= page_count {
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

                    if is_cancelled(cancel) {
                        let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                        st.stop = true;
                        cvar.notify_all();
                        break;
                    }

                    let res = extract_pdf_page_bytes(doc, src_start + local_idx, &mut session);
                    let failed = res.is_err();
                    if failed {
                        let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                        st.stop = true;
                        cvar.notify_all();
                    }
                    if tx.send((local_idx, res)).is_err() || failed {
                        break;
                    }
                }
            });
        }
        drop(tx);

        let mut next_write = 0usize;
        let mut loop_res: Result<()> = Ok(());

        while next_write < page_count {
            if let Err(e) = check_cancelled(cancel) {
                loop_res = Err(e);
                break;
            }

            while let Some(bytes) = pending.remove(&next_write) {
                if let Err(e) = check_cancelled(cancel) {
                    loop_res = Err(e);
                    break;
                }
                if let Err(e) = write_pdf_page_bytes(
                    src_start + next_write,
                    next_write,
                    &bytes,
                    used_names,
                    out_zip,
                    opts,
                ) {
                    loop_res = Err(e);
                    break;
                }
                *written_pages += 1;
                progress(*written_pages, kept_total);
                next_write += 1;
                {
                    let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                    st.next_write = next_write;
                    cvar.notify_all();
                }
            }
            if loop_res.is_err() || next_write >= page_count {
                break;
            }

            match rx.recv() {
                Ok((idx, Ok(bytes))) => {
                    if idx == next_write {
                        if let Err(e) = check_cancelled(cancel) {
                            loop_res = Err(e);
                            break;
                        }
                        if let Err(e) = write_pdf_page_bytes(
                            src_start + next_write,
                            next_write,
                            &bytes,
                            used_names,
                            out_zip,
                            opts,
                        ) {
                            loop_res = Err(e);
                            break;
                        }
                        *written_pages += 1;
                        progress(*written_pages, kept_total);
                        next_write += 1;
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
                    loop_res = if let Some(err) = startup_err {
                        Err(err)
                    } else {
                        check_cancelled(cancel).and_then(|()| {
                            Err(anyhow::anyhow!(
                                "PDF worker exited unexpectedly before completing page {}",
                                src_start + next_write + 1
                            ))
                        })
                    };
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
    })
}

pub(super) fn estimate_pdf_page_sizes(
    doc: &PdfComicDocument,
    kept_range: Range<usize>,
    cached_pages: &mut HashMap<usize, Vec<u8>>,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<u64>> {
    const FALLBACK_PDF_PAGE_BYTES: u64 = 350 * 1024;
    let count = kept_range.len();
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut session = doc.new_worker_session()?;
    let sample_n = count.min(6);
    let mut sum = 0u64;
    let mut ok_samples = 0u64;
    cached_pages.reserve(sample_n);
    for k in 0..sample_n {
        check_cancelled(cancel)?;
        let rel_idx = if sample_n <= 1 {
            0
        } else {
            k * (count - 1) / (sample_n - 1)
        };
        let src_idx = kept_range.start + rel_idx;
        if let Ok(bytes) = extract_pdf_page_bytes(doc, src_idx, &mut session) {
            sum = sum.saturating_add(bytes.len() as u64);
            ok_samples += 1;
            cached_pages.insert(src_idx, bytes);
        }
    }
    let avg = sum
        .checked_div(ok_samples)
        .map_or(FALLBACK_PDF_PAGE_BYTES, |v| v.max(1));
    Ok(vec![avg; count])
}
