use crate::engine::{
    archives::{
        CbtArchiveIndex, ComicArchiveKind, detect_comic_archive_kind,
        extract_cbr_or_cb7_to_dir_with_progress,
    },
    doc_formats::{
        NormalizedBook, NormalizedChapter, NormalizedFootnote, NormalizedImage, detect_doc_format,
        parse_doc_file, write_normalized_book_as_epub, xml_escape,
    },
    images::{cbz_image_entries, image_paths, is_comic_source},
};
use anyhow::{Context, Result, bail};
use std::{
    fs::{self, File},
    io::{self, BufWriter, Write as _},
    path::{Path, PathBuf},
};
use uuid::Uuid;

struct TempDirGuard(Option<PathBuf>);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_dir_all(p);
        }
    }
}

/// Merge multiple comic folders and/or comic archives (`.cbz`, `.cbr`, `.cb7`, `.cbt`)
/// into a single multi-chapter `.cbz` volume with per-chapter subdirectories (so our
/// auto-chapter TOC builds clickable KFX chapters) plus rich `ComicInfo.xml` metadata.
#[allow(clippy::too_many_arguments)]
pub fn merge_comic_chapters_to_cbz<F>(
    inputs: &[PathBuf],
    output_cbz: &Path,
    title: &str,
    author: &str,
    series: Option<&str>,
    volume: Option<&str>,
    direction: &str,
    mut progress: F,
) -> Result<usize>
where
    F: FnMut(&str, f32),
{
    if inputs.is_empty() {
        bail!("Select at least one comic folder or archive to merge.");
    }
    if let Some(parent) = output_cbz.parent() {
        fs::create_dir_all(parent)?;
    }

    let file = File::create(output_cbz)
        .with_context(|| format!("Couldn't create merged CBZ {}", output_cbz.display()))?;
    let mut zip = zip::ZipWriter::new(BufWriter::with_capacity(256 * 1024, file));
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    // Emit ComicInfo.xml with title, writer, series/volume, and manga direction
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ComicInfo>\n");
    if !title.trim().is_empty() {
        xml.push_str(&format!("  <Title>{}</Title>\n", xml_escape(title.trim())));
    }
    if let Some(s) = series.map(str::trim).filter(|s| !s.is_empty()) {
        xml.push_str(&format!("  <Series>{}</Series>\n", xml_escape(s)));
    }
    if let Some(v) = volume.map(str::trim).filter(|s| !s.is_empty()) {
        xml.push_str(&format!("  <Number>{}</Number>\n", xml_escape(v)));
    }
    if !author.trim().is_empty() {
        xml.push_str(&format!(
            "  <Writer>{}</Writer>\n",
            xml_escape(author.trim())
        ));
    }
    let manga_tag = if direction.eq_ignore_ascii_case("rtl") {
        "YesAndRightToLeft"
    } else {
        "No"
    };
    xml.push_str(&format!("  <Manga>{manga_tag}</Manga>\n</ComicInfo>\n"));
    zip.start_file("ComicInfo.xml", deflated)?;
    zip.write_all(xml.as_bytes())?;

    let total_inputs = inputs.len();
    let mut total_pages = 0usize;

    for (ch_idx, src) in inputs.iter().enumerate() {
        if !is_comic_source(src) {
            bail!("'{}' is not a comic folder or archive.", src.display());
        }
        let ch_label = sanitize_chapter_folder(
            src.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Chapter"),
        );
        let ch_dir = format!("{:03} - {ch_label}", ch_idx + 1);
        progress(
            &format!("Merging chapter {} of {total_inputs}…", ch_idx + 1),
            ch_idx as f32 / total_inputs.max(1) as f32,
        );

        let kind = detect_comic_archive_kind(src);
        match kind {
            Some(ComicArchiveKind::Cbz) => {
                let entries = cbz_image_entries(src)?;
                let mut src_zip = zip::ZipArchive::new(File::open(src)?)?;
                for (p_idx, name) in entries.iter().enumerate() {
                    let mut entry = src_zip.by_name(name)?;
                    let ext = page_ext(name);
                    zip.start_file(format!("{ch_dir}/{:04}.{ext}", p_idx + 1), stored)?;
                    io::copy(&mut entry, &mut zip)?;
                    total_pages += 1;
                }
            }
            Some(ComicArchiveKind::Cbt) => {
                let index = CbtArchiveIndex::open(src)?;
                let entries = index.image_entries()?;
                let mut src_file = File::open(src)?;
                for (p_idx, name) in entries.iter().enumerate() {
                    let bytes = index.read_entry_with_file(&mut src_file, name)?;
                    let ext = page_ext(name);
                    zip.start_file(format!("{ch_dir}/{:04}.{ext}", p_idx + 1), stored)?;
                    zip.write_all(&bytes)?;
                    total_pages += 1;
                }
            }
            Some(ComicArchiveKind::Cbr | ComicArchiveKind::Cb7) => {
                let tmp = std::env::temp_dir().join(format!("kt-merge-{}", Uuid::new_v4()));
                let _guard = TempDirGuard(Some(tmp.clone()));
                extract_cbr_or_cb7_to_dir_with_progress(src, &tmp, |_, _| {})?;
                let paths = image_paths(&tmp)?;
                for (p_idx, p) in paths.iter().enumerate() {
                    let ext = p
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(str::to_ascii_lowercase)
                        .unwrap_or_else(|| "jpg".into());
                    zip.start_file(format!("{ch_dir}/{:04}.{ext}", p_idx + 1), stored)?;
                    let mut src_file = File::open(p)?;
                    io::copy(&mut src_file, &mut zip)?;
                    total_pages += 1;
                }
            }
            None => {
                let paths = image_paths(src)?;
                for (p_idx, p) in paths.iter().enumerate() {
                    let ext = p
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(str::to_ascii_lowercase)
                        .unwrap_or_else(|| "jpg".into());
                    zip.start_file(format!("{ch_dir}/{:04}.{ext}", p_idx + 1), stored)?;
                    let mut src_file = File::open(p)?;
                    io::copy(&mut src_file, &mut zip)?;
                    total_pages += 1;
                }
            }
        }
    }

    if total_pages == 0 {
        bail!("No comic pages were found across the selected chapters.");
    }
    zip.finish()?;
    progress("Merged comic volume ready", 1.0);
    Ok(total_pages)
}

/// Merge multiple rich document files (`.md`, `.txt`, `.html`, `.docx`, `.odt`, `.fb2`,
/// `.fb2.zip`, `.rtf`, `.tex`, `.org`, `.adoc`) into a single multi-chapter EPUB 3 anthology
/// preserving per-document images, footnotes (with collision-free IDs), styles, and TOC!
#[allow(clippy::too_many_arguments)]
pub fn merge_documents_to_epub<F>(
    inputs: &[PathBuf],
    output_epub: &Path,
    title: &str,
    author: &str,
    mut progress: F,
) -> Result<usize>
where
    F: FnMut(&str, f32),
{
    if inputs.is_empty() {
        bail!("Select at least one document file to merge.");
    }
    if let Some(parent) = output_epub.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut merged = NormalizedBook {
        title: title.trim().to_owned(),
        authors: author
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        language: String::new(),
        ..Default::default()
    };

    let total_inputs = inputs.len();
    for (doc_idx, path) in inputs.iter().enumerate() {
        if detect_doc_format(path).is_none() {
            bail!(
                "'{}' is not a supported mergeable document format.",
                path.display()
            );
        }
        progress(
            &format!("Merging document {} of {total_inputs}…", doc_idx + 1),
            doc_idx as f32 / total_inputs.max(1) as f32,
        );
        let fallback = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Part")
            .trim_end_matches(".fb2");
        let sub = parse_doc_file(path, fallback)?;

        if merged.title.is_empty() {
            merged.title = sub.title.clone();
        }
        if merged.authors.is_empty() && !sub.authors.is_empty() {
            merged.authors = sub.authors.clone();
        }
        if merged.language.is_empty() && !sub.language.is_empty() {
            merged.language = sub.language.clone();
        }
        if sub.rtl {
            merged.rtl = true;
        }
        if !sub.extra_css.trim().is_empty() {
            merged.extra_css.push('\n');
            merged.extra_css.push_str(&sub.extra_css);
        }

        // Prefix image hrefs & footnote IDs with `d{doc_idx}_` so multiple docs never collide
        let mut img_rewrites: Vec<(String, String)> = Vec::with_capacity(sub.images.len());
        for (i_idx, img) in sub.images.into_iter().enumerate() {
            let ext = img.href.rsplit_once('.').map(|(_, e)| e).unwrap_or("jpg");
            let new_href = format!("images/d{doc_idx}_{i_idx}.{ext}");
            if merged.cover_href.is_none() && sub.cover_href.as_deref() == Some(img.href.as_str()) {
                merged.cover_href = Some(new_href.clone());
            }
            img_rewrites.push((img.href, new_href.clone()));
            merged.images.push(NormalizedImage {
                href: new_href,
                mime: img.mime,
                bytes: img.bytes,
            });
        }

        let mut fn_rewrites: Vec<(String, String)> = Vec::with_capacity(sub.footnotes.len());
        for note in sub.footnotes {
            let new_id = format!("d{doc_idx}_{}", note.id);
            fn_rewrites.push((note.id, new_id.clone()));
            let mut body = note.body_xhtml;
            for (old, new) in &img_rewrites {
                body = body.replace(old, new);
            }
            merged.footnotes.push(NormalizedFootnote {
                id: new_id,
                body_xhtml: body,
            });
        }

        for ch in sub.chapters {
            let mut body = ch.body_xhtml;
            for (old, new) in &img_rewrites {
                body = body.replace(old, new);
            }
            for (old_id, new_id) in &fn_rewrites {
                body = body.replace(
                    &format!("notes.xhtml#{old_id}"),
                    &format!("notes.xhtml#{new_id}"),
                );
                body = body.replace(
                    &format!("href=\"#{old_id}\""),
                    &format!("href=\"#{new_id}\""),
                );
                body = body.replace(&format!("id=\"{old_id}\""), &format!("id=\"{new_id}\""));
            }
            let ch_num = merged.chapters.len();
            merged.chapters.push(NormalizedChapter {
                title: ch.title,
                href: format!("ch{ch_num}.xhtml"),
                body_xhtml: body,
            });
        }
    }

    if merged.language.is_empty() {
        merged.language = "en".into();
    }
    if merged.chapters.is_empty() {
        bail!("No readable chapters were found across the selected documents.");
    }
    let count = merged.chapters.len();
    write_normalized_book_as_epub(&merged, output_epub, title, author)?;
    progress("Merged anthology ready", 1.0);
    Ok(count)
}

fn sanitize_chapter_folder(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
                c
            } else {
                ' '
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "Chapter".into()
    } else {
        trimmed.chars().take(60).collect()
    }
}

fn page_ext(name: &str) -> &str {
    name.rsplit_once('.')
        .map(|(_, e)| e)
        .filter(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "webp"
            )
        })
        .unwrap_or("jpg")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::images::encode_opaque_jpeg_rgb;
    use image::{Rgb, RgbImage};

    #[test]
    fn merges_multiple_comic_folders_and_cbz_into_chaptered_cbz() {
        let dir = std::env::temp_dir().join(format!("kt-merge-comic-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let p1 = encode_opaque_jpeg_rgb(&RgbImage::from_pixel(400, 600, Rgb([230, 50, 50])), 85)
            .unwrap();
        let p2 = encode_opaque_jpeg_rgb(&RgbImage::from_pixel(400, 600, Rgb([50, 200, 50])), 85)
            .unwrap();

        // Chapter 1: folder
        let ch1_dir = dir.join("Chapter 1 - Dawn");
        fs::create_dir_all(&ch1_dir).unwrap();
        fs::write(ch1_dir.join("001.jpg"), &p1).unwrap();
        fs::write(ch1_dir.join("002.jpg"), &p2).unwrap();

        // Chapter 2: CBZ
        let ch2_cbz = dir.join("Chapter 2 - Dusk.cbz");
        {
            let mut z = zip::ZipWriter::new(File::create(&ch2_cbz).unwrap());
            z.start_file("001.jpg", zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(&p2).unwrap();
            z.finish().unwrap();
        }

        let merged_cbz = dir.join("Volume 1.cbz");
        let total = merge_comic_chapters_to_cbz(
            &[ch1_dir, ch2_cbz],
            &merged_cbz,
            "Epic Manga Vol. 1",
            "Mangaka",
            Some("Epic Manga"),
            Some("1"),
            "rtl",
            |_, _| {},
        )
        .unwrap();
        assert_eq!(total, 3);

        let entries = cbz_image_entries(&merged_cbz).unwrap();
        assert_eq!(entries.len(), 3);
        assert!(entries[0].starts_with("001 - Chapter 1 - Dawn/"));
        assert!(entries[2].starts_with("002 - Chapter 2 - Dusk/"));

        let _ = fs::remove_dir_all(dir);
    }
}
