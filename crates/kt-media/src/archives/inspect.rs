//! Fast header-only + early-stop inspection and sample-page batch reads for `.cbr` and `.cb7`.

use super::{
    ARCHIVE_IO_BUF_BYTES, ComicArchiveKind, InspectedComicArchive, MAX_7Z_MEM_LIMIT_KB,
    MAX_ARCHIVE_ENTRIES, MAX_ARCHIVE_ENTRY_BYTES, MAX_COMIC_INFO_BYTES, canonical_archive_key,
    common::{
        CollectSlotWriter, MapSlotWriter, decode_rar_member_name, is_rar_non_regular_member,
        is_sevenz_non_regular_entry, map_rar_error, map_sevenz_error, rar_base_options,
        rar_skip_decision,
    },
    detect_comic_archive_kind, is_wanted_comic_entry, natural_cmp,
};
use anyhow::{Context, Result, bail};
use rars::{ArchiveReader as RarArchiveReader, ExtractionDecision};
use sevenz_rust2::{ArchiveReader as SevenZArchiveReader, EntryDecision, Password};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufReader, Read},
    path::Path,
    rc::Rc,
};

/// Fast inspection for `.cbr` and `.cb7` archives: reads headers, lists naturally sorted
/// image names, and extracts ONLY `ComicInfo.xml` (if present) and page 1 for the cover
/// thumbnail without unpacking the rest of the archive to disk.
pub fn inspect_cbr_or_cb7(archive_path: &Path) -> Result<InspectedComicArchive> {
    let kind = detect_comic_archive_kind(archive_path)
        .filter(|k| matches!(k, ComicArchiveKind::Cbr | ComicArchiveKind::Cb7))
        .ok_or_else(|| anyhow::anyhow!("Expected a .cbr or .cb7 comic archive."))?;
    match kind {
        ComicArchiveKind::Cbr => inspect_cbr(archive_path),
        ComicArchiveKind::Cb7 => inspect_cb7(archive_path),
        _ => bail!("Expected a .cbr or .cb7 comic archive."),
    }
}

fn inspect_cbr(path: &Path) -> Result<InspectedComicArchive> {
    let opts = rar_base_options();
    let archive = RarArchiveReader::read_path_with_options(path, opts)
        .map_err(|e| map_rar_error(e, "open"))?;
    let legacy_enc = archive.detect_legacy_name_encoding();

    let mut image_names: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    let mut comic_info_key: Option<String> = None;
    let mut is_solid = archive.is_solid();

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
        } else if comic_info_key.is_none() && member.meta.unpacked_size <= MAX_COMIC_INFO_BYTES {
            comic_info_key = Some(key);
        }
    }

    if image_names.is_empty() {
        bail!("No supported images found in that CBR comic archive.");
    }
    if image_names.len() > MAX_ARCHIVE_ENTRIES {
        bail!("That CBR comic archive has more than {MAX_ARCHIVE_ENTRIES} pages.");
    }
    image_names.sort_by(|a, b| natural_cmp(a, b));

    // Extract cover page and optional ComicInfo.xml in ONE streaming pass so solid RARs
    // never decompress twice from the start of the solid block.
    let first_target = image_names[0].clone();
    let mut remaining = 1usize + usize::from(comic_info_key.is_some());
    let first_slot: Rc<RefCell<Option<Vec<u8>>>> = Rc::new(RefCell::new(None));
    let ci_slot: Rc<RefCell<Option<Vec<u8>>>> = Rc::new(RefCell::new(None));
    let mut got_first = false;
    let mut got_ci = comic_info_key.is_none();

    archive
        .extract_with_control(opts, |member| {
            if remaining == 0 {
                return Ok(ExtractionDecision::Stop);
            }
            if is_rar_non_regular_member(member) {
                return Ok(rar_skip_decision(is_solid, member));
            }
            let decoded = decode_rar_member_name(member, legacy_enc);
            if let Some((rel, is_img)) = is_wanted_comic_entry(&decoded) {
                let key = canonical_archive_key(&rel);
                if is_img && !got_first && key == first_target {
                    got_first = true;
                    remaining = remaining.saturating_sub(1);
                    let cap = (member.meta.unpacked_size as usize).min(4 * 1024 * 1024);
                    return Ok(ExtractionDecision::Extract(Box::new(CollectSlotWriter {
                        buf: Vec::with_capacity(cap),
                        max_bytes: MAX_ARCHIVE_ENTRY_BYTES,
                        slot: Rc::clone(&first_slot),
                        wrap: std::convert::identity,
                        emitted: false,
                    })));
                }
                if !is_img
                    && !got_ci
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
        })
        .map_err(|e| map_rar_error(e, "read cover from"))?;

    let first_image_bytes = first_slot.borrow_mut().take();
    let comic_info_xml = ci_slot
        .borrow_mut()
        .take()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());

    Ok(InspectedComicArchive {
        entries: image_names,
        comic_info_xml,
        first_image_bytes,
        is_solid,
    })
}

fn inspect_cb7(path: &Path) -> Result<InspectedComicArchive> {
    let file = File::open(path)
        .with_context(|| format!("Couldn't open CB7 archive {}", path.display()))?;
    let buffered = BufReader::with_capacity(ARCHIVE_IO_BUF_BYTES, file);
    let mut reader = SevenZArchiveReader::new_with_memory_limit(
        buffered,
        Password::empty(),
        MAX_7Z_MEM_LIMIT_KB,
    )
    .map_err(|e| map_sevenz_error(e, "open"))?;

    let is_solid = reader.archive().is_solid;
    let mut image_names: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    let mut comic_info_name: Option<String> = None;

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
        } else if comic_info_name.is_none() && entry.size <= MAX_COMIC_INFO_BYTES {
            comic_info_name = Some(key);
        }
    }

    if image_names.is_empty() {
        bail!("No supported images found in that CB7 comic archive.");
    }
    if image_names.len() > MAX_ARCHIVE_ENTRIES {
        bail!("That CB7 comic archive has more than {MAX_ARCHIVE_ENTRIES} pages.");
    }
    image_names.sort_by(|a, b| natural_cmp(a, b));

    let first_target = image_names[0].clone();
    let mut first_image_bytes: Option<Vec<u8>> = None;
    let mut comic_info_xml: Option<String> = None;

    reader
        .for_each_entries_with_decision(|entry, data_reader| {
            if first_image_bytes.is_some()
                && (comic_info_name.is_none() || comic_info_xml.is_some())
            {
                return Ok(EntryDecision::Stop);
            }
            if is_sevenz_non_regular_entry(entry) {
                return Ok(EntryDecision::Continue);
            }
            let Some((rel, _)) = is_wanted_comic_entry(&entry.name) else {
                return Ok(EntryDecision::Continue);
            };
            let key = canonical_archive_key(&rel);
            if first_image_bytes.is_none() && key == first_target {
                let mut buf = Vec::with_capacity((entry.size as usize).min(4 * 1024 * 1024));
                data_reader
                    .take(MAX_ARCHIVE_ENTRY_BYTES)
                    .read_to_end(&mut buf)?;
                first_image_bytes = Some(buf);
            } else if comic_info_xml.is_none() && comic_info_name.as_deref() == Some(key.as_str()) {
                let mut buf = Vec::with_capacity((entry.size as usize).min(64 * 1024));
                data_reader
                    .take(MAX_COMIC_INFO_BYTES)
                    .read_to_end(&mut buf)?;
                comic_info_xml = Some(String::from_utf8_lossy(&buf).into_owned());
            }
            if first_image_bytes.is_some()
                && (comic_info_name.is_none() || comic_info_xml.is_some())
            {
                Ok(EntryDecision::Stop)
            } else {
                Ok(EntryDecision::Continue)
            }
        })
        .map_err(|e| map_sevenz_error(e, "inspect"))?;

    Ok(InspectedComicArchive {
        entries: image_names,
        comic_info_xml,
        first_image_bytes,
        is_solid,
    })
}

/// Batch-read multiple named image entries from a `.cbr` or `.cb7` archive in a SINGLE
/// archive open/pass (used by visual reading-direction sampling during library inspection).
pub fn read_cbr_or_cb7_sample_pages(path: &Path, keys: &[&str]) -> HashMap<String, Vec<u8>> {
    if keys.is_empty() {
        return HashMap::new();
    }
    let Some(kind) = detect_comic_archive_kind(path) else {
        return HashMap::new();
    };
    let wanted: HashSet<&str> = keys.iter().copied().collect();
    match kind {
        ComicArchiveKind::Cbr => {
            let opts = rar_base_options();
            let Ok(archive) = RarArchiveReader::read_path_with_options(path, opts) else {
                return HashMap::new();
            };
            let legacy_enc = archive.detect_legacy_name_encoding();
            let is_solid = archive.is_solid();
            let collected: Rc<RefCell<HashMap<String, Vec<u8>>>> =
                Rc::new(RefCell::new(HashMap::with_capacity(wanted.len())));
            let mut scheduled: HashSet<String> = HashSet::with_capacity(wanted.len());
            let mut remaining = wanted.len();

            let _ = archive.extract_with_control(opts, |member| {
                if remaining == 0 {
                    return Ok(ExtractionDecision::Stop);
                }
                if is_rar_non_regular_member(member) || member.meta.is_encrypted {
                    return Ok(rar_skip_decision(is_solid, member));
                }
                let decoded = decode_rar_member_name(member, legacy_enc);
                if let Some((rel, true)) = is_wanted_comic_entry(&decoded) {
                    let key = canonical_archive_key(&rel);
                    if wanted.contains(key.as_str()) && scheduled.insert(key.clone()) {
                        remaining = remaining.saturating_sub(1);
                        let cap = (member.meta.unpacked_size as usize).min(4 * 1024 * 1024);
                        return Ok(ExtractionDecision::Extract(Box::new(MapSlotWriter {
                            buf: Vec::with_capacity(cap),
                            max_bytes: MAX_ARCHIVE_ENTRY_BYTES,
                            key,
                            map: Rc::clone(&collected),
                            emitted: false,
                        })));
                    }
                }
                Ok(rar_skip_decision(is_solid, member))
            });
            Rc::try_unwrap(collected)
                .map(RefCell::into_inner)
                .unwrap_or_default()
        }
        ComicArchiveKind::Cb7 => {
            let Ok(file) = File::open(path) else {
                return HashMap::new();
            };
            let buffered = BufReader::with_capacity(ARCHIVE_IO_BUF_BYTES, file);
            let Ok(mut reader) = SevenZArchiveReader::new_with_memory_limit(
                buffered,
                Password::empty(),
                MAX_7Z_MEM_LIMIT_KB,
            ) else {
                return HashMap::new();
            };
            let mut results: HashMap<String, Vec<u8>> = HashMap::with_capacity(wanted.len());
            let _ = reader.for_each_entries_with_decision(|entry, data_reader| {
                if results.len() >= wanted.len() {
                    return Ok(EntryDecision::Stop);
                }
                if is_sevenz_non_regular_entry(entry) {
                    return Ok(EntryDecision::Continue);
                }
                if let Some((rel, true)) = is_wanted_comic_entry(&entry.name) {
                    let key = canonical_archive_key(&rel);
                    if wanted.contains(key.as_str()) && !results.contains_key(&key) {
                        let mut buf =
                            Vec::with_capacity((entry.size as usize).min(4 * 1024 * 1024));
                        data_reader
                            .take(MAX_ARCHIVE_ENTRY_BYTES)
                            .read_to_end(&mut buf)?;
                        results.insert(key, buf);
                        if results.len() >= wanted.len() {
                            return Ok(EntryDecision::Stop);
                        }
                    }
                }
                Ok(EntryDecision::Continue)
            });
            results
        }
        _ => HashMap::new(),
    }
}

/// Read one named image entry from a non-solid `.cbr` or `.cb7` archive for visual
/// reading-direction sampling during library inspection.
pub fn read_cbr_or_cb7_sample_page(path: &Path, entry_key: &str) -> Option<Vec<u8>> {
    read_cbr_or_cb7_sample_pages(path, &[entry_key]).remove(entry_key)
}
