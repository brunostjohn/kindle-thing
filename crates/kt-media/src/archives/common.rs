//! Shared RAR/7z option builders, error mappers, slot writers, and bounded cancellable I/O.

use super::{MAX_ARCHIVE_ENTRIES, MAX_ARCHIVE_ENTRY_BYTES, MAX_ARCHIVE_TOTAL_BYTES};
use crate::images::{CANCELLED_ERROR_MARKER, is_cancelled};
use rars::{ArchiveReadOptions, ErrorKind as RarErrorKind, ExtractionDecision};
use sevenz_rust2::Error as SevenZError;
use std::{
    cell::RefCell,
    collections::HashMap,
    io::{self, Read, Write},
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering as AtomicOrdering},
};

pub(super) fn rar_base_options() -> ArchiveReadOptions<'static> {
    ArchiveReadOptions::new()
        .with_max_header_count((MAX_ARCHIVE_ENTRIES as u64).saturating_mul(4))
        .with_max_member_output_bytes(MAX_ARCHIVE_ENTRY_BYTES)
        .with_max_total_output_bytes(MAX_ARCHIVE_TOTAL_BYTES)
        .with_solid_skip_budget(MAX_ARCHIVE_TOTAL_BYTES)
}

pub(super) fn map_rar_error(err: rars::Error, action: &str) -> anyhow::Error {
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

pub(super) fn map_sevenz_error(err: SevenZError, action: &str) -> anyhow::Error {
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

pub(super) fn decode_rar_member_name(
    member: &rars::ArchiveMember,
    legacy_enc: Option<rars::filename::LegacyNameEncoding>,
) -> String {
    member
        .decoded_name(legacy_enc)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_else(|_| member.meta.name_lossy())
}

pub(super) fn is_rar_non_regular_member(member: &rars::ArchiveMember) -> bool {
    if member.meta.is_directory || member.meta.is_redirection {
        return true;
    }
    // Legacy RAR 2.0–4.x (and Unix-attributed RAR5) store symlinks in POSIX mode bits (S_IFLNK = 0o120000)
    matches!(member.meta.attr_source(), rars::AttrSource::Unix)
        && (member.meta.file_attr & 0o170000) == 0o120000
}

pub(super) fn is_sevenz_non_regular_entry(entry: &sevenz_rust2::ArchiveEntry) -> bool {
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

pub(super) struct CollectSlotWriter<T> {
    pub(super) buf: Vec<u8>,
    pub(super) max_bytes: u64,
    pub(super) slot: Rc<RefCell<Option<T>>>,
    pub(super) wrap: fn(Vec<u8>) -> T,
    pub(super) emitted: bool,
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

pub(super) type PendingStreamPageSlot = Rc<RefCell<Option<(usize, String, Vec<u8>)>>>;

pub(super) struct StreamSlotWriter {
    pub(super) buf: Vec<u8>,
    pub(super) max_bytes: u64,
    pub(super) page_idx: usize,
    pub(super) key: String,
    pub(super) slot: PendingStreamPageSlot,
    pub(super) emitted: bool,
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

pub(super) struct MapSlotWriter {
    pub(super) buf: Vec<u8>,
    pub(super) max_bytes: u64,
    pub(super) key: String,
    pub(super) map: Rc<RefCell<HashMap<String, Vec<u8>>>>,
    pub(super) emitted: bool,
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
pub(super) fn rar_skip_decision(
    is_solid: bool,
    member: &rars::ArchiveMember,
) -> ExtractionDecision {
    if is_solid && !member.meta.is_directory && !member.meta.is_redirection {
        ExtractionDecision::Extract(Box::new(io::sink()))
    } else {
        ExtractionDecision::Skip
    }
}

pub(super) fn copy_bounded_with_buf<R: Read + ?Sized, W: Write>(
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
                CANCELLED_ERROR_MARKER,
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

pub(super) fn read_bounded_vec_cancellable<R: Read + ?Sized>(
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
                CANCELLED_ERROR_MARKER,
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
