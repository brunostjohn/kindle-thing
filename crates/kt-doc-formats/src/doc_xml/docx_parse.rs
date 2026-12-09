use super::docx_render::{infer_docx_heading_level, render_docx_p_inlines, render_docx_table};
use super::office_inspect::normalize_docx_media_target;
use super::xml_util::{attr_local, node_text, read_zip_bytes, read_zip_text, sanitize_id};
use crate::doc_formats::{
    MAX_DOC_FILE_BYTES, MAX_EMBEDDED_IMAGE_BYTES, MAX_EMBEDDED_IMAGES, NormalizedBook,
    NormalizedChapter, NormalizedFootnote, NormalizedImage, sniff_image_mime_and_ext,
};
use anyhow::{Context, Result};
use roxmltree::Document;
use std::{collections::HashMap, fs::File, path::Path};

pub fn parse_docx_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let file = File::open(path).with_context(|| format!("Couldn't open {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .with_context(|| format!("Couldn't open DOCX archive {}", path.display()))?;

    let mut book = NormalizedBook {
        title: fallback_title.to_owned(),
        language: "en".into(),
        ..Default::default()
    };

    // 1. Core metadata (docProps/core.xml)
    if let Some(core_xml) = read_zip_text(&mut zip, "docProps/core.xml", 2 * 1024 * 1024)
        && let Ok(core_doc) = Document::parse(&core_xml)
    {
        for node in core_doc.descendants().filter(|n| n.is_element()) {
            match node.tag_name().name() {
                "title" => {
                    let t = node_text(node);
                    if !t.is_empty() {
                        book.title = t;
                    }
                }
                "creator" => {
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
                "created" if book.issue_date.is_none() => {
                    let d = node_text(node);
                    if d.len() >= 10 {
                        book.issue_date = Some(d[..10].to_owned());
                    }
                }
                _ => {}
            }
        }
    }

    // 2. Relationships (word/_rels/document.xml.rels): rId -> (target, is_external)
    let mut rels: HashMap<String, (String, bool)> = HashMap::new();
    if let Some(rels_xml) = read_zip_text(&mut zip, "word/_rels/document.xml.rels", 4 * 1024 * 1024)
        && let Ok(rels_doc) = Document::parse(&rels_xml)
    {
        for rel in rels_doc
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "Relationship")
        {
            if let (Some(id), Some(target)) = (attr_local(rel, "Id"), attr_local(rel, "Target")) {
                let external = attr_local(rel, "TargetMode")
                    .is_some_and(|m| m.eq_ignore_ascii_case("External"));
                rels.insert(id.to_owned(), (target.to_owned(), external));
            }
        }
    }

    // Preload media referenced by rels into book.images
    let mut rid_to_img_href: HashMap<String, String> = HashMap::new();
    for (rid, (target, external)) in &rels {
        if *external || book.images.len() >= MAX_EMBEDDED_IMAGES {
            continue;
        }
        let zip_path = normalize_docx_media_target(target);
        if !zip_path.to_ascii_lowercase().starts_with("word/media/") {
            continue;
        }
        if let Some(bytes) = read_zip_bytes(&mut zip, &zip_path, MAX_EMBEDDED_IMAGE_BYTES)
            && let Some((mime, ext)) = sniff_image_mime_and_ext(&bytes)
        {
            let href = format!("images/docx_{}.{ext}", book.images.len());
            rid_to_img_href.insert(rid.clone(), href.clone());
            book.images.push(NormalizedImage {
                href,
                mime: mime.to_owned(),
                bytes,
            });
        }
    }

    // 3. Styles (word/styles.xml): styleId -> heading level (1..6) or blockquote/code flag
    let mut style_headings: HashMap<String, u8> = HashMap::new();
    let mut style_quotes: HashMap<String, bool> = HashMap::new();
    if let Some(styles_xml) = read_zip_text(&mut zip, "word/styles.xml", 8 * 1024 * 1024)
        && let Ok(sdoc) = Document::parse(&styles_xml)
    {
        for st in sdoc
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "style")
        {
            let Some(sid) = attr_local(st, "styleId") else {
                continue;
            };
            let name = st
                .children()
                .find(|c| c.tag_name().name() == "name")
                .and_then(|c| attr_local(c, "val"))
                .unwrap_or("")
                .to_ascii_lowercase();
            let outline = st
                .descendants()
                .find(|c| c.tag_name().name() == "outlineLvl")
                .and_then(|c| attr_local(c, "val"))
                .and_then(|v| v.parse::<u8>().ok());
            if let Some(lvl) = outline
                && lvl < 6
            {
                style_headings.insert(sid.to_owned(), lvl + 1);
            } else if let Some(lvl) =
                infer_docx_heading_level(sid).or_else(|| infer_docx_heading_level(&name))
            {
                style_headings.insert(sid.to_owned(), lvl);
            }
            if name.contains("quote") || sid.to_ascii_lowercase().contains("quote") {
                style_quotes.insert(sid.to_owned(), true);
            }
        }
    }

    // 4. Numbering (word/numbering.xml): numId -> is_ordered
    let mut num_ordered: HashMap<String, bool> = HashMap::new();
    if let Some(num_xml) = read_zip_text(&mut zip, "word/numbering.xml", 4 * 1024 * 1024)
        && let Ok(ndoc) = Document::parse(&num_xml)
    {
        let mut abs_ordered: HashMap<String, bool> = HashMap::new();
        for abs in ndoc
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "abstractNum")
        {
            if let Some(aid) = attr_local(abs, "abstractNumId") {
                let fmt = abs
                    .descendants()
                    .find(|n| n.tag_name().name() == "numFmt")
                    .and_then(|n| attr_local(n, "val"))
                    .unwrap_or("bullet");
                abs_ordered.insert(aid.to_owned(), !fmt.eq_ignore_ascii_case("bullet"));
            }
        }
        for num in ndoc
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "num")
        {
            if let Some(nid) = attr_local(num, "numId")
                && let Some(aid) = num
                    .children()
                    .find(|n| n.tag_name().name() == "abstractNumId")
                    .and_then(|n| attr_local(n, "val"))
            {
                num_ordered.insert(
                    nid.to_owned(),
                    abs_ordered.get(aid).copied().unwrap_or(false),
                );
            }
        }
    }

    // 5. Footnotes & Endnotes (word/footnotes.xml, word/endnotes.xml)
    let mut footnote_ids: HashMap<String, String> = HashMap::new();
    let mut endnote_ids: HashMap<String, String> = HashMap::new();
    for (part_path, prefix, id_map) in [
        ("word/footnotes.xml", "fn", &mut footnote_ids),
        ("word/endnotes.xml", "en", &mut endnote_ids),
    ] {
        if let Some(xml) = read_zip_text(&mut zip, part_path, 8 * 1024 * 1024)
            && let Ok(ndoc) = Document::parse(&xml)
        {
            for note in ndoc
                .descendants()
                .filter(|n| n.is_element() && matches!(n.tag_name().name(), "footnote" | "endnote"))
            {
                let ntype = attr_local(note, "type").unwrap_or("");
                if matches!(
                    ntype,
                    "separator" | "continuationSeparator" | "continuationNotice"
                ) {
                    continue;
                }
                let Some(raw_id) = attr_local(note, "id") else {
                    continue;
                };
                if raw_id.starts_with('-') {
                    continue;
                }
                let clean_id = sanitize_id(&format!("{prefix}_{raw_id}"));
                let mut html = String::new();
                for p in note
                    .children()
                    .filter(|c| c.is_element() && c.tag_name().name() == "p")
                {
                    let inner = render_docx_p_inlines(
                        p,
                        &rels,
                        &rid_to_img_href,
                        &HashMap::new(),
                        &HashMap::new(),
                    );
                    if !inner.trim().is_empty() {
                        html.push_str(&format!("<p>{inner}</p>"));
                    }
                }
                if !html.trim().is_empty() {
                    id_map.insert(raw_id.to_owned(), clean_id.clone());
                    book.footnotes.push(NormalizedFootnote {
                        id: clean_id,
                        body_xhtml: html,
                    });
                }
            }
        }
    }

    // 6. Main document body (word/document.xml)
    let doc_xml = read_zip_text(&mut zip, "word/document.xml", MAX_DOC_FILE_BYTES)
        .ok_or_else(|| anyhow::anyhow!("This DOCX file is missing word/document.xml."))?;
    let ddoc = Document::parse(&doc_xml).context("Couldn't parse DOCX word/document.xml.")?;
    let body = ddoc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "body")
        .ok_or_else(|| anyhow::anyhow!("This DOCX file has no document body."))?;

    let mut cur_title = book.title.clone();
    let mut cur_html = String::new();
    let mut open_list: Option<bool> = None; // Some(true) = <ol>, Some(false) = <ul>
    let mut chapter_has_lead = false;

    let close_list = |open_list: &mut Option<bool>, out: &mut String| {
        if let Some(ordered) = open_list.take() {
            out.push_str(if ordered { "</ol>\n" } else { "</ul>\n" });
        }
    };

    for child in body.children().filter(|n| n.is_element()) {
        match child.tag_name().name() {
            "p" => {
                let ppr = child
                    .children()
                    .find(|c| c.is_element() && c.tag_name().name() == "pPr");
                let style_id = ppr
                    .and_then(|p| p.children().find(|c| c.tag_name().name() == "pStyle"))
                    .and_then(|s| attr_local(s, "val"));
                let heading_lvl = style_id.and_then(|sid| {
                    style_headings
                        .get(sid)
                        .copied()
                        .or_else(|| infer_docx_heading_level(sid))
                });
                let is_quote = style_id.is_some_and(|sid| {
                    style_quotes.get(sid).copied().unwrap_or(false)
                        || sid.to_ascii_lowercase().contains("quote")
                });
                let list_num_id = ppr
                    .and_then(|p| p.children().find(|c| c.tag_name().name() == "numPr"))
                    .and_then(|np| np.children().find(|c| c.tag_name().name() == "numId"))
                    .and_then(|n| attr_local(n, "val"));
                let align_css = ppr
                    .and_then(|p| p.children().find(|c| c.tag_name().name() == "jc"))
                    .and_then(|jc| attr_local(jc, "val"))
                    .and_then(|v| match v {
                        "center" => Some(" style=\"text-align: center;\""),
                        "right" | "end" => Some(" style=\"text-align: right;\""),
                        "both" => Some(" style=\"text-align: justify;\""),
                        _ => None,
                    })
                    .unwrap_or("");

                let inner = render_docx_p_inlines(
                    child,
                    &rels,
                    &rid_to_img_href,
                    &footnote_ids,
                    &endnote_ids,
                );
                if inner.trim().is_empty() {
                    continue;
                }

                if let Some(lvl) = heading_lvl {
                    close_list(&mut open_list, &mut cur_html);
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
                    cur_html.push_str(&format!("<h{lvl}{align_css}>{inner}</h{lvl}>\n"));
                    continue;
                }

                if let Some(nid) = list_num_id {
                    let ordered = num_ordered.get(nid).copied().unwrap_or(false);
                    if open_list != Some(ordered) {
                        close_list(&mut open_list, &mut cur_html);
                        cur_html.push_str(if ordered { "<ol>\n" } else { "<ul>\n" });
                        open_list = Some(ordered);
                    }
                    cur_html.push_str(&format!("  <li>{inner}</li>\n"));
                    continue;
                }

                close_list(&mut open_list, &mut cur_html);
                if is_quote {
                    cur_html.push_str(&format!(
                        "<blockquote><p{align_css}>{inner}</p></blockquote>\n"
                    ));
                } else {
                    let plain_text = node_text(child);
                    let plain_trimmed = plain_text.trim();
                    let is_centered_or_right =
                        align_css.contains("center") || align_css.contains("right");
                    let unsuitable_lead = inner.starts_with("<img ")
                        || is_centered_or_right
                        || plain_trimmed.ends_with(':')
                        || plain_trimmed.starts_with("Figure ")
                        || plain_trimmed.starts_with("Fig. ")
                        || plain_trimmed.starts_with("Table ");
                    if !chapter_has_lead && !unsuitable_lead {
                        cur_html.push_str(&format!(
                            "<p class=\"chapter-lead\"{align_css}>{inner}</p>\n"
                        ));
                        chapter_has_lead = true;
                    } else {
                        cur_html.push_str(&format!("<p{align_css}>{inner}</p>\n"));
                    }
                }
            }
            "tbl" => {
                close_list(&mut open_list, &mut cur_html);
                render_docx_table(
                    child,
                    &rels,
                    &rid_to_img_href,
                    &footnote_ids,
                    &endnote_ids,
                    &mut cur_html,
                );
            }
            _ => {}
        }
    }

    close_list(&mut open_list, &mut cur_html);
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
