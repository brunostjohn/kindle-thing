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
        write_comic_kfx_with_options,
    },
    panels::{DetectedPanel, PanelRect},
};
use anyhow::{Context, Result, bail};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink as _};
use image::{ColorType as ImgColorType, ImageDecoder as _, ImageFormat, ImageReader};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use std::{
    collections::HashMap,
    fs::File,
    io::{Cursor, Read},
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering as AtomicOrdering},
    },
    time::{Duration, Instant},
};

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

fn dom_tag(node: &Handle) -> Option<String> {
    if let NodeData::Element { name, .. } = &node.data {
        Some(name.local.as_ref().to_ascii_lowercase())
    } else {
        None
    }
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

fn dom_text(node: &Handle, out: &mut String) {
    match &node.data {
        NodeData::Text { contents } => out.push_str(&contents.borrow()),
        NodeData::Element { .. } | NodeData::Document => {
            for ch in node.children.borrow().iter() {
                dom_text(ch, out);
            }
        }
        _ => {}
    }
}

fn find_primary_page_image(node: &Handle) -> Option<String> {
    if let Some(tag) = dom_tag(node) {
        if tag == "img"
            && let Some(src) = dom_attr(node, "src").filter(|s| !s.trim().is_empty())
        {
            return Some(src);
        }
        if tag == "image"
            && let Some(href) = dom_attr(node, "href")
                .or_else(|| dom_attr(node, "xlink:href"))
                .filter(|s| !s.trim().is_empty())
        {
            return Some(href);
        }
    }
    for ch in node.children.borrow().iter() {
        if let Some(found) = find_primary_page_image(ch) {
            return Some(found);
        }
    }
    None
}

fn parse_css_rect(style: &str, page_w: u32, page_h: u32) -> Option<PanelRect> {
    let mut left: Option<f64> = None;
    let mut top: Option<f64> = None;
    let mut width: Option<f64> = None;
    let mut height: Option<f64> = None;

    let parse_dim = |val: &str, axis: u32| -> Option<f64> {
        let s = val.trim().to_ascii_lowercase();
        if let Some(p) = s.strip_suffix('%') {
            p.trim()
                .parse::<f64>()
                .ok()
                .map(|v| (v / 100.0) * axis as f64)
        } else {
            s.trim_end_matches("px").trim().parse::<f64>().ok()
        }
    };

    for decl in style.split(';') {
        let Some((k, v)) = decl.split_once(':') else {
            continue;
        };
        match k.trim().to_ascii_lowercase().as_str() {
            "left" => left = parse_dim(v, page_w),
            "top" => top = parse_dim(v, page_h),
            "width" => width = parse_dim(v, page_w),
            "height" => height = parse_dim(v, page_h),
            _ => {}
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

/// Extract Region Magnification (`app-amzn-magnify`) panels, text popups, and reflowable text
/// layer from a fixed-layout EPUB XHTML page.
fn extract_fixed_page_overlays(
    doc: &Handle,
    page_w: u32,
    page_h: u32,
) -> (Vec<DetectedPanel>, Vec<ComicTextPopup>, Option<String>) {
    // Index elements by id for target resolution
    let mut by_id: HashMap<String, (Option<PanelRect>, String)> = HashMap::new();
    fn collect_ids(
        node: &Handle,
        page_w: u32,
        page_h: u32,
        map: &mut HashMap<String, (Option<PanelRect>, String)>,
    ) {
        if let Some(id) = dom_attr(node, "id").filter(|s| !s.is_empty()) {
            let rect = dom_attr(node, "style").and_then(|st| parse_css_rect(&st, page_w, page_h));
            let mut text = String::new();
            dom_text(node, &mut text);
            let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
            map.insert(id, (rect, clean));
        }
        for ch in node.children.borrow().iter() {
            collect_ids(ch, page_w, page_h, map);
        }
    }
    collect_ids(doc, page_w, page_h, &mut by_id);

    let mut panels: Vec<DetectedPanel> = Vec::new();
    let mut popups: Vec<ComicTextPopup> = Vec::new();

    fn walk_magnify(
        node: &Handle,
        page_w: u32,
        page_h: u32,
        by_id: &HashMap<String, (Option<PanelRect>, String)>,
        panels: &mut Vec<DetectedPanel>,
        popups: &mut Vec<ComicTextPopup>,
    ) {
        if let Some(raw_json) = dom_attr(node, "data-app-amzn-magnify")
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw_json)
        {
            let ordinal = val
                .get("ordinal")
                .and_then(serde_json::Value::as_u64)
                .map(|v| v as u32)
                .unwrap_or_else(|| (panels.len() + popups.len() + 1) as u32);
            let target_id = val
                .get("targetId")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let source_rect = dom_attr(node, "style")
                .and_then(|st| parse_css_rect(&st, page_w, page_h))
                .or_else(|| {
                    val.get("sourceId")
                        .and_then(serde_json::Value::as_str)
                        .and_then(|sid| by_id.get(sid))
                        .and_then(|(r, _)| *r)
                });
            let target_info = by_id.get(target_id);
            let target_rect = target_info.and_then(|(r, _)| *r).or(source_rect);
            let target_text = target_info.map(|(_, t)| t.clone()).unwrap_or_default();

            if let Some(rect) = target_rect {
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
        }
        for ch in node.children.borrow().iter() {
            walk_magnify(ch, page_w, page_h, by_id, panels, popups);
        }
    }
    walk_magnify(doc, page_w, page_h, &by_id, &mut panels, &mut popups);

    panels.sort_by_key(|p| p.ordinal);
    popups.sort_by_key(|p| p.ordinal);

    // Collect readable body text for Switchable Dual Reading Order ($701/$702)
    let mut body_text = String::new();
    fn find_body(node: &Handle) -> Option<Handle> {
        if dom_tag(node).as_deref() == Some("body") {
            return Some(node.clone());
        }
        for ch in node.children.borrow().iter() {
            if let Some(b) = find_body(ch) {
                return Some(b);
            }
        }
        None
    }
    if let Some(body) = find_body(doc) {
        dom_text(&body, &mut body_text);
    }
    let clean_text = body_text.split_whitespace().collect::<Vec<_>>().join(" ");
    let reflow_text = (!clean_text.is_empty()).then_some(clean_text);

    (panels, popups, reflow_text)
}

/// Compile a Fixed-Layout (pre-paginated) EPUB directly through our rich fixed-layout KFX pipeline
/// preserving facing spreads, Region Magnification Guided View panels, text popups, and optional
/// switchable reflowable text reading order.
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

    let mut manifest_by_id: HashMap<String, String> = HashMap::new();
    if let Some(manifest) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "manifest")
    {
        for item in manifest
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "item")
        {
            if let (Some(id), Some(href)) = (item.attribute("id"), item.attribute("href")) {
                manifest_by_id.insert(id.to_owned(), resolve_zip_relative(&opf_path, href));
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

    drop(archive);

    let spool = Mutex::new(MediaSpool::new(output.with_extension("fxl.spool")));
    let total = spine_entries.len();
    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .clamp(1, 8)
        .min(total);
    let budget = DecodeBudget::new(MAX_INFLIGHT_DECODE_BYTES);

    let process_spine_entry = |worker_zip: &mut zip::ZipArchive<File>,
                               doc_path: &str,
                               spread_side: Option<SpreadSide>|
     -> Option<(PreparedPage, ComicPageAnnotations)> {
        let html_bytes = read_zip_entry(worker_zip, doc_path)?;
        let html = String::from_utf8_lossy(&html_bytes);
        let dom = parse_document(RcDom::default(), ParseOpts::default())
            .from_utf8()
            .read_from(&mut Cursor::new(html.as_bytes()))
            .ok()?;

        let img_href = find_primary_page_image(&dom.document)?;
        let img_zip_path = resolve_zip_relative(doc_path, &img_href);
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

        let (panels, popups, reflow_text) = extract_fixed_page_overlays(&dom.document, w, h);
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
                chapter: None,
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
        let mut worker_zip = zip::ZipArchive::new(File::open(epub_path)?)?;
        for (idx, (doc_path, spread_side)) in spine_entries.iter().enumerate() {
            progress(
                &format!("Reading fixed-layout page {} of {total}", idx + 1),
                0.05 + 0.45 * ((idx + 1) as f32 / total as f32),
            );
            if let Some((page, ann)) = process_spine_entry(&mut worker_zip, doc_path, *spread_side)
            {
                pages.push(page);
                annotations.push(ann);
            }
        }
    } else {
        let next_idx = AtomicUsize::new(0);
        let done_count = AtomicUsize::new(0);
        let slots: Vec<Mutex<Option<(PreparedPage, ComicPageAnnotations)>>> =
            (0..total).map(|_| Mutex::new(None)).collect();

        let mut worker_zips = Vec::with_capacity(workers);
        for _ in 0..workers {
            worker_zips.push(zip::ZipArchive::new(File::open(epub_path)?)?);
        }

        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for mut worker_zip in worker_zips {
                let next_ref = &next_idx;
                let done_ref = &done_count;
                let slots_ref = &slots;
                let entries_ref = &spine_entries;
                let process_ref = &process_spine_entry;
                handles.push(scope.spawn(move || {
                    loop {
                        let idx = next_ref.fetch_add(1, AtomicOrdering::Relaxed);
                        if idx >= total {
                            break;
                        }
                        let (ref doc_path, spread_side) = entries_ref[idx];
                        if let Some(pair) = process_ref(&mut worker_zip, doc_path, spread_side) {
                            *slots_ref[idx].lock().unwrap() = Some(pair);
                        }
                        done_ref.fetch_add(1, AtomicOrdering::Relaxed);
                    }
                }));
            }

            let mut last_reported = 0usize;
            let mut last_tick = Instant::now() - Duration::from_secs(1);
            loop {
                let done = done_count.load(AtomicOrdering::Relaxed);
                if done > last_reported
                    && (done == total || last_tick.elapsed() >= Duration::from_millis(60))
                {
                    progress(
                        &format!("Reading fixed-layout page {done} of {total}"),
                        0.05 + 0.45 * (done as f32 / total as f32),
                    );
                    last_reported = done;
                    last_tick = Instant::now();
                }
                if done >= total {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            for h in handles {
                let _ = h.join();
            }
        });

        for slot in slots {
            if let Some((page, ann)) = slot.into_inner().unwrap() {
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

    let mut opts = base_options.clone();
    opts.facing_pages = rich_meta.rendition_spread.as_deref() != Some("none") && opts.facing_pages;
    opts.page_annotations = annotations;
    opts.extra_metadata = ComicExtraMetadata {
        language: Some(language),
        publisher: rich_meta.publisher,
        description: rich_meta.description,
        issue_date: rich_meta.issue_date,
        illustrator: rich_meta.illustrator,
        title_pronunciation: rich_meta.title_pronunciation,
        author_pronunciation: rich_meta.author_pronunciation,
        series_name: rich_meta.series_name,
        series_position: rich_meta.series_position,
    };

    let summary = write_comic_kfx_with_options(
        &mut pages,
        output,
        title,
        author,
        direction,
        identity,
        asin,
        &opts,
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
            zip.write_all(br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0"><metadata><dc:title>Picture Book</dc:title><dc:language>en</dc:language><meta property="rendition:layout">pre-paginated</meta></metadata><manifest><item id="p1" href="p1.xhtml" media-type="application/xhtml+xml"/><item id="p2" href="p2.xhtml" media-type="application/xhtml+xml"/><item id="i1" href="p1.jpg" media-type="image/jpeg"/></manifest><spine page-progression-direction="ltr"><itemref idref="p1"/><itemref idref="p2" properties="page-spread-left"/></spine></package>"#).unwrap();
            zip.start_file("OEBPS/p1.xhtml", opts).unwrap();
            zip.write_all(br#"<html><body><img src="p1.jpg"/><p>Cover text</p></body></html>"#)
                .unwrap();
            zip.start_file("OEBPS/p2.xhtml", opts).unwrap();
            zip.write_all(br#"<html><body><img src="p1.jpg"/><a class="app-amzn-magnify" style="left:10%;top:10%;width:40%;height:30%;" data-app-amzn-magnify='{"targetId":"pop1","ordinal":1}'></a><div id="pop1" style="left:5%;top:5%;width:60%;height:40%;">Magnified popup narration!</div></body></html>"#).unwrap();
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
        assert!(feats.contains(&"yj_has_text_popups".to_owned()));
        assert!(feats.contains(&"multiple_reading_orders-switchable".to_owned()));

        let _ = std::fs::remove_dir_all(dir);
    }
}
