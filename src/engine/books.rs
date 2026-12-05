use crate::{
    engine::{
        epub_kfx::compile_epub_to_kfx,
        images::{
            ComicPageInputs, ImageOptions, MediaSpool, OriginalRecord, cbz_image_entries,
            flatten_to_rgb, image_paths, is_bw_page, is_cbz, is_comic_source,
            prepare_comic_into_spool, read_cbz_entry, save_cover_thumbnail_from_bytes,
            save_cover_thumbnail_from_file, source_fingerprint,
        },
        kfx::{KfxContainer, write_comic_with_progress},
    },
    settings::SpreadMode,
};
use anyhow::{Context, Result, bail};
use image::{ColorType as ImgColorType, DynamicImage, ImageDecoder as _, ImageReader};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{Cursor, Read, Seek, SeekFrom},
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
    pub direction: String,
    pub pages: usize,
    pub source_bytes: u64,
    pub cover: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ConvertJob {
    pub id: String,
    pub source: PathBuf,
    pub title: String,
    pub author: String,
    pub direction: String,
    pub compress: bool,
    #[serde(default)]
    pub spread_mode: SpreadMode,
    #[serde(default)]
    pub crop_margins: bool,
    #[serde(default)]
    pub slice_webtoons: bool,
    #[serde(default)]
    pub rainbow_eraser: bool,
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
        let comic_info = read_comic_info_folder(&path);
        let direction = detect_comic_direction_folder(&path, &pages, &comic_info);
        let thumb_path = folder.join("cover-thumb.jpg");
        let cover = if save_cover_thumbnail_from_file(&pages[0], &thumb_path).is_ok() {
            thumb_path.to_string_lossy().into_owned()
        } else {
            pages[0].to_string_lossy().into_owned()
        };
        return Ok(InspectedSource {
            kind: "comic".into(),
            title,
            author: comic_info.writer.unwrap_or_default(),
            direction,
            pages: pages.len(),
            source_bytes: total,
            cover,
        });
    }

    if is_cbz(&path) {
        let entries = cbz_image_entries(&path)?;
        let source_bytes = fs::metadata(&path)?.len();
        let title = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let comic_info = read_comic_info_cbz(&path);
        let direction = detect_comic_direction_cbz(&path, &entries, &comic_info);
        let mut cover = String::new();
        if let Ok(first_bytes) = read_cbz_entry(&path, &entries[0]) {
            if !first_bytes.is_empty() {
                fs::create_dir_all(folder)?;
                let thumb_path = folder.join("cover-thumb.jpg");
                if save_cover_thumbnail_from_bytes(&first_bytes, &thumb_path).is_ok() {
                    cover = thumb_path.to_string_lossy().into_owned();
                }
            }
        }
        return Ok(InspectedSource {
            kind: "comic".into(),
            title,
            author: comic_info.writer.unwrap_or_default(),
            direction,
            pages: entries.len(),
            source_bytes,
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

    let (title, author, direction, cover_data) = match ext.as_str() {
        "epub" => inspect_epub(&path, &fallback_title)?,
        "mobi" | "azw3" => {
            let (t, a, c) = inspect_mobi(&path, &fallback_title)?;
            (t, a, "ltr".into(), c)
        }
        "kfx" => {
            let (t, a, c) = inspect_kfx(&path, &fallback_title)?;
            (t, a, "ltr".into(), c)
        }
        _ => bail!("Choose a folder of images, or a CBZ, EPUB, MOBI, AZW3, or KFX book."),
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
        direction,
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
        "crop_margins": job.crop_margins,
        "direction": job.direction,
        "engine_version": 5,
        "rainbow_eraser": job.rainbow_eraser,
        "slice_webtoons": job.slice_webtoons,
        "spread_mode": job.spread_mode.as_str(),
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

    if is_comic_source(&source) {
        let cbz_entries = if is_cbz(&source) {
            Some(cbz_image_entries(&source)?)
        } else {
            None
        };
        let total_pages = cbz_entries.as_ref().map_or(paths.len(), Vec::len);
        progress(
            "converting",
            &format!("Preparing page 1 of {total_pages}…"),
            0.03,
        );
        let compress = job.compress;
        let img_options = ImageOptions {
            compress,
            direction: job.direction.clone(),
            spread_mode: job.spread_mode,
            crop_margins: job.crop_margins,
            slice_webtoons: job.slice_webtoons,
            rainbow_eraser: job.rainbow_eraser,
        };
        let comic_inputs = match &cbz_entries {
            Some(entries) => ComicPageInputs::Cbz {
                archive_path: &source,
                entries,
            },
            None => ComicPageInputs::Folder {
                root: &source,
                paths: &paths,
            },
        };
        let spool = Mutex::new(MediaSpool::new(folder.join("pages.spool")));
        let mut pages =
            prepare_comic_into_spool(comic_inputs, &img_options, Some(&spool), |stats| {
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

fn inspect_epub(
    path: &Path,
    fallback_title: &str,
) -> Result<(String, String, String, Option<(&'static str, Vec<u8>)>)> {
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
    let mut language = String::new();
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
                "language" if language.is_empty() => {
                    if let Some(l) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        language = l.to_ascii_lowercase();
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

    let spine_dir = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "spine")
        .and_then(|s| s.attribute("page-progression-direction"))
        .map(|v| v.trim().to_ascii_lowercase());
    let direction = match spine_dir.as_deref() {
        Some("rtl") => "rtl".into(),
        Some("ltr") => "ltr".into(),
        _ if is_rtl_language(&language) => "rtl".into(),
        _ => "ltr".into(),
    };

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
        direction,
        cover,
    ))
}

// ============================================================================
// Manga vs Western Comic / Manhwa Reading-Direction Auto-Detection
// ============================================================================

const MAX_COMIC_INFO_BYTES: u64 = 1024 * 1024;
const MAX_INSPECT_SAMPLE_PIXELS: u64 = 40_000_000;

#[derive(Default)]
struct ComicInfo {
    direction: Option<&'static str>,
    writer: Option<String>,
}

fn is_rtl_language(lang: &str) -> bool {
    let base = lang.split(['-', '_']).next().unwrap_or("");
    matches!(base, "ja" | "jpn" | "ar" | "ara" | "he" | "heb" | "fa" | "ur")
}

fn parse_comic_info_xml(raw: &str) -> ComicInfo {
    let Ok(doc) = roxmltree::Document::parse(raw) else {
        return ComicInfo::default();
    };
    let mut info = ComicInfo::default();
    let mut lang_dir: Option<&'static str> = None;
    for node in doc.descendants().filter(|n| n.is_element()) {
        let Some(text) = node.text().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        match node.tag_name().name() {
            "Manga" => match text.to_ascii_lowercase().as_str() {
                "yes" | "yesandrighttoleft" => info.direction = Some("rtl"),
                "no" => info.direction = Some("ltr"),
                _ => {}
            },
            "LanguageISO" => {
                let lower = text.to_ascii_lowercase();
                if is_rtl_language(&lower) {
                    lang_dir = Some("rtl");
                } else if matches!(lower.split(['-', '_']).next(), Some("ko" | "kor")) {
                    lang_dir = Some("ltr");
                }
            }
            "Writer" if info.writer.is_none() => {
                info.writer = Some(text.to_owned());
            }
            _ => {}
        }
    }
    if info.direction.is_none() {
        info.direction = lang_dir;
    }
    info
}

fn read_comic_info_folder(folder: &Path) -> ComicInfo {
    let Ok(entries) = fs::read_dir(folder) else {
        return ComicInfo::default();
    };
    let xml_path = entries
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case("ComicInfo.xml"))
        });
    let Some(xml_path) = xml_path else {
        return ComicInfo::default();
    };
    if fs::metadata(&xml_path)
        .map(|m| m.len() > MAX_COMIC_INFO_BYTES)
        .unwrap_or(true)
    {
        return ComicInfo::default();
    }
    fs::read_to_string(&xml_path)
        .map(|raw| parse_comic_info_xml(&raw))
        .unwrap_or_default()
}

fn read_comic_info_cbz(cbz_path: &Path) -> ComicInfo {
    let Ok(file) = File::open(cbz_path) else {
        return ComicInfo::default();
    };
    let Ok(mut archive) = zip::ZipArchive::new(file) else {
        return ComicInfo::default();
    };
    let mut xml_name = None;
    for i in 0..archive.len() {
        let Ok(entry) = archive.by_index(i) else {
            continue;
        };
        if entry.is_dir() || entry.size() > MAX_COMIC_INFO_BYTES {
            continue;
        }
        let Ok(raw_name) = entry.name() else {
            continue;
        };
        let norm = raw_name.replace('\\', "/");
        if norm
            .rsplit('/')
            .next()
            .is_some_and(|f| f.eq_ignore_ascii_case("ComicInfo.xml"))
        {
            xml_name = Some(raw_name.into_owned());
            break;
        }
    }
    let Some(name) = xml_name else {
        return ComicInfo::default();
    };
    let Ok(mut entry) = archive.by_name(&name) else {
        return ComicInfo::default();
    };
    let mut raw = String::new();
    if entry.read_to_string(&mut raw).is_ok() {
        parse_comic_info_xml(&raw)
    } else {
        ComicInfo::default()
    }
}

fn contains_ascii_phrase(haystack: &str, phrase: &str) -> bool {
    let bytes = haystack.as_bytes();
    let needle = phrase.as_bytes();
    if needle.is_empty() || needle.len() > bytes.len() {
        return false;
    }
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(phrase) {
        let pos = start + rel;
        let before_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
        let after = pos + needle.len();
        let after_ok = after == bytes.len() || !bytes[after].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

fn contains_japanese_kana(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c, '\u{3040}'..='\u{309F}' | '\u{30A0}'..='\u{30FF}'))
}

fn contains_korean_hangul(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c, '\u{AC00}'..='\u{D7AF}' | '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}'))
}

fn has_western_issue_pattern(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'#' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            return true;
        }
    }
    contains_ascii_phrase(lower, "issue")
}

fn detect_comic_direction_folder(
    folder: &Path,
    pages: &[PathBuf],
    comic_info: &ComicInfo,
) -> String {
    let filenames: Vec<String> = pages
        .iter()
        .take(16)
        .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned))
        .collect();
    detect_comic_direction_common(folder, pages.len(), &filenames, comic_info, |idx| {
        fs::read(&pages[idx]).ok()
    })
}

fn detect_comic_direction_cbz(
    cbz_path: &Path,
    entries: &[String],
    comic_info: &ComicInfo,
) -> String {
    let filenames: Vec<String> = entries
        .iter()
        .take(16)
        .map(|e| e.replace('\\', "/"))
        .collect();
    let mut archive = File::open(cbz_path)
        .ok()
        .and_then(|f| zip::ZipArchive::new(f).ok());
    detect_comic_direction_common(cbz_path, entries.len(), &filenames, comic_info, |idx| {
        let arch = archive.as_mut()?;
        let mut entry = arch.by_name(&entries[idx]).ok()?;
        let mut buf = Vec::with_capacity(entry.size().min(32 * 1024 * 1024) as usize);
        entry.read_to_end(&mut buf).ok()?;
        Some(buf)
    })
}

fn detect_comic_direction_common<F>(
    source: &Path,
    page_count: usize,
    sample_filenames: &[String],
    comic_info: &ComicInfo,
    mut load_page_bytes: F,
) -> String
where
    F: FnMut(usize) -> Option<Vec<u8>>,
{
    // Tier 1: Explicit ComicInfo.xml metadata
    if let Some(dir) = comic_info.direction {
        return dir.into();
    }

    // Collect source name (stem for CBZ, dir name for folder) + immediate parent folder name
    let mut path_labels = Vec::new();
    let own_name = if source.is_file() {
        source.file_stem()
    } else {
        source.file_name()
    };
    if let Some(name) = own_name.and_then(|n| n.to_str()) {
        path_labels.push(name.to_owned());
    }
    if let Some(parent) = source
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
    {
        path_labels.push(parent.to_owned());
    }
    let joined_lower = path_labels.join(" ").to_ascii_lowercase();

    // Tier 2a: Explicit RTL / LTR overrides in folder or parent name
    const EXPLICIT_RTL: &[&str] = &["rtl", "right-to-left", "right to left"];
    const EXPLICIT_LTR: &[&str] = &["ltr", "left-to-right", "left to right"];
    let explicit_rtl = EXPLICIT_RTL
        .iter()
        .any(|p| contains_ascii_phrase(&joined_lower, p));
    let explicit_ltr = EXPLICIT_LTR
        .iter()
        .any(|p| contains_ascii_phrase(&joined_lower, p));
    if explicit_rtl && !explicit_ltr {
        return "rtl".into();
    }
    if explicit_ltr && !explicit_rtl {
        return "ltr".into();
    }

    // Tier 2b: Strong manga vs western/manhwa keywords
    const STRONG_MANGA: &[&str] = &[
        "manga",
        "tankobon",
        "tankoubon",
        "doujin",
        "doujinshi",
        "shonen",
        "shounen",
        "shojo",
        "shoujo",
        "seinen",
        "josei",
        "isekai",
        "kodansha",
        "shueisha",
        "shogakukan",
        "hakusensha",
        "kadokawa",
        "viz",
        "yen press",
        "seven seas",
        "tokyopop",
        "danke-empire",
        "jpn",
    ];
    const STRONG_LTR: &[&str] = &[
        "manhwa",
        "webtoon",
        "webtoons",
        "manhua",
        "western",
        "marvel",
        "dc comics",
        "image comics",
        "vertigo",
        "idw",
        "boom studios",
        "dynamite",
        "valiant",
        "archie",
        "franco-belge",
        "graphic novel",
        "graphic novels",
    ];
    let strong_manga = STRONG_MANGA
        .iter()
        .any(|p| contains_ascii_phrase(&joined_lower, p));
    let strong_ltr = STRONG_LTR
        .iter()
        .any(|p| contains_ascii_phrase(&joined_lower, p));
    if strong_manga && !strong_ltr {
        return "rtl".into();
    }
    if strong_ltr && !strong_manga {
        return "ltr".into();
    }

    // Tier 2c: Japanese Kana (RTL) vs Korean Hangul (LTR) in folder or page filenames
    let mut script_samples: Vec<&str> = path_labels.iter().map(String::as_str).collect();
    for name in sample_filenames {
        script_samples.push(name.as_str());
    }
    if script_samples.iter().any(|s| contains_japanese_kana(s)) {
        return "rtl".into();
    }
    if script_samples.iter().any(|s| contains_korean_hangul(s)) {
        return "ltr".into();
    }

    // Weak path tie-breakers for B&W western comics (e.g. Comics/The Walking Dead #001)
    let has_comics_label = contains_ascii_phrase(&joined_lower, "comics")
        || contains_ascii_phrase(&joined_lower, "comic");
    let has_issue_tag = path_labels
        .first()
        .is_some_and(|s| has_western_issue_pattern(&s.to_ascii_lowercase()));

    // Tier 3: Visual sampling of up to 7 evenly spaced interior pages
    let start = if page_count >= 10 {
        3
    } else if page_count >= 4 {
        1
    } else {
        0
    };
    let end = if page_count >= 8 {
        page_count - 1
    } else {
        page_count
    };
    let interior_len = end.max(start + 1).min(page_count).saturating_sub(start);
    let sample_count = interior_len.min(7);
    let mut sampled_webtoon = 0usize;
    let mut sampled_dims = 0usize;
    let mut bw_pages = 0usize;
    let mut color_pages = 0usize;

    for i in 0..sample_count {
        let rel_idx = if sample_count <= 1 {
            0
        } else {
            i * (interior_len - 1) / (sample_count - 1)
        };
        let Some(bytes) = load_page_bytes(start + rel_idx) else {
            continue;
        };
        let Ok(reader) = ImageReader::new(Cursor::new(&bytes)).with_guessed_format() else {
            continue;
        };
        let Ok(decoder) = reader.into_decoder() else {
            continue;
        };
        let (w, h) = decoder.dimensions();
        if w == 0 || h == 0 {
            continue;
        }
        sampled_dims += 1;
        if (h as f32) / (w as f32) >= 2.0 {
            sampled_webtoon += 1;
        }
        if matches!(
            decoder.color_type(),
            ImgColorType::L8 | ImgColorType::La8 | ImgColorType::L16 | ImgColorType::La16
        ) {
            bw_pages += 1;
            continue;
        }
        if (w as u64).saturating_mul(h as u64) > MAX_INSPECT_SAMPLE_PIXELS {
            continue;
        }
        if let Ok(img) = DynamicImage::from_decoder(decoder) {
            let rgb = flatten_to_rgb(&img);
            if is_bw_page(&rgb) {
                bw_pages += 1;
            } else {
                color_pages += 1;
            }
        }
    }

    // Vertical strip webtoons / manhwa are always LTR
    if sampled_dims > 0 && sampled_webtoon * 2 >= sampled_dims {
        return "ltr".into();
    }

    let color_checked = bw_pages + color_pages;
    if color_checked > 0 {
        if bw_pages * 2 >= color_checked {
            if has_comics_label && has_issue_tag {
                return "ltr".into();
            }
            return "rtl".into();
        }
        return "ltr".into();
    }

    if has_comics_label || has_issue_tag {
        "ltr".into()
    } else {
        "rtl".into()
    }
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
