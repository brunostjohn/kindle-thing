//! Pure-Rust EPUB metadata & cover inspector.

use super::{ParsedBookMetadata, metadata::is_rtl_language};
use anyhow::{Context, Result, bail};
use kt_core::{
    image_sniff::detect_image_ext, text::percent_decode, zip_util::resolve_zip_relative,
};
use kt_epub::epub_rich::parse_opf_rich_metadata;
use kt_metadata::{extract_isbn_from_text, normalize_asin, normalize_isbn};
use std::{collections::HashMap, fs::File, io::Read as _, path::Path};

const MAX_COPYRIGHT_SCAN_BYTES: u64 = 64 * 1024;

pub(super) fn inspect_epub(path: &Path, fallback_title: &str) -> Result<ParsedBookMetadata> {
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

    let mut manifest_by_id: HashMap<String, String> = HashMap::new();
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
