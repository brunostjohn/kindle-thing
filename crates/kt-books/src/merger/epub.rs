//! Multi-document streaming EPUB 3 anthology builder.

use super::xhtml::rewrite_xhtml_attributes;
use anyhow::{Context, Result, bail};
use kt_core::{
    doc_format::detect_doc_format,
    fs_util::{TempFileGuard, replace_file},
    text::xml_escape,
};
use kt_doc_formats::doc_formats::parse_doc_file;
use rustc_hash::FxHashMap;
use std::{
    fs::{self, File},
    io::{BufWriter, Write as _},
    path::{Path, PathBuf},
};
use uuid::Uuid;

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
    for path in inputs {
        if detect_doc_format(path).is_none() {
            bail!(
                "'{}' is not a supported mergeable document format.",
                path.display()
            );
        }
    }
    if let Some(parent) = output_epub.parent() {
        fs::create_dir_all(parent)?;
    }

    let file_name = output_epub
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("merged.epub");
    let pending_path = output_epub.with_file_name(format!(
        ".{file_name}.{}.pending.epub",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    let mut pending_guard = TempFileGuard::new(pending_path.clone());

    let chapter_count = {
        let file = File::create(&pending_path)
            .with_context(|| format!("Couldn't create merged EPUB {}", output_epub.display()))?;
        let mut zip =
            zip::ZipWriter::new(BufWriter::with_capacity(1024 * 1024, file)).set_auto_large_file();
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let deflated = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);

        // EPUB 3 requires `mimetype` first and uncompressed
        zip.start_file("mimetype", stored)?;
        zip.write_all(b"application/epub+zip")?;

        zip.start_file("META-INF/container.xml", deflated)?;
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
        )?;

        let mut merged_title = title.trim().to_owned();
        let mut merged_authors: Vec<String> = author
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let mut merged_language = String::new();
        let mut merged_rtl = false;
        let mut extra_css = String::new();
        let mut cover_href: Option<String> = None;

        let mut manifest = String::from(
            "    <item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>\n    <item id=\"css\" href=\"style.css\" media-type=\"text/css\"/>\n",
        );
        let mut spine = String::new();
        let mut nav_toc = String::new();
        let mut notes_body = String::new();
        let mut has_footnotes = false;
        let mut img_count = 0usize;
        let mut chapter_count = 0usize;
        let mut first_chapter_href: Option<String> = None;

        let total_inputs = inputs.len();
        for (doc_idx, path) in inputs.iter().enumerate() {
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

            if merged_title.is_empty() {
                merged_title = sub.title.clone();
            }
            if merged_authors.is_empty() && !sub.authors.is_empty() {
                merged_authors = sub.authors.clone();
            }
            if merged_language.is_empty() && !sub.language.is_empty() {
                merged_language = sub.language.clone();
            }
            if sub.rtl {
                merged_rtl = true;
            }
            if !sub.extra_css.trim().is_empty() {
                extra_css.push('\n');
                extra_css.push_str(&sub.extra_css);
            }

            // Stream this document's images directly into the EPUB ZIP and drop raw bytes immediately
            let mut img_rewrites: Vec<(String, String)> = Vec::with_capacity(sub.images.len());
            for (i_idx, img) in sub.images.into_iter().enumerate() {
                let ext = img.href.rsplit_once('.').map(|(_, e)| e).unwrap_or("jpg");
                let new_href = format!("images/d{doc_idx}_{i_idx}.{ext}");
                let is_cover =
                    cover_href.is_none() && sub.cover_href.as_deref() == Some(img.href.as_str());
                if is_cover {
                    cover_href = Some(new_href.clone());
                }
                let props = if is_cover {
                    " properties=\"cover-image\""
                } else {
                    ""
                };
                manifest.push_str(&format!(
                    "    <item id=\"img{img_count}\" href=\"{}\" media-type=\"{}\"{props}/>\n",
                    xml_escape(&new_href),
                    xml_escape(&img.mime)
                ));
                img_count += 1;

                zip.start_file(format!("OEBPS/{new_href}"), stored)?;
                zip.write_all(&img.bytes)?;
                img_rewrites.push((img.href, new_href));
            }

            let mut fn_rewrites: Vec<(String, String)> = Vec::with_capacity(sub.footnotes.len());
            for note in &sub.footnotes {
                fn_rewrites.push((note.id.clone(), format!("d{doc_idx}_{}", note.id)));
            }

            let img_map: FxHashMap<&str, &str> = img_rewrites
                .iter()
                .map(|(old, new)| (old.as_str(), new.as_str()))
                .collect();
            let fn_map: FxHashMap<&str, &str> = fn_rewrites
                .iter()
                .map(|(old, new)| (old.as_str(), new.as_str()))
                .collect();

            for (note, (_, new_id)) in sub.footnotes.into_iter().zip(fn_rewrites.iter()) {
                if !has_footnotes {
                    notes_body.push_str("<h2>Notes</h2>\n");
                    has_footnotes = true;
                }
                let body = rewrite_xhtml_attributes(&note.body_xhtml, &img_map, &fn_map);
                notes_body.push_str(&format!(
                    "<aside id=\"{}\" epub:type=\"footnote\">{body}</aside>\n",
                    xml_escape(new_id),
                ));
            }

            let ch_lang = if !sub.language.is_empty() {
                sub.language.as_str()
            } else if !merged_language.is_empty() {
                merged_language.as_str()
            } else {
                "en"
            };
            let ch_lang_escaped = xml_escape(ch_lang);
            let ch_dir_attr = if sub.rtl || merged_rtl {
                " dir=\"rtl\""
            } else {
                ""
            };

            for ch in sub.chapters {
                let body = rewrite_xhtml_attributes(&ch.body_xhtml, &img_map, &fn_map);
                let ch_href = format!("ch{chapter_count}.xhtml");
                if first_chapter_href.is_none() {
                    first_chapter_href = Some(ch_href.clone());
                }
                manifest.push_str(&format!(
                    "    <item id=\"ch{chapter_count}\" href=\"{ch_href}\" media-type=\"application/xhtml+xml\"/>\n"
                ));
                spine.push_str(&format!("    <itemref idref=\"ch{chapter_count}\"/>\n"));
                nav_toc.push_str(&format!(
                    "      <li><a href=\"{ch_href}\">{}</a></li>\n",
                    xml_escape(&ch.title)
                ));

                let xhtml = format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" lang=\"{ch_lang_escaped}\"{ch_dir_attr}>\n\
<head><title>{}</title><link rel=\"stylesheet\" type=\"text/css\" href=\"style.css\"/></head>\n\
<body>\n{body}\n</body>\n</html>",
                    xml_escape(&ch.title),
                );
                zip.start_file(format!("OEBPS/{ch_href}"), deflated)?;
                zip.write_all(xhtml.as_bytes())?;
                chapter_count += 1;
            }
            // `sub`, `img_map`, `fn_map`, `img_rewrites`, and `fn_rewrites` drop here before the next document
        }

        if chapter_count == 0 {
            bail!("No readable chapters were found across the selected documents.");
        }
        if merged_language.is_empty() {
            merged_language = "en".into();
        }

        // Shared Kindle-polished book stylesheet
        let base_css = format!(
            r#"
body {{ line-height: 1.45; }}
h1 {{ font-size: 1.5em; margin-top: 1.2em; margin-bottom: 0.6em; page-break-after: avoid; }}
h2 {{ font-size: 1.25em; margin-top: 1em; margin-bottom: 0.5em; page-break-after: avoid; }}
h3 {{ font-size: 1.1em; margin-top: 0.8em; margin-bottom: 0.4em; page-break-after: avoid; }}
p.chapter-lead::first-letter {{ float: left; font-size: 2.8em; }}
blockquote {{ margin-left: 1.5em; margin-right: 1em; font-style: italic; }}
.epigraph {{ margin-left: 2em; font-style: italic; }}
.poem {{ margin-left: 1.5em; margin-top: 0.6em; margin-bottom: 0.6em; }}
.stanza {{ margin-bottom: 0.6em; }}
pre {{ font-family: monospace; white-space: pre; padding: 6pt 8pt; border: 0.75pt solid #cccccc; border-radius: 3pt; }}
code {{ font-family: monospace; }}
table {{ border-collapse: collapse; margin-top: 0.6em; margin-bottom: 0.6em; }}
th, td {{ border: 0.5pt solid #888888; padding: 4pt 6pt; }}
th {{ font-weight: bold; }}
hr {{ margin-top: 1em; margin-bottom: 1em; }}
.scaps {{ font-variant: small-caps; }}
{extra_css}
"#
        );
        zip.start_file("OEBPS/style.css", deflated)?;
        zip.write_all(base_css.as_bytes())?;

        let dir_attr = if merged_rtl { " dir=\"rtl\"" } else { "" };
        if has_footnotes {
            manifest.push_str(
                "    <item id=\"notes\" href=\"notes.xhtml\" media-type=\"application/xhtml+xml\"/>\n",
            );
            spine.push_str("    <itemref idref=\"notes\"/>\n");
            let notes_xhtml = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" lang=\"{}\"{dir_attr}>\n\
<head><title>Notes</title><link rel=\"stylesheet\" type=\"text/css\" href=\"style.css\"/></head>\n\
<body>\n{notes_body}</body>\n</html>",
                xml_escape(&merged_language)
            );
            zip.start_file("OEBPS/notes.xhtml", deflated)?;
            zip.write_all(notes_xhtml.as_bytes())?;
        }

        let eff_title = if !title.trim().is_empty() {
            title.trim()
        } else {
            merged_title.trim()
        };
        let mut meta_xml = String::new();
        for a in &merged_authors {
            meta_xml.push_str(&format!("    <dc:creator>{}</dc:creator>\n", xml_escape(a)));
        }
        let spine_dir = if merged_rtl {
            " page-progression-direction=\"rtl\""
        } else {
            ""
        };
        let opf = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<package xmlns=\"http://www.idpf.org/2007/opf\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" version=\"3.0\">\n\
  <metadata>\n\
    <dc:title>{}</dc:title>\n\
    <dc:language>{}</dc:language>\n\
{meta_xml}  </metadata>\n\
  <manifest>\n{manifest}  </manifest>\n\
  <spine{spine_dir}>\n{spine}  </spine>\n\
</package>",
            xml_escape(eff_title),
            xml_escape(&merged_language)
        );
        zip.start_file("OEBPS/content.opf", deflated)?;
        zip.write_all(opf.as_bytes())?;

        let first_href = first_chapter_href.as_deref().unwrap_or("ch0.xhtml");
        let nav = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\">\n\
<body>\n\
  <nav epub:type=\"toc\"><ol>\n{nav_toc}  </ol></nav>\n\
  <nav epub:type=\"landmarks\"><ol>\n\
    <li><a epub:type=\"bodymatter\" href=\"{}\">Start Reading</a></li>\n\
  </ol></nav>\n\
</body>\n\
</html>",
            xml_escape(first_href)
        );
        zip.start_file("OEBPS/nav.xhtml", deflated)?;
        zip.write_all(nav.as_bytes())?;

        progress("Writing anthology manifest & finishing EPUB…", 0.95);
        zip.finish()?;
        chapter_count
    };

    replace_file(&pending_path, output_epub)
        .with_context(|| format!("Couldn't finalize merged EPUB {}", output_epub.display()))?;
    pending_guard.disarm();
    progress("Merged anthology ready", 1.0);
    Ok(chapter_count)
}
