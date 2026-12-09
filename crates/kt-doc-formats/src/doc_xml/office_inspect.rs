use super::xml_util::{attr_local, node_text, read_zip_bytes, read_zip_text};
use crate::doc_formats::{InspectedDocBook, MAX_EMBEDDED_IMAGE_BYTES, sniff_image_mime_and_ext};
use anyhow::{Context, Result, bail};
use kt_metadata::{extract_isbn_from_text, normalize_isbn};
use roxmltree::Document;
use std::{fs::File, io::Read as _, path::Path};

pub(super) fn normalize_docx_media_target(target: &str) -> String {
    if let Some(stripped) = target.strip_prefix('/') {
        stripped.to_owned()
    } else if target.starts_with("word/") {
        target.to_owned()
    } else {
        format!("word/{}", target.trim_start_matches("./"))
    }
}

/// Fast metadata + first-cover-only inspection for `.docx` files (skips parsing `word/document.xml`
/// and avoids decoding up to 500 embedded media entries during library import).
pub fn inspect_docx_file(path: &Path, fallback_title: &str) -> Result<InspectedDocBook> {
    let file = File::open(path).with_context(|| format!("Couldn't open {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .with_context(|| format!("Couldn't open DOCX archive {}", path.display()))?;

    if zip.by_name("word/document.xml").is_err() {
        bail!("This DOCX file is missing word/document.xml.");
    }

    let mut title = fallback_title.to_owned();
    let mut authors: Vec<String> = Vec::new();
    let mut description: Option<String> = None;

    if let Some(core_xml) = read_zip_text(&mut zip, "docProps/core.xml", 2 * 1024 * 1024)
        && let Ok(core_doc) = Document::parse(&core_xml)
    {
        for node in core_doc.descendants().filter(|n| n.is_element()) {
            match node.tag_name().name() {
                "title" => {
                    let t = node_text(node);
                    if !t.is_empty() {
                        title = t;
                    }
                }
                "creator" => {
                    let a = node_text(node);
                    if !a.is_empty() && !authors.contains(&a) {
                        authors.push(a);
                    }
                }
                "description" | "subject" if description.is_none() => {
                    let d = node_text(node);
                    if !d.is_empty() {
                        description = Some(d);
                    }
                }
                _ => {}
            }
        }
    }

    let mut cover: Option<(&'static str, Vec<u8>)> = None;
    if let Some(rels_xml) = read_zip_text(&mut zip, "word/_rels/document.xml.rels", 4 * 1024 * 1024)
        && let Ok(rels_doc) = Document::parse(&rels_xml)
    {
        for rel in rels_doc
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "Relationship")
        {
            if attr_local(rel, "TargetMode").is_some_and(|m| m.eq_ignore_ascii_case("External")) {
                continue;
            }
            let Some(target) = attr_local(rel, "Target") else {
                continue;
            };
            let zip_path = normalize_docx_media_target(target);
            if zip_path.len() < "word/media/".len()
                || !zip_path[.."word/media/".len()].eq_ignore_ascii_case("word/media/")
            {
                continue;
            }
            if let Some(bytes) = read_zip_bytes(&mut zip, &zip_path, MAX_EMBEDDED_IMAGE_BYTES)
                && let Some((_, ext)) = sniff_image_mime_and_ext(&bytes)
            {
                cover = Some((ext, bytes));
                break;
            }
        }
    }

    let isbn = description
        .as_deref()
        .and_then(extract_isbn_from_text)
        .as_deref()
        .and_then(normalize_isbn)
        .unwrap_or_default();

    Ok(InspectedDocBook {
        title,
        author: authors.join("; "),
        series: String::new(),
        series_index: String::new(),
        isbn,
        asin: String::new(),
        direction: "ltr".into(),
        cover,
    })
}

/// Fast metadata + first-cover-only inspection for `.odt` files (skips parsing `content.xml`
/// and avoids reading up to 500 embedded picture entries during library import).
pub fn inspect_odt_file(path: &Path, fallback_title: &str) -> Result<InspectedDocBook> {
    let file = File::open(path).with_context(|| format!("Couldn't open {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .with_context(|| format!("Couldn't open ODT archive {}", path.display()))?;

    if zip.by_name("content.xml").is_err() {
        bail!("This ODT file is missing content.xml.");
    }

    let mut title = fallback_title.to_owned();
    let mut authors: Vec<String> = Vec::new();
    let mut description: Option<String> = None;

    if let Some(meta_xml) = read_zip_text(&mut zip, "meta.xml", 2 * 1024 * 1024)
        && let Ok(mdoc) = Document::parse(&meta_xml)
    {
        for node in mdoc.descendants().filter(|n| n.is_element()) {
            match node.tag_name().name() {
                "title" => {
                    let t = node_text(node);
                    if !t.is_empty() {
                        title = t;
                    }
                }
                "creator" | "initial-creator" => {
                    let a = node_text(node);
                    if !a.is_empty() && !authors.contains(&a) {
                        authors.push(a);
                    }
                }
                "description" | "subject" if description.is_none() => {
                    let d = node_text(node);
                    if !d.is_empty() {
                        description = Some(d);
                    }
                }
                _ => {}
            }
        }
    }

    let mut cover: Option<(&'static str, Vec<u8>)> = None;
    for i in 0..zip.len() {
        let Ok(entry) = zip.by_index(i) else {
            continue;
        };
        if entry.is_dir() || entry.size() > MAX_EMBEDDED_IMAGE_BYTES {
            continue;
        }
        let Ok(name) = entry.name() else {
            continue;
        };
        if !name.starts_with("Pictures/") && !name.starts_with("media/") {
            continue;
        }
        let mut bytes = Vec::with_capacity((entry.size() as usize).min(4 * 1024 * 1024));
        if entry
            .take(MAX_EMBEDDED_IMAGE_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_ok()
            && bytes.len() as u64 <= MAX_EMBEDDED_IMAGE_BYTES
            && let Some((_, ext)) = sniff_image_mime_and_ext(&bytes)
        {
            cover = Some((ext, bytes));
            break;
        }
    }

    let isbn = description
        .as_deref()
        .and_then(extract_isbn_from_text)
        .as_deref()
        .and_then(normalize_isbn)
        .unwrap_or_default();

    Ok(InspectedDocBook {
        title,
        author: authors.join("; "),
        series: String::new(),
        series_index: String::new(),
        isbn,
        asin: String::new(),
        direction: "ltr".into(),
        cover,
    })
}
