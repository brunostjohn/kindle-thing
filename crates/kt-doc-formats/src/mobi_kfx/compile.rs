use super::ExtractedMobi;
use super::extract::extract_mobi_content_with_progress;
use anyhow::Result;
use kt_core::{fs_util::TempFileGuard, text::xml_escape};
use kt_epub::epub_kfx::{EpubCompileOverrides, compile_epub_to_kfx_with_overrides};
use kt_kfx::kfx::ValidationSummary;
use kt_sidecars::KindleSidecarBundle;
use std::{
    fs::File,
    io::{BufWriter, Write},
    path::Path,
};

/// Package an `ExtractedMobi` into a clean EPUB 3 archive so our full EPUB→KFX compiler
/// automatically grants every `.mobi`/`.azw3` book Enhanced Typesetting, Drop Caps, Tables,
/// Landmarks, X-Ray, Word Wise, and `EBOK` support.
#[allow(dead_code)]
pub fn write_extracted_mobi_as_epub(
    mobi: &ExtractedMobi,
    epub_dest: &Path,
    title_override: &str,
    author_override: &str,
) -> Result<()> {
    write_extracted_mobi_as_epub_inner(mobi, epub_dest, title_override, author_override, true)
}

fn write_extracted_mobi_as_epub_inner(
    mobi: &ExtractedMobi,
    epub_dest: &Path,
    title_override: &str,
    author_override: &str,
    compress_text: bool,
) -> Result<()> {
    let file = BufWriter::with_capacity(256 * 1024, File::create(epub_dest)?);
    let mut zip = zip::ZipWriter::new(file).set_auto_large_file();
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let text_opts = if compress_text {
        zip::write::SimpleFileOptions::default()
    } else {
        stored
    };

    zip.start_file("mimetype", stored)?;
    zip.write_all(b"application/epub+zip")?;

    zip.start_file("META-INF/container.xml", text_opts)?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
    )?;

    let title = if title_override.trim().is_empty() {
        &mobi.title
    } else {
        title_override
    };
    let authors_str = if author_override.trim().is_empty() {
        mobi.authors.join("; ")
    } else {
        author_override.to_owned()
    };

    let mut manifest = String::new();
    let mut spine = String::new();
    let mut nav_items = String::new();

    manifest.push_str(
        "    <item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>\n",
    );

    for (i, (label, html_body)) in mobi.chapters.iter().enumerate() {
        let ch_name = format!("ch{i:04}.xhtml");
        manifest.push_str(&format!(
            "    <item id=\"ch{i}\" href=\"{ch_name}\" media-type=\"application/xhtml+xml\"/>\n"
        ));
        spine.push_str(&format!("    <itemref idref=\"ch{i}\"/>\n"));
        nav_items.push_str(&format!(
            "      <li><a href=\"{ch_name}\">{}</a></li>\n",
            xml_escape(label)
        ));

        let xhtml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<html xmlns=\"http://www.w3.org/1999/xhtml\"><head><title>{}</title></head><body>\n{html_body}\n</body></html>",
            xml_escape(label)
        );
        zip.start_file(format!("OEBPS/{ch_name}"), text_opts)?;
        zip.write_all(xhtml.as_bytes())?;
    }

    for (i, (fname, bytes)) in mobi.images.iter().enumerate() {
        let media = if fname.ends_with(".png") {
            "image/png"
        } else if fname.ends_with(".gif") {
            "image/gif"
        } else if fname.ends_with(".webp") {
            "image/webp"
        } else {
            "image/jpeg"
        };
        let props = if mobi.cover_image_name.as_deref() == Some(fname.as_str()) {
            " properties=\"cover-image\""
        } else {
            ""
        };
        manifest.push_str(&format!(
            "    <item id=\"img{i}\" href=\"images/{fname}\" media-type=\"{media}\"{props}/>\n"
        ));
        zip.start_file(format!("OEBPS/images/{fname}"), stored)?;
        zip.write_all(bytes)?;
    }

    let mut extra_meta = String::new();
    for a in authors_str
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        extra_meta.push_str(&format!("    <dc:creator>{}</dc:creator>\n", xml_escape(a)));
    }
    if let Some(ref p) = mobi.publisher {
        extra_meta.push_str(&format!(
            "    <dc:publisher>{}</dc:publisher>\n",
            xml_escape(p)
        ));
    }
    if let Some(ref d) = mobi.description {
        extra_meta.push_str(&format!(
            "    <dc:description>{}</dc:description>\n",
            xml_escape(d)
        ));
    }
    if let Some(ref dt) = mobi.issue_date {
        extra_meta.push_str(&format!("    <dc:date>{}</dc:date>\n", xml_escape(dt)));
    }

    let opf = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<package xmlns=\"http://www.idpf.org/2007/opf\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" version=\"3.0\">\n  <metadata>\n    <dc:title>{}</dc:title>\n    <dc:language>{}</dc:language>\n{extra_meta}  </metadata>\n  <manifest>\n{manifest}  </manifest>\n  <spine>\n{spine}  </spine>\n</package>",
        xml_escape(title),
        xml_escape(&mobi.language),
    );
    zip.start_file("OEBPS/content.opf", text_opts)?;
    zip.write_all(opf.as_bytes())?;

    let nav = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\"><body><nav epub:type=\"toc\"><ol>\n{nav_items}    </ol></nav></body></html>"
    );
    zip.start_file("OEBPS/nav.xhtml", text_opts)?;
    zip.write_all(nav.as_bytes())?;

    zip.finish()?;
    Ok(())
}

/// Re-compile a DRM-free `.mobi`, `.azw3`, `.azw`, or `.prc` file into native
/// Enhanced-Typesetting KFX + X-Ray, Word Wise, and Lockscreen Cover sidecars!
#[allow(dead_code, clippy::too_many_arguments)]
pub fn compile_mobi_to_kfx_with_sidecars<F>(
    mobi_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    progress: F,
) -> Result<(ValidationSummary, KindleSidecarBundle)>
where
    F: FnMut(&str, f32),
{
    compile_mobi_to_kfx_with_overrides(
        mobi_path,
        output,
        title,
        author,
        identity,
        asin,
        &EpubCompileOverrides {
            auto_generate_cover: true,
            ..Default::default()
        },
        progress,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compile_mobi_to_kfx_with_overrides<F>(
    mobi_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    overrides: &EpubCompileOverrides<'_>,
    mut progress: F,
) -> Result<(ValidationSummary, KindleSidecarBundle)>
where
    F: FnMut(&str, f32),
{
    let mut extracted = extract_mobi_content_with_progress(mobi_path, |msg, frac| {
        progress(msg, frac);
    })?;
    let staged_epub = output.with_extension("mobi-stage.epub");
    let _guard = TempFileGuard::new(staged_epub.clone());
    let ch_n = extracted.chapters.len();
    let img_n = extracted.images.len();
    let stage_msg = if img_n > 0 {
        format!(
            "Staging {ch_n} {} & {img_n} {} for Enhanced Typesetting…",
            if ch_n == 1 { "chapter" } else { "chapters" },
            if img_n == 1 { "image" } else { "images" }
        )
    } else {
        format!(
            "Staging {ch_n} {} for Enhanced Typesetting…",
            if ch_n == 1 { "chapter" } else { "chapters" }
        )
    };
    progress(&stage_msg, 0.16);
    // Stage with Stored entries (no wasted Deflate+Inflate round-trip on a temp file)
    // and release extracted chapter/image buffers before compiling KFX.
    write_extracted_mobi_as_epub_inner(&extracted, &staged_epub, title, author, false)?;
    let eff_title = if title.trim().is_empty() {
        std::mem::take(&mut extracted.title)
    } else {
        title.to_owned()
    };
    drop(extracted);
    compile_epub_to_kfx_with_overrides(
        &staged_epub,
        output,
        &eff_title,
        author,
        identity,
        asin,
        overrides,
        |msg, frac| progress(msg, 0.18 + 0.82 * frac.clamp(0.0, 1.0)),
    )
}
