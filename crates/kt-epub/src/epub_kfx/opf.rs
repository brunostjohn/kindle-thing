use super::CssCache;
use super::builder::extract_first_image_from_xhtml;
use super::compile::EpubCompileOverrides;
use super::css_sheet::CssSheet;
use super::toc::{parse_nav_toc_from_dom, parse_toc_ncx_doc};
use super::types::TocEntry;
use crate::epub_rich::{
    LandmarkEntry, NavLinkEntry, RichEpubMetadata, contains_ascii_ignore_case,
    ends_with_ascii_ignore_case, extract_font_face_declarations, parse_landmarks_from_dom,
    parse_nav_list_entries_from_dom, parse_page_list_from_ncx_doc,
};
use crate::fixed_epub::compile_fixed_layout_epub_to_kfx;
use anyhow::{Result, bail};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink};
use kt_core::zip_util::{read_zip_entry, resolve_zip_relative};
use kt_kfx::kfx::ValidationSummary;
use kt_kfx::kfx_comic::{ComicExtraMetadata, ComicKfxOptions};
use kt_media::{covers::generate_typographic_cover_jpeg, images::enhance_embedded_cover_bytes};
use kt_sidecars::{KindleSidecarBundle, generate_sidecar_bundle};
use markup5ever_rcdom::RcDom;
use rustc_hash::{FxHashMap, FxHashSet};
use std::{fs::File, io::Cursor, path::Path, sync::Arc};

pub(super) struct OpfParsed {
    pub(super) language: String,
    pub(super) effective_title_sort: Option<String>,
    pub(super) effective_author_sort: Option<String>,
    pub(super) manifest_css_paths: Vec<String>,
    pub(super) nav_href: Option<String>,
    pub(super) ncx_href: Option<String>,
    pub(super) cover_zip_path: Option<String>,
    pub(super) spine_files: Vec<String>,
    pub(super) rtl: bool,
}

pub(super) struct ParsedNavigation {
    pub(super) toc_entries: Vec<TocEntry>,
    pub(super) page_list: Vec<NavLinkEntry>,
    pub(super) landmarks: Vec<LandmarkEntry>,
    pub(super) nav_loi: Vec<NavLinkEntry>,
    pub(super) nav_lot: Vec<NavLinkEntry>,
}

pub(super) fn apply_metadata_overrides(
    rich_meta: &mut RichEpubMetadata,
    overrides: &EpubCompileOverrides<'_>,
) {
    if let Some(s) = overrides.series.map(str::trim).filter(|s| !s.is_empty()) {
        rich_meta.series_name = Some(s.to_owned());
    }
    if let Some(p) = overrides
        .series_index
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        rich_meta.series_position = Some(p.to_owned());
    }
    if let Some(d) = overrides
        .description
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        rich_meta.description = Some(d.to_owned());
    }
    if let Some(p) = overrides.publisher.map(str::trim).filter(|s| !s.is_empty()) {
        rich_meta.publisher = Some(p.to_owned());
    }
    if let Some(dt) = overrides.pub_date.map(str::trim).filter(|s| !s.is_empty()) {
        rich_meta.issue_date = Some(dt.to_owned());
    }
    if !overrides.tags.is_empty() {
        rich_meta.tags = overrides
            .tags
            .iter()
            .map(|t| t.trim())
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .collect();
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn compile_fixed_layout_route<F>(
    mut archive: zip::ZipArchive<File>,
    opf_doc: &roxmltree::Document<'_>,
    opf_path: &str,
    rich_meta: &RichEpubMetadata,
    epub_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    eff_asin: &str,
    eff_cde: &str,
    overrides: &EpubCompileOverrides<'_>,
    progress: &mut F,
) -> Result<(ValidationSummary, KindleSidecarBundle)>
where
    F: FnMut(&str, f32),
{
    let fxl_opts = ComicKfxOptions {
        extra_metadata: ComicExtraMetadata {
            language: overrides
                .language
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            publisher: rich_meta.publisher.clone(),
            description: rich_meta.description.clone(),
            issue_date: rich_meta.issue_date.clone(),
            illustrator: rich_meta.illustrator.clone(),
            title_pronunciation: rich_meta.title_pronunciation.clone(),
            author_pronunciation: rich_meta.author_pronunciation.clone(),
            series_name: rich_meta.series_name.clone(),
            series_position: rich_meta.series_position.clone(),
            sort_title: overrides
                .sort_title
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            author_sort: overrides
                .author_sort
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            tags: overrides
                .tags
                .iter()
                .map(|t| t.trim())
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .collect(),
        },
        custom_cover_jpeg: overrides
            .custom_cover_jpeg
            .filter(|b| !b.is_empty())
            .map(|b| b.to_vec()),
        ..Default::default()
    };
    let mut fxl_cover_bytes = overrides
        .custom_cover_jpeg
        .filter(|b| !b.is_empty())
        .map(|b| b.to_vec());
    if fxl_cover_bytes.is_none()
        && let Some(cov_id) = opf_doc
            .descendants()
            .find(|n| {
                n.is_element()
                    && n.tag_name().name() == "meta"
                    && n.attribute("name") == Some("cover")
            })
            .and_then(|n| n.attribute("content"))
        && let Some(cov_href) = opf_doc
            .descendants()
            .find(|n| {
                n.is_element() && n.tag_name().name() == "item" && n.attribute("id") == Some(cov_id)
            })
            .and_then(|n| n.attribute("href"))
    {
        let cov_zip = resolve_zip_relative(opf_path, cov_href);
        fxl_cover_bytes = read_zip_entry(&mut archive, &cov_zip);
    }
    if fxl_cover_bytes.is_none() && overrides.auto_generate_cover {
        let badge = rich_meta.series_name.as_deref().map(|s| {
            if let Some(ref pos) = rich_meta.series_position {
                format!("{s} · #{pos}")
            } else {
                s.to_owned()
            }
        });
        if let Ok(gen_cov) = generate_typographic_cover_jpeg(title, author, badge.as_deref()) {
            fxl_cover_bytes = Some(gen_cov);
        }
    }
    if (overrides.color_profile.is_boosted() || overrides.local_contrast)
        && let Some(raw_cov) = fxl_cover_bytes.as_deref()
        && let Ok((enhanced, _, _)) =
            enhance_embedded_cover_bytes(raw_cov, overrides.color_profile, overrides.local_contrast)
    {
        fxl_cover_bytes = Some(enhanced);
    }
    drop(archive);
    let summary = compile_fixed_layout_epub_to_kfx(
        epub_path,
        output,
        title,
        author,
        identity,
        asin,
        &fxl_opts,
        |msg, frac| progress(msg, 0.03 + 0.92 * frac.clamp(0.0, 1.0)),
    )?;
    progress("Generating cover thumbnail sidecar", 0.96);
    let sidecars =
        generate_sidecar_bundle("book", eff_asin, eff_cde, fxl_cover_bytes.as_deref(), &[]);
    progress("Fixed-layout KFX ready", 1.0);
    Ok((summary, sidecars))
}

pub(super) fn parse_opf_manifest_and_spine(
    archive: &mut zip::ZipArchive<File>,
    opf_doc: &roxmltree::Document<'_>,
    opf_path: &str,
    rich_meta: &RichEpubMetadata,
    overrides: &EpubCompileOverrides<'_>,
) -> Result<OpfParsed> {
    let mut language = String::from("en");
    let mut opf_title_sort: Option<String> = None;
    let mut meta_cover_id: Option<String> = None;
    if let Some(meta_node) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "metadata")
    {
        for child in meta_node.children().filter(|n| n.is_element()) {
            match child.tag_name().name() {
                "language" => {
                    if let Some(l) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        language = l.to_owned();
                    }
                }
                "meta" => {
                    let name_attr = child.attribute("name").unwrap_or("").trim();
                    if name_attr == "cover" {
                        meta_cover_id = child.attribute("content").map(str::to_owned);
                    } else if name_attr.eq_ignore_ascii_case("calibre:title_sort")
                        && opf_title_sort.is_none()
                        && let Some(content) = child
                            .attribute("content")
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        opf_title_sort = Some(content.to_owned());
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(lang) = overrides.language.map(str::trim).filter(|s| !s.is_empty()) {
        language = lang.to_owned();
    }
    let effective_title_sort = overrides
        .sort_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(opf_title_sort)
        .or_else(|| rich_meta.title_pronunciation.clone());
    let effective_author_sort = overrides
        .author_sort
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| rich_meta.author_pronunciation.clone());

    let mut manifest_by_id: FxHashMap<String, (String, String, String)> = FxHashMap::default();
    let mut manifest_css_paths: Vec<String> = Vec::new();
    let mut seen_css_paths: FxHashSet<String> = FxHashSet::default();
    let mut nav_href: Option<String> = None;
    let mut ncx_href: Option<String> = None;
    let mut cover_zip_path: Option<String> = None;
    let mut cover_doc_path: Option<String> = None;
    let mut fallback_cover_path: Option<String> = None;

    if let Some(manifest) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "manifest")
    {
        for item in manifest
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "item")
        {
            let id = item.attribute("id").unwrap_or("").to_owned();
            let href = item.attribute("href").unwrap_or("");
            let media_type = item.attribute("media-type").unwrap_or("").to_owned();
            let props = item.attribute("properties").unwrap_or("").to_owned();
            if id.is_empty() || href.is_empty() {
                continue;
            }
            let resolved = resolve_zip_relative(opf_path, href);
            let is_image = media_type.starts_with("image/");
            if (media_type.eq_ignore_ascii_case("text/css")
                || ends_with_ascii_ignore_case(&resolved, ".css"))
                && seen_css_paths.insert(resolved.clone())
            {
                manifest_css_paths.push(resolved.clone());
            }
            if props.split_whitespace().any(|p| p == "nav") {
                nav_href = Some(resolved.clone());
            }
            if media_type == "application/x-dtbncx+xml" {
                ncx_href = Some(resolved.clone());
            }
            let matches_meta_cover = meta_cover_id.as_deref().is_some_and(|mc| {
                mc == id.as_str() || mc == href || resolve_zip_relative(opf_path, mc) == resolved
            });
            if props.split_whitespace().any(|p| p == "cover-image") && is_image {
                cover_zip_path = Some(resolved.clone());
            } else if matches_meta_cover {
                if is_image {
                    if cover_zip_path.is_none() {
                        cover_zip_path = Some(resolved.clone());
                    }
                } else if cover_doc_path.is_none() {
                    cover_doc_path = Some(resolved.clone());
                }
            } else if fallback_cover_path.is_none()
                && is_image
                && (contains_ascii_ignore_case(&id, "cover")
                    || contains_ascii_ignore_case(href, "cover"))
            {
                fallback_cover_path = Some(resolved.clone());
            }
            manifest_by_id.insert(id, (resolved, media_type, props));
        }
    }
    if cover_zip_path.is_none()
        && cover_doc_path.is_none()
        && let Some(guide) = opf_doc
            .descendants()
            .find(|n| n.tag_name().name() == "guide")
    {
        for reference in guide
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "reference")
        {
            if reference
                .attribute("type")
                .is_some_and(|t| t.eq_ignore_ascii_case("cover"))
                && let Some(href) = reference.attribute("href").filter(|s| !s.is_empty())
            {
                cover_doc_path = Some(resolve_zip_relative(opf_path, href));
                break;
            }
        }
    }
    if cover_zip_path.is_none()
        && let Some(ref doc_path) = cover_doc_path
        && let Some(img_path) = extract_first_image_from_xhtml(archive, doc_path)
    {
        cover_zip_path = Some(img_path);
    }
    let cover_zip_path = cover_zip_path.or(fallback_cover_path);

    let mut spine_files: Vec<String> = Vec::new();
    let mut rtl = false;
    if let Some(spine) = opf_doc
        .descendants()
        .find(|n| n.tag_name().name() == "spine")
    {
        if spine.attribute("page-progression-direction") == Some("rtl") {
            rtl = true;
        }
        if ncx_href.is_none()
            && let Some(toc_id) = spine.attribute("toc")
            && let Some((path, _, _)) = manifest_by_id.get(toc_id)
        {
            ncx_href = Some(path.clone());
        }
        for itemref in spine
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "itemref")
        {
            if let Some(idref) = itemref.attribute("idref")
                && let Some((path, _, _)) = manifest_by_id.get(idref)
            {
                spine_files.push(path.clone());
            }
        }
    }
    if spine_files.is_empty() {
        bail!("Invalid EPUB: spine contains no readable chapters.");
    }

    Ok(OpfParsed {
        language,
        effective_title_sort,
        effective_author_sort,
        manifest_css_paths,
        nav_href,
        ncx_href,
        cover_zip_path,
        spine_files,
        rtl,
    })
}

pub(super) fn parse_opf_navigation(
    archive: &mut zip::ZipArchive<File>,
    opf_doc: &roxmltree::Document<'_>,
    opf_path: &str,
    nav_href: Option<&str>,
    ncx_href: Option<&str>,
) -> ParsedNavigation {
    let nav_dom: Option<(RcDom, &str)> = nav_href.and_then(|path| {
        let bytes = read_zip_entry(archive, path)?;
        let dom = parse_document(RcDom::default(), ParseOpts::default())
            .from_utf8()
            .read_from(&mut Cursor::new(bytes.as_slice()))
            .ok()?;
        Some((dom, path))
    });
    let mut toc_entries = nav_dom
        .as_ref()
        .map(|(dom, path)| parse_nav_toc_from_dom(&dom.document, path))
        .unwrap_or_default();
    let mut page_list = nav_dom
        .as_ref()
        .map(|(dom, path)| parse_nav_list_entries_from_dom(&dom.document, path, "page-list"))
        .unwrap_or_default();
    if (toc_entries.is_empty() || page_list.is_empty())
        && let Some(ncx_path) = ncx_href
        && let Some(ncx_bytes) = read_zip_entry(archive, ncx_path)
    {
        let ncx_xml = String::from_utf8_lossy(&ncx_bytes);
        if let Ok(ncx_doc) = roxmltree::Document::parse(&ncx_xml) {
            if toc_entries.is_empty() {
                toc_entries = parse_toc_ncx_doc(&ncx_doc, ncx_path);
            }
            if page_list.is_empty() {
                page_list = parse_page_list_from_ncx_doc(&ncx_doc, ncx_path);
            }
        }
    }
    let landmarks = parse_landmarks_from_dom(
        nav_dom.as_ref().map(|(d, p)| (&d.document, *p)),
        opf_doc,
        opf_path,
    );
    let nav_loi = nav_dom
        .as_ref()
        .map(|(dom, path)| parse_nav_list_entries_from_dom(&dom.document, path, "loi"))
        .unwrap_or_default();
    let nav_lot = nav_dom
        .as_ref()
        .map(|(dom, path)| parse_nav_list_entries_from_dom(&dom.document, path, "lot"))
        .unwrap_or_default();
    ParsedNavigation {
        toc_entries,
        page_list,
        landmarks,
        nav_loi,
        nav_lot,
    }
}

pub(super) fn load_css_cache<F>(
    archive: &mut zip::ZipArchive<File>,
    manifest_css_paths: Vec<String>,
    override_css: Option<&str>,
    progress: &mut F,
) -> (Arc<CssCache>, Option<CssSheet>)
where
    F: FnMut(&str, f32),
{
    if !manifest_css_paths.is_empty() {
        let n_css = manifest_css_paths.len();
        progress(
            &format!(
                "Parsing {n_css} {}…",
                if n_css == 1 {
                    "stylesheet"
                } else {
                    "stylesheets"
                }
            ),
            0.08,
        );
    }
    let mut css_cache_map: CssCache = FxHashMap::default();
    for css_path in manifest_css_paths {
        if let Some(bytes) = read_zip_entry(archive, &css_path) {
            let css_text = String::from_utf8_lossy(&bytes);
            let fonts = extract_font_face_declarations(&css_text, &css_path);
            let mut sheet = CssSheet::default();
            sheet.parse_css_with_base(&css_text, Some(&css_path));
            css_cache_map.insert(css_path, (sheet, fonts));
        }
    }
    let override_sheet: Option<CssSheet> =
        override_css
            .filter(|c| !c.trim().is_empty())
            .map(|extra_css| {
                let mut s = CssSheet::default();
                s.parse_css(extra_css);
                s
            });
    (Arc::new(css_cache_map), override_sheet)
}
