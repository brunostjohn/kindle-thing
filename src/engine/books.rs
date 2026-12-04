use crate::engine::{
    epub_kfx::compile_epub_to_kfx,
    images::{
        MediaSpool, OriginalRecord, image_paths, prepare_pages_into_spool,
        save_cover_thumbnail_from_bytes, save_cover_thumbnail_from_file, source_fingerprint,
    },
    kfx::{KfxContainer, write_comic_with_progress},
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Instant,
};
use uuid::Uuid;

struct PendingFileGuard(Option<PathBuf>);

impl PendingFileGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for PendingFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

#[derive(Clone, Debug)]
pub struct InspectedSource {
    pub kind: String,
    pub title: String,
    pub author: String,
    pub pages: usize,
    pub source_bytes: u64,
    pub cover: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ConvertJob {
    pub id: String,
    pub source: PathBuf,
    pub title: String,
    pub author: String,
    pub direction: String,
    pub compress: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ConversionResult {
    pub output: String,
    pub sha256: String,
    pub bytes: u64,
    pub pages: usize,
    pub validated: bool,
    pub fingerprint: String,
    pub originals: Vec<OriginalRecord>,
    pub title: String,
    pub elapsed_seconds: f64,
    pub source_unchanged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_source_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_output_bytes: Option<u64>,
    #[serde(skip)]
    pub cached: bool,
}

pub fn inspect_source(source: &Path, folder: &Path) -> Result<InspectedSource> {
    let path = source
        .canonicalize()
        .with_context(|| format!("Couldn't read {}", source.display()))?;
    if path.is_dir() {
        let pages = image_paths(&path)?;
        let mut total = 0u64;
        for p in &pages {
            total += fs::metadata(p)?.len();
        }
        let title = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let thumb_path = folder.join("cover-thumb.jpg");
        let cover = if save_cover_thumbnail_from_file(&pages[0], &thumb_path).is_ok() {
            thumb_path.to_string_lossy().into_owned()
        } else {
            pages[0].to_string_lossy().into_owned()
        };
        return Ok(InspectedSource {
            kind: "comic".into(),
            title,
            author: String::new(),
            pages: pages.len(),
            source_bytes: total,
            cover,
        });
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let source_bytes = fs::metadata(&path)?.len();
    let fallback_title = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();

    let (title, author, cover_data) = match ext.as_str() {
        "epub" => inspect_epub(&path, &fallback_title)?,
        "mobi" | "azw3" => inspect_mobi(&path, &fallback_title)?,
        "kfx" => inspect_kfx(&path, &fallback_title)?,
        _ => bail!("Choose a folder of images, or an EPUB, MOBI, AZW3, or KFX book."),
    };

    let mut cover = String::new();
    if let Some((cover_ext, bytes)) = cover_data {
        if !bytes.is_empty() {
            fs::create_dir_all(folder)?;
            let thumb_path = folder.join("cover-thumb.jpg");
            if save_cover_thumbnail_from_bytes(&bytes, &thumb_path).is_ok() {
                cover = thumb_path.to_string_lossy().into_owned();
            } else {
                let cover_path = folder.join(format!("source-cover.{cover_ext}"));
                fs::write(&cover_path, bytes)?;
                cover = cover_path.to_string_lossy().into_owned();
            }
        }
    }

    Ok(InspectedSource {
        kind: "book".into(),
        title,
        author,
        pages: 0,
        source_bytes,
        cover,
    })
}

pub fn convert<F>(job: &ConvertJob, folder: &Path, mut raw_progress: F) -> Result<ConversionResult>
where
    F: FnMut(&str, &str, f32) + Send,
{
    let mut high_water = 0.0f32;
    let mut progress = move |stage: &str, msg: &str, frac: f32| {
        let clamped = frac.clamp(0.0, 1.0).max(high_water);
        high_water = clamped;
        raw_progress(stage, msg, clamped);
    };
    let source = job
        .source
        .canonicalize()
        .with_context(|| format!("Couldn't read {}", job.source.display()))?;
    fs::create_dir_all(folder)?;

    let settings = serde_json::json!({
        "author": job.author,
        "compress": job.compress,
        "direction": job.direction,
        "engine_version": 4,
        "title": job.title,
    });
    let settings_json = serde_json::to_string(&settings)?;

    progress("converting", "Scanning original files…", 0.01);
    let (paths, root) = if source.is_dir() {
        (image_paths(&source)?, source.as_path())
    } else {
        (
            vec![source.clone()],
            source.parent().unwrap_or(Path::new("/")),
        )
    };
    let (fingerprint, originals) = source_fingerprint(&paths, root, &settings_json)?;

    let manifest_path = folder.join("manifest.json");
    if manifest_path.exists() {
        if let Ok(raw) = fs::read_to_string(&manifest_path) {
            if let Ok(mut manifest) = serde_json::from_str::<ConversionResult>(&raw) {
                let cached_output = PathBuf::from(&manifest.output);
                let size_ok = fs::metadata(&cached_output)
                    .map(|m| m.is_file() && m.len() == manifest.bytes && m.len() > 0)
                    .unwrap_or(false);
                let magic_ok = if cached_output
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("kfx"))
                {
                    File::open(&cached_output)
                        .and_then(|mut f| {
                            let mut hdr = [0u8; 4];
                            f.read_exact(&mut hdr)?;
                            Ok(&hdr == b"CONT")
                        })
                        .unwrap_or(false)
                } else {
                    true
                };
                if manifest.fingerprint == fingerprint && size_ok && magic_ok {
                    manifest.cached = true;
                    progress("ready", "Using already converted book", 1.0);
                    return Ok(manifest);
                }
            }
        }
    }

    let started = Instant::now();
    let (final_output, pending, result_hash, result_bytes, result_pages, cover, img_src, img_out);
    let mut pending_guard;

    if source.is_dir() {
        let total_pages = paths.len();
        progress(
            "converting",
            &format!("Preparing page 1 of {total_pages}…"),
            0.03,
        );
        let compress = job.compress;
        let spool = Mutex::new(MediaSpool::new(folder.join("pages.spool")));
        let mut pages = prepare_pages_into_spool(&paths, compress, Some(&spool), |stats| {
            let pct_note = if compress
                && stats.source_bytes > 0
                && stats.output_bytes < stats.source_bytes
            {
                let saved =
                    ((stats.source_bytes - stats.output_bytes) * 100) / stats.source_bytes;
                if saved >= 2 {
                    format!(" · {saved}% smaller")
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            progress(
                "converting",
                &format!("Preparing page {} of {}{pct_note}", stats.done, stats.total),
                0.03 + 0.77 * (stats.done as f32 / stats.total.max(1) as f32),
            );
        })?;

        // Save a lightweight UI cover thumbnail from page 0 (never holds full-res GPU texture)
        let cover_path = folder.join("cover.jpg");
        let page0_bytes = pages[0].blob.read_bytes()?;
        if save_cover_thumbnail_from_bytes(&page0_bytes, &cover_path).is_err() {
            fs::write(&cover_path, &page0_bytes)?;
        }
        drop(page0_bytes);
        img_src = Some(pages.iter().map(|p| p.source_bytes).sum());
        img_out = Some(pages.iter().map(|p| p.bytes).sum());

        let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
        let identity = Uuid::new_v5(&job_uuid, fingerprint.as_bytes()).to_string();
        final_output = folder.join("book.kfx");
        pending = folder.join("book.pending.kfx");
        pending_guard = PendingFileGuard::new(pending.clone());
        let summary = write_comic_with_progress(
            &mut pages,
            &pending,
            &job.title,
            &job.author,
            &job.direction,
            &identity,
            |msg, frac| {
                progress("converting", msg, 0.80 + 0.18 * frac.clamp(0.0, 1.0));
            },
        )?;
        drop(pages);
        drop(spool);
        result_hash = summary.content_hash;
        result_bytes = summary.bytes;
        result_pages = summary.pages;
        cover = Some(cover_path.to_string_lossy().into_owned());
    } else {
        let ext = source
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        cover = None;
        img_src = None;
        img_out = None;

        match ext.as_str() {
            "epub" => {
                final_output = folder.join("book.kfx");
                pending = folder.join("book.pending.kfx");
                pending_guard = PendingFileGuard::new(pending.clone());
                let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
                let identity = Uuid::new_v5(&job_uuid, fingerprint.as_bytes()).to_string();
                let summary = compile_epub_to_kfx(
                    &source,
                    &pending,
                    &job.title,
                    &job.author,
                    &identity,
                    |msg, frac| {
                        progress("converting", msg, 0.03 + 0.95 * frac.clamp(0.0, 1.0));
                    },
                )?;
                result_hash = summary.content_hash;
                result_bytes = summary.bytes;
                result_pages = 0;
            }
            "kfx" => {
                progress("converting", "Checking KFX structure…", 0.25);
                KfxContainer::inspect_file(&source)?;
                final_output = folder.join("book.kfx");
                pending = folder.join("book.pending.kfx");
                pending_guard = PendingFileGuard::new(pending.clone());
                progress("converting", "Staging KFX book…", 0.72);
                result_bytes = fs::copy(&source, &pending)?;
                result_hash = fingerprint.clone();
                result_pages = 0;
            }
            "mobi" | "azw3" => {
                progress("converting", "Checking DRM-free Kindle book…", 0.25);
                verify_drm_free_mobi_file(&source)?;
                final_output = folder.join(format!("book.{ext}"));
                pending = folder.join(format!("book.pending.{ext}"));
                pending_guard = PendingFileGuard::new(pending.clone());
                progress("converting", "Staging Kindle book…", 0.72);
                result_bytes = fs::copy(&source, &pending)?;
                result_hash = fingerprint.clone();
                result_pages = 0;
            }
            _ => bail!("Unsupported book format: .{ext}"),
        }
    }

    // Fast metadata-only check that source files didn't change mid-conversion (<1 ms)
    let current_paths = if source.is_dir() {
        image_paths(&source)?
    } else {
        vec![source.clone()]
    };
    let (after, _) = source_fingerprint(&current_paths, root, &settings_json)?;
    if after != fingerprint {
        bail!("The source changed while converting. Try again once the files stop changing.");
    }

    pending_guard.disarm();
    crate::platform::replace_file(&pending, &final_output)?;
    let elapsed_seconds = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
    let result = ConversionResult {
        output: crate::platform::clean_path(final_output)
            .to_string_lossy()
            .into_owned(),
        sha256: result_hash,
        bytes: result_bytes,
        pages: result_pages,
        validated: true,
        fingerprint,
        originals,
        title: job.title.clone(),
        elapsed_seconds,
        source_unchanged: true,
        cover,
        image_source_bytes: img_src,
        image_output_bytes: img_out,
        cached: false,
    };

    let tmp_manifest = manifest_path.with_extension("tmp");
    fs::write(&tmp_manifest, serde_json::to_vec_pretty(&result)?)?;
    crate::platform::replace_file(&tmp_manifest, &manifest_path)?;
    progress("ready", "Conversion ready", 1.0);
    Ok(result)
}

// ============================================================================
// Pure-Rust EPUB Metadata & Cover Inspector
// ============================================================================

fn inspect_epub(path: &Path, fallback_title: &str) -> Result<(String, String, Option<(&'static str, Vec<u8>)>)> {
    let file = File::open(path)?;
    let mut archive = zip::ZipArchive::new(file).context("Couldn't open EPUB archive.")?;

    if archive.by_name("META-INF/encryption.xml").is_ok() {
        let mut enc_xml = String::new();
        let _ = archive
            .by_name("META-INF/encryption.xml")
            .and_then(|mut f| Ok(f.read_to_string(&mut enc_xml).ok()));
        // Font obfuscation uses idpf/adobe font algorithms; real DRM encrypts content documents.
        if enc_xml.contains("EncryptedData")
            && !enc_xml.contains("http://www.idpf.org/2008/embedding")
            && !enc_xml.contains("http://ns.adobe.com/pdf/enc#RC")
        {
            bail!("DRM-protected books are not supported.");
        }
    }

    let mut container_xml = String::new();
    archive
        .by_name("META-INF/container.xml")
        .context("Invalid EPUB: missing META-INF/container.xml")?
        .read_to_string(&mut container_xml)?;

    let container_doc =
        roxmltree::Document::parse(&container_xml).context("Invalid EPUB container.xml")?;
    let opf_path = container_doc
        .descendants()
        .find(|n| n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))
        .ok_or_else(|| anyhow::anyhow!("Invalid EPUB: missing OPF rootfile path"))?
        .to_owned();

    let mut opf_xml = String::new();
    archive
        .by_name(&opf_path)
        .with_context(|| format!("Invalid EPUB: missing {opf_path}"))?
        .read_to_string(&mut opf_xml)?;

    let opf_doc = roxmltree::Document::parse(&opf_xml).context("Invalid EPUB OPF metadata")?;

    let mut title = String::new();
    let mut authors = Vec::new();
    let mut meta_cover_id: Option<String> = None;

    if let Some(meta_node) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "metadata")
    {
        for child in meta_node.children().filter(|n| n.is_element()) {
            match child.tag_name().name() {
                "title" if title.is_empty() => {
                    if let Some(t) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        title = t.to_owned();
                    }
                }
                "creator" => {
                    if let Some(a) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        authors.push(a.to_owned());
                    }
                }
                "meta" => {
                    if child.attribute("name") == Some("cover") {
                        if let Some(c) = child.attribute("content") {
                            meta_cover_id = Some(c.to_owned());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut cover_href: Option<String> = None;
    let mut fallback_cover_href: Option<String> = None;
    if let Some(manifest) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "manifest")
    {
        for item in manifest
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "item")
        {
            let props = item.attribute("properties").unwrap_or("");
            let id = item.attribute("id").unwrap_or("");
            let href = item.attribute("href").unwrap_or("");
            let media_type = item.attribute("media-type").unwrap_or("");
            let is_image = media_type.starts_with("image/");
            if props.split_whitespace().any(|p| p == "cover-image") && !href.is_empty() && is_image
            {
                cover_href = Some(href.to_owned());
                break;
            }
            if is_image
                && !href.is_empty()
                && meta_cover_id
                    .as_deref()
                    .is_some_and(|mc| mc == id || mc == href)
            {
                cover_href = Some(href.to_owned());
            }
            if fallback_cover_href.is_none()
                && is_image
                && (id.to_ascii_lowercase().contains("cover")
                    || href.to_ascii_lowercase().contains("cover"))
            {
                fallback_cover_href = Some(href.to_owned());
            }
        }
    }

    let cover = cover_href.or(fallback_cover_href).and_then(|href| {
        let resolved = resolve_zip_relative(&opf_path, &href);
        let decoded = percent_decode(&resolved);
        let mut buf = Vec::new();
        let ok = if let Ok(mut f) = archive.by_name(&resolved) {
            f.read_to_end(&mut buf).is_ok()
        } else if let Ok(mut f) = archive.by_name(&decoded) {
            f.read_to_end(&mut buf).is_ok()
        } else {
            false
        };
        if ok && !buf.is_empty() {
            Some((detect_image_ext(&buf), buf))
        } else {
            None
        }
    });

    Ok((
        if title.is_empty() {
            fallback_title.to_owned()
        } else {
            title
        },
        authors.join("; "),
        cover,
    ))
}

pub(crate) fn resolve_zip_relative(base_file: &str, href: &str) -> String {
    let clean_href = href.split('#').next().unwrap_or(href);
    let mut parts: Vec<&str> = base_file
        .rsplit_once('/')
        .map(|(dir, _)| dir.split('/').filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    for seg in clean_href.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

pub(crate) fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn detect_image_ext(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if bytes.starts_with(b"GIF8") {
        "gif"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else {
        "jpg"
    }
}

// ============================================================================
// Pure-Rust O(1)-RAM MOBI / AZW3 (PalmDB + MOBI + EXTH) Inspector
// ============================================================================

const MAX_MOBI_RECORD_READ: u64 = 64 * 1024 * 1024;

struct PdbHeaderInfo {
    pdb_name: String,
    records: Vec<(u64, u64)>,
}

fn read_pdb_header(file: &mut File) -> Result<PdbHeaderInfo> {
    let file_len = file.metadata()?.len();
    if file_len < 78 {
        bail!("File is too short to be a MOBI/AZW3 book.");
    }
    let mut header = [0u8; 78];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut header)?;

    let pdb_name = header[0..32]
        .split(|&b| b == 0)
        .next()
        .map(|s| String::from_utf8_lossy(s).trim().to_owned())
        .unwrap_or_default();

    let num_records = u16::from_be_bytes([header[76], header[77]]) as usize;
    let table_bytes = (num_records as u64) * 8;
    if num_records == 0 || 78 + table_bytes > file_len {
        bail!("Invalid MOBI/AZW3 PalmDB record table.");
    }

    let mut table = vec![0u8; num_records * 8];
    file.read_exact(&mut table)?;
    let mut offsets = Vec::with_capacity(num_records);
    for i in 0..num_records {
        let base = i * 8;
        let off = u32::from_be_bytes(table[base..base + 4].try_into().unwrap()) as u64;
        offsets.push(off);
    }

    let mut records = Vec::with_capacity(num_records);
    for i in 0..num_records {
        let start = offsets[i];
        let end = if i + 1 < num_records {
            offsets[i + 1]
        } else {
            file_len
        };
        if start > end || end > file_len {
            bail!("Corrupt MOBI/AZW3 record offsets.");
        }
        records.push((start, end));
    }
    Ok(PdbHeaderInfo { pdb_name, records })
}

fn read_pdb_record(file: &mut File, range: (u64, u64)) -> Result<Vec<u8>> {
    let len = range.1.saturating_sub(range.0);
    if len > MAX_MOBI_RECORD_READ {
        bail!("MOBI/AZW3 record is unexpectedly large ({len} bytes).");
    }
    let mut buf = vec![0u8; len as usize];
    file.seek(SeekFrom::Start(range.0))?;
    file.read_exact(&mut buf)?;
    Ok(buf)
}

fn verify_drm_free_mobi_file(path: &Path) -> Result<()> {
    let mut file = File::open(path)?;
    let pdb = read_pdb_header(&mut file)?;
    let rec0 = read_pdb_record(&mut file, pdb.records[0])?;
    if rec0.len() < 32 || &rec0[16..20] != b"MOBI" {
        bail!("Invalid MOBI/AZW3 header.");
    }
    let encryption = u16::from_be_bytes([rec0[12], rec0[13]]);
    if encryption != 0 {
        bail!("DRM-protected books are not supported.");
    }
    Ok(())
}

fn inspect_mobi(
    path: &Path,
    fallback_title: &str,
) -> Result<(String, String, Option<(&'static str, Vec<u8>)>)> {
    let mut file = File::open(path)?;
    let pdb = read_pdb_header(&mut file)?;
    let rec0 = read_pdb_record(&mut file, pdb.records[0])?;
    if rec0.len() < 32 || &rec0[16..20] != b"MOBI" {
        bail!("Invalid MOBI/AZW3 header.");
    }
    let encryption = u16::from_be_bytes([rec0[12], rec0[13]]);
    if encryption != 0 {
        bail!("DRM-protected books are not supported.");
    }

    let mobi_hdr_len = u32::from_be_bytes(rec0[20..24].try_into().unwrap()) as usize;
    let mut title = String::new();
    let mut authors = Vec::new();
    let mut cover_offset: Option<u32> = None;

    if rec0.len() >= 92 {
        let fn_off = u32::from_be_bytes(rec0[84..88].try_into().unwrap()) as usize;
        let fn_len = u32::from_be_bytes(rec0[88..92].try_into().unwrap()) as usize;
        if fn_len > 0 && fn_off.saturating_add(fn_len) <= rec0.len() {
            title = String::from_utf8_lossy(&rec0[fn_off..fn_off + fn_len])
                .trim()
                .to_owned();
        }
    }

    let first_image_index = if rec0.len() >= 112 {
        u32::from_be_bytes(rec0[108..112].try_into().unwrap())
    } else {
        u32::MAX
    };

    // Parse EXTH header if flag bit 0x40 is set (at offset 128)
    let exth_flags = if rec0.len() >= 132 {
        u32::from_be_bytes(rec0[128..132].try_into().unwrap())
    } else {
        0
    };
    let exth_start = 16usize.saturating_add(mobi_hdr_len);
    if exth_flags & 0x40 != 0
        && exth_start.saturating_add(12) <= rec0.len()
        && &rec0[exth_start..exth_start + 4] == b"EXTH"
    {
        let count = u32::from_be_bytes(rec0[exth_start + 8..exth_start + 12].try_into().unwrap())
            as usize;
        let mut pos = exth_start + 12;
        for _ in 0..count {
            if pos + 8 > rec0.len() {
                break;
            }
            let rtype = u32::from_be_bytes(rec0[pos..pos + 4].try_into().unwrap());
            let rlen = u32::from_be_bytes(rec0[pos + 4..pos + 8].try_into().unwrap()) as usize;
            if rlen < 8 || pos.saturating_add(rlen) > rec0.len() {
                break;
            }
            let payload = &rec0[pos + 8..pos + rlen];
            match rtype {
                100 => {
                    let a = String::from_utf8_lossy(payload).trim().to_owned();
                    if !a.is_empty() {
                        authors.push(a);
                    }
                }
                201 if payload.len() >= 4 => {
                    cover_offset = Some(u32::from_be_bytes(payload[0..4].try_into().unwrap()));
                }
                503 => {
                    let t = String::from_utf8_lossy(payload).trim().to_owned();
                    if !t.is_empty() {
                        title = t;
                    }
                }
                _ => {}
            }
            pos += rlen;
        }
    }

    if title.is_empty() {
        title = if pdb.pdb_name.is_empty() {
            fallback_title.to_owned()
        } else {
            pdb.pdb_name
        };
    }

    let cover = cover_offset.and_then(|off| {
        let rec_idx = first_image_index.checked_add(off)? as usize;
        let &range = pdb.records.get(rec_idx)?;
        let bytes = read_pdb_record(&mut file, range).ok()?;
        if bytes.len() > 16 {
            Some((detect_image_ext(&bytes), bytes))
        } else {
            None
        }
    });

    Ok((title, authors.join("; "), cover))
}

fn inspect_kfx(
    path: &Path,
    fallback_title: &str,
) -> Result<(String, String, Option<(&'static str, Vec<u8>)>)> {
    let (meta, cover) = KfxContainer::inspect_file(path)?;
    let title = if meta.title.is_empty() {
        fallback_title.to_owned()
    } else {
        meta.title
    };
    let author = meta.authors.join("; ");
    Ok((title, author, cover))
}
