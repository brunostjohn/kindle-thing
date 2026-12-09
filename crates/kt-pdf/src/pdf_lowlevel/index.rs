use super::{
    PdfParsedObject,
    dict::has_pdf_name_value,
    index_cache::{
        SeekingObjCache, fetch_seeking_object_local, fetch_seeking_object_rw, validate_parsed_xref,
    },
    lex::{find_ref_after_bytes, find_subslice, has_encrypt_marker},
    objstm::parse_pdf_objects_with_streams,
    xref::try_parse_xref_from_source,
    xref_io::{RandomAccessBytes, XRefEntry},
};
use anyhow::{Context, Result, bail};
use rustc_hash::FxHashMap;
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
};

/// Trait abstracting object lookup across seeking `PdfFileIndex` and zero-copy `PdfSliceIndex`.
pub(crate) trait PdfObjectSource {
    fn is_encrypted(&self) -> bool;
    fn root_obj(&self) -> Option<u32>;
    fn info_obj(&self) -> Option<u32>;
    fn get_object(&mut self, obj_num: u32) -> Option<Arc<PdfParsedObject>>;
    fn all_object_nums(&self) -> Vec<u32>;
}

struct SeekingPdfIndex {
    path: PathBuf,
    file_len: u64,
    xref: FxHashMap<u32, XRefEntry>,
    root_obj: Option<u32>,
    info_obj: Option<u32>,
    is_encrypted: bool,
    cache: RwLock<SeekingObjCache>,
    shared_file: Mutex<Option<File>>,
}

struct InMemoryPdfIndex {
    file_len: u64,
    objects: FxHashMap<u32, Arc<PdfParsedObject>>,
    root_obj: Option<u32>,
    info_obj: Option<u32>,
    is_encrypted: bool,
    raw_bytes: Arc<Vec<u8>>,
}

enum PdfIndexBackend {
    Seeking(Box<SeekingPdfIndex>),
    InMemory(Box<InMemoryPdfIndex>),
}

/// Pure-Rust, thread-safe (`Send + Sync`), seeking random-access PDF index backed by
/// `startxref` + classic `xref` table (including hybrid `/XRefStm`) + PDF 1.5+ `/Type /XRef`
/// streams + `/Prev` incremental updates + on-demand `/ObjStm` cache (capped at 32 MiB).
/// Automatically falls back to linear scanning only when `xref` is missing or corrupt.
pub struct PdfFileIndex {
    backend: PdfIndexBackend,
}

impl PdfFileIndex {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file =
            File::open(path).with_context(|| format!("Couldn't read PDF {}", path.display()))?;
        let file_len = file
            .metadata()
            .with_context(|| format!("Couldn't stat PDF {}", path.display()))?
            .len();

        let head = (&mut file, file_len)
            .read_vec(0, 1024)
            .with_context(|| format!("Couldn't read PDF header {}", path.display()))?;
        let Some(pdf_base) = find_subslice(&head, b"%PDF-") else {
            bail!("Not a valid PDF file.");
        };
        let pdf_base_offset = pdf_base as u64;

        // Fast path: seeking XRef parse without reading the full file.
        if let Some(parsed) =
            try_parse_xref_from_source(&mut (&mut file, file_len), pdf_base_offset)
        {
            let mut initial_cache = SeekingObjCache::default();
            if validate_parsed_xref(&mut (&mut file, file_len), &parsed, &mut initial_cache) {
                return Ok(Self {
                    backend: PdfIndexBackend::Seeking(Box::new(SeekingPdfIndex {
                        path: path.to_path_buf(),
                        file_len,
                        xref: parsed.xref,
                        root_obj: parsed.root_obj,
                        info_obj: parsed.info_obj,
                        is_encrypted: parsed.is_encrypted,
                        cache: RwLock::new(initial_cache),
                        shared_file: Mutex::new(Some(file)),
                    })),
                });
            }
        }

        // Fallback: missing/corrupt xref table -> read once into shared `Arc<Vec<u8>>` and scan.
        drop(file);
        let data =
            fs::read(path).with_context(|| format!("Couldn't read PDF {}", path.display()))?;
        let raw_bytes = Arc::new(data);
        if has_encrypt_marker(&raw_bytes) {
            return Ok(Self {
                backend: PdfIndexBackend::InMemory(Box::new(InMemoryPdfIndex {
                    file_len,
                    objects: FxHashMap::default(),
                    root_obj: None,
                    info_obj: None,
                    is_encrypted: true,
                    raw_bytes,
                })),
            });
        }
        let raw_map = parse_pdf_objects_with_streams(&raw_bytes);
        let objects: FxHashMap<u32, Arc<PdfParsedObject>> =
            raw_map.into_iter().map(|(k, v)| (k, Arc::new(v))).collect();
        let root_obj = find_ref_after_bytes(&raw_bytes, b"/Root").or_else(|| {
            objects
                .iter()
                .find(|(_, obj)| has_pdf_name_value(&obj.dict, "/Type", "/Catalog"))
                .map(|(&num, _)| num)
        });
        let info_obj = find_ref_after_bytes(&raw_bytes, b"/Info");
        Ok(Self {
            backend: PdfIndexBackend::InMemory(Box::new(InMemoryPdfIndex {
                file_len,
                objects,
                root_obj,
                info_obj,
                is_encrypted: false,
                raw_bytes,
            })),
        })
    }

    pub fn is_encrypted(&self) -> bool {
        match &self.backend {
            PdfIndexBackend::Seeking(s) => s.is_encrypted,
            PdfIndexBackend::InMemory(m) => m.is_encrypted,
        }
    }

    pub fn root_obj(&self) -> Option<u32> {
        match &self.backend {
            PdfIndexBackend::Seeking(s) => s.root_obj,
            PdfIndexBackend::InMemory(m) => m.root_obj,
        }
    }

    pub fn info_obj(&self) -> Option<u32> {
        match &self.backend {
            PdfIndexBackend::Seeking(s) => s.info_obj,
            PdfIndexBackend::InMemory(m) => m.info_obj,
        }
    }

    pub fn file_len(&self) -> u64 {
        match &self.backend {
            PdfIndexBackend::Seeking(s) => s.file_len,
            PdfIndexBackend::InMemory(m) => m.file_len,
        }
    }

    pub(crate) fn raw_bytes_arc(&self) -> Option<Arc<Vec<u8>>> {
        match &self.backend {
            PdfIndexBackend::Seeking(_) => None,
            PdfIndexBackend::InMemory(m) => Some(Arc::clone(&m.raw_bytes)),
        }
    }

    pub(crate) fn raw_bytes_slice(&self) -> Option<&[u8]> {
        match &self.backend {
            PdfIndexBackend::Seeking(_) => None,
            PdfIndexBackend::InMemory(m) => Some(m.raw_bytes.as_slice()),
        }
    }

    pub(crate) fn open_file_if_seeking(&self) -> Result<Option<File>> {
        match &self.backend {
            PdfIndexBackend::Seeking(s) => {
                Ok(Some(File::open(&s.path).with_context(|| {
                    format!("Couldn't open PDF {}", s.path.display())
                })?))
            }
            PdfIndexBackend::InMemory(_) => Ok(None),
        }
    }

    pub(crate) fn get_object_with_file(
        &self,
        obj_num: u32,
        file: Option<&mut File>,
    ) -> Option<Arc<PdfParsedObject>> {
        match &self.backend {
            PdfIndexBackend::InMemory(m) => m.objects.get(&obj_num).cloned(),
            PdfIndexBackend::Seeking(s) => {
                // Fast lock-free read cache hit before touching any File handle.
                {
                    let guard = s.cache.read().unwrap_or_else(|e| e.into_inner());
                    if let Some(obj) = guard.objects.get(&obj_num) {
                        return Some(Arc::clone(obj));
                    }
                }
                if let Some(f) = file {
                    fetch_seeking_object_rw(&mut (f, s.file_len), &s.xref, &s.cache, obj_num, 0)
                } else {
                    let mut guard = s.shared_file.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.is_none() {
                        *guard = File::open(&s.path).ok();
                    }
                    let f = guard.as_mut()?;
                    fetch_seeking_object_rw(&mut (f, s.file_len), &s.xref, &s.cache, obj_num, 0)
                }
            }
        }
    }

    pub fn all_object_nums(&self) -> Vec<u32> {
        match &self.backend {
            PdfIndexBackend::Seeking(s) => s.xref.keys().copied().collect(),
            PdfIndexBackend::InMemory(m) => m.objects.keys().copied().collect(),
        }
    }

    pub(crate) fn reader<'a>(&'a self, file: Option<&'a mut File>) -> PdfFileIndexReader<'a> {
        PdfFileIndexReader { index: self, file }
    }

    #[cfg(test)]
    pub(crate) fn is_seeking_backend(&self) -> bool {
        matches!(self.backend, PdfIndexBackend::Seeking(_))
    }
}

pub(crate) struct PdfFileIndexReader<'a> {
    index: &'a PdfFileIndex,
    file: Option<&'a mut File>,
}

impl PdfObjectSource for PdfFileIndexReader<'_> {
    fn is_encrypted(&self) -> bool {
        self.index.is_encrypted()
    }

    fn root_obj(&self) -> Option<u32> {
        self.index.root_obj()
    }

    fn info_obj(&self) -> Option<u32> {
        self.index.info_obj()
    }

    fn get_object(&mut self, obj_num: u32) -> Option<Arc<PdfParsedObject>> {
        self.index
            .get_object_with_file(obj_num, self.file.as_deref_mut())
    }

    fn all_object_nums(&self) -> Vec<u32> {
        self.index.all_object_nums()
    }
}

enum PdfSliceBackend<'a> {
    Seeking {
        data: &'a [u8],
        xref: FxHashMap<u32, XRefEntry>,
        root_obj: Option<u32>,
        info_obj: Option<u32>,
        is_encrypted: bool,
        cache: SeekingObjCache,
    },
    Linear {
        objects: FxHashMap<u32, Arc<PdfParsedObject>>,
        root_obj: Option<u32>,
        info_obj: Option<u32>,
        is_encrypted: bool,
    },
}

/// Borrowed-slice equivalent of [`PdfFileIndex`] for zero-copy `&[u8]` entry points
/// (`parse_pdf_bytes`, `analyze_pdf_bytes_is_comic`, `extract_pdf_cover_jpeg_if_raster`).
pub(crate) struct PdfSliceIndex<'a> {
    backend: PdfSliceBackend<'a>,
}

impl<'a> PdfSliceIndex<'a> {
    pub(crate) fn from_bytes(data: &'a [u8]) -> Result<Self> {
        let head = &data[..data.len().min(1024)];
        let Some(pdf_base) = find_subslice(head, b"%PDF-") else {
            bail!("Not a valid PDF file.");
        };
        let pdf_base_offset = pdf_base as u64;

        let mut slice_src = data;
        if let Some(parsed) = try_parse_xref_from_source(&mut slice_src, pdf_base_offset) {
            let mut initial_cache = SeekingObjCache::default();
            if validate_parsed_xref(&mut slice_src, &parsed, &mut initial_cache) {
                return Ok(Self {
                    backend: PdfSliceBackend::Seeking {
                        data,
                        xref: parsed.xref,
                        root_obj: parsed.root_obj,
                        info_obj: parsed.info_obj,
                        is_encrypted: parsed.is_encrypted,
                        cache: initial_cache,
                    },
                });
            }
        }

        if has_encrypt_marker(data) {
            return Ok(Self {
                backend: PdfSliceBackend::Linear {
                    objects: FxHashMap::default(),
                    root_obj: None,
                    info_obj: None,
                    is_encrypted: true,
                },
            });
        }
        let objects: FxHashMap<u32, Arc<PdfParsedObject>> = parse_pdf_objects_with_streams(data)
            .into_iter()
            .map(|(k, v)| (k, Arc::new(v)))
            .collect();
        let root_obj = find_ref_after_bytes(data, b"/Root").or_else(|| {
            objects
                .iter()
                .find(|(_, obj)| has_pdf_name_value(&obj.dict, "/Type", "/Catalog"))
                .map(|(&num, _)| num)
        });
        let info_obj = find_ref_after_bytes(data, b"/Info");
        Ok(Self {
            backend: PdfSliceBackend::Linear {
                objects,
                root_obj,
                info_obj,
                is_encrypted: false,
            },
        })
    }
}

impl PdfObjectSource for PdfSliceIndex<'_> {
    fn is_encrypted(&self) -> bool {
        match &self.backend {
            PdfSliceBackend::Seeking { is_encrypted, .. }
            | PdfSliceBackend::Linear { is_encrypted, .. } => *is_encrypted,
        }
    }

    fn root_obj(&self) -> Option<u32> {
        match &self.backend {
            PdfSliceBackend::Seeking { root_obj, .. }
            | PdfSliceBackend::Linear { root_obj, .. } => *root_obj,
        }
    }

    fn info_obj(&self) -> Option<u32> {
        match &self.backend {
            PdfSliceBackend::Seeking { info_obj, .. }
            | PdfSliceBackend::Linear { info_obj, .. } => *info_obj,
        }
    }

    fn get_object(&mut self, obj_num: u32) -> Option<Arc<PdfParsedObject>> {
        match &mut self.backend {
            PdfSliceBackend::Linear { objects, .. } => objects.get(&obj_num).cloned(),
            PdfSliceBackend::Seeking {
                data, xref, cache, ..
            } => {
                let mut slice_src = *data;
                fetch_seeking_object_local(&mut slice_src, xref, cache, obj_num, 0)
            }
        }
    }

    fn all_object_nums(&self) -> Vec<u32> {
        match &self.backend {
            PdfSliceBackend::Seeking { xref, .. } => xref.keys().copied().collect(),
            PdfSliceBackend::Linear { objects, .. } => objects.keys().copied().collect(),
        }
    }
}
