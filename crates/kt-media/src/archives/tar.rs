//! Pure-Rust USTAR / GNU LongLink TAR reader for `.cbt` comic archives.

use super::{
    MAX_ARCHIVE_ENTRY_BYTES, MAX_COMIC_INFO_BYTES, is_comic_info_name, is_supported_image_name,
    natural_cmp,
};
use anyhow::{Context, Result, bail};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

struct TarEntrySpan {
    name: String,
    offset: u64,
    size: u64,
}

/// Pre-scanned O(1)-lookup index of a `.cbt` TAR archive so multi-threaded readers
/// and mergers seek directly to each entry instead of re-scanning all TAR headers per page.
pub struct CbtArchiveIndex {
    spans: HashMap<String, (u64, u64)>,
}

impl CbtArchiveIndex {
    pub fn open(path: &Path) -> Result<Self> {
        let entries = scan_tar_entries(path)?;
        let mut spans = HashMap::with_capacity(entries.len());
        for e in entries {
            spans.entry(e.name).or_insert((e.offset, e.size));
        }
        Ok(Self { spans })
    }

    pub fn entry_span(&self, entry_name: &str) -> Option<(u64, u64)> {
        self.spans.get(entry_name).copied()
    }

    pub fn entry_size(&self, entry_name: &str) -> Option<u64> {
        self.spans.get(entry_name).map(|&(_, size)| size)
    }

    pub fn read_entry_with_file(&self, file: &mut File, entry_name: &str) -> Result<Vec<u8>> {
        let Some(&(offset, size)) = self.spans.get(entry_name) else {
            bail!("Entry {entry_name} not found in CBT archive.");
        };
        if size > MAX_ARCHIVE_ENTRY_BYTES {
            bail!("CBT entry {entry_name} is unexpectedly large.");
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut buf = vec![0u8; size as usize];
        file.read_exact(&mut buf)?;
        Ok(buf)
    }

    pub fn image_entries(&self) -> Result<Vec<String>> {
        let mut names: Vec<String> = self
            .spans
            .keys()
            .filter(|n| is_supported_image_name(n))
            .cloned()
            .collect();
        names.sort_by(|a, b| natural_cmp(a, b));
        if names.is_empty() {
            bail!("No supported images found in that CBT comic archive.");
        }
        Ok(names)
    }

    pub fn read_comic_info_with_file(&self, file: &mut File) -> Option<String> {
        let &(offset, size) = self
            .spans
            .iter()
            .find(|(name, (_, sz))| *sz <= MAX_COMIC_INFO_BYTES && is_comic_info_name(name))
            .map(|(_, span)| span)?;
        file.seek(SeekFrom::Start(offset)).ok()?;
        let mut buf = vec![0u8; size as usize];
        file.read_exact(&mut buf).ok()?;
        Some(String::from_utf8_lossy(&buf).into_owned())
    }
}

fn parse_tar_octal(field: &[u8]) -> u64 {
    // Support both classic ASCII octal and GNU base-256 binary sizes (high bit set)
    if let Some(&first) = field.first()
        && first & 0x80 != 0
    {
        let mut val = (first & 0x7F) as u64;
        for &b in &field[1..] {
            val = (val << 8) | (b as u64);
        }
        return val;
    }
    let mut val = 0u64;
    let mut started = false;
    for &b in field {
        if b == 0 {
            break;
        }
        if b.is_ascii_whitespace() {
            if started {
                break;
            }
            continue;
        }
        if (b'0'..=b'7').contains(&b) {
            started = true;
            val = val.saturating_mul(8).saturating_add((b - b'0') as u64);
        } else {
            return 0;
        }
    }
    val
}

fn parse_tar_cstr(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn scan_tar_entries(path: &Path) -> Result<Vec<TarEntrySpan>> {
    let mut file = File::open(path)
        .with_context(|| format!("Couldn't open comic TAR archive {}", path.display()))?;
    let file_len = file.metadata()?.len();
    let mut offset = 0u64;
    let mut header = [0u8; 512];
    let mut entries = Vec::new();
    let mut pending_long_name: Option<String> = None;

    while offset + 512 <= file_len {
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut header)?;
        if header.iter().all(|&b| b == 0) {
            break;
        }
        let typeflag = header[156];
        let size = parse_tar_octal(&header[124..136]);
        let data_offset = offset + 512;
        let Some(padded) = size.checked_add(511).map(|v| v & !511) else {
            break;
        };
        let next_offset = data_offset.saturating_add(padded);
        if next_offset > file_len {
            break;
        }

        if typeflag == b'L' && size <= 65536 {
            let mut buf = vec![0u8; size as usize];
            file.read_exact(&mut buf)?;
            pending_long_name = Some(parse_tar_cstr(&buf));
            offset = next_offset;
            continue;
        }

        let name = if let Some(long_name) = pending_long_name.take() {
            long_name
        } else {
            let base = parse_tar_cstr(&header[0..100]);
            let prefix = parse_tar_cstr(&header[345..500]);
            if prefix.is_empty() {
                base
            } else {
                format!("{prefix}/{base}")
            }
        };

        // Regular file ('0' or NUL)
        if matches!(typeflag, 0 | b'0') && !name.is_empty() {
            entries.push(TarEntrySpan {
                name,
                offset: data_offset,
                size,
            });
        }

        offset = next_offset;
    }

    Ok(entries)
}

pub fn list_cbt_image_entries(path: &Path) -> Result<Vec<String>> {
    let mut names: Vec<String> = scan_tar_entries(path)?
        .into_iter()
        .map(|e| e.name)
        .filter(|n| is_supported_image_name(n))
        .collect();
    names.sort_by(|a, b| natural_cmp(a, b));
    if names.is_empty() {
        bail!("No supported images found in that CBT comic archive.");
    }
    Ok(names)
}

pub fn read_cbt_entry(path: &Path, entry_name: &str) -> Result<Vec<u8>> {
    let entries = scan_tar_entries(path)?;
    let Some(span) = entries.into_iter().find(|e| e.name == entry_name) else {
        bail!("Entry {entry_name} not found in CBT archive.");
    };
    if span.size > MAX_ARCHIVE_ENTRY_BYTES {
        bail!("CBT entry {entry_name} is unexpectedly large.");
    }
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(span.offset))?;
    let mut buf = vec![0u8; span.size as usize];
    file.read_exact(&mut buf)?;
    Ok(buf)
}

pub fn read_cbt_comic_info(path: &Path) -> Option<String> {
    let entries = scan_tar_entries(path).ok()?;
    let span = entries
        .into_iter()
        .find(|e| e.size <= MAX_COMIC_INFO_BYTES && is_comic_info_name(&e.name))?;
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(span.offset)).ok()?;
    let mut buf = vec![0u8; span.size as usize];
    file.read_exact(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}
