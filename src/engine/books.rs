use crate::{
    engine::{
        archives::{
            CbtArchiveIndex, ComicArchiveKind, PreparedArchiveStream, detect_comic_archive_kind,
            inspect_cbr_or_cb7, read_cbr_or_cb7_sample_pages,
        },
        calibre::{
            CalibreBookEntry, find_sibling_calibre_sidecar, find_sibling_stem_opf_sidecar,
            is_calibre_book_folder, parse_calibre_book_folder,
        },
        covers::{
            crop_cover_to_kindle_ratio, generate_typographic_cover_jpeg, load_custom_cover_jpeg,
        },
        doc_formats::{compile_doc_to_kfx_with_overrides, detect_doc_format, inspect_doc_file},
        epub_kfx::{EpubCompileOverrides, compile_epub_to_kfx_with_overrides},
        epub_rich::parse_opf_rich_metadata,
        filters::resize_rgb_fast,
        images::{
            ComicPageInputs, DerivedAssetRequest, ImageOptions, MediaSpool, OriginalRecord,
            PrepareStats, PreparedPage, cbz_scan_central_dir, check_cancelled, decode_cover_to_rgb,
            encode_cover_thumbnail_from_rgb, encode_opaque_jpeg_rgb, image_paths,
            into_flatten_to_rgb, is_bw_page, is_comic_source, is_pdf_path,
            peek_simple_jpeg_no_exif, prepare_comic_with_derived_cancellable,
            prepare_streamed_archive_with_derived_cancellable, save_cover_thumbnail_from_bytes,
            save_cover_thumbnail_from_file, save_cover_thumbnail_from_rgb, source_fingerprint,
            try_decode_simple_jpeg_rgb,
        },
        kfx::{CoverData, KfxContainer},
        kfx_comic::{
            ComicExtraMetadata, ComicKfxOptions, ComicPageAnnotations, PrecomputedPageAssets,
            SpreadSide, write_comic_kfx_with_options_cancellable,
        },
        metadata::{
            compute_author_sort, compute_sort_title, extract_asin_from_url, extract_isbn_from_text,
            extract_series_from_text, normalize_asin, normalize_isbn, normalize_series_index,
            parse_filename_metadata, resolve_series_kfx_metadata,
        },
        mobi_kfx::compile_mobi_to_kfx_with_overrides,
        pdf_comic::{PdfComicDocument, PdfPageOutput},
        pdf_kfx::{
            PdfFileIndex, PdfPageNodeInfo, PdfUiInspection,
            compile_pdf_reflow_to_kfx_with_overrides, compile_pdf_to_kfx_with_overrides_and_cover,
            inspect_pdf_for_ui,
        },
        sidecars::{KindleSidecarBundle, generate_sidecar_bundle, kindle_thumbnail_filename},
        typography::TypographyConfig,
    },
    settings::{ComicPanelMode, ComicSharpen, KindleModel, SeriesTitleFormat, SpreadMode},
};
use anyhow::{Context, Result, bail};
use image::{ColorType as ImgColorType, DynamicImage, ImageDecoder as _, ImageReader};
use pic_scale::ResamplingFunction;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Cursor, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Mutex, atomic::AtomicBool},
    time::{Instant, UNIX_EPOCH},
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

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct InspectedSource {
    pub kind: String,
    pub title: String,
    pub author: String,
    pub series: String,
    pub series_index: String,
    pub isbn: String,
    pub asin: String,
    pub description: String,
    pub publisher: String,
    pub pub_date: String,
    pub language: String,
    pub tags: Vec<String>,
    pub sort_title: String,
    pub author_sort: String,
    pub direction: String,
    pub pages: usize,
    pub source_bytes: u64,
    pub cover: String,
    pub custom_cover: Option<PathBuf>,
    #[serde(default)]
    pub pdf_detected_comic: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ConvertJob {
    pub id: String,
    pub source: PathBuf,
    pub title: String,
    pub author: String,
    #[serde(default)]
    pub series: String,
    #[serde(default)]
    pub series_index: String,
    #[serde(default)]
    pub series_title_format: SeriesTitleFormat,
    #[serde(default)]
    pub isbn: String,
    #[serde(default)]
    pub asin: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub publisher: String,
    #[serde(default)]
    pub pub_date: String,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub sort_title: String,
    #[serde(default)]
    pub author_sort: String,
    #[serde(default)]
    pub custom_cover: Option<PathBuf>,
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
    #[serde(default = "default_true")]
    pub clean_scans: bool,
    #[serde(default)]
    pub one_bit_bw: bool,
    #[serde(default)]
    pub auto_stitch_spreads: bool,
    #[serde(default)]
    pub panel_mode: ComicPanelMode,
    #[serde(default)]
    pub facing_pages: bool,
    #[serde(default)]
    pub webtoon_scroll: bool,
    #[serde(default)]
    pub hdv_tiles: bool,
    #[serde(default)]
    pub thumbnails: bool,
    #[serde(default)]
    pub auto_contrast: bool,
    #[serde(default)]
    pub comic_sharpen: ComicSharpen,
    #[serde(default = "default_gamma_pct")]
    pub comic_gamma_pct: u16,
    #[serde(default)]
    pub kindle_model: KindleModel,
    #[serde(default)]
    pub trim_leading_pages: usize,
    #[serde(default)]
    pub trim_trailing_pages: usize,
    #[serde(default)]
    pub pdf_reflow: bool,
    #[serde(default)]
    pub pdf_comic: bool,
    #[serde(default = "default_true")]
    pub auto_generate_covers: bool,
    #[serde(default = "default_true")]
    pub generate_xray: bool,
    #[serde(default = "default_true")]
    pub generate_wordwise: bool,
    #[serde(default = "default_wordwise_difficulty")]
    pub wordwise_difficulty: u8,
    #[serde(default)]
    pub typography: TypographyConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace_documents_path: Option<String>,
}

impl Default for ConvertJob {
    fn default() -> Self {
        Self {
            id: String::new(),
            source: PathBuf::new(),
            title: String::new(),
            author: String::new(),
            series: String::new(),
            series_index: String::new(),
            series_title_format: SeriesTitleFormat::default(),
            isbn: String::new(),
            asin: String::new(),
            description: String::new(),
            publisher: String::new(),
            pub_date: String::new(),
            language: String::new(),
            tags: Vec::new(),
            sort_title: String::new(),
            author_sort: String::new(),
            custom_cover: None,
            direction: String::new(),
            compress: false,
            spread_mode: SpreadMode::default(),
            crop_margins: false,
            slice_webtoons: false,
            rainbow_eraser: false,
            clean_scans: true,
            one_bit_bw: false,
            auto_stitch_spreads: false,
            panel_mode: ComicPanelMode::default(),
            facing_pages: false,
            webtoon_scroll: false,
            hdv_tiles: false,
            thumbnails: false,
            auto_contrast: false,
            comic_sharpen: ComicSharpen::default(),
            comic_gamma_pct: 0,
            kindle_model: KindleModel::default(),
            trim_leading_pages: 0,
            trim_trailing_pages: 0,
            pdf_reflow: false,
            pdf_comic: false,
            auto_generate_covers: false,
            generate_xray: true,
            generate_wordwise: true,
            wordwise_difficulty: default_wordwise_difficulty(),
            typography: TypographyConfig::default(),
            replace_documents_path: None,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_gamma_pct() -> u16 {
    100
}

fn default_wordwise_difficulty() -> u8 {
    5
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

fn title_has_rip_tags(title: &str) -> bool {
    title.contains('[') && title.contains(']')
}

fn ensure_sort_fields(info: &mut InspectedSource) {
    if info.sort_title.trim().is_empty() && !info.title.trim().is_empty() {
        info.sort_title = compute_sort_title(&info.title);
    }
    if info.author_sort.trim().is_empty() && !info.author.trim().is_empty() {
        info.author_sort = compute_author_sort(&info.author);
    }
}

fn apply_filename_fallback_and_sorts(info: &mut InspectedSource, raw_stem: &str) {
    let raw_trimmed = raw_stem.trim();
    let title_trimmed = info.title.trim();
    let title_has_tags = title_has_rip_tags(title_trimmed);
    let title_is_raw =
        title_trimmed.is_empty() || (title_trimmed == raw_trimmed && info.author.trim().is_empty());

    let parse_input = if !title_is_raw && title_has_tags {
        title_trimmed
    } else {
        raw_trimmed
    };
    if !parse_input.is_empty() {
        let had_series = !info.series.trim().is_empty();
        let parsed = parse_filename_metadata(parse_input);
        if (title_is_raw || title_has_tags) && !parsed.title.is_empty() {
            info.title = parsed.title;
        }
        if info.author.trim().is_empty() && !parsed.author.is_empty() {
            info.author = parsed.author;
        }
        if info.series.trim().is_empty() && !parsed.series.is_empty() {
            info.series = parsed.series.clone();
        }
        if info.series_index.trim().is_empty()
            && !parsed.series_index.is_empty()
            && (!had_series
                || parsed.series.is_empty()
                || parsed.series.eq_ignore_ascii_case(info.series.trim()))
        {
            info.series_index = parsed.series_index;
        }
        if info.pub_date.trim().is_empty() && !parsed.year.is_empty() {
            info.pub_date = parsed.year;
        }
    }

    // Also inspect embedded title text (e.g. EPUB `<dc:title>The Way of Kings (Stormlight Archive, Book 1)</dc:title>`)
    // when series is still missing after filename inspection.
    if info.series.trim().is_empty()
        && let Some((s, idx)) = extract_series_from_text(&info.title)
    {
        info.series = s;
        if info.series_index.trim().is_empty() && !idx.is_empty() {
            info.series_index = idx;
        }
    }

    ensure_sort_fields(info);
}

fn inspected_comic_from_info(
    raw_stem: &str,
    comic_info: ComicInfo,
    direction: String,
    pages: usize,
    source_bytes: u64,
    cover: String,
) -> InspectedSource {
    InspectedSource {
        kind: "comic".into(),
        title: comic_info.title.unwrap_or_else(|| raw_stem.to_owned()),
        author: comic_info.writer.unwrap_or_default(),
        series: comic_info.series.unwrap_or_default(),
        series_index: comic_info.series_index.unwrap_or_default(),
        isbn: comic_info.isbn.unwrap_or_default(),
        asin: comic_info.asin.unwrap_or_default(),
        description: comic_info.summary.unwrap_or_default(),
        publisher: comic_info.publisher.unwrap_or_default(),
        pub_date: comic_info.issue_date.unwrap_or_default(),
        language: comic_info.language.unwrap_or_default(),
        tags: comic_info.tags,
        sort_title: String::new(),
        author_sort: String::new(),
        direction,
        pages,
        source_bytes,
        cover,
        custom_cover: None,
        pdf_detected_comic: false,
    }
}

fn apply_comic_info_enrichment(info: &mut InspectedSource, ci: &ComicInfo) {
    if let Some(ref title) = ci.title {
        info.title = title.clone();
    }
    if let Some(ref writer) = ci.writer {
        info.author = writer.clone();
    }
    if let Some(ref series) = ci.series {
        info.series = series.clone();
    }
    if let Some(ref si) = ci.series_index {
        info.series_index = si.clone();
    }
    if let Some(ref isbn) = ci.isbn {
        info.isbn = isbn.clone();
    }
    if let Some(ref asin) = ci.asin {
        info.asin = asin.clone();
    }
    if let Some(ref summary) = ci.summary {
        info.description = summary.clone();
    }
    if let Some(ref publisher) = ci.publisher {
        info.publisher = publisher.clone();
    }
    if let Some(ref issue_date) = ci.issue_date {
        info.pub_date = issue_date.clone();
    }
    if let Some(ref language) = ci.language {
        info.language = language.clone();
    }
    if !ci.tags.is_empty() {
        info.tags = ci.tags.clone();
    }
    if let Some(dir) = ci.direction {
        info.direction = dir.into();
    }
}

fn enrich_inspected_with_calibre(
    info: &mut InspectedSource,
    entry: &CalibreBookEntry,
    folder: &Path,
    prefer_calibre_all: bool,
    fallback_title: Option<&str>,
    has_embedded_cover: bool,
) {
    let new_title = entry.title.trim();
    if !new_title.is_empty()
        && (prefer_calibre_all
            || info.title.trim().is_empty()
            || fallback_title.is_some_and(|ft| info.title == ft))
        && info.title != new_title
    {
        info.title = new_title.to_owned();
        info.sort_title = compute_sort_title(&info.title);
    }
    if let Some(ref st) = entry.sort_title
        && !st.trim().is_empty()
        && (prefer_calibre_all || info.sort_title.trim().is_empty())
    {
        info.sort_title = st.trim().to_owned();
    }
    let author_disp = entry.author_display();
    if !author_disp.is_empty()
        && (prefer_calibre_all || info.author.trim().is_empty())
        && info.author != author_disp
    {
        info.author = author_disp;
        info.author_sort = compute_author_sort(&info.author);
    }
    let mut series_replaced = false;
    if let Some(ref series) = entry.series
        && !series.trim().is_empty()
        && (prefer_calibre_all || info.series.trim().is_empty())
    {
        let next = series.trim();
        if !info.series.trim().is_empty() && !info.series.trim().eq_ignore_ascii_case(next) {
            series_replaced = true;
        }
        info.series = next.to_owned();
    }
    if let Some(ref si) = entry.series_index
        && !si.trim().is_empty()
        && (prefer_calibre_all || info.series_index.trim().is_empty())
    {
        info.series_index = normalize_series_index(si);
    } else if prefer_calibre_all && series_replaced {
        info.series_index.clear();
    }
    if let Some(ref isbn) = entry.isbn
        && !isbn.trim().is_empty()
        && (prefer_calibre_all || info.isbn.trim().is_empty())
    {
        info.isbn = isbn.trim().to_owned();
    }
    if let Some(ref asin) = entry.asin
        && !asin.trim().is_empty()
        && (prefer_calibre_all || info.asin.trim().is_empty())
    {
        info.asin = asin.trim().to_owned();
    }
    if let Some(ref desc) = entry.description
        && !desc.trim().is_empty()
        && (prefer_calibre_all || info.description.trim().is_empty())
    {
        info.description = desc.trim().to_owned();
    }
    if let Some(ref pub_name) = entry.publisher
        && !pub_name.trim().is_empty()
        && (prefer_calibre_all || info.publisher.trim().is_empty())
    {
        info.publisher = pub_name.trim().to_owned();
    }
    if let Some(ref lang) = entry.language
        && !lang.trim().is_empty()
        && (prefer_calibre_all || info.language.trim().is_empty())
    {
        info.language = lang.trim().to_owned();
    }
    if !entry.tags.is_empty() && (prefer_calibre_all || info.tags.is_empty()) {
        info.tags = entry
            .tags
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .collect();
    }
    if let Some(ref cov_path) = entry.cover_path
        && (prefer_calibre_all || !has_embedded_cover)
    {
        let _ = fs::create_dir_all(folder);
        let thumb_path = folder.join("cover-thumb.jpg");
        if save_cover_thumbnail_from_file(cov_path, &thumb_path).is_ok() {
            info.cover = thumb_path.to_string_lossy().into_owned();
        }
        info.custom_cover = Some(cov_path.clone());
    }
}

fn enrich_with_sibling_opf_sidecar(
    info: &mut InspectedSource,
    book_file: &Path,
    folder: &Path,
    fallback_title: Option<&str>,
    has_embedded_cover: bool,
) {
    if let Some(stem_sidecar) = find_sibling_stem_opf_sidecar(book_file) {
        enrich_inspected_with_calibre(
            info,
            &stem_sidecar,
            folder,
            true,
            fallback_title,
            has_embedded_cover,
        );
    } else if let Some(calibre_entry) = find_sibling_calibre_sidecar(book_file) {
        enrich_inspected_with_calibre(
            info,
            &calibre_entry,
            folder,
            false,
            fallback_title,
            has_embedded_cover,
        );
    }
}

pub fn inspect_source(source: &Path, folder: &Path) -> Result<InspectedSource> {
    let path = source
        .canonicalize()
        .with_context(|| format!("Couldn't read {}", source.display()))?;
    if path.is_dir() {
        if is_calibre_book_folder(&path) {
            let entry = parse_calibre_book_folder(&path)?;
            let mut info = inspect_source(&entry.primary_file, folder)?;
            enrich_inspected_with_calibre(&mut info, &entry, folder, true, None, false);
            ensure_sort_fields(&mut info);
            return Ok(info);
        }
        let pages = image_paths(&path)?;
        let mut total = 0u64;
        for p in &pages {
            total += fs::metadata(p)?.len();
        }
        let raw_stem = path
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
        let mut info =
            inspected_comic_from_info(&raw_stem, comic_info, direction, pages.len(), total, cover);
        apply_filename_fallback_and_sorts(&mut info, &raw_stem);
        return Ok(info);
    }

    if let Some(archive_kind) = detect_comic_archive_kind(&path) {
        let source_bytes = fs::metadata(&path)?.len();
        let raw_stem = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let mut info = match archive_kind {
            ComicArchiveKind::Cbz => {
                let file = File::open(&path)
                    .with_context(|| format!("Couldn't open CBZ archive {}", path.display()))?;
                let mut archive = zip::ZipArchive::new(file)
                    .with_context(|| format!("Couldn't read CBZ archive {}", path.display()))?;
                let (entries, comic_info_entry) = cbz_scan_central_dir(&archive)?;
                let embedded_ci =
                    read_comic_info_from_zip(&mut archive, comic_info_entry.as_deref());
                let comic_info = with_sibling_comic_info_fallback(embedded_ci, &path);
                let sample_names: Vec<String> = entries
                    .iter()
                    .take(16)
                    .map(|e| e.replace('\\', "/"))
                    .collect();
                let mut first_entry_cache: Option<Vec<u8>> = None;
                let direction = detect_comic_direction_common(
                    &path,
                    entries.len(),
                    &sample_names,
                    &comic_info,
                    |idx| {
                        let bytes = read_zip_entry_bytes(&mut archive, &entries[idx])?;
                        if idx == 0 && first_entry_cache.is_none() {
                            first_entry_cache = Some(bytes.clone());
                        }
                        Some(bytes)
                    },
                );
                let mut cover = String::new();
                let first_bytes =
                    first_entry_cache.or_else(|| read_zip_entry_bytes(&mut archive, &entries[0]));
                if let Some(first_bytes) = first_bytes
                    && !first_bytes.is_empty()
                {
                    fs::create_dir_all(folder)?;
                    let thumb_path = folder.join("cover-thumb.jpg");
                    if save_cover_thumbnail_from_bytes(&first_bytes, &thumb_path).is_ok() {
                        cover = thumb_path.to_string_lossy().into_owned();
                    }
                }
                inspected_comic_from_info(
                    &raw_stem,
                    comic_info,
                    direction,
                    entries.len(),
                    source_bytes,
                    cover,
                )
            }
            ComicArchiveKind::Cbt => {
                let cbt_index = CbtArchiveIndex::open(&path)?;
                let entries = cbt_index.image_entries()?;
                let mut cbt_file = File::open(&path)?;
                let embedded_ci = cbt_index
                    .read_comic_info_with_file(&mut cbt_file)
                    .map(|raw| parse_comic_info_xml(&raw))
                    .unwrap_or_default();
                let comic_info = with_sibling_comic_info_fallback(embedded_ci, &path);
                let sample_names: Vec<String> = entries.iter().take(16).cloned().collect();
                let mut first_entry_cache: Option<Vec<u8>> = None;
                let direction = detect_comic_direction_common(
                    &path,
                    entries.len(),
                    &sample_names,
                    &comic_info,
                    |idx| {
                        let bytes = cbt_index
                            .read_entry_with_file(&mut cbt_file, &entries[idx])
                            .ok()?;
                        if idx == 0 && first_entry_cache.is_none() {
                            first_entry_cache = Some(bytes.clone());
                        }
                        Some(bytes)
                    },
                );
                let mut cover = String::new();
                let first_bytes = first_entry_cache.or_else(|| {
                    cbt_index
                        .read_entry_with_file(&mut cbt_file, &entries[0])
                        .ok()
                });
                if let Some(first_bytes) = first_bytes
                    && !first_bytes.is_empty()
                {
                    fs::create_dir_all(folder)?;
                    let thumb_path = folder.join("cover-thumb.jpg");
                    if save_cover_thumbnail_from_bytes(&first_bytes, &thumb_path).is_ok() {
                        cover = thumb_path.to_string_lossy().into_owned();
                    }
                }
                inspected_comic_from_info(
                    &raw_stem,
                    comic_info,
                    direction,
                    entries.len(),
                    source_bytes,
                    cover,
                )
            }
            ComicArchiveKind::Cbr | ComicArchiveKind::Cb7 => {
                let inspected = inspect_cbr_or_cb7(&path)?;
                let embedded_ci = inspected
                    .comic_info_xml
                    .as_deref()
                    .map(parse_comic_info_xml)
                    .unwrap_or_default();
                let comic_info = with_sibling_comic_info_fallback(embedded_ci, &path);
                let sample_names: Vec<String> =
                    inspected.entries.iter().take(16).cloned().collect();
                let mut batch_samples: Option<HashMap<String, Vec<u8>>> = None;
                let direction = detect_comic_direction_common(
                    &path,
                    inspected.entries.len(),
                    &sample_names,
                    &comic_info,
                    |idx| {
                        if idx == 0 {
                            inspected.first_image_bytes.clone()
                        } else if inspected.is_solid {
                            // Avoid decompressing an entire solid RAR/7z just for direction sampling
                            None
                        } else {
                            let cache = batch_samples.get_or_insert_with(|| {
                                let keys: Vec<&str> =
                                    visual_sample_indices(inspected.entries.len())
                                        .into_iter()
                                        .filter(|&i| i > 0)
                                        .filter_map(|i| {
                                            inspected.entries.get(i).map(String::as_str)
                                        })
                                        .collect();
                                read_cbr_or_cb7_sample_pages(&path, &keys)
                            });
                            inspected.entries.get(idx).and_then(|key| cache.remove(key))
                        }
                    },
                );
                let mut cover = String::new();
                if let Some(first_bytes) = inspected.first_image_bytes.as_deref()
                    && !first_bytes.is_empty()
                {
                    fs::create_dir_all(folder)?;
                    let thumb_path = folder.join("cover-thumb.jpg");
                    if save_cover_thumbnail_from_bytes(first_bytes, &thumb_path).is_ok() {
                        cover = thumb_path.to_string_lossy().into_owned();
                    }
                }
                inspected_comic_from_info(
                    &raw_stem,
                    comic_info,
                    direction,
                    inspected.entries.len(),
                    source_bytes,
                    cover,
                )
            }
        };
        let has_cover = !info.cover.is_empty();
        enrich_with_sibling_opf_sidecar(&mut info, &path, folder, Some(&raw_stem), has_cover);
        apply_filename_fallback_and_sorts(&mut info, &raw_stem);
        return Ok(info);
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
        .trim_end_matches(".fb2")
        .to_owned();

    if ext == "pdf" {
        let PdfUiInspection {
            info: pdf_meta,
            is_comic: is_pdf_comic,
            cover: extracted_pdf_cov,
            index: pdf_index,
            page_nodes,
            parsed_hayro,
        } = inspect_pdf_for_ui(&path)?;

        let mut cover = String::new();
        let has_embedded_cover = extracted_pdf_cov.is_some();
        if let Some(cov_out) = extracted_pdf_cov {
            fs::create_dir_all(folder)?;
            let thumb_path = folder.join("cover-thumb.jpg");
            let saved = match cov_out {
                PdfPageOutput::RawJpeg(bytes) if !bytes.is_empty() => {
                    save_cover_thumbnail_from_bytes(&bytes, &thumb_path).is_ok()
                }
                PdfPageOutput::Rgb(rgb) => save_cover_thumbnail_from_rgb(&rgb, &thumb_path).is_ok(),
                PdfPageOutput::RawJpeg(_) => false,
            };
            if saved {
                cover = thumb_path.to_string_lossy().into_owned();
            }
        }

        let sibling_ci = read_sibling_comic_info(&path);
        let pages = pdf_meta.page_count;
        let (kind, pdf_detected_comic, direction) = if is_pdf_comic {
            let empty_ci = ComicInfo::default();
            let ci_ref = sibling_ci.as_ref().unwrap_or(&empty_ci);
            let dir = detect_comic_direction_pdf(
                &path,
                pages,
                ci_ref,
                pdf_index,
                &page_nodes,
                parsed_hayro,
            );
            ("comic".into(), true, dir)
        } else {
            ("book".into(), false, "ltr".into())
        };

        let mut info = InspectedSource {
            kind,
            title: pdf_meta.title,
            author: pdf_meta.author,
            series: String::new(),
            series_index: String::new(),
            isbn: String::new(),
            asin: String::new(),
            description: pdf_meta.subject.trim().to_owned(),
            publisher: String::new(),
            pub_date: String::new(),
            language: String::new(),
            tags: Vec::new(),
            sort_title: String::new(),
            author_sort: String::new(),
            direction,
            pages,
            source_bytes,
            cover,
            custom_cover: None,
            pdf_detected_comic,
        };
        if let Some(ref ci) = sibling_ci {
            apply_comic_info_enrichment(&mut info, ci);
        }
        enrich_with_sibling_opf_sidecar(
            &mut info,
            &path,
            folder,
            Some(&fallback_title),
            has_embedded_cover,
        );
        apply_filename_fallback_and_sorts(&mut info, &fallback_title);
        if info.cover.is_empty() {
            let series_lbl = if info.series.is_empty() {
                None
            } else if info.series_index.is_empty() {
                Some(info.series.clone())
            } else {
                Some(format!("{} · Book {}", info.series, info.series_index))
            };
            if let Ok(bytes) =
                generate_typographic_cover_jpeg(&info.title, &info.author, series_lbl.as_deref())
                && !bytes.is_empty()
            {
                fs::create_dir_all(folder)?;
                let thumb_path = folder.join("cover-thumb.jpg");
                if save_cover_thumbnail_from_bytes(&bytes, &thumb_path).is_ok() {
                    info.cover = thumb_path.to_string_lossy().into_owned();
                }
            }
        }
        return Ok(info);
    }

    let parsed = if detect_doc_format(&path).is_some() {
        let doc = inspect_doc_file(&path, &fallback_title)?;
        ParsedBookMetadata {
            title: doc.title,
            author: doc.author,
            series: doc.series,
            series_index: doc.series_index,
            isbn: doc.isbn,
            asin: doc.asin,
            description: String::new(),
            publisher: String::new(),
            pub_date: String::new(),
            language: String::new(),
            tags: Vec::new(),
            sort_title: String::new(),
            author_sort: String::new(),
            direction: doc.direction,
            cover: doc.cover,
        }
    } else {
        match ext.as_str() {
            "epub" => inspect_epub(&path, &fallback_title)?,
            "mobi" | "azw3" | "azw" | "prc" => inspect_mobi(&path, &fallback_title)?,
            "kfx" => inspect_kfx(&path, &fallback_title)?,
            _ => bail!(
                "Choose a folder of images, or a CBZ, CBR, CB7, CBT, EPUB, FB2, DOCX, ODT, MD, HTML, RTF, TXT, TEX, ORG, ADOC, PDF, MOBI, AZW3, or KFX file."
            ),
        }
    };

    let has_embedded_cover = parsed.cover.is_some();
    let mut cover = String::new();
    if let Some((cover_ext, bytes)) = parsed.cover
        && !bytes.is_empty()
    {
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

    let mut info = InspectedSource {
        kind: "book".into(),
        title: parsed.title,
        author: parsed.author,
        series: parsed.series,
        series_index: parsed.series_index,
        isbn: parsed.isbn,
        asin: parsed.asin,
        description: parsed.description,
        publisher: parsed.publisher,
        pub_date: parsed.pub_date,
        language: parsed.language,
        tags: parsed.tags,
        sort_title: parsed.sort_title,
        author_sort: parsed.author_sort,
        direction: parsed.direction,
        pages: 0,
        source_bytes,
        cover,
        custom_cover: None,
        pdf_detected_comic: false,
    };
    enrich_with_sibling_opf_sidecar(
        &mut info,
        &path,
        folder,
        Some(&fallback_title),
        has_embedded_cover,
    );
    apply_filename_fallback_and_sorts(&mut info, &fallback_title);
    if info.cover.is_empty() {
        let series_lbl = if info.series.is_empty() {
            None
        } else if info.series_index.is_empty() {
            Some(info.series.clone())
        } else {
            Some(format!("{} · Book {}", info.series, info.series_index))
        };
        if let Ok(bytes) =
            generate_typographic_cover_jpeg(&info.title, &info.author, series_lbl.as_deref())
            && !bytes.is_empty()
        {
            fs::create_dir_all(folder)?;
            let thumb_path = folder.join("cover-thumb.jpg");
            if save_cover_thumbnail_from_bytes(&bytes, &thumb_path).is_ok() {
                info.cover = thumb_path.to_string_lossy().into_owned();
            } else {
                let cover_path = folder.join("source-cover.jpg");
                fs::write(&cover_path, bytes)?;
                info.cover = cover_path.to_string_lossy().into_owned();
            }
        }
    }
    Ok(info)
}

const MAX_CUSTOM_COVER_BYTES: usize = 32 * 1024 * 1024;

/// Normalize raw cover image bytes (optionally center-cropping to the 2:3 Kindle
/// aspect ratio) and save as an opaque baseline JPEG at `folder/custom-cover.jpg`.
pub fn apply_custom_cover_bytes(
    folder: &Path,
    raw_bytes: &[u8],
    crop_to_kindle: bool,
) -> Result<PathBuf> {
    if raw_bytes.is_empty() {
        bail!("Cover image data is empty.");
    }
    if raw_bytes.len() > MAX_CUSTOM_COVER_BYTES {
        bail!("Cover image exceeds 32 MB limit.");
    }
    let normalized = if crop_to_kindle {
        crop_cover_to_kindle_ratio(raw_bytes)?
    } else {
        let reader = ImageReader::new(Cursor::new(raw_bytes))
            .with_guessed_format()
            .context("Unsupported cover image format.")?;
        let mut decoder = reader.into_decoder().context("Invalid cover image.")?;
        let orientation = decoder
            .orientation()
            .unwrap_or(image::metadata::Orientation::NoTransforms);
        let mut img = DynamicImage::from_decoder(decoder)?;
        if orientation != image::metadata::Orientation::NoTransforms {
            img.apply_orientation(orientation);
        }
        let mut rgb = into_flatten_to_rgb(img);
        if rgb.width() == 0 || rgb.height() == 0 {
            bail!("Cover image has zero dimensions.");
        }
        if rgb.width() > 1200 || rgb.height() > 1800 {
            let sx = 1200.0 / f64::from(rgb.width());
            let sy = 1800.0 / f64::from(rgb.height());
            let scale = sx.min(sy);
            let nw = ((f64::from(rgb.width()) * scale).round() as u32).max(1);
            let nh = ((f64::from(rgb.height()) * scale).round() as u32).max(1);
            rgb = resize_rgb_fast(&rgb, nw, nh, ResamplingFunction::Lanczos3);
        }
        encode_opaque_jpeg_rgb(&rgb, 88)?
    };
    fs::create_dir_all(folder)
        .with_context(|| format!("Couldn't create book folder {}", folder.display()))?;
    // Use a unique filename so CachedBookCoverView always detects replacements/crops immediately,
    // and prune prior `custom-cover*.jpg` files after committing the new cover.
    let short_id = &Uuid::new_v4().simple().to_string()[..8];
    let dest = folder.join(format!("custom-cover-{short_id}.jpg"));
    let tmp = folder.join(format!("custom-cover-{short_id}.tmp"));
    fs::write(&tmp, &normalized)
        .with_context(|| format!("Couldn't write custom cover {}", dest.display()))?;
    crate::platform::replace_file(&tmp, &dest)?;
    if let Ok(entries) = fs::read_dir(folder) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p == dest {
                continue;
            }
            if let Some(name) = p.file_name().and_then(|n| n.to_str())
                && name.starts_with("custom-cover")
                && name.ends_with(".jpg")
            {
                let _ = fs::remove_file(&p);
            }
        }
    }
    Ok(dest)
}

#[cfg(test)]
pub fn convert<F>(job: &ConvertJob, folder: &Path, progress: F) -> Result<ConversionResult>
where
    F: FnMut(&str, &str, f32),
{
    convert_cancellable(job, folder, None, progress)
}

pub fn convert_cancellable<F>(
    job: &ConvertJob,
    folder: &Path,
    cancel: Option<&AtomicBool>,
    mut raw_progress: F,
) -> Result<ConversionResult>
where
    F: FnMut(&str, &str, f32),
{
    check_cancelled(cancel)?;
    let mut high_water = 0.0f32;
    let mut progress = move |stage: &str, msg: &str, frac: f32| {
        let clamped = frac.clamp(0.0, 1.0).max(high_water);
        high_water = clamped;
        raw_progress(stage, msg, clamped);
    };
    let raw_source = job
        .source
        .canonicalize()
        .with_context(|| format!("Couldn't read {}", job.source.display()))?;
    let (source, calibre_fallback_cover) =
        if raw_source.is_dir() && is_calibre_book_folder(&raw_source) {
            let entry = parse_calibre_book_folder(&raw_source)?;
            let primary = entry
                .primary_file
                .canonicalize()
                .with_context(|| format!("Couldn't read {}", entry.primary_file.display()))?;
            (primary, entry.cover_path)
        } else {
            (raw_source, None)
        };
    fs::create_dir_all(folder)?;

    let effective_custom_cover = job
        .custom_cover
        .as_deref()
        .or(calibre_fallback_cover.as_deref());
    let normalized_asin = normalize_asin(&job.asin).or_else(|| {
        let trimmed = job.asin.trim().to_ascii_uppercase();
        crate::engine::kfx::is_valid_pdoc_id(&trimmed).then_some(trimmed)
    });
    let custom_cover_sig = effective_custom_cover.map(|p| {
        let meta = fs::metadata(p).ok();
        let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let mtime = meta
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{}:{len}:{mtime}", p.display())
    });
    let typography_fp = job.typography.fingerprint();
    #[derive(Serialize)]
    struct ConversionFingerprintSettings<'a> {
        asin: &'a str,
        author: &'a str,
        author_sort: &'a str,
        auto_contrast: bool,
        auto_generate_covers: bool,
        auto_stitch_spreads: bool,
        clean_scans: bool,
        comic_gamma_pct: u16,
        comic_sharpen: &'a str,
        compress: bool,
        crop_margins: bool,
        custom_cover: &'a str,
        description: &'a str,
        direction: &'a str,
        engine_version: u32,
        facing_pages: bool,
        generate_wordwise: bool,
        generate_xray: bool,
        hdv_tiles: bool,
        kindle_model: &'a str,
        language: &'a str,
        one_bit_bw: bool,
        panel_mode: &'a str,
        pdf_comic: bool,
        pdf_reflow: bool,
        pub_date: &'a str,
        publisher: &'a str,
        rainbow_eraser: bool,
        series: &'a str,
        series_index: &'a str,
        series_title_format: &'a str,
        slice_webtoons: bool,
        sort_title: &'a str,
        spread_mode: &'a str,
        tags: &'a [String],
        thumbnails: bool,
        title: &'a str,
        trim_leading_pages: usize,
        trim_trailing_pages: usize,
        typography: &'a str,
        webtoon_scroll: bool,
        wordwise_difficulty: u8,
    }
    let settings = ConversionFingerprintSettings {
        asin: normalized_asin.as_deref().unwrap_or(""),
        author: &job.author,
        author_sort: &job.author_sort,
        auto_contrast: job.auto_contrast,
        auto_generate_covers: job.auto_generate_covers,
        auto_stitch_spreads: job.auto_stitch_spreads,
        clean_scans: job.clean_scans,
        comic_gamma_pct: job.comic_gamma_pct,
        comic_sharpen: job.comic_sharpen.as_str(),
        compress: job.compress,
        crop_margins: job.crop_margins,
        custom_cover: custom_cover_sig.as_deref().unwrap_or(""),
        description: &job.description,
        direction: &job.direction,
        engine_version: 12,
        facing_pages: job.facing_pages,
        generate_wordwise: job.generate_wordwise,
        generate_xray: job.generate_xray,
        hdv_tiles: job.hdv_tiles,
        kindle_model: job.kindle_model.as_str(),
        language: &job.language,
        one_bit_bw: job.one_bit_bw,
        panel_mode: job.panel_mode.as_str(),
        pdf_comic: job.pdf_comic,
        pdf_reflow: job.pdf_reflow,
        pub_date: &job.pub_date,
        publisher: &job.publisher,
        rainbow_eraser: job.rainbow_eraser,
        series: &job.series,
        series_index: &job.series_index,
        series_title_format: job.series_title_format.as_str(),
        slice_webtoons: job.slice_webtoons,
        sort_title: &job.sort_title,
        spread_mode: job.spread_mode.as_str(),
        tags: &job.tags,
        thumbnails: job.thumbnails,
        title: &job.title,
        trim_leading_pages: job.trim_leading_pages,
        trim_trailing_pages: job.trim_trailing_pages,
        typography: &typography_fp,
        webtoon_scroll: job.webtoon_scroll,
        wordwise_difficulty: job.wordwise_difficulty,
    };
    let settings_json = serde_json::to_string(&settings)?;

    progress("converting", "Scanning original files…", 0.01);
    let folder_image_paths = if source.is_dir() {
        image_paths(&source)?
    } else {
        Vec::new()
    };
    let (paths, root) = if source.is_dir() {
        (
            comic_dir_fingerprint_paths_from(&source, &folder_image_paths),
            source.as_path(),
        )
    } else {
        (
            file_fingerprint_paths(&source),
            source.parent().unwrap_or(Path::new("/")),
        )
    };
    let (fingerprint, originals) = source_fingerprint(&paths, root, &settings_json)?;
    check_cancelled(cancel)?;

    let manifest_path = folder.join("manifest.json");
    if manifest_path.exists()
        && let Ok(raw) = fs::read_to_string(&manifest_path)
        && let Ok(mut manifest) = serde_json::from_str::<ConversionResult>(&raw)
    {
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

    check_cancelled(cancel)?;
    let started = Instant::now();
    let (
        final_output,
        pending,
        result_hash,
        result_bytes,
        result_pages,
        result_title,
        cover,
        img_src,
        img_out,
    );
    let mut pending_guard;

    let mut pending_cover_bytes: Option<Vec<u8>> = None;
    let mut pending_ui_cover_jpeg: Option<Vec<u8>> = None;
    let mut pending_sidecars: Option<KindleSidecarBundle> = None;

    let is_pdf_comic = is_pdf_path(&source) && job.pdf_comic;
    let treat_as_comic = is_comic_source(&source) || is_pdf_comic;

    if treat_as_comic {
        let archive_kind = if is_pdf_comic {
            None
        } else {
            detect_comic_archive_kind(&source)
        };
        let pdf_doc = if is_pdf_comic {
            progress("converting", "Opening comic PDF…", 0.02);
            Some(PdfComicDocument::open_lazy(&source)?)
        } else {
            None
        };
        let (cbz_entries, cbz_comic_info) = if archive_kind == Some(ComicArchiveKind::Cbz) {
            progress("converting", "Reading CBZ archive index…", 0.02);
            let file = File::open(&source)
                .with_context(|| format!("Couldn't open CBZ archive {}", source.display()))?;
            let mut archive = zip::ZipArchive::new(file)
                .with_context(|| format!("Couldn't read CBZ archive {}", source.display()))?;
            let (entries, ci_entry) = cbz_scan_central_dir(&archive)?;
            let embedded = read_comic_info_from_zip(&mut archive, ci_entry.as_deref());
            (Some(entries), Some(embedded))
        } else {
            (None, None)
        };
        let (cbt_index, cbt_entries, cbt_comic_info) =
            if archive_kind == Some(ComicArchiveKind::Cbt) {
                progress("converting", "Indexing CBT archive…", 0.02);
                let idx = CbtArchiveIndex::open(&source)?;
                let entries = idx.image_entries()?;
                let mut cbt_file = File::open(&source)?;
                let embedded = idx
                    .read_comic_info_with_file(&mut cbt_file)
                    .map(|raw| parse_comic_info_xml(&raw))
                    .unwrap_or_default();
                (Some(idx), Some(entries), Some(embedded))
            } else {
                (None, None, None)
            };
        let streamed_archive = if matches!(
            archive_kind,
            Some(ComicArchiveKind::Cbr | ComicArchiveKind::Cb7)
        ) {
            progress("converting", "Unpacking comic archive…", 0.02);
            check_cancelled(cancel)?;
            Some(PreparedArchiveStream::open(
                &source,
                job.trim_leading_pages,
                job.trim_trailing_pages,
            )?)
        } else {
            None
        };

        let prep_base = 0.03f32;
        let raw_total_pages = if let Some(ref doc) = pdf_doc {
            doc.page_count()
        } else if let Some(ref stream) = streamed_archive {
            stream.raw_total_pages()
        } else {
            cbz_entries
                .as_ref()
                .or(cbt_entries.as_ref())
                .map_or_else(|| folder_image_paths.len(), Vec::len)
        };
        let total_pages = raw_total_pages
            .saturating_sub(job.trim_leading_pages)
            .saturating_sub(job.trim_trailing_pages)
            .max(1);
        progress(
            "converting",
            &format!("Preparing page 1 of {total_pages}…"),
            prep_base,
        );

        let compress = job.compress;
        let kfx_defaults = ComicKfxOptions::default();
        let derived_req = DerivedAssetRequest {
            thumbnails: job.thumbnails,
            guided_view: job.panel_mode == ComicPanelMode::GuidedView,
            rtl: job.direction == "rtl",
            hdv_tiles: job.hdv_tiles,
            hdv_threshold: kfx_defaults.hdv_tile_threshold,
            hdv_tile_size: kfx_defaults.hdv_tile_size,
            hdv_tile_padding: kfx_defaults.hdv_tile_padding,
        };
        let pre_comic_info_chapters: Vec<usize> = cbz_comic_info
            .as_ref()
            .or(cbt_comic_info.as_ref())
            .map(|ci| ci.chapter_starts.clone())
            .unwrap_or_default();
        let img_options = ImageOptions {
            compress,
            direction: job.direction.clone(),
            spread_mode: job.spread_mode,
            crop_margins: job.crop_margins,
            // Slice tall vertical webtoon strips (`h/w >= 2.0`) into screen-proportional segments
            // even when native `webtoon_scroll` is active: Kindle's `WebtoonsReadingViewController`
            // scales each KFX section to fit the viewport height before stitching sections into a
            // continuous vertical scroll, so unsliced `800×4400` pages render as a skinny ~24%-wide
            // column whereas sliced `800×1100` segments fill 100% viewport width seamlessly.
            slice_webtoons: job.slice_webtoons || job.webtoon_scroll,
            rainbow_eraser: job.rainbow_eraser,
            clean_scans: job.clean_scans,
            one_bit_bw: job.one_bit_bw,
            auto_stitch_spreads: job.auto_stitch_spreads,
            chapter_starts: pre_comic_info_chapters,
            comic_sharpen: job.comic_sharpen,
            comic_gamma_pct: if job.comic_gamma_pct == 0 {
                100
            } else {
                job.comic_gamma_pct
            },
            kindle_model: job.kindle_model,
            trim_leading_pages: job.trim_leading_pages,
            trim_trailing_pages: job.trim_trailing_pages,
            derived: derived_req,
        };

        // Single shared MediaSpool for both Stage 1 (pages) and Stage 2 (thumbnails / HDV tiles).
        let spool = Mutex::new(MediaSpool::new(folder.join("pages.spool")));
        let prep_span = 0.70 - prep_base;
        check_cancelled(cancel)?;
        let (stats_tx, stats_rx) = std::sync::mpsc::channel::<PrepareStats>();
        let (mut pages, mut precomputed, streamed_ci_xml) = std::thread::scope(
            |s| -> Result<(
                Vec<PreparedPage>,
                Vec<PrecomputedPageAssets>,
                Option<String>,
            )> {
                let spool_ref = &spool;
                let opts_ref = &img_options;
                let handle = if let Some(stream) = streamed_archive {
                    s.spawn(move || {
                        prepare_streamed_archive_with_derived_cancellable(
                            stream,
                            opts_ref,
                            Some(spool_ref),
                            cancel,
                            move |stats| {
                                let _ = stats_tx.send(stats);
                            },
                        )
                    })
                } else {
                    let comic_inputs = if let Some(ref doc) = pdf_doc {
                        let (mw, mh) = job.kindle_model.dimensions();
                        let target_max_dim = mw.max(mh).max(1680);
                        ComicPageInputs::Pdf {
                            doc,
                            target_max_dim,
                        }
                    } else if let Some(entries) = &cbz_entries {
                        ComicPageInputs::Cbz {
                            archive_path: &source,
                            entries,
                        }
                    } else if let (Some(idx), Some(entries)) = (&cbt_index, &cbt_entries) {
                        ComicPageInputs::CbtIndexed {
                            archive_path: &source,
                            index: idx,
                            entries,
                        }
                    } else {
                        ComicPageInputs::Folder {
                            root: &source,
                            paths: &folder_image_paths,
                        }
                    };
                    s.spawn(move || {
                        let (p, pre) = prepare_comic_with_derived_cancellable(
                            comic_inputs,
                            opts_ref,
                            Some(spool_ref),
                            cancel,
                            move |stats| {
                                let _ = stats_tx.send(stats);
                            },
                        )?;
                        Ok((p, pre, None))
                    })
                };
                let is_streamed_unpack = matches!(
                    archive_kind,
                    Some(ComicArchiveKind::Cbr | ComicArchiveKind::Cb7)
                );
                let mut prep_throttler =
                    crate::engine::progress::ProgressThrottler::default_cadence();
                while let Ok(stats) = stats_rx.recv() {
                    if stats.total > 8 && !prep_throttler.should_emit(stats.done, stats.total) {
                        continue;
                    }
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
                    let mode_note = if is_pdf_comic {
                        " (PDF)"
                    } else if is_streamed_unpack {
                        " (unpacking)"
                    } else {
                        ""
                    };
                    progress(
                        "converting",
                        &format!(
                            "Preparing page {} of {}{mode_note}{pct_note}",
                            stats.done, stats.total
                        ),
                        prep_base + prep_span * (stats.done as f32 / stats.total.max(1) as f32),
                    );
                }
                handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("Comic preparation worker panicked."))?
            },
        )?;
        drop(pdf_doc);
        drop(cbt_index);
        check_cancelled(cancel)?;
        if pages.is_empty() {
            bail!("A comic needs at least one image.");
        }

        let comic_info = if is_pdf_comic {
            read_sibling_comic_info(&source).unwrap_or_default()
        } else {
            match archive_kind {
                Some(ComicArchiveKind::Cbz) => {
                    with_sibling_comic_info_fallback(cbz_comic_info.unwrap_or_default(), &source)
                }
                Some(ComicArchiveKind::Cbt) => {
                    with_sibling_comic_info_fallback(cbt_comic_info.unwrap_or_default(), &source)
                }
                Some(ComicArchiveKind::Cbr | ComicArchiveKind::Cb7) => {
                    let embedded = streamed_ci_xml
                        .as_deref()
                        .map(parse_comic_info_xml)
                        .unwrap_or_default();
                    with_sibling_comic_info_fallback(embedded, &source)
                }
                None => read_comic_info_folder(&source),
            }
        };

        // Stage UI cover thumbnail + Kindle system/thumbnails sidecar in ONE cover decode
        let cover_path = folder.join("cover.jpg");
        let custom_cov_bytes = effective_custom_cover.and_then(|p| load_custom_cover_jpeg(p).ok());
        let cover_bytes = match custom_cov_bytes.as_ref() {
            Some(bytes) => bytes.clone(),
            None => pages[0].blob.read_bytes()?,
        };
        img_src = Some(pages.iter().map(|p| p.source_bytes).sum());
        img_out = Some(pages.iter().map(|p| p.bytes).sum());

        let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
        let identity = Uuid::new_v5(&job_uuid, fingerprint.as_bytes()).to_string();
        let synthetic_comic_id = Uuid::parse_str(&identity)
            .unwrap_or(job_uuid)
            .simple()
            .to_string()
            .to_uppercase();
        let (eff_asin, eff_cde) = crate::engine::kfx::resolve_asin_and_cde(
            normalized_asin.as_deref(),
            synthetic_comic_id,
            "EBOK",
            "PDOC",
        );
        check_cancelled(cancel)?;
        progress("converting", "Preparing cover & Kindle thumbnail…", 0.70);
        let (sidecar_bundle, ui_thumb) =
            build_cover_thumbnails_once(&cover_bytes, &eff_asin, eff_cde);
        if let Some(thumb_jpg) = ui_thumb {
            pending_ui_cover_jpeg = Some(thumb_jpg);
        } else {
            pending_cover_bytes = Some(cover_bytes);
        }
        pending_sidecars = Some(sidecar_bundle);

        let mut page_annotations: Vec<ComicPageAnnotations> = pages
            .iter()
            .map(|page| {
                let side = if job.auto_stitch_spreads && page.width > page.height && !page.was_split
                {
                    Some(SpreadSide::Center)
                } else {
                    comic_info
                        .page_spread_sides
                        .get(&page.source_page_index)
                        .copied()
                        .filter(|s| !(page.was_split && *s == SpreadSide::Center))
                };
                ComicPageAnnotations {
                    spread_side: side,
                    ..Default::default()
                }
            })
            .collect();
        if page_annotations.iter().all(|a| a.spread_side.is_none()) {
            page_annotations.clear();
        }
        let eff_series = if !job.series.trim().is_empty() {
            Some(job.series.trim().to_owned())
        } else {
            comic_info.series
        };
        let eff_series_pos = if !job.series_index.trim().is_empty() {
            Some(job.series_index.trim().to_owned())
        } else {
            comic_info.series_index
        };
        let eff_language = if !job.language.trim().is_empty() {
            Some(job.language.trim().to_owned())
        } else {
            comic_info.language
        };
        let eff_publisher = if !job.publisher.trim().is_empty() {
            Some(job.publisher.trim().to_owned())
        } else {
            comic_info.publisher
        };
        let eff_description = if !job.description.trim().is_empty() {
            Some(job.description.trim().to_owned())
        } else {
            comic_info.summary
        };
        let eff_issue_date = if !job.pub_date.trim().is_empty() {
            Some(job.pub_date.trim().to_owned())
        } else {
            comic_info.issue_date
        };
        let (eff_title, eff_sort_title) = resolve_series_kfx_metadata(
            &job.title,
            &job.sort_title,
            eff_series.as_deref().unwrap_or(""),
            eff_series_pos.as_deref().unwrap_or(""),
            job.series_title_format,
        );
        let eff_author_sort =
            (!job.author_sort.trim().is_empty()).then(|| job.author_sort.trim().to_owned());
        let eff_tags: Vec<String> = {
            let job_tags: Vec<String> = job
                .tags
                .iter()
                .map(String::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .collect();
            if !job_tags.is_empty() {
                job_tags
            } else {
                comic_info.tags
            }
        };
        let has_tall_webtoon_strips = pages.iter().any(|p| {
            p.was_webtoon_sliced || (p.width >= 64 && (p.height as f32) / (p.width as f32) >= 2.0)
        });
        let effective_webtoon_scroll = job.webtoon_scroll && has_tall_webtoon_strips;
        let facing = job.facing_pages && !effective_webtoon_scroll;
        let comic_opts = ComicKfxOptions {
            panel_mode: job.panel_mode,
            facing_pages: facing,
            webtoon_scroll: effective_webtoon_scroll,
            hdv_tiles: job.hdv_tiles,
            thumbnails: job.thumbnails,
            auto_crop: job.crop_margins,
            auto_contrast: job.auto_contrast,
            page_annotations,
            extra_metadata: ComicExtraMetadata {
                language: eff_language,
                publisher: eff_publisher,
                description: eff_description,
                issue_date: eff_issue_date,
                illustrator: comic_info.illustrator,
                series_name: eff_series,
                series_position: eff_series_pos,
                sort_title: eff_sort_title,
                author_sort: eff_author_sort,
                tags: eff_tags,
                ..Default::default()
            },
            custom_cover_jpeg: custom_cov_bytes,
            ..Default::default()
        };

        check_cancelled(cancel)?;
        final_output = folder.join("book.kfx");
        pending = folder.join("book.pending.kfx");
        pending_guard = PendingFileGuard::new(pending.clone());
        let summary = write_comic_kfx_with_options_cancellable(
            &mut pages,
            &pending,
            &eff_title,
            &job.author,
            &job.direction,
            &identity,
            normalized_asin.as_deref(),
            &comic_opts,
            Some(&mut precomputed),
            Some(&spool),
            cancel,
            |msg, frac| {
                progress("converting", msg, 0.70 + 0.28 * frac.clamp(0.0, 1.0));
            },
        )?;
        drop(precomputed);
        drop(pages);
        drop(spool);
        result_hash = summary.content_hash;
        result_bytes = summary.bytes;
        result_pages = summary.pages;
        result_title = eff_title;
        cover = Some(cover_path.to_string_lossy().into_owned());
    } else {
        let ext = source
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let custom_cov_bytes = effective_custom_cover.and_then(|p| load_custom_cover_jpeg(p).ok());
        let override_css = job.typography.build_override_css();
        let (eff_title, eff_sort_title) = resolve_series_kfx_metadata(
            &job.title,
            &job.sort_title,
            &job.series,
            &job.series_index,
            job.series_title_format,
        );
        let overrides = EpubCompileOverrides {
            series: (!job.series.trim().is_empty()).then_some(job.series.trim()),
            series_index: (!job.series_index.trim().is_empty()).then_some(job.series_index.trim()),
            description: (!job.description.trim().is_empty()).then_some(job.description.trim()),
            publisher: (!job.publisher.trim().is_empty()).then_some(job.publisher.trim()),
            pub_date: (!job.pub_date.trim().is_empty()).then_some(job.pub_date.trim()),
            language: (!job.language.trim().is_empty()).then_some(job.language.trim()),
            tags: &job.tags,
            sort_title: eff_sort_title.as_deref(),
            author_sort: (!job.author_sort.trim().is_empty()).then_some(job.author_sort.trim()),
            custom_cover_jpeg: custom_cov_bytes.as_deref(),
            auto_generate_cover: job.auto_generate_covers,
            override_css: (!override_css.is_empty()).then_some(override_css.as_str()),
            auto_drop_caps: job.typography.drop_caps,
            generate_xray: job.generate_xray,
            generate_wordwise: job.generate_wordwise,
            wordwise_difficulty: job.wordwise_difficulty.clamp(1, 5),
        };
        let mut updated_cover: Option<String> = None;
        if let Some(ref bytes) = custom_cov_bytes {
            pending_cover_bytes = Some(bytes.clone());
            updated_cover = Some(folder.join("cover.jpg").to_string_lossy().into_owned());
        }
        img_src = None;
        img_out = None;
        check_cancelled(cancel)?;

        if detect_doc_format(&source).is_some() {
            final_output = folder.join("book.kfx");
            pending = folder.join("book.pending.kfx");
            pending_guard = PendingFileGuard::new(pending.clone());
            let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
            let identity = Uuid::new_v5(&job_uuid, fingerprint.as_bytes()).to_string();
            check_cancelled(cancel)?;
            let (summary, sidecars) = compile_doc_to_kfx_with_overrides(
                &source,
                &pending,
                &eff_title,
                &job.author,
                &identity,
                normalized_asin.as_deref(),
                &overrides,
                |msg, frac| {
                    progress("converting", msg, 0.03 + 0.94 * frac.clamp(0.0, 1.0));
                },
            )?;
            check_cancelled(cancel)?;
            pending_sidecars = Some(sidecars);
            result_hash = summary.content_hash;
            result_bytes = summary.bytes;
            result_pages = summary.pages;
        } else {
            match ext.as_str() {
                "epub" => {
                    final_output = folder.join("book.kfx");
                    pending = folder.join("book.pending.kfx");
                    pending_guard = PendingFileGuard::new(pending.clone());
                    let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
                    let identity = Uuid::new_v5(&job_uuid, fingerprint.as_bytes()).to_string();
                    check_cancelled(cancel)?;
                    let (summary, sidecars) = compile_epub_to_kfx_with_overrides(
                        &source,
                        &pending,
                        &eff_title,
                        &job.author,
                        &identity,
                        normalized_asin.as_deref(),
                        &overrides,
                        |msg, frac| {
                            progress("converting", msg, 0.03 + 0.94 * frac.clamp(0.0, 1.0));
                        },
                    )?;
                    check_cancelled(cancel)?;
                    pending_sidecars = Some(sidecars);
                    result_hash = summary.content_hash;
                    result_bytes = summary.bytes;
                    result_pages = summary.pages;
                }
                "pdf" => {
                    final_output = folder.join("book.kfx");
                    pending = folder.join("book.pending.kfx");
                    pending_guard = PendingFileGuard::new(pending.clone());
                    let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
                    let identity = Uuid::new_v5(&job_uuid, fingerprint.as_bytes()).to_string();
                    check_cancelled(cancel)?;
                    let reflow_result = if job.pdf_reflow {
                        compile_pdf_reflow_to_kfx_with_overrides(
                            &source,
                            &pending,
                            &eff_title,
                            &job.author,
                            &identity,
                            normalized_asin.as_deref(),
                            &overrides,
                            |msg, frac| {
                                progress("converting", msg, 0.03 + 0.94 * frac.clamp(0.0, 1.0));
                            },
                        )
                        .ok()
                    } else {
                        None
                    };
                    if let Some((summary, sidecars)) = reflow_result {
                        check_cancelled(cancel)?;
                        pending_sidecars = Some(sidecars);
                        result_hash = summary.content_hash;
                        result_bytes = summary.bytes;
                        result_pages = summary.pages;
                    } else {
                        check_cancelled(cancel)?;
                        let (summary, extracted_pdf_cov) =
                            compile_pdf_to_kfx_with_overrides_and_cover(
                                &source,
                                &pending,
                                &eff_title,
                                &job.author,
                                &identity,
                                normalized_asin.as_deref(),
                                &overrides,
                                custom_cov_bytes.is_none(),
                                |msg, frac| {
                                    progress("converting", msg, 0.03 + 0.93 * frac.clamp(0.0, 1.0));
                                },
                            )?;
                        let pdf_cov_slice: Option<&[u8]> =
                            custom_cov_bytes.as_deref().or(extracted_pdf_cov.as_deref());
                        check_cancelled(cancel)?;
                        if let Some(cov_bytes) = pdf_cov_slice {
                            progress("converting", "Generating cover thumbnail sidecar…", 0.97);
                            let synthetic_pdf_id = Uuid::parse_str(&identity)
                                .unwrap_or(job_uuid)
                                .simple()
                                .to_string()
                                .to_uppercase();
                            let (eff_asin, eff_cde) = crate::engine::kfx::resolve_asin_and_cde(
                                normalized_asin.as_deref(),
                                synthetic_pdf_id,
                                "EBOK",
                                "PDOC",
                            );
                            if custom_cov_bytes.is_some() {
                                let (sidecars, ui_thumb) =
                                    build_cover_thumbnails_once(cov_bytes, &eff_asin, eff_cde);
                                if let Some(thumb_jpg) = ui_thumb {
                                    pending_ui_cover_jpeg = Some(thumb_jpg);
                                    pending_cover_bytes = None;
                                }
                                pending_sidecars = Some(sidecars);
                            } else {
                                let sidecars = generate_sidecar_bundle(
                                    "book",
                                    &eff_asin,
                                    eff_cde,
                                    Some(cov_bytes),
                                    &[],
                                );
                                pending_sidecars = Some(sidecars);
                            }
                        }
                        result_hash = summary.content_hash;
                        result_bytes = summary.bytes;
                        result_pages = summary.pages;
                    }
                }
                "kfx" => {
                    progress("converting", "Checking KFX structure…", 0.15);
                    let (kfx_meta, kfx_cover) = KfxContainer::inspect_file(&source)?;
                    check_cancelled(cancel)?;
                    let cov_bytes = custom_cov_bytes
                        .as_deref()
                        .or_else(|| kfx_cover.as_ref().map(|(_, b)| b.as_slice()));
                    if let Some(cov_bytes) = cov_bytes
                        && !kfx_meta.asin.is_empty()
                    {
                        progress("converting", "Generating cover thumbnail sidecar…", 0.35);
                        let cde = if kfx_meta.cde_content_type.is_empty() {
                            "PDOC"
                        } else {
                            &kfx_meta.cde_content_type
                        };
                        let sidecars = generate_sidecar_bundle(
                            "book",
                            &kfx_meta.asin,
                            cde,
                            Some(cov_bytes),
                            &[],
                        );
                        pending_sidecars = Some(sidecars);
                    }
                    check_cancelled(cancel)?;
                    final_output = folder.join("book.kfx");
                    pending = folder.join("book.pending.kfx");
                    pending_guard = PendingFileGuard::new(pending.clone());
                    progress("converting", "Staging KFX book…", 0.50);
                    result_bytes = crate::engine::progress::copy_file_with_progress(
                        &source,
                        &pending,
                        cancel,
                        |written, total| {
                            let frac = if total > 0 {
                                (written as f32 / total as f32).clamp(0.0, 1.0)
                            } else {
                                1.0
                            };
                            let label = crate::engine::progress::format_bytes_progress(
                                "Staging KFX book",
                                written,
                                total,
                            );
                            progress("converting", &label, 0.50 + 0.47 * frac);
                        },
                    )?;
                    result_hash = fingerprint.clone();
                    result_pages = 0;
                }
                "mobi" | "azw3" | "azw" | "prc" => {
                    progress("converting", "Checking DRM-free Kindle book…", 0.10);
                    verify_drm_free_mobi_file(&source)?;
                    check_cancelled(cancel)?;
                    let job_uuid = Uuid::parse_str(&job.id).context("Invalid book identity")?;
                    let identity = Uuid::new_v5(&job_uuid, fingerprint.as_bytes()).to_string();
                    let pending_kfx = folder.join("book.pending.kfx");
                    if let Ok((summary, sidecars)) = compile_mobi_to_kfx_with_overrides(
                        &source,
                        &pending_kfx,
                        &eff_title,
                        &job.author,
                        &identity,
                        normalized_asin.as_deref(),
                        &overrides,
                        |msg, frac| {
                            progress("converting", msg, 0.12 + 0.85 * frac.clamp(0.0, 1.0));
                        },
                    ) {
                        final_output = folder.join("book.kfx");
                        pending = pending_kfx;
                        pending_guard = PendingFileGuard::new(pending.clone());
                        check_cancelled(cancel)?;
                        pending_sidecars = Some(sidecars);
                        result_hash = summary.content_hash;
                        result_bytes = summary.bytes;
                        result_pages = 0;
                    } else {
                        let _ = fs::remove_file(&pending_kfx);
                        check_cancelled(cancel)?;
                        final_output = folder.join(format!("book.{ext}"));
                        pending = folder.join(format!("book.pending.{ext}"));
                        pending_guard = PendingFileGuard::new(pending.clone());
                        progress("converting", "Staging Kindle book…", 0.50);
                        result_bytes = crate::engine::progress::copy_file_with_progress(
                            &source,
                            &pending,
                            cancel,
                            |written, total| {
                                let frac = if total > 0 {
                                    (written as f32 / total as f32).clamp(0.0, 1.0)
                                } else {
                                    1.0
                                };
                                let label = crate::engine::progress::format_bytes_progress(
                                    "Staging Kindle book",
                                    written,
                                    total,
                                );
                                progress("converting", &label, 0.50 + 0.47 * frac);
                            },
                        )?;
                        result_hash = fingerprint.clone();
                        result_pages = 0;
                    }
                }
                _ => bail!("Unsupported book format: .{ext}"),
            }
        }
        result_title = eff_title;
        cover = updated_cover;
    }

    // Fast metadata-only check that source files didn't change mid-conversion (<1 ms)
    let current_paths = if source.is_dir() {
        comic_dir_fingerprint_paths(&source)?
    } else {
        file_fingerprint_paths(&source)
    };
    let (after, _) = source_fingerprint(&current_paths, root, &settings_json)?;
    if after != fingerprint {
        bail!("The source changed while converting. Try again once the files stop changing.");
    }

    check_cancelled(cancel)?;
    progress("converting", "Finalizing book & sidecars…", 0.99);
    crate::platform::replace_file(&pending, &final_output)?;
    pending_guard.disarm();

    // Commit cover thumbnail & sidecars ONLY after the new book output is atomically in place.
    if let Some(ui_jpeg) = pending_ui_cover_jpeg {
        let cov_path = folder.join("cover.jpg");
        let tmp = cov_path.with_extension("thumb.tmp");
        if fs::write(&tmp, &ui_jpeg).is_ok() {
            let _ = crate::platform::replace_file(&tmp, &cov_path);
        }
    } else if let Some(cov_bytes) = pending_cover_bytes {
        let cov_path = folder.join("cover.jpg");
        if save_cover_thumbnail_from_bytes(&cov_bytes, &cov_path).is_err() {
            let _ = fs::write(&cov_path, &cov_bytes);
        }
    }
    write_sidecar_bundle(
        folder,
        pending_sidecars
            .as_ref()
            .unwrap_or(&KindleSidecarBundle::default()),
    );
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
        title: result_title,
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

/// Export a converted `.kfx` (or `.mobi`/`.azw3`) book along with its matching `.sdr/`
/// (X-Ray & Word Wise sidecars) and lockscreen `thumbnail_*.jpg` into a user-chosen folder.
pub fn export_book_bundle(output_kfx: &Path, dest_dir: &Path, title: &str) -> Result<PathBuf> {
    if !output_kfx.is_file() {
        bail!("Convert this book first before exporting.");
    }
    fs::create_dir_all(dest_dir)
        .with_context(|| format!("Couldn't create export folder {}", dest_dir.display()))?;
    let slug = sanitize_export_stem(title);
    let ext = output_kfx
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("kfx");
    let dest_book = dest_dir.join(format!("{slug}.{ext}"));
    fs::copy(output_kfx, &dest_book)
        .with_context(|| format!("Couldn't export {}", dest_book.display()))?;

    if let Some(sidecars_dir) = output_kfx.parent().map(|p| p.join("sidecars"))
        && sidecars_dir.is_dir()
    {
        let sdr_dir = dest_dir.join(format!("{slug}.sdr"));
        let mut created_sdr = false;
        if let Ok(entries) = fs::read_dir(&sidecars_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if fname.starts_with("XRAY.") || fname.starts_with("LanguageLayer.") {
                    if !created_sdr {
                        let _ = fs::create_dir_all(&sdr_dir);
                        created_sdr = true;
                    }
                    let _ = fs::copy(&path, sdr_dir.join(fname));
                } else if fname.starts_with("thumbnail_") && fname.ends_with(".jpg") {
                    let _ = fs::copy(&path, dest_dir.join(fname));
                }
            }
        }
    }
    Ok(dest_book)
}

fn sanitize_export_stem(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim()
        .trim_matches('.')
        .to_owned();
    if cleaned.is_empty() {
        "Kindle Book".into()
    } else {
        cleaned.chars().take(120).collect()
    }
}

// ============================================================================
// Pure-Rust EPUB Metadata & Cover Inspector
// ============================================================================

struct ParsedBookMetadata {
    title: String,
    author: String,
    series: String,
    series_index: String,
    isbn: String,
    asin: String,
    description: String,
    publisher: String,
    pub_date: String,
    language: String,
    tags: Vec<String>,
    sort_title: String,
    author_sort: String,
    direction: String,
    cover: Option<CoverData>,
}

const MAX_COPYRIGHT_SCAN_BYTES: u64 = 64 * 1024;

fn inspect_epub(path: &Path, fallback_title: &str) -> Result<ParsedBookMetadata> {
    let file = File::open(path)?;
    let mut archive = zip::ZipArchive::new(file).context("Couldn't open EPUB archive.")?;

    if archive.by_name("META-INF/encryption.xml").is_ok() {
        let mut enc_xml = String::new();
        let _ = archive
            .by_name("META-INF/encryption.xml")
            .map(|mut f| f.read_to_string(&mut enc_xml).ok());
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
    let mut tags: Vec<String> = Vec::new();
    let mut calibre_title_sort: Option<String> = None;
    let mut isbn = String::new();
    let mut asin = String::new();
    let mut asin_explicit = false;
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
                        language = l.to_owned();
                    }
                }
                "subject" => {
                    if let Some(s) = child.text().map(str::trim).filter(|s| !s.is_empty())
                        && !tags.iter().any(|existing| existing.eq_ignore_ascii_case(s))
                    {
                        tags.push(s.to_owned());
                    }
                }
                "identifier" => {
                    if let Some(raw_id) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        let scheme = child
                            .attributes()
                            .find(|a| a.name() == "scheme")
                            .map(|a| a.value().to_ascii_lowercase())
                            .unwrap_or_default();
                        let id_attr = child
                            .attribute("id")
                            .map(str::to_ascii_lowercase)
                            .unwrap_or_default();

                        let raw_lower = raw_id.to_ascii_lowercase();
                        let explicit_asin = scheme.contains("asin")
                            || scheme.contains("amazon")
                            || id_attr.contains("asin")
                            || raw_lower.starts_with("amazon:")
                            || raw_lower.starts_with("mobi-asin:")
                            || raw_lower.starts_with("asin:");

                        if let Some(found) = normalize_asin(raw_id)
                            && (asin.is_empty() || (explicit_asin && !asin_explicit))
                        {
                            asin = found;
                            asin_explicit = explicit_asin;
                        }

                        if let Some(found_isbn) = normalize_isbn(raw_id)
                            && (isbn.is_empty() || (isbn.len() == 10 && found_isbn.len() == 13))
                        {
                            isbn = found_isbn;
                        }
                    }
                }
                "meta" => {
                    let name_attr = child.attribute("name").unwrap_or("").trim();
                    if name_attr == "cover"
                        && let Some(c) = child.attribute("content")
                    {
                        meta_cover_id = Some(c.to_owned());
                    } else if name_attr.eq_ignore_ascii_case("calibre:title_sort")
                        && calibre_title_sort.is_none()
                        && let Some(c) = child
                            .attribute("content")
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        calibre_title_sort = Some(c.to_owned());
                    }
                }
                _ => {}
            }
        }
    }

    let spine_node = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "spine");
    let spine_dir = spine_node
        .and_then(|s| s.attribute("page-progression-direction"))
        .map(|v| v.trim().to_ascii_lowercase());
    let direction = match spine_dir.as_deref() {
        Some("rtl") => "rtl".into(),
        Some("ltr") => "ltr".into(),
        _ if is_rtl_language(&language.to_ascii_lowercase()) => "rtl".into(),
        _ => "ltr".into(),
    };

    let mut manifest_by_id: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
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
            if !id.is_empty() && !href.is_empty() {
                manifest_by_id.insert(id.to_owned(), href.to_owned());
            }
            let is_image = media_type.starts_with("image/");
            let is_cover_prop = props.split_whitespace().any(|p| p == "cover-image");
            let matches_meta_cover = cover_href.is_none()
                && meta_cover_id
                    .as_deref()
                    .is_some_and(|mc| mc == id || mc == href);
            if is_image && !href.is_empty() && (is_cover_prop || matches_meta_cover) {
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

    // Fallback: scan first few front-matter XHTML documents (copyright page) if ISBN is missing.
    if isbn.is_empty()
        && let Some(spine) = spine_node
    {
        for itemref in spine
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "itemref")
            .take(4)
        {
            let Some(idref) = itemref.attribute("idref") else {
                continue;
            };
            let Some(href) = manifest_by_id.get(idref) else {
                continue;
            };
            let resolved = resolve_zip_relative(&opf_path, href);
            let decoded = percent_decode(&resolved);
            let mut text = String::new();
            let read_ok = if let Ok(mut f) = archive.by_name(&resolved) {
                f.size() <= MAX_COPYRIGHT_SCAN_BYTES && f.read_to_string(&mut text).is_ok()
            } else if let Ok(mut f) = archive.by_name(&decoded) {
                f.size() <= MAX_COPYRIGHT_SCAN_BYTES && f.read_to_string(&mut text).is_ok()
            } else {
                false
            };
            if read_ok && let Some(found) = extract_isbn_from_text(&text) {
                isbn = found;
                break;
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

    let rich_meta = parse_opf_rich_metadata(&opf_doc);

    Ok(ParsedBookMetadata {
        title: if title.is_empty() {
            fallback_title.to_owned()
        } else {
            title
        },
        author: authors.join("; "),
        series: rich_meta.series_name.unwrap_or_default(),
        series_index: rich_meta.series_position.unwrap_or_default(),
        isbn,
        asin,
        description: rich_meta.description.unwrap_or_default(),
        publisher: rich_meta.publisher.unwrap_or_default(),
        pub_date: rich_meta.issue_date.unwrap_or_default(),
        language,
        tags,
        sort_title: calibre_title_sort
            .or(rich_meta.title_pronunciation)
            .unwrap_or_default(),
        author_sort: rich_meta.author_pronunciation.unwrap_or_default(),
        direction,
        cover,
    })
}

// ============================================================================
// Manga vs Western Comic / Manhwa Reading-Direction Auto-Detection
// ============================================================================

const MAX_COMIC_INFO_BYTES: u64 = 1024 * 1024;
const MAX_INSPECT_SAMPLE_PIXELS: u64 = 40_000_000;

/// Decode `cover_bytes` ONCE to build BOTH the Kindle lockscreen sidecar thumbnail (330×495, Q=85)
/// and the desktop UI cover thumbnail (280×400, Q=82), avoiding decoding multi-megapixel covers twice.
fn build_cover_thumbnails_once(
    cover_bytes: &[u8],
    asin: &str,
    cde_content_type: &str,
) -> (KindleSidecarBundle, Option<Vec<u8>>) {
    let mut bundle = KindleSidecarBundle::default();
    let Ok(rgb) = decode_cover_to_rgb(cover_bytes) else {
        return (bundle, None);
    };
    if let Ok(sidecar_jpg) = encode_cover_thumbnail_from_rgb(&rgb, 330, 495, 85) {
        bundle.thumbnail_filename = Some(kindle_thumbnail_filename(asin, cde_content_type));
        bundle.thumbnail_jpeg = Some(sidecar_jpg);
    }
    let ui_jpg = encode_cover_thumbnail_from_rgb(&rgb, 280, 400, 82).ok();
    (bundle, ui_jpg)
}

fn comic_dir_fingerprint_paths_from(dir: &Path, image_files: &[PathBuf]) -> Vec<PathBuf> {
    let mut paths = image_files.to_vec();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case("ComicInfo.xml"))
            {
                paths.push(p);
                break;
            }
        }
    }
    paths
}

fn comic_dir_fingerprint_paths(dir: &Path) -> Result<Vec<PathBuf>> {
    let imgs = image_paths(dir)?;
    Ok(comic_dir_fingerprint_paths_from(dir, &imgs))
}

fn find_sibling_comic_info_path(source: &Path) -> Option<PathBuf> {
    let parent = source.parent()?;
    let stem = source.file_stem()?.to_str()?;
    if stem.is_empty() {
        return None;
    }
    let exact = parent.join(format!("{stem}.ComicInfo.xml"));
    if exact.is_file() {
        return Some(exact);
    }
    let target = format!("{stem}.comicinfo.xml");
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(&target))
            {
                return Some(p);
            }
        }
    }
    None
}

fn file_fingerprint_paths(source: &Path) -> Vec<PathBuf> {
    let mut paths = vec![source.to_path_buf()];
    if let Some(ci_path) = find_sibling_comic_info_path(source) {
        paths.push(ci_path);
    }
    paths
}

fn read_sibling_comic_info(source: &Path) -> Option<ComicInfo> {
    let xml_path = find_sibling_comic_info_path(source)?;
    if fs::metadata(&xml_path)
        .map(|m| m.len() > MAX_COMIC_INFO_BYTES)
        .unwrap_or(true)
    {
        return None;
    }
    let raw = fs::read_to_string(&xml_path).ok()?;
    Some(parse_comic_info_xml(&raw))
}

fn with_sibling_comic_info_fallback(mut embedded: ComicInfo, source: &Path) -> ComicInfo {
    let Some(sibling) = read_sibling_comic_info(source) else {
        return embedded;
    };
    let series_replaced = sibling.series.as_deref().is_some_and(|s| {
        embedded
            .series
            .as_deref()
            .is_some_and(|old| !old.eq_ignore_ascii_case(s))
    });
    if sibling.direction.is_some() {
        embedded.direction = sibling.direction;
    }
    if sibling.title.is_some() {
        embedded.title = sibling.title;
    }
    if sibling.writer.is_some() {
        embedded.writer = sibling.writer;
    }
    if sibling.series.is_some() {
        embedded.series = sibling.series;
    }
    if sibling.series_index.is_some() {
        embedded.series_index = sibling.series_index;
    } else if series_replaced {
        embedded.series_index = None;
    }
    if sibling.isbn.is_some() {
        embedded.isbn = sibling.isbn;
    }
    if sibling.asin.is_some() {
        embedded.asin = sibling.asin;
    }
    if sibling.publisher.is_some() {
        embedded.publisher = sibling.publisher;
    }
    if sibling.summary.is_some() {
        embedded.summary = sibling.summary;
    }
    if sibling.issue_date.is_some() {
        embedded.issue_date = sibling.issue_date;
    }
    if sibling.illustrator.is_some() {
        embedded.illustrator = sibling.illustrator;
    }
    if sibling.language.is_some() {
        embedded.language = sibling.language;
    }
    if !sibling.tags.is_empty() {
        embedded.tags = sibling.tags;
    }
    if !sibling.page_spread_sides.is_empty() {
        embedded.page_spread_sides = sibling.page_spread_sides;
    }
    if !sibling.chapter_starts.is_empty() {
        embedded.chapter_starts = sibling.chapter_starts;
    }
    embedded
}

fn write_sidecar_bundle(folder: &Path, bundle: &KindleSidecarBundle) {
    let dir = folder.join("sidecars");
    // Always clear stale sidecars (e.g., after changing an ASIN or removing a cover)
    // so old thumbnails / X-Ray / WordWise files cannot contaminate future exports or transfers.
    if dir.exists() {
        let _ = fs::remove_dir_all(&dir);
    }
    let has_any = bundle.thumbnail_jpeg.is_some()
        || bundle.xray_bytes.is_some()
        || bundle.wordwise_bytes.is_some();
    if !has_any {
        return;
    }
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    if let (Some(name), Some(bytes)) = (&bundle.thumbnail_filename, &bundle.thumbnail_jpeg) {
        let _ = fs::write(dir.join(name), bytes);
    }
    if let (Some(name), Some(bytes)) = (&bundle.xray_filename, &bundle.xray_bytes) {
        let _ = fs::write(dir.join(name), bytes);
    }
    if let (Some(name), Some(bytes)) = (&bundle.wordwise_filename, &bundle.wordwise_bytes) {
        let _ = fs::write(dir.join(name), bytes);
    }
}

#[derive(Default)]
struct ComicInfo {
    direction: Option<&'static str>,
    title: Option<String>,
    writer: Option<String>,
    series: Option<String>,
    series_index: Option<String>,
    isbn: Option<String>,
    asin: Option<String>,
    publisher: Option<String>,
    summary: Option<String>,
    issue_date: Option<String>,
    illustrator: Option<String>,
    language: Option<String>,
    tags: Vec<String>,
    page_spread_sides: std::collections::HashMap<usize, SpreadSide>,
    chapter_starts: Vec<usize>,
}

fn is_rtl_language(lang: &str) -> bool {
    let base = lang.split(['-', '_']).next().unwrap_or("");
    matches!(
        base,
        "ja" | "jpn" | "ar" | "ara" | "he" | "heb" | "fa" | "ur"
    )
}

fn parse_comic_info_xml(raw: &str) -> ComicInfo {
    let Ok(doc) = roxmltree::Document::parse(raw) else {
        return ComicInfo::default();
    };
    let mut info = ComicInfo::default();
    let mut lang_dir: Option<&'static str> = None;
    let mut number: Option<String> = None;
    let mut volume: Option<String> = None;
    let (mut year, mut month, mut day): (Option<u32>, Option<u32>, Option<u32>) =
        (None, None, None);

    for node in doc.descendants().filter(|n| n.is_element()) {
        if node.tag_name().name() == "Page"
            && let Some(idx) = node
                .attribute("Image")
                .and_then(|v| v.trim().parse::<usize>().ok())
        {
            if node
                .attribute("Bookmark")
                .is_some_and(|v| !v.trim().is_empty())
            {
                info.chapter_starts.push(idx);
            }
            if node
                .attribute("DoublePage")
                .is_some_and(|v| v.eq_ignore_ascii_case("true"))
            {
                info.page_spread_sides.insert(idx, SpreadSide::Center);
            } else if let Some(pt) = node.attribute("Type") {
                match pt.trim().to_ascii_lowercase().as_str() {
                    "doublepage" => {
                        info.page_spread_sides.insert(idx, SpreadSide::Center);
                    }
                    "frontcover" | "innercover" | "backcover" => {
                        info.page_spread_sides.insert(idx, SpreadSide::Single);
                    }
                    _ => {}
                }
            }
            continue;
        }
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
                if info.language.is_none() {
                    info.language = Some(text.to_owned());
                }
                if is_rtl_language(&lower) {
                    lang_dir = Some("rtl");
                } else if matches!(lower.split(['-', '_']).next(), Some("ko" | "kor")) {
                    lang_dir = Some("ltr");
                }
            }
            "Title" if info.title.is_none() => {
                info.title = Some(text.to_owned());
            }
            "Writer" if info.writer.is_none() => {
                info.writer = Some(text.to_owned());
            }
            "Series" if info.series.is_none() => {
                info.series = Some(text.to_owned());
            }
            "Number" if number.is_none() => {
                number = Some(text.to_owned());
            }
            "Volume" if volume.is_none() => {
                volume = Some(text.to_owned());
            }
            "Publisher" if info.publisher.is_none() => {
                info.publisher = Some(text.to_owned());
            }
            "Summary" if info.summary.is_none() => {
                info.summary = Some(text.to_owned());
            }
            "Genre" | "Tags" => {
                for part in text.split([',', ';']) {
                    let tag = part.trim();
                    if !tag.is_empty()
                        && !info
                            .tags
                            .iter()
                            .any(|existing| existing.eq_ignore_ascii_case(tag))
                    {
                        info.tags.push(tag.to_owned());
                    }
                }
            }
            "Penciller" | "Inker" | "CoverArtist" if info.illustrator.is_none() => {
                info.illustrator = Some(text.to_owned());
            }
            "Year" => year = text.parse::<u32>().ok(),
            "Month" => month = text.parse::<u32>().ok(),
            "Day" => day = text.parse::<u32>().ok(),
            "GTIN" if info.isbn.is_none() => {
                info.isbn = normalize_isbn(text);
            }
            "Web" if info.asin.is_none() => {
                for token in text.split_whitespace() {
                    if let Some(found) = extract_asin_from_url(token) {
                        info.asin = Some(found);
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    info.series_index = number
        .or(volume)
        .map(|raw_idx| normalize_series_index(&raw_idx))
        .filter(|s| !s.is_empty());
    if let Some(y) = year {
        info.issue_date = Some(match (month, day) {
            (Some(m), Some(d)) => format!("{y:04}-{m:02}-{d:02}"),
            (Some(m), None) => format!("{y:04}-{m:02}"),
            _ => format!("{y:04}"),
        });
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
    let xml_path = entries.flatten().map(|e| e.path()).find(|p| {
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

fn read_zip_entry_bytes(archive: &mut zip::ZipArchive<File>, entry_name: &str) -> Option<Vec<u8>> {
    let mut entry = archive.by_name(entry_name).ok()?;
    let mut buf = Vec::with_capacity(entry.size().min(32 * 1024 * 1024) as usize);
    entry.read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn read_comic_info_from_zip(
    archive: &mut zip::ZipArchive<File>,
    comic_info_name: Option<&str>,
) -> ComicInfo {
    let Some(name) = comic_info_name else {
        return ComicInfo::default();
    };
    let Ok(entry) = archive.by_name(name) else {
        return ComicInfo::default();
    };
    if entry.size() > MAX_COMIC_INFO_BYTES {
        return ComicInfo::default();
    }
    let mut raw_bytes = Vec::with_capacity(entry.size().min(64 * 1024) as usize);
    if entry
        .take(MAX_COMIC_INFO_BYTES + 1)
        .read_to_end(&mut raw_bytes)
        .is_ok()
        && raw_bytes.len() as u64 <= MAX_COMIC_INFO_BYTES
    {
        let raw = String::from_utf8_lossy(&raw_bytes);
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

fn visual_sample_indices(page_count: usize) -> Vec<usize> {
    if page_count == 0 {
        return Vec::new();
    }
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
    (0..sample_count)
        .map(|i| {
            let rel_idx = if sample_count <= 1 {
                0
            } else {
                i * (interior_len - 1) / (sample_count - 1)
            };
            start + rel_idx
        })
        .collect()
}

fn detect_comic_direction_metadata(
    source: &Path,
    sample_filenames: &[String],
    comic_info: &ComicInfo,
) -> std::result::Result<String, (bool, bool)> {
    // Tier 1: Explicit ComicInfo.xml metadata
    if let Some(dir) = comic_info.direction {
        return Ok(dir.into());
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
        return Ok("rtl".into());
    }
    if explicit_ltr && !explicit_rtl {
        return Ok("ltr".into());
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
        return Ok("rtl".into());
    }
    if strong_ltr && !strong_manga {
        return Ok("ltr".into());
    }

    // Tier 2c: Japanese Kana (RTL) vs Korean Hangul (LTR) in folder or page filenames
    let mut script_samples: Vec<&str> = path_labels.iter().map(String::as_str).collect();
    for name in sample_filenames {
        script_samples.push(name.as_str());
    }
    if script_samples.iter().any(|s| contains_japanese_kana(s)) {
        return Ok("rtl".into());
    }
    if script_samples.iter().any(|s| contains_korean_hangul(s)) {
        return Ok("ltr".into());
    }

    // Weak path tie-breakers for B&W western comics (e.g. Comics/The Walking Dead #001)
    let has_comics_label = contains_ascii_phrase(&joined_lower, "comics")
        || contains_ascii_phrase(&joined_lower, "comic");
    let has_issue_tag = path_labels
        .first()
        .is_some_and(|s| has_western_issue_pattern(&s.to_ascii_lowercase()));
    Err((has_comics_label, has_issue_tag))
}

fn finalize_comic_direction_visual(
    sampled_dims: usize,
    sampled_webtoon: usize,
    bw_pages: usize,
    color_pages: usize,
    has_comics_label: bool,
    has_issue_tag: bool,
) -> String {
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

fn classify_direction_sample_bytes(bytes: &[u8]) -> (usize, usize, usize, usize) {
    // Fast direct JPEG header peek + `zune-jpeg` path (skips `ImageReader` / `DynamicImage`
    // overhead; L8 grayscale pages return immediately with zero pixel decoding).
    if let Some((w, h, comps)) = peek_simple_jpeg_no_exif(bytes) {
        let webtoon = usize::from((h as f32) / (w as f32) >= 2.0);
        if comps == 1 {
            return (1, webtoon, 1, 0);
        }
        if (w as u64).saturating_mul(h as u64) > MAX_INSPECT_SAMPLE_PIXELS {
            return (1, webtoon, 0, 0);
        }
        if let Some(rgb) = try_decode_simple_jpeg_rgb(bytes) {
            return if is_bw_page(&rgb) {
                (1, webtoon, 1, 0)
            } else {
                (1, webtoon, 0, 1)
            };
        }
    }
    let Ok(reader) = ImageReader::new(Cursor::new(bytes)).with_guessed_format() else {
        return (0, 0, 0, 0);
    };
    let Ok(decoder) = reader.into_decoder() else {
        return (0, 0, 0, 0);
    };
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 {
        return (0, 0, 0, 0);
    }
    let webtoon = usize::from((h as f32) / (w as f32) >= 2.0);
    if matches!(
        decoder.color_type(),
        ImgColorType::L8 | ImgColorType::La8 | ImgColorType::L16 | ImgColorType::La16
    ) {
        return (1, webtoon, 1, 0);
    }
    if (w as u64).saturating_mul(h as u64) > MAX_INSPECT_SAMPLE_PIXELS {
        return (1, webtoon, 0, 0);
    }
    if let Ok(img) = DynamicImage::from_decoder(decoder) {
        let rgb = into_flatten_to_rgb(img);
        if is_bw_page(&rgb) {
            (1, webtoon, 1, 0)
        } else {
            (1, webtoon, 0, 1)
        }
    } else {
        (1, webtoon, 0, 0)
    }
}

fn eval_pdf_direction_sample<'a>(
    doc: &'a PdfComicDocument,
    idx: usize,
    session: &mut crate::engine::pdf_comic::PdfWorkerSession<'a>,
) -> (usize, usize, usize, usize) {
    match doc.extract_page_output(idx, 600, session) {
        Ok(PdfPageOutput::RawJpeg(bytes)) => classify_direction_sample_bytes(&bytes),
        Ok(PdfPageOutput::Rgb(rgb)) => {
            let (w, h) = rgb.dimensions();
            if w == 0 || h == 0 {
                return (0, 0, 0, 0);
            }
            let webtoon = usize::from((h as f32) / (w as f32) >= 2.0);
            if (w as u64).saturating_mul(h as u64) > MAX_INSPECT_SAMPLE_PIXELS {
                return (1, webtoon, 0, 0);
            }
            if is_bw_page(&rgb) {
                (1, webtoon, 1, 0)
            } else {
                (1, webtoon, 0, 1)
            }
        }
        Err(_) => (0, 0, 0, 0),
    }
}

/// Fast PDF comic reading-direction detector: reuses the already-open [`PdfFileIndex`],
/// `page_nodes`, and lazy `hayro::Pdf` from `inspect_pdf_full_with_index`, evaluates `PdfPageOutput::Rgb`
/// directly in RAM without JPEG encode/decode roundtrips, and samples pages in parallel.
fn detect_comic_direction_pdf(
    source: &Path,
    page_count: usize,
    comic_info: &ComicInfo,
    pdf_index: PdfFileIndex,
    page_nodes: &[PdfPageNodeInfo],
    parsed_hayro: Option<std::sync::Arc<hayro::hayro_syntax::Pdf>>,
) -> String {
    let (has_comics_label, has_issue_tag) =
        match detect_comic_direction_metadata(source, &[], comic_info) {
            Ok(dir) => return dir,
            Err(flags) => flags,
        };

    let sample_indices = visual_sample_indices(page_count);
    let Ok(doc) = PdfComicDocument::from_indexed(
        source,
        pdf_index,
        page_nodes,
        std::collections::HashMap::new(),
        parsed_hayro,
    ) else {
        return finalize_comic_direction_visual(0, 0, 0, 0, has_comics_label, has_issue_tag);
    };

    let mut sampled_dims = 0usize;
    let mut sampled_webtoon = 0usize;
    let mut bw_pages = 0usize;
    let mut color_pages = 0usize;

    if sample_indices.len() >= 2 {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8)
            .min(sample_indices.len());
        let next = std::sync::atomic::AtomicUsize::new(0);
        let counts: Vec<std::sync::Mutex<(usize, usize, usize, usize)>> = (0..workers)
            .map(|_| std::sync::Mutex::new((0, 0, 0, 0)))
            .collect();
        std::thread::scope(|s| {
            let next_ref = &next;
            let indices_ref = &sample_indices;
            let doc_ref = &doc;
            for slot in &counts {
                s.spawn(move || {
                    let Ok(mut session) = doc_ref.new_worker_session() else {
                        return;
                    };
                    let mut local = (0usize, 0usize, 0usize, 0usize);
                    loop {
                        let k = next_ref.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if k >= indices_ref.len() {
                            break;
                        }
                        let (d, wt, bw, col) =
                            eval_pdf_direction_sample(doc_ref, indices_ref[k], &mut session);
                        local.0 += d;
                        local.1 += wt;
                        local.2 += bw;
                        local.3 += col;
                    }
                    *slot.lock().unwrap() = local;
                });
            }
        });
        for slot in counts {
            let (d, wt, bw, col) = slot.into_inner().unwrap();
            sampled_dims += d;
            sampled_webtoon += wt;
            bw_pages += bw;
            color_pages += col;
        }
    } else if let Ok(mut session) = doc.new_worker_session() {
        for idx in sample_indices {
            let (d, wt, bw, col) = eval_pdf_direction_sample(&doc, idx, &mut session);
            sampled_dims += d;
            sampled_webtoon += wt;
            bw_pages += bw;
            color_pages += col;
        }
    }

    finalize_comic_direction_visual(
        sampled_dims,
        sampled_webtoon,
        bw_pages,
        color_pages,
        has_comics_label,
        has_issue_tag,
    )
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
    let (has_comics_label, has_issue_tag) =
        match detect_comic_direction_metadata(source, sample_filenames, comic_info) {
            Ok(dir) => return dir,
            Err(flags) => flags,
        };

    // Tier 3: Visual sampling of up to 7 evenly spaced interior pages
    let sample_indices = visual_sample_indices(page_count);
    let mut sampled_webtoon = 0usize;
    let mut sampled_dims = 0usize;
    let mut bw_pages = 0usize;
    let mut color_pages = 0usize;

    for sample_idx in sample_indices {
        let Some(bytes) = load_page_bytes(sample_idx) else {
            continue;
        };
        let (d, wt, bw, col) = classify_direction_sample_bytes(&bytes);
        sampled_dims += d;
        sampled_webtoon += wt;
        bw_pages += bw;
        color_pages += col;
    }

    finalize_comic_direction_visual(
        sampled_dims,
        sampled_webtoon,
        bw_pages,
        color_pages,
        has_comics_label,
        has_issue_tag,
    )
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
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            i += 3;
            continue;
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

fn inspect_mobi(path: &Path, fallback_title: &str) -> Result<ParsedBookMetadata> {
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
    let mut publisher = String::new();
    let mut description = String::new();
    let mut pub_date = String::new();
    let mut language = String::new();
    let mut tags: Vec<String> = Vec::new();
    let mut isbn = String::new();
    let mut asin = String::new();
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
        let count =
            u32::from_be_bytes(rec0[exth_start + 8..exth_start + 12].try_into().unwrap()) as usize;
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
                101 if publisher.is_empty() => {
                    let p = String::from_utf8_lossy(payload).trim().to_owned();
                    if !p.is_empty() {
                        publisher = p;
                    }
                }
                103 if description.is_empty() => {
                    let d = String::from_utf8_lossy(payload).trim().to_owned();
                    if !d.is_empty() {
                        description = d;
                    }
                }
                104 if isbn.is_empty() => {
                    let raw = String::from_utf8_lossy(payload);
                    if let Some(found) = normalize_isbn(&raw) {
                        isbn = found;
                    }
                }
                105 => {
                    let raw = String::from_utf8_lossy(payload);
                    for part in raw.split([';', ',']) {
                        let tag = part.trim();
                        if !tag.is_empty()
                            && !tags
                                .iter()
                                .any(|existing| existing.eq_ignore_ascii_case(tag))
                        {
                            tags.push(tag.to_owned());
                        }
                    }
                }
                106 if pub_date.is_empty() => {
                    let dt = String::from_utf8_lossy(payload).trim().to_owned();
                    if !dt.is_empty() {
                        pub_date = dt;
                    }
                }
                113 | 504 if asin.is_empty() => {
                    let raw = String::from_utf8_lossy(payload);
                    if let Some(found) = normalize_asin(&raw) {
                        asin = found;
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
                524 if language.is_empty() => {
                    let lang = String::from_utf8_lossy(payload).trim().to_owned();
                    if !lang.is_empty() {
                        language = lang;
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

    Ok(ParsedBookMetadata {
        title,
        author: authors.join("; "),
        series: String::new(),
        series_index: String::new(),
        isbn,
        asin,
        description,
        publisher,
        pub_date,
        language,
        tags,
        sort_title: String::new(),
        author_sort: String::new(),
        direction: "ltr".into(),
        cover,
    })
}

fn inspect_kfx(path: &Path, fallback_title: &str) -> Result<ParsedBookMetadata> {
    let (meta, cover) = KfxContainer::inspect_file(path)?;
    let title = if meta.title.is_empty() {
        fallback_title.to_owned()
    } else {
        meta.title
    };
    let author = meta.authors.join("; ");
    let asin = normalize_asin(&meta.asin).unwrap_or_default();
    let direction = if meta.direction.eq_ignore_ascii_case("rtl") {
        "rtl".into()
    } else {
        "ltr".into()
    };
    Ok(ParsedBookMetadata {
        title,
        author,
        series: meta.series,
        series_index: meta.series_index,
        isbn: String::new(),
        asin,
        description: meta.description,
        publisher: meta.publisher,
        pub_date: meta.pub_date,
        language: meta.language,
        tags: meta.tags,
        sort_title: meta.title_pronunciation.unwrap_or_default(),
        author_sort: meta.author_pronunciation.unwrap_or_default(),
        direction,
        cover,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_embedded_title_with_emdash_when_author_is_known() {
        let raw_stem = r#"Dune & The Art of "Testing" — Special Chars"#;
        let mut info = InspectedSource {
            kind: "book".into(),
            title: raw_stem.into(),
            author: "Sanitization QA".into(),
            series: String::new(),
            series_index: String::new(),
            isbn: String::new(),
            asin: String::new(),
            description: String::new(),
            publisher: String::new(),
            pub_date: String::new(),
            language: "en".into(),
            tags: Vec::new(),
            sort_title: String::new(),
            author_sort: String::new(),
            direction: "ltr".into(),
            pages: 0,
            source_bytes: 0,
            cover: String::new(),
            custom_cover: None,
            pdf_detected_comic: false,
        };
        apply_filename_fallback_and_sorts(&mut info, raw_stem);
        assert_eq!(info.title, raw_stem);
        assert_eq!(info.author, "Sanitization QA");
    }
}
