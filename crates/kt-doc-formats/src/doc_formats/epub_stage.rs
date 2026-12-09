use anyhow::Result;
use kt_core::doc_format::NormalizedBook;
use kt_core::progress::ProgressThrottler;
use kt_core::text::xml_escape;
use kt_metadata::normalize_series_index;
use std::{
    fs::File,
    io::{BufWriter, Write as _},
    path::Path,
};

/// Package a `NormalizedBook` into a clean, standards-compliant EPUB 3 archive ready for
/// `compile_epub_to_kfx_with_sidecars` (unlocking ALL KFX features + X-Ray + Word Wise + cover sidecars!).
pub fn write_normalized_book_as_epub(
    book: &NormalizedBook,
    epub_path: &Path,
    title_override: &str,
    author_override: &str,
) -> Result<()> {
    write_normalized_book_as_epub_inner(
        book,
        epub_path,
        title_override,
        author_override,
        true,
        &mut |_, _| {},
    )
}

/// Package a `NormalizedBook` into a fast, uncompressed temporary EPUB 3 archive
/// intended solely for immediate consumption by `compile_epub_to_kfx_with_overrides`.
#[allow(dead_code)]
pub fn write_normalized_book_as_staged_epub(
    book: &NormalizedBook,
    epub_path: &Path,
    title_override: &str,
    author_override: &str,
) -> Result<()> {
    write_normalized_book_as_staged_epub_with_progress(
        book,
        epub_path,
        title_override,
        author_override,
        |_, _| {},
    )
}

pub fn write_normalized_book_as_staged_epub_with_progress<F>(
    book: &NormalizedBook,
    epub_path: &Path,
    title_override: &str,
    author_override: &str,
    mut on_progress: F,
) -> Result<()>
where
    F: FnMut(&str, f32),
{
    write_normalized_book_as_epub_inner(
        book,
        epub_path,
        title_override,
        author_override,
        false,
        &mut on_progress,
    )
}

pub(super) fn write_normalized_book_as_epub_inner(
    book: &NormalizedBook,
    epub_path: &Path,
    title_override: &str,
    author_override: &str,
    compress_text: bool,
    on_progress: &mut dyn FnMut(&str, f32),
) -> Result<()> {
    let file = BufWriter::with_capacity(256 * 1024, File::create(epub_path)?);
    let mut zip = zip::ZipWriter::new(file).set_auto_large_file();
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated = if compress_text {
        zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
    } else {
        stored
    };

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
{}
"#,
        book.extra_css
    );
    zip.start_file("OEBPS/style.css", deflated)?;
    zip.write_all(base_css.as_bytes())?;

    let mut manifest = String::from(
        "    <item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>\n    <item id=\"css\" href=\"style.css\" media-type=\"text/css\"/>\n",
    );
    let mut spine = String::new();
    let mut nav_toc = String::new();

    // Embed images (and mark cover image if present)
    let effective_cover = book
        .cover_href
        .as_deref()
        .filter(|h| book.images.iter().any(|i| i.href == *h))
        .map(str::to_owned);

    let img_total = book.images.len();
    let mut img_throttler = ProgressThrottler::default_cadence();
    for (idx, img) in book.images.iter().enumerate() {
        let props = if effective_cover.as_deref() == Some(img.href.as_str()) {
            " properties=\"cover-image\""
        } else {
            ""
        };
        manifest.push_str(&format!(
            "    <item id=\"img{idx}\" href=\"{}\" media-type=\"{}\"{props}/>\n",
            xml_escape(&img.href),
            xml_escape(&img.mime)
        ));
        zip.start_file(format!("OEBPS/{}", img.href), stored)?;
        zip.write_all(&img.bytes)?;
        let done = idx + 1;
        if img_total > 1 && img_throttler.should_emit(done, img_total) {
            on_progress(
                &format!("Staging embedded media · {done} of {img_total}"),
                0.5 * (done as f32 / img_total as f32),
            );
        }
    }

    let first_chapter_href = book
        .chapters
        .first()
        .map(|c| c.href.clone())
        .unwrap_or_else(|| "ch0.xhtml".into());

    let dir_attr = if book.rtl { " dir=\"rtl\"" } else { "" };
    let ch_total = book.chapters.len();
    let mut ch_throttler = ProgressThrottler::default_cadence();
    for (idx, ch) in book.chapters.iter().enumerate() {
        manifest.push_str(&format!(
            "    <item id=\"ch{idx}\" href=\"{}\" media-type=\"application/xhtml+xml\"/>\n",
            xml_escape(&ch.href)
        ));
        spine.push_str(&format!("    <itemref idref=\"ch{idx}\"/>\n"));
        nav_toc.push_str(&format!(
            "      <li><a href=\"{}\">{}</a></li>\n",
            xml_escape(&ch.href),
            xml_escape(&ch.title)
        ));

        let xhtml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" lang=\"{}\"{dir_attr}>\n\
<head><title>{}</title><link rel=\"stylesheet\" type=\"text/css\" href=\"style.css\"/></head>\n\
<body>\n{}\n</body>\n</html>",
            xml_escape(&book.language),
            xml_escape(&ch.title),
            ch.body_xhtml
        );
        zip.start_file(format!("OEBPS/{}", ch.href), deflated)?;
        zip.write_all(xhtml.as_bytes())?;
        let done = idx + 1;
        if ch_total > 1 && ch_throttler.should_emit(done, ch_total) {
            on_progress(
                &format!("Staging chapters · {done} of {ch_total}"),
                0.5 + 0.5 * (done as f32 / ch_total as f32),
            );
        }
    }

    // Dedicated notes chapter for native Kindle popup footnotes ($615:$281 + $183:$455)
    if !book.footnotes.is_empty() {
        manifest.push_str(
            "    <item id=\"notes\" href=\"notes.xhtml\" media-type=\"application/xhtml+xml\"/>\n",
        );
        spine.push_str("    <itemref idref=\"notes\"/>\n");
        let mut notes_body = String::from("<h2>Notes</h2>\n");
        for note in &book.footnotes {
            notes_body.push_str(&format!(
                "<aside id=\"{}\" epub:type=\"footnote\">{}</aside>\n",
                xml_escape(&note.id),
                note.body_xhtml
            ));
        }
        let notes_xhtml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" lang=\"{}\"{dir_attr}>\n\
<head><title>Notes</title><link rel=\"stylesheet\" type=\"text/css\" href=\"style.css\"/></head>\n\
<body>\n{notes_body}</body>\n</html>",
            xml_escape(&book.language)
        );
        zip.start_file("OEBPS/notes.xhtml", deflated)?;
        zip.write_all(notes_xhtml.as_bytes())?;
    }

    // Metadata
    let eff_title = if !title_override.trim().is_empty() {
        title_override.trim()
    } else {
        book.title.trim()
    };
    let mut meta_xml = String::new();
    let authors: Vec<String> = if !author_override.trim().is_empty() {
        author_override
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    } else {
        book.authors.clone()
    };
    for a in &authors {
        meta_xml.push_str(&format!("    <dc:creator>{}</dc:creator>\n", xml_escape(a)));
    }
    if let Some(ref p) = book.publisher {
        meta_xml.push_str(&format!(
            "    <dc:publisher>{}</dc:publisher>\n",
            xml_escape(p)
        ));
    }
    if let Some(ref d) = book.description {
        meta_xml.push_str(&format!(
            "    <dc:description>{}</dc:description>\n",
            xml_escape(d)
        ));
    }
    if let Some(ref dt) = book.issue_date {
        meta_xml.push_str(&format!("    <dc:date>{}</dc:date>\n", xml_escape(dt)));
    }
    if let Some(ref isbn) = book.isbn {
        meta_xml.push_str(&format!(
            "    <dc:identifier>urn:isbn:{}</dc:identifier>\n",
            xml_escape(isbn)
        ));
    }
    if let Some(ref series) = book.series
        && !series.trim().is_empty()
    {
        meta_xml.push_str(&format!(
            "    <meta property=\"belongs-to-collection\" id=\"series\">{}</meta>\n",
            xml_escape(series.trim())
        ));
        meta_xml
            .push_str("    <meta refines=\"#series\" property=\"collection-type\">series</meta>\n");
        if let Some(ref pos) = book.series_index {
            let norm = normalize_series_index(pos);
            if !norm.is_empty() {
                meta_xml.push_str(&format!(
                    "    <meta refines=\"#series\" property=\"group-position\">{}</meta>\n",
                    xml_escape(&norm)
                ));
            }
        }
    }

    let spine_dir = if book.rtl {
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
        xml_escape(&book.language)
    );
    zip.start_file("OEBPS/content.opf", deflated)?;
    zip.write_all(opf.as_bytes())?;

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
        xml_escape(&first_chapter_href)
    );
    zip.start_file("OEBPS/nav.xhtml", deflated)?;
    zip.write_all(nav.as_bytes())?;

    zip.finish()?;
    Ok(())
}
