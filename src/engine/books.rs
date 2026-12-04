use crate::engine::{
    images::{OriginalRecord, image_paths, prepare_pages, sha256_hex, source_digest},
    kfx::{KfxContainer, convert_kpf_to_kfx, write_comic},
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct PreviewerApp {
    pub executable: PathBuf,
    pub arg_prefix: &'static str,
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
}

pub fn find_previewer() -> Option<PreviewerApp> {
    let mut candidates: Vec<(PathBuf, &'static str)> = Vec::new();
    if let Some(env_path) = std::env::var_os("KINDLE_THING_PREVIEWER") {
        let p = PathBuf::from(env_path);
        if p.is_dir() {
            candidates.push((p.join("Contents/MacOS/KindlePreviewer4CLI"), "--"));
            candidates.push((p.join("Contents/MacOS/Kindle Previewer 3"), "-"));
        } else {
            let prefix = if p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains('4'))
            {
                "--"
            } else {
                "-"
            };
            candidates.push((p, prefix));
        }
    }
    candidates.push((
        PathBuf::from("/Applications/Kindle Previewer 4.app/Contents/MacOS/KindlePreviewer4CLI"),
        "--",
    ));
    candidates.push((
        PathBuf::from("/Applications/Kindle Previewer 3.app/Contents/MacOS/Kindle Previewer 3"),
        "-",
    ));
    candidates.push((
        PathBuf::from("/Applications/Kindle Previewer.app/Contents/MacOS/Kindle Previewer 3"),
        "-",
    ));
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        candidates.push((
            home.join("Applications/Kindle Previewer 4.app/Contents/MacOS/KindlePreviewer4CLI"),
            "--",
        ));
        candidates.push((
            home.join("Applications/Kindle Previewer 3.app/Contents/MacOS/Kindle Previewer 3"),
            "-",
        ));
    }
    candidates
        .into_iter()
        .find(|(path, _)| path.is_file())
        .map(|(executable, arg_prefix)| PreviewerApp {
            executable,
            arg_prefix,
        })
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
        return Ok(InspectedSource {
            kind: "comic".into(),
            title,
            author: String::new(),
            pages: pages.len(),
            source_bytes: total,
            cover: pages[0].to_string_lossy().into_owned(),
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
            let cover_path = folder.join(format!("source-cover.{cover_ext}"));
            fs::write(&cover_path, bytes)?;
            cover = cover_path.to_string_lossy().into_owned();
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

pub fn convert<F>(job: &ConvertJob, folder: &Path, mut progress: F) -> Result<ConversionResult>
where
    F: FnMut(&str, &str, f32),
{
    let source = job
        .source
        .canonicalize()
        .with_context(|| format!("Couldn't read {}", job.source.display()))?;
    fs::create_dir_all(folder)?;

    let settings = serde_json::json!({
        "author": job.author,
        "compress": job.compress,
        "direction": job.direction,
        "engine_version": 2,
        "title": job.title,
    });
    let settings_json = serde_json::to_string(&settings)?;

    progress("converting", "Checking original files", 0.03);
    let (paths, root) = if source.is_dir() {
        (image_paths(&source)?, source.as_path())
    } else {
        (
            vec![source.clone()],
            source.parent().unwrap_or(Path::new("/")),
        )
    };
    let (fingerprint, originals) = source_digest(&paths, root, &settings_json)?;

    let manifest_path = folder.join("manifest.json");
    if manifest_path.exists() {
        if let Ok(raw) = fs::read_to_string(&manifest_path) {
            if let Ok(manifest) = serde_json::from_str::<ConversionResult>(&raw) {
                let cached_output = PathBuf::from(&manifest.output);
                if manifest.fingerprint == fingerprint
                    && cached_output.is_file()
                    && fs::read(&cached_output)
                        .map(|b| sha256_hex(&b) == manifest.sha256)
                        .unwrap_or(false)
                {
                    progress("ready", "Using the already verified conversion", 0.78);
                    return Ok(manifest);
                }
            }
        }
    }

    let started = Instant::now();
    let (final_output, pending, result_sha, result_bytes, result_pages, cover, img_src, img_out);

    if source.is_dir() {
        let pages = prepare_pages(&paths, &folder.join("pages"), job.compress, |done, count| {
            progress(
                "converting",
                &format!("Preparing page {done} of {count}"),
                0.08 + 0.50 * (done as f32 / count as f32),
            );
        })?;
        progress("converting", "Building the comic with its color cover", 0.64);
        let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
        let identity = Uuid::new_v5(&job_uuid, fingerprint.as_bytes()).to_string();
        final_output = folder.join("book.kfx");
        pending = folder.join("book.pending.kfx");
        let summary = write_comic(
            &pages,
            &pending,
            &job.title,
            &job.author,
            &job.direction,
            &identity,
        )?;
        result_sha = summary.sha256;
        result_bytes = summary.bytes;
        result_pages = summary.pages;
        cover = Some(pages[0].path.to_string_lossy().into_owned());
        img_src = Some(pages.iter().map(|p| p.source_bytes).sum());
        img_out = Some(pages.iter().map(|p| p.bytes).sum());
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
                let previewer = find_previewer().ok_or_else(|| {
                    anyhow::anyhow!(
                        "Install Amazon Kindle Previewer to convert EPUB books to KFX."
                    )
                })?;
                progress("converting", "Converting the book with Kindle Previewer", 0.18);
                let kpf_work = folder.join(format!("kpf-work-{}", Uuid::new_v4()));
                fs::create_dir_all(&kpf_work)?;
                let kpf_res = run_kindle_previewer(
                    &previewer,
                    &source,
                    &kpf_work,
                    &folder.join("conversion.log"),
                );
                let kpf_path = match kpf_res {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = fs::remove_dir_all(&kpf_work);
                        return Err(e);
                    }
                };
                progress("converting", "Packaging and validating the KFX book", 0.68);
                final_output = folder.join("book.kfx");
                pending = folder.join("book.pending.kfx");
                let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
                let identity = Uuid::new_v5(&job_uuid, fingerprint.as_bytes()).to_string();
                let summary_res = convert_kpf_to_kfx(
                    &kpf_path,
                    &pending,
                    &job.title,
                    &job.author,
                    &identity,
                    &kpf_work,
                );
                let _ = fs::remove_dir_all(&kpf_work);
                let summary = summary_res?;
                result_sha = summary.sha256;
                result_bytes = summary.bytes;
                result_pages = 0;
            }
            "kfx" => {
                progress("converting", "Validating the KFX book", 0.35);
                let data = fs::read(&source)?;
                KfxContainer::deserialize(&data)?;
                final_output = folder.join("book.kfx");
                pending = folder.join("book.pending.kfx");
                fs::write(&pending, &data)?;
                result_sha = sha256_hex(&data);
                result_bytes = data.len() as u64;
                result_pages = 0;
            }
            "mobi" | "azw3" => {
                progress("converting", "Checking the Kindle book", 0.35);
                let data = fs::read(&source)?;
                verify_drm_free_mobi(&data)?;
                final_output = folder.join(format!("book.{ext}"));
                pending = folder.join(format!("book.pending.{ext}"));
                fs::write(&pending, &data)?;
                result_sha = sha256_hex(&data);
                result_bytes = data.len() as u64;
                result_pages = 0;
            }
            _ => bail!("Unsupported book format: .{ext}"),
        }
    }

    // Re-check source integrity before committing output
    let current_paths = if source.is_dir() {
        image_paths(&source)?
    } else {
        vec![source.clone()]
    };
    let (after, _) = source_digest(&current_paths, root, &settings_json)?;
    if after != fingerprint {
        let _ = fs::remove_file(&pending);
        bail!("The source changed while converting. Try again once the files stop changing.");
    }

    fs::rename(&pending, &final_output)?;
    let elapsed_seconds = (started.elapsed().as_secs_f64() * 100.0).round() / 100.0;
    let result = ConversionResult {
        output: final_output.to_string_lossy().into_owned(),
        sha256: result_sha,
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
    };

    let tmp_manifest = manifest_path.with_extension("tmp");
    fs::write(&tmp_manifest, serde_json::to_vec_pretty(&result)?)?;
    fs::rename(&tmp_manifest, &manifest_path)?;
    progress("ready", "Conversion checked and ready to copy", 0.78);
    Ok(result)
}

fn run_kindle_previewer(
    previewer: &PreviewerApp,
    input: &Path,
    out_dir: &Path,
    log_path: &Path,
) -> Result<PathBuf> {
    let log_file = File::create(log_path)?;
    let stderr_file = log_file.try_clone()?;

    let mut cmd = Command::new(&previewer.executable);
    cmd.arg(input)
        .arg(format!("{}convert", previewer.arg_prefix))
        .arg(format!("{}locale", previewer.arg_prefix))
        .arg("en")
        .arg(format!("{}output", previewer.arg_prefix))
        .arg(out_dir)
        .current_dir(out_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(stderr_file));

    let mut child = cmd
        .spawn()
        .context("Couldn't launch Amazon Kindle Previewer.")?;

    let deadline = Instant::now() + Duration::from_secs(1000);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Kindle Previewer timed out while converting the book.");
        }
        std::thread::sleep(Duration::from_millis(150));
    };

    if let Some(kpf) = find_first_kpf(out_dir) {
        return Ok(kpf);
    }

    let log_tail = fs::read_to_string(log_path)
        .unwrap_or_default()
        .chars()
        .rev()
        .take(1500)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>();
    bail!(
        "Book conversion failed (exit {}). Check that Amazon Kindle Previewer is installed and the EPUB is DRM-free. {}",
        status.code().unwrap_or(-1),
        log_tail.trim()
    );
}

fn find_first_kpf(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_first_kpf(&p) {
                return Some(found);
            }
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("kpf"))
        {
            return Some(p);
        }
    }
    None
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
            if props.split_whitespace().any(|p| p == "cover-image") && !href.is_empty() {
                cover_href = Some(href.to_owned());
                break;
            }
            if meta_cover_id.as_deref() == Some(id) && !href.is_empty() {
                cover_href = Some(href.to_owned());
            }
            if fallback_cover_href.is_none()
                && media_type.starts_with("image/")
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

fn resolve_zip_relative(base_file: &str, href: &str) -> String {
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

fn percent_decode(s: &str) -> String {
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

fn detect_image_ext(bytes: &[u8]) -> &'static str {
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
// Pure-Rust MOBI / AZW3 (PalmDB + MOBI + EXTH) Inspector
// ============================================================================

fn parse_pdb_records(data: &[u8]) -> Result<Vec<(usize, usize)>> {
    if data.len() < 78 {
        bail!("File is too short to be a MOBI/AZW3 book.");
    }
    let num_records = u16::from_be_bytes([data[76], data[77]]) as usize;
    if num_records == 0 || 78 + num_records * 8 > data.len() {
        bail!("Invalid MOBI/AZW3 PalmDB record table.");
    }
    let mut offsets = Vec::with_capacity(num_records);
    for i in 0..num_records {
        let base = 78 + i * 8;
        let off = u32::from_be_bytes(data[base..base + 4].try_into().unwrap()) as usize;
        offsets.push(off);
    }
    let mut ranges = Vec::with_capacity(num_records);
    for i in 0..num_records {
        let start = offsets[i];
        let end = if i + 1 < num_records {
            offsets[i + 1]
        } else {
            data.len()
        };
        if start > end || end > data.len() {
            bail!("Corrupt MOBI/AZW3 record offsets.");
        }
        ranges.push((start, end));
    }
    Ok(ranges)
}

fn verify_drm_free_mobi(data: &[u8]) -> Result<()> {
    let records = parse_pdb_records(data)?;
    let (r0_start, r0_end) = records[0];
    let rec0 = &data[r0_start..r0_end];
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
    let data = fs::read(path)?;
    verify_drm_free_mobi(&data)?;
    let records = parse_pdb_records(&data)?;
    let (r0_start, r0_end) = records[0];
    let rec0 = &data[r0_start..r0_end];

    let mobi_hdr_len = u32::from_be_bytes(rec0[20..24].try_into().unwrap()) as usize;
    let mut title = String::new();
    let mut authors = Vec::new();
    let mut cover_offset: Option<u32> = None;

    if rec0.len() >= 92 {
        let fn_off = u32::from_be_bytes(rec0[84..88].try_into().unwrap()) as usize;
        let fn_len = u32::from_be_bytes(rec0[88..92].try_into().unwrap()) as usize;
        if fn_len > 0 && fn_off + fn_len <= rec0.len() {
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
    let exth_start = 16 + mobi_hdr_len;
    if exth_flags & 0x40 != 0 && exth_start + 12 <= rec0.len() && &rec0[exth_start..exth_start + 4] == b"EXTH"
    {
        let count = u32::from_be_bytes(rec0[exth_start + 8..exth_start + 12].try_into().unwrap()) as usize;
        let mut pos = exth_start + 12;
        for _ in 0..count {
            if pos + 8 > rec0.len() {
                break;
            }
            let rtype = u32::from_be_bytes(rec0[pos..pos + 4].try_into().unwrap());
            let rlen = u32::from_be_bytes(rec0[pos + 4..pos + 8].try_into().unwrap()) as usize;
            if rlen < 8 || pos + rlen > rec0.len() {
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
        let pdb_name = data[0..32]
            .split(|&b| b == 0)
            .next()
            .map(|s| String::from_utf8_lossy(s).trim().to_owned())
            .unwrap_or_default();
        title = if pdb_name.is_empty() {
            fallback_title.to_owned()
        } else {
            pdb_name
        };
    }

    let cover = cover_offset.and_then(|off| {
        let rec_idx = first_image_index.checked_add(off)? as usize;
        let &(start, end) = records.get(rec_idx)?;
        let bytes = &data[start..end];
        if bytes.len() > 16 {
            Some((detect_image_ext(bytes), bytes.to_vec()))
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
    let data = fs::read(path)?;
    let container = KfxContainer::deserialize(&data)?;
    let meta = container.extract_metadata();
    let title = if meta.title.is_empty() {
        fallback_title.to_owned()
    } else {
        meta.title
    };
    let author = meta.authors.join("; ");
    let cover = container.extract_cover_bytes();
    Ok((title, author, cover))
}
