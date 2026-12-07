use crate::engine::{
    books::{percent_decode, resolve_zip_relative},
    epub_rich::parse_opf_rich_metadata,
    images::{
        DecodeBudget, MAX_INFLIGHT_DECODE_BYTES, MediaSpool, PreparedPage, encode_opaque_jpeg_rgb,
        into_flatten_to_rgb, is_baseline_jpeg,
    },
    kfx::ValidationSummary,
    kfx_comic::{
        ComicExtraMetadata, ComicKfxOptions, ComicPageAnnotations, ComicTextPopup, SpreadSide,
    },
    panels::{DetectedPanel, PanelRect},
};
use anyhow::{Context, Result, bail};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use image::{ColorType as ImgColorType, ImageDecoder as _, ImageFormat, ImageReader};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use rustc_hash::FxHashMap;
use std::{
    fs::File,
    io::{Cursor, Read},
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering as AtomicOrdering},
    },
};

#[allow(dead_code)]
pub fn is_fixed_layout_epub_opf(opf_doc: &roxmltree::Document<'_>) -> bool {
    parse_opf_rich_metadata(opf_doc).is_fixed_layout
}

fn read_zip_entry(archive: &mut zip::ZipArchive<File>, path: &str) -> Option<Vec<u8>> {
    if let Ok(mut f) = archive.by_name(path) {
        let mut buf = Vec::with_capacity(f.size().min(64 * 1024 * 1024) as usize);
        if f.read_to_end(&mut buf).is_ok() {
            return Some(buf);
        }
    }
    if path.contains('%') {
        let decoded = percent_decode(path);
        if decoded != path
            && let Ok(mut f) = archive.by_name(&decoded)
        {
            let mut buf = Vec::with_capacity(f.size().min(64 * 1024 * 1024) as usize);
            if f.read_to_end(&mut buf).is_ok() {
                return Some(buf);
            }
        }
    }
    None
}

fn dom_attr(node: &Handle, attr_name: &str) -> Option<String> {
    if let NodeData::Element { attrs, .. } = &node.data {
        for a in attrs.borrow().iter() {
            if a.name.local.as_ref().eq_ignore_ascii_case(attr_name) {
                return Some(a.value.to_string());
            }
        }
    }
    None
}

fn dom_text_collapsed(root: &Handle) -> String {
    let mut out = String::new();
    let mut prev_ws = true;
    let mut stack = vec![root.clone()];
    while let Some(node) = stack.pop() {
        match &node.data {
            NodeData::Text { contents } => {
                for ch in contents.borrow().chars() {
                    if ch.is_whitespace() {
                        if !prev_ws {
                            out.push(' ');
                            prev_ws = true;
                        }
                    } else {
                        out.push(ch);
                        prev_ws = false;
                    }
                }
            }
            NodeData::Element { .. } | NodeData::Document => {
                for ch in node.children.borrow().iter().rev() {
                    stack.push(ch.clone());
                }
            }
            _ => {}
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn parse_css_rect(style: &str, page_w: u32, page_h: u32) -> Option<PanelRect> {
    let mut left: Option<f64> = None;
    let mut top: Option<f64> = None;
    let mut width: Option<f64> = None;
    let mut height: Option<f64> = None;

    let parse_dim = |val: &str, axis: u32| -> Option<f64> {
        let s = val.trim();
        if let Some(p) = s.strip_suffix('%') {
            p.trim()
                .parse::<f64>()
                .ok()
                .map(|v| (v / 100.0) * axis as f64)
        } else {
            let num_str = if s.len() >= 2 && s.as_bytes()[s.len() - 2..].eq_ignore_ascii_case(b"px")
            {
                &s[..s.len() - 2]
            } else {
                s
            };
            num_str.trim().parse::<f64>().ok()
        }
    };

    for decl in style.split(';') {
        let Some((k, v)) = decl.split_once(':') else {
            continue;
        };
        let key = k.trim();
        if key.eq_ignore_ascii_case("left") {
            left = parse_dim(v, page_w);
        } else if key.eq_ignore_ascii_case("top") {
            top = parse_dim(v, page_h);
        } else if key.eq_ignore_ascii_case("width") {
            width = parse_dim(v, page_w);
        } else if key.eq_ignore_ascii_case("height") {
            height = parse_dim(v, page_h);
        }
    }

    let w = width?.round().max(1.0) as u32;
    let h = height?.round().max(1.0) as u32;
    let x = left.unwrap_or(0.0).round().max(0.0) as u32;
    let y = top.unwrap_or(0.0).round().max(0.0) as u32;
    Some(PanelRect {
        x: x.min(page_w.saturating_sub(1)),
        y: y.min(page_h.saturating_sub(1)),
        width: w.min(page_w.saturating_sub(x).max(1)),
        height: h.min(page_h.saturating_sub(y).max(1)),
    })
}

struct ScannedFixedPageDom {
    primary_image_href: Option<String>,
    by_id: FxHashMap<String, Handle>,
    magnify_nodes: Vec<(String, Option<String>)>, // (raw_json, inline_style)
    body_node: Option<Handle>,
}

/// Single-pass DOM scan extracting the primary page image, lazy `id -> Handle` index,
/// `data-app-amzn-magnify` elements, and `<body>` handle without quadratic subtree text extraction.
fn scan_fixed_page_dom(doc: &Handle) -> ScannedFixedPageDom {
    let mut out = ScannedFixedPageDom {
        primary_image_href: None,
        by_id: FxHashMap::default(),
        magnify_nodes: Vec::new(),
        body_node: None,
    };

    let mut stack = vec![doc.clone()];
    while let Some(node) = stack.pop() {
        if let NodeData::Element { name, attrs, .. } = &node.data {
            let tag = name.local.as_ref();
            if out.body_node.is_none() && tag.eq_ignore_ascii_case("body") {
                out.body_node = Some(node.clone());
            }
            let want_img = out.primary_image_href.is_none() && tag.eq_ignore_ascii_case("img");
            let want_svg_image =
                out.primary_image_href.is_none() && !want_img && tag.eq_ignore_ascii_case("image");

            let attrs_ref = attrs.borrow();
            let mut id_val: Option<&str> = None;
            let mut magnify_val: Option<&str> = None;
            let mut style_val: Option<&str> = None;
            let mut img_src: Option<&str> = None;
            let mut svg_href: Option<&str> = None;
            let mut svg_xlink_href: Option<&str> = None;

            for a in attrs_ref.iter() {
                let local = a.name.local.as_ref();
                let val: &str = &a.value;
                if id_val.is_none() && local.eq_ignore_ascii_case("id") {
                    id_val = Some(val);
                } else if magnify_val.is_none()
                    && local.eq_ignore_ascii_case("data-app-amzn-magnify")
                {
                    magnify_val = Some(val);
                } else if style_val.is_none() && local.eq_ignore_ascii_case("style") {
                    style_val = Some(val);
                } else if want_img && img_src.is_none() && local.eq_ignore_ascii_case("src") {
                    img_src = Some(val);
                } else if want_svg_image {
                    if svg_href.is_none() && local.eq_ignore_ascii_case("href") {
                        svg_href = Some(val);
                    } else if svg_xlink_href.is_none() && local.eq_ignore_ascii_case("xlink:href") {
                        svg_xlink_href = Some(val);
                    }
                }
            }

            if let Some(id) = id_val.filter(|s| !s.is_empty()) {
                out.by_id.insert(id.to_owned(), node.clone());
            }
            if let Some(raw_json) = magnify_val {
                out.magnify_nodes
                    .push((raw_json.to_owned(), style_val.map(str::to_owned)));
            }
            if want_img {
                if let Some(src) = img_src.filter(|s| !s.trim().is_empty()) {
                    out.primary_image_href = Some(src.to_owned());
                }
            } else if want_svg_image
                && let Some(href) = svg_href
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| svg_xlink_href.filter(|s| !s.trim().is_empty()))
            {
                out.primary_image_href = Some(href.to_owned());
            }
        }

        for ch in node.children.borrow().iter().rev() {
            stack.push(ch.clone());
        }
    }

    out
}

/// Lazily resolve Region Magnification (`app-amzn-magnify`) panels, text popups, and optional
/// magazine reflowable body text from a pre-scanned fixed-layout DOM, computing `parse_css_rect`
/// and `dom_text` only for IDs actually referenced by magnify annotations.
fn resolve_fixed_page_overlays(
    scanned: &ScannedFixedPageDom,
    page_w: u32,
    page_h: u32,
    collect_reflow_text: bool,
) -> (Vec<DetectedPanel>, Vec<ComicTextPopup>, Option<String>) {
    let mut panels: Vec<DetectedPanel> = Vec::new();
    let mut popups: Vec<ComicTextPopup> = Vec::new();

    if !scanned.magnify_nodes.is_empty() {
        let mut rect_cache: FxHashMap<&str, Option<PanelRect>> = FxHashMap::default();
        let mut text_cache: FxHashMap<&str, String> = FxHashMap::default();

        for (raw_json, node_style) in &scanned.magnify_nodes {
            let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json) else {
                continue;
            };
            let ordinal = val
                .get("ordinal")
                .and_then(serde_json::Value::as_u64)
                .map(|v| v as u32)
                .unwrap_or_else(|| (panels.len() + popups.len() + 1) as u32);
            let target_id = val
                .get("targetId")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let source_rect = node_style
                .as_deref()
                .and_then(|st| parse_css_rect(st, page_w, page_h))
                .or_else(|| {
                    let sid = val.get("sourceId").and_then(serde_json::Value::as_str)?;
                    if let Some(&cached) = rect_cache.get(sid) {
                        return cached;
                    }
                    let (key, handle) = scanned.by_id.get_key_value(sid)?;
                    let computed = dom_attr(handle, "style")
                        .and_then(|st| parse_css_rect(&st, page_w, page_h));
                    rect_cache.insert(key.as_str(), computed);
                    computed
                });

            let target_rect = if let Some(&cached) = rect_cache.get(target_id) {
                cached
            } else if let Some((key, handle)) = scanned.by_id.get_key_value(target_id) {
                let computed =
                    dom_attr(handle, "style").and_then(|st| parse_css_rect(&st, page_w, page_h));
                rect_cache.insert(key.as_str(), computed);
                computed
            } else {
                None
            }
            .or(source_rect);

            let Some(rect) = target_rect else {
                continue;
            };

            let target_text = if let Some(cached) = text_cache.get(target_id) {
                cached.clone()
            } else if let Some((key, handle)) = scanned.by_id.get_key_value(target_id) {
                let clean = dom_text_collapsed(handle);
                text_cache.insert(key.as_str(), clean.clone());
                clean
            } else {
                String::new()
            };

            if !target_text.is_empty() {
                popups.push(ComicTextPopup {
                    ordinal,
                    source_rect: source_rect.unwrap_or(rect),
                    popup_rect: rect,
                    text: target_text,
                    font_size_pt: 14,
                    bg_argb: 0xFFFF_FFFF,
                    fg_argb: 0xFF11_1111,
                });
            } else {
                panels.push(DetectedPanel { ordinal, rect });
            }
        }

        panels.sort_by_key(|p| p.ordinal);
        popups.sort_by_key(|p| p.ordinal);
    }

    // Collect readable body text only for opt-in Kindle Magazine (`MAGZ`) dual reading orders;
    // regular `PDOC`/`EBOK` fixed-layout EPUBs must emit a single `$351` illustrated reading order.
    let reflow_text = if collect_reflow_text {
        scanned
            .body_node
            .as_ref()
            .map(dom_text_collapsed)
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    (panels, popups, reflow_text)
}

/// Compile a Fixed-Layout (pre-paginated) EPUB directly through our rich fixed-layout KFX pipeline
/// preserving facing spreads, Region Magnification Guided View panels, text popups, and
/// spec-compliant `$237 page_list` numbering (with opt-in magazine dual reading orders when
/// `base_options.is_magazine` is `true`).
#[allow(clippy::too_many_arguments)]
pub fn compile_fixed_layout_epub_to_kfx<F>(
    epub_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    base_options: &ComicKfxOptions,
    mut progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    progress("Opening fixed-layout EPUB archive", 0.02);
    let file = File::open(epub_path)
        .with_context(|| format!("Couldn't open EPUB {}", epub_path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("Couldn't open EPUB archive.")?;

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
    let opf_doc = roxmltree::Document::parse(&opf_xml).context("Invalid EPUB OPF")?;
    let rich_meta = parse_opf_rich_metadata(&opf_doc);

    let language = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "language")
        .and_then(|n| n.text())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("en")
        .to_owned();

    let mut manifest_by_id: FxHashMap<String, String> = FxHashMap::default();
    let mut nav_zip_path: Option<String> = None;
    let mut ncx_zip_path: Option<String> = None;
    if let Some(manifest) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "manifest")
    {
        for item in manifest
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "item")
        {
            if let (Some(id), Some(href)) = (item.attribute("id"), item.attribute("href")) {
                let resolved = resolve_zip_relative(&opf_path, href);
                if nav_zip_path.is_none()
                    && item
                        .attribute("properties")
                        .is_some_and(|p| p.split_whitespace().any(|tok| tok == "nav"))
                {
                    nav_zip_path = Some(resolved.clone());
                }
                if ncx_zip_path.is_none()
                    && item.attribute("media-type") == Some("application/x-dtbncx+xml")
                {
                    ncx_zip_path = Some(resolved.clone());
                }
                manifest_by_id.insert(id.to_owned(), resolved);
            }
        }
    }

    // Parse EPUB3 `nav.xhtml` (or fallback EPUB2 `toc.ncx`) to attach chapter titles to spine pages
    // so Kindle builds a working `$389` Table of Contents instead of logging "Could not get table of contents".
    let mut toc_by_doc_path: FxHashMap<String, String> = FxHashMap::default();
    if let Some(ref nav_path) = nav_zip_path
        && let Some(nav_bytes) = read_zip_entry(&mut archive, nav_path)
        && let Ok(nav_dom) = parse_document(RcDom::default(), ParseOpts::default())
            .from_utf8()
            .read_from(&mut Cursor::new(nav_bytes.as_slice()))
    {
        let mut stack = vec![(nav_dom.document.clone(), false)];
        while let Some((node, in_toc)) = stack.pop() {
            let mut next_in_toc = in_toc;
            if let NodeData::Element { name, attrs, .. } = &node.data {
                let tag = name.local.as_ref();
                if tag.eq_ignore_ascii_case("nav") {
                    let is_toc_nav = attrs.borrow().iter().any(|a| {
                        let local = a.name.local.as_ref();
                        (local.eq_ignore_ascii_case("epub:type")
                            || local.eq_ignore_ascii_case("type")
                            || local
                                .rsplit_once(':')
                                .is_some_and(|(_, tail)| tail.eq_ignore_ascii_case("type")))
                            && a.value
                                .split_whitespace()
                                .any(|tok| tok.eq_ignore_ascii_case("toc"))
                    });
                    if is_toc_nav {
                        next_in_toc = true;
                    }
                } else if in_toc
                    && tag.eq_ignore_ascii_case("a")
                    && let Some(href) = dom_attr(&node, "href")
                {
                    let target = resolve_zip_relative(nav_path, &href);
                    let label = dom_text_collapsed(&node);
                    if !label.is_empty() {
                        toc_by_doc_path.entry(target).or_insert(label);
                    }
                }
            }
            for ch in node.children.borrow().iter().rev() {
                stack.push((ch.clone(), next_in_toc));
            }
        }
    }
    if toc_by_doc_path.is_empty()
        && let Some(ref ncx_path) = ncx_zip_path
        && let Some(ncx_bytes) = read_zip_entry(&mut archive, ncx_path)
        && let Ok(ncx_str) = std::str::from_utf8(&ncx_bytes)
        && let Ok(ncx_doc) = roxmltree::Document::parse(ncx_str)
    {
        for np in ncx_doc
            .descendants()
            .filter(|n| n.is_element() && n.tag_name().name() == "navPoint")
        {
            let label = np
                .children()
                .find(|c| c.is_element() && c.tag_name().name() == "navLabel")
                .and_then(|nl| {
                    nl.descendants()
                        .find(|t| t.is_element() && t.tag_name().name() == "text")
                })
                .and_then(|t| t.text())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let src = np
                .children()
                .find(|c| c.is_element() && c.tag_name().name() == "content")
                .and_then(|c| c.attribute("src"));
            if let (Some(lbl), Some(href)) = (label, src) {
                let target = resolve_zip_relative(ncx_path, href);
                toc_by_doc_path
                    .entry(target)
                    .or_insert_with(|| lbl.to_owned());
            }
        }
    }

    let mut direction = "ltr";
    let mut spine_entries: Vec<(String, Option<SpreadSide>)> = Vec::new();
    if let Some(spine) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "spine")
    {
        if spine.attribute("page-progression-direction") == Some("rtl") {
            direction = "rtl";
        }
        for itemref in spine
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "itemref")
        {
            if let Some(idref) = itemref.attribute("idref")
                && let Some(path) = manifest_by_id.get(idref)
            {
                let props = itemref.attribute("properties").unwrap_or("");
                let side = if props.contains("page-spread-left") {
                    Some(SpreadSide::Left)
                } else if props.contains("page-spread-right") {
                    Some(SpreadSide::Right)
                } else if props.contains("page-spread-center") {
                    Some(SpreadSide::Center)
                } else {
                    None
                };
                spine_entries.push((path.clone(), side));
            }
        }
    }
    if spine_entries.is_empty() {
        bail!("Fixed-layout EPUB has no spine pages.");
    }

    let spool = Mutex::new(MediaSpool::new(output.with_extension("fxl.spool")));
    let total = spine_entries.len();
    progress(
        &format!("Reading fixed-layout manifest & spine ({total} pages)"),
        0.04,
    );
    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .clamp(1, 16)
        .min(total);
    let budget = DecodeBudget::new(MAX_INFLIGHT_DECODE_BYTES);

    let collect_reflow_text = base_options.is_magazine;
    let process_spine_entry = |worker_zip: &mut zip::ZipArchive<File>,
                               doc_path: &str,
                               spread_side: Option<SpreadSide>|
     -> Option<(PreparedPage, ComicPageAnnotations)> {
        let html_bytes = read_zip_entry(worker_zip, doc_path)?;
        let dom = parse_document(RcDom::default(), ParseOpts::default())
            .from_utf8()
            .read_from(&mut Cursor::new(html_bytes.as_slice()))
            .ok()?;

        let scanned = scan_fixed_page_dom(&dom.document);
        let img_href = scanned.primary_image_href.as_deref()?;
        let img_zip_path = resolve_zip_relative(doc_path, img_href);
        let raw_img = read_zip_entry(worker_zip, &img_zip_path)?;
        let reader = ImageReader::new(Cursor::new(&raw_img))
            .with_guessed_format()
            .ok()?;
        let src_fmt = reader.format();
        let mut decoder = reader.into_decoder().ok()?;
        let (orig_w, orig_h) = decoder.dimensions();
        let orig_color = decoder.color_type();
        let orientation = decoder
            .orientation()
            .unwrap_or(image::metadata::Orientation::NoTransforms);
        let src_bytes = raw_img.len() as u64;
        // Zero-decode fast path for baseline opaque RGB/L8 JPEGs with no orientation transform!
        let can_passthrough = src_fmt == Some(ImageFormat::Jpeg)
            && matches!(orig_color, ImgColorType::Rgb8 | ImgColorType::L8)
            && orientation == image::metadata::Orientation::NoTransforms
            && is_baseline_jpeg(&raw_img);
        // `is_baseline_jpeg` already rejects DRI/RST markers, and `encode_opaque_jpeg_rgb`
        // never emits restart markers.
        let (w, h, encoded) = if can_passthrough {
            drop(decoder);
            (orig_w, orig_h, raw_img)
        } else {
            let est = (orig_w as usize)
                .saturating_mul(orig_h as usize)
                .saturating_mul(6);
            let _permit = budget.acquire(est);
            let mut decoded = image::DynamicImage::from_decoder(decoder).ok()?;
            if orientation != image::metadata::Orientation::NoTransforms {
                decoded.apply_orientation(orientation);
            }
            let (w, h) = (decoded.width(), decoded.height());
            let rgb = into_flatten_to_rgb(decoded);
            let encoded = encode_opaque_jpeg_rgb(&rgb, 90).ok()?;
            (w, h, encoded)
        };
        let out_bytes = encoded.len() as u64;
        let blob = spool.lock().ok()?.store(encoded).ok()?;

        let (panels, popups, reflow_text) =
            resolve_fixed_page_overlays(&scanned, w, h, collect_reflow_text);
        Some((
            PreparedPage {
                blob,
                width: w,
                height: h,
                source_bytes: src_bytes,
                bytes: out_bytes,
                color: orig_color != ImgColorType::L8,
                format: "jpg".into(),
                psnr: 48.0,
                chapter: toc_by_doc_path.get(doc_path).cloned(),
                source_page_index: 0,
                was_split: false,
                was_webtoon_sliced: false,
                has_rst_marker: false,
            },
            ComicPageAnnotations {
                panels,
                backdrop_argb: None,
                backdrop_opacity_pct: None,
                popups,
                spread_side,
                reflow_text,
            },
        ))
    };

    let mut pages: Vec<PreparedPage> = Vec::with_capacity(total);
    let mut annotations: Vec<ComicPageAnnotations> = Vec::with_capacity(total);

    if workers <= 1 {
        let mut page_throttler = crate::engine::progress::ProgressThrottler::default_cadence();
        for (idx, (doc_path, spread_side)) in spine_entries.iter().enumerate() {
            let done = idx + 1;
            if page_throttler.should_emit(done, total) {
                progress(
                    &format!("Reading fixed-layout page {done} of {total}"),
                    0.05 + 0.45 * (done as f32 / total as f32),
                );
            }
            if let Some((mut page, ann)) = process_spine_entry(&mut archive, doc_path, *spread_side)
            {
                page.source_page_index = idx;
                pages.push(page);
                annotations.push(ann);
            }
        }
        drop(archive);
    } else {
        let next_idx = AtomicUsize::new(0);
        let parallel_progress = crate::engine::progress::ParallelProgress::new(total, workers);
        let slots: Vec<Mutex<Option<(PreparedPage, ComicPageAnnotations)>>> =
            (0..total).map(|_| Mutex::new(None)).collect();

        // Reuse the already-open initial `archive` for worker 0; workers 1..N open in parallel.
        let mut seed_archive = Some(archive);

        let mut worker_panicked = false;
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for _ in 0..workers {
                let initial_zip = seed_archive.take();
                let next_ref = &next_idx;
                let prog_ref = &parallel_progress;
                let slots_ref = &slots;
                let entries_ref = &spine_entries;
                let process_ref = &process_spine_entry;
                handles.push(scope.spawn(move || {
                    let _worker_guard = prog_ref.worker_guard();
                    let mut worker_zip = match initial_zip {
                        Some(z) => z,
                        None => match File::open(epub_path)
                            .ok()
                            .and_then(|f| zip::ZipArchive::new(f).ok())
                        {
                            Some(z) => z,
                            None => return,
                        },
                    };
                    loop {
                        let idx = next_ref.fetch_add(1, AtomicOrdering::Relaxed);
                        if idx >= total {
                            break;
                        }
                        let (ref doc_path, spread_side) = entries_ref[idx];
                        if let Some((mut page, ann)) =
                            process_ref(&mut worker_zip, doc_path, spread_side)
                        {
                            page.source_page_index = idx;
                            if let Ok(mut slot) = slots_ref[idx].lock() {
                                *slot = Some((page, ann));
                            }
                        }
                        prog_ref.inc();
                    }
                }));
            }

            parallel_progress.wait_and_report(
                None,
                crate::engine::progress::DEFAULT_PROGRESS_INTERVAL,
                |done, tot| {
                    progress(
                        &format!("Reading fixed-layout page {done} of {tot}"),
                        0.05 + 0.45 * (done as f32 / tot as f32),
                    );
                },
            );
            for h in handles {
                if h.join().is_err() {
                    worker_panicked = true;
                }
            }
        });

        if worker_panicked {
            bail!("A background fixed-layout EPUB worker panicked unexpectedly.");
        }

        for slot in slots {
            if let Some((page, ann)) = slot.into_inner().ok().flatten() {
                pages.push(page);
                annotations.push(ann);
            }
        }
    }

    if pages.is_empty() {
        bail!("Fixed-layout EPUB contained no page images.");
    }
    if let Ok(mut guard) = spool.lock() {
        guard.flush()?;
    }

    let mut opf_subjects = Vec::new();
    let mut opf_sort_title = None;
    if let Some(meta_node) = opf_doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "metadata")
    {
        for child in meta_node.children().filter(|c| c.is_element()) {
            match child.tag_name().name() {
                "subject" => {
                    if let Some(s) = child.text().map(str::trim).filter(|s| !s.is_empty())
                        && !opf_subjects
                            .iter()
                            .any(|e: &String| e.eq_ignore_ascii_case(s))
                    {
                        opf_subjects.push(s.to_owned());
                    }
                }
                "meta"
                    if opf_sort_title.is_none()
                        && child.attribute("name").is_some_and(|n| {
                            n.trim().eq_ignore_ascii_case("calibre:title_sort")
                        }) =>
                {
                    opf_sort_title = child
                        .attribute("content")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                }
                _ => {}
            }
        }
    }

    let mut opts = base_options.clone();
    opts.facing_pages = rich_meta.rendition_spread.as_deref() != Some("none") && opts.facing_pages;
    if opts.panel_mode == crate::settings::ComicPanelMode::VirtualPanels
        && annotations
            .iter()
            .any(|a| !a.panels.is_empty() || !a.popups.is_empty())
    {
        opts.panel_mode = crate::settings::ComicPanelMode::GuidedView;
    }
    opts.page_annotations = annotations;
    let base_meta = &base_options.extra_metadata;
    let pick_opt = |ov: &Option<String>, fallback: Option<String>| {
        ov.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or(fallback)
    };
    let merged_tags = if !base_meta.tags.is_empty() {
        base_meta.tags.clone()
    } else {
        opf_subjects
    };
    opts.extra_metadata = ComicExtraMetadata {
        language: pick_opt(&base_meta.language, Some(language)),
        publisher: pick_opt(&base_meta.publisher, rich_meta.publisher),
        description: pick_opt(&base_meta.description, rich_meta.description),
        issue_date: pick_opt(&base_meta.issue_date, rich_meta.issue_date),
        illustrator: pick_opt(&base_meta.illustrator, rich_meta.illustrator),
        title_pronunciation: pick_opt(
            &base_meta.title_pronunciation,
            rich_meta.title_pronunciation,
        ),
        author_pronunciation: pick_opt(
            &base_meta.author_pronunciation,
            rich_meta.author_pronunciation,
        ),
        series_name: pick_opt(&base_meta.series_name, rich_meta.series_name),
        series_position: pick_opt(&base_meta.series_position, rich_meta.series_position),
        sort_title: pick_opt(&base_meta.sort_title, opf_sort_title),
        author_sort: pick_opt(&base_meta.author_sort, None),
        tags: merged_tags,
    };

    let summary = crate::engine::kfx_comic::write_comic_kfx_with_options_cancellable(
        &mut pages,
        output,
        title,
        author,
        direction,
        identity,
        asin,
        &opts,
        None,
        Some(&spool),
        None,
        |msg, frac| progress(msg, 0.50 + 0.50 * frac.clamp(0.0, 1.0)),
    )?;
    drop(pages);
    drop(spool);
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::kfx::KfxContainer;
    use image::{Rgb, RgbImage};
    use std::io::Write;
    use uuid::Uuid;

    #[test]
    fn compiles_fixed_layout_epub_with_region_mag_popups_spreads_and_dual_reading() {
        let dir = std::env::temp_dir().join(format!("kindle-fxl-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let epub_path = dir.join("fxl.epub");
        let out_kfx = dir.join("fxl.kfx");

        let img = RgbImage::from_pixel(600, 900, Rgb([230, 220, 200]));
        let jpg = encode_opaque_jpeg_rgb(&img, 85).unwrap();

        {
            let f = File::create(&epub_path).unwrap();
            let mut zip = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("META-INF/container.xml", opts).unwrap();
            zip.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
            zip.start_file("OEBPS/content.opf", opts).unwrap();
            zip.write_all(br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0"><metadata><dc:title>Picture Book</dc:title><dc:language>en</dc:language><meta property="rendition:layout">pre-paginated</meta></metadata><manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="p1" href="p1.xhtml" media-type="application/xhtml+xml"/><item id="p2" href="p2.xhtml" media-type="application/xhtml+xml"/><item id="i1" href="p1.jpg" media-type="image/jpeg"/></manifest><spine page-progression-direction="ltr"><itemref idref="p1"/><itemref idref="p2" properties="page-spread-left"/></spine></package>"#).unwrap();
            zip.start_file("OEBPS/nav.xhtml", opts).unwrap();
            zip.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="p1.xhtml">Plate 1: Cover</a></li><li><a href="p2.xhtml">Plate 2: Spread</a></li></ol></nav></body></html>"#).unwrap();
            zip.start_file("OEBPS/p1.xhtml", opts).unwrap();
            zip.write_all(br#"<html><body><img src="p1.jpg"/><p>Cover text</p></body></html>"#)
                .unwrap();
            zip.start_file("OEBPS/p2.xhtml", opts).unwrap();
            zip.write_all(br#"<html><body><img src="p1.jpg"/><a class="app-amzn-magnify" style="left:5%;top:5%;width:40%;height:30%;" data-app-amzn-magnify='{"targetId":"pan1","ordinal":1}'></a><div id="pan1" style="left:5%;top:5%;width:40%;height:30%;"></div><a class="app-amzn-magnify" style="left:50%;top:10%;width:40%;height:30%;" data-app-amzn-magnify='{"targetId":"pop1","ordinal":2}'></a><div id="pop1" style="left:50%;top:10%;width:40%;height:30%;">Magnified popup narration!</div></body></html>"#).unwrap();
            zip.start_file("OEBPS/p1.jpg", opts).unwrap();
            zip.write_all(&jpg).unwrap();
            zip.finish().unwrap();
        }

        let id = Uuid::new_v4().to_string();
        let summary = compile_fixed_layout_epub_to_kfx(
            &epub_path,
            &out_kfx,
            "Picture Book",
            "Illustrator",
            &id,
            None,
            &ComicKfxOptions::default(),
            |_, _| {},
        )
        .unwrap();
        assert_eq!(summary.pages, 2);

        let kfx = KfxContainer::deserialize(&std::fs::read(&out_kfx).unwrap()).unwrap();
        let feats: Vec<String> = kfx
            .root_ion(585)
            .unwrap()
            .field(590)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .filter_map(|f| f.field(492).and_then(|v| v.as_str()).map(str::to_owned))
            .collect();
        // Fixed-layout EPUBs with text popups run in Amazon `TEXT_POPUP_EXPERIENCE`
        // (`yj_has_text_popups` v1.0, `continuous_popup_progression = 1`, rasterized `e_popup_0`
        // inside a 3-level `$439 -> [$270 backdrop, $270 clip -> $271]` tree required by KRF4's
        // `OrdinalPageStateSet::parseRegion`, without conflicting `yj_publisher_panels` or `$665`).
        assert!(feats.contains(&"yj_has_text_popups".to_owned()));
        assert!(!feats.contains(&"yj_publisher_panels".to_owned()));
        assert!(
            kfx.symtab.lookup("e_popup_0").is_some(),
            "fixed-layout EPUB text popup must emit rasterized e_popup_0 card resource"
        );
        assert!(
            kfx.symtab.lookup("e_panel_0").is_some(),
            "fixed-layout EPUB image panel target must emit pre-cropped e_panel_0 card resource"
        );
        assert!(
            kfx.symtab.lookup("s_backdrop_0").is_none(),
            "TEXT_POPUP_EXPERIENCE omits s_backdrop_0 so KPPMainAppV2 does not draw an unscaled gray overlay"
        );
        // Regular PDOC/EBOK fixed-layout EPUBs must emit a single `$351` reading order containing
        // the illustrated plates (never `$701`/`$702` magazine dual reading orders).
        assert!(!feats.contains(&"multiple_reading_orders-switchable".to_owned()));
        assert!(!feats.contains(&"yj_jpg_rst_marker_present".to_owned()));
        assert!(
            kfx.symtab.lookup("s_reflow_text").is_none(),
            "s_reflow_text must not be emitted on non-magazine fixed-layout EPUBs"
        );
        let doc = kfx.root_ion(538).unwrap();
        assert!(
            doc.field(665).is_none(),
            "TEXT_POPUP_EXPERIENCE must omit $665 yj.comic_panel_view_mode"
        );
        assert!(doc.field(702).is_none());
        let reading_orders = doc.field(169).unwrap().as_list().unwrap();
        assert_eq!(reading_orders.len(), 1);
        assert_eq!(
            reading_orders[0].field(178).and_then(|v| v.as_symbol()),
            Some(351)
        );
        let ro_secs: Vec<u32> = reading_orders[0]
            .field(170)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .map(|s| s.as_symbol().unwrap())
            .collect();
        assert_eq!(
            ro_secs,
            vec![
                kfx.symtab.lookup("c0").unwrap(),
                kfx.symtab.lookup("c1").unwrap(),
            ]
        );

        // Verify `$237 page_list` lives on `$351` with 2 pages and `user_visible_labeling = page_exclusive`
        let nav_orders = kfx.root_ion(389).unwrap().as_list().unwrap();
        assert_eq!(nav_orders.len(), 1);
        assert_eq!(
            nav_orders[0].field(178).and_then(|v| v.as_symbol()),
            Some(351)
        );
        let page_list_len = nav_orders[0]
            .field(392)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .map(|nc| match nc {
                crate::engine::ion::IonValue::Annotated(_, b) => b.as_ref(),
                other => other,
            })
            .find(|nc| nc.field(235).and_then(|v| v.as_symbol()) == Some(237))
            .and_then(|nc| nc.field(247))
            .and_then(|v| v.as_list())
            .map(<[crate::engine::ion::IonValue]>::len);
        assert_eq!(page_list_len, Some(2));
        let toc_labels: Vec<&str> = nav_orders[0]
            .field(392)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .map(|nc| match nc {
                crate::engine::ion::IonValue::Annotated(_, b) => b.as_ref(),
                other => other,
            })
            .find(|nc| nc.field(235).and_then(|v| v.as_symbol()) == Some(212))
            .and_then(|nc| nc.field(247))
            .and_then(|v| v.as_list())
            .map(|units| {
                units
                    .iter()
                    .filter_map(|u| {
                        let ui = match u {
                            crate::engine::ion::IonValue::Annotated(_, b) => b.as_ref(),
                            other => other,
                        };
                        ui.field(241)
                            .and_then(|r| r.field(244))
                            .and_then(|v| v.as_str())
                    })
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(toc_labels, vec!["Plate 1: Cover", "Plate 2: Spread"]);
        let ebook_meta = kfx
            .root_ion(490)
            .unwrap()
            .field(491)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .find(|g| g.field(495).and_then(|v| v.as_str()) == Some("kindle_ebook_metadata"))
            .and_then(|g| g.field(258))
            .and_then(|v| v.as_list())
            .unwrap();
        assert!(ebook_meta.iter().any(|kv| {
            kv.field(492).and_then(|v| v.as_str()) == Some("user_visible_labeling")
                && kv.field(307).and_then(|v| v.as_str()) == Some("page_exclusive")
        }));
        assert!(
            kfx.symtab.lookup("s_gv_0").is_some(),
            "popup Guided View nodes must reference deduplicated $157 s_gv_N styles"
        );

        // Verify $550 location_map PIDs are strictly ascending (C3)
        let pid_by_eid: FxHashMap<i64, i64> = kfx
            .root_ion(265)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .filter_map(|e| Some((e.field(185)?.as_i64()?, e.field(184)?.as_i64()?)))
            .filter(|&(eid, _)| eid != 0)
            .collect();
        let loc_pids: Vec<i64> = kfx.root_ion(550).unwrap().as_list().unwrap()[0]
            .field(182)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .map(|l| {
                let eid = l.field(155).unwrap().as_i64().unwrap();
                *pid_by_eid
                    .get(&eid)
                    .expect("location EID must exist in $265")
            })
            .collect();
        assert_eq!(loc_pids.len(), 2);
        assert!(
            loc_pids.windows(2).all(|w| w[0] < w[1]),
            "$550 location_map PIDs must be strictly ascending, got {loc_pids:?}"
        );

        // Opt-in magazine mode (`is_magazine: true`) still emits `MAGZ` dual reading orders
        let mag_kfx = dir.join("fxl-magz.kfx");
        let mag_opts = ComicKfxOptions {
            is_magazine: true,
            ..Default::default()
        };
        compile_fixed_layout_epub_to_kfx(
            &epub_path,
            &mag_kfx,
            "Picture Magazine",
            "Illustrator",
            &Uuid::new_v4().to_string(),
            None,
            &mag_opts,
            |_, _| {},
        )
        .unwrap();
        let mag = KfxContainer::deserialize(&std::fs::read(&mag_kfx).unwrap()).unwrap();
        let mag_feats: Vec<String> = mag
            .root_ion(585)
            .unwrap()
            .field(590)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .filter_map(|f| f.field(492).and_then(|v| v.as_str()).map(str::to_owned))
            .collect();
        assert!(mag_feats.contains(&"multiple_reading_orders-switchable".to_owned()));
        assert!(mag.root_ion(538).unwrap().field(702).is_some());
        let mag_ros = mag
            .root_ion(538)
            .unwrap()
            .field(169)
            .unwrap()
            .as_list()
            .unwrap();
        assert_eq!(mag_ros.len(), 2);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn real_fixture_book33_emits_clean_text_popup_experience() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let book33 = root.join(
            "adversarial-fixtures/05-kfx-complete-features/33-fxl-dual-reading-order-popups.epub",
        );
        if !book33.exists() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("kt-book33-verify-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let out_kfx = dir.join("book33.kfx");

        let opts = ComicKfxOptions::default();
        compile_fixed_layout_epub_to_kfx(
            &book33,
            &out_kfx,
            "Atlas of Radiant Skies — FXL Dual Reading Edition",
            "Maya Lin-Sato",
            &Uuid::new_v4().to_string(),
            None,
            &opts,
            |_, _| {},
        )
        .unwrap();

        let kfx = KfxContainer::deserialize(&std::fs::read(&out_kfx).unwrap()).unwrap();
        let feats: Vec<String> = kfx
            .root_ion(585)
            .unwrap()
            .field(590)
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .filter_map(|f| f.field(492).and_then(|v| v.as_str()).map(str::to_owned))
            .collect();
        assert!(feats.contains(&"yj_has_text_popups".to_owned()));
        assert!(!feats.contains(&"yj_publisher_panels".to_owned()));
        assert!(kfx.root_ion(538).unwrap().field(665).is_none());
        assert!(kfx.symtab.lookup("e_popup_0").is_some());
        assert!(kfx.symtab.lookup("e_panel_0").is_some());
        assert!(kfx.symtab.lookup("s_backdrop_0").is_none());

        let _ = std::fs::remove_dir_all(dir);
    }
}
