use super::{DictionaryData, DictionaryEntry, compile::compile_dictionary_to_kfx};
use anyhow::Result;
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use kt_core::{
    dom_util::{dom_attr, dom_tag, dom_text},
    progress::ProgressThrottler,
    text::collapse_whitespace,
    zip_util::{read_zip_entry, resolve_zip_relative},
};
use kt_kfx::kfx::ValidationSummary;
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use std::{
    collections::HashMap,
    fs::File,
    io::{Cursor, Read},
    path::Path,
};

/// Extract dictionary entries from Kindle `<idx:entry>` / `<idx:orth>` / `<idx:iform>` markup
/// OR EPUB 3 `<dl><dt>...</dt><dd>...</dd></dl>` glossaries.
pub fn extract_dictionary_entries_from_html(html: &str) -> Vec<DictionaryEntry> {
    let mut entries = Vec::new();
    let Ok(dom) = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(html.as_bytes()))
    else {
        return entries;
    };

    fn walk_idx(node: &Handle, out: &mut Vec<DictionaryEntry>) {
        if let Some(tag) = dom_tag(node)
            && (tag == "idx:entry" || tag == "entry")
        {
            let mut headword = String::new();
            let mut inflections = Vec::new();
            let mut def_parts = Vec::new();
            fn scan_entry(
                n: &Handle,
                headword: &mut String,
                inflections: &mut Vec<String>,
                def_parts: &mut Vec<String>,
            ) {
                match &n.data {
                    NodeData::Text { contents } => {
                        let t = collapse_whitespace(&contents.borrow());
                        if !t.is_empty() {
                            def_parts.push(t);
                        }
                    }
                    NodeData::Element { name, .. } => {
                        let t = name.local.as_ref().to_ascii_lowercase();
                        if t == "idx:orth" || t == "orth" {
                            if let Some(v) = dom_attr(n, "value").map(|s| collapse_whitespace(&s))
                                && !v.is_empty()
                            {
                                *headword = v;
                            } else {
                                let mut buf = String::new();
                                for ch in n.children.borrow().iter() {
                                    if matches!(
                                        dom_tag(ch).as_deref(),
                                        Some("idx:infl" | "infl" | "idx:iform" | "iform")
                                    ) {
                                        scan_entry(ch, headword, inflections, def_parts);
                                    } else {
                                        dom_text(ch, &mut buf);
                                    }
                                }
                                let clean = collapse_whitespace(&buf);
                                if !clean.is_empty() && headword.is_empty() {
                                    *headword = clean;
                                }
                                return;
                            }
                            for ch in n.children.borrow().iter() {
                                scan_entry(ch, headword, inflections, def_parts);
                            }
                        } else if t == "idx:iform" || t == "iform" {
                            if let Some(v) = dom_attr(n, "value").map(|s| collapse_whitespace(&s))
                                && !v.is_empty()
                            {
                                inflections.push(v);
                            }
                            for ch in n.children.borrow().iter() {
                                scan_entry(ch, headword, inflections, def_parts);
                            }
                        } else {
                            for ch in n.children.borrow().iter() {
                                scan_entry(ch, headword, inflections, def_parts);
                            }
                        }
                    }
                    _ => {}
                }
            }
            scan_entry(node, &mut headword, &mut inflections, &mut def_parts);
            let def = collapse_whitespace(&def_parts.join(" "));
            let def = def
                .strip_prefix(&headword)
                .map(str::trim)
                .unwrap_or(&def)
                .to_owned();
            if !headword.is_empty() && !def.is_empty() {
                let sort_key = headword.to_ascii_lowercase();
                out.push(DictionaryEntry {
                    headword,
                    sort_key,
                    inflections,
                    part_of_speech: None,
                    definition: def,
                    examples: Vec::new(),
                });
            }
            return;
        }
        for ch in node.children.borrow().iter() {
            walk_idx(ch, out);
        }
    }
    walk_idx(&dom.document, &mut entries);

    // Fallback: parse <dl><dt>term</dt><dd>definition</dd></dl> glossaries
    if entries.is_empty() {
        fn walk_dl(node: &Handle, out: &mut Vec<DictionaryEntry>) {
            if dom_tag(node).as_deref() == Some("dl") {
                let mut current_term = String::new();
                for ch in node.children.borrow().iter() {
                    match dom_tag(ch).as_deref() {
                        Some("dt") => {
                            let mut buf = String::new();
                            dom_text(ch, &mut buf);
                            current_term = collapse_whitespace(&buf);
                        }
                        Some("dd") if !current_term.is_empty() => {
                            let mut buf = String::new();
                            dom_text(ch, &mut buf);
                            let def = collapse_whitespace(&buf);
                            if !def.is_empty() {
                                out.push(DictionaryEntry {
                                    sort_key: current_term.to_ascii_lowercase(),
                                    headword: current_term.clone(),
                                    inflections: Vec::new(),
                                    part_of_speech: None,
                                    definition: def,
                                    examples: Vec::new(),
                                });
                            }
                        }
                        _ => {}
                    }
                }
                return;
            }
            for ch in node.children.borrow().iter() {
                walk_dl(ch, out);
            }
        }
        walk_dl(&dom.document, &mut entries);
    }

    entries
}

#[allow(clippy::too_many_arguments)]
pub fn compile_dictionary_epub_to_kfx<F>(
    epub_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    mut progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    progress("Opening dictionary EPUB archive…", 0.02);
    let file = File::open(epub_path)?;
    let mut archive = zip::ZipArchive::new(file)?;
    let mut container_xml = String::new();
    archive
        .by_name("META-INF/container.xml")?
        .read_to_string(&mut container_xml)?;
    let cdoc = roxmltree::Document::parse(&container_xml)?;
    let opf_path = cdoc
        .descendants()
        .find(|n| n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))
        .ok_or_else(|| anyhow::anyhow!("Missing OPF path"))?
        .to_owned();
    let mut opf_xml = String::new();
    archive.by_name(&opf_path)?.read_to_string(&mut opf_xml)?;
    let opf_doc = roxmltree::Document::parse(&opf_xml)?;

    let src_lang = opf_doc
        .descendants()
        .find(|n| {
            n.tag_name()
                .name()
                .eq_ignore_ascii_case("DictionaryInLanguage")
        })
        .or_else(|| {
            opf_doc
                .descendants()
                .find(|n| n.tag_name().name() == "language")
        })
        .and_then(|n| n.text())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("en")
        .to_owned();
    let dst_lang = opf_doc
        .descendants()
        .find(|n| {
            n.tag_name()
                .name()
                .eq_ignore_ascii_case("DictionaryOutLanguage")
        })
        .and_then(|n| n.text())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&src_lang)
        .to_owned();

    let mut manifest = HashMap::new();
    if let Some(m) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "manifest")
    {
        for item in m
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "item")
        {
            if let (Some(id), Some(href)) = (item.attribute("id"), item.attribute("href")) {
                manifest.insert(id.to_owned(), resolve_zip_relative(&opf_path, href));
            }
        }
    }
    let mut spine_paths = Vec::new();
    if let Some(spine) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "spine")
    {
        for ir in spine
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "itemref")
        {
            if let Some(idref) = ir.attribute("idref")
                && let Some(path) = manifest.get(idref)
            {
                spine_paths.push(path.as_str());
            }
        }
    }
    let total_files = spine_paths.len().max(1);
    let mut file_throttler = ProgressThrottler::default_cadence();
    let mut entries = Vec::new();
    for (idx, path) in spine_paths.iter().enumerate() {
        if let Some(bytes) = read_zip_entry(&mut archive, path)
            && let Ok(html) = String::from_utf8(bytes)
        {
            entries.extend(extract_dictionary_entries_from_html(&html));
        }
        let done = idx + 1;
        if file_throttler.should_emit(done, total_files) {
            let count = entries.len();
            progress(
                &format!("Reading dictionary file {done} of {total_files} ({count} entries)"),
                0.04 + 0.16 * (done as f32 / total_files as f32),
            );
        }
    }

    let dict = DictionaryData {
        source_language: src_lang,
        target_language: dst_lang,
        entries,
    };
    compile_dictionary_to_kfx(&dict, output, title, author, identity, asin, |m, f| {
        progress(m, 0.20 + 0.80 * f.clamp(0.0, 1.0))
    })
}
