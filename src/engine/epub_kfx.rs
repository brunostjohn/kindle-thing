use crate::engine::{
    books::{percent_decode, resolve_zip_relative},
    dictionary::{compile_dictionary_epub_to_kfx, is_dictionary_epub_opf},
    epub_rich::{
        EmbeddedFont, FontFaceSpec, FootnoteRole, LandmarkEntry, LandmarkKind, NavLinkEntry,
        RichCssProps, RichEpubMetadata, classify_footnote_target, extract_font_face_declarations,
        infer_start_of_content_doc, is_footnote_ref_link, language_reflow_features,
        load_embedded_fonts, merge_rich_css, parse_landmarks, parse_nav_list_entries,
        parse_opf_rich_metadata, parse_page_list, parse_rich_css_declarations, parse_ruby_dom,
    },
    fixed_epub::{compile_fixed_layout_epub_to_kfx, is_fixed_layout_epub_opf},
    images::{
        MediaBlob, MediaSpool, encode_opaque_jpeg_rgb, into_flatten_to_rgb, is_baseline_jpeg,
    },
    ion::{IonValue, SID_NAME, SID_VERSION, SymbolTable},
    kfx::{
        EntityPayload, KfxContainer, KfxEntity, ValidationSummary, fragment_order,
        make_container_id,
    },
    kfx_comic::ComicKfxOptions,
    kfx_extras::{
        IllustratedTrigger, ListStyleKind, TableMetrics, append_text_flow_ion,
        build_illustrated_page_templates, gradient_to_ion, illustrated_layout_feature_entry,
        list_style_from_html_type, list_style_kfx_symbol,
    },
    kvg::{
        KvgDrawing, MathMlBlock, PathBundleBuilder, compile_mathml_dom, compile_svg_dom,
        kvg_drawing_to_ion, mathml_to_ion,
    },
    sidecars::{KindleSidecarBundle, generate_sidecar_bundle},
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
const SID_RAW_FONT: u32 = 418;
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
    colspan: u16,
    rowspan: u16,
    first_line_small_caps: bool,
    is_inline: bool,
    rich: RichCssProps,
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
            && self.rich.text_color.is_none()
            && self.rich.bg_color.is_none()
            && self.rich.font_family_custom.is_none()
            && self.rich.small_caps.is_none()
            && self.rich.text_transform_sid.is_none()
            && self.rich.letterspacing_milli_em.is_none()
            && self.rich.direction_sid.is_none()
            && self.rich.bidi_unicode_sid.is_none()
            && self.rich.text_combine_upright.is_none()
            && self.rich.text_emphasis_style_sid.is_none()
            && self.rich.text_shadow.is_none()
            && self.rich.text_flow.is_empty()
    }

    fn to_ion(&self, self_sid: u32) -> IonValue {
        let mut fields = Vec::new();
        let dec_milli = |m: i32| IonValue::dec_from_f64(m as f64 / 1000.0);
        let dec_pt_x10 = |p: u16| IonValue::dec_from_f64(p as f64 / 10.0);
        let measure = |val: IonValue, unit_sid: u32| {
            IonValue::Struct(vec![(307, val), (306, IonValue::Symbol(unit_sid))])
        };

        if self.font_family_mono {
            fields.push((11, IonValue::String("monospace".into())));
        } else if let Some(ref fam) = self.rich.font_family_custom {
            fields.push((11, IonValue::String(fam.clone())));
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
        if let Some(c) = self.rich.text_color {
            fields.push((19, IonValue::Int(c as i128)));
        }
        if let Some(bg) = self.rich.bg_color {
            if self.is_inline || (self.font_size_milli == 0 && self.line_height_milli == 0) {
                fields.push((21, IonValue::Int(bg as i128))); // inline text_background_color
                if let Some(op) = self.rich.bg_opacity_pct {
                    fields.push((22, IonValue::dec_from_f64(op as f64 / 100.0)));
                }
            } else {
                fields.push((70, IonValue::Int(bg as i128))); // block fill_color
                if let Some(op) = self.rich.bg_opacity_pct {
                    fields.push((72, IonValue::dec_from_f64(op as f64 / 100.0)));
                }
            }
        }
        if let Some(ref grad) = self.rich.bg_gradient {
            fields.push((71, gradient_to_ion(grad)));
        }
        if self.underline {
            fields.push((23, IonValue::Symbol(328)));
        }
        if self.strikethrough {
            fields.push((27, IonValue::Symbol(328)));
        }
        if let Some(ls) = self.rich.letterspacing_milli_em {
            fields.push((32, measure(dec_milli(ls), 308)));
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
        if let Some(tt) = self.rich.text_transform_sid {
            fields.push((41, IonValue::Symbol(tt)));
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
        if let Some([pt, pr, pb, pl]) = self.rich.padding_pt_x10 {
            if pt > 0 {
                fields.push((52, measure(dec_pt_x10(pt), 318)));
            }
            if pl > 0 {
                fields.push((53, measure(dec_pt_x10(pl), 318)));
            }
            if pb > 0 {
                fields.push((54, measure(dec_pt_x10(pb), 318)));
            }
            if pr > 0 {
                fields.push((55, measure(dec_pt_x10(pr), 318)));
            }
        }
        if self.width_pct > 0 {
            fields.push((56, measure(IonValue::dec_int(self.width_pct as i128), 314)));
        }
        // Borders ($83/$88/$93 all-sides + per-side $84-$97)
        if let Some(b) = self.rich.border_all {
            if let Some(c) = b.color {
                fields.push((83, IonValue::Int(c as i128)));
            }
            if b.style_sid != 0 {
                fields.push((88, IonValue::Symbol(b.style_sid)));
            }
            if b.width_pt_x10 > 0 {
                fields.push((93, measure(dec_pt_x10(b.width_pt_x10), 318)));
            }
        }
        for (spec_opt, c_sid, s_sid, w_sid) in [
            (self.rich.border_top, 84u32, 89u32, 94u32),
            (self.rich.border_left, 85, 90, 95),
            (self.rich.border_bottom, 86, 91, 96),
            (self.rich.border_right, 87, 92, 97),
        ] {
            if let Some(b) = spec_opt {
                if let Some(c) = b.color {
                    fields.push((c_sid, IonValue::Int(c as i128)));
                }
                if b.style_sid != 0 {
                    fields.push((s_sid, IonValue::Symbol(b.style_sid)));
                }
                if b.width_pt_x10 > 0 {
                    fields.push((w_sid, measure(dec_pt_x10(b.width_pt_x10), 318)));
                }
            }
        }
        if let Some(r) = self.rich.border_radius_pt_x10
            && r > 0
        {
            for sid in [459u32, 460, 461, 462] {
                fields.push((sid, measure(dec_pt_x10(r), 318)));
            }
        }
        // Drop caps, hyphens, hanging punctuation, ligatures, kerning
        if let Some(lines) = self.rich.dropcap_lines
            && lines >= 2
        {
            fields.push((125, IonValue::Int(lines as i128)));
            fields.push((
                126,
                IonValue::Int(self.rich.dropcap_chars.unwrap_or(1).max(1) as i128),
            ));
        }
        if let Some(h) = self.rich.hyphens {
            fields.push((127, IonValue::Symbol(if h { 383 } else { 349 })));
        }
        if let Some(hp) = self.rich.hang_punctuation {
            fields.push((511, IonValue::Bool(hp)));
        }
        if let Some(lig) = self.rich.ligatures {
            fields.push((562, IonValue::Bool(lig)));
        }
        if let Some(kern) = self.rich.kerning {
            fields.push((563, IonValue::Bool(kern)));
        }
        // Page breaks & keep-together
        if let Some(ba) = self.rich.break_after {
            fields.push((133, IonValue::Symbol(ba)));
            fields.push((788, IonValue::Symbol(ba)));
        }
        if let Some(bb) = self.rich.break_before {
            fields.push((134, IonValue::Symbol(bb)));
            fields.push((789, IonValue::Symbol(bb)));
        }
        if let Some(bi) = self.rich.break_inside {
            fields.push((135, IonValue::Symbol(bi)));
        }
        if self.rich.keep_lines_together == Some(true) {
            fields.push((785, IonValue::Bool(true)));
        }
        // Floats & clear
        if let Some(fl) = self.rich.float_sid {
            fields.push((140, IonValue::Symbol(fl)));
        }
        if let Some(cl) = self.rich.clear_sid {
            fields.push((628, IonValue::Symbol(cl)));
        }
        // Table cell spans & alignment
        if self.colspan > 1 {
            fields.push((148, IonValue::Int(self.colspan as i128)));
        }
        if self.rowspan > 1 {
            fields.push((149, IonValue::Int(self.rowspan as i128)));
        }
        if let Some(va) = self.rich.vertical_align_sid {
            fields.push((633, IonValue::Symbol(va)));
        }
        // Shadows ($496 shadows / $497 text_shadows)
        if let Some(sh) = self.rich.box_shadow {
            fields.push((
                496,
                IonValue::List(vec![IonValue::Struct(vec![
                    (70, IonValue::Int(sh.color as i128)),
                    (
                        499,
                        measure(
                            IonValue::dec_from_f64(sh.offset_x_pt_x10 as f64 / 10.0),
                            318,
                        ),
                    ),
                    (
                        500,
                        measure(
                            IonValue::dec_from_f64(sh.offset_y_pt_x10 as f64 / 10.0),
                            318,
                        ),
                    ),
                    (501, measure(dec_pt_x10(sh.blur_pt_x10), 318)),
                ])]),
            ));
        }
        if let Some(sh) = self.rich.text_shadow {
            fields.push((
                497,
                IonValue::List(vec![IonValue::Struct(vec![
                    (70, IonValue::Int(sh.color as i128)),
                    (
                        499,
                        measure(
                            IonValue::dec_from_f64(sh.offset_x_pt_x10 as f64 / 10.0),
                            318,
                        ),
                    ),
                    (
                        500,
                        measure(
                            IonValue::dec_from_f64(sh.offset_y_pt_x10 as f64 / 10.0),
                            318,
                        ),
                    ),
                    (501, measure(dec_pt_x10(sh.blur_pt_x10), 318)),
                ])]),
            ));
        }
        // Small caps & glyph transform ($583 -> $369 small_caps / $561 all_small_caps)
        match self.rich.small_caps {
            Some(1) => fields.push((583, IonValue::Symbol(369))),
            Some(2) => fields.push((583, IonValue::Symbol(561))),
            _ => {}
        }
        // First-line styling ($622/$623)
        if self.first_line_small_caps {
            fields.push((
                622,
                IonValue::Struct(vec![(623, IonValue::Int(1)), (583, IonValue::Symbol(369))]),
            ));
        }
        // Writing mode, BiDi, tate-chu-yoko & text emphasis
        if let Some(wm) = self.rich.writing_mode_sid {
            fields.push((560, IonValue::Symbol(wm)));
        }
        if let Some(bu) = self.rich.bidi_unicode_sid {
            fields.push((674, IonValue::Symbol(bu)));
        }
        if let Some(bd) = self.rich.direction_sid {
            fields.push((682, IonValue::Symbol(bd)));
        }
        if self.rich.text_combine_upright == Some(true) {
            fields.push((707, IonValue::Symbol(383)));
        }
        if let Some(es) = self.rich.text_emphasis_style_sid {
            fields.push((717, IonValue::Symbol(es)));
        }
        if let Some(ec) = self.rich.text_emphasis_color {
            fields.push((718, IonValue::Int(ec as i128)));
        }
        // List style position ($551)
        if let Some(lp) = self.rich.list_style_position_sid {
            fields.push((551, IonValue::Symbol(lp)));
        }
        // Overlines, white-space, word-break, text-overflow, line-break
        append_text_flow_ion(&self.rich.text_flow, &mut fields);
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
    line_height_milli: Option<i32>,
    first_line_small_caps: bool,
    rich: RichCssProps,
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
        if other.line_height_milli.is_some() {
            self.line_height_milli = other.line_height_milli;
        }
        if other.first_line_small_caps {
            self.first_line_small_caps = true;
        }
        merge_rich_css(&mut self.rich, &other.rich);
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
                if sel.is_empty() || sel.contains(' ') || sel.contains('>') {
                    continue;
                }
                // Handle ::first-letter drop caps and ::first-line small-caps rules
                if let Some((base_sel, pseudo)) = sel.split_once(':') {
                    let pseudo_clean = pseudo.trim_start_matches(':').to_ascii_lowercase();
                    let base_sel = base_sel.trim();
                    let mut pseudo_props = CssProps::default();
                    if pseudo_clean == "first-letter"
                        && (props.rich.float_sid.is_some()
                            || props.font_size_milli.is_some_and(|fs| fs >= 1500))
                    {
                        pseudo_props.rich.dropcap_lines = Some(3);
                        pseudo_props.rich.dropcap_chars = Some(1);
                    } else if pseudo_clean == "first-line" && props.rich.small_caps.is_some() {
                        pseudo_props.first_line_small_caps = true;
                    } else {
                        continue;
                    }
                    if let Some(id) = base_sel.strip_prefix('#') {
                        self.by_id
                            .entry(id.to_owned())
                            .or_default()
                            .merge(&pseudo_props);
                    } else if let Some(cls) = base_sel.strip_prefix('.') {
                        self.by_class
                            .entry(cls.to_owned())
                            .or_default()
                            .merge(&pseudo_props);
                    } else if let Some((tag, cls)) = base_sel.split_once('.') {
                        self.by_tag_class
                            .entry((tag.to_ascii_lowercase(), cls.to_owned()))
                            .or_default()
                            .merge(&pseudo_props);
                    } else if !base_sel.is_empty() {
                        self.by_tag
                            .entry(base_sel.to_ascii_lowercase())
                            .or_default()
                            .merge(&pseudo_props);
                    }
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
    let mut props = CssProps {
        rich: parse_rich_css_declarations(decl),
        ..Default::default()
    };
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
            "line-height" => {
                if let Some(lh) = parse_css_line_height(&val) {
                    props.line_height_milli = Some((lh.clamp(0.8, 3.0) * 1000.0).round() as i32);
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

fn parse_css_line_height(val: &str) -> Option<f64> {
    let v = val.trim();
    if v.is_empty() || v.eq_ignore_ascii_case("normal") {
        return None;
    }
    if let Some(s) = v.strip_suffix('%') {
        return s.trim().parse::<f64>().ok().map(|p| p / 100.0);
    }
    if let Some(em) = parse_css_em(v) {
        return (em > 0.0).then_some(em);
    }
    v.parse::<f64>().ok().filter(|&n| n.is_finite() && n > 0.0)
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
    is_note_ref: bool,
    ruby_text: Option<String>,
}

#[derive(Clone, Debug)]
struct TextBlock {
    eid: i64,
    text: String,
    style: StyleKey,
    heading_level: Option<u8>,
    spans: Vec<InlineSpan>,
    footnote_role: Option<FootnoteRole>,
    is_sidebar: bool,
    is_caption: bool,
}

#[derive(Clone, Debug)]
struct TableCellData {
    cell_eid: i64,
    is_header: bool,
    colspan: u16,
    rowspan: u16,
    cell_style: StyleKey,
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
        pan_zoom: bool,
    },
    Kvg {
        eid: i64,
        drawing: KvgDrawing,
        style: StyleKey,
    },
    Math {
        eid: i64,
        seg_eid: i64,
        kvg_eid: i64,
        block: MathMlBlock,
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
        list_style_kind: Option<ListStyleKind>,
        style: StyleKey,
        items: Vec<ListItemData>,
    },
    Table {
        eid: i64,
        caption: Option<Box<TextBlock>>,
        border_collapse: bool,
        metrics: TableMetrics,
        header_eid: Option<i64>,
        header_rows: Vec<TableRowData>,
        body_eid: Option<i64>,
        body_rows: Vec<TableRowData>,
        style: Box<StyleKey>,
    },
}

struct ChapterSection {
    sec_name: String,
    story_name: String,
    template_eid: i64,
    cover_dims: Option<(u32, u32)>,
    items: Vec<StoryItem>,
    used_resources: BTreeSet<String>,
    illustrated_triggers: Vec<IllustratedTrigger>,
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

#[derive(Clone, Copy, Debug, Default)]
pub struct EpubCompileOverrides<'a> {
    pub series: Option<&'a str>,
    pub series_index: Option<&'a str>,
    pub custom_cover_jpeg: Option<&'a [u8]>,
    pub auto_generate_cover: bool,
    pub override_css: Option<&'a str>,
    pub auto_drop_caps: bool,
}

#[allow(dead_code, clippy::too_many_arguments)]
pub fn compile_epub_to_kfx_with_sidecars<F>(
    epub_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    progress: F,
) -> Result<(ValidationSummary, KindleSidecarBundle)>
where
    F: FnMut(&str, f32),
{
    compile_epub_to_kfx_with_overrides(
        epub_path,
        output,
        title,
        author,
        identity,
        asin,
        &EpubCompileOverrides::default(),
        progress,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compile_epub_to_kfx_with_overrides<F>(
    epub_path: &Path,
    output: &Path,
    title: &str,
    author: &str,
    identity: &str,
    asin: Option<&str>,
    overrides: &EpubCompileOverrides<'_>,
    mut progress: F,
) -> Result<(ValidationSummary, KindleSidecarBundle)>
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

    // Auto-route native Kindle Dictionary EPUBs
    if is_dictionary_epub_opf(&opf_doc) {
        drop(archive);
        let summary = compile_dictionary_epub_to_kfx(
            epub_path, output, title, author, identity, asin, progress,
        )?;
        return Ok((summary, KindleSidecarBundle::default()));
    }

    // Parse rich OPF metadata (publisher, description, issue_date, illustrator, pronunciations, series, fixed-layout)
    let mut rich_meta = parse_opf_rich_metadata(&opf_doc);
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

    // Auto-route Fixed-Layout / Pre-paginated EPUBs (with Region Magnification, spreads & dual reading orders)
    if rich_meta.is_fixed_layout || is_fixed_layout_epub_opf(&opf_doc) {
        drop(archive);
        let summary = compile_fixed_layout_epub_to_kfx(
            epub_path,
            output,
            title,
            author,
            identity,
            asin,
            &ComicKfxOptions::default(),
            progress,
        )?;
        return Ok((summary, KindleSidecarBundle::default()));
    }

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
                spine_files.push(path.clone());
            }
        }
    }
    if spine_files.is_empty() {
        bail!("Invalid EPUB: spine contains no readable chapters.");
    }

    // Parse TOC, real page numbers (page-list), full landmarks, LOI & LOT
    progress("Reading metadata, TOC, page list & landmarks", 0.06);
    let toc_entries = parse_toc(&mut archive, nav_href.as_deref(), ncx_href.as_deref());
    let page_list = parse_page_list(&mut archive, nav_href.as_deref(), ncx_href.as_deref());
    let landmarks = parse_landmarks(&mut archive, nav_href.as_deref(), &opf_doc, &opf_path);
    let nav_loi = parse_nav_list_entries(&mut archive, nav_href.as_deref(), "loi");
    let nav_lot = parse_nav_list_entries(&mut archive, nav_href.as_deref(), "lot");

    let mut cover_raw_bytes = if let Some(custom) = overrides.custom_cover_jpeg
        && !custom.is_empty()
    {
        Some(custom.to_vec())
    } else {
        cover_zip_path
            .as_deref()
            .and_then(|p| read_zip_entry(&mut archive, p))
    };
    let mut using_override_cover = overrides.custom_cover_jpeg.is_some_and(|b| !b.is_empty());
    if cover_raw_bytes.is_none() && overrides.auto_generate_cover {
        let badge = rich_meta.series_name.as_deref().map(|s| {
            if let Some(ref pos) = rich_meta.series_position {
                format!("{s} · #{pos}")
            } else {
                s.to_owned()
            }
        });
        if let Ok(generated) =
            crate::engine::covers::generate_typographic_cover_jpeg(title, author, badge.as_deref())
        {
            cover_raw_bytes = Some(generated);
            using_override_cover = true;
        }
    }

    // Build sections, images, targets, headings, KVG paths, fonts, and chapter text
    let mut spool = MediaSpool::new(output.with_extension("media.spool"));
    let mut builder = EpubBuilder::new(&mut archive, &mut spool);

    // Optional cover section (c0)
    let mut cover_res_name: Option<String> = None;
    let mut cover_template_eid: Option<i64> = None;
    let registered_cover = if using_override_cover {
        cover_raw_bytes
            .as_deref()
            .and_then(|raw| builder.register_raw_image("__custom_cover__.jpg", raw.to_vec()))
    } else {
        cover_zip_path
            .as_deref()
            .and_then(|cov_path| builder.register_image(cov_path))
    };
    if let Some((res_name, w, h)) = registered_cover {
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
                pan_zoom: false,
            }],
            used_resources: used,
            illustrated_triggers: Vec::new(),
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
                0.10 + 0.62 * (idx as f32 / total_chapters as f32),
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

        // Load linked + inline CSS and collect @font-face declarations
        let mut sheet = CssSheet::default();
        collect_css(
            &dom.document,
            doc_path,
            builder.archive,
            &mut sheet,
            &mut builder.font_specs,
        );
        if let Some(extra_css) = overrides.override_css
            && !extra_css.trim().is_empty()
        {
            sheet.parse_css(extra_css);
        }

        // Parse DOM body into StoryItems
        let mut doc_state = DocWalkState {
            doc_path: doc_path.clone(),
            sheet: &sheet,
            builder: &mut builder,
            items: Vec::new(),
            used_resources: BTreeSet::new(),
            illustrated_triggers: Vec::new(),
            pending_illustrated_bg: None,
            first_eid: None,
            pending_ids: Vec::new(),
            plain_text_buf: String::new(),
            chapter_heading: None,
            auto_drop_caps: overrides.auto_drop_caps,
            just_saw_heading: false,
        };
        walk_dom_blocks(&dom.document, &mut doc_state, BlockContext::default());

        let items = doc_state.items;
        let used_resources = doc_state.used_resources;
        let illustrated_triggers = doc_state.illustrated_triggers;
        let first_eid = doc_state.first_eid;
        let plain_text = doc_state.plain_text_buf;
        let ch_title = doc_state
            .chapter_heading
            .unwrap_or_else(|| format!("Chapter {done}"));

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

        if !plain_text.trim().is_empty() {
            builder.chapter_plain_texts.push((ch_title, plain_text));
        }

        let tpl_eid = builder.alloc_eid();
        let target_eid = first_eid.unwrap_or(tpl_eid);
        builder
            .targets
            .entry((doc_path.clone(), None))
            .or_insert(target_eid);

        let sec_idx = builder.sections.len();
        if !illustrated_triggers.is_empty() {
            builder.has_illustrated_layout = true;
        }
        builder.sections.push(ChapterSection {
            sec_name: format!("c{sec_idx}"),
            story_name: format!("l{sec_idx}"),
            template_eid: tpl_eid,
            cover_dims: None,
            items,
            used_resources,
            illustrated_triggers,
        });
    }

    if builder.sections.is_empty() {
        bail!("This EPUB contains no readable text or images.");
    }

    // Load verified embedded TTF/OTF publisher fonts referenced by @font-face
    progress("Loading embedded publisher fonts", 0.74);
    let embedded_fonts = load_embedded_fonts(builder.archive, &builder.font_specs);

    // Compute effective ASIN / CDE matching the KFX container for USB sidecars
    let id_uuid = Uuid::parse_str(identity).unwrap_or_else(|_| Uuid::new_v4());
    let synthetic_id = id_uuid.simple().to_string().to_uppercase();
    let real_asin = asin.and_then(crate::engine::metadata::normalize_asin);
    let (eff_asin, eff_cde) = match real_asin {
        Some(real) => (real, "EBOK"),
        None => (synthetic_id, "PDOC"),
    };

    // Build Kindle USB sidecars (X-Ray .asc, Word Wise .kll, lockscreen cover thumbnail)
    progress("Generating X-Ray, Word Wise & cover sidecars", 0.78);
    let sidecars = generate_sidecar_bundle(
        "book",
        &eff_asin,
        eff_cde,
        cover_raw_bytes.as_deref(),
        &builder.chapter_plain_texts,
    );
    // Free chapter plain texts before building the KFX Ion AST to keep peak RAM tight.
    builder.chapter_plain_texts.clear();
    builder.chapter_plain_texts.shrink_to_fit();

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
        0.84,
    );

    // Assemble final CONT v2 KFX container
    builder.spool.flush()?;
    let mut container = build_reflowable_container(
        builder,
        &toc_entries,
        &page_list,
        &landmarks,
        &nav_loi,
        &nav_lot,
        embedded_fonts,
        &spine_files,
        &rich_meta,
        cover_res_name.as_deref(),
        cover_template_eid,
        title,
        author,
        &language,
        rtl,
        identity,
        asin,
    );

    progress("Streaming KFX file to disk", 0.91);
    let (expected_len, payload_sha1) = container.write_to_file(output)?;
    drop(container);
    drop(spool);
    progress("Reflowable KFX ready", 1.0);
    Ok((
        ValidationSummary {
            content_hash: payload_sha1,
            bytes: expected_len,
            pages: 0,
        },
        sidecars,
    ))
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
    path_bundle: PathBundleBuilder,
    font_specs: Vec<FontFaceSpec>,
    figure_entries: Vec<(String, i64)>,
    table_entries: Vec<(String, i64)>,
    chapter_plain_texts: Vec<(String, String)>,
    has_vertical_writing: bool,
    has_horizontal_writing: bool,
    has_mathml: bool,
    has_ruby: bool,
    has_footnotes: bool,
    has_illustrated_layout: bool,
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
            path_bundle: PathBundleBuilder::default(),
            font_specs: Vec::new(),
            figure_entries: Vec::new(),
            table_entries: Vec::new(),
            chapter_plain_texts: Vec::new(),
            has_vertical_writing: false,
            has_horizontal_writing: false,
            has_mathml: false,
            has_ruby: false,
            has_footnotes: false,
            has_illustrated_layout: false,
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
        self.register_raw_image(zip_path, raw)
    }

    fn register_raw_image(&mut self, key: &str, raw: Vec<u8>) -> Option<(String, u32, u32)> {
        if let Some(existing) = self.image_by_path.get(key) {
            return Some(existing.clone());
        }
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
        let (w, h, bytes) = if can_passthrough {
            drop(decoder);
            (orig_w, orig_h, raw)
        } else {
            let mut decoded = image::DynamicImage::from_decoder(decoder).ok()?;
            if orientation != image::metadata::Orientation::NoTransforms {
                decoded.apply_orientation(orientation);
            }
            let (w, h) = (decoded.width(), decoded.height());
            let rgb = into_flatten_to_rgb(decoded);
            let encoded = encode_opaque_jpeg_rgb(&rgb, 90).ok()?;
            (w, h, encoded)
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
        self.image_by_path.insert(key.to_owned(), info.clone());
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
    footnote_role: Option<FootnoteRole>,
    in_sidebar: bool,
    in_figure: bool,
    dir_sid: Option<u32>,
}

struct DocWalkState<'a, 'b> {
    doc_path: String,
    sheet: &'a CssSheet,
    builder: &'a mut EpubBuilder<'b>,
    items: Vec<StoryItem>,
    used_resources: BTreeSet<String>,
    illustrated_triggers: Vec<IllustratedTrigger>,
    pending_illustrated_bg: Option<(String, u32, u32)>,
    first_eid: Option<i64>,
    pending_ids: Vec<String>,
    plain_text_buf: String,
    chapter_heading: Option<String>,
    auto_drop_caps: bool,
    just_saw_heading: bool,
}

impl<'a, 'b> DocWalkState<'a, 'b> {
    fn record_eid(&mut self, eid: i64, local_id: Option<&str>) {
        if self.first_eid.is_none() {
            self.first_eid = Some(eid);
        }
        if let Some((res_name, width, height)) = self.pending_illustrated_bg.take() {
            self.illustrated_triggers.push(IllustratedTrigger {
                anchor_eid: eid,
                res_name,
                width,
                height,
            });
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

    fn note_plain_text(&mut self, text: &str, heading_level: Option<u8>) {
        if heading_level.is_some() && self.chapter_heading.is_none() && !text.trim().is_empty() {
            self.chapter_heading = Some(text.trim().chars().take(80).collect());
        }
        // Keep sidecar text extraction fast & bounded (~120 KB per chapter is plenty for X-Ray/Word Wise)
        if self.plain_text_buf.len() < 120_000 {
            if !self.plain_text_buf.is_empty() {
                self.plain_text_buf.push('\n');
            }
            self.plain_text_buf.push_str(text);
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
    font_specs: &mut Vec<FontFaceSpec>,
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
                    let css_text = String::from_utf8_lossy(&bytes);
                    font_specs.extend(extract_font_face_declarations(&css_text, &css_path));
                    sheet.parse_css(&css_text);
                }
            }
            return;
        }
        if tag == "style" {
            let mut css = String::new();
            collect_plain_text(node, &mut css);
            font_specs.extend(extract_font_face_declarations(&css, doc_path));
            sheet.parse_css(&css);
            return;
        }
    }
    for child in node.children.borrow().iter() {
        collect_css(child, doc_path, archive, sheet, font_specs);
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
            | "math"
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
        kvgs: Vec::new(),
        maths: Vec::new(),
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
        acc.text, acc.spans, acc.images, acc.kvgs, acc.maths, state, css, ctx, None, false, false,
        id,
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
            let mut classes: Vec<&str> = class_attr.split_whitespace().collect();
            let auto_lead_candidate = tag == "p"
                && state.auto_drop_caps
                && state.just_saw_heading
                && !ctx.in_blockquote
                && !ctx.in_figure
                && !ctx.in_sidebar
                && ctx.footnote_role.is_none()
                && ctx.list_depth == 0;
            if auto_lead_candidate && !classes.contains(&"chapter-lead") {
                classes.push("chapter-lead");
            }
            let inline_style = elem_attr(node, "style");
            let epub_type = elem_attr(node, "epub:type").or_else(|| elem_attr(node, "type"));
            let role = elem_attr(node, "role");
            let mut css =
                state
                    .sheet
                    .resolve(&tag, &classes, id.as_deref(), inline_style.as_deref());
            if css.display_none {
                return;
            }

            // Inherit HTML dir="rtl" / "ltr"
            let mut local_ctx = ctx.clone();
            if let Some(dir) = elem_attr(node, "dir") {
                let d = dir.trim().to_ascii_lowercase();
                if d == "rtl" {
                    local_ctx.dir_sid = Some(375);
                    css.rich.direction_sid = Some(375);
                } else if d == "ltr" {
                    local_ctx.dir_sid = Some(376);
                    css.rich.direction_sid = Some(376);
                }
            }

            // Track writing modes for $585 language / mixed writing features
            if let Some(wm) = css.rich.writing_mode_sid {
                if wm == 558 || wm == 559 {
                    state.builder.has_vertical_writing = true;
                } else if wm == 557 {
                    state.builder.has_horizontal_writing = true;
                }
            }

            // Check for Illustrated Layout background trigger attribute (`data-kindle-bg="..."`)
            if let Some(bg_href) = elem_attr(node, "data-kindle-bg")
                .or_else(|| elem_attr(node, "data-bg-image"))
                .filter(|s| !s.trim().is_empty())
            {
                let resolved = resolve_zip_relative(&state.doc_path, bg_href.trim());
                if let Some((res_name, w, h)) = state.builder.register_image(&resolved) {
                    state.used_resources.insert(res_name.clone());
                    state.pending_illustrated_bg = Some((res_name, w, h));
                }
            }

            // Classify sidebar / footnote target containers
            let is_sidebar_attr = epub_type
                .as_deref()
                .is_some_and(|t| t.to_ascii_lowercase().contains("sidebar"))
                || role
                    .as_deref()
                    .is_some_and(|r| r.eq_ignore_ascii_case("complementary"))
                || classes
                    .iter()
                    .any(|c| c.to_ascii_lowercase().contains("sidebar"));
            if is_sidebar_attr {
                local_ctx.in_sidebar = true;
            } else if local_ctx.footnote_role.is_none()
                && let Some(fn_role) = classify_footnote_target(
                    &tag,
                    epub_type.as_deref(),
                    role.as_deref(),
                    &classes,
                    id.as_deref(),
                )
            {
                local_ctx.footnote_role = Some(fn_role);
                state.builder.has_footnotes = true;
            }

            match tag.as_str() {
                "html" | "body" | "main" | "article" | "section" | "header" | "footer"
                | "aside" | "figure" | "nav" | "div" | "dl" => {
                    if let Some(id_val) = id {
                        state.pending_ids.push(id_val);
                    }
                    let mut child_ctx = local_ctx;
                    if tag == "figure" {
                        child_ctx.in_figure = true;
                    }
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
                    state.just_saw_heading = false;
                    if let Some(id_val) = id {
                        state.pending_ids.push(id_val);
                    }
                    let mut child_ctx = local_ctx;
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
                    let before_len = state.items.len();
                    emit_text_block(
                        node,
                        state,
                        &css,
                        &local_ctx,
                        Some(level),
                        false,
                        false,
                        id.as_deref(),
                    );
                    if state.items.len() > before_len {
                        state.just_saw_heading = level <= 2;
                    }
                }
                "figcaption" => {
                    let prev_img_eid = state.items.last().and_then(|item| match item {
                        StoryItem::Image { eid, .. } | StoryItem::Kvg { eid, .. } => Some(*eid),
                        _ => None,
                    });
                    let mut cap_text = String::new();
                    collect_plain_text(node, &mut cap_text);
                    let clean_cap = collapse_ws(&cap_text);
                    emit_text_block(
                        node,
                        state,
                        &css,
                        &local_ctx,
                        None,
                        false,
                        true,
                        id.as_deref(),
                    );
                    if !clean_cap.is_empty() {
                        let target = prev_img_eid.or_else(|| {
                            state.items.last().and_then(|i| match i {
                                StoryItem::Text(tb) => Some(tb.eid),
                                _ => None,
                            })
                        });
                        if let Some(target_eid) = target {
                            state.builder.figure_entries.push((clean_cap, target_eid));
                        }
                    }
                }
                "p" | "dt" | "dd" => {
                    let before_len = state.items.len();
                    emit_text_block(
                        node,
                        state,
                        &css,
                        &local_ctx,
                        None,
                        false,
                        false,
                        id.as_deref(),
                    );
                    if state.items.len() > before_len {
                        state.just_saw_heading = false;
                    }
                }
                "pre" => {
                    state.just_saw_heading = false;
                    emit_text_block(
                        node,
                        state,
                        &css,
                        &local_ctx,
                        None,
                        true,
                        false,
                        id.as_deref(),
                    );
                }
                "hr" => {
                    let eid = state.builder.alloc_eid();
                    state.record_eid(eid, id.as_deref());
                    state.items.push(StoryItem::Hr {
                        eid,
                        style: StyleKey {
                            margin_top_milli: 833,
                            margin_bottom_milli: 833,
                            rich: css.rich,
                            ..Default::default()
                        },
                    });
                }
                "ul" | "ol" => {
                    let ordered = tag == "ol";
                    let list_style_kind = css.rich.list_style_type.or_else(|| {
                        if ordered {
                            elem_attr(node, "type")
                                .as_deref()
                                .and_then(list_style_from_html_type)
                        } else {
                            None
                        }
                    });
                    let list_eid = state.builder.alloc_eid();
                    let mut list_items = Vec::new();
                    let mut li_ctx = local_ctx.clone();
                    li_ctx.list_depth = local_ctx.list_depth + 1;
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
                            depth: local_ctx.list_depth,
                            list_style_kind,
                            style: StyleKey {
                                font_size_milli: 1000,
                                line_height_milli: 1000,
                                margin_top_milli: if local_ctx.list_depth == 0 { 833 } else { 0 },
                                margin_bottom_milli: if local_ctx.list_depth == 0 {
                                    833
                                } else {
                                    0
                                },
                                rich: css.rich,
                                ..Default::default()
                            },
                            items: list_items,
                        });
                    }
                }
                "img" => {
                    if let Some(src) = elem_attr(node, "src") {
                        let alt = elem_attr(node, "alt").unwrap_or_default();
                        emit_image(&src, &alt, id.as_deref(), &css, state);
                    }
                }
                "svg" => {
                    if let Some(href) = find_svg_image_href(node) {
                        emit_image(&href, "", id.as_deref(), &css, state);
                    } else if let Some(drawing) =
                        compile_svg_dom(node, &mut state.builder.path_bundle)
                    {
                        emit_kvg_drawing(drawing, id.as_deref(), &css, state);
                    }
                }
                "math" => {
                    if let Some(block) = compile_mathml_dom(node, &mut state.builder.path_bundle) {
                        emit_mathml_block(block, id.as_deref(), &css, state);
                    }
                }
                "table" => {
                    emit_table(node, state, &css, id.as_deref());
                }
                _ => {
                    walk_mixed_children(node, state, &css, &local_ctx);
                }
            }
        }
        _ => {}
    }
}

fn emit_kvg_drawing(
    drawing: KvgDrawing,
    id: Option<&str>,
    css: &CssProps,
    state: &mut DocWalkState<'_, '_>,
) {
    let eid = state.builder.alloc_eid();
    state.record_eid(eid, id);
    let style = StyleKey {
        font_size_milli: 1000,
        line_height_milli: 1000,
        margin_top_milli: css.margin_top_milli.unwrap_or(417),
        margin_bottom_milli: css.margin_bottom_milli.unwrap_or(417),
        align: css.align.unwrap_or(3),
        rich: css.rich.clone(),
        ..Default::default()
    };
    state.items.push(StoryItem::Kvg {
        eid,
        drawing,
        style,
    });
}

fn emit_mathml_block(
    block: MathMlBlock,
    id: Option<&str>,
    css: &CssProps,
    state: &mut DocWalkState<'_, '_>,
) {
    state.builder.has_mathml = true;
    let eid = state.builder.alloc_eid();
    let seg_eid = state.builder.alloc_eid();
    let kvg_eid = state.builder.alloc_eid();
    state.record_eid(eid, id);
    let style = StyleKey {
        font_size_milli: 1000,
        line_height_milli: 1000,
        margin_top_milli: css.margin_top_milli.unwrap_or(417),
        margin_bottom_milli: css.margin_bottom_milli.unwrap_or(417),
        align: css.align.unwrap_or(if block.display_block { 3 } else { 0 }),
        rich: css.rich.clone(),
        ..Default::default()
    };
    state.items.push(StoryItem::Math {
        eid,
        seg_eid,
        kvg_eid,
        block,
        style,
    });
}

fn emit_table(
    node: &Handle,
    state: &mut DocWalkState<'_, '_>,
    table_css: &CssProps,
    id: Option<&str>,
) {
    let mut header_rows = Vec::new();
    let mut body_rows = Vec::new();
    let mut caption_block: Option<TextBlock> = None;
    for child in node.children.borrow().iter() {
        if elem_tag(child).as_deref() == Some("caption") && caption_block.is_none() {
            let (text, mut spans, _, _, _) = collect_inline(child, state, false);
            if !text.is_empty() {
                let mut cap_style = StyleKey {
                    font_size_milli: 920,
                    line_height_milli: 1000,
                    italic: true,
                    align: 3,
                    margin_bottom_milli: 300,
                    ..Default::default()
                };
                promote_full_block_span(&mut cap_style, &mut spans, &text);
                let cap_eid = state.builder.alloc_eid();
                state.record_eid(cap_eid, elem_attr(child, "id").as_deref());
                caption_block = Some(TextBlock {
                    eid: cap_eid,
                    text,
                    style: cap_style,
                    heading_level: None,
                    spans,
                    footnote_role: None,
                    is_sidebar: false,
                    is_caption: true,
                });
            }
        }
    }
    collect_table_rows(node, false, state, &mut header_rows, &mut body_rows);
    if header_rows.is_empty() && body_rows.is_empty() {
        return;
    }

    // Compute table complexity metrics ($821-$825)
    let mut metrics = TableMetrics::default();
    for row in header_rows.iter().chain(body_rows.iter()) {
        metrics.row_count += 1;
        let mut row_cols = 0usize;
        for cell in &row.cells {
            metrics.cell_count += 1;
            row_cols += cell.colspan.max(1) as usize;
            metrics.char_count += cell.block.text.chars().count();
        }
        metrics.col_count = metrics.col_count.max(row_cols);
    }

    let table_eid = state.builder.alloc_eid();
    state.record_eid(table_eid, id);
    if let Some(ref cap) = caption_block {
        state
            .builder
            .table_entries
            .push((cap.text.clone(), table_eid));
    }
    let header_eid = (!header_rows.is_empty()).then(|| state.builder.alloc_eid());
    let body_eid = (!body_rows.is_empty()).then(|| state.builder.alloc_eid());
    state.items.push(StoryItem::Table {
        eid: table_eid,
        caption: caption_block.map(Box::new),
        border_collapse: table_css.rich.border_collapse.unwrap_or(false),
        metrics,
        header_eid,
        header_rows,
        body_eid,
        body_rows,
        style: Box::new(StyleKey {
            font_size_milli: 1000,
            line_height_milli: 1000,
            margin_top_milli: table_css.margin_top_milli.unwrap_or(833),
            margin_bottom_milli: table_css.margin_bottom_milli.unwrap_or(833),
            rich: table_css.rich.clone(),
            ..Default::default()
        }),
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
                    let class_attr = elem_attr(cell_node, "class").unwrap_or_default();
                    let classes: Vec<&str> = class_attr.split_whitespace().collect();
                    let inline_style = elem_attr(cell_node, "style");
                    let cell_css = state.sheet.resolve(
                        &ctag,
                        &classes,
                        cell_id.as_deref(),
                        inline_style.as_deref(),
                    );
                    let colspan = elem_attr(cell_node, "colspan")
                        .and_then(|s| s.trim().parse::<u16>().ok())
                        .unwrap_or(1)
                        .clamp(1, 64);
                    let rowspan = elem_attr(cell_node, "rowspan")
                        .and_then(|s| s.trim().parse::<u16>().ok())
                        .unwrap_or(1)
                        .clamp(1, 64);

                    let (text, mut spans, _, _, _) = collect_inline(cell_node, state, false);
                    let mut style = StyleKey {
                        font_size_milli: 1000,
                        line_height_milli: 1000,
                        bold: if is_header { 2 } else { 0 },
                        align: cell_css.align.unwrap_or(0),
                        rich: RichCssProps {
                            text_color: cell_css.rich.text_color,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    promote_full_block_span(&mut style, &mut spans, &text);
                    let cell_style = StyleKey {
                        font_size_milli: 1000,
                        line_height_milli: 1000,
                        colspan,
                        rowspan,
                        rich: cell_css.rich,
                        ..Default::default()
                    };
                    let cell_eid = state.builder.alloc_eid();
                    let text_eid = state.builder.alloc_eid();
                    state.record_eid(text_eid, cell_id.as_deref());
                    cells.push(TableCellData {
                        cell_eid,
                        is_header,
                        colspan,
                        rowspan,
                        cell_style,
                        block: TextBlock {
                            eid: text_eid,
                            text,
                            style,
                            heading_level: None,
                            spans,
                            footnote_role: None,
                            is_sidebar: false,
                            is_caption: false,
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

fn emit_image(
    src: &str,
    alt: &str,
    id: Option<&str>,
    css: &CssProps,
    state: &mut DocWalkState<'_, '_>,
) {
    let resolved = resolve_zip_relative(&state.doc_path, src);
    let Some((res_name, w, h)) = state.builder.register_image(&resolved) else {
        return;
    };
    state.used_resources.insert(res_name.clone());
    let eid = state.builder.alloc_eid();
    state.record_eid(eid, id);
    let is_floated = css.rich.float_sid.is_some();
    state.items.push(StoryItem::Image {
        eid,
        res_name,
        alt: alt.to_owned(),
        style: StyleKey {
            font_size_milli: 1000,
            line_height_milli: 1000,
            width_pct: if is_floated { 45 } else { 100 },
            margin_top_milli: css.margin_top_milli.unwrap_or(417),
            margin_bottom_milli: css.margin_bottom_milli.unwrap_or(417),
            rich: css.rich.clone(),
            ..Default::default()
        },
        pan_zoom: w >= 400 || h >= 400,
    });
}

#[allow(clippy::too_many_arguments)]
fn emit_text_block(
    node: &Handle,
    state: &mut DocWalkState<'_, '_>,
    css: &CssProps,
    ctx: &BlockContext,
    heading_level: Option<u8>,
    preserve_ws: bool,
    is_caption: bool,
    id: Option<&str>,
) {
    let (text, spans, inline_images, inline_kvgs, inline_maths) =
        collect_inline(node, state, preserve_ws);
    emit_assembled_text_and_images(
        text,
        spans,
        inline_images,
        inline_kvgs,
        inline_maths,
        state,
        css,
        ctx,
        heading_level,
        preserve_ws,
        is_caption,
        id,
    );
}

fn promote_full_block_span(style: &mut StyleKey, spans: &mut Vec<InlineSpan>, text: &str) {
    if spans.len() != 1 {
        return;
    }
    let sp = &spans[0];
    if sp.href.is_some()
        || sp.is_note_ref
        || sp.ruby_text.is_some()
        || sp.offset != 0
        || sp.len != text.chars().count()
    {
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
    if inline.font_size_milli > 0 {
        style.font_size_milli = inline.font_size_milli;
    }
    merge_rich_css(&mut style.rich, &inline.rich);
    spans.clear();
}

#[allow(clippy::too_many_arguments)]
fn emit_assembled_text_and_images(
    text: String,
    mut spans: Vec<InlineSpan>,
    inline_images: Vec<InlineImage>,
    inline_kvgs: Vec<InlineKvg>,
    inline_maths: Vec<InlineMath>,
    state: &mut DocWalkState<'_, '_>,
    css: &CssProps,
    ctx: &BlockContext,
    heading_level: Option<u8>,
    preserve_ws: bool,
    is_caption: bool,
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
        } else if is_caption {
            style.italic = true;
            style.font_size_milli = 900;
            style.align = 3;
            style.margin_bottom_milli = 600;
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
        if let Some(lh) = css.line_height_milli {
            style.line_height_milli = lh;
        }
        if css.first_line_small_caps {
            style.first_line_small_caps = true;
        }
        merge_rich_css(&mut style.rich, &css.rich);
        if style.rich.direction_sid.is_none() {
            style.rich.direction_sid = ctx.dir_sid;
        }
        if heading_level.is_none() {
            promote_full_block_span(&mut style, &mut spans, &text);
        }

        let eid = state.builder.alloc_eid();
        state.record_eid(eid, id);
        state.note_plain_text(&text, heading_level);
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
            footnote_role: ctx.footnote_role,
            is_sidebar: ctx.in_sidebar,
            is_caption,
        }));
    }

    // Emit any images, vector SVGs, or MathML formulas embedded inside this paragraph/div/figure
    for (src, alt, img_id, img_css) in inline_images {
        emit_image(
            &src,
            &alt,
            img_id.as_deref().or(if !had_text { id } else { None }),
            &img_css,
            state,
        );
    }
    for (drawing, svg_id, svg_css) in inline_kvgs {
        emit_kvg_drawing(
            drawing,
            svg_id.as_deref().or(if !had_text { id } else { None }),
            &svg_css,
            state,
        );
    }
    for (block, math_id, math_css) in inline_maths {
        emit_mathml_block(
            block,
            math_id.as_deref().or(if !had_text { id } else { None }),
            &math_css,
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
    font_size_milli: Option<i32>,
    href: Option<String>,
    is_note_ref: bool,
    ruby_text: Option<String>,
    rich: RichCssProps,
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
            font_size_milli: self.font_size_milli.unwrap_or(0),
            is_inline: true,
            rich: self.rich.clone(),
            ..Default::default()
        };
        if self.baseline != 0 {
            sk.font_size_milli = self.font_size_milli.unwrap_or(833);
            sk.line_height_milli = 1000;
        }
        if sk.is_empty_inline() { None } else { Some(sk) }
    }
}

type InlineImage = (String, String, Option<String>, CssProps);
type InlineKvg = (KvgDrawing, Option<String>, CssProps);
type InlineMath = (MathMlBlock, Option<String>, CssProps);
type CollectedInline = (
    String,
    Vec<InlineSpan>,
    Vec<InlineImage>,
    Vec<InlineKvg>,
    Vec<InlineMath>,
);

struct InlineAccum {
    text: String,
    char_len: usize,
    spans: Vec<InlineSpan>,
    images: Vec<InlineImage>,
    kvgs: Vec<InlineKvg>,
    maths: Vec<InlineMath>,
    pending_space_fmt: Option<InlineFormat>,
    preserve_ws: bool,
}

impl InlineAccum {
    fn append_span(&mut self, offset: usize, len: usize, fmt: &InlineFormat) {
        let style = fmt.to_style_key();
        if len == 0 && fmt.ruby_text.is_none() {
            return;
        }
        if len == 0 || (style.is_none() && fmt.href.is_none() && fmt.ruby_text.is_none()) {
            return;
        }
        if fmt.ruby_text.is_none()
            && let Some(last) = self.spans.last_mut()
            && last.offset + last.len == offset
            && last.style == style
            && last.href == fmt.href
            && last.is_note_ref == fmt.is_note_ref
            && last.ruby_text.is_none()
        {
            last.len += len;
            return;
        }
        self.spans.push(InlineSpan {
            offset,
            len,
            style,
            href: fmt.href.clone(),
            is_note_ref: fmt.is_note_ref,
            ruby_text: fmt.ruby_text.clone(),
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
    state: &mut DocWalkState<'_, '_>,
    preserve_ws: bool,
) -> CollectedInline {
    let mut acc = InlineAccum {
        text: String::new(),
        char_len: 0,
        spans: Vec::new(),
        images: Vec::new(),
        kvgs: Vec::new(),
        maths: Vec::new(),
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
    (acc.text, acc.spans, acc.images, acc.kvgs, acc.maths)
}

fn walk_inline(
    node: &Handle,
    state: &mut DocWalkState<'_, '_>,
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
            if tag == "ruby" {
                let segs = parse_ruby_dom(node);
                for seg in segs {
                    if seg.base_text.is_empty() {
                        continue;
                    }
                    let mut rfmt = fmt.clone();
                    if !seg.ruby_text.is_empty() {
                        rfmt.ruby_text = Some(seg.ruby_text);
                        state.builder.has_ruby = true;
                    }
                    acc.push_str(&seg.base_text, &rfmt);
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

            if tag == "img" {
                if let Some(src) = elem_attr(node, "src") {
                    let alt = elem_attr(node, "alt").unwrap_or_default();
                    acc.images.push((src, alt, id, css));
                }
                return;
            }
            if tag == "svg" {
                if let Some(href) = find_svg_image_href(node) {
                    acc.images.push((href, String::new(), id, css));
                } else if let Some(drawing) = compile_svg_dom(node, &mut state.builder.path_bundle)
                {
                    acc.kvgs.push((drawing, id, css));
                }
                return;
            }
            if tag == "math" {
                if let Some(block) = compile_mathml_dom(node, &mut state.builder.path_bundle) {
                    state.builder.has_mathml = true;
                    acc.maths.push((block, id, css));
                }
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
                "bdi" => next.rich.bidi_unicode_sid = Some(676), // isolate
                "bdo" => {
                    next.rich.bidi_unicode_sid = Some(677); // override
                    if let Some(d) = elem_attr(node, "dir") {
                        if d.eq_ignore_ascii_case("rtl") {
                            next.rich.direction_sid = Some(375);
                        } else if d.eq_ignore_ascii_case("ltr") {
                            next.rich.direction_sid = Some(376);
                        }
                    }
                }
                "a" => {
                    if let Some(href) = elem_attr(node, "href") {
                        let trimmed = href.trim();
                        if !trimmed.is_empty() {
                            let epub_type =
                                elem_attr(node, "epub:type").or_else(|| elem_attr(node, "type"));
                            let role = elem_attr(node, "role");
                            let mut link_txt = String::new();
                            collect_plain_text(node, &mut link_txt);
                            if is_footnote_ref_link(
                                epub_type.as_deref(),
                                role.as_deref(),
                                &classes,
                                &link_txt,
                                trimmed,
                            ) {
                                next.is_note_ref = true;
                                state.builder.has_footnotes = true;
                            }
                            next.href = Some(resolve_link_href(&state.doc_path, trimmed));
                        }
                    }
                }
                _ => {}
            }
            if let Some(d) = elem_attr(node, "dir") {
                if d.eq_ignore_ascii_case("rtl") {
                    next.rich.direction_sid = Some(375);
                } else if d.eq_ignore_ascii_case("ltr") {
                    next.rich.direction_sid = Some(376);
                }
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
            if let Some(fs) = css.font_size_milli {
                next.font_size_milli = Some(fs);
            }
            merge_rich_css(&mut next.rich, &css.rich);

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

// ============================================================================
// Assemble Final Reflowable KFX Container
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn build_reflowable_container(
    builder: EpubBuilder<'_>,
    toc_entries: &[TocEntry],
    page_list: &[NavLinkEntry],
    landmarks: &[LandmarkEntry],
    nav_loi: &[NavLinkEntry],
    nav_lot: &[NavLinkEntry],
    embedded_fonts: Vec<EmbeddedFont>,
    spine_files: &[String],
    rich_meta: &RichEpubMetadata,
    cover_res_name: Option<&str>,
    cover_template_eid: Option<i64>,
    title: &str,
    author: &str,
    language: &str,
    rtl: bool,
    identity: &str,
    asin: Option<&str>,
) -> KfxContainer {
    let id_uuid = Uuid::parse_str(identity).unwrap_or_else(|_| Uuid::new_v4());
    let synthetic_id = id_uuid.simple().to_string().to_uppercase();
    let real_asin = asin.and_then(crate::engine::metadata::normalize_asin);
    let (effective_id, cde_content_type) = match real_asin {
        Some(real) => (real, "EBOK"),
        None => (synthetic_id, "PDOC"),
    };
    let container_id = make_container_id(&format!("epub:{identity}"));

    let mut symtab = SymbolTable::new();
    let mut entities: Vec<KfxEntity> = Vec::new();
    let mut next_eid = builder.next_eid;
    let mut alloc_extra_eid = || -> i64 {
        let e = next_eid;
        next_eid += 1;
        e
    };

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

    // Ruby ($756 ruby_content) accumulator
    let ruby_frag_sid = builder.has_ruby.then(|| symtab.intern("ruby_content_0"));
    let ruby_text_style_sid = builder.has_ruby.then(|| {
        intern_style(
            &mut symtab,
            &StyleKey {
                font_size_milli: 500,
                line_height_milli: 1000,
                ..Default::default()
            },
        )
    });
    let mut ruby_entries: Vec<IonValue> = Vec::new();

    // Shared KVG path bundle ($692)
    let path_bundle_sid = if !builder.path_bundle.is_empty() {
        let sid = symtab.intern("path_bundle_0");
        entities.push(KfxEntity {
            ftype: 692,
            fid: Some(sid),
            payload: EntityPayload::Ion(builder.path_bundle.to_ion(sid)),
        });
        Some(sid)
    } else {
        None
    };

    // Embedded Publisher Fonts ($262 root-fid + $418 bcRawFont) — moved without cloning font bytes
    for font in embedded_fonts {
        let font_raw_sid = symtab.intern(&font.kfx_location);
        entities.push(KfxEntity {
            ftype: 262,
            fid: None,
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (11, IonValue::String(font.family)),
                (12, IonValue::Symbol(if font.italic { 382 } else { 350 })),
                (13, IonValue::Symbol(if font.bold { 362 } else { 350 })),
                (160, IonValue::Bool(true)),
                (161, IonValue::Symbol(font.format_sid)),
                (165, IonValue::String(font.kfx_location)),
            ])),
        });
        entities.push(KfxEntity {
            ftype: SID_RAW_FONT,
            fid: Some(font_raw_sid),
            payload: EntityPayload::Raw(font.bytes),
        });
    }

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
    let first_section_template_eid = builder.sections.first().map(|s| s.template_eid);
    let mut has_tables = false;
    let mut section_sids: Vec<u32> = Vec::with_capacity(builder.sections.len());
    let mut pos_map_entries: Vec<IonValue> = Vec::with_capacity(builder.sections.len());
    let mut pid_offsets: Vec<IonValue> = Vec::new();
    let mut location_entries: Vec<IonValue> = Vec::new();
    let mut semantic_groups: Vec<IonValue> = Vec::new();
    let mut illustrated_anchor_defs: Vec<(u32, IonValue)> = Vec::new();
    let mut cur_pid: i64 = 0;
    let mut next_loc_pid: i64 = 0;
    let mut last_content_eid: Option<i64> = None;

    for section in builder.sections {
        let sec_sid = symtab.intern(&section.sec_name);
        let story_sid = symtab.intern(&section.story_name);
        let ad_sid = symtab.intern(&format!("{}-ad", section.sec_name));
        section_sids.push(sec_sid);

        // Section page templates ($141): cover, reflowable, or Illustrated Layout conditional overlays
        let mut extra_tpl_eids: Vec<i64> = Vec::new();
        let page_templates = if let Some((w, h)) = section.cover_dims {
            vec![IonValue::Struct(vec![
                (155, IonValue::Int(section.template_eid as i128)),
                (176, IonValue::Symbol(story_sid)),
                (66, IonValue::Int(w as i128)),
                (67, IonValue::Int(h as i128)),
                (156, IonValue::Symbol(326)),
                (140, IonValue::Symbol(320)),
                (159, IonValue::Symbol(270)),
            ])]
        } else if !section.illustrated_triggers.is_empty() {
            let mut trig_tuples = Vec::new();
            for trig in &section.illustrated_triggers {
                if let Some(&res_sid) = res_sid_map.get(&trig.res_name) {
                    let anc_name = format!("a_il_{}", illustrated_anchor_defs.len());
                    let anc_sid = symtab.intern(&anc_name);
                    illustrated_anchor_defs.push((
                        anc_sid,
                        IonValue::Struct(vec![
                            (180, IonValue::Symbol(anc_sid)),
                            (
                                183,
                                IonValue::Struct(vec![(
                                    155,
                                    IonValue::Int(trig.anchor_eid as i128),
                                )]),
                            ),
                        ]),
                    ));
                    let tpl_eid = alloc_extra_eid();
                    extra_tpl_eids.push(tpl_eid);
                    trig_tuples.push((tpl_eid, anc_sid, res_sid, trig.width, trig.height));
                }
            }
            build_illustrated_page_templates(section.template_eid, story_sid, &trig_tuples)
        } else {
            vec![IonValue::Struct(vec![
                (155, IonValue::Int(section.template_eid as i128)),
                (176, IonValue::Symbol(story_sid)),
                (159, IonValue::Symbol(269)),
            ])]
        };

        entities.push(KfxEntity {
            ftype: 260,
            fid: Some(sec_sid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (174, IonValue::Symbol(sec_sid)),
                (141, IonValue::List(page_templates)),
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

        // Record template PID(s)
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
        for et in extra_tpl_eids {
            sec_eids.push(et);
            pid_offsets.push(IonValue::Struct(vec![
                (184, IonValue::Int(cur_pid as i128)),
                (185, IonValue::Int(et as i128)),
            ]));
            cur_pid += 1;
        }

        // Build storyline content_list ($146) by moving text strings without cloning
        let mut story_nodes = Vec::with_capacity(section.items.len());
        for item in section.items {
            match item {
                StoryItem::Text(tb) => {
                    let style_sid = intern_style(&mut symtab, &tb.style);
                    let char_count = tb.text.chars().count().max(1) as i64;
                    let content_ref = intern_content(&mut symtab, tb.text);
                    let events = build_style_events(
                        &tb.spans,
                        &mut symtab,
                        &mut intern_style,
                        &mut intern_anchor,
                        ruby_frag_sid,
                        ruby_text_style_sid,
                        &mut ruby_entries,
                        &mut alloc_extra_eid,
                    );
                    let mut fields = vec![
                        (155, IonValue::Int(tb.eid as i128)),
                        (157, IonValue::Symbol(style_sid)),
                    ];
                    if let Some(lvl) = tb.heading_level {
                        fields.push((790, IonValue::Int(lvl as i128)));
                    }
                    if let Some(fn_role) = tb.footnote_role {
                        fields.push((615, IonValue::Symbol(fn_role.classification_sid())));
                        fields.push((183, IonValue::Symbol(455))); // footer
                    } else if tb.is_sidebar {
                        fields.push((615, IonValue::Symbol(280))); // sidebar
                    } else if tb.is_caption {
                        fields.push((615, IonValue::Symbol(453))); // caption
                    }
                    fields.push((159, IonValue::Symbol(269)));
                    if !events.is_empty() {
                        fields.push((142, IonValue::List(events)));
                    }
                    fields.push((145, content_ref));
                    story_nodes.push(IonValue::Struct(fields));

                    // Accessibility semantic group ($855/$856/$857/$858/$859)
                    let sem_gid = semantic_groups.len() as i128 + 1;
                    let sem_type = if tb.heading_level.is_some() { 859 } else { 858 };
                    semantic_groups.push(IonValue::Struct(vec![
                        (857, IonValue::Int(sem_gid)),
                        (159, IonValue::Symbol(sem_type)),
                        (155, IonValue::Int(tb.eid as i128)),
                    ]));

                    last_content_eid = Some(tb.eid);
                    sec_eids.push(tb.eid);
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
                    pan_zoom,
                } => {
                    let Some(&res_sid) = res_sid_map.get(&res_name) else {
                        continue;
                    };
                    let style_sid = intern_style(&mut symtab, &style);
                    let mut fields = vec![(155, IonValue::Int(eid as i128))];
                    if !alt.is_empty() {
                        fields.push((584, IonValue::String(alt)));
                    }
                    if pan_zoom {
                        fields.push((684, IonValue::Symbol(441))); // pan_zoom_viewer: enabled
                    }
                    fields.push((157, IonValue::Symbol(style_sid)));
                    fields.push((159, IonValue::Symbol(271)));
                    fields.push((175, IonValue::Symbol(res_sid)));
                    story_nodes.push(IonValue::Struct(fields));

                    last_content_eid = Some(eid);
                    sec_eids.push(eid);
                    pid_offsets.push(IonValue::Struct(vec![
                        (184, IonValue::Int(cur_pid as i128)),
                        (185, IonValue::Int(eid as i128)),
                    ]));
                    if cur_pid >= next_loc_pid {
                        location_entries.push(IonValue::Struct(vec![
                            (155, IonValue::Int(eid as i128)),
                            (143, IonValue::Int(0)),
                        ]));
                        next_loc_pid = cur_pid + 128;
                    }
                    cur_pid += 1;
                }
                StoryItem::Kvg {
                    eid,
                    drawing,
                    style,
                } => {
                    let Some(pb_sid) = path_bundle_sid else {
                        continue;
                    };
                    let style_sid = intern_style(&mut symtab, &style);
                    story_nodes.push(kvg_drawing_to_ion(eid, &drawing, pb_sid, Some(style_sid)));
                    last_content_eid = Some(eid);
                    sec_eids.push(eid);
                    pid_offsets.push(IonValue::Struct(vec![
                        (184, IonValue::Int(cur_pid as i128)),
                        (185, IonValue::Int(eid as i128)),
                    ]));
                    cur_pid += 1;
                }
                StoryItem::Math {
                    eid,
                    seg_eid,
                    kvg_eid,
                    block,
                    style,
                } => {
                    let Some(pb_sid) = path_bundle_sid else {
                        continue;
                    };
                    let outer_style_sid = intern_style(&mut symtab, &style);
                    let kvg_style_sid = intern_style(
                        &mut symtab,
                        &StyleKey {
                            font_size_milli: 1000,
                            line_height_milli: 1000,
                            ..Default::default()
                        },
                    );
                    let alt_ref = intern_content(&mut symtab, block.readable_alt.clone());
                    let mathml_ref = intern_content(&mut symtab, block.raw_mathml.clone());
                    story_nodes.push(mathml_to_ion(
                        eid,
                        seg_eid,
                        kvg_eid,
                        &block,
                        pb_sid,
                        alt_ref,
                        mathml_ref,
                        outer_style_sid,
                        kvg_style_sid,
                    ));
                    last_content_eid = Some(eid);
                    for meid in [eid, seg_eid, kvg_eid] {
                        sec_eids.push(meid);
                        pid_offsets.push(IonValue::Struct(vec![
                            (184, IonValue::Int(cur_pid as i128)),
                            (185, IonValue::Int(meid as i128)),
                        ]));
                        cur_pid += 1;
                    }
                }
                StoryItem::Hr { eid, style } => {
                    let style_sid = intern_style(&mut symtab, &style);
                    story_nodes.push(IonValue::Struct(vec![
                        (155, IonValue::Int(eid as i128)),
                        (157, IonValue::Symbol(style_sid)),
                        (159, IonValue::Symbol(596)),
                    ]));
                    sec_eids.push(eid);
                    pid_offsets.push(IonValue::Struct(vec![
                        (184, IonValue::Int(cur_pid as i128)),
                        (185, IonValue::Int(eid as i128)),
                    ]));
                    cur_pid += 1;
                }
                StoryItem::List {
                    eid,
                    ordered,
                    depth,
                    list_style_kind,
                    style,
                    items,
                } => {
                    let list_node = serialize_list_item(
                        eid,
                        ordered,
                        depth,
                        list_style_kind,
                        &style,
                        items,
                        &res_sid_map,
                        &mut symtab,
                        &mut intern_style,
                        &mut intern_anchor,
                        &mut intern_content,
                        ruby_frag_sid,
                        ruby_text_style_sid,
                        &mut ruby_entries,
                        &mut alloc_extra_eid,
                        &mut sec_eids,
                        &mut pid_offsets,
                        &mut cur_pid,
                    );
                    story_nodes.push(list_node);
                    last_content_eid = Some(eid);
                }
                StoryItem::Table {
                    eid,
                    caption,
                    border_collapse,
                    metrics,
                    header_eid,
                    header_rows,
                    body_eid,
                    body_rows,
                    style,
                } => {
                    has_tables = true;
                    // Emit table caption ($615: $453 caption) immediately above table if present
                    if let Some(cap) = caption {
                        let cap_style_sid = intern_style(&mut symtab, &cap.style);
                        let char_count = cap.text.chars().count().max(1) as i64;
                        let cap_ref = intern_content(&mut symtab, cap.text);
                        let cap_events = build_style_events(
                            &cap.spans,
                            &mut symtab,
                            &mut intern_style,
                            &mut intern_anchor,
                            ruby_frag_sid,
                            ruby_text_style_sid,
                            &mut ruby_entries,
                            &mut alloc_extra_eid,
                        );
                        let mut cfields = vec![
                            (155, IonValue::Int(cap.eid as i128)),
                            (157, IonValue::Symbol(cap_style_sid)),
                            (615, IonValue::Symbol(453)),
                            (159, IonValue::Symbol(269)),
                        ];
                        if !cap_events.is_empty() {
                            cfields.push((142, IonValue::List(cap_events)));
                        }
                        cfields.push((145, cap_ref));
                        story_nodes.push(IonValue::Struct(cfields));

                        sec_eids.push(cap.eid);
                        pid_offsets.push(IonValue::Struct(vec![
                            (184, IonValue::Int(cur_pid as i128)),
                            (185, IonValue::Int(cap.eid as i128)),
                        ]));
                        cur_pid += char_count;
                    }

                    let table_style_sid = intern_style(&mut symtab, &style);

                    sec_eids.push(eid);
                    pid_offsets.push(IonValue::Struct(vec![
                        (184, IonValue::Int(cur_pid as i128)),
                        (185, IonValue::Int(eid as i128)),
                    ]));
                    cur_pid += 1;

                    let mut table_parts = Vec::new();
                    let groups: [(Option<i64>, u32, Vec<TableRowData>); 2] =
                        [(header_eid, 151, header_rows), (body_eid, 454, body_rows)];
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
                            for cell in row.cells {
                                let cell_box_sid = intern_style(&mut symtab, &cell.cell_style);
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
                                    let char_count = cell.block.text.chars().count().max(1) as i64;
                                    let content_ref = intern_content(&mut symtab, cell.block.text);
                                    let events = build_style_events(
                                        &cell.block.spans,
                                        &mut symtab,
                                        &mut intern_style,
                                        &mut intern_anchor,
                                        ruby_frag_sid,
                                        ruby_text_style_sid,
                                        &mut ruby_entries,
                                        &mut alloc_extra_eid,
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
                                    pid_offsets.push(IonValue::Struct(vec![
                                        (184, IonValue::Int(cur_pid as i128)),
                                        (185, IonValue::Int(cell.block.eid as i128)),
                                    ]));
                                    cur_pid += char_count;
                                }
                                let _ = (cell.is_header, cell.colspan, cell.rowspan);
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

                    let mut tbl_fields = vec![
                        (155, IonValue::Int(eid as i128)),
                        (
                            629,
                            IonValue::List(vec![IonValue::Symbol(581), IonValue::Symbol(326)]),
                        ),
                        (630, IonValue::Symbol(632)),
                        (150, IonValue::Bool(border_collapse)),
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
                        (821, metrics.to_ion()),
                        (157, IonValue::Symbol(table_style_sid)),
                        (159, IonValue::Symbol(278)),
                        (146, IonValue::List(table_parts)),
                    ];
                    if metrics.is_large_table() {
                        tbl_fields.push((684, IonValue::Symbol(441)));
                    }
                    story_nodes.push(IonValue::Struct(tbl_fields));
                    last_content_eid = Some(eid);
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
        && let Some(first_tpl_eid) = first_section_template_eid
    {
        location_entries.push(IonValue::Struct(vec![
            (155, IonValue::Int(first_tpl_eid as i128)),
            (143, IonValue::Int(0)),
        ]));
    }

    // Emit $756 ruby_content fragment if any ruby annotations were collected
    let emitted_ruby = !ruby_entries.is_empty();
    if let Some(rsid) = ruby_frag_sid
        && emitted_ruby
    {
        entities.push(KfxEntity {
            ftype: 756,
            fid: Some(rsid),
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (757, IonValue::Symbol(rsid)),
                (146, IonValue::List(ruby_entries)),
            ])),
        });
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
    for (sid, ion) in anchor_defs.into_iter().chain(illustrated_anchor_defs) {
        entities.push(KfxEntity {
            ftype: 266,
            fid: Some(sid),
            payload: EntityPayload::Ion(ion),
        });
    }

    // Build $389 book_navigation (headings, TOC, page_list, LOI, LOT, full landmarks)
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

    // Real Page Numbers ($237 page_list)
    let page_list_units = build_nav_link_units(page_list, &builder.targets);
    let page_list_count = page_list_units.len();
    if !page_list_units.is_empty() {
        let pl_sid = symtab.intern("nav_page_list");
        nav_containers.push(IonValue::Annotated(
            vec![391],
            Box::new(IonValue::Struct(vec![
                (235, IonValue::Symbol(237)),
                (239, IonValue::Symbol(pl_sid)),
                (247, IonValue::List(page_list_units)),
            ])),
        ));
    }

    // List of Figures / Illustrations ($400 loi) & List of Tables ($401 lot)
    // Per KFX $389 spec, $235 nav_type only permits $212/$236/$237/$213/$214/$798;
    // LOI ($400) and LOT ($401) are emitted as $238 landmark units inside $236 landmarks!
    let mut loi_units = build_nav_link_units(nav_loi, &builder.targets);
    if loi_units.is_empty() && !builder.figure_entries.is_empty() {
        loi_units = builder
            .figure_entries
            .iter()
            .map(|(label, eid)| make_simple_nav_unit(label, *eid))
            .collect();
    }
    let mut lot_units = build_nav_link_units(nav_lot, &builder.targets);
    if lot_units.is_empty() && !builder.table_entries.is_empty() {
        lot_units = builder
            .table_entries
            .iter()
            .map(|(label, eid)| make_simple_nav_unit(label, *eid))
            .collect();
    }

    // Full Landmarks ($236 landmarks): cover, explicit EPUB3/guide landmarks, LOI/LOT, auto-srl & erl
    let mut landmark_units: Vec<IonValue> = Vec::new();
    let mut emitted_landmark_kinds = std::collections::HashSet::new();
    if let Some(cov_eid) = cover_template_eid {
        emitted_landmark_kinds.insert(LandmarkKind::Cover);
        landmark_units.push(make_landmark_unit(233, "cover-nav-unit", cov_eid));
    }
    for lm in landmarks {
        if !emitted_landmark_kinds.insert(lm.kind) {
            continue;
        }
        if let Some(eid) = resolve_target_eid(&builder.targets, &lm.href) {
            landmark_units.push(make_landmark_unit(lm.kind.kfx_symbol(), &lm.label, eid));
        }
    }
    if !emitted_landmark_kinds.contains(&LandmarkKind::ListOfIllustrations) && !loi_units.is_empty()
    {
        let first_eid = builder.figure_entries.first().map(|(_, e)| *e).or_else(|| {
            nav_loi
                .first()
                .and_then(|n| resolve_target_eid(&builder.targets, &n.href))
        });
        if let Some(eid) = first_eid {
            emitted_landmark_kinds.insert(LandmarkKind::ListOfIllustrations);
            landmark_units.push(IonValue::Annotated(
                vec![393],
                Box::new(IonValue::Struct(vec![
                    (238, IonValue::Symbol(400)),
                    (
                        241,
                        IonValue::Struct(vec![(
                            244,
                            IonValue::String("List of Illustrations".into()),
                        )]),
                    ),
                    (
                        246,
                        IonValue::Struct(vec![
                            (155, IonValue::Int(eid as i128)),
                            (143, IonValue::Int(0)),
                        ]),
                    ),
                    (247, IonValue::List(loi_units)),
                ])),
            ));
        }
    }
    if !emitted_landmark_kinds.contains(&LandmarkKind::ListOfTables) && !lot_units.is_empty() {
        let first_eid = builder.table_entries.first().map(|(_, e)| *e).or_else(|| {
            nav_lot
                .first()
                .and_then(|n| resolve_target_eid(&builder.targets, &n.href))
        });
        if let Some(eid) = first_eid {
            emitted_landmark_kinds.insert(LandmarkKind::ListOfTables);
            landmark_units.push(IonValue::Annotated(
                vec![393],
                Box::new(IonValue::Struct(vec![
                    (238, IonValue::Symbol(401)),
                    (
                        241,
                        IonValue::Struct(vec![(244, IonValue::String("List of Tables".into()))]),
                    ),
                    (
                        246,
                        IonValue::Struct(vec![
                            (155, IonValue::Int(eid as i128)),
                            (143, IonValue::Int(0)),
                        ]),
                    ),
                    (247, IonValue::List(lot_units)),
                ])),
            ));
        }
    }
    if !emitted_landmark_kinds.contains(&LandmarkKind::StartOfContent)
        && let Some(start_doc) = infer_start_of_content_doc(spine_files)
        && let Some(eid) = resolve_target_eid(&builder.targets, &start_doc)
    {
        emitted_landmark_kinds.insert(LandmarkKind::StartOfContent);
        landmark_units.push(make_landmark_unit(396, "Start Reading", eid));
    }
    if !emitted_landmark_kinds.contains(&LandmarkKind::EndOfContent)
        && let Some(end_eid) = last_content_eid
    {
        landmark_units.push(make_landmark_unit(408, "End of Book", end_eid));
    }
    if !landmark_units.is_empty() {
        let lm_sid = symtab.intern("nav_landmarks");
        nav_containers.push(IonValue::Annotated(
            vec![391],
            Box::new(IonValue::Struct(vec![
                (235, IonValue::Symbol(236)),
                (239, IonValue::Symbol(lm_sid)),
                (247, IonValue::List(landmark_units)),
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
    let feature_entry = |ns: &str, name: &str, major: i128| {
        IonValue::Struct(vec![
            (586, IonValue::String(ns.into())),
            (492, IonValue::String(name.into())),
            (
                589,
                IonValue::Struct(vec![(
                    SID_VERSION,
                    IonValue::Struct(vec![(587, IonValue::Int(major)), (588, IonValue::Int(0))]),
                )]),
            ),
        ])
    };
    let is_jp_vertical =
        (rtl && language.to_ascii_lowercase().starts_with("ja")) || builder.has_vertical_writing;
    let has_mixed_writing = builder.has_vertical_writing && builder.has_horizontal_writing;
    let mut features = vec![feature_entry("com.amazon.yjconversion", "reflow-style", 10)];
    for (feat_name, feat_ver) in
        language_reflow_features(language, is_jp_vertical, has_mixed_writing)
    {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            feat_name,
            feat_ver,
        ));
    }
    if has_tables {
        features.push(feature_entry("com.amazon.yjconversion", "yj_table", 7));
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_table_viewer",
            1,
        ));
    }
    if emitted_ruby {
        features.push(feature_entry("com.amazon.yjconversion", "yj_ruby", 1));
    }
    if builder.has_mathml {
        features.push(feature_entry("com.amazon.yjconversion", "yj_mathml", 1));
    }
    if builder.has_illustrated_layout {
        features.push(illustrated_layout_feature_entry());
    }
    features.push(feature_entry("SDK.Marker", "CanonicalFormat", 1));
    entities.push(KfxEntity {
        ftype: 585,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(590, IonValue::List(features))])),
    });

    // $490 book_metadata
    let kv =
        |k: &str, v: IonValue| IonValue::Struct(vec![(492, IonValue::String(k.into())), (307, v)]);
    let mut title_entries = vec![
        kv("ASIN", IonValue::String(effective_id.clone())),
        kv("asset_id", IonValue::String(container_id.clone())),
        kv("book_id", IonValue::String(identity.into())),
        kv(
            "cde_content_type",
            IonValue::String(cde_content_type.into()),
        ),
        kv("content_id", IonValue::String(effective_id)),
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
    if let Some(ref pub_name) = rich_meta.publisher {
        title_entries.push(kv("publisher", IonValue::String(pub_name.clone())));
    }
    if let Some(ref desc) = rich_meta.description {
        title_entries.push(kv("description", IonValue::String(desc.clone())));
    }
    if let Some(ref date) = rich_meta.issue_date {
        title_entries.push(kv("issue_date", IonValue::String(date.clone())));
    }
    if let Some(ref ill) = rich_meta.illustrator {
        title_entries.push(kv("illustrator", IonValue::String(ill.clone())));
    }
    if let Some(ref tp) = rich_meta.title_pronunciation {
        title_entries.push(kv("title_pronunciation", IonValue::String(tp.clone())));
    }
    if let Some(ref ap) = rich_meta.author_pronunciation {
        title_entries.push(kv("author_pronunciation", IonValue::String(ap.clone())));
    }
    if let Some(ref series) = rich_meta.series_name
        && !series.trim().is_empty()
    {
        title_entries.push(kv("series_name", IonValue::String(series.trim().into())));
    }
    if let Some(ref pos) = rich_meta.series_position
        && !pos.trim().is_empty()
    {
        title_entries.push(kv("series_position", IonValue::String(pos.trim().into())));
    }

    let mut capability_entries = Vec::new();
    if builder.has_illustrated_layout {
        capability_entries.push(kv("yj_illustrated_layout", IonValue::Int(1)));
    }
    let mut categories = vec![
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
            (258, IonValue::List(capability_entries)),
        ]),
    ];
    if page_list_count > 0 {
        categories.push(IonValue::Struct(vec![
            (495, IonValue::String("book_navigation".into())),
            (
                258,
                IonValue::List(vec![kv("pages", IonValue::Int(page_list_count as i128))]),
            ),
        ]));
    }
    entities.push(KfxEntity {
        ftype: 490,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(491, IonValue::List(categories))])),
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
    let mut doc_data_fields = vec![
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
        (8, IonValue::Int(next_eid as i128)),
        (
            42,
            IonValue::Struct(vec![
                (307, IonValue::dec_from_f64(1.2)),
                (306, IonValue::Symbol(308)),
            ]),
        ),
        (477, IonValue::Symbol(56)),
        (169, reading_order),
    ];
    if !semantic_groups.is_empty() {
        doc_data_fields.push((
            855,
            IonValue::Struct(vec![(856, IonValue::List(semantic_groups))]),
        ));
    }
    entities.push(KfxEntity {
        ftype: 538,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(doc_data_fields)),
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
fn serialize_list_item<FS, FA, FC, FE>(
    eid: i64,
    ordered: bool,
    depth: usize,
    list_style_kind: Option<ListStyleKind>,
    style: &StyleKey,
    items: Vec<ListItemData>,
    res_sid_map: &HashMap<String, u32>,
    symtab: &mut SymbolTable,
    intern_style: &mut FS,
    intern_anchor: &mut FA,
    intern_content: &mut FC,
    ruby_frag_sid: Option<u32>,
    ruby_text_style_sid: Option<u32>,
    ruby_entries: &mut Vec<IonValue>,
    alloc_extra_eid: &mut FE,
    sec_eids: &mut Vec<i64>,
    pid_offsets: &mut Vec<IonValue>,
    cur_pid: &mut i64,
) -> IonValue
where
    FS: FnMut(&mut SymbolTable, &StyleKey) -> u32,
    FA: FnMut(&mut SymbolTable, &str) -> Option<u32>,
    FC: FnMut(&mut SymbolTable, String) -> IonValue,
    FE: FnMut() -> i64,
{
    let list_style_sym = if let Some(kind) = list_style_kind {
        list_style_kfx_symbol(kind)
    } else if ordered {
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
    for mut li in items {
        if li.children.len() == 1 && matches!(li.children[0], StoryItem::Text(_)) {
            let StoryItem::Text(tb) = li.children.pop().unwrap() else {
                unreachable!()
            };
            let char_count = tb.text.chars().count().max(1) as i64;
            let content_ref = intern_content(symtab, tb.text);
            let events = build_style_events(
                &tb.spans,
                symtab,
                intern_style,
                intern_anchor,
                ruby_frag_sid,
                ruby_text_style_sid,
                ruby_entries,
                alloc_extra_eid,
            );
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

        let mut child_nodes = Vec::with_capacity(li.children.len());
        for ch in li.children {
            match ch {
                StoryItem::Text(tb) => {
                    let char_count = tb.text.chars().count().max(1) as i64;
                    let content_ref = intern_content(symtab, tb.text);
                    let events = build_style_events(
                        &tb.spans,
                        symtab,
                        intern_style,
                        intern_anchor,
                        ruby_frag_sid,
                        ruby_text_style_sid,
                        ruby_entries,
                        alloc_extra_eid,
                    );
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
                    list_style_kind: nl_kind,
                    style: nl_style,
                    items: nl_items,
                } => {
                    let nested = serialize_list_item(
                        nl_eid,
                        nl_ord,
                        nl_depth,
                        nl_kind,
                        &nl_style,
                        nl_items,
                        res_sid_map,
                        symtab,
                        intern_style,
                        intern_anchor,
                        intern_content,
                        ruby_frag_sid,
                        ruby_text_style_sid,
                        ruby_entries,
                        alloc_extra_eid,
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
                    pan_zoom,
                } => {
                    if let Some(&res_sid) = res_sid_map.get(&res_name) {
                        let sid = intern_style(symtab, &img_style);
                        let mut fields = vec![(155, IonValue::Int(img_eid as i128))];
                        if !alt.is_empty() {
                            fields.push((584, IonValue::String(alt)));
                        }
                        if pan_zoom {
                            fields.push((684, IonValue::Symbol(441)));
                        }
                        fields.push((157, IonValue::Symbol(sid)));
                        fields.push((159, IonValue::Symbol(271)));
                        fields.push((175, IonValue::Symbol(res_sid)));
                        child_nodes.push(IonValue::Struct(fields));

                        sec_eids.push(img_eid);
                        pid_offsets.push(IonValue::Struct(vec![
                            (184, IonValue::Int(*cur_pid as i128)),
                            (185, IonValue::Int(img_eid as i128)),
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

#[allow(clippy::too_many_arguments)]
fn build_style_events<FS, FA, FE>(
    spans: &[InlineSpan],
    symtab: &mut SymbolTable,
    intern_style: &mut FS,
    intern_anchor: &mut FA,
    ruby_frag_sid: Option<u32>,
    ruby_text_style_sid: Option<u32>,
    ruby_entries: &mut Vec<IonValue>,
    alloc_extra_eid: &mut FE,
) -> Vec<IonValue>
where
    FS: FnMut(&mut SymbolTable, &StyleKey) -> u32,
    FA: FnMut(&mut SymbolTable, &str) -> Option<u32>,
    FE: FnMut() -> i64,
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
            if sp.is_note_ref {
                fields.push((616, IonValue::Symbol(617))); // yj.display: yj.note
            }
            fields.push((179, IonValue::Symbol(anchor_sid)));
        }
        if let Some(ref ruby_txt) = sp.ruby_text
            && let (Some(rf_sid), Some(rt_style)) = (ruby_frag_sid, ruby_text_style_sid)
        {
            let ruby_id = ruby_entries.len() as i128 + 1;
            let ruby_eid = alloc_extra_eid();
            ruby_entries.push(IonValue::Struct(vec![
                (155, IonValue::Int(ruby_eid as i128)),
                (157, IonValue::Symbol(rt_style)),
                (159, IonValue::Symbol(269)),
                (758, IonValue::Int(ruby_id)),
                (145, IonValue::String(ruby_txt.clone())),
            ]));
            fields.push((757, IonValue::Symbol(rf_sid)));
            fields.push((758, IonValue::Int(ruby_id)));
        }
        if fields.len() > 2 {
            events.push(IonValue::Struct(fields));
        }
    }
    events
}

fn make_simple_nav_unit(label: &str, eid: i64) -> IonValue {
    IonValue::Annotated(
        vec![393],
        Box::new(IonValue::Struct(vec![
            (
                241,
                IonValue::Struct(vec![(244, IonValue::String(label.to_owned()))]),
            ),
            (
                246,
                IonValue::Struct(vec![
                    (155, IonValue::Int(eid as i128)),
                    (143, IonValue::Int(0)),
                ]),
            ),
        ])),
    )
}

fn make_landmark_unit(landmark_sid: u32, label: &str, eid: i64) -> IonValue {
    IonValue::Annotated(
        vec![393],
        Box::new(IonValue::Struct(vec![
            (238, IonValue::Symbol(landmark_sid)),
            (
                241,
                IonValue::Struct(vec![(244, IonValue::String(label.to_owned()))]),
            ),
            (
                246,
                IonValue::Struct(vec![
                    (155, IonValue::Int(eid as i128)),
                    (143, IonValue::Int(0)),
                ]),
            ),
        ])),
    )
}

fn build_nav_link_units(
    entries: &[NavLinkEntry],
    targets: &HashMap<(String, Option<String>), i64>,
) -> Vec<IonValue> {
    entries
        .iter()
        .filter_map(|e| {
            let eid = resolve_target_eid(targets, &e.href)?;
            Some(make_simple_nav_unit(&e.label, eid))
        })
        .collect()
}

fn resolve_target_eid(targets: &HashMap<(String, Option<String>), i64>, href: &str) -> Option<i64> {
    let (doc_path, frag) = match href.split_once('#') {
        Some((p, f)) if !f.is_empty() => (p, Some(f)),
        Some((p, _)) => (p, None),
        None => (href, None),
    };
    let doc_owned = doc_path.to_owned();
    if let Some(f) = frag {
        let f_owned = f.to_owned();
        if let Some(&eid) = targets.get(&(doc_owned.clone(), Some(f_owned.clone()))) {
            return Some(eid);
        }
        if doc_path.contains('%') {
            let decoded_doc = percent_decode(doc_path);
            if let Some(&eid) = targets.get(&(decoded_doc, Some(f_owned))) {
                return Some(eid);
            }
        }
    }
    if let Some(&eid) = targets.get(&(doc_owned, None)) {
        return Some(eid);
    }
    if doc_path.contains('%') {
        let decoded_doc = percent_decode(doc_path);
        return targets.get(&(decoded_doc, None)).copied();
    }
    None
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
