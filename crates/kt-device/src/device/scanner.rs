//! Recursive Kindle `documents/` scanning, `.sdr` reading-progress lookup, location matching,
//! folder copy/delete helpers, and `KindleDevice::list_books`.

use super::{
    DeviceSession, KindleDevice, MAX_BOOK_TRAVERSAL_DEPTH, REMOTE_SUBFOLDER, RemoteBookEntry,
    session::{
        cmp_str_ci, format_from_filename, is_kindle_book_filename, parse_hash_prefix_from_filename,
    },
};
use crate::sdr_progress::{SdrReadingProgress, parse_sdr_progress, progress_sidecar_priority};
use anyhow::Result;
use kt_core::text::clean_filename_stem;
use rustc_hash::{FxHashMap, FxHashSet};
use std::path::Path;

const MAX_PROGRESS_SIDECAR_BYTES: u64 = 512 * 1024;

pub(super) type SiblingEntry = (u64, String, bool);
pub(super) type SiblingMap = FxHashMap<u64, Vec<SiblingEntry>>;

pub(super) struct RemoteBookLocation {
    pub(super) parent_folder: u64,
    pub(super) handle: u64,
    pub(super) filename: String,
    pub(super) size: u64,
    pub(super) relative_path: String,
    pub(super) documents_path: String,
    pub(super) in_kindle_thing: bool,
}

fn is_ignored_documents_subdir(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with('.')
        || lower.ends_with(".sdr")
        || lower == "dictionaries"
        || lower == "my clippings"
        || lower == "userguides"
}

fn read_sdr_reading_progress(
    session: &mut dyn DeviceSession,
    sdr_handle: u64,
    total_units: Option<i64>,
) -> Option<SdrReadingProgress> {
    let children = session.list_folder_entries(sdr_handle).ok()?;
    let mut best: Option<(u8, u64, String)> = None;
    for (handle, name, size, is_dir) in children {
        if is_dir || size == 0 || size > MAX_PROGRESS_SIDECAR_BYTES {
            continue;
        }
        let prio = progress_sidecar_priority(&name);
        if prio == 0 {
            continue;
        }
        if best.as_ref().is_none_or(|(bp, _, _)| prio > *bp) {
            best = Some((prio, handle, name));
        }
    }
    let (_, handle, filename) = best?;
    let bytes = session.download_object(handle).ok()?;
    parse_sdr_progress(&filename, &bytes, total_units)
}

#[allow(clippy::too_many_arguments)]
fn collect_books_recursive(
    session: &mut dyn DeviceSession,
    folder: u64,
    docs_prefix: &str,
    kt_prefix: Option<&str>,
    depth: usize,
    out: &mut Vec<RemoteBookEntry>,
) -> Result<()> {
    let entries = session.list_folder_entries(folder)?;
    let mut sdr_folders: FxHashMap<String, u64> = FxHashMap::default();
    for (handle, name, _, is_dir) in &entries {
        if *is_dir
            && let Some(stem) = name
                .strip_suffix(".sdr")
                .or_else(|| name.strip_suffix(".SDR"))
            && !stem.is_empty()
        {
            sdr_folders.insert(stem.to_ascii_lowercase(), *handle);
        }
    }
    for (handle, name, size, is_dir) in entries {
        if name.starts_with('.') {
            continue;
        }
        if is_dir {
            if is_ignored_documents_subdir(&name) {
                continue;
            }
            if depth < MAX_BOOK_TRAVERSAL_DEPTH {
                let next_docs = if docs_prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{docs_prefix}/{name}")
                };
                let next_kt_owned: Option<String> = match kt_prefix {
                    Some(prefix) => Some(if prefix.is_empty() {
                        name
                    } else {
                        format!("{prefix}/{name}")
                    }),
                    None if docs_prefix.is_empty()
                        && name.eq_ignore_ascii_case(REMOTE_SUBFOLDER) =>
                    {
                        Some(String::new())
                    }
                    None => None,
                };
                collect_books_recursive(
                    session,
                    handle,
                    &next_docs,
                    next_kt_owned.as_deref(),
                    depth + 1,
                    out,
                )?;
            }
        } else {
            if name.eq_ignore_ascii_case("My Clippings.txt") || !is_kindle_book_filename(&name) {
                continue;
            }
            let documents_path = if docs_prefix.is_empty() {
                name.clone()
            } else {
                format!("{docs_prefix}/{name}")
            };
            let in_kindle_thing = kt_prefix.is_some();
            let relative_path = match kt_prefix {
                Some("") => name.clone(),
                Some(prefix) => format!("{prefix}/{name}"),
                None => documents_path.clone(),
            };
            let hash_prefix = parse_hash_prefix_from_filename(&name);
            let format = format_from_filename(&name);
            let fallback_title = clean_filename_stem(&name);
            let inspected = session.inspect_remote_book(handle, &name, size);
            let max_pid = inspected.as_ref().and_then(|m| m.max_pid);
            let stem_lower = Path::new(&name)
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            let (has_sdr, sdr_prog) = match sdr_folders.get(&stem_lower).copied() {
                Some(sdr_handle) => (
                    true,
                    read_sdr_reading_progress(session, sdr_handle, max_pid),
                ),
                None => (false, None),
            };
            let (reading_progress_pct, is_finished, has_opened, last_read_epoch_ms) = match sdr_prog
            {
                Some(p) => (p.percent, p.is_finished, p.has_opened, p.last_read_epoch_ms),
                None => (None, false, false, None),
            };
            let (
                title,
                author,
                series,
                series_index,
                tags,
                publisher,
                description,
                pub_date,
                language,
                asin,
                cde_content_type,
                is_comic,
                direction,
                is_drm_protected,
                cover_jpeg,
            ) = match inspected {
                Some(meta) => (
                    meta.title
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(fallback_title),
                    meta.author.unwrap_or_default(),
                    meta.series.unwrap_or_default(),
                    meta.series_index.unwrap_or_default(),
                    meta.tags,
                    meta.publisher.unwrap_or_default(),
                    meta.description.unwrap_or_default(),
                    meta.pub_date.unwrap_or_default(),
                    meta.language.unwrap_or_default(),
                    meta.asin.filter(|s| !s.trim().is_empty()),
                    meta.cde_content_type,
                    meta.is_comic,
                    meta.direction,
                    meta.is_drm_protected,
                    meta.cover_jpeg,
                ),
                None => (
                    fallback_title,
                    String::new(),
                    String::new(),
                    String::new(),
                    Vec::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    None,
                    String::new(),
                    false,
                    String::new(),
                    false,
                    None,
                ),
            };
            out.push(RemoteBookEntry {
                handle,
                filename: name,
                size,
                relative_path,
                documents_path,
                in_kindle_thing,
                title,
                author,
                series,
                series_index,
                tags,
                publisher,
                description,
                pub_date,
                language,
                format,
                asin,
                cde_content_type,
                hash_prefix,
                is_comic,
                direction,
                is_drm_protected,
                reading_progress_pct,
                is_finished,
                has_opened,
                last_read_epoch_ms,
                has_sdr,
                cover_jpeg,
            });
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn collect_book_locations_recursive(
    session: &mut dyn DeviceSession,
    folder: u64,
    docs_prefix: &str,
    kt_prefix: Option<&str>,
    depth: usize,
    out: &mut Vec<RemoteBookLocation>,
    siblings_by_folder: &mut SiblingMap,
) -> Result<()> {
    let entries = session.list_folder_entries(folder)?;
    let mut siblings = Vec::with_capacity(entries.len());
    for (handle, name, size, is_dir) in entries {
        if name.starts_with('.') {
            continue;
        }
        siblings.push((handle, name.clone(), is_dir));
        if is_dir {
            if is_ignored_documents_subdir(&name) {
                continue;
            }
            if depth < MAX_BOOK_TRAVERSAL_DEPTH {
                let next_docs = if docs_prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{docs_prefix}/{name}")
                };
                let next_kt_owned: Option<String> = match kt_prefix {
                    Some(prefix) => Some(if prefix.is_empty() {
                        name
                    } else {
                        format!("{prefix}/{name}")
                    }),
                    None if docs_prefix.is_empty()
                        && name.eq_ignore_ascii_case(REMOTE_SUBFOLDER) =>
                    {
                        Some(String::new())
                    }
                    None => None,
                };
                collect_book_locations_recursive(
                    session,
                    handle,
                    &next_docs,
                    next_kt_owned.as_deref(),
                    depth + 1,
                    out,
                    siblings_by_folder,
                )?;
            }
        } else {
            if name.eq_ignore_ascii_case("My Clippings.txt") || !is_kindle_book_filename(&name) {
                continue;
            }
            let documents_path = if docs_prefix.is_empty() {
                name.clone()
            } else {
                format!("{docs_prefix}/{name}")
            };
            let in_kindle_thing = kt_prefix.is_some();
            let relative_path = match kt_prefix {
                Some("") => name.clone(),
                Some(prefix) => format!("{prefix}/{name}"),
                None => documents_path.clone(),
            };
            out.push(RemoteBookLocation {
                parent_folder: folder,
                handle,
                filename: name,
                size,
                relative_path,
                documents_path,
                in_kindle_thing,
            });
        }
    }
    siblings_by_folder.insert(folder, siblings);
    Ok(())
}

pub(super) fn collect_all_book_locations(
    session: &mut dyn DeviceSession,
) -> Result<(Vec<RemoteBookLocation>, SiblingMap)> {
    let mut locations = Vec::new();
    let mut siblings_by_folder: SiblingMap = FxHashMap::default();
    if let Some(docs_folder) = session.documents_folder()? {
        collect_book_locations_recursive(
            session,
            docs_folder,
            "",
            None,
            0,
            &mut locations,
            &mut siblings_by_folder,
        )?;
    } else {
        let root_folder = session.ensure_kindle_thing_folder()?;
        collect_book_locations_recursive(
            session,
            root_folder,
            REMOTE_SUBFOLDER,
            Some(""),
            0,
            &mut locations,
            &mut siblings_by_folder,
        )?;
    }
    Ok((locations, siblings_by_folder))
}

pub(super) fn find_matching_location<'a>(
    locations: &'a [RemoteBookLocation],
    excluded: &FxHashSet<u64>,
    target: &str,
) -> Option<&'a RemoteBookLocation> {
    let target_norm = target.replace('\\', "/");
    let target_trimmed = target_norm.trim_matches('/');
    locations
        .iter()
        .find(|loc| {
            !excluded.contains(&loc.handle)
                && loc.documents_path.eq_ignore_ascii_case(target_trimmed)
        })
        .or_else(|| {
            locations.iter().find(|loc| {
                !excluded.contains(&loc.handle)
                    && loc.relative_path.eq_ignore_ascii_case(target_trimmed)
            })
        })
        .or_else(|| {
            locations.iter().find(|loc| {
                !excluded.contains(&loc.handle) && loc.filename.eq_ignore_ascii_case(target_trimmed)
            })
        })
}

pub(super) fn copy_folder_recursive(
    session: &mut dyn DeviceSession,
    src_folder: u64,
    dst_folder: u64,
    depth: usize,
) -> Result<()> {
    if depth > 6 {
        return Ok(());
    }
    let children = session.list_folder_entries(src_folder)?;
    for (handle, name, _, is_dir) in children {
        if is_dir {
            if let Some(next_dst) = session.ensure_subfolder(dst_folder, &name)? {
                copy_folder_recursive(session, handle, next_dst, depth + 1)?;
            }
        } else {
            let bytes = session.download_object(handle)?;
            session.replace_bytes(dst_folder, &name, &bytes)?;
        }
    }
    Ok(())
}

pub(super) fn delete_folder_recursive(
    session: &mut dyn DeviceSession,
    folder_handle: u64,
    depth: usize,
) {
    if depth <= 8
        && let Ok(children) = session.list_folder_entries(folder_handle)
    {
        for (ch_handle, _, _, is_dir) in children {
            if is_dir {
                delete_folder_recursive(session, ch_handle, depth + 1);
            } else {
                let _ = session.delete_object(ch_handle);
            }
        }
    }
    let _ = session.delete_object(folder_handle);
}

impl KindleDevice {
    /// List all books stored across `documents/` (both inside `Kindle Thing/` and elsewhere on
    /// the Kindle), skipping system dictionaries, `.sdr` sidecars, and `My Clippings.txt`.
    pub fn list_books(&mut self) -> Result<Vec<RemoteBookEntry>> {
        self.connect()?;
        let res = (|| -> Result<Vec<RemoteBookEntry>> {
            let session = self
                .session
                .as_deref_mut()
                .ok_or_else(|| anyhow::anyhow!("Kindle session is not connected."))?;
            session.begin_book_listing();
            let list_res = (|| -> Result<Vec<RemoteBookEntry>> {
                let mut books = Vec::new();
                if let Some(docs_folder) = session.documents_folder()? {
                    collect_books_recursive(session, docs_folder, "", None, 0, &mut books)?;
                } else {
                    let folder = session.ensure_kindle_thing_folder()?;
                    collect_books_recursive(
                        session,
                        folder,
                        REMOTE_SUBFOLDER,
                        Some(""),
                        0,
                        &mut books,
                    )?;
                }
                books.sort_by(|a, b| {
                    b.in_kindle_thing
                        .cmp(&a.in_kindle_thing)
                        .then_with(|| cmp_str_ci(&a.relative_path, &b.relative_path))
                });
                Ok(books)
            })();
            session.end_book_listing();
            list_res
        })();
        if res.is_err() {
            let _ = self.disconnect();
        }
        res
    }
}
