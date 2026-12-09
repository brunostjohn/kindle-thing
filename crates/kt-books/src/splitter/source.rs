//! Split input source abstraction across comic folders, CBZ/CBT/CBR/CB7 archives, and PDFs.

use super::pdf::estimate_pdf_page_sizes;
use crate::common::{
    MAX_CBT_ENTRY_BYTES, MAX_COMIC_INFO_BYTES, TempDirGuard, has_supported_image_ext,
};
use anyhow::{Context, Result, bail};
use kt_core::fs_util::{copy_with_buf, normalize_rel_path};
use kt_media::{
    archives::{
        CbtArchiveIndex, ComicArchiveKind, detect_comic_archive_kind,
        extract_cbr_or_cb7_to_dir_with_progress, natural_cmp_path, safe_relative_archive_path,
    },
    images::{check_cancelled, image_paths, is_pdf_path},
};
use kt_pdf::pdf_comic::PdfComicDocument;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, BufWriter, Read as _, Seek as _, SeekFrom},
    ops::Range,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};
use uuid::Uuid;

pub(super) enum SplitSource {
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

impl SplitSource {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Folder { paths, .. } => paths.len(),
            Self::Cbz { entries, .. } => entries.len(),
            Self::Cbt { entries, .. } => entries.len(),
            Self::Pdf { doc, .. } => doc.page_count(),
        }
    }

    pub(super) fn collect_kept_sizes(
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

    pub(super) fn write_non_pdf_page_into_zip(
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
                let rel_name = normalize_rel_path(p.strip_prefix(root).unwrap_or(p));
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

pub(super) fn open_split_source(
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

pub(super) fn clean_zip_entry_name(
    raw_rel: &str,
    local_idx: usize,
    used: &mut HashSet<String>,
) -> String {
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
