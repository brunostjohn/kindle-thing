use anyhow::{Context, Result, bail};
use rars::{
    ArchiveReadOptions, ArchiveReader as RarArchiveReader, ErrorKind as RarErrorKind,
    ExtractionDecision,
};
use sevenz_rust2::{
    ArchiveReader as SevenZArchiveReader, EntryDecision, Error as SevenZError, Password,
};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
};

const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];
const MAX_ARCHIVE_ENTRY_BYTES: u64 = 128 * 1024 * 1024;
const MAX_ARCHIVE_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 20_000;
const MAX_COMIC_INFO_BYTES: u64 = 1024 * 1024;
const MAX_7Z_MEM_LIMIT_KB: usize = 512 * 1024; // 512 MiB dictionary cap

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
fn safe_relative_archive_path(raw_name: &str) -> Option<PathBuf> {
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
        let padded = (size + 511) & !511;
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

    let mut image_candidates: Vec<(String, usize)> = Vec::new();
    let mut seen = HashSet::new();
    let mut comic_info_idx: Option<usize> = None;
    let mut is_solid = false;

    for (idx, member) in archive.members().enumerate() {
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
                image_candidates.push((key, idx));
            }
        } else if comic_info_idx.is_none() && member.meta.unpacked_size <= MAX_COMIC_INFO_BYTES {
            comic_info_idx = Some(idx);
        }
    }

    if image_candidates.is_empty() {
        bail!("No supported images found in that CBR comic archive.");
    }
    if image_candidates.len() > MAX_ARCHIVE_ENTRIES {
        bail!("That CBR comic archive has more than {MAX_ARCHIVE_ENTRIES} pages.");
    }
    image_candidates.sort_by(|a, b| natural_cmp(&a.0, &b.0));

    let first_idx = image_candidates[0].1;
    let first_image_bytes = archive
        .read_member_at_with_options(first_idx, opts)
        .map_err(|e| map_rar_error(e, "read cover from"))?;

    let comic_info_xml = if let Some(ci_idx) = comic_info_idx {
        archive
            .read_member_at_with_options(ci_idx, opts)
            .ok()
            .flatten()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    } else {
        None
    };

    Ok(InspectedComicArchive {
        entries: image_candidates.into_iter().map(|(k, _)| k).collect(),
        comic_info_xml,
        first_image_bytes,
        is_solid,
    })
}

fn inspect_cb7(path: &Path) -> Result<InspectedComicArchive> {
    let file = File::open(path)
        .with_context(|| format!("Couldn't open CB7 archive {}", path.display()))?;
    let mut reader =
        SevenZArchiveReader::new_with_memory_limit(file, Password::empty(), MAX_7Z_MEM_LIMIT_KB)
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

/// Read one named image entry from a non-solid `.cbr` or `.cb7` archive for visual
/// reading-direction sampling during library inspection.
pub fn read_cbr_or_cb7_sample_page(path: &Path, entry_key: &str) -> Option<Vec<u8>> {
    match detect_comic_archive_kind(path)? {
        ComicArchiveKind::Cbr => {
            let opts = rar_base_options();
            let archive = RarArchiveReader::read_path_with_options(path, opts).ok()?;
            let legacy_enc = archive.detect_legacy_name_encoding();
            let idx = archive.members().enumerate().find_map(|(i, m)| {
                if is_rar_non_regular_member(&m) || m.meta.is_encrypted {
                    return None;
                }
                let decoded = decode_rar_member_name(&m, legacy_enc);
                let (rel, is_img) = is_wanted_comic_entry(&decoded)?;
                if is_img && canonical_archive_key(&rel) == entry_key {
                    Some(i)
                } else {
                    None
                }
            })?;
            archive
                .read_member_at_with_options(idx, opts)
                .ok()
                .flatten()
        }
        ComicArchiveKind::Cb7 => {
            let file = File::open(path).ok()?;
            let mut reader = SevenZArchiveReader::new_with_memory_limit(
                file,
                Password::empty(),
                MAX_7Z_MEM_LIMIT_KB,
            )
            .ok()?;
            let mut found = None;
            let _ = reader.for_each_entries_with_decision(|entry, data_reader| {
                if entry.is_directory || entry.is_anti_item || !entry.has_stream {
                    return Ok(EntryDecision::Continue);
                }
                if let Some((rel, true)) = is_wanted_comic_entry(&entry.name)
                    && canonical_archive_key(&rel) == entry_key
                {
                    let mut buf = Vec::with_capacity((entry.size as usize).min(4 * 1024 * 1024));
                    data_reader
                        .take(MAX_ARCHIVE_ENTRY_BYTES)
                        .read_to_end(&mut buf)?;
                    found = Some(buf);
                    return Ok(EntryDecision::Stop);
                }
                Ok(EntryDecision::Continue)
            });
            found
        }
        _ => None,
    }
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
    let kind = detect_comic_archive_kind(archive_path)
        .filter(|k| matches!(k, ComicArchiveKind::Cbr | ComicArchiveKind::Cb7))
        .ok_or_else(|| anyhow::anyhow!("Expected a .cbr or .cb7 comic archive."))?;
    fs::create_dir_all(dest_dir)?;

    match kind {
        ComicArchiveKind::Cbr => extract_cbr_to_dir(archive_path, dest_dir, on_progress)?,
        ComicArchiveKind::Cb7 => extract_cb7_to_dir(archive_path, dest_dir, on_progress)?,
        _ => bail!("Expected a .cbr or .cb7 comic archive."),
    }

    verify_extracted_tree_safe(dest_dir)?;
    Ok(dest_dir.to_path_buf())
}

fn extract_cbr_to_dir<F>(archive_path: &Path, dest_dir: &Path, mut on_progress: F) -> Result<()>
where
    F: FnMut(usize, usize),
{
    let opts = rar_base_options();
    let archive = RarArchiveReader::read_path_with_options(archive_path, opts)
        .map_err(|e| map_rar_error(e, "open"))?;
    let legacy_enc = archive.detect_legacy_name_encoding();

    // Header-only pre-scan to validate archive safety & count extractable files for progress
    let mut expected_keys = HashSet::new();
    let mut image_count = 0usize;
    for member in archive.members() {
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

    archive
        .extract_with_control(opts, |member| {
            if remaining_wanted == 0 {
                return Ok(ExtractionDecision::Stop);
            }
            if is_rar_non_regular_member(member) {
                return Ok(ExtractionDecision::Skip);
            }
            let decoded = decode_rar_member_name(member, legacy_enc);
            let Some((rel, is_img)) = is_wanted_comic_entry(&decoded) else {
                return Ok(ExtractionDecision::Skip);
            };
            if !is_img && member.meta.unpacked_size > MAX_COMIC_INFO_BYTES {
                return Ok(ExtractionDecision::Skip);
            }
            let key = canonical_archive_key(&rel);
            if !written_keys.insert(key) {
                return Ok(ExtractionDecision::Skip);
            }
            let target = dest_dir.join(&rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let file = File::create(&target)?;
            extracted_count += 1;
            remaining_wanted = remaining_wanted.saturating_sub(1);
            on_progress(extracted_count, total_wanted);
            Ok(ExtractionDecision::Extract(Box::new(BufWriter::new(file))))
        })
        .map_err(|e| map_rar_error(e, "unpack"))?;

    Ok(())
}

fn extract_cb7_to_dir<F>(archive_path: &Path, dest_dir: &Path, mut on_progress: F) -> Result<()>
where
    F: FnMut(usize, usize),
{
    let file = File::open(archive_path)
        .with_context(|| format!("Couldn't open CB7 archive {}", archive_path.display()))?;
    let mut reader =
        SevenZArchiveReader::new_with_memory_limit(file, Password::empty(), MAX_7Z_MEM_LIMIT_KB)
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

    reader
        .for_each_entries_with_decision(|entry, data_reader| {
            if remaining_wanted == 0 {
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
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = BufWriter::new(File::create(&target)?);
            let copied = io::copy(&mut data_reader.take(max_bytes + 1), &mut out)?;
            out.flush()?;
            if copied > max_bytes {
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
            if remaining_wanted == 0 {
                Ok(EntryDecision::Stop)
            } else {
                Ok(EntryDecision::Continue)
            }
        })
        .map_err(|e| map_sevenz_error(e, "unpack"))?;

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
}
