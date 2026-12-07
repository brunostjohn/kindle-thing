// Comic volume splitter (by target size, page count, or equal parts).

use crate::engine::{
    archives::{
        CbtArchiveIndex, ComicArchiveKind, detect_comic_archive_kind,
        extract_cbr_or_cb7_to_dir_with_progress, natural_cmp_path, safe_relative_archive_path,
    },
    images::{
        check_cancelled, encode_opaque_jpeg_rgb, image_paths, is_cancelled, is_comic_source,
        is_pdf_path,
    },
    pdf_comic::{PdfComicDocument, PdfPageOutput, PdfWorkerSession},
};
use anyhow::{Context, Result, bail};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::{Condvar, Mutex, PoisonError, atomic::AtomicBool, mpsc},
};
use uuid::Uuid;

const MAX_COMIC_INFO_BYTES: u64 = 1024 * 1024;
const MAX_CBT_ENTRY_BYTES: u64 = 128 * 1024 * 1024;
const COPY_BUF_BYTES: usize = 256 * 1024;
const ZIP_ENTRY_OVERHEAD: u64 = 128;
const ZIP_ARCHIVE_OVERHEAD: u64 = 512;
const PDF_SPLIT_TARGET_MAX_EDGE: u32 = 2400;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SplitMode {
    MaxSizeMb(u64),
    MaxPages(usize),
    Parts(usize),
}

#[derive(Clone, Debug)]
pub struct SplitResult {
    pub output_paths: Vec<PathBuf>,
    pub part_page_counts: Vec<usize>,
}

struct TempDirGuard(Option<PathBuf>);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_dir_all(p);
        }
    }
}

/// Tracks created `.cbz` files and deletes them automatically if splitting errors or is cancelled.
struct SplitOutputGuard {
    paths: Vec<PathBuf>,
    armed: bool,
}

impl SplitOutputGuard {
    fn new() -> Self {
        Self {
            paths: Vec::new(),
            armed: true,
        }
    }

    fn track(&mut self, path: PathBuf) {
        self.paths.push(path);
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SplitOutputGuard {
    fn drop(&mut self) {
        if self.armed {
            for p in &self.paths {
                let _ = fs::remove_file(p);
            }
        }
    }
}

enum SplitSource {
    Folder {
        root: PathBuf,
        paths: Vec<PathBuf>,
        _temp_guard: Option<TempDirGuard>,
    },
    Cbz {
        archive: Box<zip::ZipArchive<File>>,
        entries: Vec<(String, usize)>,
    },
    Cbt {
        index: CbtArchiveIndex,
        file: File,
        entries: Vec<String>,
    },
    Pdf {
        doc: PdfComicDocument,
        cached_pages: HashMap<usize, Vec<u8>>,
    },
}

fn has_supported_image_ext(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        ext.eq_ignore_ascii_case("jpg")
            || ext.eq_ignore_ascii_case("jpeg")
            || ext.eq_ignore_ascii_case("png")
            || ext.eq_ignore_ascii_case("webp")
            || ext.eq_ignore_ascii_case("gif")
    })
}

fn copy_with_buf<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    buf: &mut [u8],
) -> io::Result<u64> {
    let mut total = 0u64;
    loop {
        let n = match reader.read(buf) {
            Ok(0) => return Ok(total),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        writer.write_all(&buf[..n])?;
        total += n as u64;
    }
}

fn extract_pdf_page_bytes<'a>(
    doc: &'a PdfComicDocument,
    src_idx: usize,
    session: &mut PdfWorkerSession<'a>,
) -> Result<Vec<u8>> {
    match doc.extract_page_output(src_idx, PDF_SPLIT_TARGET_MAX_EDGE, session)? {
        PdfPageOutput::RawJpeg(bytes) => Ok(bytes),
        PdfPageOutput::Rgb(rgb) => encode_opaque_jpeg_rgb(&rgb, 95),
    }
}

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
fn write_pdf_range_into_zip<F>(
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

impl SplitSource {
    fn len(&self) -> usize {
        match self {
            Self::Folder { paths, .. } => paths.len(),
            Self::Cbz { entries, .. } => entries.len(),
            Self::Cbt { entries, .. } => entries.len(),
            Self::Pdf { doc, .. } => doc.page_count(),
        }
    }

    fn collect_kept_sizes(
        &mut self,
        kept_range: Range<usize>,
        need_sizes: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u64>> {
        if !need_sizes {
            return Ok(vec![0u64; kept_range.len()]);
        }
        match self {
            Self::Folder { paths, .. } => collect_file_sizes(&paths[kept_range]),
            Self::Cbz { archive, entries } => {
                let mut sizes = Vec::with_capacity(kept_range.len());
                for &(_, zip_idx) in &entries[kept_range] {
                    let sz = archive
                        .by_index_data(zip_idx)
                        .map(|e| e.size())
                        .unwrap_or(0);
                    sizes.push(sz);
                }
                Ok(sizes)
            }
            Self::Cbt { index, entries, .. } => Ok(entries[kept_range]
                .iter()
                .map(|name| index.entry_size(name).unwrap_or(0))
                .collect()),
            Self::Pdf { doc, cached_pages } => {
                estimate_pdf_page_sizes(doc, kept_range, cached_pages, cancel)
            }
        }
    }

    fn write_non_pdf_page_into_zip(
        &mut self,
        src_idx: usize,
        local_idx: usize,
        used_names: &mut HashSet<String>,
        out_zip: &mut zip::ZipWriter<BufWriter<File>>,
        opts: zip::write::SimpleFileOptions,
        copy_buf: &mut [u8],
    ) -> Result<()> {
        match self {
            Self::Folder { root, paths, .. } => {
                let p = &paths[src_idx];
                let rel_name =
                    crate::platform::normalize_rel_path(p.strip_prefix(root).unwrap_or(p));
                let zip_entry_name = clean_zip_entry_name(&rel_name, local_idx, used_names);
                let mut src_file =
                    File::open(p).with_context(|| format!("Couldn't open page {}", p.display()))?;
                out_zip.start_file(&zip_entry_name, opts)?;
                copy_with_buf(&mut src_file, out_zip, copy_buf)?;
                Ok(())
            }
            Self::Cbz { archive, entries } => {
                let (name, zip_idx) = &entries[src_idx];
                let zip_entry_name = clean_zip_entry_name(name, local_idx, used_names);
                let can_raw_copy = archive.by_index_data(*zip_idx).is_ok_and(|meta| {
                    meta.compression() == zip::CompressionMethod::Stored && !meta.encrypted()
                });
                if can_raw_copy {
                    let raw_entry = archive
                        .by_index_raw(*zip_idx)
                        .with_context(|| format!("Couldn't read {name} from source CBZ"))?;
                    out_zip.raw_copy_file_rename(raw_entry, &zip_entry_name)?;
                } else {
                    let mut entry = archive
                        .by_index(*zip_idx)
                        .with_context(|| format!("Couldn't read {name} from source CBZ"))?;
                    out_zip.start_file(&zip_entry_name, opts)?;
                    copy_with_buf(&mut entry, out_zip, copy_buf)?;
                }
                Ok(())
            }
            Self::Cbt {
                index,
                file,
                entries,
            } => {
                let name = &entries[src_idx];
                let zip_entry_name = clean_zip_entry_name(name, local_idx, used_names);
                let Some((offset, size)) = index.entry_span(name) else {
                    bail!("Entry {name} not found in CBT archive.");
                };
                if size > MAX_CBT_ENTRY_BYTES {
                    bail!("CBT entry {name} is unexpectedly large.");
                }
                file.seek(SeekFrom::Start(offset))?;
                let mut limited = io::Read::by_ref(file).take(size);
                out_zip.start_file(&zip_entry_name, opts)?;
                let copied = copy_with_buf(&mut limited, out_zip, copy_buf)?;
                if copied != size {
                    bail!("Unexpected EOF while reading {name} from CBT archive.");
                }
                Ok(())
            }
            Self::Pdf { .. } => unreachable!("PDF pages are written via write_pdf_range_into_zip"),
        }
    }
}

/// Split a comic folder or archive (`.cbz`, `.cbt`, `.cbr`, `.cb7`) into multiple contiguous
/// `.cbz` volumes using single-page streaming (flat RAM), optional leading/trailing page trimming,
/// updated `ComicInfo.xml` numbering, and cancellation with automatic partial-output cleanup.
#[allow(clippy::too_many_arguments)]
pub fn split_comic_into_cbz_volumes<F>(
    source: &Path,
    dest_dir: &Path,
    base_name: &str,
    mode: SplitMode,
    trim_leading: usize,
    trim_trailing: usize,
    cancel: Option<&AtomicBool>,
    mut progress: F,
) -> Result<SplitResult>
where
    F: FnMut(usize, usize),
{
    check_cancelled(cancel)?;
    match mode {
        SplitMode::MaxSizeMb(0) => bail!("Target split size must be at least 1 MB."),
        SplitMode::MaxPages(0) => bail!("Pages per part must be at least 1."),
        SplitMode::Parts(0) => bail!("Number of parts must be at least 1."),
        _ => {}
    }
    let effective_source_buf: PathBuf;
    let effective_source =
        if source.is_dir() && crate::engine::calibre::is_calibre_book_folder(source) {
            if let Ok(cal) = crate::engine::calibre::parse_calibre_book_folder(source) {
                effective_source_buf = cal.primary_file;
                effective_source_buf.as_path()
            } else {
                source
            }
        } else {
            source
        };

    if !is_comic_source(effective_source) && !is_pdf_path(effective_source) {
        bail!(
            "'{}' is not a comic folder, archive, or PDF.",
            source.display()
        );
    }

    let need_sizes = matches!(mode, SplitMode::MaxSizeMb(_));
    let (mut split_source, comic_info_xml) = open_split_source(effective_source, cancel)?;

    let raw_total = split_source.len();
    if raw_total == 0 {
        bail!("No comic pages were found to split.");
    }
    if trim_leading.saturating_add(trim_trailing) >= raw_total {
        bail!("Trim settings exclude all pages in this comic.");
    }
    let trim_start = trim_leading;
    let trim_end = raw_total - trim_trailing;
    let kept_total = trim_end - trim_start;
    let kept_sizes = split_source.collect_kept_sizes(trim_start..trim_end, need_sizes, cancel)?;

    if let SplitSource::Pdf { doc, .. } = &split_source {
        check_cancelled(cancel)?;
        doc.prewarm_all_pages();
    }

    let ranges = compute_split_ranges(kept_total, &kept_sizes, mode);
    let total_parts = ranges.len();
    let sanitized_base = sanitize_base_name(base_name);

    check_cancelled(cancel)?;
    fs::create_dir_all(dest_dir).with_context(|| {
        format!(
            "Couldn't create destination directory {}",
            dest_dir.display()
        )
    })?;

    let canonical_source = effective_source.canonicalize().ok();
    let canonical_dest_dir = dest_dir
        .canonicalize()
        .unwrap_or_else(|_| dest_dir.to_path_buf());
    let mut reserved_targets: HashSet<PathBuf> = HashSet::with_capacity(total_parts);

    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    let mut copy_buf = if matches!(split_source, SplitSource::Pdf { .. }) {
        Vec::new()
    } else {
        vec![0u8; COPY_BUF_BYTES]
    };

    let mut guard = SplitOutputGuard::new();
    let mut staged_parts: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(total_parts);
    let mut output_paths = Vec::with_capacity(total_parts);
    let mut part_page_counts = Vec::with_capacity(total_parts);
    let mut written_pages = 0usize;

    for (part_zero_idx, range) in ranges.into_iter().enumerate() {
        check_cancelled(cancel)?;
        let part_num = part_zero_idx + 1;
        let part_path = pick_unique_part_path(
            dest_dir,
            &canonical_dest_dir,
            canonical_source.as_deref(),
            &sanitized_base,
            part_num,
            &mut reserved_targets,
        );
        let temp_name = format!(
            ".{sanitized_base}.part-{part_num:02}-{}.pending.cbz",
            &Uuid::new_v4().simple().to_string()[..8]
        );
        let temp_path = dest_dir.join(temp_name);
        guard.track(temp_path.clone());

        let range_start = range.start;
        let page_count = range.len();
        {
            let file = File::create(&temp_path)
                .with_context(|| format!("Couldn't create {}", temp_path.display()))?;
            let mut zip = zip::ZipWriter::new(BufWriter::with_capacity(256 * 1024, file));

            if let Some(ref raw_xml) = comic_info_xml {
                let updated_xml = update_comic_info_xml(
                    raw_xml,
                    part_num,
                    total_parts,
                    trim_start + range_start,
                    page_count,
                );
                zip.start_file("ComicInfo.xml", deflated)?;
                zip.write_all(updated_xml.as_bytes())?;
            }

            let mut used_names = HashSet::with_capacity(page_count);
            if let SplitSource::Pdf { doc, cached_pages } = &mut split_source {
                write_pdf_range_into_zip(
                    doc,
                    cached_pages,
                    (trim_start + range.start)..(trim_start + range.end),
                    &mut used_names,
                    &mut zip,
                    stored,
                    cancel,
                    &mut written_pages,
                    kept_total,
                    &mut progress,
                )?;
            } else {
                for (local_idx, rel_idx) in range.enumerate() {
                    check_cancelled(cancel)?;
                    let src_idx = trim_start + rel_idx;
                    split_source.write_non_pdf_page_into_zip(
                        src_idx,
                        local_idx,
                        &mut used_names,
                        &mut zip,
                        stored,
                        &mut copy_buf,
                    )?;
                    written_pages += 1;
                    progress(written_pages, kept_total);
                }
            }

            check_cancelled(cancel)?;
            zip.finish()?;
        }

        staged_parts.push((temp_path, part_path));
        part_page_counts.push(page_count);
    }

    // Release any open handles on `source` before moving staged parts into place.
    drop(split_source);
    check_cancelled(cancel)?;

    for (temp_path, part_path) in staged_parts {
        fs::rename(&temp_path, &part_path)
            .with_context(|| format!("Couldn't finalize split volume {}", part_path.display()))?;
        guard.track(part_path.clone());
        output_paths.push(part_path);
    }

    guard.disarm();
    Ok(SplitResult {
        output_paths,
        part_page_counts,
    })
}

fn pick_unique_part_path(
    dest_dir: &Path,
    canonical_dest_dir: &Path,
    canonical_source: Option<&Path>,
    sanitized_base: &str,
    part_num: usize,
    reserved: &mut HashSet<PathBuf>,
) -> PathBuf {
    let mut suffix = 0usize;
    loop {
        let name = if suffix == 0 {
            format!("{sanitized_base} - Part {part_num:02}.cbz")
        } else {
            format!("{sanitized_base} - Part {part_num:02} ({}).cbz", suffix + 1)
        };
        let candidate = dest_dir.join(&name);
        let canonical_candidate = canonical_dest_dir.join(&name);
        let hits_source = canonical_source.is_some_and(|s| s == canonical_candidate);
        let already_exists = candidate.exists() || reserved.contains(&canonical_candidate);
        if !hits_source && !already_exists {
            reserved.insert(canonical_candidate);
            return candidate;
        }
        suffix += 1;
    }
}

fn open_split_source(
    source: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<(SplitSource, Option<String>)> {
    if is_pdf_path(source) {
        check_cancelled(cancel)?;
        let doc = PdfComicDocument::open_lazy(source)?;
        let comic_info_xml = read_sibling_comic_info_xml(source);
        return Ok((
            SplitSource::Pdf {
                doc,
                cached_pages: HashMap::new(),
            },
            comic_info_xml,
        ));
    }

    match detect_comic_archive_kind(source) {
        Some(ComicArchiveKind::Cbz) => {
            let file = File::open(source)
                .with_context(|| format!("Couldn't open CBZ archive {}", source.display()))?;
            let mut archive = zip::ZipArchive::new(file)
                .with_context(|| format!("Couldn't read CBZ archive {}", source.display()))?;

            let mut entries: Vec<(String, usize)> = Vec::new();
            let mut comic_info_idx: Option<usize> = None;

            for i in 0..archive.len() {
                let Some(Ok(raw_name)) = archive.name_for_index(i) else {
                    continue;
                };
                if raw_name.ends_with('/') || raw_name.ends_with('\\') {
                    continue;
                }
                if safe_relative_archive_path(&raw_name).is_none() {
                    continue;
                }
                if comic_info_idx.is_none()
                    && raw_name
                        .rsplit(['/', '\\'])
                        .next()
                        .is_some_and(|base| base.eq_ignore_ascii_case("ComicInfo.xml"))
                    && archive
                        .by_index_data(i)
                        .is_ok_and(|meta| meta.size() <= MAX_COMIC_INFO_BYTES)
                {
                    comic_info_idx = Some(i);
                } else if has_supported_image_ext(&raw_name) {
                    entries.push((raw_name.into_owned(), i));
                }
            }

            if entries.is_empty() {
                bail!("This CBZ archive has no JPG, PNG, or WebP pages.");
            }
            entries.sort_by(|a, b| natural_cmp_path(&a.0, &b.0));

            let comic_info_xml = comic_info_idx
                .and_then(|ci_idx| {
                    let entry = archive.by_index(ci_idx).ok()?;
                    let mut buf = Vec::with_capacity(entry.size().min(64 * 1024) as usize);
                    entry
                        .take(MAX_COMIC_INFO_BYTES)
                        .read_to_end(&mut buf)
                        .ok()?;
                    Some(String::from_utf8_lossy(&buf).into_owned())
                })
                .or_else(|| read_sibling_comic_info_xml(source));

            Ok((
                SplitSource::Cbz {
                    archive: Box::new(archive),
                    entries,
                },
                comic_info_xml,
            ))
        }
        Some(ComicArchiveKind::Cbt) => {
            let index = CbtArchiveIndex::open(source)?;
            let entries = index.image_entries()?;
            let mut file = File::open(source)
                .with_context(|| format!("Couldn't open CBT archive {}", source.display()))?;
            let comic_info_xml = index
                .read_comic_info_with_file(&mut file)
                .or_else(|| read_sibling_comic_info_xml(source));
            Ok((
                SplitSource::Cbt {
                    index,
                    file,
                    entries,
                },
                comic_info_xml,
            ))
        }
        Some(ComicArchiveKind::Cbr | ComicArchiveKind::Cb7) => {
            check_cancelled(cancel)?;
            let tmp = std::env::temp_dir().join(format!("kt-split-{}", Uuid::new_v4()));
            let guard = TempDirGuard(Some(tmp.clone()));
            extract_cbr_or_cb7_to_dir_with_progress(source, &tmp, |_, _| {})?;
            check_cancelled(cancel)?;
            let root = tmp.canonicalize().unwrap_or(tmp);
            let paths = image_paths(&root)?;
            let comic_info_xml =
                read_folder_comic_info(&root).or_else(|| read_sibling_comic_info_xml(source));
            Ok((
                SplitSource::Folder {
                    root,
                    paths,
                    _temp_guard: Some(guard),
                },
                comic_info_xml,
            ))
        }
        None => {
            let root = source
                .canonicalize()
                .with_context(|| format!("Couldn't open folder {}", source.display()))?;
            let paths = image_paths(&root)?;
            let comic_info_xml = read_folder_comic_info(&root);
            Ok((
                SplitSource::Folder {
                    root,
                    paths,
                    _temp_guard: None,
                },
                comic_info_xml,
            ))
        }
    }
}

fn estimate_pdf_page_sizes(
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

fn read_sibling_comic_info_xml(source: &Path) -> Option<String> {
    let parent = source.parent()?;
    let stem = source.file_stem()?.to_str()?;
    if stem.is_empty() {
        return None;
    }
    let exact = parent.join(format!("{stem}.ComicInfo.xml"));
    let path = if exact.is_file() {
        exact
    } else {
        let target = format!("{stem}.comicinfo.xml");
        fs::read_dir(parent)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .find(|p| {
                p.is_file()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.eq_ignore_ascii_case(&target))
            })?
    };
    if fs::metadata(&path)
        .map(|m| m.len() > MAX_COMIC_INFO_BYTES)
        .unwrap_or(true)
    {
        return None;
    }
    fs::read(&path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

fn collect_file_sizes(paths: &[PathBuf]) -> Result<Vec<u64>> {
    let mut sizes = Vec::with_capacity(paths.len());
    for p in paths {
        let len = fs::metadata(p)
            .with_context(|| format!("Couldn't stat {}", p.display()))?
            .len();
        sizes.push(len);
    }
    Ok(sizes)
}

fn compute_split_ranges(
    kept_total: usize,
    kept_sizes: &[u64],
    mode: SplitMode,
) -> Vec<Range<usize>> {
    match mode {
        SplitMode::MaxPages(max_pages) => {
            let step = max_pages.max(1);
            let mut ranges = Vec::with_capacity(kept_total.div_ceil(step));
            let mut start = 0usize;
            while start < kept_total {
                let end = (start + step).min(kept_total);
                ranges.push(start..end);
                start = end;
            }
            ranges
        }
        SplitMode::Parts(parts) => {
            let n = parts.clamp(1, kept_total);
            let base = kept_total / n;
            let rem = kept_total % n;
            let mut ranges = Vec::with_capacity(n);
            let mut start = 0usize;
            for i in 0..n {
                let len = base + usize::from(i < rem);
                let end = start + len;
                ranges.push(start..end);
                start = end;
            }
            ranges
        }
        SplitMode::MaxSizeMb(max_mb) => {
            let max_bytes = max_mb.max(1).saturating_mul(1024 * 1024);
            let mut ranges = Vec::new();
            let mut start = 0usize;
            while start < kept_total {
                let mut acc = ZIP_ARCHIVE_OVERHEAD;
                let mut end = start;
                while end < kept_total {
                    let entry_cost = kept_sizes[end].saturating_add(ZIP_ENTRY_OVERHEAD);
                    if end > start && acc.saturating_add(entry_cost) > max_bytes {
                        break;
                    }
                    acc = acc.saturating_add(entry_cost);
                    end += 1;
                }
                ranges.push(start..end);
                start = end;
            }
            ranges
        }
    }
}

fn sanitize_base_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(|c| c == ' ' || c == '.');
    let limited: String = trimmed.chars().take(120).collect();
    let final_name = limited.trim_matches(|c| c == ' ' || c == '.');
    if final_name.is_empty() {
        "Comic".into()
    } else {
        final_name.to_owned()
    }
}

fn clean_zip_entry_name(raw_rel: &str, local_idx: usize, used: &mut HashSet<String>) -> String {
    let norm = raw_rel.replace('\\', "/");
    let mut segs: Vec<&str> = Vec::new();
    for seg in norm.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.starts_with('.') || seg == "__MACOSX"
        {
            continue;
        }
        segs.push(seg);
    }
    let ext = segs
        .last()
        .and_then(|name| name.rsplit_once('.').map(|(_, e)| e))
        .filter(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "webp" | "gif"
            )
        })
        .unwrap_or("jpg");
    let candidate = if segs.is_empty() {
        format!("{:04}.{ext}", local_idx + 1)
    } else {
        segs.join("/")
    };
    if used.insert(candidate.clone()) {
        candidate
    } else {
        let mut fallback = format!("{:04}.{ext}", local_idx + 1);
        let mut suffix = 1usize;
        while !used.insert(fallback.clone()) {
            fallback = format!("{:04}_{suffix}.{ext}", local_idx + 1);
            suffix += 1;
        }
        fallback
    }
}

fn read_folder_comic_info(root: &Path) -> Option<String> {
    let mut queue = vec![root.to_path_buf()];
    while let Some(dir) = queue.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            let name_str = entry.file_name();
            let Some(name) = name_str.to_str() else {
                continue;
            };
            if name.starts_with('.') || name == "__MACOSX" {
                continue;
            }
            if ft.is_file() && name.eq_ignore_ascii_case("ComicInfo.xml") {
                if fs::metadata(&path).is_ok_and(|m| m.len() <= MAX_COMIC_INFO_BYTES)
                    && let Ok(bytes) = fs::read(&path)
                {
                    return Some(String::from_utf8_lossy(&bytes).into_owned());
                }
            } else if ft.is_dir() {
                subdirs.push(path);
            }
        }
        queue.extend(subdirs);
    }
    None
}

fn replace_or_insert_xml_tag(xml: &str, tag: &str, value: &str) -> String {
    let prefix = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut search_from = 0usize;
    while let Some(rel) = xml[search_from..].find(&prefix) {
        let start = search_from + rel;
        let after_name = start + prefix.len();
        let next_byte = xml.as_bytes().get(after_name).copied();
        if matches!(next_byte, Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n'))
            && let Some(gt_rel) = xml[after_name..].find('>')
        {
            let open_end = after_name + gt_rel + 1;
            if xml[after_name..open_end - 1].trim_end().ends_with('/') {
                let mut out = String::with_capacity(xml.len() + value.len() + tag.len() + 6);
                out.push_str(&xml[..start]);
                out.push_str(&format!("<{tag}>{value}</{tag}>"));
                out.push_str(&xml[open_end..]);
                return out;
            }
            if let Some(close_rel) = xml[open_end..].find(&close) {
                let end = open_end + close_rel + close.len();
                let mut out = String::with_capacity(xml.len() + value.len());
                out.push_str(&xml[..start]);
                out.push_str(&format!("<{tag}>{value}</{tag}>"));
                out.push_str(&xml[end..]);
                return out;
            }
        }
        search_from = after_name;
    }

    if let Some(close_root) = xml.rfind("</ComicInfo>") {
        let mut out = String::with_capacity(xml.len() + tag.len() * 2 + value.len() + 12);
        out.push_str(&xml[..close_root]);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!("  <{tag}>{value}</{tag}>\n"));
        out.push_str(&xml[close_root..]);
        return out;
    }

    if let Some(root_start) = xml.find("<ComicInfo")
        && let Some(gt_rel) = xml[root_start..].find('>')
        && xml[root_start..root_start + gt_rel]
            .trim_end()
            .ends_with('/')
    {
        let open_end = root_start + gt_rel;
        let slash_pos = xml[root_start..open_end]
            .rfind('/')
            .map(|r| root_start + r)
            .unwrap_or(open_end);
        let mut out = String::with_capacity(xml.len() + tag.len() * 2 + value.len() + 32);
        out.push_str(&xml[..slash_pos]);
        out.push_str(&format!(">\n  <{tag}>{value}</{tag}>\n</ComicInfo>"));
        out.push_str(&xml[open_end + 1..]);
        return out;
    }

    xml.to_owned()
}

fn remap_comic_info_pages(xml: &str, src_start: usize, page_count: usize) -> String {
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return xml.to_owned();
    };
    let Some(pages_node) = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("Pages"))
    else {
        return xml.to_owned();
    };
    let src_end = src_start.saturating_add(page_count);
    let mut remapped_pages = String::new();
    for child in pages_node
        .children()
        .filter(|c| c.is_element() && c.tag_name().name().eq_ignore_ascii_case("Page"))
    {
        let Some(img_idx) = child
            .attribute("Image")
            .and_then(|v| v.trim().parse::<usize>().ok())
        else {
            continue;
        };
        if img_idx < src_start || img_idx >= src_end {
            continue;
        }
        let new_idx = img_idx - src_start;
        remapped_pages.push_str("    <Page Image=\"");
        remapped_pages.push_str(&new_idx.to_string());
        remapped_pages.push('"');
        for attr in child.attributes() {
            if attr.name() == "Image" {
                continue;
            }
            remapped_pages.push(' ');
            remapped_pages.push_str(attr.name());
            remapped_pages.push_str("=\"");
            for ch in attr.value().chars() {
                match ch {
                    '&' => remapped_pages.push_str("&amp;"),
                    '<' => remapped_pages.push_str("&lt;"),
                    '>' => remapped_pages.push_str("&gt;"),
                    '"' => remapped_pages.push_str("&quot;"),
                    _ => remapped_pages.push(ch),
                }
            }
            remapped_pages.push('"');
        }
        remapped_pages.push_str(" />\n");
    }
    let range = pages_node.range();
    let mut out = String::with_capacity(xml.len());
    out.push_str(&xml[..range.start]);
    if !remapped_pages.is_empty() {
        out.push_str("<Pages>\n");
        out.push_str(&remapped_pages);
        out.push_str("  </Pages>");
    }
    out.push_str(&xml[range.end..]);
    out
}

fn update_comic_info_xml(
    raw_xml: &str,
    part_idx: usize,
    total_parts: usize,
    src_start: usize,
    page_count: usize,
) -> String {
    let idx_str = part_idx.to_string();
    let count_str = total_parts.to_string();
    let pages_str = page_count.to_string();
    let remapped = remap_comic_info_pages(raw_xml, src_start, page_count);
    let with_number = replace_or_insert_xml_tag(&remapped, "Number", &idx_str);
    let with_count = replace_or_insert_xml_tag(&with_number, "Count", &count_str);
    replace_or_insert_xml_tag(&with_count, "PageCount", &pages_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::images::{
        CANCELLED_ERROR_MARKER, cbz_image_entries, encode_opaque_jpeg_rgb, read_cbz_entry,
    };
    use image::{Rgb, RgbImage};
    use std::io::Cursor;
    use std::sync::atomic::Ordering;

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kt-splitter-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_jpeg(r: u8, g: u8, b: u8) -> Vec<u8> {
        encode_opaque_jpeg_rgb(&RgbImage::from_pixel(64, 96, Rgb([r, g, b])), 85).unwrap()
    }

    fn read_cbz_comic_info(cbz: &Path) -> Option<String> {
        let bytes = read_cbz_entry(cbz, "ComicInfo.xml").ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn make_tar_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for &(name, data) in entries {
            let mut hdr = [0u8; 512];
            let nb = name.as_bytes();
            hdr[..nb.len()].copy_from_slice(nb);
            hdr[100..108].copy_from_slice(b"0000644\0");
            hdr[108..116].copy_from_slice(b"0000000\0");
            hdr[116..124].copy_from_slice(b"0000000\0");
            let size_oct = format!("{:011o}\0", data.len());
            hdr[124..136].copy_from_slice(size_oct.as_bytes());
            hdr[136..148].copy_from_slice(b"00000000000\0");
            hdr[148..156].copy_from_slice(b"        ");
            hdr[156] = b'0';
            hdr[257..263].copy_from_slice(b"ustar\0");
            hdr[263..265].copy_from_slice(b"00");
            let sum: u32 = hdr.iter().map(|&b| b as u32).sum();
            let cksum = format!("{sum:06o}\0 ");
            hdr[148..156].copy_from_slice(cksum.as_bytes());
            out.extend_from_slice(&hdr);
            out.extend_from_slice(data);
            let pad = data.len().next_multiple_of(512) - data.len();
            out.extend(std::iter::repeat_n(0u8, pad));
        }
        out.extend(std::iter::repeat_n(0u8, 1024));
        out
    }

    #[test]
    fn splits_folder_by_max_pages_and_parts_with_trim_and_comic_info() {
        let root = make_temp_dir("folder");
        let src = root.join("src");
        let dest_pages = root.join("out-pages");
        let dest_parts = root.join("out-parts");
        fs::create_dir_all(&src).unwrap();

        for i in 1..=7u8 {
            fs::write(
                src.join(format!("{i:03}.jpg")),
                sample_jpeg(i * 30, 100, 200),
            )
            .unwrap();
        }
        fs::write(
            src.join("ComicInfo.xml"),
            "<ComicInfo><Title>Epic</Title><Number>99</Number><Manga>Yes</Manga></ComicInfo>",
        )
        .unwrap();

        // Trim 1 leading & 1 trailing -> 5 pages kept -> MaxPages(2) => [2, 2, 1]
        let mut progress_log = Vec::new();
        let res = split_comic_into_cbz_volumes(
            &src,
            &dest_pages,
            "Epic: Vol/1",
            SplitMode::MaxPages(2),
            1,
            1,
            None,
            |done, total| progress_log.push((done, total)),
        )
        .unwrap();
        assert_eq!(res.part_page_counts, vec![2, 2, 1]);
        assert_eq!(res.output_paths.len(), 3);
        assert_eq!(progress_log.last().copied(), Some((5, 5)));
        assert_eq!(
            res.output_paths[0].file_name().unwrap().to_str().unwrap(),
            "Epic Vol 1 - Part 01.cbz"
        );
        assert_eq!(
            res.output_paths[2].file_name().unwrap().to_str().unwrap(),
            "Epic Vol 1 - Part 03.cbz"
        );

        assert_eq!(
            cbz_image_entries(&res.output_paths[0]).unwrap(),
            vec!["002.jpg", "003.jpg"]
        );
        assert_eq!(
            cbz_image_entries(&res.output_paths[1]).unwrap(),
            vec!["004.jpg", "005.jpg"]
        );
        assert_eq!(
            cbz_image_entries(&res.output_paths[2]).unwrap(),
            vec!["006.jpg"]
        );

        for (idx, path) in res.output_paths.iter().enumerate() {
            let xml = read_cbz_comic_info(path).unwrap();
            assert!(xml.contains("<Title>Epic</Title>"), "{xml}");
            assert!(xml.contains("<Manga>Yes</Manga>"), "{xml}");
            assert!(
                xml.contains(&format!("<Number>{}</Number>", idx + 1)),
                "{xml}"
            );
            assert!(xml.contains("<Count>3</Count>"), "{xml}");
        }

        // Split same trimmed range into 2 balanced parts -> [3, 2]
        let res_parts = split_comic_into_cbz_volumes(
            &src,
            &dest_parts,
            "Epic",
            SplitMode::Parts(2),
            1,
            1,
            None,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(res_parts.part_page_counts, vec![3, 2]);
        let xml2 = read_cbz_comic_info(&res_parts.output_paths[1]).unwrap();
        assert!(xml2.contains("<Number>2</Number>") && xml2.contains("<Count>2</Count>"));

        // Excluding all pages returns a clear error
        let err = split_comic_into_cbz_volumes(
            &src,
            &dest_parts,
            "Epic",
            SplitMode::Parts(2),
            4,
            3,
            None,
            |_, _| {},
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Trim settings exclude all pages"), "{err}");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn splits_cbz_by_max_size_mb_with_inserted_comic_info_counts() {
        let root = make_temp_dir("maxsize");
        let src_cbz = root.join("big.cbz");
        let dest = root.join("parts");

        // 5 stored pages of ~450 KiB each -> 2 pages fit inside 1 MiB, 3 pages exceed 1 MiB
        let payload = vec![0xABu8; 450 * 1024];
        {
            let f = File::create(&src_cbz).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            z.start_file("ComicInfo.xml", stored).unwrap();
            z.write_all(b"<ComicInfo><Series>Big Series</Series></ComicInfo>")
                .unwrap();
            for i in 1..=5 {
                z.start_file(format!("{i:03}.jpg"), stored).unwrap();
                z.write_all(&payload).unwrap();
            }
            z.finish().unwrap();
        }

        let res = split_comic_into_cbz_volumes(
            &src_cbz,
            &dest,
            "Big Series",
            SplitMode::MaxSizeMb(1),
            0,
            0,
            None,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(res.part_page_counts, vec![2, 2, 1]);
        for (idx, p) in res.output_paths.iter().enumerate() {
            let len = fs::metadata(p).unwrap().len();
            assert!(len <= 1024 * 1024, "part {} exceeded 1 MiB: {len}", idx + 1);
            let xml = read_cbz_comic_info(p).unwrap();
            assert!(xml.contains(&format!("<Number>{}</Number>", idx + 1)));
            assert!(xml.contains("<Count>3</Count>"));
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn splits_cbt_cbr_and_cb7_archives() {
        let root = make_temp_dir("archives");
        let p1 = sample_jpeg(200, 40, 40);
        let p2 = sample_jpeg(40, 200, 40);
        let p3 = sample_jpeg(40, 40, 200);
        let p4 = sample_jpeg(200, 200, 40);
        let xml = b"<ComicInfo><Title>Archive Test</Title></ComicInfo>";

        // 1. CBT (TAR)
        let cbt = root.join("vol.cbt");
        fs::write(
            &cbt,
            make_tar_bytes(&[
                ("ComicInfo.xml", xml),
                ("001.jpg", &p1),
                ("002.jpg", &p2),
                ("003.jpg", &p3),
                ("004.jpg", &p4),
            ]),
        )
        .unwrap();
        let cbt_res = split_comic_into_cbz_volumes(
            &cbt,
            &root.join("out-cbt"),
            "TarVol",
            SplitMode::Parts(2),
            0,
            0,
            None,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(cbt_res.part_page_counts, vec![2, 2]);
        assert!(
            read_cbz_comic_info(&cbt_res.output_paths[0])
                .unwrap()
                .contains("<Number>1</Number>")
        );
        // Also exercise MaxSizeMb header-only size scanning on CBT
        let cbt_sz = split_comic_into_cbz_volumes(
            &cbt,
            &root.join("out-cbt-sz"),
            "TarVolSz",
            SplitMode::MaxSizeMb(1),
            0,
            0,
            None,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(cbt_sz.part_page_counts, vec![4]);

        // 2. CBR (RAR5)
        let cbr = root.join("vol.cbr");
        {
            let mut b = rars::Builder::new(rars::ArchiveVersion::Rar50).solid(true);
            b.add_bytes(b"ComicInfo.xml".to_vec(), xml.to_vec(), None, None)
                .unwrap();
            b.add_bytes(b"001.jpg".to_vec(), p1.clone(), None, None)
                .unwrap();
            b.add_bytes(b"002.jpg".to_vec(), p2.clone(), None, None)
                .unwrap();
            b.add_bytes(b"003.jpg".to_vec(), p3.clone(), None, None)
                .unwrap();
            b.add_bytes(b"004.jpg".to_vec(), p4.clone(), None, None)
                .unwrap();
            b.write_to_path(&cbr, None).unwrap();
        }
        let cbr_res = split_comic_into_cbz_volumes(
            &cbr,
            &root.join("out-cbr"),
            "RarVol",
            SplitMode::Parts(2),
            0,
            0,
            None,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(cbr_res.part_page_counts, vec![2, 2]);
        assert!(
            read_cbz_comic_info(&cbr_res.output_paths[1])
                .unwrap()
                .contains("<Number>2</Number>")
        );

        // 3. CB7 (7z)
        let cb7 = root.join("vol.cb7");
        {
            let mut sz = sevenz_rust2::ArchiveWriter::create(&cb7).unwrap();
            sz.push_archive_entry(
                sevenz_rust2::ArchiveEntry::new_file("ComicInfo.xml"),
                Some(Cursor::new(&xml[..])),
            )
            .unwrap();
            for (name, bytes) in [
                ("001.jpg", &p1),
                ("002.jpg", &p2),
                ("003.jpg", &p3),
                ("004.jpg", &p4),
            ] {
                sz.push_archive_entry(
                    sevenz_rust2::ArchiveEntry::new_file(name),
                    Some(Cursor::new(bytes.as_slice())),
                )
                .unwrap();
            }
            sz.finish().unwrap();
        }
        let cb7_res = split_comic_into_cbz_volumes(
            &cb7,
            &root.join("out-cb7"),
            "SevenZVol",
            SplitMode::Parts(2),
            0,
            0,
            None,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(cb7_res.part_page_counts, vec![2, 2]);
        assert!(
            read_cbz_comic_info(&cb7_res.output_paths[0])
                .unwrap()
                .contains("<Count>2</Count>")
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn cancellation_deletes_partial_cbz_outputs() {
        let root = make_temp_dir("cancel");
        let src = root.join("src");
        let dest = root.join("out");
        fs::create_dir_all(&src).unwrap();
        for i in 1..=6u8 {
            fs::write(
                src.join(format!("{i:03}.jpg")),
                sample_jpeg(i * 35, 80, 120),
            )
            .unwrap();
        }

        let cancel = AtomicBool::new(false);
        let err = split_comic_into_cbz_volumes(
            &src,
            &dest,
            "CancelledBook",
            SplitMode::MaxPages(2),
            0,
            0,
            Some(&cancel),
            |done, _| {
                // Cancel mid-way through Part 02 (after Part 01 was already written!)
                if done >= 3 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains(CANCELLED_ERROR_MARKER), "{err}");

        // Every created or partial .cbz must be cleaned up
        let remaining: Vec<_> = fs::read_dir(&dest)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        assert!(
            remaining.is_empty(),
            "expected partial CBZs to be deleted, found: {remaining:?}"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn avoids_overwriting_source_cbz_and_remaps_comic_info_pages() {
        let root = make_temp_dir("collision-remap");
        // Name the source file identically to what Part 01 would otherwise pick!
        let src_cbz = root.join("Manga - Part 01.cbz");
        {
            let file = fs::File::create(&src_cbz).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for i in 1..=6u8 {
                zw.start_file(format!("{i:03}.jpg"), opts).unwrap();
                zw.write_all(&sample_jpeg(i * 35, 60, 110)).unwrap();
            }
            let ci = r#"<ComicInfo>
  <Series>Manga</Series>
  <PageCount>6</PageCount>
  <Pages>
    <Page Image="0" Type="FrontCover" />
    <Page Image="3" DoublePage="true" />
    <Page Image="5" Type="BackCover" />
  </Pages>
</ComicInfo>"#;
            zw.start_file("ComicInfo.xml", opts).unwrap();
            zw.write_all(ci.as_bytes()).unwrap();
            zw.finish().unwrap();
        }
        let original_bytes = fs::read(&src_cbz).unwrap();

        let res = split_comic_into_cbz_volumes(
            &src_cbz,
            &root,
            "Manga",
            SplitMode::MaxPages(3),
            0,
            0,
            None,
            |_, _| {},
        )
        .unwrap();

        assert_eq!(res.output_paths.len(), 2);
        // Source file must remain untouched and distinct from all outputs
        assert!(res.output_paths.iter().all(|p| p != &src_cbz));
        assert_eq!(fs::read(&src_cbz).unwrap(), original_bytes);

        let ci1 = read_cbz_comic_info(&res.output_paths[0]).unwrap();
        assert!(ci1.contains("<PageCount>3</PageCount>"), "{ci1}");
        assert!(ci1.contains(r#"Image="0" Type="FrontCover""#), "{ci1}");
        assert!(!ci1.contains(r#"Image="3""#), "{ci1}");

        let ci2 = read_cbz_comic_info(&res.output_paths[1]).unwrap();
        assert!(ci2.contains("<PageCount>3</PageCount>"), "{ci2}");
        // Page 3 in source becomes Image="0" in Part 2; Page 5 becomes Image="2"
        assert!(ci2.contains(r#"Image="0" DoublePage="true""#), "{ci2}");
        assert!(ci2.contains(r#"Image="2" Type="BackCover""#), "{ci2}");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn splits_mixed_stored_and_deflated_cbz_and_parallel_pdf_preserving_exact_order() {
        let root = make_temp_dir("mixed-cbz-pdf");

        // 1. Mixed Stored + Deflated CBZ exercises both raw_copy_file_rename and 256 KiB streaming
        let cbz = root.join("mixed.cbz");
        let pages: Vec<Vec<u8>> = (0..6u8)
            .map(|i| sample_jpeg(30 + i * 35, 220 - i * 25, 90 + i * 20))
            .collect();
        {
            let mut z = zip::ZipWriter::new(File::create(&cbz).unwrap());
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let deflated = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (i, bytes) in pages.iter().enumerate() {
                let opts = if i % 2 == 0 { stored } else { deflated };
                z.start_file(format!("{:03}.jpg", i + 1), opts).unwrap();
                z.write_all(bytes).unwrap();
            }
            z.finish().unwrap();
        }
        let cbz_res = split_comic_into_cbz_volumes(
            &cbz,
            &root.join("out-cbz"),
            "Mixed",
            SplitMode::Parts(2),
            0,
            0,
            None,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(cbz_res.part_page_counts, vec![3, 3]);
        assert_eq!(
            read_cbz_entry(&cbz_res.output_paths[0], "001.jpg").unwrap(),
            pages[0]
        );
        assert_eq!(
            read_cbz_entry(&cbz_res.output_paths[0], "002.jpg").unwrap(),
            pages[1]
        );
        assert_eq!(
            read_cbz_entry(&cbz_res.output_paths[1], "006.jpg").unwrap(),
            pages[5]
        );

        // 2. 10-page comic PDF split with MaxSizeMb (sampling + caching + parallel >= 4-page part)
        let pdf_path = root.join("ten-pages.pdf");
        let make_stream_obj = |extra_dict: &str, data: &[u8]| -> Vec<u8> {
            let mut v = format!("<< {extra_dict} /Length {} >>\nstream\n", data.len()).into_bytes();
            v.extend_from_slice(data);
            v.extend_from_slice(b"\nendstream");
            v
        };
        let mut objs: Vec<(u32, Vec<u8>)> = vec![
            (1, b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()),
            (
                2,
                b"<< /Type /Pages /Kids [10 0 R 11 0 R 12 0 R 13 0 R 14 0 R 15 0 R 16 0 R 17 0 R 18 0 R 19 0 R] /Count 10 /MediaBox [0 0 64 96] >>"
                    .to_vec(),
            ),
        ];
        let mut expected_jpegs = Vec::new();
        for i in 0..10u8 {
            let jpg = sample_jpeg(20 + i * 22, 40 + i * 18, 200 - i * 15);
            expected_jpegs.push(jpg.clone());
            let page_obj = 10 + i as u32;
            let content_obj = 30 + i as u32;
            let img_obj = 50 + i as u32;
            objs.push((
                page_obj,
                format!(
                    "<< /Type /Page /Parent 2 0 R /Contents {content_obj} 0 R /Resources << /XObject << /Im0 {img_obj} 0 R >> >> >>"
                )
                .into_bytes(),
            ));
            objs.push((
                content_obj,
                make_stream_obj("", b"q 64 0 0 96 0 0 cm /Im0 Do Q"),
            ));
            objs.push((
                img_obj,
                make_stream_obj(
                    "/Type /XObject /Subtype /Image /Width 64 /Height 96 /BitsPerComponent 8 /ColorSpace /DeviceRGB /Filter /DCTDecode",
                    &jpg,
                ),
            ));
        }
        let max_id = objs.iter().map(|(id, _)| *id).max().unwrap() as usize;
        let mut offsets = vec![0usize; max_id + 1];
        let mut pdf_bytes = b"%PDF-1.4\n".to_vec();
        for (id, body) in &objs {
            offsets[*id as usize] = pdf_bytes.len();
            pdf_bytes.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
            pdf_bytes.extend_from_slice(body);
            pdf_bytes.extend_from_slice(b"\nendobj\n");
        }
        let xref_off = pdf_bytes.len();
        pdf_bytes
            .extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", max_id + 1).as_bytes());
        for &off in &offsets[1..] {
            if off == 0 {
                pdf_bytes.extend_from_slice(b"0000000000 65535 f \n");
            } else {
                pdf_bytes.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
            }
        }
        pdf_bytes.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
                max_id + 1
            )
            .as_bytes(),
        );
        fs::write(&pdf_path, &pdf_bytes).unwrap();

        let mut progress_steps = Vec::new();
        let pdf_res = split_comic_into_cbz_volumes(
            &pdf_path,
            &root.join("out-pdf"),
            "ParallelPdf",
            SplitMode::MaxSizeMb(5),
            1,
            1,
            None,
            |done, total| progress_steps.push((done, total)),
        )
        .unwrap();
        assert_eq!(pdf_res.part_page_counts, vec![8]);
        assert_eq!(progress_steps.len(), 8);
        assert_eq!(progress_steps.last().copied(), Some((8, 8)));

        let out_entries = cbz_image_entries(&pdf_res.output_paths[0]).unwrap();
        assert_eq!(out_entries.len(), 8);
        // Trimmed page 0 and page 9 -> pages 1..=8 (0002.jpg .. 0009.jpg) in exact order
        for (i, entry_name) in out_entries.iter().enumerate() {
            assert_eq!(
                read_cbz_entry(&pdf_res.output_paths[0], entry_name).unwrap(),
                expected_jpegs[i + 1],
                "mismatch at output page {i} ({entry_name})"
            );
        }

        let _ = fs::remove_dir_all(root);
    }
}
