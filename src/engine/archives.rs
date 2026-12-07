use crate::engine::images::{check_cancelled, is_cancelled};
use anyhow::{Context, Result, bail};
use rars::{
    ArchiveReadOptions, ArchiveReader as RarArchiveReader, ErrorKind as RarErrorKind,
    ExtractionDecision,
};
use sevenz_rust2::{
    ArchiveReader as SevenZArchiveReader, EntryDecision, Error as SevenZError, Password,
};
use std::{
    cell::RefCell,
    cmp::Ordering,
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering as AtomicOrdering},
};

const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif"];
const MAX_ARCHIVE_ENTRY_BYTES: u64 = 128 * 1024 * 1024;
const MAX_ARCHIVE_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 20_000;
const MAX_COMIC_INFO_BYTES: u64 = 1024 * 1024;
const MAX_7Z_MEM_LIMIT_KB: usize = 512 * 1024; // 512 MiB dictionary cap
const ARCHIVE_IO_BUF_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComicArchiveKind {
    Cbz,
    Cbt,
    Cbr,
    Cb7,
}

/// Fast header-only + page-1 inspection result for `.cbr` and `.cb7` archives,
/// avoiding full disk extraction when adding books to the library.
pub struct InspectedComicArchive {
    pub entries: Vec<String>,
    pub comic_info_xml: Option<String>,
    pub first_image_bytes: Option<Vec<u8>>,
    pub is_solid: bool,
}

/// Detect comic archive format for `.cbz`, `.cbt`, `.cbr`, and `.cb7` files.
/// Sniffs archive magic bytes first so misnamed archives (e.g. a ZIP saved as `.cbr`
/// or a RAR saved as `.cbz`) still open seamlessly with the right pure-Rust decoder.
pub fn detect_comic_archive_kind(path: &Path) -> Option<ComicArchiveKind> {
    if !path.is_file() {
        return None;
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let by_ext = match ext.as_str() {
        "cbz" => ComicArchiveKind::Cbz,
        "cbt" => ComicArchiveKind::Cbt,
        "cbr" => ComicArchiveKind::Cbr,
        "cb7" => ComicArchiveKind::Cb7,
        _ => return None,
    };

    if let Some(by_magic) = sniff_archive_magic(path) {
        return Some(by_magic);
    }
    Some(by_ext)
}

fn sniff_archive_magic(path: &Path) -> Option<ComicArchiveKind> {
    let mut file = File::open(path).ok()?;
    let mut head = [0u8; 512];
    let n = file.read(&mut head).ok()?;
    let slice = &head[..n];

    // 7-Zip signature: 37 7A BC AF 27 1C
    if slice.len() >= 6 && slice[..6] == [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C] {
        return Some(ComicArchiveKind::Cb7);
    }
    // RAR 1.5–4.x ("Rar!\x1A\x07\x00"), RAR 5+ ("Rar!\x1A\x07\x01\x00"), or legacy RAR 1.3 ("RE~^")
    if (slice.len() >= 7 && slice[..6] == [b'R', b'a', b'r', b'!', 0x1A, 0x07])
        || (slice.len() >= 4 && slice[..4] == [0x52, 0x45, 0x7E, 0x5E])
    {
        return Some(ComicArchiveKind::Cbr);
    }
    // ZIP signature: PK\x03\x04 (local header), PK\x05\x06 (empty EOCD), PK\x07\x08 (spanned)
    if slice.len() >= 4
        && slice[0] == b'P'
        && slice[1] == b'K'
        && matches!(
            (slice[2], slice[3]),
            (0x03, 0x04) | (0x05, 0x06) | (0x07, 0x08)
        )
    {
        return Some(ComicArchiveKind::Cbz);
    }
    // POSIX USTAR TAR magic at byte offset 257
    if slice.len() >= 263 && &slice[257..262] == b"ustar" {
        return Some(ComicArchiveKind::Cbt);
    }
    None
}

pub fn is_supported_comic_archive(path: &Path) -> bool {
    detect_comic_archive_kind(path).is_some()
}

fn is_comic_info_name(name: &str) -> bool {
    name.rsplit(['/', '\\'])
        .next()
        .is_some_and(|base| base.eq_ignore_ascii_case("ComicInfo.xml"))
}

fn is_supported_image_name(name: &str) -> bool {
    if name.ends_with('/') || name.ends_with('\\') {
        return false;
    }
    if safe_relative_archive_path(name).is_none() {
        return false;
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    ext.as_deref()
        .is_some_and(|e| IMAGE_EXTENSIONS.contains(&e))
}

/// Sanitize an untrusted archive member name into a safe relative `PathBuf`.
/// Rejects absolute paths, Windows drive prefixes, `..` traversal, NUL bytes,
/// hidden dotfiles, and macOS `__MACOSX` resource forks.
pub(crate) fn safe_relative_archive_path(raw_name: &str) -> Option<PathBuf> {
    if raw_name.is_empty() || raw_name.contains('\0') {
        return None;
    }
    let normalized = raw_name.replace('\\', "/");
    if normalized.starts_with('/') || normalized.ends_with('/') {
        return None;
    }
    let mut clean = PathBuf::new();
    for segment in normalized.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".."
            || segment.starts_with('.')
            || segment == "__MACOSX"
            || segment.contains(':')
        {
            return None;
        }
        clean.push(segment);
    }
    if clean.as_os_str().is_empty() {
        return None;
    }
    if clean
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return None;
    }
    Some(clean)
}

fn canonical_archive_key(rel: &Path) -> String {
    rel.to_string_lossy().replace('\\', "/")
}

fn is_wanted_comic_entry(raw_name: &str) -> Option<(PathBuf, bool)> {
    let rel = safe_relative_archive_path(raw_name)?;
    let key = canonical_archive_key(&rel);
    if is_comic_info_name(&key) {
        return Some((rel, false));
    }
    let ext = rel
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if ext
        .as_deref()
        .is_some_and(|e| IMAGE_EXTENSIONS.contains(&e))
    {
        return Some((rel, true));
    }
    None
}

/// Zero-allocation natural comparator for archive paths and filenames.
/// Normalizes `\` to `/` inline, compares runs of ASCII digits numerically, and
/// orders digit runs before non-digit text (matching `NatPart::Num < NatPart::Text`).
pub(crate) fn natural_cmp_path(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut ai = 0usize;
    let mut bi = 0usize;

    loop {
        match (ai < ab.len(), bi < bb.len()) {
            (false, false) => return Ordering::Equal,
            (false, true) => return Ordering::Less,
            (true, false) => return Ordering::Greater,
            (true, true) => {}
        }

        let a_is_digit = ab[ai].is_ascii_digit();
        let b_is_digit = bb[bi].is_ascii_digit();
        match (a_is_digit, b_is_digit) {
            (true, true) => {
                let a_start = ai;
                while ai < ab.len() && ab[ai].is_ascii_digit() {
                    ai += 1;
                }
                let b_start = bi;
                while bi < bb.len() && bb[bi].is_ascii_digit() {
                    bi += 1;
                }
                let a_digits = &ab[a_start..ai];
                let b_digits = &bb[b_start..bi];
                let a_nz = a_digits
                    .iter()
                    .position(|&c| c != b'0')
                    .map_or(&[][..], |p| &a_digits[p..]);
                let b_nz = b_digits
                    .iter()
                    .position(|&c| c != b'0')
                    .map_or(&[][..], |p| &b_digits[p..]);
                let ord = a_nz.len().cmp(&b_nz.len()).then_with(|| a_nz.cmp(b_nz));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            (false, false) => {
                // Fast ASCII path (almost all comic filenames); Unicode fallback for non-ASCII.
                if ab[ai] < 0x80 && bb[bi] < 0x80 {
                    let ac = if ab[ai] == b'\\' {
                        b'/'
                    } else {
                        ab[ai].to_ascii_lowercase()
                    };
                    let bc = if bb[bi] == b'\\' {
                        b'/'
                    } else {
                        bb[bi].to_ascii_lowercase()
                    };
                    ai += 1;
                    bi += 1;
                    let ord = ac.cmp(&bc);
                    if ord != Ordering::Equal {
                        return ord;
                    }
                } else {
                    let ac = a[ai..].chars().next().unwrap();
                    let bc = b[bi..].chars().next().unwrap();
                    ai += ac.len_utf8();
                    bi += bc.len_utf8();
                    let ac = if ac == '\\' { '/' } else { ac };
                    let bc = if bc == '\\' { '/' } else { bc };
                    let ord = ac.to_lowercase().cmp(bc.to_lowercase());
                    if ord != Ordering::Equal {
                        return ord;
                    }
                }
            }
        }
    }
}

fn natural_cmp(a: &str, b: &str) -> Ordering {
    natural_cmp_path(a, b)
}

// ============================================================================
// Pure-Rust USTAR / GNU LongLink TAR Reader (.cbt)
// ============================================================================

struct TarEntrySpan {
    name: String,
    offset: u64,
    size: u64,
}

/// Pre-scanned O(1)-lookup index of a `.cbt` TAR archive so multi-threaded readers
/// and mergers seek directly to each entry instead of re-scanning all TAR headers per page.
pub(crate) struct CbtArchiveIndex {
    spans: HashMap<String, (u64, u64)>,
}

impl CbtArchiveIndex {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let entries = scan_tar_entries(path)?;
        let mut spans = HashMap::with_capacity(entries.len());
        for e in entries {
            spans.entry(e.name).or_insert((e.offset, e.size));
        }
        Ok(Self { spans })
    }

    pub(crate) fn entry_span(&self, entry_name: &str) -> Option<(u64, u64)> {
        self.spans.get(entry_name).copied()
    }

    pub(crate) fn entry_size(&self, entry_name: &str) -> Option<u64> {
        self.spans.get(entry_name).map(|&(_, size)| size)
    }

    pub(crate) fn read_entry_with_file(
        &self,
        file: &mut File,
        entry_name: &str,
    ) -> Result<Vec<u8>> {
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

    pub(crate) fn image_entries(&self) -> Result<Vec<String>> {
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

    pub(crate) fn read_comic_info_with_file(&self, file: &mut File) -> Option<String> {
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

#[cfg_attr(not(test), allow(dead_code))]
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

#[cfg_attr(not(test), allow(dead_code))]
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

#[cfg_attr(not(test), allow(dead_code))]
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

// ============================================================================
// Pure-Rust In-Process RAR (.cbr, RAR 1.3–5) & 7-Zip (.cb7) Support
// Zero external binaries — streaming extraction, early-stop inspection,
// legacy CJK name decoding, and strict path-traversal / bomb safety caps.
// ============================================================================

fn rar_base_options() -> ArchiveReadOptions<'static> {
    ArchiveReadOptions::new()
        .with_max_header_count((MAX_ARCHIVE_ENTRIES as u64).saturating_mul(4))
        .with_max_member_output_bytes(MAX_ARCHIVE_ENTRY_BYTES)
        .with_max_total_output_bytes(MAX_ARCHIVE_TOTAL_BYTES)
        .with_solid_skip_budget(MAX_ARCHIVE_TOTAL_BYTES)
}

fn map_rar_error(err: rars::Error, action: &str) -> anyhow::Error {
    match err.kind() {
        RarErrorKind::PasswordRequired | RarErrorKind::BadPassword => {
            anyhow::anyhow!("Password-protected .cbr archives are not supported.")
        }
        RarErrorKind::UnsupportedFeature => {
            let msg = err.to_string();
            if msg.to_ascii_lowercase().contains("encrypt") {
                anyhow::anyhow!("Password-protected .cbr archives are not supported.")
            } else {
                anyhow::anyhow!("Couldn't {action} this .cbr archive: {err}")
            }
        }
        _ => anyhow::anyhow!("Couldn't {action} this .cbr archive: {err}"),
    }
}

fn map_sevenz_error(err: SevenZError, action: &str) -> anyhow::Error {
    match err {
        SevenZError::PasswordRequired | SevenZError::MaybeBadPassword(_) => {
            anyhow::anyhow!("Password-protected .cb7 archives are not supported.")
        }
        SevenZError::Unsupported(ref msg) if msg.to_ascii_lowercase().contains("aes") => {
            anyhow::anyhow!("Password-protected .cb7 archives are not supported.")
        }
        other => anyhow::anyhow!("Couldn't {action} this .cb7 archive: {other}"),
    }
}

fn decode_rar_member_name(
    member: &rars::ArchiveMember,
    legacy_enc: Option<rars::filename::LegacyNameEncoding>,
) -> String {
    member
        .decoded_name(legacy_enc)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_else(|_| member.meta.name_lossy())
}

fn is_rar_non_regular_member(member: &rars::ArchiveMember) -> bool {
    if member.meta.is_directory || member.meta.is_redirection {
        return true;
    }
    // Legacy RAR 2.0–4.x (and Unix-attributed RAR5) store symlinks in POSIX mode bits (S_IFLNK = 0o120000)
    matches!(member.meta.attr_source(), rars::AttrSource::Unix)
        && (member.meta.file_attr & 0o170000) == 0o120000
}

fn is_sevenz_non_regular_entry(entry: &sevenz_rust2::ArchiveEntry) -> bool {
    if entry.is_directory || entry.is_anti_item || !entry.has_stream {
        return true;
    }
    // 7-Zip stores Unix mode bits in the high 16 bits of windows_attributes when created on POSIX
    if entry.has_windows_attributes {
        let unix_mode = (entry.windows_attributes >> 16) & 0o170000;
        if unix_mode == 0o120000 {
            return true;
        }
    }
    false
}

struct CollectSlotWriter<T> {
    buf: Vec<u8>,
    max_bytes: u64,
    slot: Rc<RefCell<Option<T>>>,
    wrap: fn(Vec<u8>) -> T,
    emitted: bool,
}

impl<T> Write for CollectSlotWriter<T> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let next_len = (self.buf.len() as u64).saturating_add(data.len() as u64);
        if next_len > self.max_bytes {
            return Err(io::Error::other("Archive entry exceeds safe size limit"));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.emitted {
            self.emitted = true;
            let data = std::mem::take(&mut self.buf);
            *self.slot.borrow_mut() = Some((self.wrap)(data));
        }
        Ok(())
    }
}

type PendingStreamPageSlot = Rc<RefCell<Option<(usize, String, Vec<u8>)>>>;

struct StreamSlotWriter {
    buf: Vec<u8>,
    max_bytes: u64,
    page_idx: usize,
    key: String,
    slot: PendingStreamPageSlot,
    emitted: bool,
}

impl Write for StreamSlotWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let next_len = (self.buf.len() as u64).saturating_add(data.len() as u64);
        if next_len > self.max_bytes {
            return Err(io::Error::other("Archive entry exceeds safe size limit"));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.emitted {
            self.emitted = true;
            let data = std::mem::take(&mut self.buf);
            let key = std::mem::take(&mut self.key);
            *self.slot.borrow_mut() = Some((self.page_idx, key, data));
        }
        Ok(())
    }
}

struct MapSlotWriter {
    buf: Vec<u8>,
    max_bytes: u64,
    key: String,
    map: Rc<RefCell<HashMap<String, Vec<u8>>>>,
    emitted: bool,
}

impl Write for MapSlotWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let next_len = (self.buf.len() as u64).saturating_add(data.len() as u64);
        if next_len > self.max_bytes {
            return Err(io::Error::other("Archive entry exceeds safe size limit"));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.emitted {
            self.emitted = true;
            let data = std::mem::take(&mut self.buf);
            let key = std::mem::take(&mut self.key);
            self.map.borrow_mut().insert(key, data);
        }
        Ok(())
    }
}

#[inline]
fn rar_skip_decision(is_solid: bool, member: &rars::ArchiveMember) -> ExtractionDecision {
    if is_solid && !member.meta.is_directory && !member.meta.is_redirection {
        ExtractionDecision::Extract(Box::new(io::sink()))
    } else {
        ExtractionDecision::Skip
    }
}

fn copy_bounded_with_buf<R: Read + ?Sized, W: Write>(
    reader: &mut R,
    writer: &mut W,
    max_bytes: u64,
    buf: &mut [u8],
    cancel: Option<&AtomicBool>,
) -> io::Result<u64> {
    let limit = max_bytes.saturating_add(1);
    let mut total = 0u64;
    while total < limit {
        if is_cancelled(cancel) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                crate::engine::images::CANCELLED_ERROR_MARKER,
            ));
        }
        let remaining = (limit - total) as usize;
        let to_read = remaining.min(buf.len());
        let n = reader.read(&mut buf[..to_read])?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
        total = total.saturating_add(n as u64);
    }
    Ok(total)
}

fn read_bounded_vec_cancellable<R: Read + ?Sized>(
    reader: &mut R,
    size_hint: u64,
    max_bytes: u64,
    scratch: &mut [u8],
    cancel: Option<&AtomicBool>,
    stop_flag: Option<&AtomicBool>,
) -> io::Result<Option<Vec<u8>>> {
    let cap = (size_hint as usize)
        .min(max_bytes as usize)
        .min(8 * 1024 * 1024);
    let mut out = Vec::with_capacity(cap);
    let limit = max_bytes.saturating_add(1);
    let mut total = 0u64;
    while total < limit {
        if is_cancelled(cancel) || stop_flag.is_some_and(|flag| flag.load(AtomicOrdering::Relaxed))
        {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                crate::engine::images::CANCELLED_ERROR_MARKER,
            ));
        }
        let remaining = (limit - total) as usize;
        let to_read = remaining.min(scratch.len());
        let n = reader.read(&mut scratch[..to_read])?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Ok(None);
        }
        out.extend_from_slice(&scratch[..n]);
    }
    Ok(Some(out))
}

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
pub(crate) fn read_cbr_or_cb7_sample_pages(path: &Path, keys: &[&str]) -> HashMap<String, Vec<u8>> {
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
pub(crate) struct PreparedArchiveStream {
    sorted_entries: Vec<String>,
    kept_entries: Vec<String>,
    wanted_pages: HashMap<String, usize>,
    comic_info_key: Option<String>,
    inner: PreparedArchiveInner,
}

impl PreparedArchiveStream {
    pub(crate) fn open(
        archive_path: &Path,
        trim_leading: usize,
        trim_trailing: usize,
    ) -> Result<Self> {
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

    pub(crate) fn kept_entries(&self) -> &[String] {
        &self.kept_entries
    }

    pub(crate) fn raw_total_pages(&self) -> usize {
        self.sorted_entries.len()
    }

    /// Stream each kept `(page_idx, rel_path, raw_bytes)` into `on_entry` in a single pass
    /// without touching temp files on disk, returning `(sorted_entries, comic_info_xml)`.
    pub(crate) fn stream_pages_cancellable<F>(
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
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn stream_cbr_or_cb7_pages_cancellable<F>(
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

/// Streaming pure-Rust extractor for `.cbr` (RAR 1.3–5) and `.cb7` (7-Zip) archives with
/// granular per-file progress reporting, strict path-traversal protection, symlink
/// blocking, and decompression-bomb limits.
pub fn extract_cbr_or_cb7_to_dir_with_progress<F>(
    archive_path: &Path,
    dest_dir: &Path,
    on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(usize, usize),
{
    extract_cbr_or_cb7_to_dir_with_progress_cancellable(archive_path, dest_dir, None, on_progress)
}

/// Cancellable variant of [`extract_cbr_or_cb7_to_dir_with_progress`].
pub fn extract_cbr_or_cb7_to_dir_with_progress_cancellable<F>(
    archive_path: &Path,
    dest_dir: &Path,
    cancel: Option<&AtomicBool>,
    on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(usize, usize),
{
    check_cancelled(cancel)?;
    let kind = detect_comic_archive_kind(archive_path)
        .filter(|k| matches!(k, ComicArchiveKind::Cbr | ComicArchiveKind::Cb7))
        .ok_or_else(|| anyhow::anyhow!("Expected a .cbr or .cb7 comic archive."))?;
    fs::create_dir_all(dest_dir)?;

    match kind {
        ComicArchiveKind::Cbr => extract_cbr_to_dir(archive_path, dest_dir, cancel, on_progress)?,
        ComicArchiveKind::Cb7 => extract_cb7_to_dir(archive_path, dest_dir, cancel, on_progress)?,
        _ => bail!("Expected a .cbr or .cb7 comic archive."),
    }

    check_cancelled(cancel)?;
    verify_extracted_tree_safe(dest_dir)?;
    Ok(dest_dir.to_path_buf())
}

fn extract_cbr_to_dir<F>(
    archive_path: &Path,
    dest_dir: &Path,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<()>
where
    F: FnMut(usize, usize),
{
    check_cancelled(cancel)?;
    let opts = rar_base_options();
    let archive = RarArchiveReader::read_path_with_options(archive_path, opts)
        .map_err(|e| map_rar_error(e, "open"))?;
    let legacy_enc = archive.detect_legacy_name_encoding();

    // Header-only pre-scan to validate archive safety & count extractable files for progress
    let mut expected_keys = HashSet::new();
    let mut image_count = 0usize;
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
        if expected_keys.insert(key) && is_img {
            image_count += 1;
        }
    }

    if image_count == 0 {
        bail!("No supported images found in that CBR comic archive.");
    }
    if image_count > MAX_ARCHIVE_ENTRIES {
        bail!("That CBR comic archive has more than {MAX_ARCHIVE_ENTRIES} pages.");
    }

    let total_wanted = expected_keys.len();
    let mut remaining_wanted = total_wanted;
    let mut extracted_count = 0usize;
    let mut written_keys = HashSet::with_capacity(total_wanted);
    let mut created_dirs: HashSet<PathBuf> = HashSet::new();

    let extract_res = archive.extract_with_control(opts, |member| {
        if is_cancelled(cancel) || remaining_wanted == 0 {
            return Ok(ExtractionDecision::Stop);
        }
        if is_rar_non_regular_member(member) {
            return Ok(rar_skip_decision(is_solid, member));
        }
        let decoded = decode_rar_member_name(member, legacy_enc);
        let Some((rel, is_img)) = is_wanted_comic_entry(&decoded) else {
            return Ok(rar_skip_decision(is_solid, member));
        };
        if !is_img && member.meta.unpacked_size > MAX_COMIC_INFO_BYTES {
            return Ok(rar_skip_decision(is_solid, member));
        }
        let key = canonical_archive_key(&rel);
        if !written_keys.insert(key) {
            return Ok(rar_skip_decision(is_solid, member));
        }
        let target = dest_dir.join(&rel);
        if let Some(parent) = target.parent()
            && created_dirs.insert(parent.to_path_buf())
        {
            fs::create_dir_all(parent)?;
        }
        let file = File::create(&target)?;
        extracted_count += 1;
        remaining_wanted = remaining_wanted.saturating_sub(1);
        on_progress(extracted_count, total_wanted);
        Ok(ExtractionDecision::Extract(Box::new(
            BufWriter::with_capacity(ARCHIVE_IO_BUF_BYTES, file),
        )))
    });

    check_cancelled(cancel)?;
    extract_res.map_err(|e| map_rar_error(e, "unpack"))?;
    Ok(())
}

fn extract_cb7_to_dir<F>(
    archive_path: &Path,
    dest_dir: &Path,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<()>
where
    F: FnMut(usize, usize),
{
    check_cancelled(cancel)?;
    let file = File::open(archive_path)
        .with_context(|| format!("Couldn't open CB7 archive {}", archive_path.display()))?;
    let buffered = BufReader::with_capacity(ARCHIVE_IO_BUF_BYTES, file);
    let mut reader = SevenZArchiveReader::new_with_memory_limit(
        buffered,
        Password::empty(),
        MAX_7Z_MEM_LIMIT_KB,
    )
    .map_err(|e| map_sevenz_error(e, "open"))?;

    let mut expected_keys = HashSet::new();
    let mut image_count = 0usize;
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
        if expected_keys.insert(key) && is_img {
            image_count += 1;
        }
    }

    if image_count == 0 {
        bail!("No supported images found in that CB7 comic archive.");
    }
    if image_count > MAX_ARCHIVE_ENTRIES {
        bail!("That CB7 comic archive has more than {MAX_ARCHIVE_ENTRIES} pages.");
    }

    let total_wanted = expected_keys.len();
    let mut remaining_wanted = total_wanted;
    let mut extracted_count = 0usize;
    let mut total_written = 0u64;
    let mut written_keys = HashSet::with_capacity(total_wanted);
    let mut created_dirs: HashSet<PathBuf> = HashSet::new();
    let mut copy_buf = vec![0u8; ARCHIVE_IO_BUF_BYTES];

    let extract_res = reader.for_each_entries_with_decision(|entry, data_reader| {
        if is_cancelled(cancel) || remaining_wanted == 0 {
            return Ok(EntryDecision::Stop);
        }
        if is_sevenz_non_regular_entry(entry) {
            return Ok(EntryDecision::Continue);
        }
        let Some((rel, is_img)) = is_wanted_comic_entry(&entry.name) else {
            return Ok(EntryDecision::Continue);
        };
        let max_bytes = if is_img {
            MAX_ARCHIVE_ENTRY_BYTES
        } else {
            MAX_COMIC_INFO_BYTES
        };
        if entry.size > max_bytes {
            return Err(SevenZError::Other(
                format!("CB7 entry '{}' exceeds safe size limit", entry.name).into(),
            ));
        }
        let key = canonical_archive_key(&rel);
        if !written_keys.insert(key) {
            return Ok(EntryDecision::Continue);
        }
        let target = dest_dir.join(&rel);
        if let Some(parent) = target.parent()
            && created_dirs.insert(parent.to_path_buf())
        {
            fs::create_dir_all(parent)?;
        }
        let mut out = BufWriter::with_capacity(ARCHIVE_IO_BUF_BYTES, File::create(&target)?);
        let copied =
            match copy_bounded_with_buf(data_reader, &mut out, max_bytes, &mut copy_buf, cancel) {
                Ok(n) => n,
                Err(err) => {
                    drop(out);
                    let _ = fs::remove_file(&target);
                    return Err(err.into());
                }
            };
        out.flush()?;
        if copied > max_bytes {
            drop(out);
            let _ = fs::remove_file(&target);
            return Err(SevenZError::Other(
                format!("CB7 entry '{}' exceeded declared size limit", entry.name).into(),
            ));
        }
        total_written = total_written.saturating_add(copied);
        if total_written > MAX_ARCHIVE_TOTAL_BYTES {
            return Err(SevenZError::TotalSizeLimitExceeded {
                max: MAX_ARCHIVE_TOTAL_BYTES,
                actual: total_written,
            });
        }
        extracted_count += 1;
        remaining_wanted = remaining_wanted.saturating_sub(1);
        on_progress(extracted_count, total_wanted);
        if remaining_wanted == 0 || is_cancelled(cancel) {
            Ok(EntryDecision::Stop)
        } else {
            Ok(EntryDecision::Continue)
        }
    });

    check_cancelled(cancel)?;
    extract_res.map_err(|e| map_sevenz_error(e, "unpack"))?;
    Ok(())
}

fn verify_extracted_tree_safe(root: &Path) -> Result<()> {
    let canonical_root = root.canonicalize()?;
    let mut stack = vec![canonical_root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                let _ = fs::remove_file(&path);
                continue;
            }
            let canon = path.canonicalize()?;
            if !canon.starts_with(&canonical_root) {
                bail!("Comic archive attempted path traversal outside extraction directory.");
            }
            if meta.is_dir() {
                stack.push(canon);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn append_tar_file(out: &mut Vec<u8>, name: &str, data: &[u8]) {
        let mut hdr = [0u8; 512];
        let name_bytes = name.as_bytes();
        hdr[..name_bytes.len().min(100)].copy_from_slice(&name_bytes[..name_bytes.len().min(100)]);
        hdr[100..107].copy_from_slice(b"0000644");
        let size_octal = format!("{:011o}", data.len());
        hdr[124..135].copy_from_slice(size_octal.as_bytes());
        hdr[136..147].copy_from_slice(b"00000000000");
        hdr[148..156].fill(b' ');
        hdr[156] = b'0';
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let cksum: u32 = hdr.iter().map(|&b| b as u32).sum();
        let cksum_str = format!("{cksum:06o}\0 ");
        hdr[148..156].copy_from_slice(cksum_str.as_bytes());
        out.extend_from_slice(&hdr);
        out.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        out.resize(out.len() + pad, 0);
    }

    fn sample_jpeg_bytes(r: u8, g: u8, b: u8) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(160, 240, image::Rgb([r, g, b]));
        let mut buf = Vec::new();
        img.write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Jpeg)
            .unwrap();
        buf
    }

    #[test]
    fn cbt_tar_reader_lists_sorts_reads_and_extracts_comic_info() {
        let dir = std::env::temp_dir().join(format!("kindle-thing-cbt-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let cbt_path = dir.join("sample.cbt");

        let mut tar = Vec::new();
        append_tar_file(&mut tar, "ch1/page10.jpg", b"IMG10");
        append_tar_file(&mut tar, "ch1/page2.jpg", b"IMG2");
        append_tar_file(&mut tar, "__MACOSX/._page1.jpg", b"JUNK");
        append_tar_file(
            &mut tar,
            "ComicInfo.xml",
            b"<ComicInfo><Manga>Yes</Manga><Publisher>TestPub</Publisher></ComicInfo>",
        );
        tar.resize(tar.len() + 1024, 0);
        let mut f = File::create(&cbt_path).unwrap();
        f.write_all(&tar).unwrap();

        assert_eq!(
            detect_comic_archive_kind(&cbt_path),
            Some(ComicArchiveKind::Cbt)
        );
        let entries = list_cbt_image_entries(&cbt_path).unwrap();
        assert_eq!(entries, vec!["ch1/page2.jpg", "ch1/page10.jpg"]);
        assert_eq!(read_cbt_entry(&cbt_path, "ch1/page2.jpg").unwrap(), b"IMG2");
        assert_eq!(
            read_cbt_entry(&cbt_path, "ch1/page10.jpg").unwrap(),
            b"IMG10"
        );
        let xml = read_cbt_comic_info(&cbt_path).unwrap();
        assert!(xml.contains("<Publisher>TestPub</Publisher>"));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cbt_handles_gnu_longlink_paths_rejects_traversal_and_empty_archives() {
        let dir =
            std::env::temp_dir().join(format!("kindle-thing-cbt-edge-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let cbt_path = dir.join("long.cbt");

        let long_name = "very_long_series_folder_name_0123456789/sub_chapter_directory_0123456789/even_deeper_folder_0123456789/page_001.jpg".to_string();
        assert!(long_name.len() > 100);

        // Emit a GNU LongLink ('L') header followed by the file header, plus a traversal & non-image entry
        let mut tar = Vec::new();
        {
            let mut l_hdr = [0u8; 512];
            l_hdr[..13].copy_from_slice(b"././@LongLink");
            l_hdr[100..107].copy_from_slice(b"0000644");
            let mut long_bytes = long_name.as_bytes().to_vec();
            long_bytes.push(0);
            let sz = format!("{:011o}", long_bytes.len());
            l_hdr[124..135].copy_from_slice(sz.as_bytes());
            l_hdr[136..147].copy_from_slice(b"00000000000");
            l_hdr[148..156].fill(b' ');
            l_hdr[156] = b'L';
            l_hdr[257..263].copy_from_slice(b"ustar\0");
            l_hdr[263..265].copy_from_slice(b"00");
            let cksum: u32 = l_hdr.iter().map(|&b| b as u32).sum();
            l_hdr[148..156].copy_from_slice(format!("{cksum:06o}\0 ").as_bytes());
            tar.extend_from_slice(&l_hdr);
            tar.extend_from_slice(&long_bytes);
            let pad = (512 - (long_bytes.len() % 512)) % 512;
            tar.resize(tar.len() + pad, 0);
        }
        append_tar_file(&mut tar, "truncated_placeholder.jpg", b"LONG_IMG");
        append_tar_file(&mut tar, "../../escape.jpg", b"EVIL");
        append_tar_file(&mut tar, "notes.txt", b"not an image");
        tar.resize(tar.len() + 1024, 0);
        fs::write(&cbt_path, &tar).unwrap();

        let entries = list_cbt_image_entries(&cbt_path).unwrap();
        assert_eq!(entries, vec![long_name.clone()]);
        assert_eq!(read_cbt_entry(&cbt_path, &long_name).unwrap(), b"LONG_IMG");

        // Empty tar with no images must fail cleanly
        let empty_cbt = dir.join("empty.cbt");
        fs::write(&empty_cbt, vec![0u8; 1024]).unwrap();
        assert!(list_cbt_image_entries(&empty_cbt).is_err());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn native_cbr_rar5_solid_and_rar4_inspect_and_extract_safely() {
        let dir =
            std::env::temp_dir().join(format!("kindle-thing-cbr-native-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let p1 = sample_jpeg_bytes(220, 40, 40);
        let p2 = sample_jpeg_bytes(40, 200, 60);
        let p10 = sample_jpeg_bytes(40, 60, 220);
        let comic_xml =
            b"<ComicInfo><Writer>Kazuo Umezu</Writer><Manga>YesAndRightToLeft</Manga></ComicInfo>";

        // Test BOTH RAR5 (solid + compressed) AND legacy RAR4 (compressed)
        for (label, ver, solid) in [
            ("rar5-solid.cbr", rars::ArchiveVersion::Rar50, true),
            ("rar4-legacy.cbr", rars::ArchiveVersion::Rar29, false),
        ] {
            let cbr_path = dir.join(label);
            let mut builder = rars::Builder::new(ver)
                .compression_level(Some(3))
                .solid(solid);
            builder
                .add_bytes(b"ch1/page10.jpg".to_vec(), p10.clone(), None, None)
                .unwrap();
            builder
                .add_bytes(b"ch1/page2.jpg".to_vec(), p2.clone(), None, None)
                .unwrap();
            builder
                .add_bytes(b"ch1/page1.jpg".to_vec(), p1.clone(), None, None)
                .unwrap();
            builder
                .add_bytes(b"ComicInfo.xml".to_vec(), comic_xml.to_vec(), None, None)
                .unwrap();
            builder
                .add_unix_symlink(
                    b"ch1/escape_link.jpg".to_vec(),
                    b"/etc/passwd".to_vec(),
                    false,
                    None,
                    None,
                )
                .unwrap();
            builder
                .add_bytes(b"notes.txt".to_vec(), b"junk".to_vec(), None, None)
                .unwrap();
            builder
                .add_bytes(
                    b"__MACOSX/._page1.jpg".to_vec(),
                    b"MAC".to_vec(),
                    None,
                    None,
                )
                .unwrap();
            builder.write_to_path(&cbr_path, None).unwrap();

            assert_eq!(
                detect_comic_archive_kind(&cbr_path),
                Some(ComicArchiveKind::Cbr)
            );

            // Fast inspection reads headers + cover + ComicInfo without unpacking to disk
            let inspected = inspect_cbr_or_cb7(&cbr_path).unwrap();
            assert_eq!(
                inspected.entries,
                vec!["ch1/page1.jpg", "ch1/page2.jpg", "ch1/page10.jpg"]
            );
            assert_eq!(inspected.first_image_bytes.as_deref(), Some(p1.as_slice()));
            assert!(
                inspected
                    .comic_info_xml
                    .as_deref()
                    .unwrap()
                    .contains("Kazuo Umezu")
            );
            assert_eq!(inspected.is_solid, solid);

            // Streaming extraction writes ONLY safe comic images + ComicInfo.xml with progress
            let out_dir = dir.join(format!("out-{label}"));
            let mut progress_steps = Vec::new();
            extract_cbr_or_cb7_to_dir_with_progress(&cbr_path, &out_dir, |done, total| {
                progress_steps.push((done, total));
            })
            .unwrap();
            assert_eq!(progress_steps.last().copied(), Some((4, 4)));
            assert_eq!(fs::read(out_dir.join("ch1/page1.jpg")).unwrap(), p1);
            assert_eq!(fs::read(out_dir.join("ch1/page2.jpg")).unwrap(), p2);
            assert_eq!(fs::read(out_dir.join("ch1/page10.jpg")).unwrap(), p10);
            assert!(out_dir.join("ComicInfo.xml").is_file());
            assert!(!out_dir.join("notes.txt").exists());
            assert!(!out_dir.join("ch1/escape_link.jpg").exists());
        }

        // Verify path sanitizer rejects traversal, absolute, drive-letter, NUL, and hidden paths
        for bad in [
            "../../evil.jpg",
            "/etc/passwd.jpg",
            "C:\\windows\\evil.jpg",
            "ch1/bad\0name.jpg",
            ".hidden.jpg",
            "__MACOSX/._001.jpg",
        ] {
            assert!(
                safe_relative_archive_path(bad).is_none(),
                "expected sanitizer to reject {bad:?}"
            );
        }

        // Corrupt .cbr must fail cleanly
        let bad_cbr = dir.join("corrupt.cbr");
        fs::write(&bad_cbr, b"definitely not a rar file").unwrap();
        assert!(inspect_cbr_or_cb7(&bad_cbr).is_err());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn native_cb7_lzma2_inspects_extracts_and_magic_sniffs_misnamed_archives() {
        let dir =
            std::env::temp_dir().join(format!("kindle-thing-cb7-native-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let p1 = sample_jpeg_bytes(200, 120, 40);
        let p2 = sample_jpeg_bytes(40, 120, 200);
        let comic_xml =
            b"<ComicInfo><Writer>Naoki Urasawa</Writer><Manga>YesAndRightToLeft</Manga></ComicInfo>";

        let cb7_path = dir.join("monster-vol1.cb7");
        {
            let mut sz = sevenz_rust2::ArchiveWriter::create(&cb7_path).unwrap();
            sz.push_archive_entry(
                sevenz_rust2::ArchiveEntry::new_file("vol1/010.jpg"),
                Some(Cursor::new(&p2)),
            )
            .unwrap();
            sz.push_archive_entry(
                sevenz_rust2::ArchiveEntry::new_file("vol1/002.jpg"),
                Some(Cursor::new(&p1)),
            )
            .unwrap();
            sz.push_archive_entry(
                sevenz_rust2::ArchiveEntry::new_file("ComicInfo.xml"),
                Some(Cursor::new(&comic_xml[..])),
            )
            .unwrap();
            sz.push_archive_entry(
                sevenz_rust2::ArchiveEntry::new_file("../escape.jpg"),
                Some(Cursor::new(&b"EVIL"[..])),
            )
            .unwrap();
            sz.push_archive_entry(
                sevenz_rust2::ArchiveEntry::new_file("readme.txt"),
                Some(Cursor::new(&b"skip me"[..])),
            )
            .unwrap();
            sz.finish().unwrap();
        }

        assert_eq!(
            detect_comic_archive_kind(&cb7_path),
            Some(ComicArchiveKind::Cb7)
        );

        let inspected = inspect_cbr_or_cb7(&cb7_path).unwrap();
        assert_eq!(inspected.entries, vec!["vol1/002.jpg", "vol1/010.jpg"]);
        assert_eq!(inspected.first_image_bytes.as_deref(), Some(p1.as_slice()));
        assert!(
            inspected
                .comic_info_xml
                .as_deref()
                .unwrap()
                .contains("Naoki Urasawa")
        );

        let out_dir = dir.join("out-cb7");
        let mut steps = Vec::new();
        extract_cbr_or_cb7_to_dir_with_progress(&cb7_path, &out_dir, |done, total| {
            steps.push((done, total));
        })
        .unwrap();
        assert_eq!(steps.last().copied(), Some((3, 3)));
        assert_eq!(fs::read(out_dir.join("vol1/002.jpg")).unwrap(), p1);
        assert_eq!(fs::read(out_dir.join("vol1/010.jpg")).unwrap(), p2);
        assert!(out_dir.join("ComicInfo.xml").is_file());
        assert!(!out_dir.join("readme.txt").exists());
        assert!(!dir.join("escape.jpg").exists());

        // Misnamed archive sniffing: a real 7z file renamed with `.cbr` extension is detected as Cb7!
        let misnamed = dir.join("actually-7z.cbr");
        fs::copy(&cb7_path, &misnamed).unwrap();
        assert_eq!(
            detect_comic_archive_kind(&misnamed),
            Some(ComicArchiveKind::Cb7)
        );
        assert_eq!(
            inspect_cbr_or_cb7(&misnamed).unwrap().entries,
            vec!["vol1/002.jpg", "vol1/010.jpg"]
        );

        // Real ZIP renamed `.cbr` is detected as Cbz!
        let zip_as_cbr = dir.join("actually-zip.cbr");
        {
            let mut zw = zip::ZipWriter::new(File::create(&zip_as_cbr).unwrap());
            zw.start_file("001.jpg", zip::write::SimpleFileOptions::default())
                .unwrap();
            zw.write_all(&p1).unwrap();
            zw.finish().unwrap();
        }
        assert_eq!(
            detect_comic_archive_kind(&zip_as_cbr),
            Some(ComicArchiveKind::Cbz)
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn natural_cmp_path_and_cbt_index_match_direct_readers() {
        use std::cmp::Ordering;

        let mut paths = vec![
            "ch2\\page10.jpg",
            "ch10/page1.jpg",
            "ch2/page2.jpg",
            "ch2/page02.jpg",
            "ch1/page1.jpg",
        ];
        paths.sort_by(|a, b| natural_cmp_path(a, b));
        assert_eq!(
            paths,
            vec![
                "ch1/page1.jpg",
                "ch2/page2.jpg",
                "ch2/page02.jpg",
                "ch2\\page10.jpg",
                "ch10/page1.jpg",
            ]
        );
        assert_eq!(
            natural_cmp_path("vol1\\001.jpg", "vol1/001.jpg"),
            Ordering::Equal
        );

        // Verify CbtArchiveIndex matches list_cbt_image_entries, read_cbt_entry, and read_cbt_comic_info.
        let dir = std::env::temp_dir().join(format!("kindle-cbt-idx-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let cbt_path = dir.join("indexed.cbt");
        let p1 = b"\xFF\xD8\xFF\xE0page1".to_vec();
        let p2 = b"\xFF\xD8\xFF\xE0page2".to_vec();
        let xml = b"<ComicInfo><Title>Index Test</Title></ComicInfo>".to_vec();
        {
            let mut tar_bytes = Vec::new();
            let push_entry = |out: &mut Vec<u8>, name: &str, data: &[u8]| {
                let mut hdr = [0u8; 512];
                hdr[..name.len()].copy_from_slice(name.as_bytes());
                let size_oct = format!("{:011o}\0", data.len());
                hdr[124..136].copy_from_slice(size_oct.as_bytes());
                hdr[156] = b'0';
                hdr[257..263].copy_from_slice(b"ustar\0");
                hdr[148..156].fill(b' ');
                let csum: u32 = hdr.iter().map(|&b| b as u32).sum();
                let csum_str = format!("{csum:06o}\0 ");
                hdr[148..156].copy_from_slice(csum_str.as_bytes());
                out.extend_from_slice(&hdr);
                out.extend_from_slice(data);
                let pad = (512 - (data.len() % 512)) % 512;
                out.resize(out.len() + pad, 0);
            };
            push_entry(&mut tar_bytes, "vol1/10.jpg", &p2);
            push_entry(&mut tar_bytes, "vol1/2.jpg", &p1);
            push_entry(&mut tar_bytes, "ComicInfo.xml", &xml);
            tar_bytes.resize(tar_bytes.len() + 1024, 0);
            fs::write(&cbt_path, tar_bytes).unwrap();
        }

        let index = CbtArchiveIndex::open(&cbt_path).unwrap();
        let mut file = File::open(&cbt_path).unwrap();
        let indexed_entries = index.image_entries().unwrap();
        assert_eq!(indexed_entries, list_cbt_image_entries(&cbt_path).unwrap());
        for name in &indexed_entries {
            assert_eq!(
                index.read_entry_with_file(&mut file, name).unwrap(),
                read_cbt_entry(&cbt_path, name).unwrap()
            );
        }
        assert_eq!(
            index.read_comic_info_with_file(&mut file),
            read_cbt_comic_info(&cbt_path)
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn streaming_cbr_and_cb7_trim_cancel_and_batch_samples() {
        let dir = std::env::temp_dir().join(format!("kindle-stream-arch-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let p1 = sample_jpeg_bytes(220, 40, 40);
        let p2 = sample_jpeg_bytes(40, 220, 40);
        let p3 = sample_jpeg_bytes(40, 40, 220);
        let p4 = sample_jpeg_bytes(220, 220, 40);
        let xml = b"<ComicInfo><Series>StreamTest</Series></ComicInfo>";

        // Build solid RAR5 .cbr (out-of-order members)
        let cbr_path = dir.join("solid.cbr");
        {
            let mut b = rars::Builder::new(rars::ArchiveVersion::Rar50)
                .compression_level(Some(3))
                .solid(true);
            b.add_bytes(b"ch1/page10.jpg".to_vec(), p4.clone(), None, None)
                .unwrap();
            b.add_bytes(b"ch1/page1.jpg".to_vec(), p1.clone(), None, None)
                .unwrap();
            b.add_bytes(b"ComicInfo.xml".to_vec(), xml.to_vec(), None, None)
                .unwrap();
            b.add_bytes(b"ch1/page3.jpg".to_vec(), p3.clone(), None, None)
                .unwrap();
            b.add_bytes(b"ch1/page2.jpg".to_vec(), p2.clone(), None, None)
                .unwrap();
            b.write_to_path(&cbr_path, None).unwrap();
        }

        // Build LZMA2 .cb7 (out-of-order entries)
        let cb7_path = dir.join("lzma2.cb7");
        {
            let mut sz = sevenz_rust2::ArchiveWriter::create(&cb7_path).unwrap();
            sz.push_archive_entry(
                sevenz_rust2::ArchiveEntry::new_file("ch1/page10.jpg"),
                Some(Cursor::new(&p4)),
            )
            .unwrap();
            sz.push_archive_entry(
                sevenz_rust2::ArchiveEntry::new_file("ch1/page2.jpg"),
                Some(Cursor::new(&p2)),
            )
            .unwrap();
            sz.push_archive_entry(
                sevenz_rust2::ArchiveEntry::new_file("ComicInfo.xml"),
                Some(Cursor::new(&xml[..])),
            )
            .unwrap();
            sz.push_archive_entry(
                sevenz_rust2::ArchiveEntry::new_file("ch1/page1.jpg"),
                Some(Cursor::new(&p1)),
            )
            .unwrap();
            sz.push_archive_entry(
                sevenz_rust2::ArchiveEntry::new_file("ch1/page3.jpg"),
                Some(Cursor::new(&p3)),
            )
            .unwrap();
            sz.finish().unwrap();
        }

        for archive_path in [&cbr_path, &cb7_path] {
            // Batch sample page reader opens archive once and returns all requested keys
            let samples = read_cbr_or_cb7_sample_pages(
                archive_path,
                &["ch1/page1.jpg", "ch1/page3.jpg", "ch1/page10.jpg"],
            );
            assert_eq!(samples.get("ch1/page1.jpg"), Some(&p1));
            assert_eq!(samples.get("ch1/page3.jpg"), Some(&p3));
            assert_eq!(samples.get("ch1/page10.jpg"), Some(&p4));

            // Full streaming pass returns all 4 sorted pages + ComicInfo.xml
            let mut got: Vec<(usize, String, Vec<u8>)> = Vec::new();
            let (sorted, ci) =
                stream_cbr_or_cb7_pages_cancellable(archive_path, 0, 0, None, |idx, rel, bytes| {
                    got.push((idx, rel, bytes));
                    Ok(())
                })
                .unwrap();
            assert_eq!(
                sorted,
                vec![
                    "ch1/page1.jpg",
                    "ch1/page2.jpg",
                    "ch1/page3.jpg",
                    "ch1/page10.jpg"
                ]
            );
            assert!(ci.as_deref().unwrap().contains("StreamTest"));
            got.sort_by_key(|(idx, _, _)| *idx);
            assert_eq!(got.len(), 4);
            assert_eq!(got[0].2, p1);
            assert_eq!(got[1].2, p2);
            assert_eq!(got[2].2, p3);
            assert_eq!(got[3].2, p4);

            // Trimmed streaming pass (trim_leading=1, trim_trailing=1) yields only page2 and page3
            let mut trimmed: Vec<(usize, String, Vec<u8>)> = Vec::new();
            let (_, ci_trim) =
                stream_cbr_or_cb7_pages_cancellable(archive_path, 1, 1, None, |idx, rel, bytes| {
                    trimmed.push((idx, rel, bytes));
                    Ok(())
                })
                .unwrap();
            assert!(ci_trim.as_deref().unwrap().contains("StreamTest"));
            trimmed.sort_by_key(|(idx, _, _)| *idx);
            assert_eq!(trimmed.len(), 2);
            assert_eq!(trimmed[0], (0, "ch1/page2.jpg".to_owned(), p2.clone()));
            assert_eq!(trimmed[1], (1, "ch1/page3.jpg".to_owned(), p3.clone()));

            // Pre-cancelled stream aborts cleanly with CANCELLED_ERROR_MARKER
            let cancelled = AtomicBool::new(true);
            let err = stream_cbr_or_cb7_pages_cancellable(
                archive_path,
                0,
                0,
                Some(&cancelled),
                |_, _, _| Ok(()),
            )
            .unwrap_err()
            .to_string();
            assert!(
                err.contains(crate::engine::images::CANCELLED_ERROR_MARKER),
                "{err}"
            );
        }

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn gif_comic_archive_pages_are_recognized_and_indexed() {
        let dir = std::env::temp_dir().join(format!("kindle-gif-cbt-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let cbt = dir.join("mixed.cbt");
        {
            let mut tar_bytes = Vec::new();
            let push_entry = |out: &mut Vec<u8>, name: &str, data: &[u8]| {
                let mut hdr = [0u8; 512];
                hdr[..name.len()].copy_from_slice(name.as_bytes());
                let size_oct = format!("{:011o}\0", data.len());
                hdr[124..136].copy_from_slice(size_oct.as_bytes());
                hdr[156] = b'0';
                hdr[257..263].copy_from_slice(b"ustar\0");
                hdr[148..156].fill(b' ');
                let csum: u32 = hdr.iter().map(|&b| b as u32).sum();
                let csum_str = format!("{csum:06o}\0 ");
                hdr[148..156].copy_from_slice(csum_str.as_bytes());
                out.extend_from_slice(&hdr);
                out.extend_from_slice(data);
                let pad = (512 - (data.len() % 512)) % 512;
                out.resize(out.len() + pad, 0);
            };
            push_entry(&mut tar_bytes, "01.jpg", &[0xFF, 0xD8, 0xFF, 0xD9]);
            push_entry(
                &mut tar_bytes,
                "02.gif",
                b"GIF89a\x01\x00\x01\x00\x00\x00\x00;",
            );
            tar_bytes.resize(tar_bytes.len() + 1024, 0);
            fs::write(&cbt, tar_bytes).unwrap();
        }
        let idx = CbtArchiveIndex::open(&cbt).unwrap();
        let entries = idx.image_entries().unwrap();
        assert_eq!(entries, vec!["01.jpg", "02.gif"]);
        let _ = fs::remove_dir_all(dir);
    }
}
