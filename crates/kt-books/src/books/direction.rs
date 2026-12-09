//! Manga vs Western comic / manhwa reading-direction auto-detection across folders,
//! archives, and comic PDFs.

use super::comic_info::ComicInfo;
use image::{ColorType as ImgColorType, DynamicImage, ImageDecoder as _, ImageReader};
use kt_media::images::{
    into_flatten_to_rgb, is_bw_page, peek_simple_jpeg_no_exif, try_decode_simple_jpeg_rgb,
};
use kt_pdf::pdf_comic::{PdfComicDocument, PdfPageOutput, PdfWorkerSession};
use std::{
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

const MAX_INSPECT_SAMPLE_PIXELS: u64 = 40_000_000;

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

pub(super) fn visual_sample_indices(page_count: usize) -> Vec<usize> {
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

pub(super) fn detect_comic_direction_metadata(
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

pub(super) fn finalize_comic_direction_visual(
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
    session: &mut PdfWorkerSession<'a>,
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

/// Evaluate visual reading-direction samples across an already-indexed [`PdfComicDocument`],
/// avoiding JPEG encode/decode roundtrips and sampling interior pages in parallel.
pub(super) fn detect_comic_direction_pdf_doc(
    doc: &PdfComicDocument,
    page_count: usize,
    has_comics_label: bool,
    has_issue_tag: bool,
) -> String {
    let sample_indices = visual_sample_indices(page_count);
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
        let next = AtomicUsize::new(0);
        let counts: Vec<Mutex<(usize, usize, usize, usize)>> =
            (0..workers).map(|_| Mutex::new((0, 0, 0, 0))).collect();
        std::thread::scope(|s| {
            let next_ref = &next;
            let indices_ref = &sample_indices;
            for slot in &counts {
                s.spawn(move || {
                    let Ok(mut session) = doc.new_worker_session() else {
                        return;
                    };
                    let mut local = (0usize, 0usize, 0usize, 0usize);
                    loop {
                        let k = next_ref.fetch_add(1, Ordering::Relaxed);
                        if k >= indices_ref.len() {
                            break;
                        }
                        let (d, wt, bw, col) =
                            eval_pdf_direction_sample(doc, indices_ref[k], &mut session);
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
            let (d, wt, bw, col) = eval_pdf_direction_sample(doc, idx, &mut session);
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

pub(super) fn detect_comic_direction_folder(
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

pub(super) fn detect_comic_direction_common<F>(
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
