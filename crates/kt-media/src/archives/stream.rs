//! Zero-temp-dir pipelined streaming for `.cbr` and `.cb7` comic archives.

use super::{
    ARCHIVE_IO_BUF_BYTES, ComicArchiveKind, MAX_7Z_MEM_LIMIT_KB, MAX_ARCHIVE_ENTRIES,
    MAX_ARCHIVE_ENTRY_BYTES, MAX_ARCHIVE_TOTAL_BYTES, MAX_COMIC_INFO_BYTES, canonical_archive_key,
    common::{
        CollectSlotWriter, PendingStreamPageSlot, StreamSlotWriter, decode_rar_member_name,
        is_rar_non_regular_member, is_sevenz_non_regular_entry, map_rar_error, map_sevenz_error,
        rar_base_options, rar_skip_decision, read_bounded_vec_cancellable,
    },
    detect_comic_archive_kind, is_wanted_comic_entry, natural_cmp,
};
use crate::images::{check_cancelled, is_cancelled};
use anyhow::{Context, Result, bail};
use rars::{ArchiveReader as RarArchiveReader, ExtractionDecision};
use sevenz_rust2::{
    ArchiveReader as SevenZArchiveReader, EntryDecision, Error as SevenZError, Password,
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    fs::File,
    io::BufReader,
    path::Path,
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering as AtomicOrdering},
};

enum PreparedArchiveInner {
    Cbr {
        archive: Box<rars::Archive>,
        legacy_enc: Option<rars::filename::LegacyNameEncoding>,
        is_solid: bool,
    },
    Cb7 {
        reader: Box<SevenZArchiveReader<BufReader<File>>>,
    },
}

/// Pre-validated `.cbr` / `.cb7` archive handle ready for zero-temp-dir pipelined streaming
/// directly into the multi-core image preparation worker pool.
pub struct PreparedArchiveStream {
    sorted_entries: Vec<String>,
    kept_entries: Vec<String>,
    wanted_pages: HashMap<String, usize>,
    comic_info_key: Option<String>,
    inner: PreparedArchiveInner,
}

impl PreparedArchiveStream {
    pub fn open(archive_path: &Path, trim_leading: usize, trim_trailing: usize) -> Result<Self> {
        let kind = detect_comic_archive_kind(archive_path)
            .filter(|k| matches!(k, ComicArchiveKind::Cbr | ComicArchiveKind::Cb7))
            .ok_or_else(|| anyhow::anyhow!("Expected a .cbr or .cb7 comic archive."))?;

        let (mut sorted_entries, comic_info_key, inner) = match kind {
            ComicArchiveKind::Cbr => {
                let opts = rar_base_options();
                let archive = RarArchiveReader::read_path_with_options(archive_path, opts)
                    .map_err(|e| map_rar_error(e, "open"))?;
                let legacy_enc = archive.detect_legacy_name_encoding();
                let mut is_solid = archive.is_solid();
                let mut image_names: Vec<String> = Vec::new();
                let mut seen = HashSet::new();
                let mut ci_key: Option<String> = None;

                for member in archive.members() {
                    if member.is_solid() {
                        is_solid = true;
                    }
                    if is_rar_non_regular_member(&member) {
                        continue;
                    }
                    let decoded = decode_rar_member_name(&member, legacy_enc);
                    let Some((rel, is_img)) = is_wanted_comic_entry(&decoded) else {
                        continue;
                    };
                    if member.meta.is_split_before || member.meta.is_split_after {
                        bail!(
                            "Multi-volume split .cbr archives are not supported. Combine or repack it as a single archive."
                        );
                    }
                    if member.meta.is_encrypted {
                        bail!("Password-protected .cbr archives are not supported.");
                    }
                    let key = canonical_archive_key(&rel);
                    if is_img {
                        if seen.insert(key.clone()) {
                            image_names.push(key);
                        }
                    } else if ci_key.is_none() && member.meta.unpacked_size <= MAX_COMIC_INFO_BYTES
                    {
                        ci_key = Some(key);
                    }
                }
                if image_names.is_empty() {
                    bail!("No supported images found in that CBR comic archive.");
                }
                if image_names.len() > MAX_ARCHIVE_ENTRIES {
                    bail!("That CBR comic archive has more than {MAX_ARCHIVE_ENTRIES} pages.");
                }
                (
                    image_names,
                    ci_key,
                    PreparedArchiveInner::Cbr {
                        archive: Box::new(archive),
                        legacy_enc,
                        is_solid,
                    },
                )
            }
            ComicArchiveKind::Cb7 => {
                let file = File::open(archive_path).with_context(|| {
                    format!("Couldn't open CB7 archive {}", archive_path.display())
                })?;
                let buffered = BufReader::with_capacity(ARCHIVE_IO_BUF_BYTES, file);
                let reader = SevenZArchiveReader::new_with_memory_limit(
                    buffered,
                    Password::empty(),
                    MAX_7Z_MEM_LIMIT_KB,
                )
                .map_err(|e| map_sevenz_error(e, "open"))?;

                let mut image_names: Vec<String> = Vec::new();
                let mut seen = HashSet::new();
                let mut ci_key: Option<String> = None;
                for (idx, entry) in reader.archive().files.iter().enumerate() {
                    if is_sevenz_non_regular_entry(entry) {
                        continue;
                    }
                    let Some((rel, is_img)) = is_wanted_comic_entry(&entry.name) else {
                        continue;
                    };
                    if reader.archive().is_file_encrypted(idx) {
                        bail!("Password-protected .cb7 archives are not supported.");
                    }
                    let key = canonical_archive_key(&rel);
                    if is_img {
                        if seen.insert(key.clone()) {
                            image_names.push(key);
                        }
                    } else if ci_key.is_none() && entry.size <= MAX_COMIC_INFO_BYTES {
                        ci_key = Some(key);
                    }
                }
                if image_names.is_empty() {
                    bail!("No supported images found in that CB7 comic archive.");
                }
                if image_names.len() > MAX_ARCHIVE_ENTRIES {
                    bail!("That CB7 comic archive has more than {MAX_ARCHIVE_ENTRIES} pages.");
                }
                (
                    image_names,
                    ci_key,
                    PreparedArchiveInner::Cb7 {
                        reader: Box::new(reader),
                    },
                )
            }
            _ => bail!("Expected a .cbr or .cb7 comic archive."),
        };

        sorted_entries.sort_by(|a, b| natural_cmp(a, b));
        let raw_total = sorted_entries.len();
        if trim_leading.saturating_add(trim_trailing) >= raw_total {
            bail!("Trim settings exclude all pages in this comic.");
        }
        let trim_end = raw_total - trim_trailing;
        let kept_entries = sorted_entries[trim_leading..trim_end].to_vec();
        let mut wanted_pages = HashMap::with_capacity(kept_entries.len());
        for (page_idx, key) in kept_entries.iter().enumerate() {
            wanted_pages.insert(key.clone(), page_idx);
        }

        Ok(Self {
            sorted_entries,
            kept_entries,
            wanted_pages,
            comic_info_key,
            inner,
        })
    }

    pub fn kept_entries(&self) -> &[String] {
        &self.kept_entries
    }

    pub fn raw_total_pages(&self) -> usize {
        self.sorted_entries.len()
    }

    /// Stream each kept `(page_idx, rel_path, raw_bytes)` into `on_entry` in a single pass
    /// without touching temp files on disk, returning `(sorted_entries, comic_info_xml)`.
    pub fn stream_pages_cancellable<F>(
        self,
        cancel: Option<&AtomicBool>,
        stop_flag: Option<&AtomicBool>,
        mut on_entry: F,
    ) -> Result<(Vec<String>, Option<String>)>
    where
        F: FnMut(usize, String, Vec<u8>) -> Result<()>,
    {
        check_cancelled(cancel)?;
        let Self {
            sorted_entries,
            wanted_pages,
            comic_info_key,
            inner,
            ..
        } = self;

        let should_stop = || {
            is_cancelled(cancel) || stop_flag.is_some_and(|flag| flag.load(AtomicOrdering::Relaxed))
        };

        match inner {
            PreparedArchiveInner::Cbr {
                archive,
                legacy_enc,
                is_solid,
            } => {
                let opts = rar_base_options();
                let mut remaining = wanted_pages.len() + usize::from(comic_info_key.is_some());
                let mut emitted_pages = HashSet::with_capacity(wanted_pages.len());
                let mut got_ci = comic_info_key.is_none();
                let pending_page: PendingStreamPageSlot = Rc::new(RefCell::new(None));
                let ci_slot: Rc<RefCell<Option<Vec<u8>>>> = Rc::new(RefCell::new(None));
                let mut callback_err: Option<anyhow::Error> = None;

                let extract_res = archive.extract_with_control(opts, |member| {
                    if let Some((pidx, pkey, pbytes)) = pending_page.borrow_mut().take()
                        && let Err(err) = on_entry(pidx, pkey, pbytes)
                    {
                        callback_err = Some(err);
                        return Ok(ExtractionDecision::Stop);
                    }
                    if should_stop() || remaining == 0 {
                        return Ok(ExtractionDecision::Stop);
                    }
                    if is_rar_non_regular_member(member) {
                        return Ok(rar_skip_decision(is_solid, member));
                    }
                    let decoded = decode_rar_member_name(member, legacy_enc);
                    if let Some((rel, is_img)) = is_wanted_comic_entry(&decoded) {
                        let key = canonical_archive_key(&rel);
                        if is_img {
                            if let Some(&page_idx) = wanted_pages.get(&key)
                                && emitted_pages.insert(page_idx)
                            {
                                remaining = remaining.saturating_sub(1);
                                let cap = (member.meta.unpacked_size as usize).min(4 * 1024 * 1024);
                                return Ok(ExtractionDecision::Extract(Box::new(
                                    StreamSlotWriter {
                                        buf: Vec::with_capacity(cap),
                                        max_bytes: MAX_ARCHIVE_ENTRY_BYTES,
                                        page_idx,
                                        key,
                                        slot: Rc::clone(&pending_page),
                                        emitted: false,
                                    },
                                )));
                            }
                        } else if !got_ci
                            && comic_info_key.as_deref() == Some(key.as_str())
                            && member.meta.unpacked_size <= MAX_COMIC_INFO_BYTES
                        {
                            got_ci = true;
                            remaining = remaining.saturating_sub(1);
                            let cap = (member.meta.unpacked_size as usize).min(64 * 1024);
                            return Ok(ExtractionDecision::Extract(Box::new(CollectSlotWriter {
                                buf: Vec::with_capacity(cap),
                                max_bytes: MAX_COMIC_INFO_BYTES,
                                slot: Rc::clone(&ci_slot),
                                wrap: std::convert::identity,
                                emitted: false,
                            })));
                        }
                    }
                    Ok(rar_skip_decision(is_solid, member))
                });

                check_cancelled(cancel)?;
                if let Some(err) = callback_err {
                    return Err(err);
                }
                extract_res.map_err(|e| map_rar_error(e, "unpack"))?;

                if let Some((pidx, pkey, pbytes)) = pending_page.borrow_mut().take()
                    && !should_stop()
                {
                    on_entry(pidx, pkey, pbytes)?;
                }
                check_cancelled(cancel)?;
                let comic_info_xml = ci_slot
                    .borrow_mut()
                    .take()
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
                Ok((sorted_entries, comic_info_xml))
            }
            PreparedArchiveInner::Cb7 { mut reader } => {
                let mut remaining = wanted_pages.len() + usize::from(comic_info_key.is_some());
                let mut emitted_pages = HashSet::with_capacity(wanted_pages.len());
                let mut comic_info_xml: Option<String> = None;
                let mut total_read = 0u64;
                let mut copy_buf = vec![0u8; ARCHIVE_IO_BUF_BYTES];
                let mut callback_err: Option<anyhow::Error> = None;

                let extract_res = reader.for_each_entries_with_decision(|entry, data_reader| {
                    if should_stop() || remaining == 0 {
                        return Ok(EntryDecision::Stop);
                    }
                    if is_sevenz_non_regular_entry(entry) {
                        return Ok(EntryDecision::Continue);
                    }
                    let Some((rel, is_img)) = is_wanted_comic_entry(&entry.name) else {
                        return Ok(EntryDecision::Continue);
                    };
                    let key = canonical_archive_key(&rel);
                    if is_img {
                        let Some(&page_idx) = wanted_pages.get(&key) else {
                            return Ok(EntryDecision::Continue);
                        };
                        if !emitted_pages.insert(page_idx) {
                            return Ok(EntryDecision::Continue);
                        }
                        if entry.size > MAX_ARCHIVE_ENTRY_BYTES {
                            return Err(SevenZError::Other(
                                format!("CB7 entry '{}' exceeds safe size limit", entry.name)
                                    .into(),
                            ));
                        }
                        let Some(buf) = read_bounded_vec_cancellable(
                            data_reader,
                            entry.size,
                            MAX_ARCHIVE_ENTRY_BYTES,
                            &mut copy_buf,
                            cancel,
                            stop_flag,
                        )?
                        else {
                            return Err(SevenZError::Other(
                                format!("CB7 entry '{}' exceeded declared size limit", entry.name)
                                    .into(),
                            ));
                        };
                        total_read = total_read.saturating_add(buf.len() as u64);
                        if total_read > MAX_ARCHIVE_TOTAL_BYTES {
                            return Err(SevenZError::TotalSizeLimitExceeded {
                                max: MAX_ARCHIVE_TOTAL_BYTES,
                                actual: total_read,
                            });
                        }
                        remaining = remaining.saturating_sub(1);
                        if let Err(err) = on_entry(page_idx, key, buf) {
                            callback_err = Some(err);
                            return Ok(EntryDecision::Stop);
                        }
                    } else if comic_info_xml.is_none()
                        && comic_info_key.as_deref() == Some(key.as_str())
                    {
                        if entry.size > MAX_COMIC_INFO_BYTES {
                            return Err(SevenZError::Other(
                                format!("CB7 entry '{}' exceeds safe size limit", entry.name)
                                    .into(),
                            ));
                        }
                        let Some(buf) = read_bounded_vec_cancellable(
                            data_reader,
                            entry.size,
                            MAX_COMIC_INFO_BYTES,
                            &mut copy_buf,
                            cancel,
                            stop_flag,
                        )?
                        else {
                            return Err(SevenZError::Other(
                                format!("CB7 entry '{}' exceeded declared size limit", entry.name)
                                    .into(),
                            ));
                        };
                        total_read = total_read.saturating_add(buf.len() as u64);
                        if total_read > MAX_ARCHIVE_TOTAL_BYTES {
                            return Err(SevenZError::TotalSizeLimitExceeded {
                                max: MAX_ARCHIVE_TOTAL_BYTES,
                                actual: total_read,
                            });
                        }
                        comic_info_xml = Some(String::from_utf8_lossy(&buf).into_owned());
                        remaining = remaining.saturating_sub(1);
                    }
                    if remaining == 0 || should_stop() {
                        Ok(EntryDecision::Stop)
                    } else {
                        Ok(EntryDecision::Continue)
                    }
                });

                check_cancelled(cancel)?;
                if let Some(err) = callback_err {
                    return Err(err);
                }
                if !stop_flag.is_some_and(|flag| flag.load(AtomicOrdering::Relaxed)) {
                    extract_res.map_err(|e| map_sevenz_error(e, "unpack"))?;
                }
                Ok((sorted_entries, comic_info_xml))
            }
        }
    }
}

/// Pipelined streaming `.cbr`/`.cb7` page reader: validates headers, applies leading/trailing
/// page trimming, invokes `on_entry(page_idx, rel_path, bytes)` as each kept page decompresses,
/// and returns `(sorted_entries, comic_info_xml)` without writing a temporary extraction tree.
pub fn stream_cbr_or_cb7_pages_cancellable<F>(
    archive_path: &Path,
    trim_leading: usize,
    trim_trailing: usize,
    cancel: Option<&AtomicBool>,
    on_entry: F,
) -> Result<(Vec<String>, Option<String>)>
where
    F: FnMut(usize, String, Vec<u8>) -> Result<()>,
{
    check_cancelled(cancel)?;
    let stream = PreparedArchiveStream::open(archive_path, trim_leading, trim_trailing)?;
    stream.stream_pages_cancellable(cancel, None, on_entry)
}
