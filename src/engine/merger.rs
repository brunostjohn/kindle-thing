use crate::engine::{
    archives::{
        CbtArchiveIndex, ComicArchiveKind, detect_comic_archive_kind,
        extract_cbr_or_cb7_to_dir_with_progress, natural_cmp_path, safe_relative_archive_path,
    },
    doc_formats::{detect_doc_format, parse_doc_file, xml_escape},
    images::{encode_opaque_jpeg_rgb, image_paths, is_comic_source, is_pdf_path},
    pdf_comic::{PdfComicDocument, PdfPageOutput, PdfWorkerSession},
};
use anyhow::{Context, Result, bail};
use rustc_hash::FxHashMap;
use std::{
    borrow::Cow,
    collections::HashMap,
    fs::{self, File},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write as _},
    path::{Path, PathBuf},
    sync::{Condvar, Mutex, PoisonError, mpsc},
};
use uuid::Uuid;

const COPY_BUF_BYTES: usize = 256 * 1024;
const MAX_CBT_ENTRY_BYTES: u64 = 128 * 1024 * 1024;
const PDF_MERGE_TARGET_MAX_EDGE: u32 = 2400;

struct TempDirGuard(Option<PathBuf>);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_dir_all(p);
        }
    }
}

struct TempFileGuard(Option<PathBuf>);
impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_file(p);
        }
    }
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

fn copy_with_buf<R: Read, W: io::Write>(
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
    page_idx: usize,
    session: &mut PdfWorkerSession<'a>,
) -> Result<Vec<u8>> {
    match doc.extract_page_output(page_idx, PDF_MERGE_TARGET_MAX_EDGE, session)? {
        PdfPageOutput::RawJpeg(bytes) => Ok(bytes),
        PdfPageOutput::Rgb(rgb) => encode_opaque_jpeg_rgb(&rgb, 95),
    }
}

fn write_pdf_chapter_into_cbz<F>(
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

    let mut page_throttler = crate::engine::progress::ProgressThrottler::default_cadence();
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

/// Merge multiple comic folders and/or comic archives (`.cbz`, `.cbr`, `.cb7`, `.cbt`)
/// into a single multi-chapter `.cbz` volume with per-chapter subdirectories (so our
/// auto-chapter TOC builds clickable KFX chapters) plus rich `ComicInfo.xml` metadata.
#[allow(clippy::too_many_arguments)]
pub fn merge_comic_chapters_to_cbz<F>(
    inputs: &[PathBuf],
    output_cbz: &Path,
    title: &str,
    author: &str,
    series: Option<&str>,
    volume: Option<&str>,
    direction: &str,
    mut progress: F,
) -> Result<usize>
where
    F: FnMut(&str, f32),
{
    if inputs.is_empty() {
        bail!("Select at least one comic folder or archive to merge.");
    }
    for src in inputs {
        if !is_comic_source(src) && !is_pdf_path(src) {
            bail!(
                "'{}' is not a comic folder, archive, or PDF.",
                src.display()
            );
        }
    }
    if let Some(parent) = output_cbz.parent() {
        fs::create_dir_all(parent)?;
    }

    let file_name = output_cbz
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("merged.cbz");
    let pending_path = output_cbz.with_file_name(format!(
        ".{file_name}.{}.pending.cbz",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    let mut pending_guard = TempFileGuard::new(pending_path.clone());

    let total_pages = {
        let file = File::create(&pending_path)
            .with_context(|| format!("Couldn't create merged CBZ {}", output_cbz.display()))?;
        let mut zip = zip::ZipWriter::new(BufWriter::with_capacity(256 * 1024, file));
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let deflated = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);

        // Emit ComicInfo.xml with title, writer, series/volume, and manga direction
        let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ComicInfo>\n");
        if !title.trim().is_empty() {
            xml.push_str(&format!("  <Title>{}</Title>\n", xml_escape(title.trim())));
        }
        if let Some(s) = series.map(str::trim).filter(|s| !s.is_empty()) {
            xml.push_str(&format!("  <Series>{}</Series>\n", xml_escape(s)));
        }
        if let Some(v) = volume.map(str::trim).filter(|s| !s.is_empty()) {
            xml.push_str(&format!("  <Number>{}</Number>\n", xml_escape(v)));
        }
        if !author.trim().is_empty() {
            xml.push_str(&format!(
                "  <Writer>{}</Writer>\n",
                xml_escape(author.trim())
            ));
        }
        let manga_tag = if direction.eq_ignore_ascii_case("rtl") {
            "YesAndRightToLeft"
        } else {
            "No"
        };
        xml.push_str(&format!("  <Manga>{manga_tag}</Manga>\n</ComicInfo>\n"));
        zip.start_file("ComicInfo.xml", deflated)?;
        zip.write_all(xml.as_bytes())?;

        let total_inputs = inputs.len();
        let mut total_pages = 0usize;
        let mut copy_buf = vec![0u8; COPY_BUF_BYTES];

        for (ch_idx, src) in inputs.iter().enumerate() {
            let ch_label = sanitize_chapter_folder(
                src.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Chapter"),
            );
            let ch_dir = format!("{:03} - {ch_label}", ch_idx + 1);
            let ch_num = ch_idx + 1;
            let ch_base = 0.96 * (ch_idx as f32 / total_inputs.max(1) as f32);
            let ch_span = 0.96 / total_inputs.max(1) as f32;
            progress(
                &format!("Merging chapter {ch_num} of {total_inputs}…"),
                ch_base,
            );

            if is_pdf_path(src) {
                let doc = PdfComicDocument::open_lazy(src)?;
                total_pages +=
                    write_pdf_chapter_into_cbz(&doc, &ch_dir, &mut zip, stored, |done, tot| {
                        progress(
                            &format!(
                                "Merging chapter {ch_num} of {total_inputs} · page {done} of {tot}"
                            ),
                            ch_base + ch_span * (done as f32 / tot.max(1) as f32),
                        );
                    })?;
                continue;
            }

            let kind = detect_comic_archive_kind(src);
            match kind {
                Some(ComicArchiveKind::Cbz) => {
                    let mut src_zip = zip::ZipArchive::new(
                        File::open(src)
                            .with_context(|| format!("Couldn't open CBZ {}", src.display()))?,
                    )
                    .with_context(|| format!("Couldn't read CBZ {}", src.display()))?;
                    let mut entries: Vec<(String, usize)> = Vec::new();
                    for i in 0..src_zip.len() {
                        let Some(Ok(raw_name)) = src_zip.name_for_index(i) else {
                            continue;
                        };
                        if raw_name.ends_with('/') || raw_name.ends_with('\\') {
                            continue;
                        }
                        if safe_relative_archive_path(&raw_name).is_none() {
                            continue;
                        }
                        if !has_supported_image_ext(&raw_name) {
                            continue;
                        }
                        entries.push((raw_name.into_owned(), i));
                    }
                    if entries.is_empty() {
                        bail!("This CBZ archive has no JPG, PNG, or WebP pages.");
                    }
                    entries.sort_by(|a, b| natural_cmp_path(&a.0, &b.0));

                    let n_pages = entries.len();
                    let mut page_throttler =
                        crate::engine::progress::ProgressThrottler::default_cadence();
                    for (p_idx, (name, zip_idx)) in entries.iter().enumerate() {
                        let ext = page_ext(name);
                        let dst_name = format!("{ch_dir}/{:04}.{ext}", p_idx + 1);
                        let can_raw_copy = src_zip.by_index_data(*zip_idx).is_ok_and(|meta| {
                            meta.compression() == zip::CompressionMethod::Stored
                                && !meta.encrypted()
                        });
                        if can_raw_copy {
                            let raw_entry = src_zip.by_index_raw(*zip_idx)?;
                            zip.raw_copy_file_rename(raw_entry, &dst_name)?;
                        } else {
                            let mut entry = src_zip.by_index(*zip_idx)?;
                            zip.start_file(&dst_name, stored)?;
                            copy_with_buf(&mut entry, &mut zip, &mut copy_buf)?;
                        }
                        total_pages += 1;
                        let done = p_idx + 1;
                        if page_throttler.should_emit(done, n_pages) {
                            progress(
                                &format!(
                                    "Merging chapter {ch_num} of {total_inputs} · page {done} of {n_pages}"
                                ),
                                ch_base + ch_span * (done as f32 / n_pages as f32),
                            );
                        }
                    }
                }
                Some(ComicArchiveKind::Cbt) => {
                    let index = CbtArchiveIndex::open(src)?;
                    let entries = index.image_entries()?;
                    let mut src_file = File::open(src)?;
                    let n_pages = entries.len().max(1);
                    let mut page_throttler =
                        crate::engine::progress::ProgressThrottler::default_cadence();
                    for (p_idx, name) in entries.iter().enumerate() {
                        let Some((offset, size)) = index.entry_span(name) else {
                            bail!("Entry {name} not found in CBT archive.");
                        };
                        if size > MAX_CBT_ENTRY_BYTES {
                            bail!("CBT entry {name} is unexpectedly large.");
                        }
                        src_file.seek(SeekFrom::Start(offset))?;
                        let mut limited = io::Read::by_ref(&mut src_file).take(size);
                        let ext = page_ext(name);
                        zip.start_file(format!("{ch_dir}/{:04}.{ext}", p_idx + 1), stored)?;
                        let copied = copy_with_buf(&mut limited, &mut zip, &mut copy_buf)?;
                        if copied != size {
                            bail!("Unexpected EOF while reading {name} from CBT archive.");
                        }
                        total_pages += 1;
                        let done = p_idx + 1;
                        if page_throttler.should_emit(done, n_pages) {
                            progress(
                                &format!(
                                    "Merging chapter {ch_num} of {total_inputs} · page {done} of {n_pages}"
                                ),
                                ch_base + ch_span * (done as f32 / n_pages as f32),
                            );
                        }
                    }
                }
                Some(ComicArchiveKind::Cbr | ComicArchiveKind::Cb7) => {
                    let tmp = std::env::temp_dir().join(format!("kt-merge-{}", Uuid::new_v4()));
                    let _guard = TempDirGuard(Some(tmp.clone()));
                    let mut unpack_throttler =
                        crate::engine::progress::ProgressThrottler::default_cadence();
                    extract_cbr_or_cb7_to_dir_with_progress(src, &tmp, |done, tot| {
                        if unpack_throttler.should_emit(done, tot.max(1)) {
                            progress(
                                &format!(
                                    "Unpacking chapter {ch_num} of {total_inputs} · file {done} of {}",
                                    tot.max(done)
                                ),
                                ch_base + ch_span * 0.5 * (done as f32 / tot.max(1) as f32),
                            );
                        }
                    })?;
                    let paths = image_paths(&tmp)?;
                    let n_pages = paths.len().max(1);
                    let mut page_throttler =
                        crate::engine::progress::ProgressThrottler::default_cadence();
                    for (p_idx, p) in paths.iter().enumerate() {
                        let ext = p
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(str::to_ascii_lowercase)
                            .unwrap_or_else(|| "jpg".into());
                        zip.start_file(format!("{ch_dir}/{:04}.{ext}", p_idx + 1), stored)?;
                        let mut src_file = File::open(p)?;
                        copy_with_buf(&mut src_file, &mut zip, &mut copy_buf)?;
                        total_pages += 1;
                        let done = p_idx + 1;
                        if page_throttler.should_emit(done, n_pages) {
                            progress(
                                &format!(
                                    "Merging chapter {ch_num} of {total_inputs} · page {done} of {n_pages}"
                                ),
                                ch_base + ch_span * (0.5 + 0.5 * (done as f32 / n_pages as f32)),
                            );
                        }
                    }
                }
                None => {
                    let paths = image_paths(src)?;
                    let n_pages = paths.len().max(1);
                    let mut page_throttler =
                        crate::engine::progress::ProgressThrottler::default_cadence();
                    for (p_idx, p) in paths.iter().enumerate() {
                        let ext = p
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(str::to_ascii_lowercase)
                            .unwrap_or_else(|| "jpg".into());
                        zip.start_file(format!("{ch_dir}/{:04}.{ext}", p_idx + 1), stored)?;
                        let mut src_file = File::open(p)?;
                        copy_with_buf(&mut src_file, &mut zip, &mut copy_buf)?;
                        total_pages += 1;
                        let done = p_idx + 1;
                        if page_throttler.should_emit(done, n_pages) {
                            progress(
                                &format!(
                                    "Merging chapter {ch_num} of {total_inputs} · page {done} of {n_pages}"
                                ),
                                ch_base + ch_span * (done as f32 / n_pages as f32),
                            );
                        }
                    }
                }
            }
        }

        if total_pages == 0 {
            bail!("No comic pages were found across the selected chapters.");
        }
        progress("Finalizing merged CBZ archive…", 0.97);
        zip.finish()?;
        total_pages
    };

    crate::platform::replace_file(&pending_path, output_cbz)
        .with_context(|| format!("Couldn't finalize merged CBZ {}", output_cbz.display()))?;
    pending_guard.disarm();
    progress("Merged comic volume ready", 1.0);
    Ok(total_pages)
}

/// Single-pass XHTML attribute scanner rewriting `src="..."`, `href="..."`, `xlink:href="..."`,
/// and `id="..."` attribute values using O(1) `FxHashMap` exact lookups so prefix collisions
/// (such as `#fn1` vs `#fn10`) can never corrupt longer IDs or prose outside markup tags.
fn rewrite_xhtml_attributes<'a>(
    xhtml: &'a str,
    img_map: &FxHashMap<&str, &str>,
    fn_map: &FxHashMap<&str, &str>,
) -> Cow<'a, str> {
    if img_map.is_empty() && fn_map.is_empty() {
        return Cow::Borrowed(xhtml);
    }

    let bytes = xhtml.as_bytes();
    let len = bytes.len();
    let mut out = String::new();
    let mut last_copied = 0usize;
    let mut i = 0usize;

    while i < len {
        let Some(rel_lt) = bytes[i..].iter().position(|&b| b == b'<') else {
            break;
        };
        let lt = i + rel_lt;

        if bytes[lt..].starts_with(b"<!--") {
            if let Some(end_rel) = xhtml[lt + 4..].find("-->") {
                i = lt + 4 + end_rel + 3;
                continue;
            }
            break;
        }
        if bytes[lt..].starts_with(b"<![CDATA[") {
            if let Some(end_rel) = xhtml[lt + 9..].find("]]>") {
                i = lt + 9 + end_rel + 3;
                continue;
            }
            break;
        }
        if bytes
            .get(lt + 1)
            .is_some_and(|&b| matches!(b, b'/' | b'?' | b'!'))
        {
            if let Some(gt_rel) = bytes[lt + 2..].iter().position(|&b| b == b'>') {
                i = lt + 2 + gt_rel + 1;
                continue;
            }
            break;
        }

        // Start tag: advance past tag name
        let mut p = lt + 1;
        while p < len && !bytes[p].is_ascii_whitespace() && bytes[p] != b'>' && bytes[p] != b'/' {
            p += 1;
        }

        while p < len {
            while p < len && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if p >= len || bytes[p] == b'>' {
                break;
            }
            if bytes[p] == b'/' {
                p += 1;
                continue;
            }

            let attr_start = p;
            while p < len
                && !bytes[p].is_ascii_whitespace()
                && !matches!(bytes[p], b'=' | b'>' | b'/')
            {
                p += 1;
            }
            let attr_end = p;
            if attr_start == attr_end {
                p += 1;
                continue;
            }

            while p < len && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if p < len && bytes[p] == b'=' {
                p += 1;
                while p < len && bytes[p].is_ascii_whitespace() {
                    p += 1;
                }
                if p >= len {
                    break;
                }
                let (val_start, val_end) = if bytes[p] == b'"' || bytes[p] == b'\'' {
                    let quote = bytes[p];
                    p += 1;
                    let vs = p;
                    while p < len && bytes[p] != quote {
                        p += 1;
                    }
                    let ve = p;
                    if p < len {
                        p += 1;
                    }
                    (vs, ve)
                } else {
                    let vs = p;
                    while p < len && !bytes[p].is_ascii_whitespace() && bytes[p] != b'>' {
                        p += 1;
                    }
                    (vs, p)
                };

                let attr_name = &xhtml[attr_start..attr_end];
                let attr_val = &xhtml[val_start..val_end];
                let replacement: Option<(&str, &str)> = if attr_name.eq_ignore_ascii_case("src") {
                    img_map.get(attr_val).map(|&new_v| ("", new_v))
                } else if attr_name.eq_ignore_ascii_case("href")
                    || attr_name.eq_ignore_ascii_case("xlink:href")
                {
                    if let Some(frag) = attr_val.strip_prefix("notes.xhtml#") {
                        fn_map.get(frag).map(|&new_id| ("notes.xhtml#", new_id))
                    } else if let Some(frag) = attr_val.strip_prefix('#') {
                        fn_map.get(frag).map(|&new_id| ("#", new_id))
                    } else {
                        img_map.get(attr_val).map(|&new_v| ("", new_v))
                    }
                } else if attr_name.eq_ignore_ascii_case("id") {
                    fn_map.get(attr_val).map(|&new_id| ("", new_id))
                } else {
                    None
                };

                if let Some((prefix, new_val)) = replacement {
                    if out.is_empty() {
                        out.reserve(xhtml.len() + 64);
                    }
                    out.push_str(&xhtml[last_copied..val_start]);
                    out.push_str(prefix);
                    out.push_str(new_val);
                    last_copied = val_end;
                }
            }
        }

        i = if p < len && bytes[p] == b'>' {
            p + 1
        } else {
            p
        };
    }

    if last_copied == 0 {
        Cow::Borrowed(xhtml)
    } else {
        out.push_str(&xhtml[last_copied..]);
        Cow::Owned(out)
    }
}

/// Merge multiple rich document files (`.md`, `.txt`, `.html`, `.docx`, `.odt`, `.fb2`,
/// `.fb2.zip`, `.rtf`, `.tex`, `.org`, `.adoc`) into a single multi-chapter EPUB 3 anthology
/// preserving per-document images, footnotes (with collision-free IDs), styles, and TOC!
#[allow(clippy::too_many_arguments)]
pub fn merge_documents_to_epub<F>(
    inputs: &[PathBuf],
    output_epub: &Path,
    title: &str,
    author: &str,
    mut progress: F,
) -> Result<usize>
where
    F: FnMut(&str, f32),
{
    if inputs.is_empty() {
        bail!("Select at least one document file to merge.");
    }
    for path in inputs {
        if detect_doc_format(path).is_none() {
            bail!(
                "'{}' is not a supported mergeable document format.",
                path.display()
            );
        }
    }
    if let Some(parent) = output_epub.parent() {
        fs::create_dir_all(parent)?;
    }

    let file_name = output_epub
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("merged.epub");
    let pending_path = output_epub.with_file_name(format!(
        ".{file_name}.{}.pending.epub",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    let mut pending_guard = TempFileGuard::new(pending_path.clone());

    let chapter_count = {
        let file = File::create(&pending_path)
            .with_context(|| format!("Couldn't create merged EPUB {}", output_epub.display()))?;
        let mut zip = zip::ZipWriter::new(BufWriter::with_capacity(256 * 1024, file));
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let deflated = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);

        // EPUB 3 requires `mimetype` first and uncompressed
        zip.start_file("mimetype", stored)?;
        zip.write_all(b"application/epub+zip")?;

        zip.start_file("META-INF/container.xml", deflated)?;
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
        )?;

        let mut merged_title = title.trim().to_owned();
        let mut merged_authors: Vec<String> = author
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let mut merged_language = String::new();
        let mut merged_rtl = false;
        let mut extra_css = String::new();
        let mut cover_href: Option<String> = None;

        let mut manifest = String::from(
            "    <item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>\n    <item id=\"css\" href=\"style.css\" media-type=\"text/css\"/>\n",
        );
        let mut spine = String::new();
        let mut nav_toc = String::new();
        let mut notes_body = String::new();
        let mut has_footnotes = false;
        let mut img_count = 0usize;
        let mut chapter_count = 0usize;
        let mut first_chapter_href: Option<String> = None;

        let total_inputs = inputs.len();
        for (doc_idx, path) in inputs.iter().enumerate() {
            progress(
                &format!("Merging document {} of {total_inputs}…", doc_idx + 1),
                doc_idx as f32 / total_inputs.max(1) as f32,
            );
            let fallback = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Part")
                .trim_end_matches(".fb2");
            let sub = parse_doc_file(path, fallback)?;

            if merged_title.is_empty() {
                merged_title = sub.title.clone();
            }
            if merged_authors.is_empty() && !sub.authors.is_empty() {
                merged_authors = sub.authors.clone();
            }
            if merged_language.is_empty() && !sub.language.is_empty() {
                merged_language = sub.language.clone();
            }
            if sub.rtl {
                merged_rtl = true;
            }
            if !sub.extra_css.trim().is_empty() {
                extra_css.push('\n');
                extra_css.push_str(&sub.extra_css);
            }

            // Stream this document's images directly into the EPUB ZIP and drop raw bytes immediately
            let mut img_rewrites: Vec<(String, String)> = Vec::with_capacity(sub.images.len());
            for (i_idx, img) in sub.images.into_iter().enumerate() {
                let ext = img.href.rsplit_once('.').map(|(_, e)| e).unwrap_or("jpg");
                let new_href = format!("images/d{doc_idx}_{i_idx}.{ext}");
                let is_cover =
                    cover_href.is_none() && sub.cover_href.as_deref() == Some(img.href.as_str());
                if is_cover {
                    cover_href = Some(new_href.clone());
                }
                let props = if is_cover {
                    " properties=\"cover-image\""
                } else {
                    ""
                };
                manifest.push_str(&format!(
                    "    <item id=\"img{img_count}\" href=\"{}\" media-type=\"{}\"{props}/>\n",
                    xml_escape(&new_href),
                    xml_escape(&img.mime)
                ));
                img_count += 1;

                zip.start_file(format!("OEBPS/{new_href}"), stored)?;
                zip.write_all(&img.bytes)?;
                img_rewrites.push((img.href, new_href));
            }

            let mut fn_rewrites: Vec<(String, String)> = Vec::with_capacity(sub.footnotes.len());
            for note in &sub.footnotes {
                fn_rewrites.push((note.id.clone(), format!("d{doc_idx}_{}", note.id)));
            }

            let img_map: FxHashMap<&str, &str> = img_rewrites
                .iter()
                .map(|(old, new)| (old.as_str(), new.as_str()))
                .collect();
            let fn_map: FxHashMap<&str, &str> = fn_rewrites
                .iter()
                .map(|(old, new)| (old.as_str(), new.as_str()))
                .collect();

            for (note, (_, new_id)) in sub.footnotes.into_iter().zip(fn_rewrites.iter()) {
                if !has_footnotes {
                    notes_body.push_str("<h2>Notes</h2>\n");
                    has_footnotes = true;
                }
                let body = rewrite_xhtml_attributes(&note.body_xhtml, &img_map, &fn_map);
                notes_body.push_str(&format!(
                    "<aside id=\"{}\" epub:type=\"footnote\">{body}</aside>\n",
                    xml_escape(new_id),
                ));
            }

            let ch_lang = if !sub.language.is_empty() {
                sub.language.as_str()
            } else if !merged_language.is_empty() {
                merged_language.as_str()
            } else {
                "en"
            };
            let ch_lang_escaped = xml_escape(ch_lang);
            let ch_dir_attr = if sub.rtl || merged_rtl {
                " dir=\"rtl\""
            } else {
                ""
            };

            for ch in sub.chapters {
                let body = rewrite_xhtml_attributes(&ch.body_xhtml, &img_map, &fn_map);
                let ch_href = format!("ch{chapter_count}.xhtml");
                if first_chapter_href.is_none() {
                    first_chapter_href = Some(ch_href.clone());
                }
                manifest.push_str(&format!(
                    "    <item id=\"ch{chapter_count}\" href=\"{ch_href}\" media-type=\"application/xhtml+xml\"/>\n"
                ));
                spine.push_str(&format!("    <itemref idref=\"ch{chapter_count}\"/>\n"));
                nav_toc.push_str(&format!(
                    "      <li><a href=\"{ch_href}\">{}</a></li>\n",
                    xml_escape(&ch.title)
                ));

                let xhtml = format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" lang=\"{ch_lang_escaped}\"{ch_dir_attr}>\n\
<head><title>{}</title><link rel=\"stylesheet\" type=\"text/css\" href=\"style.css\"/></head>\n\
<body>\n{body}\n</body>\n</html>",
                    xml_escape(&ch.title),
                );
                zip.start_file(format!("OEBPS/{ch_href}"), deflated)?;
                zip.write_all(xhtml.as_bytes())?;
                chapter_count += 1;
            }
            // `sub`, `img_map`, `fn_map`, `img_rewrites`, and `fn_rewrites` drop here before the next document
        }

        if chapter_count == 0 {
            bail!("No readable chapters were found across the selected documents.");
        }
        if merged_language.is_empty() {
            merged_language = "en".into();
        }

        // Shared Kindle-polished book stylesheet
        let base_css = format!(
            r#"
body {{ line-height: 1.45; }}
h1 {{ font-size: 1.5em; margin-top: 1.2em; margin-bottom: 0.6em; page-break-after: avoid; }}
h2 {{ font-size: 1.25em; margin-top: 1em; margin-bottom: 0.5em; page-break-after: avoid; }}
h3 {{ font-size: 1.1em; margin-top: 0.8em; margin-bottom: 0.4em; page-break-after: avoid; }}
p.chapter-lead::first-letter {{ float: left; font-size: 2.8em; }}
blockquote {{ margin-left: 1.5em; margin-right: 1em; font-style: italic; }}
.epigraph {{ margin-left: 2em; font-style: italic; }}
.poem {{ margin-left: 1.5em; margin-top: 0.6em; margin-bottom: 0.6em; }}
.stanza {{ margin-bottom: 0.6em; }}
pre {{ font-family: monospace; white-space: pre; padding: 6pt 8pt; border: 0.75pt solid #cccccc; border-radius: 3pt; }}
code {{ font-family: monospace; }}
table {{ border-collapse: collapse; margin-top: 0.6em; margin-bottom: 0.6em; }}
th, td {{ border: 0.5pt solid #888888; padding: 4pt 6pt; }}
th {{ font-weight: bold; }}
hr {{ margin-top: 1em; margin-bottom: 1em; }}
.scaps {{ font-variant: small-caps; }}
{extra_css}
"#
        );
        zip.start_file("OEBPS/style.css", deflated)?;
        zip.write_all(base_css.as_bytes())?;

        let dir_attr = if merged_rtl { " dir=\"rtl\"" } else { "" };
        if has_footnotes {
            manifest.push_str(
                "    <item id=\"notes\" href=\"notes.xhtml\" media-type=\"application/xhtml+xml\"/>\n",
            );
            spine.push_str("    <itemref idref=\"notes\"/>\n");
            let notes_xhtml = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" lang=\"{}\"{dir_attr}>\n\
<head><title>Notes</title><link rel=\"stylesheet\" type=\"text/css\" href=\"style.css\"/></head>\n\
<body>\n{notes_body}</body>\n</html>",
                xml_escape(&merged_language)
            );
            zip.start_file("OEBPS/notes.xhtml", deflated)?;
            zip.write_all(notes_xhtml.as_bytes())?;
        }

        let eff_title = if !title.trim().is_empty() {
            title.trim()
        } else {
            merged_title.trim()
        };
        let mut meta_xml = String::new();
        for a in &merged_authors {
            meta_xml.push_str(&format!("    <dc:creator>{}</dc:creator>\n", xml_escape(a)));
        }
        let spine_dir = if merged_rtl {
            " page-progression-direction=\"rtl\""
        } else {
            ""
        };
        let opf = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<package xmlns=\"http://www.idpf.org/2007/opf\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" version=\"3.0\">\n\
  <metadata>\n\
    <dc:title>{}</dc:title>\n\
    <dc:language>{}</dc:language>\n\
{meta_xml}  </metadata>\n\
  <manifest>\n{manifest}  </manifest>\n\
  <spine{spine_dir}>\n{spine}  </spine>\n\
</package>",
            xml_escape(eff_title),
            xml_escape(&merged_language)
        );
        zip.start_file("OEBPS/content.opf", deflated)?;
        zip.write_all(opf.as_bytes())?;

        let first_href = first_chapter_href.as_deref().unwrap_or("ch0.xhtml");
        let nav = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\">\n\
<body>\n\
  <nav epub:type=\"toc\"><ol>\n{nav_toc}  </ol></nav>\n\
  <nav epub:type=\"landmarks\"><ol>\n\
    <li><a epub:type=\"bodymatter\" href=\"{}\">Start Reading</a></li>\n\
  </ol></nav>\n\
</body>\n\
</html>",
            xml_escape(first_href)
        );
        zip.start_file("OEBPS/nav.xhtml", deflated)?;
        zip.write_all(nav.as_bytes())?;

        progress("Writing anthology manifest & finishing EPUB…", 0.95);
        zip.finish()?;
        chapter_count
    };

    crate::platform::replace_file(&pending_path, output_epub)
        .with_context(|| format!("Couldn't finalize merged EPUB {}", output_epub.display()))?;
    pending_guard.disarm();
    progress("Merged anthology ready", 1.0);
    Ok(chapter_count)
}

fn sanitize_chapter_folder(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
                c
            } else {
                ' '
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "Chapter".into()
    } else {
        trimmed.chars().take(60).collect()
    }
}

fn page_ext(name: &str) -> &str {
    name.rsplit_once('.')
        .map(|(_, e)| e)
        .filter(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "webp" | "gif"
            )
        })
        .unwrap_or("jpg")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::images::{cbz_image_entries, encode_opaque_jpeg_rgb};
    use image::{Rgb, RgbImage};

    #[test]
    fn merges_multiple_comic_folders_and_cbz_into_chaptered_cbz() {
        let dir = std::env::temp_dir().join(format!("kt-merge-comic-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let p1 = encode_opaque_jpeg_rgb(&RgbImage::from_pixel(400, 600, Rgb([230, 50, 50])), 85)
            .unwrap();
        let p2 = encode_opaque_jpeg_rgb(&RgbImage::from_pixel(400, 600, Rgb([50, 200, 50])), 85)
            .unwrap();

        // Chapter 1: folder
        let ch1_dir = dir.join("Chapter 1 - Dawn");
        fs::create_dir_all(&ch1_dir).unwrap();
        fs::write(ch1_dir.join("001.jpg"), &p1).unwrap();
        fs::write(ch1_dir.join("002.jpg"), &p2).unwrap();

        // Chapter 2: CBZ (Stored + Deflated)
        let ch2_cbz = dir.join("Chapter 2 - Dusk.cbz");
        {
            let mut z = zip::ZipWriter::new(File::create(&ch2_cbz).unwrap());
            let stored = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let deflated = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            z.start_file("001.jpg", stored).unwrap();
            z.write_all(&p2).unwrap();
            z.start_file("002.jpg", deflated).unwrap();
            z.write_all(&p1).unwrap();
            z.finish().unwrap();
        }

        let merged_cbz = dir.join("Volume 1.cbz");
        let total = merge_comic_chapters_to_cbz(
            &[ch1_dir, ch2_cbz],
            &merged_cbz,
            "Epic Manga Vol. 1",
            "Mangaka",
            Some("Epic Manga"),
            Some("1"),
            "rtl",
            |_, _| {},
        )
        .unwrap();
        assert_eq!(total, 4);

        let entries = cbz_image_entries(&merged_cbz).unwrap();
        assert_eq!(entries.len(), 4);
        assert!(entries[0].starts_with("001 - Chapter 1 - Dawn/"));
        assert!(entries[2].starts_with("002 - Chapter 2 - Dusk/"));
        // Verify no leftover `.pending.cbz` files
        let pending_files: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".pending."))
            .collect();
        assert!(pending_files.is_empty());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn single_pass_attribute_rewriter_avoids_fn1_fn10_prefix_collision() {
        let mut img_map = FxHashMap::default();
        img_map.insert("images/img1.jpg", "images/d0_0.jpg");
        img_map.insert("images/img10.jpg", "images/d0_1.jpg");

        let mut fn_map = FxHashMap::default();
        fn_map.insert("fn1", "d0_fn1");
        // Deliberately leave `fn10` unmapped in first assertion, and also test when both are mapped

        let input = r##"<p>Prose mentioning notes.xhtml#fn1 and #fn1 stays untouched.<a epub:type="noteref" href="notes.xhtml#fn1">1</a><a epub:type="noteref" href="notes.xhtml#fn10">10</a><a href="#fn1">a</a><a href="#fn10">b</a><span id="fn1">x</span><span id="fn10">y</span><img alt="1 > 0" src="images/img1.jpg"/><img src='images/img10.jpg'/></p>"##;

        let out_only_fn1 = rewrite_xhtml_attributes(input, &img_map, &fn_map);
        assert!(out_only_fn1.contains(r#"href="notes.xhtml#d0_fn1""#));
        assert!(out_only_fn1.contains(r#"href="notes.xhtml#fn10""#));
        assert!(!out_only_fn1.contains("d0_fn10"));
        assert!(out_only_fn1.contains(r##"href="#d0_fn1""##));
        assert!(out_only_fn1.contains(r##"href="#fn10""##));
        assert!(out_only_fn1.contains(r#"id="d0_fn1""#));
        assert!(out_only_fn1.contains(r#"id="fn10""#));
        assert!(out_only_fn1.contains(r#"src="images/d0_0.jpg""#));
        assert!(out_only_fn1.contains(r#"src='images/d0_1.jpg'"#));
        assert!(
            out_only_fn1.contains("Prose mentioning notes.xhtml#fn1 and #fn1 stays untouched.")
        );

        // Now map both `fn1` and `fn10` and verify neither corrupts the other
        fn_map.insert("fn10", "d0_fn10");
        let out_both = rewrite_xhtml_attributes(input, &img_map, &fn_map);
        assert!(out_both.contains(r#"href="notes.xhtml#d0_fn1""#));
        assert!(out_both.contains(r#"href="notes.xhtml#d0_fn10""#));
        assert!(out_both.contains(r##"href="#d0_fn1""##));
        assert!(out_both.contains(r##"href="#d0_fn10""##));
        assert!(out_both.contains(r#"id="d0_fn1""#));
        assert!(out_both.contains(r#"id="d0_fn10""#));
    }

    #[test]
    fn streams_merged_documents_to_valid_epub_with_rewritten_footnotes_and_images() {
        let dir = std::env::temp_dir().join(format!("kt-merge-epub-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let img_bytes =
            encode_opaque_jpeg_rgb(&RgbImage::from_pixel(64, 64, Rgb([40, 120, 220])), 85).unwrap();
        fs::write(dir.join("pic.jpg"), &img_bytes).unwrap();

        let doc1 = dir.join("part1.md");
        fs::write(
            &doc1,
            "# First Part\n\nOpening[^1] two[^2] three[^3] four[^4] five[^5] six[^6] seven[^7] eight[^8] nine[^9] tenth[^10].\n\n![Pic](pic.jpg)\n\n[^1]: Note one.\n[^2]: Note two.\n[^3]: Note three.\n[^4]: Note four.\n[^5]: Note five.\n[^6]: Note six.\n[^7]: Note seven.\n[^8]: Note eight.\n[^9]: Note nine.\n[^10]: Note ten.\n",
        )
        .unwrap();

        let doc2 = dir.join("part2.md");
        fs::write(
            &doc2,
            "# Second Part\n\nSecond paragraph[^1].\n\n[^1]: Second doc note one.\n",
        )
        .unwrap();

        let out_epub = dir.join("anthology.epub");
        let chapters = merge_documents_to_epub(
            &[doc1, doc2],
            &out_epub,
            "Test Anthology",
            "Alice; Bob",
            |_, _| {},
        )
        .unwrap();
        assert_eq!(chapters, 2);
        assert!(out_epub.is_file());

        let mut z = zip::ZipArchive::new(File::open(&out_epub).unwrap()).unwrap();
        // `mimetype` must be first and Stored
        let first_entry = z.by_index_data(0).unwrap();
        assert_eq!(first_entry.name().unwrap(), "mimetype");
        assert_eq!(first_entry.compression(), zip::CompressionMethod::Stored);

        let mut ch0 = String::new();
        z.by_name("OEBPS/ch0.xhtml")
            .unwrap()
            .read_to_string(&mut ch0)
            .unwrap();
        assert!(ch0.contains("images/d0_0.jpg"), "{ch0}");
        assert!(ch0.contains("notes.xhtml#d0_md_fn_1\""), "{ch0}");
        assert!(ch0.contains("notes.xhtml#d0_md_fn_10\""), "{ch0}");

        let mut ch1 = String::new();
        z.by_name("OEBPS/ch1.xhtml")
            .unwrap()
            .read_to_string(&mut ch1)
            .unwrap();
        assert!(ch1.contains("notes.xhtml#d1_md_fn_1\""), "{ch1}");

        let mut notes = String::new();
        z.by_name("OEBPS/notes.xhtml")
            .unwrap()
            .read_to_string(&mut notes)
            .unwrap();
        assert!(notes.contains(r#"id="d0_md_fn_1""#), "{notes}");
        assert!(notes.contains(r#"id="d0_md_fn_10""#), "{notes}");
        assert!(notes.contains(r#"id="d1_md_fn_1""#), "{notes}");

        let mut opf = String::new();
        z.by_name("OEBPS/content.opf")
            .unwrap()
            .read_to_string(&mut opf)
            .unwrap();
        assert!(opf.contains("<dc:title>Test Anthology</dc:title>"), "{opf}");
        assert!(opf.contains("<dc:creator>Alice</dc:creator>"), "{opf}");
        assert!(opf.contains("<dc:creator>Bob</dc:creator>"), "{opf}");
        assert!(opf.contains("images/d0_0.jpg"), "{opf}");
        assert!(opf.contains("notes.xhtml"), "{opf}");

        let pending_files: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".pending."))
            .collect();
        assert!(pending_files.is_empty());

        let _ = fs::remove_dir_all(dir);
    }
}
