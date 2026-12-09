use super::fb2_inspect::read_fb2_zip_bytes;
use super::fb2_render::{render_fb2_block, render_fb2_section};
use super::xml_util::{attr_local, decode_xml_bytes, node_text, sanitize_id};
use crate::doc_formats::{
    MAX_EMBEDDED_IMAGE_BYTES, MAX_EMBEDDED_IMAGES, NormalizedBook, NormalizedChapter,
    NormalizedFootnote, NormalizedImage, decode_base64, sniff_image_mime_and_ext, xml_escape,
};
use anyhow::{Context, Result};
use kt_metadata::normalize_series_index;
use roxmltree::{Document, Node};
use std::{collections::HashMap, fs, path::Path};

pub fn parse_fb2_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let bytes = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    parse_fb2_bytes(&bytes, fallback_title)
}

pub fn parse_fb2_zip_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let bytes = read_fb2_zip_bytes(path)?;
    parse_fb2_bytes(&bytes, fallback_title)
}

pub(super) fn parse_fb2_bytes(bytes: &[u8], fallback_title: &str) -> Result<NormalizedBook> {
    let xml = decode_xml_bytes(bytes);
    let doc = Document::parse(&xml).context("Couldn't parse FictionBook (FB2) XML.")?;
    let root = doc.root_element();

    let mut book = NormalizedBook {
        title: fallback_title.to_owned(),
        language: "en".into(),
        ..Default::default()
    };

    // 1. Collect all <binary> embedded images first
    let mut binary_href_map: HashMap<String, String> = HashMap::new();
    for node in root
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "binary")
    {
        if book.images.len() >= MAX_EMBEDDED_IMAGES {
            break;
        }
        let Some(id) = attr_local(node, "id")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let mut raw_b64 = String::new();
        for child in node.children() {
            if let Some(t) = child.text() {
                raw_b64.push_str(t);
            }
        }
        let img_bytes = decode_base64(&raw_b64);
        if img_bytes.is_empty() || img_bytes.len() as u64 > MAX_EMBEDDED_IMAGE_BYTES {
            continue;
        }
        let Some((mime, ext)) = sniff_image_mime_and_ext(&img_bytes) else {
            continue;
        };
        let href = format!("images/fb2_{}.{ext}", book.images.len());
        binary_href_map.insert(id.to_owned(), href.clone());
        book.images.push(NormalizedImage {
            href,
            mime: mime.to_owned(),
            bytes: img_bytes,
        });
    }

    // 2. Parse <description> metadata
    if let Some(desc) = root
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "description")
    {
        if let Some(ti) = desc
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "title-info")
        {
            for child in ti.children().filter(|n| n.is_element()) {
                match child.tag_name().name() {
                    "book-title" => {
                        let t = node_text(child);
                        if !t.is_empty() {
                            book.title = t;
                        }
                    }
                    "author" => {
                        let first = child
                            .children()
                            .find(|c| c.tag_name().name() == "first-name")
                            .map(node_text)
                            .unwrap_or_default();
                        let middle = child
                            .children()
                            .find(|c| c.tag_name().name() == "middle-name")
                            .map(node_text)
                            .unwrap_or_default();
                        let last = child
                            .children()
                            .find(|c| c.tag_name().name() == "last-name")
                            .map(node_text)
                            .unwrap_or_default();
                        let nick = child
                            .children()
                            .find(|c| c.tag_name().name() == "nickname")
                            .map(node_text)
                            .unwrap_or_default();
                        let full = [first, middle, last]
                            .into_iter()
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join(" ");
                        let name = if !full.is_empty() { full } else { nick };
                        if !name.is_empty() && !book.authors.contains(&name) {
                            book.authors.push(name);
                        }
                    }
                    "lang" => {
                        let l = node_text(child);
                        if !l.is_empty() {
                            let lower = l.to_ascii_lowercase();
                            book.rtl = lower.starts_with("ar")
                                || lower.starts_with("he")
                                || lower.starts_with("fa")
                                || lower.starts_with("ur");
                            book.language = l;
                        }
                    }
                    "annotation" => {
                        let a = node_text(child);
                        if !a.is_empty() {
                            book.description = Some(a);
                        }
                    }
                    "date" => {
                        let d = attr_local(child, "value")
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .unwrap_or_else(|| node_text(child));
                        if !d.is_empty() {
                            book.issue_date = Some(d);
                        }
                    }
                    "sequence" => {
                        if book.series.is_none()
                            && let Some(seq_name) = attr_local(child, "name")
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        {
                            book.series = Some(seq_name.to_owned());
                            if let Some(num) = attr_local(child, "number")
                                .map(normalize_series_index)
                                .filter(|s| !s.is_empty())
                            {
                                book.series_index = Some(num);
                            }
                        }
                    }
                    "coverpage" => {
                        if let Some(img_el) = child
                            .descendants()
                            .find(|n| n.is_element() && n.tag_name().name() == "image")
                            && let Some(href) = attr_local(img_el, "href")
                        {
                            let key = href.trim().trim_start_matches('#');
                            if let Some(mapped) = binary_href_map.get(key) {
                                book.cover_href = Some(mapped.clone());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some(pi) = desc
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "publish-info")
        {
            for child in pi.children().filter(|n| n.is_element()) {
                match child.tag_name().name() {
                    "publisher" => {
                        let p = node_text(child);
                        if !p.is_empty() {
                            book.publisher = Some(p);
                        }
                    }
                    "isbn" => {
                        let i = node_text(child);
                        if !i.is_empty() {
                            book.isbn = Some(i);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // 3. First pass: collect footnote bodies (<body name="notes"> / <body name="comments">)
    let mut note_ids: HashMap<String, String> = HashMap::new();
    let bodies: Vec<Node<'_, '_>> = root
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "body")
        .collect();

    for body in &bodies {
        let name = attr_local(*body, "name").unwrap_or("").to_ascii_lowercase();
        if name == "notes" || name == "comments" {
            for sec in body
                .descendants()
                .filter(|n| n.is_element() && n.tag_name().name() == "section")
            {
                let Some(raw_id) = attr_local(sec, "id")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let clean_id = sanitize_id(raw_id);
                note_ids.insert(raw_id.to_owned(), clean_id);
            }
        }
    }

    for body in &bodies {
        let name = attr_local(*body, "name").unwrap_or("").to_ascii_lowercase();
        if name == "notes" || name == "comments" {
            for sec in body
                .descendants()
                .filter(|n| n.is_element() && n.tag_name().name() == "section")
            {
                let Some(raw_id) = attr_local(sec, "id")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let Some(clean_id) = note_ids.get(raw_id).cloned() else {
                    continue;
                };
                let mut html = String::new();
                for child in sec.children().filter(|n| n.is_element()) {
                    if child.tag_name().name() == "title" {
                        let t = node_text(child);
                        if !t.is_empty() {
                            html.push_str(&format!("<p><strong>{}</strong></p>", xml_escape(&t)));
                        }
                    } else {
                        render_fb2_block(child, &binary_href_map, &note_ids, 3, &mut html);
                    }
                }
                if !html.trim().is_empty() {
                    book.footnotes.push(NormalizedFootnote {
                        id: clean_id,
                        body_xhtml: html,
                    });
                }
            }
        }
    }

    // 4. Second pass: render main <body> sections into chapters
    for body in &bodies {
        let name = attr_local(*body, "name").unwrap_or("").to_ascii_lowercase();
        if name == "notes" || name == "comments" {
            continue;
        }
        let mut preamble_html = String::new();
        let mut sections = Vec::new();
        for child in body.children().filter(|n| n.is_element()) {
            if child.tag_name().name() == "section" {
                sections.push(child);
            } else {
                render_fb2_block(child, &binary_href_map, &note_ids, 1, &mut preamble_html);
            }
        }
        if !preamble_html.trim().is_empty() && sections.is_empty() {
            let href = format!("ch{}.xhtml", book.chapters.len());
            book.chapters.push(NormalizedChapter {
                title: book.title.clone(),
                href,
                body_xhtml: preamble_html,
            });
            continue;
        }
        for (idx, sec) in sections.into_iter().enumerate() {
            let mut html = String::new();
            if idx == 0 && !preamble_html.trim().is_empty() {
                html.push_str(&preamble_html);
            }
            let ch_title = sec
                .children()
                .find(|n| n.is_element() && n.tag_name().name() == "title")
                .map(node_text)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Chapter {}", book.chapters.len() + 1));
            render_fb2_section(sec, &binary_href_map, &note_ids, 1, &mut html);
            if !html.trim().is_empty() {
                let href = format!("ch{}.xhtml", book.chapters.len());
                book.chapters.push(NormalizedChapter {
                    title: ch_title,
                    href,
                    body_xhtml: html,
                });
            }
        }
    }

    Ok(book)
}
