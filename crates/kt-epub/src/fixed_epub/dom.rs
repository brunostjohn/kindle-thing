use kt_core::dom_util::{dom_attr, dom_text_collapsed};
use kt_kfx::kfx_comic::ComicTextPopup;
use kt_media::panels::{DetectedPanel, PanelRect};
use markup5ever_rcdom::{Handle, NodeData};
use rustc_hash::FxHashMap;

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

pub(super) struct ScannedFixedPageDom {
    pub(super) primary_image_href: Option<String>,
    pub(super) by_id: FxHashMap<String, Handle>,
    pub(super) magnify_nodes: Vec<(String, Option<String>)>, // (raw_json, inline_style)
    pub(super) body_node: Option<Handle>,
}

/// Single-pass DOM scan extracting the primary page image, lazy `id -> Handle` index,
/// `data-app-amzn-magnify` elements, and `<body>` handle without quadratic subtree text extraction.
pub(super) fn scan_fixed_page_dom(doc: &Handle) -> ScannedFixedPageDom {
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
pub(super) fn resolve_fixed_page_overlays(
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
