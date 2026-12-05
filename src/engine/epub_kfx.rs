use crate::engine::{
    books::{percent_decode, resolve_zip_relative},
    images::{MediaBlob, MediaSpool, encode_opaque_jpeg_rgb, flatten_to_rgb, is_baseline_jpeg},
    ion::{IonValue, SID_NAME, SID_VERSION, SymbolTable},
    kfx::{
        EntityPayload, KfxContainer, KfxEntity, ValidationSummary, fragment_order,
        make_container_id,
    },
};
use anyhow::{Context, Result, bail};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink};
use image::ImageDecoder as _;
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use std::{
    collections::{BTreeSet, HashMap},
    fs::File,
    io::{Cursor, Read},
    path::Path,
    time::{Duration, Instant},
};
use uuid::Uuid;

const MAX_CONTENT_FRAGMENT_SIZE: usize = 8192;
const SID_RAW_MEDIA: u32 = 417;
const SID_ENTITY_MAP: u32 = 419;

// ============================================================================
// Style representation & lightweight CSS parser
// ============================================================================

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct StyleKey {
    font_family_mono: bool,
    italic: bool,
    bold: u8, // 0 = none, 1 = heading ($361), 2 = strong ($362)
    underline: bool,
    strikethrough: bool,
    baseline: u8,                   // 0 = none, 1 = super ($370), 2 = sub ($371)
    align: u8, // 0 = none, 1 = left ($59), 2 = right ($61), 3 = center ($320), 4 = justify ($321)
    font_size_milli: i32, // rem * 1000 (0 = omit, 1000 = 1.0rem)
    line_height_milli: i32, // lh * 1000 (0 = omit, 1000 = 1.0lh)
    text_indent_milli: Option<i32>, // em * 1000
    margin_top_milli: i32, // lh * 1000
    margin_bottom_milli: i32, // lh * 1000
    margin_left_pct_x10: i32, // % * 10
    margin_right_pct_x10: i32, // % * 10
    width_pct: i32, // 0 = omit, 100 = 100%
    keep_with_next: bool,
}

impl StyleKey {
    fn is_empty_inline(&self) -> bool {
        !self.font_family_mono
            && !self.italic
            && self.bold == 0
            && !self.underline
            && !self.strikethrough
            && self.baseline == 0
            && self.font_size_milli == 0
    }

    fn to_ion(&self, self_sid: u32) -> IonValue {
        let mut fields = Vec::new();
        let dec_milli = |m: i32| IonValue::dec_from_f64(m as f64 / 1000.0);
        let measure = |val: IonValue, unit_sid: u32| {
            IonValue::Struct(vec![(307, val), (306, IonValue::Symbol(unit_sid))])
        };

        if self.font_family_mono {
            fields.push((11, IonValue::String("monospace".into())));
        }
        if self.italic {
            fields.push((12, IonValue::Symbol(382)));
        }
        match self.bold {
            1 => fields.push((13, IonValue::Symbol(361))),
            2 => fields.push((13, IonValue::Symbol(362))),
            _ => {}
        }
        if self.font_size_milli > 0 {
            fields.push((16, measure(dec_milli(self.font_size_milli), 505))); // rem
        }
        if self.underline {
            fields.push((23, IonValue::Symbol(328)));
        }
        if self.strikethrough {
            fields.push((27, IonValue::Symbol(328)));
        }
        match self.align {
            1 => fields.push((34, IonValue::Symbol(59))),
            2 => fields.push((34, IonValue::Symbol(61))),
            3 => fields.push((34, IonValue::Symbol(320))),
            4 => fields.push((34, IonValue::Symbol(321))),
            _ => {}
        }
        if let Some(indent) = self.text_indent_milli {
            fields.push((36, measure(dec_milli(indent), 308))); // em
        }
        if self.line_height_milli > 0 {
            fields.push((42, measure(dec_milli(self.line_height_milli), 310))); // lh
        }
        match self.baseline {
            1 => fields.push((44, IonValue::Symbol(370))),
            2 => fields.push((44, IonValue::Symbol(371))),
            _ => {}
        }
        if self.margin_top_milli > 0 {
            fields.push((47, measure(dec_milli(self.margin_top_milli), 310)));
        }
        if self.margin_left_pct_x10 > 0 {
            fields.push((
                48,
                measure(
                    IonValue::dec_from_f64(self.margin_left_pct_x10 as f64 / 10.0),
                    314,
                ),
            ));
        }
        if self.margin_bottom_milli > 0 {
            fields.push((49, measure(dec_milli(self.margin_bottom_milli), 310)));
        }
        if self.margin_right_pct_x10 > 0 {
            fields.push((
                50,
                measure(
                    IonValue::dec_from_f64(self.margin_right_pct_x10 as f64 / 10.0),
                    314,
                ),
            ));
        }
        if self.width_pct > 0 {
            fields.push((56, measure(IonValue::dec_int(self.width_pct as i128), 314)));
        }
        if self.keep_with_next {
            fields.push((761, IonValue::List(vec![IonValue::Symbol(760)])));
        }
        fields.push((173, IonValue::Symbol(self_sid)));
        IonValue::Struct(fields)
    }
}

#[derive(Clone, Debug, Default)]
struct CssProps {
    display_none: bool,
    align: Option<u8>,
    italic: Option<bool>,
    bold: Option<bool>,
    mono: Option<bool>,
    underline: Option<bool>,
    strike: Option<bool>,
    baseline: Option<u8>,
    text_indent_milli: Option<i32>,
    margin_top_milli: Option<i32>,
    margin_bottom_milli: Option<i32>,
    margin_left_pct_x10: Option<i32>,
    margin_right_pct_x10: Option<i32>,
    font_size_milli: Option<i32>,
}

impl CssProps {
    fn merge(&mut self, other: &CssProps) {
        if other.display_none {
            self.display_none = true;
        }
        if other.align.is_some() {
            self.align = other.align;
        }
        if other.italic.is_some() {
            self.italic = other.italic;
        }
        if other.bold.is_some() {
            self.bold = other.bold;
        }
        if other.mono.is_some() {
            self.mono = other.mono;
        }
        if other.underline.is_some() {
            self.underline = other.underline;
        }
        if other.strike.is_some() {
            self.strike = other.strike;
        }
        if other.baseline.is_some() {
            self.baseline = other.baseline;
        }
        if other.text_indent_milli.is_some() {
            self.text_indent_milli = other.text_indent_milli;
        }
        if other.margin_top_milli.is_some() {
            self.margin_top_milli = other.margin_top_milli;
        }
        if other.margin_bottom_milli.is_some() {
            self.margin_bottom_milli = other.margin_bottom_milli;
        }
        if other.margin_left_pct_x10.is_some() {
            self.margin_left_pct_x10 = other.margin_left_pct_x10;
        }
        if other.margin_right_pct_x10.is_some() {
            self.margin_right_pct_x10 = other.margin_right_pct_x10;
        }
        if other.font_size_milli.is_some() {
            self.font_size_milli = other.font_size_milli;
        }
    }
}

#[derive(Default)]
struct CssSheet {
    by_tag: HashMap<String, CssProps>,
    by_class: HashMap<String, CssProps>,
    by_tag_class: HashMap<(String, String), CssProps>,
    by_id: HashMap<String, CssProps>,
}

impl CssSheet {
    fn parse_css(&mut self, css: &str) {
        let stripped = strip_css_comments(css);
        let bytes = stripped.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            // Skip @-rules like @media, @font-face, @page
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            if bytes[i] == b'@' {
                // Skip until matching '}' or ';'
                let mut depth = 0i32;
                while i < bytes.len() {
                    if bytes[i] == b';' && depth == 0 {
                        i += 1;
                        break;
                    }
                    if bytes[i] == b'{' {
                        depth += 1;
                    } else if bytes[i] == b'}' {
                        depth -= 1;
                        if depth <= 0 {
                            i += 1;
                            break;
                        }
                    }
                    i += 1;
                }
                continue;
            }
            let Some(brace_rel) = stripped[i..].find('{') else {
                break;
            };
            let sel_str = &stripped[i..i + brace_rel];
            let body_start = i + brace_rel + 1;
            let Some(end_rel) = stripped[body_start..].find('}') else {
                break;
            };
            let body_str = &stripped[body_start..body_start + end_rel];
            i = body_start + end_rel + 1;

            let props = parse_css_declarations(body_str);
            for raw_sel in sel_str.split(',') {
                let sel = raw_sel.trim();
                if sel.is_empty() || sel.contains(' ') || sel.contains('>') || sel.contains(':') {
                    // For descendant selectors like "blockquote p", keep simple tail if plain tag
                    continue;
                }
                if let Some(id) = sel.strip_prefix('#') {
                    self.by_id.entry(id.to_owned()).or_default().merge(&props);
                } else if let Some(cls) = sel.strip_prefix('.') {
                    self.by_class
                        .entry(cls.to_owned())
                        .or_default()
                        .merge(&props);
                } else if let Some((tag, cls)) = sel.split_once('.') {
                    self.by_tag_class
                        .entry((tag.to_ascii_lowercase(), cls.to_owned()))
                        .or_default()
                        .merge(&props);
                } else {
                    self.by_tag
                        .entry(sel.to_ascii_lowercase())
                        .or_default()
                        .merge(&props);
                }
            }
        }
    }

    fn resolve(
        &self,
        tag: &str,
        classes: &[&str],
        id: Option<&str>,
        inline_style: Option<&str>,
    ) -> CssProps {
        let mut out = CssProps::default();
        if let Some(p) = self.by_tag.get(tag) {
            out.merge(p);
        }
        for cls in classes {
            if let Some(p) = self.by_class.get(*cls) {
                out.merge(p);
            }
            if let Some(p) = self.by_tag_class.get(&(tag.to_owned(), (*cls).to_owned())) {
                out.merge(p);
            }
        }
        if let Some(id) = id
            && let Some(p) = self.by_id.get(id)
        {
            out.merge(p);
        }
        if let Some(inline) = inline_style {
            out.merge(&parse_css_declarations(inline));
        }
        out
    }
}

fn strip_css_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        if let Some(end) = rest[start + 2..].find("*/") {
            rest = &rest[start + 2 + end + 2..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn parse_css_declarations(decl: &str) -> CssProps {
    let mut props = CssProps::default();
    for item in decl.split(';') {
        let Some((k, v)) = item.split_once(':') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v
            .split("!important")
            .next()
            .unwrap_or(v)
            .trim()
            .to_ascii_lowercase();
        match key.as_str() {
            "display" => {
                if val == "none" {
                    props.display_none = true;
                }
            }
            "text-align" => {
                props.align = match val.as_str() {
                    "left" | "start" => Some(1),
                    "right" | "end" => Some(2),
                    "center" => Some(3),
                    "justify" => Some(4),
                    _ => props.align,
                };
            }
            "font-style" => {
                if val == "italic" || val == "oblique" {
                    props.italic = Some(true);
                } else if val == "normal" {
                    props.italic = Some(false);
                }
            }
            "font-weight" => {
                if val == "bold" || val == "bolder" || val.parse::<u32>().is_ok_and(|n| n >= 600) {
                    props.bold = Some(true);
                } else if val == "normal"
                    || val == "lighter"
                    || val.parse::<u32>().is_ok_and(|n| n < 600)
                {
                    props.bold = Some(false);
                }
            }
            "font-family" => {
                if val.contains("mono") || val.contains("courier") || val.contains("consolas") {
                    props.mono = Some(true);
                }
            }
            "text-decoration" | "text-decoration-line" => {
                if val.contains("underline") {
                    props.underline = Some(true);
                }
                if val.contains("line-through") {
                    props.strike = Some(true);
                }
            }
            "vertical-align" => {
                if val == "super" {
                    props.baseline = Some(1);
                } else if val == "sub" {
                    props.baseline = Some(2);
                }
            }
            "text-indent" => {
                if let Some(em) = parse_css_em(&val) {
                    props.text_indent_milli = Some((em.clamp(0.0, 6.0) * 1000.0).round() as i32);
                }
            }
            "margin-top" => {
                if let Some(em) = parse_css_em(&val) {
                    props.margin_top_milli = Some((em.clamp(0.0, 5.0) * 1000.0).round() as i32);
                }
            }
            "margin-bottom" => {
                if let Some(em) = parse_css_em(&val) {
                    props.margin_bottom_milli = Some((em.clamp(0.0, 5.0) * 1000.0).round() as i32);
                }
            }
            "margin-left" => {
                if let Some(pct) = parse_css_horizontal_pct(&val) {
                    props.margin_left_pct_x10 = Some((pct.clamp(0.0, 25.0) * 10.0).round() as i32);
                }
            }
            "margin-right" => {
                if let Some(pct) = parse_css_horizontal_pct(&val) {
                    props.margin_right_pct_x10 = Some((pct.clamp(0.0, 25.0) * 10.0).round() as i32);
                }
            }
            "margin" => {
                let parts: Vec<&str> = val.split_whitespace().collect();
                match parts.len() {
                    1 => {
                        if let Some(em) = parse_css_em(parts[0]) {
                            let m = (em.clamp(0.0, 5.0) * 1000.0).round() as i32;
                            props.margin_top_milli = Some(m);
                            props.margin_bottom_milli = Some(m);
                        }
                    }
                    2 => {
                        if let Some(em) = parse_css_em(parts[0]) {
                            let m = (em.clamp(0.0, 5.0) * 1000.0).round() as i32;
                            props.margin_top_milli = Some(m);
                            props.margin_bottom_milli = Some(m);
                        }
                        if let Some(pct) = parse_css_horizontal_pct(parts[1]) {
                            let p = (pct.clamp(0.0, 25.0) * 10.0).round() as i32;
                            props.margin_left_pct_x10 = Some(p);
                            props.margin_right_pct_x10 = Some(p);
                        }
                    }
                    4 => {
                        if let Some(em) = parse_css_em(parts[0]) {
                            props.margin_top_milli =
                                Some((em.clamp(0.0, 5.0) * 1000.0).round() as i32);
                        }
                        if let Some(pct) = parse_css_horizontal_pct(parts[1]) {
                            props.margin_right_pct_x10 =
                                Some((pct.clamp(0.0, 25.0) * 10.0).round() as i32);
                        }
                        if let Some(em) = parse_css_em(parts[2]) {
                            props.margin_bottom_milli =
                                Some((em.clamp(0.0, 5.0) * 1000.0).round() as i32);
                        }
                        if let Some(pct) = parse_css_horizontal_pct(parts[3]) {
                            props.margin_left_pct_x10 =
                                Some((pct.clamp(0.0, 25.0) * 10.0).round() as i32);
                        }
                    }
                    _ => {}
                }
            }
            "font-size" => {
                if let Some(em) = parse_css_font_size(&val) {
                    props.font_size_milli = Some((em.clamp(0.65, 3.0) * 1000.0).round() as i32);
                }
            }
            _ => {}
        }
    }
    props
}

fn parse_css_em(val: &str) -> Option<f64> {
    if val == "0" {
        return Some(0.0);
    }
    if let Some(s) = val.strip_suffix("rem").or_else(|| val.strip_suffix("em")) {
        return s.trim().parse::<f64>().ok();
    }
    if let Some(s) = val.strip_suffix("px") {
        return s.trim().parse::<f64>().ok().map(|px| px / 16.0);
    }
    if let Some(s) = val.strip_suffix("pt") {
        return s.trim().parse::<f64>().ok().map(|pt| pt / 12.0);
    }
    None
}

fn parse_css_horizontal_pct(val: &str) -> Option<f64> {
    if val == "0" || val == "auto" {
        return Some(0.0);
    }
    if let Some(s) = val.strip_suffix('%') {
        return s.trim().parse::<f64>().ok();
    }
    parse_css_em(val).map(|em| em * 3.125)
}

fn parse_css_font_size(val: &str) -> Option<f64> {
    match val {
        "xx-small" => Some(0.65),
        "x-small" => Some(0.75),
        "small" | "smaller" => Some(0.85),
        "medium" => Some(1.0),
        "large" | "larger" => Some(1.2),
        "x-large" => Some(1.5),
        "xx-large" => Some(2.0),
        _ => {
            if let Some(s) = val.strip_suffix('%') {
                return s.trim().parse::<f64>().ok().map(|p| p / 100.0);
            }
            parse_css_em(val)
        }
    }
}

// ============================================================================
// Intermediate Book Model
// ============================================================================

#[derive(Clone, Debug)]
struct InlineSpan {
    offset: usize,
    len: usize,
    style: Option<StyleKey>,
    href: Option<String>,
}

#[derive(Clone, Debug)]
struct TextBlock {
    eid: i64,
    text: String,
    style: StyleKey,
    heading_level: Option<u8>,
    spans: Vec<InlineSpan>,
}

#[derive(Clone, Debug)]
struct TableCellData {
    cell_eid: i64,
    is_header: bool,
    block: TextBlock,
}

#[derive(Clone, Debug)]
struct TableRowData {
    row_eid: i64,
    cells: Vec<TableCellData>,
}

#[derive(Clone, Debug)]
struct ListItemData {
    eid: i64,
    children: Vec<StoryItem>,
}

#[derive(Clone, Debug)]
enum StoryItem {
    Text(TextBlock),
    Image {
        eid: i64,
        res_name: String,
        alt: String,
        style: StyleKey,
    },
    Hr {
        eid: i64,
        style: StyleKey,
    },
    List {
        eid: i64,
        ordered: bool,
        depth: usize,
        style: StyleKey,
        items: Vec<ListItemData>,
    },
    Table {
        eid: i64,
        header_eid: Option<i64>,
        header_rows: Vec<TableRowData>,
        body_eid: Option<i64>,
        body_rows: Vec<TableRowData>,
        style: StyleKey,
    },
}

struct ChapterSection {
    sec_name: String,
    story_name: String,
    template_eid: i64,
    cover_dims: Option<(u32, u32)>,
    items: Vec<StoryItem>,
    used_resources: BTreeSet<String>,
}

struct ImageAsset {
    res_name: String,
    raw_name: String,
    format_sid: u32,
    width: u32,
    height: u32,
    blob: MediaBlob,
}

#[derive(Clone, Debug)]
struct TocEntry {
    label: String,
    href: String,
    children: Vec<TocEntry>,
}

#[derive(Clone, Debug)]
struct HeadingEntry {
    level: u8,
    eid: i64,
}

// ============================================================================
// Pure-Rust EPUB → Reflowable KFX Compiler
// ============================================================================

pub fn compile_epub_to_kfx<F>(
    epub_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    mut progress: F,
) -> Result<ValidationSummary>
where
    F: FnMut(&str, f32),
{
    progress("Opening EPUB archive", 0.02);
    let file = File::open(epub_path)
        .with_context(|| format!("Couldn't open EPUB {}", epub_path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("Couldn't open EPUB archive.")?;

    // Check DRM
    if let Ok(mut enc_file) = archive.by_name("META-INF/encryption.xml") {
        let mut enc_xml = String::new();
        let _ = enc_file.read_to_string(&mut enc_xml);
        if enc_xml.contains("EncryptedData")
            && !enc_xml.contains("http://www.idpf.org/2008/embedding")
            && !enc_xml.contains("http://ns.adobe.com/pdf/enc#RC")
        {
            bail!("DRM-protected books are not supported.");
        }
    }

    // Read container.xml -> OPF path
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

    // Extract language, cover id, manifest, spine
    let mut language = String::from("en");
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
                "meta" if child.attribute("name") == Some("cover") => {
                    meta_cover_id = child.attribute("content").map(str::to_owned);
                }
                _ => {}
            }
        }
    }

    let mut manifest_by_id: HashMap<String, (String, String, String)> = HashMap::new();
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
            let resolved = resolve_zip_relative(&opf_path, href);
            let is_image = media_type.starts_with("image/");
            if props.split_whitespace().any(|p| p == "nav") {
                nav_href = Some(resolved.clone());
            }
            if media_type == "application/x-dtbncx+xml" {
                ncx_href = Some(resolved.clone());
            }
            let matches_meta_cover = meta_cover_id.as_deref().is_some_and(|mc| {
                mc == id.as_str() || mc == href || resolve_zip_relative(&opf_path, mc) == resolved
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
                && (id.to_ascii_lowercase().contains("cover")
                    || href.to_ascii_lowercase().contains("cover"))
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
                cover_doc_path = Some(resolve_zip_relative(&opf_path, href));
                break;
            }
        }
    }
    if cover_zip_path.is_none()
        && let Some(ref doc_path) = cover_doc_path
        && let Some(img_path) = extract_first_image_from_xhtml(&mut archive, doc_path)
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
                // Skip nav document if it's purely the EPUB3 nav file and there are other chapters
                spine_files.push(path.clone());
            }
        }
    }
    if spine_files.is_empty() {
        bail!("Invalid EPUB: spine contains no readable chapters.");
    }

    // Parse TOC (prefer EPUB3 nav.xhtml, fall back to EPUB2 toc.ncx)
    progress("Reading EPUB metadata and table of contents", 0.08);
    let toc_entries = parse_toc(&mut archive, nav_href.as_deref(), ncx_href.as_deref());

    // Build sections, images, targets, and headings
    let mut spool = MediaSpool::new(output.with_extension("media.spool"));
    let mut builder = EpubBuilder::new(&mut archive, &mut spool);

    // Optional cover section (c0)
    let mut cover_res_name: Option<String> = None;
    let mut cover_template_eid: Option<i64> = None;
    if let Some(ref cov_path) = cover_zip_path
        && let Some((res_name, w, h)) = builder.register_image(cov_path)
    {
        let tpl_eid = builder.alloc_eid();
        let img_eid = builder.alloc_eid();
        let mut used = BTreeSet::new();
        used.insert(res_name.clone());
        let sec_idx = builder.sections.len();
        builder.sections.push(ChapterSection {
            sec_name: format!("c{sec_idx}"),
            story_name: format!("l{sec_idx}"),
            template_eid: tpl_eid,
            cover_dims: Some((w, h)),
            items: vec![StoryItem::Image {
                eid: img_eid,
                res_name: res_name.clone(),
                alt: String::new(),
                style: StyleKey {
                    font_size_milli: 1000,
                    line_height_milli: 1000,
                    ..Default::default()
                },
            }],
            used_resources: used,
        });
        cover_res_name = Some(res_name);
        cover_template_eid = Some(tpl_eid);
    }

    // Parse each spine XHTML/HTML document into a KFX section
    let total_chapters = spine_files.len().max(1);
    let mut last_chapter_report = Instant::now() - Duration::from_secs(1);
    for (idx, doc_path) in spine_files.iter().enumerate() {
        let done = idx + 1;
        if done == 1
            || done == total_chapters
            || last_chapter_report.elapsed() >= Duration::from_millis(50)
        {
            progress(
                &format!("Converting chapter {done} of {total_chapters}"),
                0.12 + 0.66 * (idx as f32 / total_chapters as f32),
            );
            last_chapter_report = Instant::now();
        }
        let Some(html_bytes) = read_zip_entry(builder.archive, doc_path) else {
            continue;
        };
        let html = String::from_utf8_lossy(&html_bytes).into_owned();
        let dom = parse_document(RcDom::default(), ParseOpts::default())
            .from_utf8()
            .read_from(&mut Cursor::new(html.as_bytes()))
            .context("Failed to parse EPUB HTML document")?;

        // Load linked + inline CSS
        let mut sheet = CssSheet::default();
        collect_css(&dom.document, doc_path, builder.archive, &mut sheet);

        // Parse DOM body into StoryItems
        let mut doc_state = DocWalkState {
            doc_path: doc_path.clone(),
            sheet: &sheet,
            builder: &mut builder,
            items: Vec::new(),
            used_resources: BTreeSet::new(),
            first_eid: None,
            pending_ids: Vec::new(),
        };
        walk_dom_blocks(&dom.document, &mut doc_state, BlockContext::default());

        let items = doc_state.items;
        let used_resources = doc_state.used_resources;
        let first_eid = doc_state.first_eid;

        // Skip duplicate cover-only spine page if we already emitted a dedicated cover section
        if idx == 0
            && cover_res_name.is_some()
            && items.len() == 1
            && let StoryItem::Image { res_name, .. } = &items[0]
            && Some(res_name.as_str()) == cover_res_name.as_deref()
        {
            if let Some(cov_eid) = cover_template_eid {
                builder.targets.insert((doc_path.clone(), None), cov_eid);
            }
            continue;
        }

        if items.is_empty() {
            continue;
        }

        let tpl_eid = builder.alloc_eid();
        let target_eid = first_eid.unwrap_or(tpl_eid);
        builder
            .targets
            .entry((doc_path.clone(), None))
            .or_insert(target_eid);

        let sec_idx = builder.sections.len();
        builder.sections.push(ChapterSection {
            sec_name: format!("c{sec_idx}"),
            story_name: format!("l{sec_idx}"),
            template_eid: tpl_eid,
            cover_dims: None,
            items,
            used_resources,
        });
    }

    if builder.sections.is_empty() {
        bail!("This EPUB contains no readable text or images.");
    }

    let section_count = builder.sections.len();
    progress(
        &format!(
            "Assembling reflowable KFX ({section_count} {})",
            if section_count == 1 {
                "section"
            } else {
                "sections"
            }
        ),
        0.82,
    );

    // Assemble final CONT v2 KFX container
    builder.spool.flush()?;
    let mut container = build_reflowable_container(
        builder,
        &toc_entries,
        cover_res_name.as_deref(),
        cover_template_eid,
        title,
        author,
        &language,
        rtl,
        identity,
    );

    progress("Streaming KFX file to disk", 0.90);
    let (expected_len, payload_sha1) = container.write_to_file(output)?;
    drop(container);
    drop(spool);
    progress("Reflowable KFX ready", 1.0);
    Ok(ValidationSummary {
        content_hash: payload_sha1,
        bytes: expected_len,
        pages: 0,
    })
}

// ============================================================================
// Builder & DOM Walker
// ============================================================================

struct EpubBuilder<'a> {
    archive: &'a mut zip::ZipArchive<File>,
    spool: &'a mut MediaSpool,
    next_eid: i64,
    sections: Vec<ChapterSection>,
    images: Vec<ImageAsset>,
    image_by_path: HashMap<String, (String, u32, u32)>,
    targets: HashMap<(String, Option<String>), i64>,
    headings: Vec<HeadingEntry>,
}

impl<'a> EpubBuilder<'a> {
    fn new(archive: &'a mut zip::ZipArchive<File>, spool: &'a mut MediaSpool) -> Self {
        Self {
            archive,
            spool,
            next_eid: 1000,
            sections: Vec::new(),
            images: Vec::new(),
            image_by_path: HashMap::new(),
            targets: HashMap::new(),
            headings: Vec::new(),
        }
    }

    fn alloc_eid(&mut self) -> i64 {
        let eid = self.next_eid;
        self.next_eid += 1;
        eid
    }

    fn register_image(&mut self, zip_path: &str) -> Option<(String, u32, u32)> {
        if let Some(existing) = self.image_by_path.get(zip_path) {
            return Some(existing.clone());
        }
        let raw = read_zip_entry(self.archive, zip_path)?;
        if raw.is_empty() {
            return None;
        }
        let reader = image::ImageReader::new(Cursor::new(&raw))
            .with_guessed_format()
            .ok()?;
        let src_format = reader.format();
        let mut decoder = reader.into_decoder().ok()?;
        let orig_color = decoder.color_type();
        let orientation = decoder
            .orientation()
            .unwrap_or(image::metadata::Orientation::NoTransforms);
        let mut decoded = image::DynamicImage::from_decoder(decoder).ok()?;
        if orientation != image::metadata::Orientation::NoTransforms {
            decoded.apply_orientation(orientation);
        }
        let (w, h) = (decoded.width(), decoded.height());
        // Amazon official KFX reflowable books normalize all images (PNG/GIF/WebP/alpha/CMYK/progressive/rotated)
        // to opaque baseline JPEG ($285).
        let can_passthrough = src_format == Some(image::ImageFormat::Jpeg)
            && matches!(orig_color, image::ColorType::Rgb8 | image::ColorType::L8)
            && orientation == image::metadata::Orientation::NoTransforms
            && is_baseline_jpeg(&raw);
        let bytes = if can_passthrough {
            drop(decoded);
            raw
        } else {
            let rgb = flatten_to_rgb(&decoded);
            drop(decoded);
            encode_opaque_jpeg_rgb(&rgb, 90).ok()?
        };
        let blob = self.spool.store(bytes).ok()?;
        let format_sid = 285u32;
        let idx = self.images.len();
        let res_name = format!("e{idx}");
        let raw_name = format!("resource/rsrc{idx}");
        self.images.push(ImageAsset {
            res_name: res_name.clone(),
            raw_name,
            format_sid,
            width: w,
            height: h,
            blob,
        });
        let info = (res_name, w, h);
        self.image_by_path.insert(zip_path.to_owned(), info.clone());
        Some(info)
    }
}

fn extract_first_image_from_xhtml(
    archive: &mut zip::ZipArchive<File>,
    doc_path: &str,
) -> Option<String> {
    let bytes = read_zip_entry(archive, doc_path)?;
    let html = String::from_utf8_lossy(&bytes);
    let dom = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(html.as_bytes()))
        .ok()?;
    fn find_img(node: &Handle) -> Option<String> {
        if let Some(tag) = elem_tag(node) {
            if tag == "img" {
                if let Some(src) = elem_attr(node, "src").filter(|s| !s.trim().is_empty()) {
                    return Some(src);
                }
            } else if tag == "image"
                && let Some(href) = elem_attr(node, "href")
                    .or_else(|| elem_attr(node, "xlink:href"))
                    .filter(|s| !s.trim().is_empty())
            {
                return Some(href);
            }
        }
        for child in node.children.borrow().iter() {
            if let Some(found) = find_img(child) {
                return Some(found);
            }
        }
        None
    }
    let href = find_img(&dom.document)?;
    Some(resolve_zip_relative(doc_path, &href))
}

#[derive(Clone, Default)]
struct BlockContext {
    in_blockquote: bool,
    list_depth: usize,
    inherited_align: Option<u8>,
    inherited_italic: bool,
    inherited_bold: bool,
}

struct DocWalkState<'a, 'b> {
    doc_path: String,
    sheet: &'a CssSheet,
    builder: &'a mut EpubBuilder<'b>,
    items: Vec<StoryItem>,
    used_resources: BTreeSet<String>,
    first_eid: Option<i64>,
    pending_ids: Vec<String>,
}

impl<'a, 'b> DocWalkState<'a, 'b> {
    fn record_eid(&mut self, eid: i64, local_id: Option<&str>) {
        if self.first_eid.is_none() {
            self.first_eid = Some(eid);
        }
        for pid in self.pending_ids.drain(..) {
            self.builder
                .targets
                .entry((self.doc_path.clone(), Some(pid)))
                .or_insert(eid);
        }
        if let Some(id) = local_id
            && !id.is_empty()
        {
            self.builder
                .targets
                .entry((self.doc_path.clone(), Some(id.to_owned())))
                .or_insert(eid);
        }
    }
}

fn elem_attr(node: &Handle, attr_name: &str) -> Option<String> {
    if let NodeData::Element { attrs, .. } = &node.data {
        for attr in attrs.borrow().iter() {
            if attr.name.local.as_ref().eq_ignore_ascii_case(attr_name) {
                return Some(attr.value.to_string());
            }
        }
    }
    None
}

fn elem_tag(node: &Handle) -> Option<String> {
    if let NodeData::Element { name, .. } = &node.data {
        Some(name.local.as_ref().to_ascii_lowercase())
    } else {
        None
    }
}

fn collect_css(
    node: &Handle,
    doc_path: &str,
    archive: &mut zip::ZipArchive<File>,
    sheet: &mut CssSheet,
) {
    if let Some(tag) = elem_tag(node) {
        if tag == "link" {
            let rel = elem_attr(node, "rel")
                .unwrap_or_default()
                .to_ascii_lowercase();
            if rel.contains("stylesheet")
                && let Some(href) = elem_attr(node, "href")
            {
                let css_path = resolve_zip_relative(doc_path, &href);
                if let Some(bytes) = read_zip_entry(archive, &css_path) {
                    sheet.parse_css(&String::from_utf8_lossy(&bytes));
                }
            }
            return;
        }
        if tag == "style" {
            let mut css = String::new();
            collect_plain_text(node, &mut css);
            sheet.parse_css(&css);
            return;
        }
    }
    for child in node.children.borrow().iter() {
        collect_css(child, doc_path, archive, sheet);
    }
}

fn collect_plain_text(node: &Handle, out: &mut String) {
    match &node.data {
        NodeData::Text { contents } => out.push_str(&contents.borrow()),
        NodeData::Element { .. } | NodeData::Document => {
            for child in node.children.borrow().iter() {
                collect_plain_text(child, out);
            }
        }
        _ => {}
    }
}

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "html"
            | "body"
            | "p"
            | "div"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "aside"
            | "main"
            | "nav"
            | "blockquote"
            | "ul"
            | "ol"
            | "dl"
            | "dt"
            | "dd"
            | "pre"
            | "hr"
            | "table"
            | "figure"
            | "figcaption"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
    )
}

fn is_block_node(node: &Handle) -> bool {
    elem_tag(node).is_some_and(|t| is_block_tag(&t))
}

fn flush_inline_run(
    nodes: &[Handle],
    state: &mut DocWalkState<'_, '_>,
    css: &CssProps,
    ctx: &BlockContext,
    id: Option<&str>,
) {
    if nodes.is_empty() {
        return;
    }
    let mut acc = InlineAccum {
        text: String::new(),
        char_len: 0,
        spans: Vec::new(),
        images: Vec::new(),
        pending_space_fmt: None,
        preserve_ws: false,
    };
    for n in nodes {
        // Record empty anchor/span IDs encountered in inline runs onto the flushed block
        if let Some(nid) = elem_attr(n, "id")
            && !nid.is_empty()
        {
            state.pending_ids.push(nid);
        }
        walk_inline(n, state, &InlineFormat::default(), &mut acc);
    }
    while acc.text.ends_with('\n') {
        acc.text.pop();
        acc.char_len = acc.char_len.saturating_sub(1);
    }
    let total_chars = acc.text.chars().count();
    for sp in &mut acc.spans {
        if sp.offset >= total_chars {
            sp.len = 0;
        } else if sp.offset + sp.len > total_chars {
            sp.len = total_chars - sp.offset;
        }
    }
    acc.spans.retain(|s| s.len > 0);
    emit_assembled_text_and_images(
        acc.text, acc.spans, acc.images, state, css, ctx, None, false, id,
    );
}

fn walk_mixed_children(
    node: &Handle,
    state: &mut DocWalkState<'_, '_>,
    css: &CssProps,
    ctx: &BlockContext,
) {
    let mut inline_buf: Vec<Handle> = Vec::new();
    for child in node.children.borrow().iter() {
        if is_block_node(child) {
            if !inline_buf.is_empty() {
                flush_inline_run(&inline_buf, state, css, ctx, None);
                inline_buf.clear();
            }
            walk_dom_blocks(child, state, ctx.clone());
        } else {
            // Skip metadata/script/style elements inside containers
            if let Some(t) = elem_tag(child)
                && matches!(
                    t.as_str(),
                    "head" | "script" | "style" | "title" | "meta" | "link" | "noscript"
                )
            {
                continue;
            }
            inline_buf.push(child.clone());
        }
    }
    if !inline_buf.is_empty() {
        flush_inline_run(&inline_buf, state, css, ctx, None);
    }
}

fn walk_dom_blocks(node: &Handle, state: &mut DocWalkState<'_, '_>, ctx: BlockContext) {
    match &node.data {
        NodeData::Document => {
            walk_mixed_children(node, state, &CssProps::default(), &ctx);
        }
        NodeData::Element { .. } => {
            let Some(tag) = elem_tag(node) else {
                return;
            };
            if matches!(
                tag.as_str(),
                "head" | "script" | "style" | "title" | "meta" | "link" | "noscript"
            ) {
                return;
            }

            let id = elem_attr(node, "id");
            let class_attr = elem_attr(node, "class").unwrap_or_default();
            let classes: Vec<&str> = class_attr.split_whitespace().collect();
            let inline_style = elem_attr(node, "style");
            let css = state
                .sheet
                .resolve(&tag, &classes, id.as_deref(), inline_style.as_deref());
            if css.display_none {
                return;
            }

            match tag.as_str() {
                "html" | "body" | "main" | "article" | "section" | "header" | "footer"
                | "aside" | "figure" | "nav" | "div" | "dl" => {
                    if let Some(id_val) = id {
                        state.pending_ids.push(id_val);
                    }
                    let mut child_ctx = ctx.clone();
                    if css.align.is_some() {
                        child_ctx.inherited_align = css.align;
                    }
                    if let Some(it) = css.italic {
                        child_ctx.inherited_italic = it;
                    }
                    if let Some(b) = css.bold {
                        child_ctx.inherited_bold = b;
                    }
                    walk_mixed_children(node, state, &css, &child_ctx);
                }
                "blockquote" => {
                    if let Some(id_val) = id {
                        state.pending_ids.push(id_val);
                    }
                    let mut child_ctx = ctx.clone();
                    child_ctx.in_blockquote = true;
                    if css.italic == Some(true) {
                        child_ctx.inherited_italic = true;
                    }
                    if css.align.is_some() {
                        child_ctx.inherited_align = css.align;
                    }
                    walk_mixed_children(node, state, &css, &child_ctx);
                }
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    let level = tag.as_bytes()[1] - b'0';
                    emit_text_block(node, state, &css, &ctx, Some(level), false, id.as_deref());
                }
                "p" | "figcaption" | "dt" | "dd" => {
                    emit_text_block(node, state, &css, &ctx, None, false, id.as_deref());
                }
                "pre" => {
                    emit_text_block(node, state, &css, &ctx, None, true, id.as_deref());
                }
                "hr" => {
                    let eid = state.builder.alloc_eid();
                    state.record_eid(eid, id.as_deref());
                    state.items.push(StoryItem::Hr {
                        eid,
                        style: StyleKey {
                            margin_top_milli: 833,
                            margin_bottom_milli: 833,
                            ..Default::default()
                        },
                    });
                }
                "ul" | "ol" => {
                    let ordered = tag == "ol";
                    let list_eid = state.builder.alloc_eid();
                    let mut list_items = Vec::new();
                    let mut li_ctx = ctx.clone();
                    li_ctx.list_depth = ctx.list_depth + 1;
                    for child in node.children.borrow().iter() {
                        if elem_tag(child).as_deref() == Some("li") {
                            let li_id = elem_attr(child, "id");
                            let li_eid = state.builder.alloc_eid();
                            let saved_items = std::mem::take(&mut state.items);
                            if let Some(ref lid) = li_id {
                                state.pending_ids.push(lid.clone());
                            }
                            walk_mixed_children(child, state, &CssProps::default(), &li_ctx);
                            let children = std::mem::replace(&mut state.items, saved_items);
                            if !children.is_empty() {
                                state.record_eid(li_eid, li_id.as_deref());
                                list_items.push(ListItemData {
                                    eid: li_eid,
                                    children,
                                });
                            }
                        }
                    }
                    if !list_items.is_empty() {
                        state.record_eid(list_eid, id.as_deref());
                        state.items.push(StoryItem::List {
                            eid: list_eid,
                            ordered,
                            depth: ctx.list_depth,
                            style: StyleKey {
                                font_size_milli: 1000,
                                line_height_milli: 1000,
                                margin_top_milli: if ctx.list_depth == 0 { 833 } else { 0 },
                                margin_bottom_milli: if ctx.list_depth == 0 { 833 } else { 0 },
                                ..Default::default()
                            },
                            items: list_items,
                        });
                    }
                }
                "img" => {
                    if let Some(src) = elem_attr(node, "src") {
                        let alt = elem_attr(node, "alt").unwrap_or_default();
                        emit_image(&src, &alt, id.as_deref(), state);
                    }
                }
                "svg" => {
                    if let Some(href) = find_svg_image_href(node) {
                        emit_image(&href, "", id.as_deref(), state);
                    }
                }
                "table" => {
                    emit_table(node, state, id.as_deref());
                }
                _ => {
                    walk_mixed_children(node, state, &css, &ctx);
                }
            }
        }
        _ => {}
    }
}

fn emit_table(node: &Handle, state: &mut DocWalkState<'_, '_>, id: Option<&str>) {
    let mut header_rows = Vec::new();
    let mut body_rows = Vec::new();
    collect_table_rows(node, false, state, &mut header_rows, &mut body_rows);
    if header_rows.is_empty() && body_rows.is_empty() {
        return;
    }
    let table_eid = state.builder.alloc_eid();
    state.record_eid(table_eid, id);
    let header_eid = (!header_rows.is_empty()).then(|| state.builder.alloc_eid());
    let body_eid = (!body_rows.is_empty()).then(|| state.builder.alloc_eid());
    state.items.push(StoryItem::Table {
        eid: table_eid,
        header_eid,
        header_rows,
        body_eid,
        body_rows,
        style: StyleKey {
            font_size_milli: 1000,
            line_height_milli: 1000,
            margin_top_milli: 833,
            margin_bottom_milli: 833,
            ..Default::default()
        },
    });
}

fn collect_table_rows(
    node: &Handle,
    in_thead: bool,
    state: &mut DocWalkState<'_, '_>,
    header_rows: &mut Vec<TableRowData>,
    body_rows: &mut Vec<TableRowData>,
) {
    for child in node.children.borrow().iter() {
        let Some(tag) = elem_tag(child) else {
            continue;
        };
        match tag.as_str() {
            "thead" => collect_table_rows(child, true, state, header_rows, body_rows),
            "tbody" | "tfoot" => collect_table_rows(child, false, state, header_rows, body_rows),
            "tr" => {
                let mut cells = Vec::new();
                let mut all_th = true;
                for cell_node in child.children.borrow().iter() {
                    let Some(ctag) = elem_tag(cell_node) else {
                        continue;
                    };
                    if ctag != "td" && ctag != "th" {
                        continue;
                    }
                    let is_header = in_thead || ctag == "th";
                    if !is_header {
                        all_th = false;
                    }
                    let cell_id = elem_attr(cell_node, "id");
                    let (text, mut spans, _) = collect_inline(cell_node, state, false);
                    let mut style = StyleKey {
                        font_size_milli: 1000,
                        line_height_milli: 1000,
                        bold: if is_header { 2 } else { 0 },
                        ..Default::default()
                    };
                    promote_full_block_span(&mut style, &mut spans, &text);
                    let cell_eid = state.builder.alloc_eid();
                    let text_eid = state.builder.alloc_eid();
                    state.record_eid(text_eid, cell_id.as_deref());
                    cells.push(TableCellData {
                        cell_eid,
                        is_header,
                        block: TextBlock {
                            eid: text_eid,
                            text,
                            style,
                            heading_level: None,
                            spans,
                        },
                    });
                }
                if !cells.is_empty() {
                    let row_eid = state.builder.alloc_eid();
                    let row = TableRowData { row_eid, cells };
                    if in_thead || (all_th && header_rows.is_empty() && body_rows.is_empty()) {
                        header_rows.push(row);
                    } else {
                        body_rows.push(row);
                    }
                }
            }
            _ => {}
        }
    }
}

fn find_svg_image_href(node: &Handle) -> Option<String> {
    if elem_tag(node).as_deref() == Some("image")
        && let Some(href) = elem_attr(node, "href").or_else(|| elem_attr(node, "xlink:href"))
    {
        return Some(href);
    }
    for child in node.children.borrow().iter() {
        if let Some(found) = find_svg_image_href(child) {
            return Some(found);
        }
    }
    None
}

fn emit_image(src: &str, alt: &str, id: Option<&str>, state: &mut DocWalkState<'_, '_>) {
    let resolved = resolve_zip_relative(&state.doc_path, src);
    let Some((res_name, _, _)) = state.builder.register_image(&resolved) else {
        return;
    };
    state.used_resources.insert(res_name.clone());
    let eid = state.builder.alloc_eid();
    state.record_eid(eid, id);
    state.items.push(StoryItem::Image {
        eid,
        res_name,
        alt: alt.to_owned(),
        style: StyleKey {
            font_size_milli: 1000,
            line_height_milli: 1000,
            width_pct: 100,
            margin_top_milli: 417,
            margin_bottom_milli: 417,
            ..Default::default()
        },
    });
}

fn emit_text_block(
    node: &Handle,
    state: &mut DocWalkState<'_, '_>,
    css: &CssProps,
    ctx: &BlockContext,
    heading_level: Option<u8>,
    preserve_ws: bool,
    id: Option<&str>,
) {
    let (text, spans, inline_images) = collect_inline(node, state, preserve_ws);
    emit_assembled_text_and_images(
        text,
        spans,
        inline_images,
        state,
        css,
        ctx,
        heading_level,
        preserve_ws,
        id,
    );
}

fn promote_full_block_span(style: &mut StyleKey, spans: &mut Vec<InlineSpan>, text: &str) {
    if spans.len() != 1 {
        return;
    }
    let sp = &spans[0];
    if sp.href.is_some() || sp.offset != 0 || sp.len != text.chars().count() {
        return;
    }
    let Some(ref inline) = sp.style else {
        return;
    };
    if inline.baseline != 0 {
        return;
    }
    if inline.italic {
        style.italic = true;
    }
    if inline.bold != 0 {
        style.bold = inline.bold;
    }
    if inline.underline {
        style.underline = true;
    }
    if inline.strikethrough {
        style.strikethrough = true;
    }
    if inline.font_family_mono {
        style.font_family_mono = true;
    }
    spans.clear();
}

#[allow(clippy::too_many_arguments)]
fn emit_assembled_text_and_images(
    text: String,
    mut spans: Vec<InlineSpan>,
    inline_images: Vec<(String, String, Option<String>)>,
    state: &mut DocWalkState<'_, '_>,
    css: &CssProps,
    ctx: &BlockContext,
    heading_level: Option<u8>,
    preserve_ws: bool,
    id: Option<&str>,
) {
    let had_text = !text.is_empty();

    if had_text {
        let mut style = StyleKey {
            font_size_milli: 1000,
            line_height_milli: 1000,
            ..Default::default()
        };

        if let Some(lvl) = heading_level {
            style.bold = 1;
            style.keep_with_next = true;
            style.font_size_milli = match lvl {
                1 => 2000,
                2 => 1500,
                3 => 1250,
                4 => 1100,
                _ => 1000,
            };
            style.margin_top_milli = 833;
            style.margin_bottom_milli = 558;
        } else if preserve_ws {
            style.font_family_mono = true;
            style.margin_top_milli = 833;
            style.margin_bottom_milli = 833;
        } else {
            style.margin_bottom_milli = 417;
        }

        if ctx.in_blockquote {
            style.margin_left_pct_x10 = 62;
            style.margin_right_pct_x10 = 62;
            style.margin_top_milli = 833;
            style.margin_bottom_milli = 833;
        }
        if let Some(a) = css.align.or(ctx.inherited_align) {
            style.align = a;
        }
        if css.italic.unwrap_or(ctx.inherited_italic) {
            style.italic = true;
        }
        if let Some(b) = css.bold {
            if b {
                style.bold = if heading_level.is_some() { 1 } else { 2 };
            } else if heading_level.is_none() {
                style.bold = 0;
            }
        } else if ctx.inherited_bold && heading_level.is_none() {
            style.bold = 2;
        }
        if css.mono == Some(true) {
            style.font_family_mono = true;
        }
        if css.underline == Some(true) {
            style.underline = true;
        }
        if css.strike == Some(true) {
            style.strikethrough = true;
        }
        if let Some(indent) = css.text_indent_milli {
            style.text_indent_milli = Some(indent);
        }
        if let Some(mt) = css.margin_top_milli {
            style.margin_top_milli = mt;
        }
        if let Some(mb) = css.margin_bottom_milli {
            style.margin_bottom_milli = mb;
        }
        if let Some(ml) = css.margin_left_pct_x10 {
            style.margin_left_pct_x10 = ml;
        }
        if let Some(mr) = css.margin_right_pct_x10 {
            style.margin_right_pct_x10 = mr;
        }
        if let Some(fs) = css.font_size_milli {
            style.font_size_milli = fs;
        }
        if heading_level.is_none() {
            promote_full_block_span(&mut style, &mut spans, &text);
        }

        let eid = state.builder.alloc_eid();
        state.record_eid(eid, id);
        if let Some(lvl) = heading_level {
            state
                .builder
                .headings
                .push(HeadingEntry { level: lvl, eid });
        }
        state.items.push(StoryItem::Text(TextBlock {
            eid,
            text,
            style,
            heading_level,
            spans,
        }));
    }

    // Emit any images embedded inside this paragraph/div
    for (src, alt, img_id) in inline_images {
        emit_image(
            &src,
            &alt,
            img_id.as_deref().or(if !had_text { id } else { None }),
            state,
        );
    }
}

#[derive(Clone, Default)]
struct InlineFormat {
    italic: bool,
    bold: bool,
    underline: bool,
    strike: bool,
    mono: bool,
    baseline: u8,
    href: Option<String>,
}

impl InlineFormat {
    fn to_style_key(&self) -> Option<StyleKey> {
        let mut sk = StyleKey {
            italic: self.italic,
            bold: if self.bold { 2 } else { 0 },
            underline: self.underline,
            strikethrough: self.strike,
            font_family_mono: self.mono,
            baseline: self.baseline,
            ..Default::default()
        };
        if self.baseline != 0 {
            sk.font_size_milli = 833;
            sk.line_height_milli = 1000;
        }
        if sk.is_empty_inline() { None } else { Some(sk) }
    }
}

type InlineImage = (String, String, Option<String>);
type CollectedInline = (String, Vec<InlineSpan>, Vec<InlineImage>);

struct InlineAccum {
    text: String,
    char_len: usize,
    spans: Vec<InlineSpan>,
    images: Vec<InlineImage>,
    pending_space_fmt: Option<InlineFormat>,
    preserve_ws: bool,
}

impl InlineAccum {
    fn append_span(&mut self, offset: usize, len: usize, fmt: &InlineFormat) {
        let style = fmt.to_style_key();
        if len == 0 || (style.is_none() && fmt.href.is_none()) {
            return;
        }
        if let Some(last) = self.spans.last_mut()
            && last.offset + last.len == offset
            && last.style == style
            && last.href == fmt.href
        {
            last.len += len;
            return;
        }
        self.spans.push(InlineSpan {
            offset,
            len,
            style,
            href: fmt.href.clone(),
        });
    }

    fn push_str(&mut self, raw: &str, fmt: &InlineFormat) {
        if self.preserve_ws {
            let start = self.char_len;
            for ch in raw.chars() {
                if ch != '\r' {
                    self.text.push(ch);
                    self.char_len += 1;
                }
            }
            self.append_span(start, self.char_len - start, fmt);
            return;
        }

        let mut run_start: Option<usize> = None;
        for ch in raw.chars() {
            if ch.is_ascii_whitespace() {
                if let Some(s) = run_start.take() {
                    self.append_span(s, self.char_len - s, fmt);
                }
                if self.char_len > 0
                    && !self.text.ends_with('\n')
                    && self.pending_space_fmt.is_none()
                {
                    self.pending_space_fmt = Some(fmt.clone());
                }
            } else {
                if let Some(sp_fmt) = self.pending_space_fmt.take() {
                    let sp_off = self.char_len;
                    self.text.push(' ');
                    self.char_len += 1;
                    self.append_span(sp_off, 1, &sp_fmt);
                }
                if run_start.is_none() {
                    run_start = Some(self.char_len);
                }
                self.text.push(ch);
                self.char_len += 1;
            }
        }
        if let Some(s) = run_start {
            self.append_span(s, self.char_len - s, fmt);
        }
    }

    fn push_newline(&mut self) {
        self.pending_space_fmt = None;
        if self.char_len > 0 {
            self.text.push('\n');
            self.char_len += 1;
        }
    }
}

fn collect_inline(
    node: &Handle,
    state: &DocWalkState<'_, '_>,
    preserve_ws: bool,
) -> CollectedInline {
    let mut acc = InlineAccum {
        text: String::new(),
        char_len: 0,
        spans: Vec::new(),
        images: Vec::new(),
        pending_space_fmt: None,
        preserve_ws,
    };
    for child in node.children.borrow().iter() {
        walk_inline(child, state, &InlineFormat::default(), &mut acc);
    }
    // Trim trailing newlines if any
    while acc.text.ends_with('\n') && !preserve_ws {
        acc.text.pop();
        acc.char_len = acc.char_len.saturating_sub(1);
    }
    let total_chars = acc.text.chars().count();
    for sp in &mut acc.spans {
        if sp.offset >= total_chars {
            sp.len = 0;
        } else if sp.offset + sp.len > total_chars {
            sp.len = total_chars - sp.offset;
        }
    }
    acc.spans.retain(|s| s.len > 0);
    (acc.text, acc.spans, acc.images)
}

fn walk_inline(
    node: &Handle,
    state: &DocWalkState<'_, '_>,
    fmt: &InlineFormat,
    acc: &mut InlineAccum,
) {
    match &node.data {
        NodeData::Text { contents } => {
            acc.push_str(&contents.borrow(), fmt);
        }
        NodeData::Element { .. } => {
            let Some(tag) = elem_tag(node) else {
                return;
            };
            if matches!(tag.as_str(), "script" | "style") {
                return;
            }
            if tag == "br" {
                acc.push_newline();
                return;
            }
            if tag == "img" {
                if let Some(src) = elem_attr(node, "src") {
                    let alt = elem_attr(node, "alt").unwrap_or_default();
                    acc.images.push((src, alt, elem_attr(node, "id")));
                }
                return;
            }
            if tag == "svg" {
                if let Some(href) = find_svg_image_href(node) {
                    acc.images
                        .push((href, String::new(), elem_attr(node, "id")));
                }
                return;
            }

            let id = elem_attr(node, "id");
            let class_attr = elem_attr(node, "class").unwrap_or_default();
            let classes: Vec<&str> = class_attr.split_whitespace().collect();
            let inline_style = elem_attr(node, "style");
            let css = state
                .sheet
                .resolve(&tag, &classes, id.as_deref(), inline_style.as_deref());
            if css.display_none {
                return;
            }

            let mut next = fmt.clone();
            match tag.as_str() {
                "em" | "i" | "cite" | "var" | "dfn" => next.italic = true,
                "strong" | "b" => next.bold = true,
                "u" | "ins" => next.underline = true,
                "s" | "strike" | "del" => next.strike = true,
                "sup" => next.baseline = 1,
                "sub" => next.baseline = 2,
                "code" | "tt" | "kbd" | "samp" => next.mono = true,
                "a" => {
                    if let Some(href) = elem_attr(node, "href") {
                        let trimmed = href.trim();
                        if !trimmed.is_empty() {
                            next.href = Some(resolve_link_href(&state.doc_path, trimmed));
                        }
                    }
                }
                _ => {}
            }
            if let Some(it) = css.italic {
                next.italic = it;
            }
            if let Some(b) = css.bold {
                next.bold = b;
            }
            if let Some(u) = css.underline {
                next.underline = u;
            }
            if let Some(s) = css.strike {
                next.strike = s;
            }
            if let Some(m) = css.mono {
                next.mono = m;
            }
            if let Some(bl) = css.baseline {
                next.baseline = bl;
            }

            for child in node.children.borrow().iter() {
                walk_inline(child, state, &next, acc);
            }
        }
        _ => {}
    }
}

fn resolve_link_href(doc_path: &str, href: &str) -> String {
    if href.starts_with("http://") || href.starts_with("https://") || href.starts_with("mailto:") {
        return href.to_owned();
    }
    if let Some(frag) = href.strip_prefix('#') {
        return format!("{doc_path}#{frag}");
    }
    let (path_part, frag_opt) = match href.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (href, None),
    };
    let resolved = resolve_zip_relative(doc_path, path_part);
    match frag_opt {
        Some(f) if !f.is_empty() => format!("{resolved}#{f}"),
        _ => resolved,
    }
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ============================================================================
// TOC Parser (EPUB 3 nav.xhtml + EPUB 2 toc.ncx)
// ============================================================================

fn parse_toc(
    archive: &mut zip::ZipArchive<File>,
    nav_path: Option<&str>,
    ncx_path: Option<&str>,
) -> Vec<TocEntry> {
    if let Some(path) = nav_path
        && let Some(bytes) = read_zip_entry(archive, path)
    {
        let entries = parse_nav_xhtml(&bytes, path);
        if !entries.is_empty() {
            return entries;
        }
    }
    if let Some(path) = ncx_path
        && let Some(bytes) = read_zip_entry(archive, path)
    {
        let entries = parse_toc_ncx(&bytes, path);
        if !entries.is_empty() {
            return entries;
        }
    }
    Vec::new()
}

fn parse_nav_xhtml(bytes: &[u8], nav_path: &str) -> Vec<TocEntry> {
    let html = String::from_utf8_lossy(bytes);
    let Ok(dom) = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(html.as_bytes()))
    else {
        return Vec::new();
    };
    let Some(toc_nav) = find_toc_nav(&dom.document) else {
        return Vec::new();
    };
    for child in toc_nav.children.borrow().iter() {
        if matches!(elem_tag(child).as_deref(), Some("ol" | "ul")) {
            return parse_nav_list(child, nav_path);
        }
    }
    Vec::new()
}

fn find_toc_nav(node: &Handle) -> Option<Handle> {
    if elem_tag(node).as_deref() == Some("nav") {
        let epub_type = elem_attr(node, "epub:type")
            .or_else(|| elem_attr(node, "type"))
            .unwrap_or_default()
            .to_ascii_lowercase();
        if epub_type.contains("toc") || epub_type.is_empty() {
            return Some(node.clone());
        }
    }
    for child in node.children.borrow().iter() {
        if let Some(found) = find_toc_nav(child) {
            return Some(found);
        }
    }
    None
}

fn parse_nav_list(list_node: &Handle, nav_path: &str) -> Vec<TocEntry> {
    let mut entries = Vec::new();
    for child in list_node.children.borrow().iter() {
        if elem_tag(child).as_deref() != Some("li") {
            continue;
        }
        let mut label = String::new();
        let mut href = String::new();
        let mut children = Vec::new();
        for item in child.children.borrow().iter() {
            match elem_tag(item).as_deref() {
                Some("a") if href.is_empty() => {
                    collect_plain_text(item, &mut label);
                    if let Some(h) = elem_attr(item, "href") {
                        href = resolve_link_href(nav_path, h.trim());
                    }
                }
                Some("span") if label.is_empty() => {
                    collect_plain_text(item, &mut label);
                }
                Some("ol" | "ul") => {
                    children.extend(parse_nav_list(item, nav_path));
                }
                _ => {}
            }
        }
        let clean_label = collapse_ws(&label);
        if !clean_label.is_empty() && !href.is_empty() {
            entries.push(TocEntry {
                label: clean_label,
                href,
                children,
            });
        }
    }
    entries
}

fn parse_toc_ncx(bytes: &[u8], ncx_path: &str) -> Vec<TocEntry> {
    let xml = String::from_utf8_lossy(bytes);
    let Ok(doc) = roxmltree::Document::parse(&xml) else {
        return Vec::new();
    };
    let Some(nav_map) = doc.descendants().find(|n| n.tag_name().name() == "navMap") else {
        return Vec::new();
    };
    nav_map
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "navPoint")
        .filter_map(|np| parse_ncx_point(np, ncx_path))
        .collect()
}

fn parse_ncx_point(node: roxmltree::Node<'_, '_>, ncx_path: &str) -> Option<TocEntry> {
    let label = node
        .children()
        .find(|n| n.tag_name().name() == "navLabel")
        .and_then(|nl| nl.descendants().find(|n| n.tag_name().name() == "text"))
        .and_then(|t| t.text())
        .map(collapse_ws)
        .unwrap_or_default();
    let src = node
        .children()
        .find(|n| n.tag_name().name() == "content")
        .and_then(|c| c.attribute("src"))
        .map(|s| resolve_link_href(ncx_path, s.trim()))
        .unwrap_or_default();
    let children: Vec<TocEntry> = node
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "navPoint")
        .filter_map(|np| parse_ncx_point(np, ncx_path))
        .collect();
    if label.is_empty() || src.is_empty() {
        return None;
    }
    Some(TocEntry {
        label,
        href: src,
        children,
    })
}

fn read_zip_entry(archive: &mut zip::ZipArchive<File>, path: &str) -> Option<Vec<u8>> {
    let decoded = percent_decode(path);
    let mut buf = Vec::new();
    if let Ok(mut f) = archive.by_name(path)
        && f.read_to_end(&mut buf).is_ok()
    {
        return Some(buf);
    }
    buf.clear();
    if let Ok(mut f) = archive.by_name(&decoded)
        && f.read_to_end(&mut buf).is_ok()
    {
        return Some(buf);
    }
    None
}

// ============================================================================
// Assemble Final Reflowable KFX Container
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn build_reflowable_container(
    builder: EpubBuilder<'_>,
    toc_entries: &[TocEntry],
    cover_res_name: Option<&str>,
    cover_template_eid: Option<i64>,
    title: &str,
    author: &str,
    language: &str,
    rtl: bool,
    identity: &str,
) -> KfxContainer {
    let id_uuid = Uuid::parse_str(identity).unwrap_or_else(|_| Uuid::new_v4());
    let content_id = id_uuid.simple().to_string().to_uppercase();
    let container_id = make_container_id(&format!("epub:{identity}"));

    let mut symtab = SymbolTable::new();
    let mut entities: Vec<KfxEntity> = Vec::new();

    // Style table deduplication
    let mut style_sids: HashMap<StyleKey, u32> = HashMap::new();
    let mut style_defs: Vec<(u32, IonValue)> = Vec::new();
    let mut intern_style = |symtab: &mut SymbolTable, key: &StyleKey| -> u32 {
        if let Some(&sid) = style_sids.get(key) {
            return sid;
        }
        let name = format!("s{}", style_defs.len());
        let sid = symtab.intern(&name);
        let ion = key.to_ion(sid);
        style_sids.insert(key.clone(), sid);
        style_defs.push((sid, ion));
        sid
    };

    // Anchor table deduplication
    let mut anchor_sids: HashMap<String, u32> = HashMap::new();
    let mut anchor_defs: Vec<(u32, IonValue)> = Vec::new();
    let mut intern_anchor = |symtab: &mut SymbolTable, href: &str| -> Option<u32> {
        if let Some(&sid) = anchor_sids.get(href) {
            return Some(sid);
        }
        let ion_body = if href.starts_with("http://")
            || href.starts_with("https://")
            || href.starts_with("mailto:")
        {
            let name = format!("a{}", anchor_defs.len());
            let sid = symtab.intern(&name);
            let val = IonValue::Struct(vec![
                (180, IonValue::Symbol(sid)),
                (186, IonValue::String(href.to_owned())),
            ]);
            (sid, val)
        } else {
            let target_eid = resolve_target_eid(&builder.targets, href)?;
            let name = format!("a{}", anchor_defs.len());
            let sid = symtab.intern(&name);
            let val = IonValue::Struct(vec![
                (180, IonValue::Symbol(sid)),
                (
                    183,
                    IonValue::Struct(vec![(155, IonValue::Int(target_eid as i128))]),
                ),
            ]);
            (sid, val)
        };
        let (sid, val) = ion_body;
        anchor_sids.insert(href.to_owned(), sid);
        anchor_defs.push((sid, val));
        Some(sid)
    };

    // Content string chunking ($145)
    let mut content_frags: Vec<(u32, Vec<String>)> = Vec::new();
    let mut current_chunk_bytes = 0usize;
    let mut intern_content = |symtab: &mut SymbolTable, text: String| -> IonValue {
        let len = text.len();
        if content_frags.is_empty() || current_chunk_bytes >= MAX_CONTENT_FRAGMENT_SIZE {
            let name = format!("content_{}", content_frags.len() + 1);
            let sid = symtab.intern(&name);
            content_frags.push((sid, Vec::new()));
            current_chunk_bytes = 0;
        }
        let (frag_sid, strings) = content_frags.last_mut().unwrap();
        let idx = strings.len() as i128;
        strings.push(text);
        current_chunk_bytes += len;
        IonValue::Struct(vec![
            (SID_NAME, IonValue::Symbol(*frag_sid)),
            (403, IonValue::Int(idx)),
        ])
    };

    // Intern image resources & raw blobs (moved without cloning)
    let mut res_sid_map: HashMap<String, u32> = HashMap::new();
    let mut dependencies: Vec<IonValue> = Vec::new();
    for asset in builder.images {
        let res_sid = symtab.intern(&asset.res_name);
        let raw_sid = symtab.intern(&asset.raw_name);
        res_sid_map.insert(asset.res_name, res_sid);

        entities.push(KfxEntity {
            ftype: 164,
            fid: Some(res_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (161, IonValue::Symbol(asset.format_sid)),
                (165, IonValue::String(asset.raw_name)),
                (422, IonValue::Int(asset.width as i128)),
                (423, IonValue::Int(asset.height as i128)),
                (175, IonValue::Symbol(res_sid)),
            ])),
        });
        entities.push(KfxEntity {
            ftype: SID_RAW_MEDIA,
            fid: Some(raw_sid),
            payload: EntityPayload::RawBlob(asset.blob),
        });
        dependencies.push(IonValue::Struct(vec![
            (155, IonValue::Symbol(res_sid)),
            (254, IonValue::List(vec![IonValue::Symbol(raw_sid)])),
        ]));
    }

    // Build sections ($260), storylines ($259), aux data ($597), position map ($264), offsets ($265), locations ($550)
    let mut section_sids: Vec<u32> = Vec::with_capacity(builder.sections.len());
    let mut pos_map_entries: Vec<IonValue> = Vec::new();
    let mut pid_offsets: Vec<IonValue> = Vec::new();
    let mut location_entries: Vec<IonValue> = Vec::new();
    let mut cur_pid: i64 = 0;
    let mut next_loc_pid: i64 = 0;

    for section in &builder.sections {
        let sec_sid = symtab.intern(&section.sec_name);
        let story_sid = symtab.intern(&section.story_name);
        let ad_sid = symtab.intern(&format!("{}-ad", section.sec_name));
        section_sids.push(sec_sid);

        // Section page template
        let template = if let Some((w, h)) = section.cover_dims {
            IonValue::Struct(vec![
                (155, IonValue::Int(section.template_eid as i128)),
                (176, IonValue::Symbol(story_sid)),
                (66, IonValue::Int(w as i128)),
                (67, IonValue::Int(h as i128)),
                (156, IonValue::Symbol(326)),
                (140, IonValue::Symbol(320)),
                (159, IonValue::Symbol(270)),
            ])
        } else {
            IonValue::Struct(vec![
                (155, IonValue::Int(section.template_eid as i128)),
                (176, IonValue::Symbol(story_sid)),
                (159, IonValue::Symbol(269)),
            ])
        };

        entities.push(KfxEntity {
            ftype: 260,
            fid: Some(sec_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (174, IonValue::Symbol(sec_sid)),
                (141, IonValue::List(vec![template])),
            ])),
        });
        entities.push(KfxEntity {
            ftype: 597,
            fid: Some(ad_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (598, IonValue::Symbol(ad_sid)),
                (
                    258,
                    IonValue::List(vec![IonValue::Struct(vec![
                        (492, IonValue::String("IS_TARGET_SECTION".into())),
                        (307, IonValue::Bool(true)),
                    ])]),
                ),
            ])),
        });

        // Record template PID
        let mut sec_eids = vec![section.template_eid];
        pid_offsets.push(IonValue::Struct(vec![
            (184, IonValue::Int(cur_pid as i128)),
            (185, IonValue::Int(section.template_eid as i128)),
        ]));
        if section.cover_dims.is_none() && cur_pid >= next_loc_pid {
            location_entries.push(IonValue::Struct(vec![
                (155, IonValue::Int(section.template_eid as i128)),
                (143, IonValue::Int(0)),
            ]));
            next_loc_pid = cur_pid + 128;
        }
        cur_pid += 1;

        // Build storyline content_list ($146)
        let mut story_nodes = Vec::with_capacity(section.items.len());
        for item in &section.items {
            match item {
                StoryItem::Text(tb) => {
                    let style_sid = intern_style(&mut symtab, &tb.style);
                    let content_ref = intern_content(&mut symtab, tb.text.clone());
                    let events = build_style_events(
                        &tb.spans,
                        &mut symtab,
                        &mut intern_style,
                        &mut intern_anchor,
                    );
                    let mut fields = vec![
                        (155, IonValue::Int(tb.eid as i128)),
                        (157, IonValue::Symbol(style_sid)),
                    ];
                    if let Some(lvl) = tb.heading_level {
                        fields.push((790, IonValue::Int(lvl as i128)));
                    }
                    fields.push((159, IonValue::Symbol(269)));
                    if !events.is_empty() {
                        fields.push((142, IonValue::List(events)));
                    }
                    fields.push((145, content_ref));
                    story_nodes.push(IonValue::Struct(fields));

                    sec_eids.push(tb.eid);
                    let char_count = tb.text.chars().count().max(1) as i64;
                    pid_offsets.push(IonValue::Struct(vec![
                        (184, IonValue::Int(cur_pid as i128)),
                        (185, IonValue::Int(tb.eid as i128)),
                    ]));
                    while next_loc_pid < cur_pid + char_count {
                        let off = (next_loc_pid - cur_pid).max(0);
                        location_entries.push(IonValue::Struct(vec![
                            (155, IonValue::Int(tb.eid as i128)),
                            (143, IonValue::Int(off as i128)),
                        ]));
                        next_loc_pid += 128;
                    }
                    cur_pid += char_count;
                }
                StoryItem::Image {
                    eid,
                    res_name,
                    alt,
                    style,
                } => {
                    let Some(&res_sid) = res_sid_map.get(res_name) else {
                        continue;
                    };
                    let style_sid = intern_style(&mut symtab, style);
                    let mut fields = vec![(155, IonValue::Int(*eid as i128))];
                    if !alt.is_empty() {
                        fields.push((584, IonValue::String(alt.clone())));
                    }
                    fields.push((157, IonValue::Symbol(style_sid)));
                    fields.push((159, IonValue::Symbol(271)));
                    fields.push((175, IonValue::Symbol(res_sid)));
                    story_nodes.push(IonValue::Struct(fields));

                    sec_eids.push(*eid);
                    pid_offsets.push(IonValue::Struct(vec![
                        (184, IonValue::Int(cur_pid as i128)),
                        (185, IonValue::Int(*eid as i128)),
                    ]));
                    if cur_pid >= next_loc_pid {
                        location_entries.push(IonValue::Struct(vec![
                            (155, IonValue::Int(*eid as i128)),
                            (143, IonValue::Int(0)),
                        ]));
                        next_loc_pid = cur_pid + 128;
                    }
                    cur_pid += 1;
                }
                StoryItem::Hr { eid, style } => {
                    let style_sid = intern_style(&mut symtab, style);
                    story_nodes.push(IonValue::Struct(vec![
                        (155, IonValue::Int(*eid as i128)),
                        (157, IonValue::Symbol(style_sid)),
                        (159, IonValue::Symbol(596)),
                    ]));
                    sec_eids.push(*eid);
                    pid_offsets.push(IonValue::Struct(vec![
                        (184, IonValue::Int(cur_pid as i128)),
                        (185, IonValue::Int(*eid as i128)),
                    ]));
                    cur_pid += 1;
                }
                StoryItem::List {
                    eid,
                    ordered,
                    depth,
                    style,
                    items,
                } => {
                    let list_node = serialize_list_item(
                        *eid,
                        *ordered,
                        *depth,
                        style,
                        items,
                        &res_sid_map,
                        &mut symtab,
                        &mut intern_style,
                        &mut intern_anchor,
                        &mut intern_content,
                        &mut sec_eids,
                        &mut pid_offsets,
                        &mut cur_pid,
                    );
                    story_nodes.push(list_node);
                }
                StoryItem::Table {
                    eid,
                    header_eid,
                    header_rows,
                    body_eid,
                    body_rows,
                    style,
                } => {
                    let table_style_sid = intern_style(&mut symtab, style);
                    let cell_box_style = StyleKey {
                        font_size_milli: 1000,
                        line_height_milli: 1000,
                        ..Default::default()
                    };
                    let cell_box_sid = intern_style(&mut symtab, &cell_box_style);

                    sec_eids.push(*eid);
                    pid_offsets.push(IonValue::Struct(vec![
                        (184, IonValue::Int(cur_pid as i128)),
                        (185, IonValue::Int(*eid as i128)),
                    ]));
                    cur_pid += 1;

                    let mut table_parts = Vec::new();
                    let groups: [(Option<i64>, u32, &[TableRowData]); 2] = [
                        (*header_eid, 151, header_rows.as_slice()),
                        (*body_eid, 454, body_rows.as_slice()),
                    ];
                    for (group_eid_opt, group_type, rows) in groups {
                        let Some(group_eid) = group_eid_opt else {
                            continue;
                        };
                        sec_eids.push(group_eid);
                        pid_offsets.push(IonValue::Struct(vec![
                            (184, IonValue::Int(cur_pid as i128)),
                            (185, IonValue::Int(group_eid as i128)),
                        ]));
                        cur_pid += 1;

                        let mut row_nodes = Vec::with_capacity(rows.len());
                        for row in rows {
                            sec_eids.push(row.row_eid);
                            pid_offsets.push(IonValue::Struct(vec![
                                (184, IonValue::Int(cur_pid as i128)),
                                (185, IonValue::Int(row.row_eid as i128)),
                            ]));
                            cur_pid += 1;

                            let mut cell_nodes = Vec::with_capacity(row.cells.len());
                            for cell in &row.cells {
                                sec_eids.push(cell.cell_eid);
                                pid_offsets.push(IonValue::Struct(vec![
                                    (184, IonValue::Int(cur_pid as i128)),
                                    (185, IonValue::Int(cell.cell_eid as i128)),
                                ]));
                                cur_pid += 1;

                                let mut inner_nodes = Vec::new();
                                if !cell.block.text.is_empty() {
                                    let txt_style_sid =
                                        intern_style(&mut symtab, &cell.block.style);
                                    let content_ref =
                                        intern_content(&mut symtab, cell.block.text.clone());
                                    let events = build_style_events(
                                        &cell.block.spans,
                                        &mut symtab,
                                        &mut intern_style,
                                        &mut intern_anchor,
                                    );
                                    let mut tfields = vec![
                                        (155, IonValue::Int(cell.block.eid as i128)),
                                        (157, IonValue::Symbol(txt_style_sid)),
                                        (159, IonValue::Symbol(269)),
                                    ];
                                    if !events.is_empty() {
                                        tfields.push((142, IonValue::List(events)));
                                    }
                                    tfields.push((145, content_ref));
                                    inner_nodes.push(IonValue::Struct(tfields));

                                    sec_eids.push(cell.block.eid);
                                    let char_count = cell.block.text.chars().count().max(1) as i64;
                                    pid_offsets.push(IonValue::Struct(vec![
                                        (184, IonValue::Int(cur_pid as i128)),
                                        (185, IonValue::Int(cell.block.eid as i128)),
                                    ]));
                                    cur_pid += char_count;
                                }
                                let _ = cell.is_header;
                                let mut cfields = vec![
                                    (155, IonValue::Int(cell.cell_eid as i128)),
                                    (157, IonValue::Symbol(cell_box_sid)),
                                    (159, IonValue::Symbol(269)),
                                ];
                                if !inner_nodes.is_empty() {
                                    cfields.push((146, IonValue::List(inner_nodes)));
                                }
                                cell_nodes.push(IonValue::Struct(cfields));
                            }
                            row_nodes.push(IonValue::Struct(vec![
                                (155, IonValue::Int(row.row_eid as i128)),
                                (159, IonValue::Symbol(279)),
                                (146, IonValue::List(cell_nodes)),
                            ]));
                        }
                        table_parts.push(IonValue::Struct(vec![
                            (155, IonValue::Int(group_eid as i128)),
                            (159, IonValue::Symbol(group_type)),
                            (146, IonValue::List(row_nodes)),
                        ]));
                    }

                    story_nodes.push(IonValue::Struct(vec![
                        (155, IonValue::Int(*eid as i128)),
                        (
                            629,
                            IonValue::List(vec![IonValue::Symbol(581), IonValue::Symbol(326)]),
                        ),
                        (630, IonValue::Symbol(632)),
                        (150, IonValue::Bool(false)),
                        (
                            456,
                            IonValue::Struct(vec![
                                (307, IonValue::dec_from_f64(0.9)),
                                (306, IonValue::Symbol(318)),
                            ]),
                        ),
                        (
                            457,
                            IonValue::Struct(vec![
                                (307, IonValue::dec_from_f64(0.9)),
                                (306, IonValue::Symbol(318)),
                            ]),
                        ),
                        (157, IonValue::Symbol(table_style_sid)),
                        (159, IonValue::Symbol(278)),
                        (146, IonValue::List(table_parts)),
                    ]));
                }
            }
        }

        entities.push(KfxEntity {
            ftype: 259,
            fid: Some(story_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (176, IonValue::Symbol(story_sid)),
                (146, IonValue::List(story_nodes)),
            ])),
        });

        pos_map_entries.push(IonValue::Struct(vec![
            (
                181,
                IonValue::List(
                    sec_eids
                        .into_iter()
                        .map(|e| IonValue::Int(e as i128))
                        .collect(),
                ),
            ),
            (174, IonValue::Symbol(sec_sid)),
        ]));

        let sec_res_sids: Vec<IonValue> = section
            .used_resources
            .iter()
            .filter_map(|r| res_sid_map.get(r).copied().map(IonValue::Symbol))
            .collect();
        if !sec_res_sids.is_empty() {
            dependencies.push(IonValue::Struct(vec![
                (155, IonValue::Symbol(sec_sid)),
                (254, IonValue::List(sec_res_sids)),
            ]));
        }
    }

    // Trailing sentinel for $265
    pid_offsets.push(IonValue::Struct(vec![
        (184, IonValue::Int(cur_pid as i128)),
        (185, IonValue::Int(0)),
    ]));

    if location_entries.is_empty()
        && let Some(first_sec) = builder.sections.first()
    {
        location_entries.push(IonValue::Struct(vec![
            (155, IonValue::Int(first_sec.template_eid as i128)),
            (143, IonValue::Int(0)),
        ]));
    }

    // Add $145 content fragments, $157 styles, $266 anchors
    for (sid, strings) in content_frags {
        entities.push(KfxEntity {
            ftype: 145,
            fid: Some(sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (SID_NAME, IonValue::Symbol(sid)),
                (
                    146,
                    IonValue::List(strings.into_iter().map(IonValue::String).collect()),
                ),
            ])),
        });
    }
    for (sid, ion) in style_defs {
        entities.push(KfxEntity {
            ftype: 157,
            fid: Some(sid),
            payload: EntityPayload::Ion(ion),
        });
    }
    for (sid, ion) in anchor_defs {
        entities.push(KfxEntity {
            ftype: 266,
            fid: Some(sid),
            payload: EntityPayload::Ion(ion),
        });
    }

    // Build $389 book_navigation (headings, TOC, landmarks)
    let mut nav_containers = Vec::new();

    if !builder.headings.is_empty() {
        let h_sid = symtab.intern("nav_headings");
        let units: Vec<IonValue> = builder
            .headings
            .iter()
            .map(|h| {
                let landmark_sid = match h.level {
                    1 => 799,
                    2 => 800,
                    3 => 801,
                    4 => 802,
                    5 => 803,
                    _ => 804,
                };
                IonValue::Annotated(
                    vec![393],
                    Box::new(IonValue::Struct(vec![
                        (238, IonValue::Symbol(landmark_sid)),
                        (
                            241,
                            IonValue::Struct(vec![(
                                244,
                                IonValue::String("heading-nav-unit".into()),
                            )]),
                        ),
                        (
                            246,
                            IonValue::Struct(vec![
                                (155, IonValue::Int(h.eid as i128)),
                                (143, IonValue::Int(0)),
                            ]),
                        ),
                    ])),
                )
            })
            .collect();
        nav_containers.push(IonValue::Annotated(
            vec![391],
            Box::new(IonValue::Struct(vec![
                (235, IonValue::Symbol(798)),
                (239, IonValue::Symbol(h_sid)),
                (247, IonValue::List(units)),
            ])),
        ));
    }

    let toc_units = build_toc_units(toc_entries, &builder.targets);
    if !toc_units.is_empty() {
        let toc_sid = symtab.intern("nav_toc");
        nav_containers.push(IonValue::Annotated(
            vec![391],
            Box::new(IonValue::Struct(vec![
                (235, IonValue::Symbol(212)),
                (239, IonValue::Symbol(toc_sid)),
                (247, IonValue::List(toc_units)),
            ])),
        ));
    }

    if let Some(cov_eid) = cover_template_eid {
        let lm_sid = symtab.intern("nav_landmarks");
        let cover_unit = IonValue::Annotated(
            vec![393],
            Box::new(IonValue::Struct(vec![
                (238, IonValue::Symbol(233)),
                (
                    241,
                    IonValue::Struct(vec![(244, IonValue::String("cover-nav-unit".into()))]),
                ),
                (
                    246,
                    IonValue::Struct(vec![
                        (155, IonValue::Int(cov_eid as i128)),
                        (143, IonValue::Int(0)),
                    ]),
                ),
            ])),
        );
        nav_containers.push(IonValue::Annotated(
            vec![391],
            Box::new(IonValue::Struct(vec![
                (235, IonValue::Symbol(236)),
                (239, IonValue::Symbol(lm_sid)),
                (247, IonValue::List(vec![cover_unit])),
            ])),
        ));
    }

    let reading_order = IonValue::List(vec![IonValue::Struct(vec![
        (178, IonValue::Symbol(351)),
        (
            170,
            IonValue::List(section_sids.into_iter().map(IonValue::Symbol).collect()),
        ),
    ])]);

    // $585 content_features
    let has_tables = builder
        .sections
        .iter()
        .any(|s| s.items.iter().any(|i| matches!(i, StoryItem::Table { .. })));
    let feature_entry = |ns: &str, name: &str| {
        IonValue::Struct(vec![
            (586, IonValue::String(ns.into())),
            (492, IonValue::String(name.into())),
            (
                589,
                IonValue::Struct(vec![(
                    SID_VERSION,
                    IonValue::Struct(vec![(587, IonValue::Int(1)), (588, IonValue::Int(0))]),
                )]),
            ),
        ])
    };
    let is_jp_vertical = rtl && language.to_ascii_lowercase().starts_with("ja");
    let mut features = vec![feature_entry("com.amazon.yjconversion", "reflow-style")];
    if is_jp_vertical {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "jpvertical-reflow-language",
        ));
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "jp-reflow-language",
        ));
    }
    if has_tables {
        features.push(feature_entry("com.amazon.yjconversion", "yj_table"));
        features.push(feature_entry("com.amazon.yjconversion", "yj_table_viewer"));
    }
    features.push(feature_entry("SDK.Marker", "CanonicalFormat"));
    entities.push(KfxEntity {
        ftype: 585,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(590, IonValue::List(features))])),
    });

    // $490 book_metadata
    let kv =
        |k: &str, v: IonValue| IonValue::Struct(vec![(492, IonValue::String(k.into())), (307, v)]);
    let mut title_entries = vec![
        kv("ASIN", IonValue::String(content_id.clone())),
        kv("asset_id", IonValue::String(container_id.clone())),
        kv("book_id", IonValue::String(identity.into())),
        kv("cde_content_type", IonValue::String("PDOC".into())),
        kv("content_id", IonValue::String(content_id)),
        kv("is_sample", IonValue::Bool(false)),
        kv("language", IonValue::String(language.into())),
        kv("override_kindle_font", IonValue::Bool(false)),
        kv("title", IonValue::String(title.into())),
    ];
    if let Some(cov_res) = cover_res_name {
        title_entries.push(kv("cover_image", IonValue::String(cov_res.into())));
    }
    for name in author.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        title_entries.push(kv("author", IonValue::String(name.into())));
    }
    entities.push(KfxEntity {
        ftype: 490,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(
            491,
            IonValue::List(vec![
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_audit_metadata".into())),
                    (
                        258,
                        IonValue::List(vec![
                            kv("file_creator", IonValue::String("Kindle Thing".into())),
                            kv(
                                "creator_version",
                                IonValue::String(env!("CARGO_PKG_VERSION").into()),
                            ),
                        ]),
                    ),
                ]),
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_ebook_metadata".into())),
                    (
                        258,
                        IonValue::List(vec![
                            kv("selection", IonValue::String("enabled".into())),
                            kv("nested_span", IonValue::String("enabled".into())),
                        ]),
                    ),
                ]),
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_title_metadata".into())),
                    (258, IonValue::List(title_entries)),
                ]),
                IonValue::Struct(vec![
                    (495, IonValue::String("kindle_capability_metadata".into())),
                    (258, IonValue::List(Vec::new())),
                ]),
            ]),
        )])),
    });

    // $258 metadata
    entities.push(KfxEntity {
        ftype: 258,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(169, reading_order.clone())])),
    });

    // $538 document_data
    let (writing_mode_sid, direction_sid) = if is_jp_vertical {
        (559u32, 376u32)
    } else if rtl {
        (557u32, 375u32)
    } else {
        (557u32, 376u32)
    };
    entities.push(KfxEntity {
        ftype: 538,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (112, IonValue::Symbol(383)),
            (560, IonValue::Symbol(writing_mode_sid)),
            (
                16,
                IonValue::Struct(vec![
                    (307, IonValue::dec_int(1)),
                    (306, IonValue::Symbol(308)),
                ]),
            ),
            (192, IonValue::Symbol(direction_sid)),
            (436, IonValue::Symbol(441)),
            (8, IonValue::Int(builder.next_eid as i128)),
            (
                42,
                IonValue::Struct(vec![
                    (307, IonValue::dec_from_f64(1.2)),
                    (306, IonValue::Symbol(308)),
                ]),
            ),
            (477, IonValue::Symbol(56)),
            (169, reading_order),
        ])),
    });

    // $389 book_navigation
    entities.push(KfxEntity {
        ftype: 389,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(vec![IonValue::Struct(vec![
            (178, IonValue::Symbol(351)),
            (392, IonValue::List(nav_containers)),
        ])])),
    });

    // $264, $265, $550, $395
    entities.push(KfxEntity {
        ftype: 264,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(pos_map_entries)),
    });
    entities.push(KfxEntity {
        ftype: 265,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(pid_offsets)),
    });
    entities.push(KfxEntity {
        ftype: 550,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(vec![IonValue::Struct(vec![(
            182,
            IonValue::List(location_entries),
        )])])),
    });
    entities.push(KfxEntity {
        ftype: 395,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(247, IonValue::List(Vec::new()))])),
    });

    // $419 container_entity_map
    let contains: Vec<IonValue> = entities
        .iter()
        .filter_map(|e| e.fid.map(IonValue::Symbol))
        .collect();
    entities.push(KfxEntity {
        ftype: SID_ENTITY_MAP,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![
            (
                252,
                IonValue::List(vec![IonValue::Struct(vec![
                    (155, IonValue::String(container_id.clone())),
                    (181, IonValue::List(contains)),
                ])]),
            ),
            (253, IonValue::List(dependencies)),
        ])),
    });

    entities.sort_by_key(|e| (fragment_order(e.ftype), e.fid.unwrap_or(0)));

    KfxContainer {
        container_id,
        creator_app: "Kindle Thing".into(),
        creator_version: env!("CARGO_PKG_VERSION").into(),
        symtab,
        format_capabilities: IonValue::List(vec![IonValue::Struct(vec![
            (492, IonValue::String("kfxgen.textBlock".into())),
            (SID_VERSION, IonValue::Int(1)),
        ])]),
        entities,
    }
}

#[allow(clippy::too_many_arguments)]
fn serialize_list_item<FS, FA, FC>(
    eid: i64,
    ordered: bool,
    depth: usize,
    style: &StyleKey,
    items: &[ListItemData],
    res_sid_map: &HashMap<String, u32>,
    symtab: &mut SymbolTable,
    intern_style: &mut FS,
    intern_anchor: &mut FA,
    intern_content: &mut FC,
    sec_eids: &mut Vec<i64>,
    pid_offsets: &mut Vec<IonValue>,
    cur_pid: &mut i64,
) -> IonValue
where
    FS: FnMut(&mut SymbolTable, &StyleKey) -> u32,
    FA: FnMut(&mut SymbolTable, &str) -> Option<u32>,
    FC: FnMut(&mut SymbolTable, String) -> IonValue,
{
    let list_style_sym = if ordered {
        343
    } else {
        match depth {
            0 => 340, // disc
            1 => 342, // circle
            _ => 341, // square
        }
    };
    let style_sid = intern_style(symtab, style);
    sec_eids.push(eid);
    pid_offsets.push(IonValue::Struct(vec![
        (184, IonValue::Int(*cur_pid as i128)),
        (185, IonValue::Int(eid as i128)),
    ]));
    *cur_pid += 1;

    let mut li_nodes = Vec::with_capacity(items.len());
    for li in items {
        if li.children.len() == 1
            && let StoryItem::Text(tb) = &li.children[0]
        {
            let content_ref = intern_content(symtab, tb.text.clone());
            let events = build_style_events(&tb.spans, symtab, intern_style, intern_anchor);
            let mut fields = vec![
                (155, IonValue::Int(li.eid as i128)),
                (159, IonValue::Symbol(277)),
            ];
            if !events.is_empty() {
                fields.push((142, IonValue::List(events)));
            }
            fields.push((145, content_ref));
            li_nodes.push(IonValue::Struct(fields));

            sec_eids.push(li.eid);
            let char_count = tb.text.chars().count().max(1) as i64;
            pid_offsets.push(IonValue::Struct(vec![
                (184, IonValue::Int(*cur_pid as i128)),
                (185, IonValue::Int(li.eid as i128)),
            ]));
            *cur_pid += char_count;
            continue;
        }

        // Complex list item (e.g., text + nested list, or multiple paragraphs/images)
        sec_eids.push(li.eid);
        pid_offsets.push(IonValue::Struct(vec![
            (184, IonValue::Int(*cur_pid as i128)),
            (185, IonValue::Int(li.eid as i128)),
        ]));
        *cur_pid += 1;

        let mut child_nodes = Vec::new();
        for ch in &li.children {
            match ch {
                StoryItem::Text(tb) => {
                    let content_ref = intern_content(symtab, tb.text.clone());
                    let events = build_style_events(&tb.spans, symtab, intern_style, intern_anchor);
                    let mut fields = vec![
                        (155, IonValue::Int(tb.eid as i128)),
                        (159, IonValue::Symbol(269)),
                    ];
                    if !events.is_empty() {
                        fields.push((142, IonValue::List(events)));
                    }
                    fields.push((145, content_ref));
                    child_nodes.push(IonValue::Struct(fields));

                    sec_eids.push(tb.eid);
                    let char_count = tb.text.chars().count().max(1) as i64;
                    pid_offsets.push(IonValue::Struct(vec![
                        (184, IonValue::Int(*cur_pid as i128)),
                        (185, IonValue::Int(tb.eid as i128)),
                    ]));
                    *cur_pid += char_count;
                }
                StoryItem::List {
                    eid: nl_eid,
                    ordered: nl_ord,
                    depth: nl_depth,
                    style: nl_style,
                    items: nl_items,
                } => {
                    let nested = serialize_list_item(
                        *nl_eid,
                        *nl_ord,
                        *nl_depth,
                        nl_style,
                        nl_items,
                        res_sid_map,
                        symtab,
                        intern_style,
                        intern_anchor,
                        intern_content,
                        sec_eids,
                        pid_offsets,
                        cur_pid,
                    );
                    child_nodes.push(nested);
                }
                StoryItem::Image {
                    eid: img_eid,
                    res_name,
                    alt,
                    style: img_style,
                } => {
                    if let Some(&res_sid) = res_sid_map.get(res_name) {
                        let sid = intern_style(symtab, img_style);
                        let mut fields = vec![(155, IonValue::Int(*img_eid as i128))];
                        if !alt.is_empty() {
                            fields.push((584, IonValue::String(alt.clone())));
                        }
                        fields.push((157, IonValue::Symbol(sid)));
                        fields.push((159, IonValue::Symbol(271)));
                        fields.push((175, IonValue::Symbol(res_sid)));
                        child_nodes.push(IonValue::Struct(fields));

                        sec_eids.push(*img_eid);
                        pid_offsets.push(IonValue::Struct(vec![
                            (184, IonValue::Int(*cur_pid as i128)),
                            (185, IonValue::Int(*img_eid as i128)),
                        ]));
                        *cur_pid += 1;
                    }
                }
                _ => {}
            }
        }
        li_nodes.push(IonValue::Struct(vec![
            (155, IonValue::Int(li.eid as i128)),
            (159, IonValue::Symbol(277)),
            (146, IonValue::List(child_nodes)),
        ]));
    }

    let mut fields = vec![
        (155, IonValue::Int(eid as i128)),
        (100, IonValue::Symbol(list_style_sym)),
    ];
    if depth == 0 {
        fields.push((157, IonValue::Symbol(style_sid)));
    }
    fields.push((159, IonValue::Symbol(276)));
    fields.push((146, IonValue::List(li_nodes)));
    IonValue::Struct(fields)
}

fn build_style_events<FS, FA>(
    spans: &[InlineSpan],
    symtab: &mut SymbolTable,
    intern_style: &mut FS,
    intern_anchor: &mut FA,
) -> Vec<IonValue>
where
    FS: FnMut(&mut SymbolTable, &StyleKey) -> u32,
    FA: FnMut(&mut SymbolTable, &str) -> Option<u32>,
{
    let mut events = Vec::new();
    for sp in spans {
        let mut fields = vec![
            (143, IonValue::Int(sp.offset as i128)),
            (144, IonValue::Int(sp.len as i128)),
        ];
        if let Some(ref st) = sp.style {
            let sid = intern_style(symtab, st);
            fields.push((157, IonValue::Symbol(sid)));
        }
        if let Some(ref href) = sp.href
            && let Some(anchor_sid) = intern_anchor(symtab, href)
        {
            fields.push((179, IonValue::Symbol(anchor_sid)));
        }
        if fields.len() > 2 {
            events.push(IonValue::Struct(fields));
        }
    }
    events
}

fn resolve_target_eid(targets: &HashMap<(String, Option<String>), i64>, href: &str) -> Option<i64> {
    let (doc_path, frag) = match href.split_once('#') {
        Some((p, f)) if !f.is_empty() => (p, Some(f)),
        Some((p, _)) => (p, None),
        None => (href, None),
    };
    let decoded_doc = percent_decode(doc_path);
    if let Some(f) = frag
        && let Some(&eid) = targets
            .get(&(doc_path.to_owned(), Some(f.to_owned())))
            .or_else(|| targets.get(&(decoded_doc.clone(), Some(f.to_owned()))))
    {
        return Some(eid);
    }
    targets
        .get(&(doc_path.to_owned(), None))
        .or_else(|| targets.get(&(decoded_doc, None)))
        .copied()
}

fn build_toc_units(
    entries: &[TocEntry],
    targets: &HashMap<(String, Option<String>), i64>,
) -> Vec<IonValue> {
    let mut out = Vec::new();
    for entry in entries {
        let Some(eid) = resolve_target_eid(targets, &entry.href) else {
            continue;
        };
        let mut fields = vec![
            (
                241,
                IonValue::Struct(vec![(244, IonValue::String(entry.label.clone()))]),
            ),
            (
                246,
                IonValue::Struct(vec![
                    (155, IonValue::Int(eid as i128)),
                    (143, IonValue::Int(0)),
                ]),
            ),
        ];
        let children = build_toc_units(&entry.children, targets);
        if !children.is_empty() {
            fields.push((247, IonValue::List(children)));
        }
        out.push(IonValue::Annotated(
            vec![393],
            Box::new(IonValue::Struct(fields)),
        ));
    }
    out
}
