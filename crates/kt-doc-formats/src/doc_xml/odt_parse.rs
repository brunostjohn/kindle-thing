use super::odt_render::{apply_odt_style, render_odt_inlines, render_odt_list, render_odt_table};
use super::xml_util::{attr_local, node_text, read_zip_bytes, read_zip_text};
use crate::doc_formats::{
    MAX_DOC_FILE_BYTES, MAX_EMBEDDED_IMAGE_BYTES, MAX_EMBEDDED_IMAGES, NormalizedBook,
    NormalizedChapter, NormalizedImage, sniff_image_mime_and_ext,
};
use anyhow::{Context, Result};
use roxmltree::Document;
use std::{collections::HashMap, fs::File, path::Path};

#[derive(Clone, Debug, Default)]
pub(super) struct OdtStyle {
    pub(super) bold: bool,
    pub(super) italic: bool,
    pub(super) underline: bool,
    pub(super) strike: bool,
    pub(super) sup: bool,
    pub(super) sub: bool,
    pub(super) mono: bool,
    pub(super) align: Option<&'static str>,
}

pub fn parse_odt_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let file = File::open(path).with_context(|| format!("Couldn't open {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .with_context(|| format!("Couldn't open ODT archive {}", path.display()))?;

    let mut book = NormalizedBook {
        title: fallback_title.to_owned(),
        language: "en".into(),
        ..Default::default()
    };

    // 1. Metadata (meta.xml)
    if let Some(meta_xml) = read_zip_text(&mut zip, "meta.xml", 2 * 1024 * 1024)
        && let Ok(mdoc) = Document::parse(&meta_xml)
    {
        for node in mdoc.descendants().filter(|n| n.is_element()) {
            match node.tag_name().name() {
                "title" => {
                    let t = node_text(node);
                    if !t.is_empty() {
                        book.title = t;
                    }
                }
                "creator" | "initial-creator" => {
                    let a = node_text(node);
                    if !a.is_empty() && !book.authors.contains(&a) {
                        book.authors.push(a);
                    }
                }
                "description" | "subject" if book.description.is_none() => {
                    let d = node_text(node);
                    if !d.is_empty() {
                        book.description = Some(d);
                    }
                }
                "language" => {
                    let l = node_text(node);
                    if !l.is_empty() {
                        book.language = l;
                    }
                }
                "creation-date" | "date" if book.issue_date.is_none() => {
                    let d = node_text(node);
                    if d.len() >= 10 {
                        book.issue_date = Some(d[..10].to_owned());
                    }
                }
                _ => {}
            }
        }
    }

    // 2. Load embedded images from Pictures/*
    let mut pic_hrefs: HashMap<String, String> = HashMap::new();
    let entry_names: Vec<String> = (0..zip.len())
        .filter_map(|i| {
            zip.by_index(i)
                .ok()
                .and_then(|e| e.name().ok().map(|s| s.into_owned()))
        })
        .collect();
    for entry_name in entry_names {
        if book.images.len() >= MAX_EMBEDDED_IMAGES {
            break;
        }
        if !entry_name.starts_with("Pictures/") && !entry_name.starts_with("media/") {
            continue;
        }
        if let Some(bytes) = read_zip_bytes(&mut zip, &entry_name, MAX_EMBEDDED_IMAGE_BYTES)
            && let Some((mime, ext)) = sniff_image_mime_and_ext(&bytes)
        {
            let href = format!("images/odt_{}.{ext}", book.images.len());
            pic_hrefs.insert(entry_name.clone(), href.clone());
            book.images.push(NormalizedImage {
                href,
                mime: mime.to_owned(),
                bytes,
            });
        }
    }

    // 3. Parse content.xml
    let content_xml = read_zip_text(&mut zip, "content.xml", MAX_DOC_FILE_BYTES)
        .ok_or_else(|| anyhow::anyhow!("This ODT file is missing content.xml."))?;
    let cdoc = Document::parse(&content_xml).context("Couldn't parse ODT content.xml.")?;

    // Automatic styles map
    let mut styles: HashMap<String, OdtStyle> = HashMap::new();
    for st in cdoc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "style")
    {
        let Some(name) = attr_local(st, "name") else {
            continue;
        };
        let mut s = OdtStyle::default();
        for prop in st.children().filter(|c| c.is_element()) {
            match prop.tag_name().name() {
                "text-properties" => {
                    if let Some(fw) = attr_local(prop, "font-weight")
                        && (fw == "bold" || fw.parse::<u16>().is_ok_and(|w| w >= 600))
                    {
                        s.bold = true;
                    }
                    if attr_local(prop, "font-style")
                        .is_some_and(|v| v == "italic" || v == "oblique")
                    {
                        s.italic = true;
                    }
                    if attr_local(prop, "text-underline-style").is_some_and(|v| v != "none") {
                        s.underline = true;
                    }
                    if attr_local(prop, "text-line-through-style").is_some_and(|v| v != "none") {
                        s.strike = true;
                    }
                    if let Some(pos) = attr_local(prop, "text-position") {
                        let low = pos.to_ascii_lowercase();
                        if low.starts_with("super") {
                            s.sup = true;
                        } else if low.starts_with("sub") {
                            s.sub = true;
                        }
                    }
                    if let Some(fnm) =
                        attr_local(prop, "font-name").or_else(|| attr_local(prop, "font-family"))
                    {
                        let l = fnm.to_ascii_lowercase();
                        if l.contains("mono") || l.contains("courier") || l.contains("consolas") {
                            s.mono = true;
                        }
                    }
                }
                "paragraph-properties" => {
                    if let Some(al) = attr_local(prop, "text-align") {
                        s.align = match al {
                            "center" => Some("center"),
                            "right" | "end" => Some("right"),
                            "justify" => Some("justify"),
                            _ => None,
                        };
                    }
                }
                _ => {}
            }
        }
        styles.insert(name.to_owned(), s);
    }

    let office_text = cdoc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "text")
        .ok_or_else(|| anyhow::anyhow!("This ODT file has no <office:text> body."))?;

    let mut cur_title = book.title.clone();
    let mut cur_html = String::new();
    let mut chapter_has_lead = false;

    for child in office_text.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "h" => {
                let lvl = attr_local(child, "outline-level")
                    .and_then(|v| v.parse::<u8>().ok())
                    .unwrap_or(1)
                    .clamp(1, 6);
                let inner = render_odt_inlines(child, &styles, &pic_hrefs, &mut book.footnotes);
                if inner.trim().is_empty() {
                    continue;
                }
                let plain = node_text(child);
                if lvl == 1 && !cur_html.trim().is_empty() {
                    let href = format!("ch{}.xhtml", book.chapters.len());
                    book.chapters.push(NormalizedChapter {
                        title: cur_title.clone(),
                        href,
                        body_xhtml: std::mem::take(&mut cur_html),
                    });
                    chapter_has_lead = false;
                }
                if lvl == 1 && !plain.is_empty() {
                    cur_title = plain;
                }
                cur_html.push_str(&format!("<h{lvl}>{inner}</h{lvl}>\n"));
            }
            "p" => {
                let st = attr_local(child, "style-name").and_then(|s| styles.get(s));
                let align_css = st
                    .and_then(|s| s.align)
                    .map(|a| format!(" style=\"text-align: {a};\""))
                    .unwrap_or_default();
                let inner = render_odt_inlines(child, &styles, &pic_hrefs, &mut book.footnotes);
                if inner.trim().is_empty() {
                    continue;
                }
                let wrapped = apply_odt_style(inner, st);
                let is_caption_or_styled = st.is_some_and(|s| {
                    s.italic || s.bold || matches!(s.align, Some("center" | "right"))
                }) || wrapped.starts_with("<img ")
                    || wrapped.starts_with("Figure ")
                    || wrapped.starts_with("Fig. ")
                    || wrapped.starts_with("Table ");
                if !chapter_has_lead && !is_caption_or_styled {
                    cur_html.push_str(&format!(
                        "<p class=\"chapter-lead\"{align_css}>{wrapped}</p>\n"
                    ));
                    chapter_has_lead = true;
                } else {
                    cur_html.push_str(&format!("<p{align_css}>{wrapped}</p>\n"));
                }
            }
            "list" => {
                render_odt_list(
                    child,
                    &styles,
                    &pic_hrefs,
                    &mut book.footnotes,
                    &mut cur_html,
                );
            }
            "table" => {
                render_odt_table(
                    child,
                    &styles,
                    &pic_hrefs,
                    &mut book.footnotes,
                    &mut cur_html,
                );
            }
            _ => {}
        }
    }

    if !cur_html.trim().is_empty() {
        let href = format!("ch{}.xhtml", book.chapters.len());
        book.chapters.push(NormalizedChapter {
            title: cur_title,
            href,
            body_xhtml: cur_html,
        });
    }

    Ok(book)
}
