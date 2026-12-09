use super::TargetMap;
use super::types::{ChapterSection, HeadingEntry, ImageAsset};
use crate::epub_rich::FontFaceSpec;
use crate::kfx_extras::{CssGradient, native_kfx_gradient_type, rasterize_gradient_jpeg};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink};
use image::ImageDecoder as _;
use kt_core::zip_util::{read_zip_entry, resolve_zip_relative};
use kt_kvg::PathBundleBuilder;
use kt_media::filters::convert_icc_to_srgb_in_place;
use kt_media::images::{
    DecodeBudget, MediaBlob, MediaSpool, encode_opaque_jpeg_rgb, into_flatten_to_rgb,
    is_baseline_jpeg, jpeg_scan_has_restart_marker,
};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use rustc_hash::{FxHashMap, FxHashSet};
use std::{fs::File, io::Cursor};

pub(super) struct EpubBuilder<'a> {
    pub(super) spool: &'a mut MediaSpool,
    pub(super) next_eid: i64,
    pub(super) sections: Vec<ChapterSection>,
    pub(super) images: Vec<ImageAsset>,
    pub(super) image_by_path: FxHashMap<String, (String, u32, u32)>,
    pub(super) gradient_by_key: FxHashMap<CssGradient, String>,
    pub(super) native_gradients: Vec<(String, CssGradient)>,
    pub(super) native_gradient_by_key: FxHashMap<CssGradient, String>,
    pub(super) targets: TargetMap,
    pub(super) headings: Vec<HeadingEntry>,
    pub(super) path_bundle: PathBundleBuilder,
    pub(super) font_specs: Vec<FontFaceSpec>,
    pub(super) seen_font_keys: FxHashSet<(String, bool, bool, String)>,
    pub(super) figure_entries: Vec<(String, i64)>,
    pub(super) table_entries: Vec<(String, i64)>,
    pub(super) has_vertical_writing: bool,
    pub(super) has_horizontal_writing: bool,
    pub(super) has_mathml: bool,
    pub(super) has_ruby: bool,
    pub(super) has_footnotes: bool,
    pub(super) has_illustrated_layout: bool,
}

pub(super) fn transcode_epub_image(
    raw: Vec<u8>,
    budget: Option<&DecodeBudget>,
) -> Option<(u32, u32, Vec<u8>)> {
    if raw.is_empty() {
        return None;
    }
    let reader = image::ImageReader::new(Cursor::new(&raw))
        .with_guessed_format()
        .ok()?;
    let src_format = reader.format();
    let mut decoder = reader.into_decoder().ok()?;
    let (orig_w, orig_h) = decoder.dimensions();
    let orig_color = decoder.color_type();
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    // Amazon official KFX reflowable books normalize all images (PNG/GIF/WebP/alpha/CMYK/progressive/rotated)
    // to opaque baseline JPEG ($285). Check passthrough BEFORE decoding pixels!
    let can_passthrough = src_format == Some(image::ImageFormat::Jpeg)
        && matches!(orig_color, image::ColorType::Rgb8 | image::ColorType::L8)
        && orientation == image::metadata::Orientation::NoTransforms
        && is_baseline_jpeg(&raw);
    if can_passthrough {
        drop(decoder);
        return Some((orig_w, orig_h, raw));
    }
    let est = (orig_w as usize)
        .saturating_mul(orig_h as usize)
        .saturating_mul(6);
    let _permit = budget.map(|b| b.acquire(est));
    let mut decoded = image::DynamicImage::from_decoder(decoder).ok()?;
    if orientation != image::metadata::Orientation::NoTransforms {
        decoded.apply_orientation(orientation);
    }
    let (w, h) = (decoded.width(), decoded.height());
    let mut rgb = into_flatten_to_rgb(decoded);
    convert_icc_to_srgb_in_place(&mut rgb, &raw);
    let encoded = encode_opaque_jpeg_rgb(&rgb, 90).ok()?;
    Some((w, h, encoded))
}

impl<'a> EpubBuilder<'a> {
    pub(super) fn new(spool: &'a mut MediaSpool) -> Self {
        Self {
            spool,
            next_eid: 1000,
            sections: Vec::new(),
            images: Vec::new(),
            image_by_path: FxHashMap::default(),
            gradient_by_key: FxHashMap::default(),
            native_gradients: Vec::new(),
            native_gradient_by_key: FxHashMap::default(),
            targets: FxHashMap::default(),
            headings: Vec::new(),
            path_bundle: PathBundleBuilder::default(),
            font_specs: Vec::new(),
            seen_font_keys: FxHashSet::default(),
            figure_entries: Vec::new(),
            table_entries: Vec::new(),
            has_vertical_writing: false,
            has_horizontal_writing: false,
            has_mathml: false,
            has_ruby: false,
            has_footnotes: false,
            has_illustrated_layout: false,
        }
    }

    pub(super) fn alloc_eid(&mut self) -> i64 {
        let eid = self.next_eid;
        self.next_eid += 1;
        eid
    }

    pub(super) fn push_font_spec(&mut self, spec: FontFaceSpec) {
        let key = (
            spec.family.to_ascii_lowercase(),
            spec.italic,
            spec.bold,
            spec.zip_path.clone(),
        );
        if self.seen_font_keys.insert(key) {
            self.font_specs.push(spec);
        }
    }

    pub(super) fn insert_doc_target(&mut self, doc_path: &str, eid: i64, overwrite: bool) {
        if let Some((doc_eid, _)) = self.targets.get_mut(doc_path) {
            if overwrite || doc_eid.is_none() {
                *doc_eid = Some(eid);
            }
        } else {
            self.targets
                .insert(doc_path.to_owned(), (Some(eid), FxHashMap::default()));
        }
    }

    pub(super) fn insert_frag_target(&mut self, doc_path: &str, frag: String, eid: i64) {
        if let Some((_, frags)) = self.targets.get_mut(doc_path) {
            frags.entry(frag).or_insert(eid);
        } else {
            let mut frags = FxHashMap::default();
            frags.insert(frag, eid);
            self.targets.insert(doc_path.to_owned(), (None, frags));
        }
    }

    pub(super) fn register_prepared_image(
        &mut self,
        key: &str,
        width: u32,
        height: u32,
        has_rst_marker: bool,
        blob: MediaBlob,
    ) -> (String, u32, u32) {
        if let Some(existing) = self.image_by_path.get(key) {
            return existing.clone();
        }
        let format_sid = 285u32;
        let idx = self.images.len();
        let res_name = format!("e{idx}");
        let raw_name = format!("resource/rsrc{idx}");
        self.images.push(ImageAsset {
            res_name: res_name.clone(),
            raw_name,
            format_sid,
            width,
            height,
            has_rst_marker,
            blob,
        });
        let info = (res_name, width, height);
        self.image_by_path.insert(key.to_owned(), info.clone());
        info
    }

    pub(super) fn register_image(
        &mut self,
        archive: &mut zip::ZipArchive<File>,
        zip_path: &str,
    ) -> Option<(String, u32, u32)> {
        if let Some(existing) = self.image_by_path.get(zip_path) {
            return Some(existing.clone());
        }
        let raw = read_zip_entry(archive, zip_path)?;
        self.register_raw_image(zip_path, raw)
    }

    pub(super) fn register_raw_image(
        &mut self,
        key: &str,
        raw: Vec<u8>,
    ) -> Option<(String, u32, u32)> {
        if let Some(existing) = self.image_by_path.get(key) {
            return Some(existing.clone());
        }
        let (w, h, bytes) = transcode_epub_image(raw, None)?;
        let has_rst_marker = jpeg_scan_has_restart_marker(&bytes);
        let blob = self.spool.store(bytes).ok()?;
        Some(self.register_prepared_image(key, w, h, has_rst_marker, blob))
    }

    pub(super) fn register_gradient_image(&mut self, grad: &CssGradient) -> Option<String> {
        if let Some(existing) = self.gradient_by_key.get(grad) {
            return Some(existing.clone());
        }
        // Always emit 100% opaque baseline RGB JPEGs ($285) for `$479 background_image`:
        // Kindle KRF4 premultiplies RGBA8 PNG ($284) transparency over black (0,0,0) on `$479`
        // and blits opaquely, turning transparent corner cutouts into solid black triangles.
        const GRAD_W: u32 = 384;
        const GRAD_H: u32 = 160;
        let bytes = rasterize_gradient_jpeg(grad, GRAD_W, GRAD_H)?;
        let blob = self.spool.store(bytes).ok()?;
        let grad_idx = self.gradient_by_key.len();
        let res_name = format!("e_grad_{grad_idx}");
        let raw_name = format!("resource/rsrc{}", self.images.len());
        self.images.push(ImageAsset {
            res_name: res_name.clone(),
            raw_name,
            format_sid: 285,
            width: GRAD_W,
            height: GRAD_H,
            has_rst_marker: false,
            blob,
        });
        self.gradient_by_key.insert(grad.clone(), res_name.clone());
        Some(res_name)
    }

    pub(super) fn register_native_gradient(&mut self, grad: &CssGradient) -> Option<String> {
        native_kfx_gradient_type(grad)?;
        if let Some(existing) = self.native_gradient_by_key.get(grad) {
            return Some(existing.clone());
        }
        let grad_idx = self.native_gradients.len();
        let name = format!("g_{grad_idx}");
        self.native_gradients.push((name.clone(), grad.clone()));
        self.native_gradient_by_key
            .insert(grad.clone(), name.clone());
        Some(name)
    }
}

pub(super) fn extract_first_image_from_xhtml(
    archive: &mut zip::ZipArchive<File>,
    doc_path: &str,
) -> Option<String> {
    let bytes = read_zip_entry(archive, doc_path)?;
    let dom = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(bytes.as_slice()))
        .ok()?;
    fn find_img(root: &Handle) -> Option<String> {
        let mut stack = vec![root.clone()];
        while let Some(node) = stack.pop() {
            if let NodeData::Element { name, attrs, .. } = &node.data {
                let tag = name.local.as_ref();
                if tag.eq_ignore_ascii_case("img") {
                    for a in attrs.borrow().iter() {
                        if a.name.local.as_ref().eq_ignore_ascii_case("src")
                            && !a.value.trim().is_empty()
                        {
                            return Some(a.value.to_string());
                        }
                    }
                } else if tag.eq_ignore_ascii_case("image") {
                    let attrs_ref = attrs.borrow();
                    let mut href = None;
                    let mut xlink_href = None;
                    for a in attrs_ref.iter() {
                        let l = a.name.local.as_ref();
                        if href.is_none() && l.eq_ignore_ascii_case("href") {
                            href = Some(a.value.as_ref());
                        } else if xlink_href.is_none() && l.eq_ignore_ascii_case("xlink:href") {
                            xlink_href = Some(a.value.as_ref());
                        }
                    }
                    if let Some(h) = href
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| xlink_href.filter(|s| !s.trim().is_empty()))
                    {
                        return Some(h.to_owned());
                    }
                }
            }
            for child in node.children.borrow().iter().rev() {
                stack.push(child.clone());
            }
        }
        None
    }
    let href = find_img(&dom.document)?;
    Some(resolve_zip_relative(doc_path, &href))
}
