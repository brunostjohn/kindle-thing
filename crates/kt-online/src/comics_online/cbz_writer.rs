//! Dedicated off-thread streaming CBZ ZIP writer with strict in-order page reordering.

use anyhow::{Context, Result, bail};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufWriter, Write as _},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering as AtomicOrdering},
    },
};

pub(super) type ImagePayload = (Vec<u8>, &'static str);
pub(super) type StagedPage = (usize, Result<ImagePayload>);
pub(super) type PageReorderMap = BTreeMap<(usize, usize), Option<ImagePayload>>;

pub(super) struct ZipPageMsg {
    pub ch_idx: usize,
    pub p_idx: usize,
    pub data: Option<(Vec<u8>, &'static str)>,
}

pub(super) enum ZipWriterCmd {
    Page(ZipPageMsg),
    SetChapterPageCount { ch_idx: usize, count: usize },
}

pub(super) struct StreamingCbzWriter {
    pub tx: async_channel::Sender<ZipWriterCmd>,
    pub abort: Arc<AtomicBool>,
    pub handle: std::thread::JoinHandle<Result<(usize, Vec<usize>)>>,
}

/// Dedicated OS writer thread owning a 1 MiB buffered `ZipWriter` and an in-order `BTreeMap`
/// reorder buffer so concurrent HTTP page downloads stream straight into a properly ordered CBZ
/// archive with zero Tokio thread blocking, instant cancel abort, and minimal peak RAM.
pub(super) fn spawn_streaming_cbz_writer(
    pending_path: PathBuf,
    cover_bytes: Option<(Vec<u8>, &'static str)>,
    comic_info_xml: String,
    chapter_folders: Vec<String>,
    mut chapter_page_counts: Vec<usize>,
    abort: Arc<AtomicBool>,
) -> Result<StreamingCbzWriter> {
    let (tx, rx) = async_channel::bounded::<ZipWriterCmd>(64);
    let thread_abort = Arc::clone(&abort);
    let handle = std::thread::Builder::new()
        .name("cbz-stream-writer".to_owned())
        .spawn(move || -> Result<(usize, Vec<usize>)> {
            let file = File::create(&pending_path)
                .with_context(|| format!("Couldn't create CBZ {}", pending_path.display()))?;
            let mut zip = zip::ZipWriter::new(BufWriter::with_capacity(1024 * 1024, file))
                .set_auto_large_file();
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let deflated = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);

            if thread_abort.load(AtomicOrdering::Relaxed) {
                bail!("Download cancelled.");
            }

            if let Some((bytes, ext)) = cover_bytes {
                zip.start_file(format!("000 - Cover/0000.{ext}"), stored)?;
                zip.write_all(&bytes)?;
            }

            zip.start_file("ComicInfo.xml", deflated)?;
            zip.write_all(comic_info_xml.as_bytes())?;

            let mut reorder: PageReorderMap = BTreeMap::new();
            let mut next_ch = 0usize;
            let mut next_p = 0usize;
            while next_ch < chapter_page_counts.len() && chapter_page_counts[next_ch] == 0 {
                next_ch += 1;
            }

            let mut total_pages_written = 0usize;
            let mut per_chapter_written = vec![0usize; chapter_page_counts.len()];

            let drain_ready = |zip: &mut zip::ZipWriter<BufWriter<File>>,
                               reorder: &mut PageReorderMap,
                               chapter_page_counts: &[usize],
                               next_ch: &mut usize,
                               next_p: &mut usize,
                               total_pages_written: &mut usize,
                               per_chapter_written: &mut [usize]|
             -> Result<()> {
                while *next_ch < chapter_page_counts.len() {
                    if *next_p >= chapter_page_counts[*next_ch] {
                        *next_ch += 1;
                        *next_p = 0;
                        continue;
                    }
                    let key = (*next_ch, *next_p);
                    let Some(payload) = reorder.remove(&key) else {
                        break;
                    };
                    if let Some((bytes, ext)) = payload {
                        let ch_folder = &chapter_folders[*next_ch];
                        zip.start_file(format!("{ch_folder}/{:04}.{ext}", *next_p + 1), stored)?;
                        zip.write_all(&bytes)?;
                        *total_pages_written += 1;
                        per_chapter_written[*next_ch] += 1;
                    }
                    *next_p += 1;
                    while *next_ch < chapter_page_counts.len()
                        && *next_p >= chapter_page_counts[*next_ch]
                    {
                        *next_ch += 1;
                        *next_p = 0;
                    }
                }
                Ok(())
            };

            while let Ok(cmd) = rx.recv_blocking() {
                if thread_abort.load(AtomicOrdering::Relaxed) {
                    bail!("Download cancelled.");
                }
                match cmd {
                    ZipWriterCmd::SetChapterPageCount { ch_idx, count } => {
                        if let Some(slot) = chapter_page_counts.get_mut(ch_idx) {
                            *slot = count;
                        }
                    }
                    ZipWriterCmd::Page(msg) => {
                        reorder.insert((msg.ch_idx, msg.p_idx), msg.data);
                    }
                }
                drain_ready(
                    &mut zip,
                    &mut reorder,
                    &chapter_page_counts,
                    &mut next_ch,
                    &mut next_p,
                    &mut total_pages_written,
                    &mut per_chapter_written,
                )?;
            }

            if thread_abort.load(AtomicOrdering::Relaxed) {
                bail!("Download cancelled.");
            }

            for ((ch_idx, p_idx), payload) in reorder {
                if thread_abort.load(AtomicOrdering::Relaxed) {
                    bail!("Download cancelled.");
                }
                if let Some((bytes, ext)) = payload {
                    let ch_folder = &chapter_folders[ch_idx];
                    zip.start_file(format!("{ch_folder}/{:04}.{ext}", p_idx + 1), stored)?;
                    zip.write_all(&bytes)?;
                    total_pages_written += 1;
                    per_chapter_written[ch_idx] += 1;
                }
            }

            let mut writer = zip.finish()?;
            writer.flush()?;
            Ok((total_pages_written, per_chapter_written))
        })
        .context("Couldn't start CBZ writer thread.")?;

    Ok(StreamingCbzWriter { tx, abort, handle })
}

pub(super) async fn abort_and_join_writer(
    tx: async_channel::Sender<ZipWriterCmd>,
    abort: &AtomicBool,
    handle: std::thread::JoinHandle<Result<(usize, Vec<usize>)>>,
) {
    abort.store(true, AtomicOrdering::Relaxed);
    drop(tx);
    let _ = tokio::task::spawn_blocking(move || handle.join()).await;
}
