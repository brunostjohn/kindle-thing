use super::types::{DEFAULT_SPOOL_THRESHOLD, PassthroughSourceRef};
use anyhow::{Context, Result};
use std::{
    borrow::Cow,
    fs::{self, File},
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::{Condvar, Mutex},
};

/// Holds encoded image bytes either in RAM (under the spool threshold) or as a slice in a
/// temporary spool file so gigabyte-scale comics and EPUBs stay well within bounded RAM.
#[derive(Clone, Debug)]
pub enum MediaBlob {
    Memory(Vec<u8>),
    Spool {
        path: PathBuf,
        offset: u64,
        len: u64,
    },
}

impl Default for MediaBlob {
    fn default() -> Self {
        Self::Memory(Vec::new())
    }
}

impl MediaBlob {
    pub fn len(&self) -> u64 {
        match self {
            Self::Memory(b) => b.len() as u64,
            Self::Spool { len, .. } => *len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn read_bytes(&self) -> Result<Vec<u8>> {
        let mut cached = None;
        self.read_bytes_with_cache(&mut cached)
    }

    /// Read blob bytes while reusing an already-open spool `File` handle across calls,
    /// avoiding repeated `open()` syscalls when iterating hundreds of spooled pages.
    pub fn read_bytes_with_cache(
        &self,
        cached_file: &mut Option<(PathBuf, File)>,
    ) -> Result<Vec<u8>> {
        match self {
            Self::Memory(b) => Ok(b.clone()),
            Self::Spool { path, offset, len } => {
                let need_open = cached_file
                    .as_ref()
                    .is_none_or(|(p, _)| p.as_path() != path.as_path());
                if need_open {
                    let f = File::open(path)
                        .with_context(|| format!("Couldn't read spool file {}", path.display()))?;
                    *cached_file = Some((path.clone(), f));
                }
                let (_, f) = cached_file.as_mut().unwrap();
                f.seek(SeekFrom::Start(*offset))?;
                let size =
                    usize::try_from(*len).context("Media blob exceeds addressable memory")?;
                let mut buf = vec![0u8; size];
                f.read_exact(&mut buf)?;
                Ok(buf)
            }
        }
    }

    /// Borrow in-memory blob bytes without cloning, or read a spooled slice using a cached handle.
    pub fn read_cow_with_cache<'a>(
        &'a self,
        cached_file: &mut Option<(PathBuf, File)>,
    ) -> Result<Cow<'a, [u8]>> {
        match self {
            Self::Memory(b) => Ok(Cow::Borrowed(b.as_slice())),
            Self::Spool { .. } => Ok(Cow::Owned(self.read_bytes_with_cache(cached_file)?)),
        }
    }

    /// Compute SHA-256 of this blob without allocating a multi-MB buffer for spooled blobs
    /// (streams chunks through the caller's reusable scratch buffer).
    pub fn sha256_with_cache(
        &self,
        cached_file: &mut Option<(PathBuf, File)>,
        scratch: &mut [u8],
    ) -> Result<[u8; 32]> {
        use sha2::Digest as _;
        match self {
            Self::Memory(b) => Ok(sha2::Sha256::digest(b).into()),
            Self::Spool { path, offset, len } => {
                let need_open = cached_file
                    .as_ref()
                    .is_none_or(|(p, _)| p.as_path() != path.as_path());
                if need_open {
                    let f = File::open(path)
                        .with_context(|| format!("Couldn't read spool file {}", path.display()))?;
                    *cached_file = Some((path.clone(), f));
                }
                let (_, f) = cached_file.as_mut().unwrap();
                f.seek(SeekFrom::Start(*offset))?;
                let mut hasher = sha2::Sha256::new();
                let mut remaining = *len;
                let chunk_cap = scratch.len().max(1);
                while remaining > 0 {
                    let take = (remaining as usize).min(chunk_cap);
                    f.read_exact(&mut scratch[..take])?;
                    hasher.update(&scratch[..take]);
                    remaining -= take as u64;
                }
                Ok(hasher.finalize().into())
            }
        }
    }
}

/// Automatically spills encoded media blobs to a temporary file once buffered RAM exceeds
/// `threshold`, and removes the spool file on drop.
pub struct MediaSpool {
    path: PathBuf,
    threshold: u64,
    in_memory_bytes: u64,
    file: Option<BufWriter<File>>,
    written_offset: u64,
}

impl MediaSpool {
    pub fn new(path: PathBuf) -> Self {
        Self::with_threshold(path, DEFAULT_SPOOL_THRESHOLD)
    }

    pub fn with_threshold(path: PathBuf, threshold: u64) -> Self {
        Self {
            path,
            threshold,
            in_memory_bytes: 0,
            file: None,
            written_offset: 0,
        }
    }

    pub fn store(&mut self, data: Vec<u8>) -> Result<MediaBlob> {
        let len = data.len() as u64;
        if self.file.is_none() && self.in_memory_bytes.saturating_add(len) <= self.threshold {
            self.in_memory_bytes += len;
            return Ok(MediaBlob::Memory(data));
        }
        if self.file.is_none() {
            if let Some(parent) = self.path.parent() {
                fs::create_dir_all(parent)?;
            }
            let f = File::create(&self.path).with_context(|| {
                format!(
                    "Couldn't create temporary media spool {}",
                    self.path.display()
                )
            })?;
            self.file = Some(BufWriter::with_capacity(2 * 1024 * 1024, f));
        }
        let writer = self.file.as_mut().unwrap();
        let offset = self.written_offset;
        writer.write_all(&data)?;
        self.written_offset += len;
        Ok(MediaBlob::Spool {
            path: self.path.clone(),
            offset,
            len,
        })
    }

    pub fn flush(&mut self) -> Result<()> {
        if let Some(writer) = self.file.as_mut() {
            writer.flush()?;
        }
        Ok(())
    }

    pub fn spooled_bytes(&self) -> u64 {
        self.written_offset
    }
}

impl Drop for MediaSpool {
    fn drop(&mut self) {
        self.file = None;
        if self.path.exists() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub struct DecodeBudget {
    state: Mutex<(usize, usize)>,
    cond: Condvar,
    limit: usize,
}

pub struct DecodePermit<'a> {
    budget: &'a DecodeBudget,
    bytes: usize,
}

impl Drop for DecodePermit<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.budget.state.lock() {
            guard.0 = guard.0.saturating_sub(self.bytes);
            guard.1 = guard.1.saturating_sub(1);
            self.budget.cond.notify_all();
        }
    }
}

impl DecodeBudget {
    pub fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new((0, 0)),
            cond: Condvar::new(),
            limit,
        }
    }

    pub fn acquire(&self, bytes: usize) -> DecodePermit<'_> {
        let mut guard = self.state.lock().unwrap();
        // Always allow at least 1 active decode so a single huge image never deadlocks.
        while guard.1 > 0 && guard.0.saturating_add(bytes) > self.limit {
            guard = self.cond.wait(guard).unwrap();
        }
        guard.0 = guard.0.saturating_add(bytes);
        guard.1 += 1;
        DecodePermit {
            budget: self,
            bytes,
        }
    }
}

pub(super) fn store_or_passthrough_blob(
    bytes: Vec<u8>,
    passthrough_ref: Option<&PassthroughSourceRef>,
    spool: Option<&Mutex<MediaSpool>>,
    allow_zero_copy: bool,
) -> Result<MediaBlob> {
    if allow_zero_copy
        && spool.is_some()
        && let Some(src_ref) = passthrough_ref
    {
        drop(bytes);
        return Ok(MediaBlob::Spool {
            path: src_ref.path.clone(),
            offset: src_ref.offset,
            len: src_ref.len,
        });
    }
    if let Some(spool_lock) = spool {
        spool_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Media spool lock poisoned."))?
            .store(bytes)
    } else {
        Ok(MediaBlob::Memory(bytes))
    }
}
