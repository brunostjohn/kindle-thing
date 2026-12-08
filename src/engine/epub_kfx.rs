use crate::engine::{
    books::{percent_decode, resolve_zip_relative},
    dictionary::{compile_dictionary_epub_to_kfx, is_dictionary_epub_opf},
    epub_rich::{
        BorderStyleSpec, EmbeddedFont, FontFaceSpec, FootnoteRole, LandmarkEntry, LandmarkKind,
        NavLinkEntry, RichCssProps, RichEpubMetadata, ShadowSpec, apply_rich_css_declaration,
        classify_footnote_target, contains_ascii_ignore_case, ends_with_ascii_ignore_case,
        extract_font_face_declarations, infer_start_of_content_doc, is_footnote_ref_link,
        language_reflow_features, load_embedded_fonts, merge_rich_css_opt,
        parse_landmarks_from_dom, parse_nav_list_entries_from_dom, parse_opf_rich_metadata,
        parse_page_list_from_ncx_doc, parse_ruby_dom, strip_important,
        strip_suffix_ascii_ignore_case, with_ascii_lower,
    },
    fixed_epub::compile_fixed_layout_epub_to_kfx,
    images::{
        DecodeBudget, MAX_INFLIGHT_DECODE_BYTES, MediaBlob, MediaSpool, encode_opaque_jpeg_rgb,
        into_flatten_to_rgb, is_baseline_jpeg, jpeg_scan_has_restart_marker,
    },
    ion::{IonValue, SID_NAME, SID_VERSION, SymbolTable},
    kfx::{
        EntityPayload, KfxContainer, KfxEntity, ValidationSummary, fragment_order,
        make_container_id,
    },
    kfx_comic::ComicKfxOptions,
    kfx_extras::{
        CssGradient, IllustratedTrigger, ListStyleKind, TableMetrics, append_text_flow_ion,
        build_illustrated_body_style, build_illustrated_full_bleed_template,
        build_illustrated_range_condition, build_illustrated_template_style,
        build_plain_storyline_template, conditional_structure_feature_entry,
        gradient_fallback_argb, illustrated_layout_feature_entry, list_style_from_html_type,
        list_style_kfx_symbol, native_gradient_to_ion, native_kfx_gradient_type,
        rasterize_gradient_jpeg,
    },
    kvg::{
        KvgDrawing, MathMlBlock, PathBundleBuilder, compile_mathml_dom, compile_svg_dom,
        kvg_drawing_to_ion, mathml_to_ion,
    },
    sidecars::{
        KindleSidecarBundle, PidTextRun, SidecarOptions, generate_sidecar_bundle,
        generate_sidecar_bundle_from_pid_runs_with_progress,
    },
    syntax::{
        HighlightState, SyntaxLang, detect_language, highlight_line, parse_lang_from_class_attr,
        parse_lang_hint,
    },
};
use anyhow::{Context, Result, bail};
use html5ever::{ParseOpts, parse_document, tendril::TendrilSink};
use image::ImageDecoder as _;
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use rustc_hash::{FxHashMap, FxHashSet};
use std::{
    borrow::Cow,
    collections::BTreeSet,
    fs::File,
    io::{Cursor, Read},
    path::Path,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering as AtomicOrdering},
    },
};
use uuid::Uuid;

type TargetMap = FxHashMap<String, (Option<i64>, FxHashMap<String, i64>)>;
type CssCache = FxHashMap<String, (CssSheet, Vec<FontFaceSpec>)>;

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
    rich: Option<Box<RichCssProps>>,
}

impl StyleKey {
    #[inline]
    fn rich_mut(&mut self) -> &mut RichCssProps {
        self.rich.get_or_insert_with(Default::default)
    }

    fn is_empty_inline(&self) -> bool {
        !self.font_family_mono
            && !self.italic
            && self.bold == 0
            && !self.underline
            && !self.strikethrough
            && self.baseline == 0
            && self.font_size_milli == 0
            && self.rich.as_deref().is_none_or(|r| {
                r.text_color.is_none()
                    && r.bg_color.is_none()
                    && r.font_family_custom.is_none()
                    && r.small_caps.is_none()
                    && r.text_transform_sid.is_none()
                    && r.letterspacing_milli_em.is_none()
                    && r.direction_sid.is_none()
                    && r.bidi_unicode_sid.is_none()
                    && r.text_combine_upright.is_none()
                    && r.text_emphasis_style_sid.is_none()
                    && r.text_shadow.is_none()
                    && r.text_flow.is_empty()
            })
    }

    fn has_advanced_box_style(&self) -> bool {
        self.rich.as_deref().is_some_and(|r| {
            r.box_shadow.is_some()
                || r.text_shadow.is_some()
                || r.bg_image_res.is_some()
                || r.bg_gradient_name.is_some()
                || r.border_radius_pt_x10.is_some_and(|rad| rad > 0)
                || r.border_all.is_some()
                || r.border_top.is_some()
                || r.border_left.is_some()
                || r.border_bottom.is_some()
                || r.border_right.is_some()
                || r.padding_pt_x10.is_some_and(|p| p.iter().any(|&v| v > 0))
        })
    }

    fn to_ion(
        &self,
        self_sid: u32,
        res_sid_map: &FxHashMap<String, u32>,
        grad_sid_map: &FxHashMap<String, u32>,
    ) -> IonValue {
        let mut fields = Vec::new();
        let dec_milli = |m: i32| IonValue::dec_from_f64(m as f64 / 1000.0);
        let dec_pt_x10 = |p: u16| IonValue::dec_from_f64(p as f64 / 10.0);
        let measure = |val: IonValue, unit_sid: u32| {
            IonValue::Struct(vec![(307, val), (306, IonValue::Symbol(unit_sid))])
        };
        let rich = self.rich.as_deref();

        if self.font_family_mono {
            fields.push((11, IonValue::String("monospace".into())));
        } else if let Some(fam) = rich.and_then(|r| r.font_family_custom.as_ref()) {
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
        if let Some(r) = rich {
            if let Some(c) = r.text_color {
                fields.push((19, IonValue::Int(c as i128)));
            }
            let native_grad_sid = if !self.is_inline {
                r.bg_gradient_name
                    .as_ref()
                    .and_then(|name| grad_sid_map.get(name).copied())
            } else {
                None
            };
            let has_bg_image = !self.is_inline
                && r.bg_image_res
                    .as_ref()
                    .is_some_and(|bg_res| res_sid_map.contains_key(bg_res));
            if let Some(grad_sid) = native_grad_sid {
                // Native KFX `$71 fill_gradient` referencing a top-level `$263 gradient` entity:
                // Kindle KRF4 (`YJGeometryUtil::fillRectangleGradient`) natively clips `$71` to
                // `$459..$462 border_radius_*` alongside borders (`$83..$97`) and `$496 box_shadow`.
                fields.push((71, IonValue::Symbol(grad_sid)));
            }
            let effective_bg = if has_bg_image || native_grad_sid.is_some() {
                // Amazon KP3 3.107.0 never emits `$70 fill_color` alongside `$479 background_image`
                // or `$71 fill_gradient` on the same `$157` style.
                None
            } else {
                r.bg_color.or_else(|| {
                    if !self.is_inline {
                        r.bg_gradient.as_ref().map(gradient_fallback_argb)
                    } else {
                        None
                    }
                })
            };
            if let Some(bg) = effective_bg {
                if self.is_inline {
                    fields.push((21, IonValue::Int(bg as i128))); // inline text_background_color
                    if let Some(op) = r.bg_opacity_pct
                        && (bg >> 24) == 0xFF
                    {
                        fields.push((22, IonValue::dec_from_f64(op as f64 / 100.0)));
                    }
                } else {
                    fields.push((70, IonValue::Int(bg as i128))); // block fill_color (ARGB carries alpha)
                    if let Some(op) = r.bg_opacity_pct
                        && (bg >> 24) == 0xFF
                    {
                        fields.push((72, IonValue::dec_from_f64(op as f64 / 100.0)));
                    }
                }
            }
            // Official KP3 3.107.0 background image encoding:
            // - `background-size: cover`: `$479 + $480: 50% + $481: 50% + $482: 100% + $483: 100% + $484: $487`
            // - CSS gradients: `$479 + $482: 100% + $483: 100% + $484: $487` (fill box edge-to-edge).
            // - Plain CSS `background-image: url(...)`: `$479 + $482: 100% + $484: $487` (`100% auto`).
            if !self.is_inline
                && let Some(ref bg_res) = r.bg_image_res
                && let Some(&bg_res_sid) = res_sid_map.get(bg_res)
            {
                fields.push((479, IonValue::Symbol(bg_res_sid)));
                let is_cover = r.bg_cover == Some(true) && r.bg_gradient.is_none();
                if is_cover {
                    fields.push((480, measure(IonValue::dec_int(50), 314)));
                    fields.push((481, measure(IonValue::dec_int(50), 314)));
                }
                fields.push((482, measure(IonValue::dec_int(100), 314)));
                if r.bg_gradient.is_some() || is_cover {
                    fields.push((483, measure(IonValue::dec_int(100), 314)));
                }
                fields.push((484, IonValue::Symbol(487))); // no_repeat
            }
        }
        if self.underline {
            fields.push((23, IonValue::Symbol(328)));
        }
        if self.strikethrough {
            fields.push((27, IonValue::Symbol(328)));
        }
        if let Some(ls) = rich.and_then(|r| r.letterspacing_milli_em) {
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
        if let Some(tt) = rich.and_then(|r| r.text_transform_sid) {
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
        if let Some([pt, pr, pb, pl]) = rich.and_then(|r| r.padding_pt_x10) {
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
        if let Some(r) = rich {
            // Borders ($83/$88/$93 all-sides + per-side $84-$97)
            if let Some(b) = r.border_all {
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
                (r.border_top, 84u32, 89u32, 94u32),
                (r.border_left, 85, 90, 95),
                (r.border_bottom, 86, 91, 96),
                (r.border_right, 87, 92, 97),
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
            let has_bg_image = !self.is_inline
                && r.bg_image_res
                    .as_ref()
                    .is_some_and(|bg_res| res_sid_map.contains_key(bg_res));
            if !has_bg_image
                && let Some(rad) = r.border_radius_pt_x10
                && rad > 0
            {
                for sid in [459u32, 460, 461, 462] {
                    fields.push((sid, measure(dec_pt_x10(rad), 318)));
                }
            }
            // Drop caps, hyphens, hanging punctuation, ligatures, kerning
            if let Some(lines) = r.dropcap_lines
                && lines >= 2
            {
                fields.push((125, IonValue::Int(lines as i128)));
                fields.push((
                    126,
                    IonValue::Int(r.dropcap_chars.unwrap_or(1).max(1) as i128),
                ));
            }
            if let Some(h) = r.hyphens {
                fields.push((127, IonValue::Symbol(if h { 383 } else { 349 })));
            }
            if let Some(hp) = r.hang_punctuation {
                fields.push((511, IonValue::Bool(hp)));
            }
            if let Some(lig) = r.ligatures {
                fields.push((562, IonValue::Bool(lig)));
            }
            if let Some(kern) = r.kerning {
                fields.push((563, IonValue::Bool(kern)));
            }
            // Page breaks & keep-together
            if let Some(ba) = r.break_after {
                fields.push((133, IonValue::Symbol(ba)));
                fields.push((788, IonValue::Symbol(ba)));
            }
            if let Some(bb) = r.break_before {
                fields.push((134, IonValue::Symbol(bb)));
                fields.push((789, IonValue::Symbol(bb)));
            }
            if let Some(bi) = r.break_inside {
                fields.push((135, IonValue::Symbol(bi)));
            }
            if r.keep_lines_together == Some(true) {
                fields.push((785, IonValue::Bool(true)));
            }
            // Floats & clear
            if let Some(fl) = r.float_sid {
                fields.push((140, IonValue::Symbol(fl)));
            }
            if let Some(cl) = r.clear_sid {
                fields.push((628, IonValue::Symbol(cl)));
            }
        }
        // Table cell spans & alignment
        if self.colspan > 1 {
            fields.push((148, IonValue::Int(self.colspan as i128)));
        }
        if self.rowspan > 1 {
            fields.push((149, IonValue::Int(self.rowspan as i128)));
        }
        if let Some(r) = rich {
            if let Some(va) = r.vertical_align_sid {
                fields.push((633, IonValue::Symbol(va)));
            }
            // Shadows ($496 shadows / $497 text_shadows) — single IonValue::Struct matching KP3 3.107.0
            if let Some(sh) = r.box_shadow {
                fields.push((
                    496,
                    IonValue::Struct(vec![
                        (498, IonValue::Int(sh.color as i128)),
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
                    ]),
                ));
            }
            if let Some(sh) = r.text_shadow {
                fields.push((
                    497,
                    IonValue::Struct(vec![
                        (498, IonValue::Int(sh.color as i128)),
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
                    ]),
                ));
            }
            // Small caps & glyph transform ($583 -> $369 small_caps / $561 all_small_caps)
            match r.small_caps {
                Some(1) => fields.push((583, IonValue::Symbol(369))),
                Some(2) => fields.push((583, IonValue::Symbol(561))),
                _ => {}
            }
        }
        // First-line styling ($622/$623)
        if self.first_line_small_caps {
            fields.push((
                622,
                IonValue::Struct(vec![(623, IonValue::Int(1)), (583, IonValue::Symbol(369))]),
            ));
        }
        if let Some(r) = rich {
            // Writing mode, BiDi, tate-chu-yoko & text emphasis
            if let Some(wm) = r.writing_mode_sid {
                fields.push((560, IonValue::Symbol(wm)));
            }
            if let Some(bu) = r.bidi_unicode_sid {
                fields.push((674, IonValue::Symbol(bu)));
            }
            if let Some(bd) = r.direction_sid {
                fields.push((682, IonValue::Symbol(bd)));
            }
            if r.text_combine_upright == Some(true) {
                fields.push((707, IonValue::Symbol(383)));
            }
            if let Some(es) = r.text_emphasis_style_sid {
                fields.push((717, IonValue::Symbol(es)));
            }
            if let Some(ec) = r.text_emphasis_color {
                fields.push((718, IonValue::Int(ec as i128)));
            }
            // List style position ($551)
            if let Some(lp) = r.list_style_position_sid {
                fields.push((551, IonValue::Symbol(lp)));
            }
            // Overlines, white-space, word-break, text-overflow, line-break
            append_text_flow_ion(&r.text_flow, &mut fields);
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
    line_height_milli: Option<i32>,
    first_line_small_caps: bool,
    rich: Option<Box<RichCssProps>>,
}

impl CssProps {
    #[inline]
    fn rich_mut(&mut self) -> &mut RichCssProps {
        self.rich.get_or_insert_with(Default::default)
    }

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
        merge_rich_css_opt(&mut self.rich, other.rich.as_deref());
    }
}

#[derive(Default)]
struct CssSheet {
    by_tag: FxHashMap<String, CssProps>,
    by_class: FxHashMap<String, CssProps>,
    by_tag_class: FxHashMap<String, FxHashMap<String, CssProps>>,
    by_id: FxHashMap<String, CssProps>,
}

impl CssSheet {
    fn is_empty(&self) -> bool {
        self.by_tag.is_empty()
            && self.by_class.is_empty()
            && self.by_tag_class.is_empty()
            && self.by_id.is_empty()
    }

    fn parse_css(&mut self, css: &str) {
        self.parse_css_with_base(css, None);
    }

    fn parse_css_with_base(&mut self, css: &str, base_path: Option<&str>) {
        let stripped = strip_css_comments(css);
        let s: &str = &stripped;
        let bytes = s.as_bytes();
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
            let Some(brace_rel) = s[i..].find('{') else {
                break;
            };
            let sel_str = &s[i..i + brace_rel];
            let body_start = i + brace_rel + 1;
            let Some(end_rel) = s[body_start..].find('}') else {
                break;
            };
            let body_str = &s[body_start..body_start + end_rel];
            i = body_start + end_rel + 1;

            let props = parse_css_declarations_with_base(body_str, base_path);
            for raw_sel in sel_str.split(',') {
                let sel = raw_sel.trim();
                if sel.is_empty() || sel.contains(' ') || sel.contains('>') {
                    continue;
                }
                // Handle ::first-letter drop caps and ::first-line small-caps rules
                if let Some((base_sel, pseudo)) = sel.split_once(':') {
                    let pseudo_clean = pseudo.trim_start_matches(':');
                    let base_sel = base_sel.trim();
                    let mut pseudo_props = CssProps::default();
                    if pseudo_clean.eq_ignore_ascii_case("first-letter")
                        && (props.rich.as_deref().is_some_and(|r| r.float_sid.is_some())
                            || props.font_size_milli.is_some_and(|fs| fs >= 1500))
                    {
                        let r = pseudo_props.rich_mut();
                        r.dropcap_lines = Some(3);
                        r.dropcap_chars = Some(1);
                    } else if pseudo_clean.eq_ignore_ascii_case("first-line")
                        && props
                            .rich
                            .as_deref()
                            .is_some_and(|r| r.small_caps.is_some())
                    {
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
                            .entry(tag.to_ascii_lowercase())
                            .or_default()
                            .entry(cls.to_owned())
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
                        .entry(tag.to_ascii_lowercase())
                        .or_default()
                        .entry(cls.to_owned())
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
}

enum CssLayer<'a> {
    Borrowed(&'a CssSheet),
    Owned(CssSheet),
}

impl<'a> CssLayer<'a> {
    #[inline]
    fn sheet(&self) -> &CssSheet {
        match self {
            Self::Borrowed(s) => s,
            Self::Owned(s) => s,
        }
    }
}

#[derive(Default)]
struct ChapterCss<'a> {
    layers: Vec<CssLayer<'a>>,
}

impl<'a> ChapterCss<'a> {
    fn resolve(
        &self,
        tag: &str,
        classes: &[&str],
        id: Option<&str>,
        inline_style: Option<&str>,
        doc_path: &str,
    ) -> CssProps {
        let mut out = CssProps::default();
        if self.layers.len() == 1 {
            let s = self.layers[0].sheet();
            if let Some(p) = s.by_tag.get(tag) {
                out.merge(p);
            }
            if !classes.is_empty() {
                let tag_map = s.by_tag_class.get(tag);
                for cls in classes {
                    if let Some(p) = s.by_class.get(*cls) {
                        out.merge(p);
                    }
                    if let Some(p) = tag_map.and_then(|m| m.get(*cls)) {
                        out.merge(p);
                    }
                }
            }
            if let Some(id) = id
                && let Some(p) = s.by_id.get(id)
            {
                out.merge(p);
            }
        } else if !self.layers.is_empty() {
            for layer in &self.layers {
                if let Some(p) = layer.sheet().by_tag.get(tag) {
                    out.merge(p);
                }
            }
            for cls in classes {
                for layer in &self.layers {
                    if let Some(p) = layer.sheet().by_class.get(*cls) {
                        out.merge(p);
                    }
                }
                for layer in &self.layers {
                    if let Some(p) = layer
                        .sheet()
                        .by_tag_class
                        .get(tag)
                        .and_then(|m| m.get(*cls))
                    {
                        out.merge(p);
                    }
                }
            }
            if let Some(id) = id {
                for layer in &self.layers {
                    if let Some(p) = layer.sheet().by_id.get(id) {
                        out.merge(p);
                    }
                }
            }
        }
        if let Some(inline) = inline_style {
            out.merge(&parse_css_declarations_with_base(inline, Some(doc_path)));
        }
        out
    }
}

fn strip_css_comments(css: &str) -> Cow<'_, str> {
    let Some(first) = css.find("/*") else {
        return Cow::Borrowed(css);
    };
    let mut out = String::with_capacity(css.len());
    out.push_str(&css[..first]);
    let mut rest = &css[first + 2..];
    if let Some(end) = rest.find("*/") {
        rest = &rest[end + 2..];
    } else {
        return Cow::Owned(out);
    }
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        if let Some(end) = rest[start + 2..].find("*/") {
            rest = &rest[start + 2 + end + 2..];
        } else {
            return Cow::Owned(out);
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

fn parse_css_declarations_with_base(decl: &str, base_path: Option<&str>) -> CssProps {
    let mut props = parse_css_declarations(decl);
    if let Some(base) = base_path
        && let Some(r) = props.rich.as_deref_mut()
        && let Some(ref mut href) = r.background_image_href
    {
        *href = resolve_zip_relative(base, href);
    }
    props
}

fn parse_css_declarations(decl: &str) -> CssProps {
    let mut props = CssProps::default();
    for item in decl.split(';') {
        let Some((k, v)) = item.split_once(':') else {
            continue;
        };
        let raw_val = strip_important(v);
        with_ascii_lower(k.trim(), |key| match key {
            "display" => {
                if raw_val.eq_ignore_ascii_case("none") {
                    props.display_none = true;
                }
            }
            "text-align" => {
                if raw_val.eq_ignore_ascii_case("left") || raw_val.eq_ignore_ascii_case("start") {
                    props.align = Some(1);
                } else if raw_val.eq_ignore_ascii_case("right")
                    || raw_val.eq_ignore_ascii_case("end")
                {
                    props.align = Some(2);
                } else if raw_val.eq_ignore_ascii_case("center") {
                    props.align = Some(3);
                } else if raw_val.eq_ignore_ascii_case("justify") {
                    props.align = Some(4);
                }
            }
            "font-style" => {
                if raw_val.eq_ignore_ascii_case("italic") || raw_val.eq_ignore_ascii_case("oblique")
                {
                    props.italic = Some(true);
                } else if raw_val.eq_ignore_ascii_case("normal") {
                    props.italic = Some(false);
                }
            }
            "font-weight" => {
                if raw_val.eq_ignore_ascii_case("bold")
                    || raw_val.eq_ignore_ascii_case("bolder")
                    || raw_val.parse::<u32>().is_ok_and(|n| n >= 600)
                {
                    props.bold = Some(true);
                } else if raw_val.eq_ignore_ascii_case("normal")
                    || raw_val.eq_ignore_ascii_case("lighter")
                    || raw_val.parse::<u32>().is_ok_and(|n| n < 600)
                {
                    props.bold = Some(false);
                }
            }
            "font-family" => {
                if contains_ascii_ignore_case(raw_val, "mono")
                    || contains_ascii_ignore_case(raw_val, "courier")
                    || contains_ascii_ignore_case(raw_val, "consolas")
                {
                    props.mono = Some(true);
                }
                apply_rich_css_declaration(key, raw_val, &mut props.rich);
            }
            "text-decoration" | "text-decoration-line" => {
                if contains_ascii_ignore_case(raw_val, "underline") {
                    props.underline = Some(true);
                }
                if contains_ascii_ignore_case(raw_val, "line-through") {
                    props.strike = Some(true);
                }
                apply_rich_css_declaration(key, raw_val, &mut props.rich);
            }
            "vertical-align" => {
                if raw_val.eq_ignore_ascii_case("super") {
                    props.baseline = Some(1);
                } else if raw_val.eq_ignore_ascii_case("sub") {
                    props.baseline = Some(2);
                }
                apply_rich_css_declaration(key, raw_val, &mut props.rich);
            }
            "text-indent" => {
                if let Some(em) = parse_css_em(raw_val) {
                    props.text_indent_milli = Some((em.clamp(0.0, 6.0) * 1000.0).round() as i32);
                }
            }
            "margin-top" => {
                if let Some(em) = parse_css_em(raw_val) {
                    props.margin_top_milli = Some((em.clamp(0.0, 5.0) * 1000.0).round() as i32);
                }
            }
            "margin-bottom" => {
                if let Some(em) = parse_css_em(raw_val) {
                    props.margin_bottom_milli = Some((em.clamp(0.0, 5.0) * 1000.0).round() as i32);
                }
            }
            "margin-left" => {
                if let Some(pct) = parse_css_horizontal_pct(raw_val) {
                    props.margin_left_pct_x10 = Some((pct.clamp(0.0, 25.0) * 10.0).round() as i32);
                }
            }
            "margin-right" => {
                if let Some(pct) = parse_css_horizontal_pct(raw_val) {
                    props.margin_right_pct_x10 = Some((pct.clamp(0.0, 25.0) * 10.0).round() as i32);
                }
            }
            "margin" => {
                let mut parts = [""; 4];
                let mut count = 0usize;
                for tok in raw_val.split_whitespace() {
                    if count < 4 {
                        parts[count] = tok;
                    }
                    count += 1;
                }
                match count {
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
                if let Some(em) = parse_css_font_size(raw_val) {
                    props.font_size_milli = Some((em.clamp(0.65, 3.0) * 1000.0).round() as i32);
                }
            }
            "line-height" => {
                if let Some(lh) = parse_css_line_height(raw_val) {
                    props.line_height_milli = Some((lh.clamp(0.8, 3.0) * 1000.0).round() as i32);
                }
            }
            _ => {
                apply_rich_css_declaration(key, raw_val, &mut props.rich);
            }
        });
    }
    if props.rich.as_deref().is_some_and(RichCssProps::is_default) {
        props.rich = None;
    }
    props
}

fn parse_css_em(val: &str) -> Option<f64> {
    let v = val.trim();
    if v == "0" {
        return Some(0.0);
    }
    if let Some(s) =
        strip_suffix_ascii_ignore_case(v, "rem").or_else(|| strip_suffix_ascii_ignore_case(v, "em"))
    {
        return s.trim().parse::<f64>().ok();
    }
    if let Some(s) = strip_suffix_ascii_ignore_case(v, "px") {
        return s.trim().parse::<f64>().ok().map(|px| px / 16.0);
    }
    if let Some(s) = strip_suffix_ascii_ignore_case(v, "pt") {
        return s.trim().parse::<f64>().ok().map(|pt| pt / 12.0);
    }
    None
}

fn parse_css_horizontal_pct(val: &str) -> Option<f64> {
    let v = val.trim();
    if v == "0" || v.eq_ignore_ascii_case("auto") {
        return Some(0.0);
    }
    if let Some(s) = v.strip_suffix('%') {
        return s.trim().parse::<f64>().ok();
    }
    parse_css_em(v).map(|em| em * 3.125)
}

fn parse_css_font_size(val: &str) -> Option<f64> {
    let v = val.trim();
    if v.eq_ignore_ascii_case("xx-small") {
        Some(0.65)
    } else if v.eq_ignore_ascii_case("x-small") {
        Some(0.75)
    } else if v.eq_ignore_ascii_case("small") || v.eq_ignore_ascii_case("smaller") {
        Some(0.85)
    } else if v.eq_ignore_ascii_case("medium") {
        Some(1.0)
    } else if v.eq_ignore_ascii_case("large") || v.eq_ignore_ascii_case("larger") {
        Some(1.2)
    } else if v.eq_ignore_ascii_case("x-large") {
        Some(1.5)
    } else if v.eq_ignore_ascii_case("xx-large") {
        Some(2.0)
    } else if let Some(s) = v.strip_suffix('%') {
        s.trim().parse::<f64>().ok().map(|p| p / 100.0)
    } else {
        parse_css_em(v)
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
    Container {
        eid: i64,
        style: StyleKey,
        is_sidebar: bool,
        footnote_role: Option<FootnoteRole>,
        items: Vec<StoryItem>,
    },
}

impl StoryItem {
    fn eid(&self) -> i64 {
        match self {
            StoryItem::Text(tb) => tb.eid,
            StoryItem::Image { eid, .. }
            | StoryItem::Kvg { eid, .. }
            | StoryItem::Math { eid, .. }
            | StoryItem::Hr { eid, .. }
            | StoryItem::List { eid, .. }
            | StoryItem::Table { eid, .. }
            | StoryItem::Container { eid, .. } => *eid,
        }
    }
}

struct ChapterSection {
    sec_name: String,
    story_name: String,
    template_eid: i64,
    cover_dims: Option<(u32, u32)>,
    items: Vec<StoryItem>,
    used_resources: BTreeSet<String>,
    illustrated_triggers: Vec<IllustratedTrigger>,
    body_writing_mode_sid: Option<u32>,
}

struct ImageAsset {
    res_name: String,
    raw_name: String,
    format_sid: u32,
    width: u32,
    height: u32,
    has_rst_marker: bool,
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

#[derive(Clone, Copy, Debug)]
pub struct EpubCompileOverrides<'a> {
    pub series: Option<&'a str>,
    pub series_index: Option<&'a str>,
    pub description: Option<&'a str>,
    pub publisher: Option<&'a str>,
    pub pub_date: Option<&'a str>,
    pub language: Option<&'a str>,
    pub tags: &'a [String],
    pub sort_title: Option<&'a str>,
    pub author_sort: Option<&'a str>,
    pub custom_cover_jpeg: Option<&'a [u8]>,
    pub auto_generate_cover: bool,
    pub override_css: Option<&'a str>,
    pub auto_drop_caps: bool,
    pub generate_xray: bool,
    pub generate_wordwise: bool,
    pub wordwise_difficulty: u8,
}

impl Default for EpubCompileOverrides<'_> {
    fn default() -> Self {
        Self {
            series: None,
            series_index: None,
            description: None,
            publisher: None,
            pub_date: None,
            language: None,
            tags: &[],
            sort_title: None,
            author_sort: None,
            custom_cover_jpeg: None,
            auto_generate_cover: false,
            override_css: None,
            auto_drop_caps: false,
            generate_xray: true,
            generate_wordwise: true,
            wordwise_difficulty: 5,
        }
    }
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

    let id_uuid = Uuid::parse_str(identity).unwrap_or_else(|_| Uuid::new_v4());
    let synthetic_id = id_uuid.simple().to_string().to_uppercase();
    let (eff_asin, eff_cde) =
        crate::engine::kfx::resolve_asin_and_cde(asin, synthetic_id, "EBOK", "PDOC");

    // Auto-route native Kindle Dictionary EPUBs
    if is_dictionary_epub_opf(&opf_doc) {
        drop(archive);
        let summary = compile_dictionary_epub_to_kfx(
            epub_path,
            output,
            title,
            author,
            identity,
            asin,
            |msg, frac| progress(msg, 0.03 + 0.92 * frac.clamp(0.0, 1.0)),
        )?;
        progress("Generating cover thumbnail sidecar", 0.96);
        let sidecars = generate_sidecar_bundle(
            "book",
            &eff_asin,
            eff_cde,
            overrides.custom_cover_jpeg.filter(|b| !b.is_empty()),
            &[],
        );
        progress("Kindle Dictionary ready", 1.0);
        return Ok((summary, sidecars));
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

    // Auto-route Fixed-Layout / Pre-paginated EPUBs (with Region Magnification, spreads & dual reading orders)
    if rich_meta.is_fixed_layout {
        let fxl_opts = ComicKfxOptions {
            extra_metadata: crate::engine::kfx_comic::ComicExtraMetadata {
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
                    n.is_element()
                        && n.tag_name().name() == "item"
                        && n.attribute("id") == Some(cov_id)
                })
                .and_then(|n| n.attribute("href"))
        {
            let cov_zip = resolve_zip_relative(&opf_path, cov_href);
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
            if let Ok(gen_cov) = crate::engine::covers::generate_typographic_cover_jpeg(
                title,
                author,
                badge.as_deref(),
            ) {
                fxl_cover_bytes = Some(gen_cov);
            }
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
            generate_sidecar_bundle("book", &eff_asin, eff_cde, fxl_cover_bytes.as_deref(), &[]);
        progress("Fixed-layout KFX ready", 1.0);
        return Ok((summary, sidecars));
    }

    // Extract language, sort hints, cover id, manifest, spine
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
            let resolved = resolve_zip_relative(&opf_path, href);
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

    // Parse nav.xhtml ONCE (and toc.ncx ONCE if needed) to extract TOC, page-list, landmarks, LOI & LOT.
    progress("Reading metadata, TOC, page list & landmarks", 0.06);
    let nav_dom: Option<(RcDom, &str)> = nav_href.as_deref().and_then(|path| {
        let bytes = read_zip_entry(&mut archive, path)?;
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
        && let Some(ncx_path) = ncx_href.as_deref()
        && let Some(ncx_bytes) = read_zip_entry(&mut archive, ncx_path)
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
        &opf_doc,
        &opf_path,
    );
    let nav_loi = nav_dom
        .as_ref()
        .map(|(dom, path)| parse_nav_list_entries_from_dom(&dom.document, path, "loi"))
        .unwrap_or_default();
    let nav_lot = nav_dom
        .as_ref()
        .map(|(dom, path)| parse_nav_list_entries_from_dom(&dom.document, path, "lot"))
        .unwrap_or_default();
    drop(nav_dom);

    // Pre-parse all manifest CSS stylesheets once + optional override CSS once for zero-reparse sharing.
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
        if let Some(bytes) = read_zip_entry(&mut archive, &css_path) {
            let css_text = String::from_utf8_lossy(&bytes);
            let fonts = extract_font_face_declarations(&css_text, &css_path);
            let mut sheet = CssSheet::default();
            sheet.parse_css_with_base(&css_text, Some(&css_path));
            css_cache_map.insert(css_path, (sheet, fonts));
        }
    }
    let css_cache = Arc::new(css_cache_map);
    let override_sheet: Option<CssSheet> = overrides
        .override_css
        .filter(|c| !c.trim().is_empty())
        .map(|extra_css| {
            let mut s = CssSheet::default();
            s.parse_css(extra_css);
            s
        });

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
    let mut builder = EpubBuilder::new(&mut spool);

    // Optional cover section (c0) — reuse already-read `cover_raw_bytes` without re-reading ZIP.
    let mut cover_res_name: Option<String> = None;
    let mut cover_template_eid: Option<i64> = None;
    let registered_cover = if using_override_cover {
        cover_raw_bytes
            .as_deref()
            .and_then(|raw| builder.register_raw_image("__custom_cover__.jpg", raw.to_vec()))
    } else if let (Some(cov_path), Some(raw)) =
        (cover_zip_path.as_deref(), cover_raw_bytes.as_deref())
    {
        builder.register_raw_image(cov_path, raw.to_vec())
    } else {
        None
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
            body_writing_mode_sid: None,
        });
        cover_res_name = Some(res_name);
        cover_template_eid = Some(tpl_eid);
    }

    // Phase 1: Parse spine XHTML documents into Send `DraftChapter` ASTs (parallel when >= 4 chapters).
    let total_chapters = spine_files.len().max(1);
    let max_workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .clamp(1, 8);
    let mut extra_zips: Vec<zip::ZipArchive<File>> = Vec::new();

    let drafts: Vec<Option<DraftChapter>> = if spine_files.len() >= 4 && max_workers > 1 {
        let workers = max_workers.min(spine_files.len());
        extra_zips.reserve(workers - 1);
        for _ in 1..workers {
            extra_zips.push(zip::ZipArchive::new(File::open(epub_path)?)?);
        }

        let next_idx = AtomicUsize::new(0);
        let phase1_progress =
            crate::engine::progress::ParallelProgress::new(spine_files.len(), workers);
        let slots: Vec<Mutex<Option<DraftChapter>>> =
            (0..spine_files.len()).map(|_| Mutex::new(None)).collect();
        let first_err: Mutex<Option<anyhow::Error>> = Mutex::new(None);
        let mut worker_panicked = false;

        progress(&format!("Converting chapter 1 of {total_chapters}"), 0.10);
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            let mut zip_refs: Vec<&mut zip::ZipArchive<File>> = Vec::with_capacity(workers);
            zip_refs.push(&mut archive);
            for z in &mut extra_zips {
                zip_refs.push(z);
            }

            for worker_zip in zip_refs {
                let next_ref = &next_idx;
                let prog_ref = &phase1_progress;
                let slots_ref = &slots;
                let err_ref = &first_err;
                let spine_ref = &spine_files;
                let cache_arc = Arc::clone(&css_cache);
                let ov_ref = override_sheet.as_ref();
                let auto_drop_caps = overrides.auto_drop_caps;
                handles.push(scope.spawn(move || {
                    let _guard = prog_ref.worker_guard();
                    loop {
                        let idx = next_ref.fetch_add(1, AtomicOrdering::Relaxed);
                        if idx >= spine_ref.len() {
                            break;
                        }
                        if err_ref.lock().is_ok_and(|e| e.is_some()) {
                            break;
                        }
                        let doc_path = &spine_ref[idx];
                        match parse_chapter_draft(
                            doc_path,
                            worker_zip,
                            &cache_arc,
                            ov_ref,
                            auto_drop_caps,
                        ) {
                            Ok(Some(draft)) => {
                                if let Ok(mut slot) = slots_ref[idx].lock() {
                                    *slot = Some(draft);
                                }
                            }
                            Ok(None) => {}
                            Err(e) => {
                                if let Ok(mut err_slot) = err_ref.lock()
                                    && err_slot.is_none()
                                {
                                    *err_slot = Some(e);
                                }
                                break;
                            }
                        }
                        prog_ref.inc();
                    }
                }));
            }

            phase1_progress.wait_and_report(
                None,
                crate::engine::progress::DEFAULT_PROGRESS_INTERVAL,
                |done, tot| {
                    progress(
                        &format!("Converting chapter {done} of {tot}"),
                        0.10 + 0.46 * (done as f32 / tot as f32),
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
            bail!("A background EPUB chapter worker panicked unexpectedly.");
        }
        if let Some(err) = first_err.into_inner().ok().flatten() {
            return Err(err);
        }
        slots
            .into_iter()
            .map(|s| s.into_inner().ok().flatten())
            .collect()
    } else {
        let mut out = Vec::with_capacity(spine_files.len());
        let mut chapter_throttler = crate::engine::progress::ProgressThrottler::default_cadence();
        for (idx, doc_path) in spine_files.iter().enumerate() {
            let done = idx + 1;
            if chapter_throttler.should_emit(done, total_chapters) {
                progress(
                    &format!("Converting chapter {done} of {total_chapters}"),
                    0.10 + 0.46 * (done as f32 / total_chapters as f32),
                );
            }
            out.push(parse_chapter_draft(
                doc_path,
                &mut archive,
                &css_cache,
                override_sheet.as_ref(),
                overrides.auto_drop_caps,
            )?);
        }
        out
    };
    drop(override_sheet);
    drop(css_cache);

    // Phase 2: Collect unique embedded image paths in deterministic chapter + encounter order
    // and decode/transcode in parallel (bounded by DecodeBudget) before storing in MediaSpool.
    let mut unique_images: Vec<String> = Vec::new();
    {
        let mut seen_img_paths: FxHashSet<&str> = FxHashSet::default();
        for ch in drafts.iter().flatten() {
            for path in &ch.referenced_images {
                if !builder.image_by_path.contains_key(path.as_str())
                    && seen_img_paths.insert(path.as_str())
                {
                    unique_images.push(path.clone());
                }
            }
        }
    }

    if unique_images.len() >= 2 && max_workers > 1 {
        let img_count = unique_images.len();
        progress(&format!("Optimizing image 1 of {img_count}"), 0.56);
        let img_workers = max_workers.min(img_count);
        while extra_zips.len() + 1 < img_workers {
            extra_zips.push(zip::ZipArchive::new(File::open(epub_path)?)?);
        }

        struct PreparedImage {
            width: u32,
            height: u32,
            has_rst_marker: bool,
            blob: MediaBlob,
        }
        let budget = DecodeBudget::new(MAX_INFLIGHT_DECODE_BYTES);
        let spool_mtx = Mutex::new(&mut *builder.spool);
        let next_img = AtomicUsize::new(0);
        let img_progress = crate::engine::progress::ParallelProgress::new(img_count, img_workers);
        let img_slots: Vec<Mutex<Option<PreparedImage>>> =
            (0..img_count).map(|_| Mutex::new(None)).collect();
        let mut img_panicked = false;

        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(img_workers);
            let mut zip_refs: Vec<&mut zip::ZipArchive<File>> = Vec::with_capacity(img_workers);
            zip_refs.push(&mut archive);
            for z in extra_zips.iter_mut().take(img_workers - 1) {
                zip_refs.push(z);
            }

            for worker_zip in zip_refs {
                let next_ref = &next_img;
                let prog_ref = &img_progress;
                let slots_ref = &img_slots;
                let paths_ref = &unique_images;
                let budget_ref = &budget;
                let spool_ref = &spool_mtx;
                handles.push(scope.spawn(move || {
                    let _guard = prog_ref.worker_guard();
                    loop {
                        let idx = next_ref.fetch_add(1, AtomicOrdering::Relaxed);
                        if idx >= img_count {
                            break;
                        }
                        if let Some(raw) = read_zip_entry(worker_zip, &paths_ref[idx])
                            && let Some((w, h, encoded)) =
                                transcode_epub_image(raw, Some(budget_ref))
                        {
                            let has_rst_marker = jpeg_scan_has_restart_marker(&encoded);
                            if let Ok(mut sp) = spool_ref.lock()
                                && let Ok(blob) = sp.store(encoded)
                                && let Ok(mut slot) = slots_ref[idx].lock()
                            {
                                *slot = Some(PreparedImage {
                                    width: w,
                                    height: h,
                                    has_rst_marker,
                                    blob,
                                });
                            }
                        }
                        prog_ref.inc();
                    }
                }));
            }

            img_progress.wait_and_report(
                None,
                crate::engine::progress::DEFAULT_PROGRESS_INTERVAL,
                |done, tot| {
                    progress(
                        &format!("Optimizing image {done} of {tot}"),
                        0.56 + 0.12 * (done as f32 / tot as f32),
                    );
                },
            );

            for h in handles {
                if h.join().is_err() {
                    img_panicked = true;
                }
            }
        });

        if img_panicked {
            bail!("A background EPUB image worker panicked unexpectedly.");
        }

        for (path, slot) in unique_images.into_iter().zip(img_slots) {
            if let Some(img) = slot.into_inner().ok().flatten() {
                builder.register_prepared_image(
                    &path,
                    img.width,
                    img.height,
                    img.has_rst_marker,
                    img.blob,
                );
            }
        }
    } else if !unique_images.is_empty() {
        let img_count = unique_images.len();
        let mut img_throttler = crate::engine::progress::ProgressThrottler::default_cadence();
        for (idx, path) in unique_images.into_iter().enumerate() {
            let done = idx + 1;
            if img_throttler.should_emit(done, img_count) {
                progress(
                    &format!("Optimizing image {done} of {img_count}"),
                    0.56 + 0.12 * (done as f32 / img_count as f32),
                );
            }
            builder.register_image(&mut archive, &path);
        }
    }
    drop(extra_zips);

    // Phase 3: Fast deterministic sequential EID assignment, target registration & KVG path merging.
    let draft_total = drafts.len().max(1);
    let mut finalize_throttler = crate::engine::progress::ProgressThrottler::default_cadence();
    for (idx, draft_opt) in drafts.into_iter().enumerate() {
        let done = idx + 1;
        if finalize_throttler.should_emit_strided(done, draft_total, 4) {
            progress(
                &format!("Finalizing chapter {done} of {draft_total} & cross-references"),
                0.69 + 0.05 * (done as f32 / draft_total as f32),
            );
        }
        let Some(draft) = draft_opt else {
            continue;
        };
        finalize_draft_chapter(
            idx,
            draft,
            &mut builder,
            cover_zip_path.as_deref(),
            cover_res_name.as_deref(),
            cover_template_eid,
            using_override_cover,
        );
    }

    if builder.sections.is_empty() {
        bail!("This EPUB contains no readable text or images.");
    }

    // Load verified embedded TTF/OTF publisher fonts referenced by @font-face
    if !builder.font_specs.is_empty() {
        let font_n = builder.font_specs.len();
        progress(
            &format!(
                "Loading {font_n} embedded publisher {}",
                if font_n == 1 { "font" } else { "fonts" }
            ),
            0.75,
        );
    }
    let embedded_fonts = load_embedded_fonts(&mut archive, &builder.font_specs);

    // Free unused chapter plain texts before building the KFX Ion AST (exact KFX PID runs are
    // collected directly during `build_reflowable_container` so X-Ray & Word Wise offsets align
    // character-for-character with Kindle's `YJPosition` PID space).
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
        0.77,
    );

    let sidecar_opts = SidecarOptions {
        generate_xray: overrides.generate_xray,
        generate_wordwise: overrides.generate_wordwise,
        wordwise_difficulty: overrides.wordwise_difficulty.clamp(1, 5),
    };
    let collect_pid_runs = sidecar_opts.generate_xray || sidecar_opts.generate_wordwise;

    // Assemble final CONT v2 KFX container and collect exact untruncated KFX PID text runs
    builder.spool.flush()?;
    let (mut container, max_pid, pid_runs) = build_reflowable_container(
        builder,
        &toc_entries,
        &page_list,
        &landmarks,
        &nav_loi,
        &nav_lot,
        embedded_fonts,
        &spine_files,
        &rich_meta,
        effective_title_sort.as_deref(),
        effective_author_sort.as_deref(),
        cover_res_name.as_deref(),
        cover_template_eid,
        title,
        author,
        &language,
        rtl,
        identity,
        asin,
        collect_pid_runs,
    );

    // Build Kindle USB sidecars (X-Ray .asc, Word Wise .kll, lockscreen cover thumbnail) using exact KFX PIDs
    progress("Generating X-Ray, Word Wise & cover sidecars", 0.80);
    let sidecars = generate_sidecar_bundle_from_pid_runs_with_progress(
        "book",
        &eff_asin,
        &container.container_id,
        eff_cde,
        cover_raw_bytes.as_deref(),
        &pid_runs,
        max_pid,
        sidecar_opts,
        |done, total| {
            let pct = ((done as f32 / total.max(1) as f32) * 100.0).round() as u32;
            progress(
                &format!("Generating X-Ray, Word Wise & cover sidecars ({pct}%)"),
                0.80 + 0.08 * (done as f32 / total.max(1) as f32),
            );
        },
    );
    drop(pid_runs);

    progress("Streaming KFX file to disk", 0.89);
    let (expected_len, payload_sha1) =
        container.write_to_file_with_progress(output, |written, total| {
            let frac = if total > 0 {
                (written as f32 / total as f32).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let label = crate::engine::progress::format_bytes_progress(
                "Streaming KFX file to disk",
                written,
                total,
            );
            progress(&label, 0.89 + 0.10 * frac);
        })?;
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
    spool: &'a mut MediaSpool,
    next_eid: i64,
    sections: Vec<ChapterSection>,
    images: Vec<ImageAsset>,
    image_by_path: FxHashMap<String, (String, u32, u32)>,
    gradient_by_key: FxHashMap<CssGradient, String>,
    native_gradients: Vec<(String, CssGradient)>,
    native_gradient_by_key: FxHashMap<CssGradient, String>,
    targets: TargetMap,
    headings: Vec<HeadingEntry>,
    path_bundle: PathBundleBuilder,
    font_specs: Vec<FontFaceSpec>,
    seen_font_keys: FxHashSet<(String, bool, bool, String)>,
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

fn transcode_epub_image(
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
    let rgb = into_flatten_to_rgb(decoded);
    let encoded = encode_opaque_jpeg_rgb(&rgb, 90).ok()?;
    Some((w, h, encoded))
}

impl<'a> EpubBuilder<'a> {
    fn new(spool: &'a mut MediaSpool) -> Self {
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

    fn push_font_spec(&mut self, spec: FontFaceSpec) {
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

    fn insert_doc_target(&mut self, doc_path: &str, eid: i64, overwrite: bool) {
        if let Some((doc_eid, _)) = self.targets.get_mut(doc_path) {
            if overwrite || doc_eid.is_none() {
                *doc_eid = Some(eid);
            }
        } else {
            self.targets
                .insert(doc_path.to_owned(), (Some(eid), FxHashMap::default()));
        }
    }

    fn insert_frag_target(&mut self, doc_path: &str, frag: String, eid: i64) {
        if let Some((_, frags)) = self.targets.get_mut(doc_path) {
            frags.entry(frag).or_insert(eid);
        } else {
            let mut frags = FxHashMap::default();
            frags.insert(frag, eid);
            self.targets.insert(doc_path.to_owned(), (None, frags));
        }
    }

    fn register_prepared_image(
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

    fn register_image(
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

    fn register_raw_image(&mut self, key: &str, raw: Vec<u8>) -> Option<(String, u32, u32)> {
        if let Some(existing) = self.image_by_path.get(key) {
            return Some(existing.clone());
        }
        let (w, h, bytes) = transcode_epub_image(raw, None)?;
        let has_rst_marker = jpeg_scan_has_restart_marker(&bytes);
        let blob = self.spool.store(bytes).ok()?;
        Some(self.register_prepared_image(key, w, h, has_rst_marker, blob))
    }

    fn register_gradient_image(&mut self, grad: &CssGradient) -> Option<String> {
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

    fn register_native_gradient(&mut self, grad: &CssGradient) -> Option<String> {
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

fn extract_first_image_from_xhtml(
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

#[derive(Clone, Default)]
struct BlockContext {
    in_blockquote: bool,
    list_depth: usize,
    container_depth: usize,
    inherited_align: Option<u8>,
    inherited_italic: bool,
    inherited_bold: bool,
    inherited_text_color: Option<u32>,
    inherited_text_shadow: Option<ShadowSpec>,
    inherited_font_family: Option<String>,
    inherited_writing_mode_sid: Option<u32>,
    inherited_bidi_unicode_sid: Option<u32>,
    inherited_hyphens: Option<bool>,
    footnote_role: Option<FootnoteRole>,
    footnote_tagged_by_ancestor: bool,
    in_sidebar: bool,
    sidebar_tagged_by_ancestor: bool,
    in_figure: bool,
    dir_sid: Option<u32>,
}

// ============================================================================
// Send Intermediate Chapter AST (enables Parallel Spine Parsing & Image Transcoding)
// ============================================================================

struct DraftTableCaption {
    id: Option<String>,
    text: String,
    style: StyleKey,
    spans: Vec<InlineSpan>,
}

struct DraftTableCell {
    id: Option<String>,
    is_header: bool,
    colspan: u16,
    rowspan: u16,
    cell_style: StyleKey,
    text: String,
    text_style: StyleKey,
    spans: Vec<InlineSpan>,
}

struct DraftTableRow {
    cells: Vec<DraftTableCell>,
}

struct DraftListItem {
    id: Option<String>,
    children: Vec<DraftItem>,
}

enum DraftItem {
    PendingId(String),
    PendingBg(String),
    Text {
        id: Option<String>,
        text: String,
        style: StyleKey,
        heading_level: Option<u8>,
        spans: Vec<InlineSpan>,
        footnote_role: Option<FootnoteRole>,
        is_sidebar: bool,
        is_caption: bool,
    },
    Image {
        id: Option<String>,
        zip_path: String,
        alt: String,
        style: StyleKey,
    },
    Kvg {
        id: Option<String>,
        drawing: KvgDrawing,
        style: StyleKey,
    },
    Math {
        id: Option<String>,
        block: MathMlBlock,
        style: StyleKey,
    },
    Hr {
        id: Option<String>,
        style: StyleKey,
    },
    List {
        id: Option<String>,
        ordered: bool,
        depth: usize,
        list_style_kind: Option<ListStyleKind>,
        rich: Option<Box<RichCssProps>>,
        items: Vec<DraftListItem>,
    },
    Table {
        id: Option<String>,
        caption: Option<Box<DraftTableCaption>>,
        border_collapse: bool,
        metrics: TableMetrics,
        rows: Vec<(bool, DraftTableRow)>, // (is_header_row, row) in exact DOM order
        style: Box<StyleKey>,
    },
    Figcaption {
        clean_cap: String,
        items: Vec<DraftItem>,
    },
    Container {
        id: Option<String>,
        style: StyleKey,
        is_sidebar: bool,
        footnote_role: Option<FootnoteRole>,
        items: Vec<DraftItem>,
    },
}

struct DraftChapter {
    doc_path: String,
    items: Vec<DraftItem>,
    referenced_images: Vec<String>,
    local_paths: PathBundleBuilder,
    font_specs: Vec<FontFaceSpec>,
    plain_text_buf: String,
    chapter_heading: Option<String>,
    has_vertical_writing: bool,
    has_horizontal_writing: bool,
    body_writing_mode_sid: Option<u32>,
    has_mathml: bool,
    has_ruby: bool,
    has_footnotes: bool,
}

struct DraftWalkState<'a> {
    doc_path: String,
    sheet: &'a ChapterCss<'a>,
    items: Vec<DraftItem>,
    referenced_images: Vec<String>,
    local_paths: PathBundleBuilder,
    plain_text_buf: String,
    chapter_heading: Option<String>,
    auto_drop_caps: bool,
    just_saw_heading: bool,
    has_vertical_writing: bool,
    has_horizontal_writing: bool,
    body_writing_mode_sid: Option<u32>,
    has_mathml: bool,
    has_ruby: bool,
    has_footnotes: bool,
}

impl<'a> DraftWalkState<'a> {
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

fn parse_chapter_draft(
    doc_path: &str,
    archive: &mut zip::ZipArchive<File>,
    css_cache: &CssCache,
    override_sheet: Option<&CssSheet>,
    auto_drop_caps: bool,
) -> Result<Option<DraftChapter>> {
    let Some(html_bytes) = read_zip_entry(archive, doc_path) else {
        return Ok(None);
    };
    let dom = parse_document(RcDom::default(), ParseOpts::default())
        .from_utf8()
        .read_from(&mut Cursor::new(html_bytes.as_slice()))
        .context("Failed to parse EPUB HTML document")?;

    // Build zero-copy ChapterCss borrowing cached sheets and parsing only inline <style> or unlisted CSS.
    let mut chapter_css = ChapterCss::default();
    let mut font_specs = Vec::new();
    collect_chapter_css(
        &dom.document,
        doc_path,
        archive,
        css_cache,
        &mut chapter_css,
        &mut font_specs,
    );
    if let Some(ov) = override_sheet
        && !ov.is_empty()
    {
        chapter_css.layers.push(CssLayer::Borrowed(ov));
    }

    let mut doc_state = DraftWalkState {
        doc_path: doc_path.to_owned(),
        sheet: &chapter_css,
        items: Vec::new(),
        referenced_images: Vec::new(),
        local_paths: PathBundleBuilder::default(),
        plain_text_buf: String::new(),
        chapter_heading: None,
        auto_drop_caps,
        just_saw_heading: false,
        has_vertical_writing: false,
        has_horizontal_writing: false,
        body_writing_mode_sid: None,
        has_mathml: false,
        has_ruby: false,
        has_footnotes: false,
    };
    walk_dom_blocks(&dom.document, &mut doc_state, BlockContext::default());

    Ok(Some(DraftChapter {
        doc_path: doc_state.doc_path,
        items: doc_state.items,
        referenced_images: doc_state.referenced_images,
        local_paths: doc_state.local_paths,
        font_specs,
        plain_text_buf: doc_state.plain_text_buf,
        chapter_heading: doc_state.chapter_heading,
        has_vertical_writing: doc_state.has_vertical_writing,
        has_horizontal_writing: doc_state.has_horizontal_writing,
        body_writing_mode_sid: doc_state.body_writing_mode_sid,
        has_mathml: doc_state.has_mathml,
        has_ruby: doc_state.has_ruby,
        has_footnotes: doc_state.has_footnotes,
    }))
}

struct FinalizeState<'a, 'b> {
    doc_path: &'a str,
    builder: &'a mut EpubBuilder<'b>,
    path_remap: &'a [usize],
    used_resources: BTreeSet<String>,
    illustrated_triggers: Vec<IllustratedTrigger>,
    pending_illustrated_bg: Option<(String, u32, u32)>,
    first_eid: Option<i64>,
    pending_ids: Vec<String>,
}

/// On Kindle KRF4 hardware, placing `$479 background_image` on the same `$270` container as
/// borders (`$83..$97`) or `box-shadow` (`$496`) causes the renderer to suppress those frame
/// decorations, and `$479` does not clip to `$459..$462` border-radius. Splitting into Outer
/// (flush square borders/shadow) -> Inner (`$479` opaque JPEG) keeps borders and drop shadows
/// cleanly framed around the gradient with zero corner overhang or black PNG artifacts.
fn needs_bg_image_frame_split(style: &StyleKey) -> bool {
    if style.is_inline {
        return false;
    }
    style.rich.as_deref().is_some_and(|r| {
        r.bg_image_res.is_some()
            && (r.border_all.is_some()
                || r.border_top.is_some()
                || r.border_left.is_some()
                || r.border_bottom.is_some()
                || r.border_right.is_some()
                || r.box_shadow.is_some())
    })
}

fn split_bg_frame_style(mut inner: StyleKey) -> (StyleKey, StyleKey) {
    let mut outer = StyleKey {
        margin_top_milli: inner.margin_top_milli,
        margin_bottom_milli: inner.margin_bottom_milli,
        margin_left_pct_x10: inner.margin_left_pct_x10,
        margin_right_pct_x10: inner.margin_right_pct_x10,
        width_pct: inner.width_pct,
        keep_with_next: inner.keep_with_next,
        ..Default::default()
    };
    inner.margin_top_milli = 0;
    inner.margin_bottom_milli = 0;
    inner.margin_left_pct_x10 = 0;
    inner.margin_right_pct_x10 = 0;
    inner.width_pct = 0;
    inner.keep_with_next = false;

    if let Some(ir) = inner.rich.as_deref_mut() {
        // KRF4 `$479 background_image` renders as an unclipped rectangle; omit border-radius on
        // both inner `$479` and its immediate outer frame so borders/shadows stay flush with the
        // image corners instead of curving away from a square JPEG.
        ir.border_radius_pt_x10 = None;
        let mut or = RichCssProps {
            border_all: ir.border_all.take(),
            border_top: ir.border_top.take(),
            border_left: ir.border_left.take(),
            border_bottom: ir.border_bottom.take(),
            border_right: ir.border_right.take(),
            box_shadow: ir.box_shadow.take(),
            break_before: ir.break_before.take(),
            break_after: ir.break_after.take(),
            break_inside: ir.break_inside.take(),
            keep_lines_together: ir.keep_lines_together.take(),
            float_sid: ir.float_sid.take(),
            clear_sid: ir.clear_sid.take(),
            direction_sid: ir.direction_sid,
            writing_mode_sid: ir.writing_mode_sid,
            ..Default::default()
        };
        if or.box_shadow.is_some() {
            // Give shadowed outer wrappers a faint 3% alpha fill matching the gradient/background
            // tone so Kindle KRF4 always paints the outer geometry and casts `$496`.
            let fallback = ir
                .bg_gradient
                .as_ref()
                .map(gradient_fallback_argb)
                .or(ir.bg_color)
                .unwrap_or(0xFF00_0000);
            or.bg_color = Some((fallback & 0x00FF_FFFF) | 0x0800_0000);
        }
        ir.bg_color = None;
        outer.rich = Some(Box::new(or));
    }

    (outer, inner)
}

impl<'a, 'b> FinalizeState<'a, 'b> {
    fn resolve_style_backgrounds(&mut self, style: &mut StyleKey) {
        if style.is_inline {
            return;
        }
        let Some(r) = style.rich.as_deref_mut() else {
            return;
        };
        if let Some(ref grad) = r.bg_gradient {
            if let Some(grad_name) = self.builder.register_native_gradient(grad) {
                r.bg_gradient_name = Some(grad_name);
                r.bg_image_res = None;
            } else if let Some(res_name) = self.builder.register_gradient_image(grad) {
                self.used_resources.insert(res_name.clone());
                r.bg_image_res = Some(res_name);
            }
        } else if let Some(ref zip_path) = r.background_image_href
            && let Some((res_name, _, _)) = self.builder.image_by_path.get(zip_path).cloned()
        {
            self.used_resources.insert(res_name.clone());
            r.bg_image_res = Some(res_name);
        }
    }

    fn record_eid(&mut self, eid: i64, local_id: Option<&str>) {
        if self.first_eid.is_none() {
            self.first_eid = Some(eid);
        }
        if let Some((res_name, width, height)) = self.pending_illustrated_bg.take() {
            self.used_resources.insert(res_name.clone());
            self.illustrated_triggers.push(IllustratedTrigger {
                anchor_eid: eid,
                res_name,
                width,
                height,
            });
        }
        for pid in self.pending_ids.drain(..) {
            self.builder.insert_frag_target(self.doc_path, pid, eid);
        }
        if let Some(id) = local_id
            && !id.is_empty()
        {
            self.builder
                .insert_frag_target(self.doc_path, id.to_owned(), eid);
        }
    }

    fn remap_drawing(&self, drawing: &mut KvgDrawing) {
        for sh in &mut drawing.shapes {
            sh.path_index = self.path_remap[sh.path_index];
        }
    }

    fn finalize_items(&mut self, draft_items: Vec<DraftItem>, out: &mut Vec<StoryItem>) {
        for item in draft_items {
            match item {
                DraftItem::PendingId(id) => {
                    self.pending_ids.push(id);
                }
                DraftItem::PendingBg(zip_path) => {
                    if let Some((res_name, w, h)) = self.builder.image_by_path.get(&zip_path) {
                        let (res_name, w, h) = (res_name.clone(), *w, *h);
                        self.pending_illustrated_bg = Some((res_name, w, h));
                    }
                }
                DraftItem::Text {
                    id,
                    text,
                    mut style,
                    heading_level,
                    spans,
                    footnote_role,
                    is_sidebar,
                    is_caption,
                } => {
                    self.resolve_style_backgrounds(&mut style);
                    if needs_bg_image_frame_split(&style) {
                        let (outer_style, inner_style) = split_bg_frame_style(style);
                        let outer_eid = self.builder.alloc_eid();
                        let text_eid = self.builder.alloc_eid();
                        self.record_eid(outer_eid, id.as_deref());
                        if let Some(lvl) = heading_level {
                            self.builder.headings.push(HeadingEntry {
                                level: lvl,
                                eid: text_eid,
                            });
                        }
                        out.push(StoryItem::Container {
                            eid: outer_eid,
                            style: outer_style,
                            is_sidebar,
                            footnote_role,
                            items: vec![StoryItem::Text(TextBlock {
                                eid: text_eid,
                                text,
                                style: inner_style,
                                heading_level,
                                spans,
                                footnote_role: None,
                                is_sidebar: false,
                                is_caption,
                            })],
                        });
                    } else {
                        let eid = self.builder.alloc_eid();
                        self.record_eid(eid, id.as_deref());
                        if let Some(lvl) = heading_level {
                            self.builder.headings.push(HeadingEntry { level: lvl, eid });
                        }
                        out.push(StoryItem::Text(TextBlock {
                            eid,
                            text,
                            style,
                            heading_level,
                            spans,
                            footnote_role,
                            is_sidebar,
                            is_caption,
                        }));
                    }
                }
                DraftItem::Image {
                    id,
                    zip_path,
                    alt,
                    mut style,
                } => {
                    let Some((res_name, w, h)) = self.builder.image_by_path.get(&zip_path).cloned()
                    else {
                        continue;
                    };
                    self.resolve_style_backgrounds(&mut style);
                    self.used_resources.insert(res_name.clone());
                    let eid = self.builder.alloc_eid();
                    self.record_eid(eid, id.as_deref());
                    out.push(StoryItem::Image {
                        eid,
                        res_name,
                        alt,
                        style,
                        pan_zoom: w >= 400 || h >= 400,
                    });
                }
                DraftItem::Kvg {
                    id,
                    mut drawing,
                    mut style,
                } => {
                    self.resolve_style_backgrounds(&mut style);
                    self.remap_drawing(&mut drawing);
                    let eid = self.builder.alloc_eid();
                    self.record_eid(eid, id.as_deref());
                    out.push(StoryItem::Kvg {
                        eid,
                        drawing,
                        style,
                    });
                }
                DraftItem::Math {
                    id,
                    mut block,
                    mut style,
                } => {
                    self.resolve_style_backgrounds(&mut style);
                    self.builder.has_mathml = true;
                    self.remap_drawing(&mut block.kvg_preview);
                    let eid = self.builder.alloc_eid();
                    let seg_eid = self.builder.alloc_eid();
                    let kvg_eid = self.builder.alloc_eid();
                    self.record_eid(eid, id.as_deref());
                    out.push(StoryItem::Math {
                        eid,
                        seg_eid,
                        kvg_eid,
                        block,
                        style,
                    });
                }
                DraftItem::Hr { id, mut style } => {
                    self.resolve_style_backgrounds(&mut style);
                    let eid = self.builder.alloc_eid();
                    self.record_eid(eid, id.as_deref());
                    out.push(StoryItem::Hr { eid, style });
                }
                DraftItem::List {
                    id,
                    ordered,
                    depth,
                    list_style_kind,
                    rich,
                    items: draft_lis,
                } => {
                    let list_eid = self.builder.alloc_eid();
                    let li_eids: Vec<i64> = (0..draft_lis.len())
                        .map(|_| self.builder.alloc_eid())
                        .collect();
                    let mut list_items = Vec::with_capacity(draft_lis.len());
                    for (draft_li, li_eid) in draft_lis.into_iter().zip(li_eids) {
                        if let Some(ref lid) = draft_li.id {
                            self.pending_ids.push(lid.clone());
                        }
                        let mut children = Vec::new();
                        self.finalize_items(draft_li.children, &mut children);
                        if !children.is_empty() {
                            let is_single_text =
                                children.len() == 1 && matches!(children[0], StoryItem::Text(_));
                            if !is_single_text {
                                self.record_eid(li_eid, draft_li.id.as_deref());
                            }
                            list_items.push(ListItemData {
                                eid: li_eid,
                                children,
                            });
                        }
                    }
                    if !list_items.is_empty() {
                        let mut list_style = StyleKey {
                            font_size_milli: 1000,
                            line_height_milli: 1000,
                            margin_top_milli: if depth == 0 { 320 } else { 0 },
                            margin_bottom_milli: if depth == 0 { 320 } else { 0 },
                            rich,
                            ..Default::default()
                        };
                        self.resolve_style_backgrounds(&mut list_style);
                        self.record_eid(list_eid, id.as_deref());
                        out.push(StoryItem::List {
                            eid: list_eid,
                            ordered,
                            depth,
                            list_style_kind,
                            style: list_style,
                            items: list_items,
                        });
                    }
                }
                DraftItem::Table {
                    id,
                    caption,
                    border_collapse,
                    metrics,
                    rows: draft_rows,
                    mut style,
                } => {
                    let mut caption_block = caption.map(|cap| {
                        let cap_eid = self.builder.alloc_eid();
                        self.record_eid(cap_eid, cap.id.as_deref());
                        TextBlock {
                            eid: cap_eid,
                            text: cap.text,
                            style: cap.style,
                            heading_level: None,
                            spans: cap.spans,
                            footnote_role: None,
                            is_sidebar: false,
                            is_caption: true,
                        }
                    });
                    let mut header_rows = Vec::new();
                    let mut body_rows = Vec::new();
                    for (is_header_row, draft_row) in draft_rows {
                        let mut cells = Vec::with_capacity(draft_row.cells.len());
                        for mut dc in draft_row.cells {
                            self.resolve_style_backgrounds(&mut dc.cell_style);
                            self.resolve_style_backgrounds(&mut dc.text_style);
                            let cell_eid = self.builder.alloc_eid();
                            let text_eid = self.builder.alloc_eid();
                            let target_cell_eid = if dc.text.is_empty() {
                                cell_eid
                            } else {
                                text_eid
                            };
                            self.record_eid(target_cell_eid, dc.id.as_deref());
                            cells.push(TableCellData {
                                cell_eid,
                                is_header: dc.is_header,
                                colspan: dc.colspan,
                                rowspan: dc.rowspan,
                                cell_style: dc.cell_style,
                                block: TextBlock {
                                    eid: text_eid,
                                    text: dc.text,
                                    style: dc.text_style,
                                    heading_level: None,
                                    spans: dc.spans,
                                    footnote_role: None,
                                    is_sidebar: false,
                                    is_caption: false,
                                },
                            });
                        }
                        if !cells.is_empty() {
                            let row_eid = self.builder.alloc_eid();
                            let row = TableRowData { row_eid, cells };
                            if is_header_row {
                                header_rows.push(row);
                            } else {
                                body_rows.push(row);
                            }
                        }
                    }
                    if header_rows.is_empty() && body_rows.is_empty() {
                        continue;
                    }
                    if let Some(ref mut cap) = caption_block {
                        self.resolve_style_backgrounds(&mut cap.style);
                    }
                    self.resolve_style_backgrounds(&mut style);
                    let table_eid = self.builder.alloc_eid();
                    self.record_eid(table_eid, id.as_deref());
                    if let Some(ref cap) = caption_block {
                        self.builder
                            .table_entries
                            .push((cap.text.clone(), table_eid));
                    }
                    let header_eid = (!header_rows.is_empty()).then(|| self.builder.alloc_eid());
                    let body_eid = (!body_rows.is_empty()).then(|| self.builder.alloc_eid());
                    out.push(StoryItem::Table {
                        eid: table_eid,
                        caption: caption_block.map(Box::new),
                        border_collapse,
                        metrics,
                        header_eid,
                        header_rows,
                        body_eid,
                        body_rows,
                        style,
                    });
                }
                DraftItem::Figcaption { clean_cap, items } => {
                    let prev_img_eid = out.last().and_then(|item| match item {
                        StoryItem::Image { eid, .. } | StoryItem::Kvg { eid, .. } => Some(*eid),
                        _ => None,
                    });
                    self.finalize_items(items, out);
                    if !clean_cap.is_empty() {
                        let target = prev_img_eid.or_else(|| {
                            out.last().and_then(|i| match i {
                                StoryItem::Text(tb) => Some(tb.eid),
                                _ => None,
                            })
                        });
                        if let Some(target_eid) = target {
                            self.builder.figure_entries.push((clean_cap, target_eid));
                        }
                    }
                }
                DraftItem::Container {
                    id,
                    mut style,
                    is_sidebar,
                    footnote_role,
                    items: draft_children,
                } => {
                    let saved_pending_ids = std::mem::take(&mut self.pending_ids);
                    let saved_pending_bg = self.pending_illustrated_bg.take();
                    let had_first_eid = self.first_eid.is_some();
                    let triggers_insert_pos = self.illustrated_triggers.len();

                    let mut children = Vec::with_capacity(draft_children.len());
                    self.finalize_items(draft_children, &mut children);

                    if children.is_empty() {
                        // Restore pending IDs and background trigger so nothing is dropped
                        // when a container has no renderable children.
                        let mut merged_ids = saved_pending_ids;
                        if let Some(cid) = id.filter(|s| !s.is_empty()) {
                            merged_ids.push(cid);
                        }
                        merged_ids.append(&mut self.pending_ids);
                        self.pending_ids = merged_ids;
                        if self.pending_illustrated_bg.is_none() {
                            self.pending_illustrated_bg = saved_pending_bg;
                        }
                        continue;
                    }

                    self.resolve_style_backgrounds(&mut style);
                    let container_eid = self.builder.alloc_eid();
                    if !had_first_eid {
                        self.first_eid = Some(container_eid);
                    }
                    if let Some((res_name, width, height)) = saved_pending_bg {
                        self.used_resources.insert(res_name.clone());
                        self.illustrated_triggers.insert(
                            triggers_insert_pos,
                            IllustratedTrigger {
                                anchor_eid: container_eid,
                                res_name,
                                width,
                                height,
                            },
                        );
                    }
                    for pid in saved_pending_ids {
                        self.builder
                            .insert_frag_target(self.doc_path, pid, container_eid);
                    }
                    if let Some(cid) = id.as_deref().filter(|s| !s.is_empty()) {
                        self.builder.insert_frag_target(
                            self.doc_path,
                            cid.to_owned(),
                            container_eid,
                        );
                    }
                    if needs_bg_image_frame_split(&style) {
                        let (outer_style, inner_style) = split_bg_frame_style(style);
                        let inner_eid = self.builder.alloc_eid();
                        out.push(StoryItem::Container {
                            eid: container_eid,
                            style: outer_style,
                            is_sidebar,
                            footnote_role,
                            items: vec![StoryItem::Container {
                                eid: inner_eid,
                                style: inner_style,
                                is_sidebar: false,
                                footnote_role: None,
                                items: children,
                            }],
                        });
                    } else {
                        out.push(StoryItem::Container {
                            eid: container_eid,
                            style,
                            is_sidebar,
                            footnote_role,
                            items: children,
                        });
                    }
                }
            }
        }
    }
}

fn finalize_draft_chapter(
    idx: usize,
    draft: DraftChapter,
    builder: &mut EpubBuilder<'_>,
    cover_zip_path: Option<&str>,
    cover_res_name: Option<&str>,
    cover_template_eid: Option<i64>,
    using_override_cover: bool,
) {
    let done = idx + 1;
    for spec in draft.font_specs {
        builder.push_font_spec(spec);
    }
    builder.has_vertical_writing |= draft.has_vertical_writing;
    builder.has_horizontal_writing |= draft.has_horizontal_writing;
    builder.has_mathml |= draft.has_mathml;
    builder.has_ruby |= draft.has_ruby;
    builder.has_footnotes |= draft.has_footnotes;

    let path_remap: Vec<usize> = draft
        .local_paths
        .paths
        .into_iter()
        .map(|p| builder.path_bundle.push_path(p))
        .collect();

    let mut items = Vec::with_capacity(draft.items.len());
    let (used_resources, illustrated_triggers, first_eid) = {
        let mut fstate = FinalizeState {
            doc_path: &draft.doc_path,
            builder,
            path_remap: &path_remap,
            used_resources: BTreeSet::new(),
            illustrated_triggers: Vec::new(),
            pending_illustrated_bg: None,
            first_eid: None,
            pending_ids: Vec::new(),
        };
        fstate.finalize_items(draft.items, &mut items);
        (
            fstate.used_resources,
            fstate.illustrated_triggers,
            fstate.first_eid,
        )
    };

    let plain_text = draft.plain_text_buf;
    let ch_title = draft
        .chapter_heading
        .unwrap_or_else(|| format!("Chapter {done}"));

    // Skip duplicate cover-only spine page if we already emitted a dedicated cover section
    // (including when a custom/auto-generated cover replaced the EPUB's original cover image).
    let is_orig_cover_image = |res_name: &str| {
        cover_zip_path.is_some_and(|cov| {
            builder
                .image_by_path
                .get(cov)
                .is_some_and(|(r, _, _)| r == res_name)
        })
    };
    if idx == 0
        && cover_res_name.is_some()
        && items.len() == 1
        && let StoryItem::Image { res_name, .. } = &items[0]
        && (Some(res_name.as_str()) == cover_res_name
            || (using_override_cover && is_orig_cover_image(res_name)))
    {
        if let Some(cov_eid) = cover_template_eid {
            builder.insert_doc_target(&draft.doc_path, cov_eid, true);
        }
        return;
    }

    if items.is_empty() {
        return;
    }

    if !plain_text.trim().is_empty() {
        builder.chapter_plain_texts.push((ch_title, plain_text));
    }

    let tpl_eid = builder.alloc_eid();
    let target_eid = first_eid.unwrap_or(tpl_eid);
    builder.insert_doc_target(&draft.doc_path, target_eid, false);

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
        body_writing_mode_sid: draft.body_writing_mode_sid,
    });
}

struct ClassesBuf<'a> {
    inline: [&'a str; 8],
    len: usize,
    overflow: Vec<&'a str>,
}

impl<'a> ClassesBuf<'a> {
    fn from_attr(attr: Option<&'a str>) -> Self {
        let mut buf = Self {
            inline: [""; 8],
            len: 0,
            overflow: Vec::new(),
        };
        if let Some(s) = attr {
            for tok in s.split_whitespace() {
                buf.push(tok);
            }
        }
        buf
    }

    fn push(&mut self, cls: &'a str) {
        if !self.overflow.is_empty() {
            self.overflow.push(cls);
        } else if self.len < 8 {
            self.inline[self.len] = cls;
            self.len += 1;
        } else {
            self.overflow.reserve(12);
            self.overflow.extend_from_slice(&self.inline);
            self.overflow.push(cls);
        }
    }

    fn as_slice(&self) -> &[&'a str] {
        if self.overflow.is_empty() {
            &self.inline[..self.len]
        } else {
            &self.overflow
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

fn elem_tag_eq(node: &Handle, expected: &str) -> bool {
    if let NodeData::Element { name, .. } = &node.data {
        name.local.as_ref().eq_ignore_ascii_case(expected)
    } else {
        false
    }
}

fn collect_chapter_css<'a>(
    root: &Handle,
    doc_path: &str,
    archive: &mut zip::ZipArchive<File>,
    css_cache: &'a CssCache,
    chapter_css: &mut ChapterCss<'a>,
    font_specs: &mut Vec<FontFaceSpec>,
) {
    let mut stack = vec![root.clone()];
    while let Some(node) = stack.pop() {
        if let NodeData::Element { name, attrs, .. } = &node.data {
            let tag = name.local.as_ref();
            if tag.eq_ignore_ascii_case("link") {
                let css_href = {
                    let attrs_ref = attrs.borrow();
                    let mut is_stylesheet = false;
                    let mut href: Option<&str> = None;
                    for a in attrs_ref.iter() {
                        let local = a.name.local.as_ref();
                        if local.eq_ignore_ascii_case("rel") {
                            is_stylesheet = contains_ascii_ignore_case(&a.value, "stylesheet");
                        } else if href.is_none() && local.eq_ignore_ascii_case("href") {
                            href = Some(&a.value);
                        }
                    }
                    if is_stylesheet {
                        href.map(str::to_owned)
                    } else {
                        None
                    }
                };
                if let Some(href) = css_href {
                    let css_path = resolve_zip_relative(doc_path, &href);
                    if let Some((cached_sheet, cached_fonts)) = css_cache.get(&css_path) {
                        font_specs.extend(cached_fonts.iter().cloned());
                        if !cached_sheet.is_empty() {
                            chapter_css.layers.push(CssLayer::Borrowed(cached_sheet));
                        }
                    } else if let Some(bytes) = read_zip_entry(archive, &css_path) {
                        let css_text = String::from_utf8_lossy(&bytes);
                        font_specs.extend(extract_font_face_declarations(&css_text, &css_path));
                        let mut sheet = CssSheet::default();
                        sheet.parse_css_with_base(&css_text, Some(&css_path));
                        if !sheet.is_empty() {
                            chapter_css.layers.push(CssLayer::Owned(sheet));
                        }
                    }
                }
                continue;
            }
            if tag.eq_ignore_ascii_case("style") {
                let mut css = String::new();
                collect_plain_text(&node, &mut css);
                font_specs.extend(extract_font_face_declarations(&css, doc_path));
                let mut sheet = CssSheet::default();
                sheet.parse_css_with_base(&css, Some(doc_path));
                if !sheet.is_empty() {
                    chapter_css.layers.push(CssLayer::Owned(sheet));
                }
                continue;
            }
        }
        for child in node.children.borrow().iter().rev() {
            stack.push(child.clone());
        }
    }
}

fn collect_plain_text(root: &Handle, out: &mut String) {
    let mut stack = vec![root.clone()];
    while let Some(node) = stack.pop() {
        match &node.data {
            NodeData::Text { contents } => out.push_str(&contents.borrow()),
            NodeData::Element { .. } | NodeData::Document => {
                for child in node.children.borrow().iter().rev() {
                    stack.push(child.clone());
                }
            }
            _ => {}
        }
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
    if let NodeData::Element { name, .. } = &node.data {
        let tag = name.local.as_ref();
        if tag.eq_ignore_ascii_case("math") {
            let is_explicit_inline =
                elem_attr(node, "display").is_some_and(|d| d.trim().eq_ignore_ascii_case("inline"));
            if is_explicit_inline && !mathml_has_2d_layout(node) {
                return false;
            }
            return true;
        }
        with_ascii_lower(tag, is_block_tag)
    } else {
        false
    }
}

fn is_skip_metadata_tag(tag: &str) -> bool {
    matches!(
        tag,
        "head" | "script" | "style" | "title" | "meta" | "link" | "noscript"
    )
}

fn flush_inline_run(
    nodes: &[Handle],
    state: &mut DraftWalkState<'_>,
    css: &CssProps,
    ctx: &BlockContext,
    id: Option<&str>,
) {
    if nodes.is_empty() {
        return;
    }
    let mut acc = InlineAccum::new(false, false, true);
    for n in nodes {
        // Record empty anchor/span IDs encountered in inline runs onto the flushed block
        if let Some(nid) = elem_attr(n, "id")
            && !nid.is_empty()
        {
            state.items.push(DraftItem::PendingId(nid));
        }
    }
    walk_inline_nodes(nodes, state, &mut acc);
    let (segments, images, kvgs, maths) = acc.finish_segments();
    emit_assembled_segments(
        segments, images, kvgs, maths, state, css, ctx, None, false, false, id,
    );
}

const MAX_LIST_NESTING: usize = 16;
const MAX_CONTAINER_NESTING: usize = 12;

fn has_box_styling(css: &CssProps) -> bool {
    let Some(r) = css.rich.as_deref() else {
        return false;
    };
    r.bg_color.is_some()
        || r.bg_gradient.is_some()
        || r.background_image_href.is_some()
        || r.border_all.is_some()
        || r.border_top.is_some()
        || r.border_left.is_some()
        || r.border_bottom.is_some()
        || r.border_right.is_some()
        || r.border_radius_pt_x10.is_some_and(|rad| rad > 0)
        || r.box_shadow.is_some()
        || r.padding_pt_x10.is_some_and(|p| p.iter().any(|&v| v > 0))
        || r.break_inside.is_some()
        || r.float_sid.is_some()
        || r.clear_sid.is_some()
        || r.direction_sid.is_some()
        || r.writing_mode_sid.is_some()
}

fn propagate_inheritable_css(css: &CssProps, ctx: &mut BlockContext) {
    if css.align.is_some() {
        ctx.inherited_align = css.align;
    }
    if let Some(it) = css.italic {
        ctx.inherited_italic = it;
    }
    if let Some(b) = css.bold {
        ctx.inherited_bold = b;
    }
    if let Some(r) = css.rich.as_deref() {
        if let Some(c) = r.text_color {
            ctx.inherited_text_color = Some(c);
        }
        if let Some(sh) = r.text_shadow {
            ctx.inherited_text_shadow = Some(sh);
        }
        if let Some(ref fam) = r.font_family_custom {
            ctx.inherited_font_family = Some(fam.clone());
        }
        if let Some(d) = r.direction_sid {
            ctx.dir_sid = Some(d);
        }
        if let Some(wm) = r.writing_mode_sid {
            ctx.inherited_writing_mode_sid = Some(wm);
        }
        if let Some(bu) = r.bidi_unicode_sid {
            ctx.inherited_bidi_unicode_sid = Some(bu);
        }
        if let Some(h) = r.hyphens {
            ctx.inherited_hyphens = Some(h);
        }
    }
}

fn build_container_style(
    css: &CssProps,
    parent_ctx: &BlockContext,
    is_blockquote: bool,
) -> StyleKey {
    let mut style = StyleKey {
        font_size_milli: css.font_size_milli.unwrap_or(1000),
        line_height_milli: css.line_height_milli.unwrap_or(1000),
        align: css.align.unwrap_or(0),
        italic: css.italic.unwrap_or(false),
        bold: if css.bold == Some(true) { 2 } else { 0 },
        font_family_mono: css.mono == Some(true),
        underline: css.underline == Some(true),
        strikethrough: css.strike == Some(true),
        margin_top_milli: css
            .margin_top_milli
            .unwrap_or(if is_blockquote { 833 } else { 0 }),
        margin_bottom_milli: css
            .margin_bottom_milli
            .unwrap_or(if is_blockquote { 833 } else { 0 }),
        margin_left_pct_x10: css
            .margin_left_pct_x10
            .unwrap_or(if is_blockquote { 62 } else { 0 }),
        margin_right_pct_x10: css.margin_right_pct_x10.unwrap_or(if is_blockquote {
            62
        } else {
            0
        }),
        rich: css.rich.clone(),
        ..Default::default()
    };
    if let Some(c) = parent_ctx.inherited_text_color
        && style.rich.as_deref().and_then(|r| r.text_color).is_none()
    {
        style.rich_mut().text_color = Some(c);
    }
    if !style.font_family_mono
        && let Some(ref fam) = parent_ctx.inherited_font_family
        && style
            .rich
            .as_deref()
            .and_then(|r| r.font_family_custom.as_ref())
            .is_none()
    {
        style.rich_mut().font_family_custom = Some(fam.clone());
    }
    style
}

enum WalkTask {
    VisitBlock {
        node: Handle,
        ctx: BlockContext,
    },
    FlushInline {
        nodes: Vec<Handle>,
        css: CssProps,
        ctx: BlockContext,
    },
    StartListItem {
        li_node: Handle,
        li_id: Option<String>,
        li_ctx: BlockContext,
    },
    FinishListItem {
        li_id: Option<String>,
        saved_items: Vec<DraftItem>,
    },
    FinishList {
        id: Option<String>,
        ordered: bool,
        depth: usize,
        list_style_kind: Option<ListStyleKind>,
        rich: Option<Box<RichCssProps>>,
    },
    FinishContainer {
        id: Option<String>,
        style: StyleKey,
        is_sidebar: bool,
        footnote_role: Option<FootnoteRole>,
        saved_items: Vec<DraftItem>,
    },
}

fn push_mixed_children(
    node: &Handle,
    css: &CssProps,
    ctx: &BlockContext,
    tasks: &mut Vec<WalkTask>,
) {
    let mut ordered: Vec<WalkTask> = Vec::new();
    let mut inline_buf: Vec<Handle> = Vec::new();
    for child in node.children.borrow().iter() {
        if is_block_node(child) {
            if !inline_buf.is_empty() {
                ordered.push(WalkTask::FlushInline {
                    nodes: std::mem::take(&mut inline_buf),
                    css: css.clone(),
                    ctx: ctx.clone(),
                });
            }
            ordered.push(WalkTask::VisitBlock {
                node: child.clone(),
                ctx: ctx.clone(),
            });
        } else {
            // Skip metadata/script/style elements inside containers
            if let NodeData::Element { name, .. } = &child.data
                && with_ascii_lower(name.local.as_ref(), is_skip_metadata_tag)
            {
                continue;
            }
            inline_buf.push(child.clone());
        }
    }
    if !inline_buf.is_empty() {
        ordered.push(WalkTask::FlushInline {
            nodes: inline_buf,
            css: css.clone(),
            ctx: ctx.clone(),
        });
    }
    for task in ordered.into_iter().rev() {
        tasks.push(task);
    }
}

fn walk_dom_blocks(root: &Handle, state: &mut DraftWalkState<'_>, root_ctx: BlockContext) {
    let mut tasks: Vec<WalkTask> = vec![WalkTask::VisitBlock {
        node: root.clone(),
        ctx: root_ctx,
    }];
    let mut list_stack: Vec<Vec<DraftListItem>> = Vec::new();

    while let Some(task) = tasks.pop() {
        match task {
            WalkTask::FlushInline { nodes, css, ctx } => {
                flush_inline_run(&nodes, state, &css, &ctx, None);
            }
            WalkTask::StartListItem {
                li_node,
                li_id,
                li_ctx,
            } => {
                let saved_items = std::mem::take(&mut state.items);
                tasks.push(WalkTask::FinishListItem { li_id, saved_items });
                push_mixed_children(&li_node, &CssProps::default(), &li_ctx, &mut tasks);
            }
            WalkTask::FinishListItem { li_id, saved_items } => {
                let children = std::mem::replace(&mut state.items, saved_items);
                if let Some(cur_list) = list_stack.last_mut() {
                    cur_list.push(DraftListItem {
                        id: li_id,
                        children,
                    });
                }
            }
            WalkTask::FinishList {
                id,
                ordered,
                depth,
                list_style_kind,
                rich,
            } => {
                let list_items = list_stack.pop().unwrap_or_default();
                if !list_items.is_empty() {
                    state.items.push(DraftItem::List {
                        id,
                        ordered,
                        depth,
                        list_style_kind,
                        rich,
                        items: list_items,
                    });
                }
            }
            WalkTask::FinishContainer {
                id,
                style,
                is_sidebar,
                footnote_role,
                saved_items,
            } => {
                let children = std::mem::replace(&mut state.items, saved_items);
                if !children.is_empty() {
                    state.items.push(DraftItem::Container {
                        id,
                        style,
                        is_sidebar,
                        footnote_role,
                        items: children,
                    });
                } else if let Some(cid) = id {
                    state.items.push(DraftItem::PendingId(cid));
                }
            }
            WalkTask::VisitBlock { node, ctx } => {
                match &node.data {
                    NodeData::Document => {
                        push_mixed_children(&node, &CssProps::default(), &ctx, &mut tasks);
                    }
                    NodeData::Element { name, attrs, .. } => {
                        let tag_buf = name.local.as_ref();
                        if with_ascii_lower(tag_buf, is_skip_metadata_tag) {
                            continue;
                        }

                        // Single-pass borrowed extraction of all block attributes!
                        let attrs_ref = attrs.borrow();
                        let mut id_attr: Option<&str> = None;
                        let mut class_attr: Option<&str> = None;
                        let mut inline_style: Option<&str> = None;
                        let mut epub_type_attr: Option<&str> = None;
                        let mut type_attr: Option<&str> = None;
                        let mut role_attr: Option<&str> = None;
                        let mut dir_attr: Option<&str> = None;
                        let mut kindle_bg_attr: Option<&str> = None;
                        let mut data_bg_attr: Option<&str> = None;
                        let mut src_attr: Option<&str> = None;
                        let mut alt_attr: Option<&str> = None;

                        for a in attrs_ref.iter() {
                            let local = a.name.local.as_ref();
                            let val: &str = &a.value;
                            if id_attr.is_none() && local.eq_ignore_ascii_case("id") {
                                id_attr = Some(val);
                            } else if class_attr.is_none() && local.eq_ignore_ascii_case("class") {
                                class_attr = Some(val);
                            } else if inline_style.is_none() && local.eq_ignore_ascii_case("style")
                            {
                                inline_style = Some(val);
                            } else if epub_type_attr.is_none()
                                && local.eq_ignore_ascii_case("epub:type")
                            {
                                epub_type_attr = Some(val);
                            } else if type_attr.is_none() && local.eq_ignore_ascii_case("type") {
                                type_attr = Some(val);
                            } else if role_attr.is_none() && local.eq_ignore_ascii_case("role") {
                                role_attr = Some(val);
                            } else if dir_attr.is_none() && local.eq_ignore_ascii_case("dir") {
                                dir_attr = Some(val);
                            } else if kindle_bg_attr.is_none()
                                && local.eq_ignore_ascii_case("data-kindle-bg")
                            {
                                kindle_bg_attr = Some(val);
                            } else if data_bg_attr.is_none()
                                && local.eq_ignore_ascii_case("data-bg-image")
                            {
                                data_bg_attr = Some(val);
                            } else if src_attr.is_none() && local.eq_ignore_ascii_case("src") {
                                src_attr = Some(val);
                            } else if alt_attr.is_none() && local.eq_ignore_ascii_case("alt") {
                                alt_attr = Some(val);
                            }
                        }

                        let mut classes_buf = ClassesBuf::from_attr(class_attr);
                        let is_p = tag_buf.eq_ignore_ascii_case("p");
                        let auto_lead_candidate = is_p
                            && state.auto_drop_caps
                            && state.just_saw_heading
                            && !ctx.in_blockquote
                            && !ctx.in_figure
                            && !ctx.in_sidebar
                            && ctx.footnote_role.is_none()
                            && ctx.list_depth == 0;
                        if auto_lead_candidate && !classes_buf.as_slice().contains(&"chapter-lead")
                        {
                            classes_buf.push("chapter-lead");
                        }
                        let classes = classes_buf.as_slice();
                        let epub_type = epub_type_attr.or(type_attr);

                        let mut css = with_ascii_lower(tag_buf, |tag| {
                            state.sheet.resolve(
                                tag,
                                classes,
                                id_attr,
                                inline_style,
                                &state.doc_path,
                            )
                        });
                        if css.display_none {
                            continue;
                        }

                        // Register CSS `background-image: url(...)` paths for Phase 2 parallel transcoding
                        if let Some(bg_zip) = css
                            .rich
                            .as_deref()
                            .and_then(|r| r.background_image_href.as_deref())
                        {
                            state.referenced_images.push(bg_zip.to_owned());
                        }

                        // Inherit HTML dir="rtl" / "ltr"
                        let mut local_ctx = ctx.clone();
                        if let Some(dir) = dir_attr {
                            let d = dir.trim();
                            if d.eq_ignore_ascii_case("rtl") {
                                local_ctx.dir_sid = Some(375);
                                css.rich_mut().direction_sid = Some(375);
                            } else if d.eq_ignore_ascii_case("ltr") {
                                local_ctx.dir_sid = Some(376);
                                css.rich_mut().direction_sid = Some(376);
                            }
                        }

                        // Track writing modes for $585 language / mixed writing features
                        if let Some(wm) = css.rich.as_deref().and_then(|r| r.writing_mode_sid) {
                            if wm == 558 || wm == 559 {
                                state.has_vertical_writing = true;
                            } else if wm == 557 {
                                state.has_horizontal_writing = true;
                            }
                        }

                        // Check for Illustrated Layout background trigger attribute (`data-kindle-bg="..."`).
                        // Register the backdrop for `$141` full-bleed page templates (`com.amazon.adapter.common.b.a.j`
                        // `$156: $324 fixed`, `$639..$642: -100` outer / `+100` inner storyline child) rather than
                        // attaching `$479` onto a flowing `$270` container (which clips on partial pages and restarts
                        // under text on continuation slices).
                        if let Some(bg_href) = kindle_bg_attr
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| data_bg_attr.filter(|s| !s.trim().is_empty()))
                        {
                            let resolved = resolve_zip_relative(&state.doc_path, bg_href.trim());
                            state.referenced_images.push(resolved.clone());
                            state.items.push(DraftItem::PendingBg(resolved));
                        }

                        // Classify sidebar / footnote target containers
                        let is_sidebar_attr = epub_type
                            .is_some_and(|t| contains_ascii_ignore_case(t, "sidebar"))
                            || role_attr.is_some_and(|r| r.eq_ignore_ascii_case("complementary"))
                            || classes
                                .iter()
                                .any(|c| contains_ascii_ignore_case(c, "sidebar"));
                        if is_sidebar_attr {
                            local_ctx.in_sidebar = true;
                        } else if local_ctx.footnote_role.is_none()
                            && let Some(fn_role) = classify_footnote_target(
                                tag_buf, epub_type, role_attr, classes, id_attr,
                            )
                        {
                            local_ctx.footnote_role = Some(fn_role);
                            state.has_footnotes = true;
                        }

                        with_ascii_lower(tag_buf, |tag| match tag {
                            "html" | "body" | "figure" | "nav" | "dl" => {
                                if let Some(id_val) = id_attr.filter(|s| !s.is_empty()) {
                                    state.items.push(DraftItem::PendingId(id_val.to_owned()));
                                }
                                if let Some(wm) =
                                    css.rich.as_deref().and_then(|r| r.writing_mode_sid)
                                    && (tag == "body"
                                        || (tag == "html" && state.body_writing_mode_sid.is_none()))
                                {
                                    state.body_writing_mode_sid = Some(wm);
                                }
                                let mut child_ctx = local_ctx;
                                if tag == "figure" {
                                    child_ctx.in_figure = true;
                                }
                                propagate_inheritable_css(&css, &mut child_ctx);
                                push_mixed_children(&node, &css, &child_ctx, &mut tasks);
                            }
                            "div" | "aside" | "section" | "article" | "blockquote" | "header"
                            | "footer" | "main" => {
                                let is_blockquote = tag == "blockquote";
                                if is_blockquote {
                                    state.just_saw_heading = false;
                                }
                                let mut child_ctx = local_ctx;
                                propagate_inheritable_css(&css, &mut child_ctx);

                                let should_wrap = child_ctx.container_depth < MAX_CONTAINER_NESTING
                                    && has_box_styling(&css);

                                if should_wrap {
                                    let container_is_sidebar =
                                        !ctx.in_sidebar && child_ctx.in_sidebar;
                                    let container_footnote_role = if ctx.footnote_role.is_none() {
                                        child_ctx.footnote_role
                                    } else {
                                        None
                                    };
                                    if container_is_sidebar {
                                        child_ctx.sidebar_tagged_by_ancestor = true;
                                    }
                                    if container_footnote_role.is_some() {
                                        child_ctx.footnote_tagged_by_ancestor = true;
                                    }
                                    child_ctx.container_depth += 1;

                                    // Narrow styled boxes (callouts, sidebars, gradient cards with
                                    // explicit fill/border/padding, NOT full-chapter background sections
                                    // or RTL containers) default to left-alignment when CSS omitted
                                    // `text-align`, preventing wide justification rivers around inline code.
                                    let is_styled_callout_box = css.align.is_none()
                                        && child_ctx.inherited_align.is_none()
                                        && child_ctx.dir_sid != Some(375)
                                        && !is_blockquote
                                        && css.rich.as_deref().is_some_and(|r| {
                                            r.bg_cover != Some(true)
                                                && (r.bg_color.is_some()
                                                    || r.bg_gradient.is_some()
                                                    || r.border_all.is_some()
                                                    || r.border_top.is_some()
                                                    || r.border_left.is_some()
                                                    || r.border_bottom.is_some()
                                                    || r.border_right.is_some()
                                                    || r.padding_pt_x10
                                                        .is_some_and(|p| p.iter().any(|&v| v > 0)))
                                        });
                                    let mut box_style =
                                        build_container_style(&css, &ctx, is_blockquote);
                                    if is_styled_callout_box {
                                        box_style.align = 1;
                                        child_ctx.inherited_align = Some(1);
                                    }
                                    let saved_items = std::mem::take(&mut state.items);
                                    tasks.push(WalkTask::FinishContainer {
                                        id: id_attr.filter(|s| !s.is_empty()).map(str::to_owned),
                                        style: box_style,
                                        is_sidebar: container_is_sidebar,
                                        footnote_role: container_footnote_role,
                                        saved_items,
                                    });
                                    // Pass empty CssProps so anonymous inline runs inside this
                                    // container inherit via `child_ctx` without duplicating
                                    // container-only box properties (bg, border, radius, padding, shadow).
                                    push_mixed_children(
                                        &node,
                                        &CssProps::default(),
                                        &child_ctx,
                                        &mut tasks,
                                    );
                                } else {
                                    if is_blockquote {
                                        child_ctx.in_blockquote = true;
                                    }
                                    if let Some(id_val) = id_attr.filter(|s| !s.is_empty()) {
                                        state.items.push(DraftItem::PendingId(id_val.to_owned()));
                                    }
                                    push_mixed_children(&node, &css, &child_ctx, &mut tasks);
                                }
                            }
                            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                                let level = tag.as_bytes()[1] - b'0';
                                let before_len = state.items.len();
                                emit_text_block(
                                    &node,
                                    state,
                                    &css,
                                    &local_ctx,
                                    Some(level),
                                    false,
                                    false,
                                    id_attr,
                                );
                                if state.items.len() > before_len {
                                    state.just_saw_heading = level <= 2;
                                }
                            }
                            "figcaption" => {
                                let mut cap_text = String::new();
                                collect_plain_text(&node, &mut cap_text);
                                let clean_cap = collapse_ws(&cap_text);
                                let saved = std::mem::take(&mut state.items);
                                emit_text_block(
                                    &node, state, &css, &local_ctx, None, false, true, id_attr,
                                );
                                let cap_items = std::mem::replace(&mut state.items, saved);
                                if !cap_items.is_empty() {
                                    state.items.push(DraftItem::Figcaption {
                                        clean_cap,
                                        items: cap_items,
                                    });
                                }
                            }
                            "p" | "dt" | "dd" => {
                                let before_len = state.items.len();
                                emit_text_block(
                                    &node, state, &css, &local_ctx, None, false, false, id_attr,
                                );
                                if state.items.len() > before_len {
                                    state.just_saw_heading = false;
                                }
                            }
                            "pre" => {
                                state.just_saw_heading = false;
                                emit_pre_code_block(&node, state, &css, &local_ctx, id_attr);
                            }
                            "hr" => {
                                state.items.push(DraftItem::Hr {
                                    id: id_attr.map(str::to_owned),
                                    style: StyleKey {
                                        margin_top_milli: 833,
                                        margin_bottom_milli: 833,
                                        rich: css.rich,
                                        ..Default::default()
                                    },
                                });
                            }
                            "ul" | "ol" => {
                                if local_ctx.list_depth >= MAX_LIST_NESTING {
                                    // Flatten excessively deep nested lists to prevent recursive
                                    // KFX Ion list nesting overflow while preserving all text.
                                    push_mixed_children(&node, &css, &local_ctx, &mut tasks);
                                    return;
                                }
                                let ordered = tag == "ol";
                                let list_style_kind =
                                    css.rich.as_deref().and_then(|r| r.list_style_type).or_else(
                                        || {
                                            if ordered {
                                                type_attr.and_then(list_style_from_html_type)
                                            } else {
                                                None
                                            }
                                        },
                                    );
                                let mut li_ctx = local_ctx.clone();
                                li_ctx.list_depth = local_ctx.list_depth + 1;
                                let li_children: Vec<Handle> = node
                                    .children
                                    .borrow()
                                    .iter()
                                    .filter(|c| elem_tag_eq(c, "li"))
                                    .cloned()
                                    .collect();
                                list_stack.push(Vec::new());
                                tasks.push(WalkTask::FinishList {
                                    id: id_attr.map(str::to_owned),
                                    ordered,
                                    depth: local_ctx.list_depth,
                                    list_style_kind,
                                    rich: css.rich,
                                });
                                let mut li_tasks: Vec<WalkTask> =
                                    Vec::with_capacity(li_children.len());
                                for li_node in li_children {
                                    let li_id = elem_attr(&li_node, "id");
                                    li_tasks.push(WalkTask::StartListItem {
                                        li_node,
                                        li_id,
                                        li_ctx: li_ctx.clone(),
                                    });
                                }
                                for t in li_tasks.into_iter().rev() {
                                    tasks.push(t);
                                }
                            }
                            "img" => {
                                if let Some(src) = src_attr {
                                    let alt = alt_attr.unwrap_or("");
                                    emit_image(src, alt, id_attr, &css, state);
                                }
                            }
                            "svg" => {
                                if let Some(href) = find_svg_image_href(&node) {
                                    emit_image(&href, "", id_attr, &css, state);
                                } else if let Some(drawing) =
                                    compile_svg_dom(&node, &mut state.local_paths)
                                {
                                    emit_kvg_drawing(drawing, id_attr, &css, state);
                                }
                            }
                            "math" => {
                                if let Some(block) =
                                    compile_mathml_dom(&node, &mut state.local_paths)
                                {
                                    emit_mathml_block(block, id_attr, &css, state);
                                }
                            }
                            "table" => {
                                emit_table(&node, state, &css, id_attr);
                            }
                            _ => {
                                push_mixed_children(&node, &css, &local_ctx, &mut tasks);
                            }
                        });
                    }
                    _ => {}
                }
            }
        }
    }
}

fn emit_kvg_drawing(
    drawing: KvgDrawing,
    id: Option<&str>,
    css: &CssProps,
    state: &mut DraftWalkState<'_>,
) {
    let style = StyleKey {
        font_size_milli: 1000,
        line_height_milli: 1000,
        margin_top_milli: css.margin_top_milli.unwrap_or(417),
        margin_bottom_milli: css.margin_bottom_milli.unwrap_or(417),
        align: css.align.unwrap_or(3),
        rich: css.rich.clone(),
        ..Default::default()
    };
    state.items.push(DraftItem::Kvg {
        id: id.map(str::to_owned),
        drawing,
        style,
    });
}

fn emit_mathml_block(
    block: MathMlBlock,
    id: Option<&str>,
    css: &CssProps,
    state: &mut DraftWalkState<'_>,
) {
    state.has_mathml = true;
    let style = StyleKey {
        font_size_milli: 1000,
        line_height_milli: 1000,
        margin_top_milli: css.margin_top_milli.unwrap_or(417),
        margin_bottom_milli: css.margin_bottom_milli.unwrap_or(417),
        align: css.align.unwrap_or(if block.display_block { 3 } else { 0 }),
        rich: css.rich.clone(),
        ..Default::default()
    };
    state.items.push(DraftItem::Math {
        id: id.map(str::to_owned),
        block,
        style,
    });
}

fn emit_table(
    node: &Handle,
    state: &mut DraftWalkState<'_>,
    table_css: &CssProps,
    id: Option<&str>,
) {
    let mut rows: Vec<(bool, DraftTableRow)> = Vec::new();
    let mut caption_block: Option<DraftTableCaption> = None;
    for child in node.children.borrow().iter() {
        if elem_tag_eq(child, "caption") && caption_block.is_none() {
            let (text, mut spans, _, _, _) = collect_inline_with_opts(child, state, false, true);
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
                caption_block = Some(DraftTableCaption {
                    id: elem_attr(child, "id"),
                    text,
                    style: cap_style,
                    spans,
                });
            }
        }
    }
    collect_table_rows(node, false, state, &mut rows);
    if rows.is_empty() {
        return;
    }

    // Compute table complexity metrics ($821-$825)
    let mut metrics = TableMetrics::default();
    for (_, row) in &rows {
        metrics.row_count += 1;
        let mut row_cols = 0usize;
        for cell in &row.cells {
            metrics.cell_count += 1;
            row_cols += cell.colspan.max(1) as usize;
            metrics.char_count += cell.text.chars().count();
        }
        metrics.col_count = metrics.col_count.max(row_cols);
    }

    state.items.push(DraftItem::Table {
        id: id.map(str::to_owned),
        caption: caption_block.map(Box::new),
        border_collapse: table_css
            .rich
            .as_deref()
            .and_then(|r| r.border_collapse)
            .unwrap_or(false),
        metrics,
        rows,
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
    root: &Handle,
    root_in_thead: bool,
    state: &mut DraftWalkState<'_>,
    rows_out: &mut Vec<(bool, DraftTableRow)>,
) {
    let mut stack: Vec<(Handle, bool)> = vec![(root.clone(), root_in_thead)];
    while let Some((node, in_thead)) = stack.pop() {
        if elem_tag_eq(&node, "tr") {
            let mut cells = Vec::new();
            let mut all_th = true;
            for cell_node in node.children.borrow().iter() {
                let NodeData::Element { name, attrs, .. } = &cell_node.data else {
                    continue;
                };
                let ctag = name.local.as_ref();
                let is_td = ctag.eq_ignore_ascii_case("td");
                let is_th = !is_td && ctag.eq_ignore_ascii_case("th");
                if !is_td && !is_th {
                    continue;
                }
                let is_header = in_thead || is_th;
                if !is_header {
                    all_th = false;
                }
                let (cell_id, cell_css, colspan, rowspan) = {
                    let attrs_ref = attrs.borrow();
                    let mut id_v: Option<&str> = None;
                    let mut class_v: Option<&str> = None;
                    let mut style_v: Option<&str> = None;
                    let mut cs_v: Option<&str> = None;
                    let mut rs_v: Option<&str> = None;
                    for a in attrs_ref.iter() {
                        let l = a.name.local.as_ref();
                        let val: &str = &a.value;
                        if id_v.is_none() && l.eq_ignore_ascii_case("id") {
                            id_v = Some(val);
                        } else if class_v.is_none() && l.eq_ignore_ascii_case("class") {
                            class_v = Some(val);
                        } else if style_v.is_none() && l.eq_ignore_ascii_case("style") {
                            style_v = Some(val);
                        } else if cs_v.is_none() && l.eq_ignore_ascii_case("colspan") {
                            cs_v = Some(val);
                        } else if rs_v.is_none() && l.eq_ignore_ascii_case("rowspan") {
                            rs_v = Some(val);
                        }
                    }
                    let classes_buf = ClassesBuf::from_attr(class_v);
                    let resolved = state.sheet.resolve(
                        if is_th { "th" } else { "td" },
                        classes_buf.as_slice(),
                        id_v,
                        style_v,
                        &state.doc_path,
                    );
                    if let Some(bg_zip) = resolved
                        .rich
                        .as_deref()
                        .and_then(|r| r.background_image_href.as_deref())
                    {
                        state.referenced_images.push(bg_zip.to_owned());
                    }
                    let cs = cs_v
                        .and_then(|s| s.trim().parse::<u16>().ok())
                        .unwrap_or(1)
                        .clamp(1, 64);
                    let rs = rs_v
                        .and_then(|s| s.trim().parse::<u16>().ok())
                        .unwrap_or(1)
                        .clamp(1, 64);
                    (id_v.map(str::to_owned), resolved, cs, rs)
                };

                let (text, mut spans, _, _, _) =
                    collect_inline_with_opts(cell_node, state, false, true);
                let mut style = StyleKey {
                    font_size_milli: 1000,
                    line_height_milli: 1000,
                    bold: if is_header { 2 } else { 0 },
                    align: cell_css.align.unwrap_or(0),
                    rich: cell_css
                        .rich
                        .as_deref()
                        .and_then(|r| r.text_color)
                        .map(|c| {
                            Box::new(RichCssProps {
                                text_color: Some(c),
                                ..Default::default()
                            })
                        }),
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
                cells.push(DraftTableCell {
                    id: cell_id,
                    is_header,
                    colspan,
                    rowspan,
                    cell_style,
                    text,
                    text_style: style,
                    spans,
                });
            }
            if !cells.is_empty() {
                let is_header_row = in_thead || (all_th && rows_out.is_empty());
                rows_out.push((is_header_row, DraftTableRow { cells }));
            }
            continue;
        }
        for child in node.children.borrow().iter().rev() {
            let NodeData::Element { name, .. } = &child.data else {
                continue;
            };
            let tag = name.local.as_ref();
            if tag.eq_ignore_ascii_case("thead") {
                stack.push((child.clone(), true));
            } else if tag.eq_ignore_ascii_case("tbody") || tag.eq_ignore_ascii_case("tfoot") {
                stack.push((child.clone(), false));
            } else if tag.eq_ignore_ascii_case("tr") {
                stack.push((child.clone(), in_thead));
            }
        }
    }
}

fn find_svg_image_href(root: &Handle) -> Option<String> {
    let mut stack = vec![root.clone()];
    while let Some(node) = stack.pop() {
        if let NodeData::Element { name, attrs, .. } = &node.data
            && name.local.as_ref().eq_ignore_ascii_case("image")
        {
            let attrs_ref = attrs.borrow();
            let mut href = None;
            let mut xlink = None;
            for a in attrs_ref.iter() {
                let l = a.name.local.as_ref();
                if href.is_none() && l.eq_ignore_ascii_case("href") {
                    href = Some(a.value.as_ref());
                } else if xlink.is_none() && l.eq_ignore_ascii_case("xlink:href") {
                    xlink = Some(a.value.as_ref());
                }
            }
            if let Some(h) = href.or(xlink) {
                return Some(h.to_owned());
            }
        }
        for child in node.children.borrow().iter().rev() {
            stack.push(child.clone());
        }
    }
    None
}

fn emit_image(
    src: &str,
    alt: &str,
    id: Option<&str>,
    css: &CssProps,
    state: &mut DraftWalkState<'_>,
) {
    let resolved = resolve_zip_relative(&state.doc_path, src);
    state.referenced_images.push(resolved.clone());
    let is_floated = css.rich.as_deref().is_some_and(|r| r.float_sid.is_some());
    state.items.push(DraftItem::Image {
        id: id.map(str::to_owned),
        zip_path: resolved,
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
    });
}

fn format_code_line_preserving_spaces(line: &str) -> (String, Option<Vec<usize>>, usize) {
    if line.is_empty() {
        return ("\u{00A0}".to_owned(), None, 0);
    }
    let bytes = line.as_bytes();
    if !bytes.contains(&b'\t') {
        // Fast path: without tabs, every Unicode scalar maps 1-to-1 (identity `char_map`),
        // eliminating both `Vec<char>` and `Vec<usize>` allocations per code line.
        let mut out = String::with_capacity(line.len() + 16);
        let mut in_leading = true;
        let mut char_count = 0usize;
        for (byte_i, ch) in line.char_indices() {
            if ch == ' ' {
                let is_consecutive = (byte_i > 0 && bytes[byte_i - 1] == b' ')
                    || (byte_i + 1 < bytes.len() && bytes[byte_i + 1] == b' ');
                if in_leading || is_consecutive {
                    out.push('\u{00A0}');
                } else {
                    out.push(' ');
                }
            } else {
                in_leading = false;
                out.push(ch);
            }
            char_count += 1;
        }
        return (out, None, char_count);
    }

    let mut out = String::with_capacity(line.len() + 16);
    let mut char_map = Vec::with_capacity(line.len() + 1);
    let mut out_chars = 0usize;
    let mut in_leading = true;
    for (byte_i, ch) in line.char_indices() {
        char_map.push(out_chars);
        if ch == '\t' {
            out.push_str("\u{00A0}\u{00A0}\u{00A0}\u{00A0}");
            out_chars += 4;
        } else if ch == ' ' {
            let is_consecutive = (byte_i > 0 && bytes[byte_i - 1] == b' ')
                || (byte_i + 1 < bytes.len() && bytes[byte_i + 1] == b' ');
            if in_leading || is_consecutive {
                out.push('\u{00A0}');
            } else {
                out.push(' ');
            }
            out_chars += 1;
        } else {
            in_leading = false;
            out.push(ch);
            out_chars += 1;
        }
    }
    char_map.push(out_chars);
    let max_idx = char_map.len().saturating_sub(1);
    (out, Some(char_map), max_idx)
}

fn extract_code_lang_from_elem(node: &Handle) -> Option<SyntaxLang> {
    if let NodeData::Element { attrs, .. } = &node.data {
        let attrs_ref = attrs.borrow();
        let mut class_val: Option<&str> = None;
        let mut data_lang: Option<&str> = None;
        for a in attrs_ref.iter() {
            let l = a.name.local.as_ref();
            if class_val.is_none() && l.eq_ignore_ascii_case("class") {
                class_val = Some(a.value.as_ref());
            } else if data_lang.is_none()
                && (l.eq_ignore_ascii_case("data-lang") || l.eq_ignore_ascii_case("data-language"))
            {
                data_lang = Some(a.value.as_ref());
            }
        }
        if let Some(dl) = data_lang
            && let Some(lang) = parse_lang_hint(dl)
        {
            return Some(lang);
        }
        if let Some(cls) = class_val
            && let Some(lang) = parse_lang_from_class_attr(cls)
        {
            return Some(lang);
        }
    }
    None
}

fn extract_code_lang_from_pre(node: &Handle) -> Option<SyntaxLang> {
    if let Some(lang) = extract_code_lang_from_elem(node) {
        return Some(lang);
    }
    for child in node.children.borrow().iter() {
        if elem_tag_eq(child, "code")
            && let Some(lang) = extract_code_lang_from_elem(child)
        {
            return Some(lang);
        }
    }
    None
}

fn emit_pre_code_block(
    node: &Handle,
    state: &mut DraftWalkState<'_>,
    css: &CssProps,
    ctx: &BlockContext,
    id: Option<&str>,
) {
    let explicit_lang = extract_code_lang_from_pre(node);
    let (raw_text, spans, inline_images, inline_kvgs, inline_maths) =
        collect_inline_with_opts(node, state, true, false);

    if !raw_text.is_empty() {
        let code_lang = explicit_lang.unwrap_or_else(|| detect_language(&raw_text));
        let has_author_colors = spans.iter().any(|sp| {
            sp.style
                .as_ref()
                .and_then(|s| s.rich.as_deref())
                .and_then(|r| r.text_color)
                .is_some()
        });

        // Split raw_text by '\n' into (start_char, end_char, slice), trimming a single trailing
        // empty line if raw_text ends with '\n'.
        let mut line_ranges: Vec<(usize, usize, &str)> = Vec::new();
        let mut line_byte_start = 0usize;
        let mut line_char_start = 0usize;
        let mut cur_char = 0usize;
        for (byte_idx, ch) in raw_text.char_indices() {
            if ch == '\n' {
                line_ranges.push((
                    line_char_start,
                    cur_char,
                    &raw_text[line_byte_start..byte_idx],
                ));
                line_byte_start = byte_idx + 1;
                cur_char += 1;
                line_char_start = cur_char;
            } else {
                cur_char += 1;
            }
        }
        if line_byte_start < raw_text.len() || line_ranges.is_empty() {
            line_ranges.push((line_char_start, cur_char, &raw_text[line_byte_start..]));
        }

        let mut box_rich = css.rich.as_deref().cloned().unwrap_or_default();
        if box_rich.bg_color.is_none() && box_rich.bg_gradient.is_none() {
            box_rich.bg_color = Some(0xFFF4_F4F4);
        }
        let has_any_border = box_rich.border_all.is_some()
            || box_rich.border_top.is_some()
            || box_rich.border_left.is_some()
            || box_rich.border_bottom.is_some()
            || box_rich.border_right.is_some();
        if !has_any_border {
            box_rich.border_all = Some(BorderStyleSpec {
                color: Some(0xFFCC_CCCC),
                style_sid: 328,
                width_pt_x10: 5, // 0.5pt
            });
        }
        if box_rich.padding_pt_x10.is_none() {
            box_rich.padding_pt_x10 = Some([60, 80, 60, 80]); // 6pt 8pt
        }
        box_rich.text_flow.white_space_nowrap = false;

        let box_style = StyleKey {
            font_size_milli: 1000,
            line_height_milli: 1000,
            margin_top_milli: css.margin_top_milli.unwrap_or(600),
            margin_bottom_milli: css.margin_bottom_milli.unwrap_or(600),
            margin_left_pct_x10: css.margin_left_pct_x10.unwrap_or(0),
            margin_right_pct_x10: css.margin_right_pct_x10.unwrap_or(0),
            rich: Some(Box::new(box_rich)),
            ..Default::default()
        };

        let line_text_color = css
            .rich
            .as_deref()
            .and_then(|r| r.text_color)
            .or(ctx.inherited_text_color)
            .or_else(|| {
                (!has_author_colors && code_lang != SyntaxLang::Plain).then_some(0xFF1F_2328)
            });
        let base_line_style = StyleKey {
            font_family_mono: true,
            font_size_milli: css.font_size_milli.unwrap_or(850),
            align: 1, // $34: $59 left (NEVER justified)
            line_height_milli: css.line_height_milli.unwrap_or(1200),
            margin_top_milli: 0,
            margin_bottom_milli: 0,
            text_indent_milli: None,
            rich: line_text_color.map(|c| {
                Box::new(RichCssProps {
                    text_color: Some(c),
                    ..Default::default()
                })
            }),
            ..Default::default()
        };

        let mut hl_state = HighlightState::default();
        let mut line_items = Vec::with_capacity(line_ranges.len());
        let mut span_cursor = 0usize;
        for (lc_start, lc_end, slice) in line_ranges {
            state.note_plain_text(slice, None);
            let (line_text, char_map_opt, max_idx) = format_code_line_preserving_spaces(slice);
            let map_idx = |i: usize| -> usize {
                match char_map_opt.as_deref() {
                    Some(cm) => cm[i],
                    None => i,
                }
            };
            let mut line_spans = Vec::new();
            if lc_end > lc_start {
                while span_cursor < spans.len()
                    && spans[span_cursor].offset + spans[span_cursor].len <= lc_start
                {
                    span_cursor += 1;
                }
                for sp in &spans[span_cursor..] {
                    if sp.offset >= lc_end {
                        break;
                    }
                    let sp_end = sp.offset + sp.len;
                    let ov_start = sp.offset.max(lc_start);
                    let ov_end = sp_end.min(lc_end);
                    if ov_start < ov_end {
                        let rel_s = ov_start - lc_start;
                        let rel_e = ov_end - lc_start;
                        let mapped_s = map_idx(rel_s);
                        let mapped_e = map_idx(rel_e);
                        if mapped_e > mapped_s {
                            let mut sp_style = sp.style.clone();
                            if let Some(ref mut sk) = sp_style
                                && sk.font_family_mono
                                && sk.bold == 0
                                && !sk.italic
                                && !sk.underline
                                && !sk.strikethrough
                                && sk.baseline == 0
                                && (sk.font_size_milli == 0
                                    || sk.font_size_milli == base_line_style.font_size_milli)
                                && sk.rich.is_none()
                            {
                                // Line already has monospace at the same size; omit redundant <code> span.
                                sp_style = None;
                            }
                            if sp_style.is_some() || sp.href.is_some() || sp.ruby_text.is_some() {
                                line_spans.push(InlineSpan {
                                    offset: mapped_s,
                                    len: mapped_e - mapped_s,
                                    style: sp_style,
                                    href: sp.href.clone(),
                                    is_note_ref: sp.is_note_ref,
                                    ruby_text: sp.ruby_text.clone(),
                                });
                            }
                        }
                    }
                }
            }
            if !has_author_colors && code_lang != SyntaxLang::Plain {
                let hl_spans = highlight_line(slice, code_lang, &mut hl_state);
                if line_spans.is_empty() && !slice.is_empty() {
                    for hs in hl_spans {
                        if hs.kind.is_default_ink() {
                            continue;
                        }
                        let end_idx = (hs.start + hs.len).min(max_idx);
                        let start_idx = hs.start.min(end_idx);
                        let mapped_s = map_idx(start_idx);
                        let mapped_e = map_idx(end_idx);
                        if mapped_e > mapped_s {
                            let ts = hs.kind.style();
                            let token_style = StyleKey {
                                font_family_mono: true,
                                bold: if ts.bold { 1 } else { 0 }, // $13: $361
                                italic: ts.italic,                 // $12: $382
                                is_inline: true,
                                rich: Some(Box::new(RichCssProps {
                                    text_color: Some(ts.argb),
                                    ..Default::default()
                                })),
                                ..Default::default()
                            };
                            line_spans.push(InlineSpan {
                                offset: mapped_s,
                                len: mapped_e - mapped_s,
                                style: Some(token_style),
                                href: None,
                                is_note_ref: false,
                                ruby_text: None,
                            });
                        }
                    }
                }
            }
            let mut line_style = base_line_style.clone();
            promote_full_block_span(&mut line_style, &mut line_spans, &line_text);
            line_items.push(DraftItem::Text {
                id: None,
                text: line_text,
                style: line_style,
                heading_level: None,
                spans: line_spans,
                footnote_role: None,
                is_sidebar: false,
                is_caption: false,
            });
        }

        state.items.push(DraftItem::Container {
            id: id.filter(|s| !s.is_empty()).map(str::to_owned),
            style: box_style,
            is_sidebar: ctx.in_sidebar && !ctx.sidebar_tagged_by_ancestor,
            footnote_role: if ctx.footnote_tagged_by_ancestor {
                None
            } else {
                ctx.footnote_role
            },
            items: line_items,
        });
    }

    let had_text = !raw_text.is_empty();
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

#[allow(clippy::too_many_arguments)]
fn emit_text_block(
    node: &Handle,
    state: &mut DraftWalkState<'_>,
    css: &CssProps,
    ctx: &BlockContext,
    heading_level: Option<u8>,
    preserve_ws: bool,
    is_caption: bool,
    id: Option<&str>,
) {
    let (segments, inline_images, inline_kvgs, inline_maths) =
        collect_inline_segments(node, state, preserve_ws);
    emit_assembled_segments(
        segments,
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

#[allow(clippy::too_many_arguments)]
fn emit_assembled_segments(
    segments: Vec<InlineSegment>,
    inline_images: Vec<InlineImage>,
    inline_kvgs: Vec<InlineKvg>,
    inline_maths: Vec<InlineMath>,
    state: &mut DraftWalkState<'_>,
    css: &CssProps,
    ctx: &BlockContext,
    heading_level: Option<u8>,
    preserve_ws: bool,
    is_caption: bool,
    id: Option<&str>,
) {
    let mut emitted_any = false;
    let mut emitted_first_text = false;

    for seg in segments {
        match seg {
            InlineSegment::Text { text, spans } => {
                if text.is_empty() {
                    continue;
                }
                let seg_id = if !emitted_any {
                    emitted_any = true;
                    id
                } else {
                    None
                };
                if !emitted_first_text {
                    emitted_first_text = true;
                    emit_assembled_text_and_images(
                        text,
                        spans,
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        state,
                        css,
                        ctx,
                        heading_level,
                        preserve_ws,
                        is_caption,
                        seg_id,
                    );
                } else {
                    let mut cont_css = css.clone();
                    cont_css.first_line_small_caps = false;
                    cont_css.text_indent_milli = Some(0);
                    if let Some(ref mut r) = cont_css.rich {
                        r.dropcap_lines = None;
                        r.dropcap_chars = None;
                    }
                    emit_assembled_text_and_images(
                        text,
                        spans,
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        state,
                        &cont_css,
                        ctx,
                        heading_level,
                        preserve_ws,
                        is_caption,
                        seg_id,
                    );
                }
            }
            InlineSegment::MathBlock(block, math_id, math_css) => {
                let eff_id = math_id.as_deref().or_else(|| {
                    if !emitted_any {
                        emitted_any = true;
                        id
                    } else {
                        None
                    }
                });
                emit_mathml_block(block, eff_id, &math_css, state);
            }
        }
    }

    for (src, alt, img_id, img_css) in inline_images {
        emit_image(
            &src,
            &alt,
            img_id.as_deref().or(if !emitted_any { id } else { None }),
            &img_css,
            state,
        );
    }
    for (drawing, svg_id, svg_css) in inline_kvgs {
        emit_kvg_drawing(
            drawing,
            svg_id.as_deref().or(if !emitted_any { id } else { None }),
            &svg_css,
            state,
        );
    }
    for (block, math_id, math_css) in inline_maths {
        emit_mathml_block(
            block,
            math_id.as_deref().or(if !emitted_any { id } else { None }),
            &math_css,
            state,
        );
    }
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
    merge_rich_css_opt(&mut style.rich, inline.rich.as_deref());
    spans.clear();
}

#[allow(clippy::too_many_arguments)]
fn emit_assembled_text_and_images(
    text: String,
    mut spans: Vec<InlineSpan>,
    inline_images: Vec<InlineImage>,
    inline_kvgs: Vec<InlineKvg>,
    inline_maths: Vec<InlineMath>,
    state: &mut DraftWalkState<'_>,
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
        } else if ctx.list_depth > 0 {
            style.margin_bottom_milli = 160;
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
        merge_rich_css_opt(&mut style.rich, css.rich.as_deref());
        if let Some(c) = ctx.inherited_text_color
            && style.rich.as_deref().and_then(|r| r.text_color).is_none()
        {
            style.rich_mut().text_color = Some(c);
        }
        if let Some(sh) = ctx.inherited_text_shadow
            && style.rich.as_deref().and_then(|r| r.text_shadow).is_none()
        {
            style.rich_mut().text_shadow = Some(sh);
        }
        if !style.font_family_mono
            && let Some(ref fam) = ctx.inherited_font_family
            && style
                .rich
                .as_deref()
                .and_then(|r| r.font_family_custom.as_ref())
                .is_none()
        {
            style.rich_mut().font_family_custom = Some(fam.clone());
        }
        if let Some(dir_sid) = ctx.dir_sid
            && style
                .rich
                .as_deref()
                .and_then(|r| r.direction_sid)
                .is_none()
        {
            style.rich_mut().direction_sid = Some(dir_sid);
        }
        if let Some(bu) = ctx.inherited_bidi_unicode_sid
            && style
                .rich
                .as_deref()
                .and_then(|r| r.bidi_unicode_sid)
                .is_none()
        {
            style.rich_mut().bidi_unicode_sid = Some(bu);
        }
        if let Some(wm) = ctx.inherited_writing_mode_sid
            && style
                .rich
                .as_deref()
                .and_then(|r| r.writing_mode_sid)
                .is_none()
        {
            style.rich_mut().writing_mode_sid = Some(wm);
        }
        if let Some(h) = ctx.inherited_hyphens
            && style.rich.as_deref().and_then(|r| r.hyphens).is_none()
        {
            style.rich_mut().hyphens = Some(h);
        }
        if heading_level.is_none() {
            promote_full_block_span(&mut style, &mut spans, &text);
        }

        // Typographic drop-cap sanity guard: prevent 3-line drop caps from breaking layout on
        // captions, centered/right-aligned blocks, all-bold/all-italic lines, colon lead-ins
        // preceding tables/figures, metadata prefixes, or short 1-2 line paragraphs that overflow
        // into adjacent elements on Kindle KRF4.
        if style
            .rich
            .as_deref()
            .and_then(|r| r.dropcap_lines)
            .is_some()
        {
            let trimmed = text.trim();
            let first_ok = trimmed.chars().next().is_some_and(char::is_alphabetic);
            let is_prefix = trimmed.starts_with("Figure ")
                || trimmed.starts_with("Fig. ")
                || trimmed.starts_with("Table ")
                || trimmed.starts_with("Listing ")
                || trimmed.starts_with("Title:")
                || trimmed.starts_with("Author:");
            let too_short = !state.auto_drop_caps && trimmed.chars().count() < 140;
            if is_caption
                || heading_level.is_some()
                || matches!(style.align, 2 | 3)
                || style.italic
                || style.bold >= 2
                || trimmed.ends_with(':')
                || !first_ok
                || is_prefix
                || too_short
            {
                let r = style.rich_mut();
                r.dropcap_lines = None;
                r.dropcap_chars = None;
            }
        }

        state.note_plain_text(&text, heading_level);
        state.items.push(DraftItem::Text {
            id: id.map(str::to_owned),
            text,
            style,
            heading_level,
            spans,
            footnote_role: if ctx.footnote_tagged_by_ancestor {
                None
            } else {
                ctx.footnote_role
            },
            is_sidebar: ctx.in_sidebar && !ctx.sidebar_tagged_by_ancestor,
            is_caption,
        });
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
    rich: Option<Box<RichCssProps>>,
}

impl InlineFormat {
    #[inline]
    fn is_plain(&self) -> bool {
        !self.italic
            && !self.bold
            && !self.underline
            && !self.strike
            && !self.mono
            && self.baseline == 0
            && self.font_size_milli.is_none()
            && self.href.is_none()
            && !self.is_note_ref
            && self.ruby_text.is_none()
            && self.rich.is_none()
    }

    #[inline]
    fn rich_mut(&mut self) -> &mut RichCssProps {
        self.rich.get_or_insert_with(Default::default)
    }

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
        } else if self.mono && self.font_size_milli.is_none() {
            // Optically match Kindle monospace (`Courier`) x-height to body serif text
            // and keep inline code spaces proportionate.
            sk.font_size_milli = 850;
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
type CollectedSegments = (
    Vec<InlineSegment>,
    Vec<InlineImage>,
    Vec<InlineKvg>,
    Vec<InlineMath>,
);

enum InlineSegment {
    Text {
        text: String,
        spans: Vec<InlineSpan>,
    },
    MathBlock(MathMlBlock, Option<String>, CssProps),
}

#[derive(Clone, Debug)]
struct InlineRun {
    text: String,
    italic: bool,
    baseline: u8, // 0 = normal, 1 = super ($370), 2 = sub ($371)
    font_size_milli: Option<i32>,
}

const MAX_INLINE_MATH_DEPTH: usize = 64;

fn mathml_has_2d_layout(node: &Handle) -> bool {
    fn walk(n: &Handle, depth: usize) -> bool {
        if depth >= MAX_INLINE_MATH_DEPTH {
            return false;
        }
        if let NodeData::Element { name, .. } = &n.data {
            let tag = name.local.as_ref();
            if tag.eq_ignore_ascii_case("annotation")
                || tag.eq_ignore_ascii_case("annotation-xml")
                || tag.eq_ignore_ascii_case("mphantom")
            {
                return false;
            }
            if tag.eq_ignore_ascii_case("mfrac")
                || tag.eq_ignore_ascii_case("msqrt")
                || tag.eq_ignore_ascii_case("mroot")
                || tag.eq_ignore_ascii_case("mtable")
                || tag.eq_ignore_ascii_case("munderover")
                || tag.eq_ignore_ascii_case("mover")
                || tag.eq_ignore_ascii_case("munder")
            {
                return true;
            }
        }
        for ch in n.children.borrow().iter() {
            if walk(ch, depth + 1) {
                return true;
            }
        }
        false
    }
    walk(node, 0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MathInlinePrev {
    None,
    OpenDelim,
    Operator,
    SpaceAfter,
    FunctionName,
    Atom,
}

struct MathInlineBuilder {
    runs: Vec<InlineRun>,
    prev: MathInlinePrev,
}

impl MathInlineBuilder {
    fn new() -> Self {
        Self {
            runs: Vec::new(),
            prev: MathInlinePrev::None,
        }
    }

    fn push_raw(&mut self, text: &str, italic: bool, baseline: u8) {
        if text.is_empty() {
            return;
        }
        let font_size_milli = (baseline != 0).then_some(750);
        if let Some(last) = self.runs.last_mut()
            && last.italic == italic
            && last.baseline == baseline
            && last.font_size_milli == font_size_milli
        {
            last.text.push_str(text);
            return;
        }
        self.runs.push(InlineRun {
            text: text.to_owned(),
            italic,
            baseline,
            font_size_milli,
        });
    }

    fn push_space(&mut self, baseline: u8) {
        if self.runs.is_empty() || self.runs.last().is_some_and(|r| r.text.ends_with(' ')) {
            return;
        }
        self.push_raw(" ", false, baseline);
    }

    fn flush_pending_space(&mut self, baseline: u8) {
        if baseline == 0 && self.prev == MathInlinePrev::SpaceAfter {
            self.push_space(0);
        }
    }
}

fn math_elem_children(node: &Handle) -> Vec<Handle> {
    node.children
        .borrow()
        .iter()
        .filter(|ch| matches!(ch.data, NodeData::Element { .. }))
        .cloned()
        .collect()
}

fn math_trimmed_plain_text(node: &Handle) -> String {
    let mut raw = String::new();
    collect_plain_text(node, &mut raw);
    raw.trim().to_owned()
}

fn math_is_degree_script(node: &Handle) -> bool {
    let t = math_trimmed_plain_text(node);
    matches!(t.as_str(), "\u{00B0}" | "\u{2218}")
}

fn math_is_compound_node(node: &Handle) -> bool {
    let children = math_elem_children(node);
    if children.len() > 1 {
        return true;
    }
    if children.len() == 1
        && let NodeData::Element { name, .. } = &node.data
        && name.local.as_ref().eq_ignore_ascii_case("mrow")
    {
        return math_is_compound_node(&children[0]);
    }
    false
}

fn collect_inline_math_runs(
    node: &Handle,
    baseline: u8,
    variant_italic: Option<bool>,
    force_fallback: bool,
    depth: usize,
    out: &mut MathInlineBuilder,
) {
    if depth >= MAX_INLINE_MATH_DEPTH {
        return;
    }
    let NodeData::Element { name, .. } = &node.data else {
        if let NodeData::Text { contents } = &node.data {
            let s = contents.borrow();
            let t = s.trim();
            if !t.is_empty() {
                out.flush_pending_space(baseline);
                out.push_raw(t, variant_italic.unwrap_or(false), baseline);
                out.prev = MathInlinePrev::Atom;
            }
        }
        return;
    };
    let tag = name.local.as_ref();

    if tag.eq_ignore_ascii_case("annotation")
        || tag.eq_ignore_ascii_case("annotation-xml")
        || tag.eq_ignore_ascii_case("mphantom")
    {
        return;
    }
    if tag.eq_ignore_ascii_case("mspace") {
        out.push_space(baseline);
        out.prev = MathInlinePrev::Operator;
        return;
    }
    if tag.eq_ignore_ascii_case("semantics") {
        for ch in math_elem_children(node) {
            if let NodeData::Element { name: cn, .. } = &ch.data {
                let ct = cn.local.as_ref();
                if !ct.eq_ignore_ascii_case("annotation")
                    && !ct.eq_ignore_ascii_case("annotation-xml")
                {
                    collect_inline_math_runs(
                        &ch,
                        baseline,
                        variant_italic,
                        force_fallback,
                        depth + 1,
                        out,
                    );
                    break;
                }
            }
        }
        return;
    }
    if tag.eq_ignore_ascii_case("mstyle") {
        let next_var = elem_attr(node, "mathvariant")
            .and_then(|v| {
                if v.eq_ignore_ascii_case("normal") || v.eq_ignore_ascii_case("bold") {
                    Some(false)
                } else if v.eq_ignore_ascii_case("italic") || v.eq_ignore_ascii_case("bold-italic")
                {
                    Some(true)
                } else {
                    None
                }
            })
            .or(variant_italic);
        for ch in math_elem_children(node) {
            collect_inline_math_runs(&ch, baseline, next_var, force_fallback, depth + 1, out);
        }
        return;
    }
    if tag.eq_ignore_ascii_case("mi") {
        let trimmed = math_trimmed_plain_text(node);
        if trimmed.is_empty() {
            return;
        }
        let mut vis_chars = trimmed
            .chars()
            .filter(|c| !c.is_whitespace() && !matches!(*c, '\u{2061}'..='\u{2064}'));
        let Some(first_ch) = vis_chars.next() else {
            return;
        };
        let is_multi_char = vis_chars.next().is_some();
        let own_var = elem_attr(node, "mathvariant").and_then(|v| {
            if v.eq_ignore_ascii_case("normal") || v.eq_ignore_ascii_case("bold") {
                Some(false)
            } else if v.eq_ignore_ascii_case("italic") || v.eq_ignore_ascii_case("bold-italic") {
                Some(true)
            } else {
                None
            }
        });
        if is_multi_char {
            if baseline == 0
                && matches!(
                    out.prev,
                    MathInlinePrev::Atom
                        | MathInlinePrev::FunctionName
                        | MathInlinePrev::SpaceAfter
                )
            {
                out.push_space(0);
            }
            let italic = own_var.or(variant_italic).unwrap_or(false);
            out.push_raw(&trimmed, italic, baseline);
            out.prev = MathInlinePrev::FunctionName;
        } else {
            if baseline == 0
                && matches!(
                    out.prev,
                    MathInlinePrev::FunctionName | MathInlinePrev::SpaceAfter
                )
            {
                out.push_space(0);
            }
            let italic = own_var
                .or(variant_italic)
                .unwrap_or(first_ch.is_alphabetic());
            out.push_raw(&trimmed, italic, baseline);
            out.prev = MathInlinePrev::Atom;
        }
        return;
    }
    if tag.eq_ignore_ascii_case("mn") {
        let trimmed = math_trimmed_plain_text(node);
        if trimmed.is_empty() {
            return;
        }
        if baseline == 0
            && matches!(
                out.prev,
                MathInlinePrev::FunctionName | MathInlinePrev::SpaceAfter
            )
        {
            out.push_space(0);
        }
        out.push_raw(&trimmed, false, baseline);
        out.prev = MathInlinePrev::Atom;
        return;
    }
    if tag.eq_ignore_ascii_case("mtext") || tag.eq_ignore_ascii_case("ms") {
        let trimmed = math_trimmed_plain_text(node);
        if trimmed.is_empty() {
            return;
        }
        if baseline == 0
            && matches!(
                out.prev,
                MathInlinePrev::FunctionName | MathInlinePrev::SpaceAfter
            )
        {
            out.push_space(0);
        }
        out.push_raw(&trimmed, variant_italic.unwrap_or(false), baseline);
        out.prev = MathInlinePrev::Atom;
        return;
    }
    if tag.eq_ignore_ascii_case("mo") {
        let trimmed = math_trimmed_plain_text(node);
        if trimmed.is_empty() {
            return;
        }
        // Invisible function application / times operators
        if trimmed
            .chars()
            .all(|c| matches!(c, '\u{2061}' | '\u{2062}' | '\u{2063}' | '\u{2064}'))
        {
            return;
        }
        if matches!(
            trimmed.as_str(),
            "(" | "[" | "{" | "\u{27E8}" | "\u{230A}" | "\u{2308}"
        ) {
            out.flush_pending_space(baseline);
            out.push_raw(&trimmed, false, baseline);
            out.prev = MathInlinePrev::OpenDelim;
            return;
        }
        if matches!(
            trimmed.as_str(),
            ")" | "]"
                | "}"
                | "\u{27E9}"
                | "\u{230B}"
                | "\u{2309}"
                | "!"
                | "\u{00B0}"
                | "\u{2032}"
                | "'"
        ) {
            out.push_raw(&trimmed, false, baseline);
            out.prev = MathInlinePrev::Atom;
            return;
        }
        if matches!(trimmed.as_str(), "," | ";") {
            out.push_raw(&trimmed, false, baseline);
            out.prev = if baseline == 0 {
                MathInlinePrev::SpaceAfter
            } else {
                MathInlinePrev::Operator
            };
            return;
        }
        let is_relational = matches!(
            trimmed.as_str(),
            "=" | "<"
                | ">"
                | "\u{2264}"
                | "\u{2265}"
                | "\u{2260}"
                | "\u{2248}"
                | "\u{2261}"
                | "\u{223C}"
                | "\u{221D}"
                | "\u{2192}"
                | "\u{2190}"
                | "\u{21D2}"
                | "\u{21D4}"
                | "\u{2208}"
                | "\u{2209}"
                | "\u{2282}"
                | "\u{2286}"
                | "\u{22A5}"
                | "\u{2225}"
        );
        let is_binary = matches!(
            trimmed.as_str(),
            "+" | "-"
                | "\u{2212}"
                | "\u{00B1}"
                | "\u{2213}"
                | "\u{00D7}"
                | "\u{00B7}"
                | "\u{22C5}"
                | "\u{00F7}"
                | "\u{222A}"
                | "\u{2229}"
        );
        if is_relational {
            if baseline == 0
                && !matches!(out.prev, MathInlinePrev::None | MathInlinePrev::OpenDelim)
            {
                out.push_space(0);
            }
            out.push_raw(&trimmed, false, baseline);
            out.prev = if baseline == 0 {
                MathInlinePrev::SpaceAfter
            } else {
                MathInlinePrev::Operator
            };
            return;
        }
        if is_binary {
            let is_unary_sign = matches!(
                trimmed.as_str(),
                "+" | "-" | "\u{2212}" | "\u{00B1}" | "\u{2213}"
            ) && matches!(
                out.prev,
                MathInlinePrev::None
                    | MathInlinePrev::OpenDelim
                    | MathInlinePrev::Operator
                    | MathInlinePrev::SpaceAfter
            );
            if is_unary_sign {
                out.flush_pending_space(baseline);
                out.push_raw(&trimmed, false, baseline);
                out.prev = MathInlinePrev::Operator;
            } else {
                if baseline == 0
                    && !matches!(out.prev, MathInlinePrev::None | MathInlinePrev::OpenDelim)
                {
                    out.push_space(0);
                }
                out.push_raw(&trimmed, false, baseline);
                out.prev = if baseline == 0 {
                    MathInlinePrev::SpaceAfter
                } else {
                    MathInlinePrev::Operator
                };
            }
            return;
        }
        out.flush_pending_space(baseline);
        out.push_raw(&trimmed, false, baseline);
        out.prev = MathInlinePrev::Atom;
        return;
    }

    let children = math_elem_children(node);

    if tag.eq_ignore_ascii_case("msup") && children.len() >= 2 {
        collect_inline_math_runs(
            &children[0],
            baseline,
            variant_italic,
            force_fallback,
            depth + 1,
            out,
        );
        if math_is_degree_script(&children[1]) {
            out.push_raw("\u{00B0}", false, baseline);
        } else {
            out.prev = MathInlinePrev::None;
            collect_inline_math_runs(
                &children[1],
                1,
                variant_italic,
                force_fallback,
                depth + 1,
                out,
            );
        }
        out.prev = MathInlinePrev::Atom;
        return;
    }
    if tag.eq_ignore_ascii_case("msub") && children.len() >= 2 {
        collect_inline_math_runs(
            &children[0],
            baseline,
            variant_italic,
            force_fallback,
            depth + 1,
            out,
        );
        out.prev = MathInlinePrev::None;
        collect_inline_math_runs(
            &children[1],
            2,
            variant_italic,
            force_fallback,
            depth + 1,
            out,
        );
        out.prev = MathInlinePrev::Atom;
        return;
    }
    if tag.eq_ignore_ascii_case("msubsup") && children.len() >= 3 {
        collect_inline_math_runs(
            &children[0],
            baseline,
            variant_italic,
            force_fallback,
            depth + 1,
            out,
        );
        out.prev = MathInlinePrev::None;
        collect_inline_math_runs(
            &children[1],
            2,
            variant_italic,
            force_fallback,
            depth + 1,
            out,
        );
        out.prev = MathInlinePrev::None;
        collect_inline_math_runs(
            &children[2],
            1,
            variant_italic,
            force_fallback,
            depth + 1,
            out,
        );
        out.prev = MathInlinePrev::Atom;
        return;
    }
    if tag.eq_ignore_ascii_case("mfenced") {
        let open = elem_attr(node, "open").unwrap_or_else(|| "(".to_owned());
        let close = elem_attr(node, "close").unwrap_or_else(|| ")".to_owned());
        let seps = elem_attr(node, "separators").unwrap_or_else(|| ",".to_owned());
        let sep_ch = seps.trim().chars().next().unwrap_or(',');
        out.flush_pending_space(baseline);
        out.push_raw(&open, false, baseline);
        out.prev = MathInlinePrev::OpenDelim;
        for (idx, ch) in children.iter().enumerate() {
            if idx > 0 {
                out.push_raw(&sep_ch.to_string(), false, baseline);
                out.prev = if baseline == 0 {
                    MathInlinePrev::SpaceAfter
                } else {
                    MathInlinePrev::Operator
                };
            }
            collect_inline_math_runs(ch, baseline, variant_italic, force_fallback, depth + 1, out);
        }
        out.push_raw(&close, false, baseline);
        out.prev = MathInlinePrev::Atom;
        return;
    }

    // Fallback rendering for 2D MathML inside table cells (<td>/<th>/<caption>) so cells are NEVER blank.
    if force_fallback {
        if tag.eq_ignore_ascii_case("mfrac") && children.len() >= 2 {
            out.flush_pending_space(baseline);
            let num_compound = math_is_compound_node(&children[0]);
            let den_compound = math_is_compound_node(&children[1]);
            if num_compound {
                out.push_raw("(", false, baseline);
                out.prev = MathInlinePrev::OpenDelim;
            }
            collect_inline_math_runs(&children[0], baseline, variant_italic, true, depth + 1, out);
            if num_compound {
                out.push_raw(")", false, baseline);
            }
            out.push_raw("/", false, baseline);
            out.prev = MathInlinePrev::Operator;
            if den_compound {
                out.push_raw("(", false, baseline);
                out.prev = MathInlinePrev::OpenDelim;
            }
            collect_inline_math_runs(&children[1], baseline, variant_italic, true, depth + 1, out);
            if den_compound {
                out.push_raw(")", false, baseline);
            }
            out.prev = MathInlinePrev::Atom;
            return;
        }
        if tag.eq_ignore_ascii_case("msqrt") {
            out.flush_pending_space(baseline);
            out.push_raw("\u{221A}(", false, baseline);
            out.prev = MathInlinePrev::OpenDelim;
            for ch in &children {
                collect_inline_math_runs(ch, baseline, variant_italic, true, depth + 1, out);
            }
            out.push_raw(")", false, baseline);
            out.prev = MathInlinePrev::Atom;
            return;
        }
        if tag.eq_ignore_ascii_case("mroot") && children.len() >= 2 {
            out.flush_pending_space(baseline);
            out.prev = MathInlinePrev::None;
            collect_inline_math_runs(&children[1], 1, variant_italic, true, depth + 1, out);
            out.push_raw("\u{221A}(", false, baseline);
            out.prev = MathInlinePrev::OpenDelim;
            collect_inline_math_runs(&children[0], baseline, variant_italic, true, depth + 1, out);
            out.push_raw(")", false, baseline);
            out.prev = MathInlinePrev::Atom;
            return;
        }
        if tag.eq_ignore_ascii_case("mover") && children.len() >= 2 {
            collect_inline_math_runs(&children[0], baseline, variant_italic, true, depth + 1, out);
            let over_txt = math_trimmed_plain_text(&children[1]);
            let combining = match over_txt.as_str() {
                "^" => Some("\u{0302}"),
                "\u{00AF}" | "\u{2212}" | "-" => Some("\u{0304}"),
                "\u{2192}" => Some("\u{20D7}"),
                "~" | "\u{02DC}" => Some("\u{0303}"),
                "\u{02D9}" => Some("\u{0307}"),
                "\u{00A8}" => Some("\u{0308}"),
                _ => None,
            };
            if let Some(c) = combining {
                if let Some(last) = out.runs.last_mut() {
                    last.text.push_str(c);
                } else {
                    out.push_raw(c, false, baseline);
                }
            } else if !over_txt.is_empty() {
                out.push_space(baseline);
                collect_inline_math_runs(
                    &children[1],
                    baseline,
                    variant_italic,
                    true,
                    depth + 1,
                    out,
                );
            }
            out.prev = MathInlinePrev::Atom;
            return;
        }
        if tag.eq_ignore_ascii_case("munder") && children.len() >= 2 {
            collect_inline_math_runs(&children[0], baseline, variant_italic, true, depth + 1, out);
            out.prev = MathInlinePrev::None;
            collect_inline_math_runs(&children[1], 2, variant_italic, true, depth + 1, out);
            out.prev = MathInlinePrev::Atom;
            return;
        }
        if tag.eq_ignore_ascii_case("munderover") && children.len() >= 3 {
            collect_inline_math_runs(&children[0], baseline, variant_italic, true, depth + 1, out);
            out.prev = MathInlinePrev::None;
            collect_inline_math_runs(&children[1], 2, variant_italic, true, depth + 1, out);
            out.prev = MathInlinePrev::None;
            collect_inline_math_runs(&children[2], 1, variant_italic, true, depth + 1, out);
            out.prev = MathInlinePrev::Atom;
            return;
        }
        if tag.eq_ignore_ascii_case("mtable") {
            out.flush_pending_space(baseline);
            for (ri, row) in children.iter().enumerate() {
                if ri > 0 {
                    out.push_raw("; ", false, baseline);
                    out.prev = MathInlinePrev::Operator;
                }
                let cells = math_elem_children(row);
                for (ci, cell) in cells.iter().enumerate() {
                    if ci > 0 {
                        out.push_raw(", ", false, baseline);
                        out.prev = MathInlinePrev::Operator;
                    }
                    collect_inline_math_runs(cell, baseline, variant_italic, true, depth + 1, out);
                }
            }
            out.prev = MathInlinePrev::Atom;
            return;
        }
    }

    if !children.is_empty() {
        for ch in &children {
            collect_inline_math_runs(ch, baseline, variant_italic, force_fallback, depth + 1, out);
        }
    } else {
        let trimmed = math_trimmed_plain_text(node);
        if !trimmed.is_empty() {
            out.flush_pending_space(baseline);
            out.push_raw(&trimmed, variant_italic.unwrap_or(false), baseline);
            out.prev = MathInlinePrev::Atom;
        }
    }
}

/// Convert inline MathML (`display != "block"` without vertical 2D layout, or any MathML
/// inside table cells when `force_inline == true`) into styled inline runs spliced directly
/// inside paragraphs, list items, and table cells.
fn mathml_to_inline_styled_runs(
    math_handle: &Handle,
    force_inline: bool,
) -> Option<Vec<InlineRun>> {
    if !force_inline {
        if elem_attr(math_handle, "display").is_some_and(|d| d.trim().eq_ignore_ascii_case("block"))
        {
            return None;
        }
        if mathml_has_2d_layout(math_handle) {
            return None;
        }
    }
    let mut builder = MathInlineBuilder::new();
    collect_inline_math_runs(math_handle, 0, None, force_inline, 0, &mut builder);
    if builder.runs.is_empty() {
        None
    } else {
        Some(builder.runs)
    }
}

enum PendingSpace {
    None,
    Plain,
    Styled(Rc<InlineFormat>),
}

struct InlineAccum {
    text: String,
    char_len: usize,
    spans: Vec<InlineSpan>,
    segments: Vec<InlineSegment>,
    images: Vec<InlineImage>,
    kvgs: Vec<InlineKvg>,
    maths: Vec<InlineMath>,
    pending_space: PendingSpace,
    preserve_ws: bool,
    force_inline_math: bool,
    split_on_block_math: bool,
}

impl InlineAccum {
    fn new(preserve_ws: bool, force_inline_math: bool, split_on_block_math: bool) -> Self {
        Self {
            text: String::new(),
            char_len: 0,
            spans: Vec::new(),
            segments: Vec::new(),
            images: Vec::new(),
            kvgs: Vec::new(),
            maths: Vec::new(),
            pending_space: PendingSpace::None,
            preserve_ws,
            force_inline_math,
            split_on_block_math,
        }
    }

    fn flush_current_text_segment(&mut self) {
        self.pending_space = PendingSpace::None;
        while self.text.ends_with('\n') && !self.preserve_ws {
            self.text.pop();
            self.char_len = self.char_len.saturating_sub(1);
        }
        let total_chars = self.char_len;
        for sp in &mut self.spans {
            if sp.offset >= total_chars {
                sp.len = 0;
            } else if sp.offset + sp.len > total_chars {
                sp.len = total_chars - sp.offset;
            }
        }
        self.spans.retain(|s| s.len > 0);
        let text = std::mem::take(&mut self.text);
        let spans = std::mem::take(&mut self.spans);
        self.char_len = 0;
        if !text.is_empty() {
            self.segments.push(InlineSegment::Text { text, spans });
        }
    }

    fn finish_segments(mut self) -> CollectedSegments {
        self.flush_current_text_segment();
        (self.segments, self.images, self.kvgs, self.maths)
    }

    fn append_span(&mut self, offset: usize, len: usize, fmt: &InlineFormat) {
        if len == 0 || fmt.is_plain() {
            return;
        }
        let style = fmt.to_style_key();
        if style.is_none() && fmt.href.is_none() && fmt.ruby_text.is_none() {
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

    fn push_str(&mut self, raw: &str, fmt: &Rc<InlineFormat>) {
        if raw.is_empty() {
            return;
        }
        let is_plain = fmt.is_plain();
        if self.preserve_ws {
            let start = self.char_len;
            if !raw.contains('\r') {
                self.text.push_str(raw);
                self.char_len += if raw.is_ascii() {
                    raw.len()
                } else {
                    raw.chars().count()
                };
            } else {
                for seg in raw.split('\r') {
                    self.text.push_str(seg);
                    self.char_len += if seg.is_ascii() {
                        seg.len()
                    } else {
                        seg.chars().count()
                    };
                }
            }
            if !is_plain {
                self.append_span(start, self.char_len - start, fmt);
            }
            return;
        }

        let bytes = raw.as_bytes();
        let Some(first_non_ws) = bytes.iter().position(|b| !b.is_ascii_whitespace()) else {
            if matches!(self.pending_space, PendingSpace::None)
                && self.char_len > 0
                && !self.text.ends_with('\n')
            {
                self.pending_space = if is_plain {
                    PendingSpace::Plain
                } else {
                    PendingSpace::Styled(Rc::clone(fmt))
                };
            }
            return;
        };
        let last_non_ws = bytes
            .iter()
            .rposition(|b| !b.is_ascii_whitespace())
            .unwrap();
        let has_leading_ws = first_non_ws > 0;
        let has_trailing_ws = last_non_ws + 1 < bytes.len();

        let mut emit_leading_space_under_fmt = false;
        match std::mem::replace(&mut self.pending_space, PendingSpace::None) {
            PendingSpace::None => {
                if has_leading_ws && self.char_len > 0 && !self.text.ends_with('\n') {
                    emit_leading_space_under_fmt = true;
                }
            }
            PendingSpace::Plain => {
                self.text.push(' ');
                self.char_len += 1;
            }
            PendingSpace::Styled(prev_fmt) => {
                if Rc::ptr_eq(&prev_fmt, fmt) {
                    emit_leading_space_under_fmt = true;
                } else {
                    let sp_off = self.char_len;
                    self.text.push(' ');
                    self.char_len += 1;
                    self.append_span(sp_off, 1, &prev_fmt);
                }
            }
        }

        let span_start = self.char_len;
        if emit_leading_space_under_fmt {
            self.text.push(' ');
            self.char_len += 1;
        }

        // Collapse internal ASCII whitespace runs into a single ' ' and emit ONE contiguous span.
        let inner = &raw[first_non_ws..=last_non_ws];
        let ib = inner.as_bytes();
        let mut i = 0usize;
        while i < ib.len() {
            let word_start = i;
            while i < ib.len() && !ib[i].is_ascii_whitespace() {
                i += 1;
            }
            let word = &inner[word_start..i];
            self.text.push_str(word);
            self.char_len += if word.is_ascii() {
                word.len()
            } else {
                word.chars().count()
            };
            if i < ib.len() {
                while i < ib.len() && ib[i].is_ascii_whitespace() {
                    i += 1;
                }
                self.text.push(' ');
                self.char_len += 1;
            }
        }

        if !is_plain {
            self.append_span(span_start, self.char_len - span_start, fmt);
        }

        if has_trailing_ws && self.char_len > 0 && !self.text.ends_with('\n') {
            self.pending_space = if is_plain {
                PendingSpace::Plain
            } else {
                PendingSpace::Styled(Rc::clone(fmt))
            };
        }
    }

    fn push_newline(&mut self) {
        self.pending_space = PendingSpace::None;
        if self.char_len > 0 {
            self.text.push('\n');
            self.char_len += 1;
        }
    }
}

fn collect_inline_with_opts(
    node: &Handle,
    state: &mut DraftWalkState<'_>,
    preserve_ws: bool,
    force_inline_math: bool,
) -> CollectedInline {
    let mut acc = InlineAccum::new(preserve_ws, force_inline_math, false);
    {
        let children = node.children.borrow();
        walk_inline_nodes(&children, state, &mut acc);
    }
    while acc.text.ends_with('\n') && !preserve_ws {
        acc.text.pop();
        acc.char_len = acc.char_len.saturating_sub(1);
    }
    let total_chars = acc.char_len;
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

fn collect_inline_segments(
    node: &Handle,
    state: &mut DraftWalkState<'_>,
    preserve_ws: bool,
) -> CollectedSegments {
    let mut acc = InlineAccum::new(preserve_ws, false, !preserve_ws);
    {
        let children = node.children.borrow();
        walk_inline_nodes(&children, state, &mut acc);
    }
    acc.finish_segments()
}

fn walk_inline_nodes(nodes: &[Handle], state: &mut DraftWalkState<'_>, acc: &mut InlineAccum) {
    if nodes.is_empty() {
        return;
    }
    let root_fmt = Rc::new(InlineFormat::default());
    let mut stack: Vec<(Handle, Rc<InlineFormat>)> = Vec::with_capacity(nodes.len().max(8));
    for n in nodes.iter().rev() {
        stack.push((n.clone(), Rc::clone(&root_fmt)));
    }

    while let Some((node, mut fmt)) = stack.pop() {
        match &node.data {
            NodeData::Text { contents } => {
                let raw = contents.borrow();
                if !acc.preserve_ws && fmt.mono {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty()
                        && trimmed.chars().count() <= 28
                        && trimmed.contains(char::is_whitespace)
                    {
                        // Lock internal spaces in short inline `<code>` tokens (e.g. `column-count: 2`)
                        // with U+00A0 so Kindle's full-justification engine does not stretch
                        // monospace spaces into wide gaps or split short tokens across lines.
                        let has_lead_ws = raw.starts_with(char::is_whitespace);
                        let has_trail_ws = raw.ends_with(char::is_whitespace);
                        let mut locked = String::with_capacity(raw.len() + 8);
                        if has_lead_ws {
                            locked.push(' ');
                        }
                        let mut prev_ws = false;
                        for ch in trimmed.chars() {
                            if ch.is_whitespace() {
                                if !prev_ws {
                                    locked.push('\u{00A0}');
                                    prev_ws = true;
                                }
                            } else {
                                locked.push(ch);
                                prev_ws = false;
                            }
                        }
                        if has_trail_ws {
                            locked.push(' ');
                        }
                        acc.push_str(&locked, &fmt);
                    } else {
                        acc.push_str(&raw, &fmt);
                    }
                } else {
                    acc.push_str(&raw, &fmt);
                }
            }
            NodeData::Element { name, attrs, .. } => {
                let tag_raw = name.local.as_ref();
                if tag_raw.eq_ignore_ascii_case("script") || tag_raw.eq_ignore_ascii_case("style") {
                    continue;
                }
                if tag_raw.eq_ignore_ascii_case("br") {
                    acc.push_newline();
                    continue;
                }
                if tag_raw.eq_ignore_ascii_case("ruby") {
                    let segs = parse_ruby_dom(&node);
                    for seg in segs {
                        if seg.base_text.is_empty() {
                            continue;
                        }
                        if !seg.ruby_text.is_empty() {
                            let mut rfmt = (*fmt).clone();
                            rfmt.ruby_text = Some(seg.ruby_text);
                            state.has_ruby = true;
                            acc.push_str(&seg.base_text, &Rc::new(rfmt));
                        } else {
                            acc.push_str(&seg.base_text, &fmt);
                        }
                    }
                    continue;
                }

                // Single-pass borrowed attribute extraction!
                let attrs_ref = attrs.borrow();
                let mut id_attr: Option<&str> = None;
                let mut class_attr: Option<&str> = None;
                let mut inline_style: Option<&str> = None;
                let mut dir_attr: Option<&str> = None;
                let mut href_attr: Option<&str> = None;
                let mut epub_type_attr: Option<&str> = None;
                let mut type_attr: Option<&str> = None;
                let mut role_attr: Option<&str> = None;
                let mut src_attr: Option<&str> = None;
                let mut alt_attr: Option<&str> = None;

                for a in attrs_ref.iter() {
                    let local = a.name.local.as_ref();
                    let val: &str = &a.value;
                    if id_attr.is_none() && local.eq_ignore_ascii_case("id") {
                        id_attr = Some(val);
                    } else if class_attr.is_none() && local.eq_ignore_ascii_case("class") {
                        class_attr = Some(val);
                    } else if inline_style.is_none() && local.eq_ignore_ascii_case("style") {
                        inline_style = Some(val);
                    } else if dir_attr.is_none() && local.eq_ignore_ascii_case("dir") {
                        dir_attr = Some(val);
                    } else if href_attr.is_none() && local.eq_ignore_ascii_case("href") {
                        href_attr = Some(val);
                    } else if epub_type_attr.is_none() && local.eq_ignore_ascii_case("epub:type") {
                        epub_type_attr = Some(val);
                    } else if type_attr.is_none() && local.eq_ignore_ascii_case("type") {
                        type_attr = Some(val);
                    } else if role_attr.is_none() && local.eq_ignore_ascii_case("role") {
                        role_attr = Some(val);
                    } else if src_attr.is_none() && local.eq_ignore_ascii_case("src") {
                        src_attr = Some(val);
                    } else if alt_attr.is_none() && local.eq_ignore_ascii_case("alt") {
                        alt_attr = Some(val);
                    }
                }

                let classes_buf = ClassesBuf::from_attr(class_attr);
                let classes = classes_buf.as_slice();
                let css = with_ascii_lower(tag_raw, |tag| {
                    state
                        .sheet
                        .resolve(tag, classes, id_attr, inline_style, &state.doc_path)
                });
                if css.display_none {
                    continue;
                }

                if tag_raw.eq_ignore_ascii_case("img") {
                    if let Some(src) = src_attr {
                        acc.images.push((
                            src.to_owned(),
                            alt_attr.unwrap_or("").to_owned(),
                            id_attr.map(str::to_owned),
                            css,
                        ));
                    }
                    continue;
                }
                if tag_raw.eq_ignore_ascii_case("svg") {
                    let id_owned = id_attr.map(str::to_owned);
                    drop(attrs_ref);
                    if let Some(href) = find_svg_image_href(&node) {
                        acc.images.push((href, String::new(), id_owned, css));
                    } else if let Some(drawing) = compile_svg_dom(&node, &mut state.local_paths) {
                        acc.kvgs.push((drawing, id_owned, css));
                    }
                    continue;
                }
                if tag_raw.eq_ignore_ascii_case("math") {
                    let id_owned = id_attr.map(str::to_owned);
                    drop(attrs_ref);
                    if let Some(runs) = mathml_to_inline_styled_runs(&node, acc.force_inline_math) {
                        for run in runs {
                            let mut rfmt = (*fmt).clone();
                            rfmt.italic = run.italic;
                            if run.baseline != 0 {
                                rfmt.baseline = run.baseline;
                                rfmt.font_size_milli = run.font_size_milli;
                            }
                            if let Some(ref mc) = css.rich.as_deref().and_then(|r| r.text_color) {
                                rfmt.rich_mut().text_color = Some(*mc);
                            }
                            acc.push_str(&run.text, &Rc::new(rfmt));
                        }
                    } else if let Some(block) = compile_mathml_dom(&node, &mut state.local_paths) {
                        state.has_mathml = true;
                        if acc.split_on_block_math {
                            acc.flush_current_text_segment();
                            acc.segments
                                .push(InlineSegment::MathBlock(block, id_owned, css));
                        } else {
                            acc.maths.push((block, id_owned, css));
                        }
                    }
                    continue;
                }

                let dir_sid = dir_attr.and_then(|d| {
                    if d.eq_ignore_ascii_case("rtl") {
                        Some(375u32)
                    } else if d.eq_ignore_ascii_case("ltr") {
                        Some(376u32)
                    } else {
                        None
                    }
                });
                let safe_href = if tag_raw.eq_ignore_ascii_case("a") {
                    href_attr
                        .map(str::trim)
                        .filter(|t| !t.is_empty() && !is_unsafe_href_scheme(t))
                } else {
                    None
                };
                let tag_modifies = with_ascii_lower(tag_raw, |tag| {
                    matches!(
                        tag,
                        "em" | "i"
                            | "cite"
                            | "var"
                            | "dfn"
                            | "strong"
                            | "b"
                            | "u"
                            | "ins"
                            | "s"
                            | "strike"
                            | "del"
                            | "sup"
                            | "sub"
                            | "code"
                            | "tt"
                            | "kbd"
                            | "samp"
                            | "bdi"
                            | "bdo"
                    )
                });
                let css_modifies = css.italic.is_some()
                    || css.bold.is_some()
                    || css.underline.is_some()
                    || css.strike.is_some()
                    || css.mono.is_some()
                    || css.baseline.is_some()
                    || css.font_size_milli.is_some()
                    || css.rich.is_some();

                if tag_modifies || safe_href.is_some() || dir_sid.is_some() || css_modifies {
                    let next = Rc::make_mut(&mut fmt);
                    with_ascii_lower(tag_raw, |tag| match tag {
                        "em" | "i" | "cite" | "var" | "dfn" => next.italic = true,
                        "strong" | "b" => next.bold = true,
                        "u" | "ins" => next.underline = true,
                        "s" | "strike" | "del" => next.strike = true,
                        "sup" => next.baseline = 1,
                        "sub" => next.baseline = 2,
                        "code" | "tt" | "kbd" | "samp" => next.mono = true,
                        "bdi" => next.rich_mut().bidi_unicode_sid = Some(676), // isolate
                        "bdo" => {
                            next.rich_mut().bidi_unicode_sid = Some(677); // override
                            if let Some(ds) = dir_sid {
                                next.rich_mut().direction_sid = Some(ds);
                            }
                        }
                        "a" => {
                            if let Some(trimmed) = safe_href {
                                let epub_type = epub_type_attr.or(type_attr);
                                let mut link_txt = String::new();
                                collect_plain_text(&node, &mut link_txt);
                                if is_footnote_ref_link(
                                    epub_type, role_attr, classes, &link_txt, trimmed,
                                ) {
                                    next.is_note_ref = true;
                                    state.has_footnotes = true;
                                }
                                next.href = Some(resolve_link_href(&state.doc_path, trimmed));
                            }
                        }
                        _ => {}
                    });
                    if let Some(ds) = dir_sid {
                        next.rich_mut().direction_sid = Some(ds);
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
                    merge_rich_css_opt(&mut next.rich, css.rich.as_deref());
                }

                drop(attrs_ref);
                let children = node.children.borrow();
                if let Some((first, rest)) = children.split_first() {
                    for child in rest.iter().rev() {
                        stack.push((child.clone(), Rc::clone(&fmt)));
                    }
                    stack.push((first.clone(), fmt));
                }
            }
            _ => {}
        }
    }
}

fn is_unsafe_href_scheme(href: &str) -> bool {
    let mut buf = [0u8; 16];
    let mut n = 0usize;
    for ch in href.chars() {
        if ch.is_ascii_control() || ch.is_ascii_whitespace() {
            continue;
        }
        if !ch.is_ascii() {
            break;
        }
        buf[n] = (ch as u8).to_ascii_lowercase();
        n += 1;
        if n == buf.len() {
            break;
        }
    }
    let prefix = &buf[..n];
    prefix.starts_with(b"javascript:")
        || prefix.starts_with(b"vbscript:")
        || prefix.starts_with(b"data:")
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

fn parse_nav_toc_from_dom(doc: &Handle, nav_path: &str) -> Vec<TocEntry> {
    let Some(toc_nav) = find_toc_nav(doc) else {
        return Vec::new();
    };
    for child in toc_nav.children.borrow().iter() {
        if elem_tag_eq(child, "ol") || elem_tag_eq(child, "ul") {
            return parse_nav_list(child, nav_path);
        }
    }
    Vec::new()
}

const MAX_TOC_DEPTH: usize = 64;

fn find_toc_nav(root: &Handle) -> Option<Handle> {
    let mut stack = vec![root.clone()];
    while let Some(node) = stack.pop() {
        if let NodeData::Element { name, attrs, .. } = &node.data
            && name.local.as_ref().eq_ignore_ascii_case("nav")
        {
            let matches_toc = {
                let attrs_ref = attrs.borrow();
                let mut epub_ty: Option<&str> = None;
                let mut ty: Option<&str> = None;
                for a in attrs_ref.iter() {
                    let l = a.name.local.as_ref();
                    if epub_ty.is_none() && l.eq_ignore_ascii_case("epub:type") {
                        epub_ty = Some(&a.value);
                    } else if ty.is_none() && l.eq_ignore_ascii_case("type") {
                        ty = Some(&a.value);
                    }
                }
                match epub_ty.or(ty) {
                    Some(t) => t.is_empty() || contains_ascii_ignore_case(t, "toc"),
                    None => true,
                }
            };
            if matches_toc {
                return Some(node);
            }
        }
        for child in node.children.borrow().iter().rev() {
            stack.push(child.clone());
        }
    }
    None
}

fn parse_nav_list(list_node: &Handle, nav_path: &str) -> Vec<TocEntry> {
    parse_nav_list_depth(list_node, nav_path, 0)
}

fn parse_nav_list_depth(list_node: &Handle, nav_path: &str, depth: usize) -> Vec<TocEntry> {
    if depth >= MAX_TOC_DEPTH {
        return Vec::new();
    }
    let mut entries = Vec::new();
    for child in list_node.children.borrow().iter() {
        if !elem_tag_eq(child, "li") {
            continue;
        }
        let mut label = String::new();
        let mut href = String::new();
        let mut children = Vec::new();
        for item in child.children.borrow().iter() {
            if let NodeData::Element { name, .. } = &item.data {
                let tag = name.local.as_ref();
                if tag.eq_ignore_ascii_case("a") && href.is_empty() {
                    collect_plain_text(item, &mut label);
                    if let Some(h) = elem_attr(item, "href") {
                        href = resolve_link_href(nav_path, h.trim());
                    }
                } else if tag.eq_ignore_ascii_case("span") && label.is_empty() {
                    collect_plain_text(item, &mut label);
                } else if tag.eq_ignore_ascii_case("ol") || tag.eq_ignore_ascii_case("ul") {
                    children.extend(parse_nav_list_depth(item, nav_path, depth + 1));
                }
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

fn parse_toc_ncx_doc(doc: &roxmltree::Document<'_>, ncx_path: &str) -> Vec<TocEntry> {
    let Some(nav_map) = doc.descendants().find(|n| n.tag_name().name() == "navMap") else {
        return Vec::new();
    };
    nav_map
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "navPoint")
        .filter_map(|np| parse_ncx_point(np, ncx_path, 0))
        .collect()
}

fn parse_ncx_point(
    node: roxmltree::Node<'_, '_>,
    ncx_path: &str,
    depth: usize,
) -> Option<TocEntry> {
    if depth >= MAX_TOC_DEPTH {
        return None;
    }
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
        .filter_map(|np| parse_ncx_point(np, ncx_path, depth + 1))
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
    title_sort: Option<&str>,
    author_sort: Option<&str>,
    cover_res_name: Option<&str>,
    cover_template_eid: Option<i64>,
    title: &str,
    author: &str,
    language: &str,
    rtl: bool,
    identity: &str,
    asin: Option<&str>,
    collect_pid_runs: bool,
) -> (KfxContainer, i64, Vec<PidTextRun>) {
    let id_uuid = Uuid::parse_str(identity).unwrap_or_else(|_| Uuid::new_v4());
    let synthetic_id = id_uuid.simple().to_string().to_uppercase();
    let (effective_id, cde_content_type) =
        crate::engine::kfx::resolve_asin_and_cde(asin, synthetic_id, "EBOK", "PDOC");
    let container_id = make_container_id(&format!("epub:{identity}"));

    let mut symtab = SymbolTable::new();
    let mut entities: Vec<KfxEntity> = Vec::new();
    let mut next_eid = builder.next_eid;
    let mut alloc_extra_eid = || -> i64 {
        let e = next_eid;
        next_eid += 1;
        e
    };

    let mut dependencies: Vec<IonValue> = Vec::new();

    // Intern image resources & raw blobs first so `$157` styles can resolve `$479 background_image` SIDs.
    let mut res_sid_map: FxHashMap<String, u32> = FxHashMap::default();
    let mut has_hdv_image = false;
    let mut has_jpeg_rst_marker = false;
    for asset in builder.images {
        if asset.width.max(asset.height) > 1920 {
            has_hdv_image = true;
        }
        if asset.format_sid == 285 && asset.has_rst_marker {
            has_jpeg_rst_marker = true;
        }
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

    // Intern native KFX `$263 gradient` entities so `$157` styles can resolve `$71 fill_gradient` SIDs.
    let mut grad_sid_map: FxHashMap<String, u32> = FxHashMap::default();
    for (grad_name, grad) in builder.native_gradients {
        let grad_sid = symtab.intern(&grad_name);
        if let Some(payload) = native_gradient_to_ion(&grad, grad_sid) {
            grad_sid_map.insert(grad_name, grad_sid);
            entities.push(KfxEntity {
                ftype: 263,
                fid: Some(grad_sid),
                payload: EntityPayload::Ion(payload),
            });
        }
    }

    // Style table deduplication
    let mut style_sids: FxHashMap<StyleKey, u32> = FxHashMap::default();
    let mut style_defs: Vec<(u32, IonValue)> = Vec::new();
    let mut has_advanced_style = false;
    let mut intern_style = |symtab: &mut SymbolTable, key: &StyleKey| -> u32 {
        if let Some(&sid) = style_sids.get(key) {
            return sid;
        }
        if key.has_advanced_box_style() {
            has_advanced_style = true;
        }
        let name = format!("s{}", style_defs.len());
        let sid = symtab.intern(&name);
        let ion = key.to_ion(sid, &res_sid_map, &grad_sid_map);
        style_sids.insert(key.clone(), sid);
        style_defs.push((sid, ion));
        sid
    };

    // Anchor table deduplication
    let mut anchor_sids: FxHashMap<String, u32> = FxHashMap::default();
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

    // Shared KVG path bundle ($692) — emit only when at least one section actually emits KVG/Math shapes.
    fn items_use_path_bundle(items: &[StoryItem]) -> bool {
        items.iter().any(|item| match item {
            StoryItem::Kvg { drawing, .. } => !drawing.shapes.is_empty(),
            StoryItem::Math { block, .. } => !block.kvg_preview.shapes.is_empty(),
            StoryItem::List { items, .. } => {
                items.iter().any(|li| items_use_path_bundle(&li.children))
            }
            StoryItem::Container { items, .. } => items_use_path_bundle(items),
            _ => false,
        })
    }
    let needs_path_bundle = !builder.path_bundle.is_empty()
        && builder
            .sections
            .iter()
            .any(|sec| items_use_path_bundle(&sec.items));
    let path_bundle_sid = if needs_path_bundle {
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

    // Embedded Publisher Fonts ($262 root fragment + $418 bcRawFont)
    // Per Amazon's KFX spec (`kfxlib/yj_structure.py`: `$262` is in `ROOT_FRAGMENT_TYPES`),
    // published `.kfx` `$262` font fragments MUST have `fid: None` (empty/root entity ID)
    // and are omitted from `$419` `contains` and `entity_dependencies`.
    let has_embedded_fonts = !embedded_fonts.is_empty();
    for font in embedded_fonts {
        let font_raw_sid = symtab.intern(&font.kfx_location);
        entities.push(KfxEntity {
            ftype: 262,
            fid: None,
            payload: EntityPayload::Ion(IonValue::Struct(vec![
                (11, IonValue::String(font.family)),
                (12, IonValue::Symbol(if font.italic { 382 } else { 350 })),
                (13, IonValue::Symbol(if font.bold { 362 } else { 350 })),
                (165, IonValue::String(font.kfx_location)),
            ])),
        });
        entities.push(KfxEntity {
            ftype: SID_RAW_FONT,
            fid: Some(font_raw_sid),
            payload: EntityPayload::Raw(font.bytes),
        });
    }

    // Build sections ($260), storylines ($259), aux data ($597), position map ($264), offsets ($265), locations ($550)
    let doc_is_jp_vertical =
        (rtl && language.to_ascii_lowercase().starts_with("ja")) || builder.has_vertical_writing;
    let doc_writing_mode_sid: u32 = if doc_is_jp_vertical { 559 } else { 557 };
    let first_section_template_eid = builder.sections.first().map(|s| s.template_eid);
    let mut has_tables = false;
    let mut section_sids: Vec<u32> = Vec::with_capacity(builder.sections.len());
    let mut pos_map_entries: Vec<IonValue> = Vec::with_capacity(builder.sections.len());
    let mut pid_offsets: Vec<IonValue> = Vec::new();
    let mut location_entries: Vec<IonValue> = Vec::new();
    let mut semantic_groups: Vec<IonValue> = Vec::new();
    let mut illustrated_anchor_defs: Vec<(u32, IonValue)> = Vec::new();
    let mut illustrated_style_defs: Vec<(u32, IonValue)> = Vec::new();
    let mut illustrated_style_by_res: FxHashMap<u32, u32> = FxHashMap::default();
    let mut illustrated_body_style_sid: Option<u32> = None;
    let mut has_conditional_illustrated = false;
    let mut cur_pid: i64 = 0;
    let mut max_section_pid_count: i64 = 0;
    let mut next_loc_pid: i64 = 0;
    let mut pid_runs: Vec<PidTextRun> = Vec::new();

    for mut section in builder.sections {
        let sec_sid = symtab.intern(&section.sec_name);
        let story_sid = symtab.intern(&section.story_name);
        let ad_sid = symtab.intern(&format!("{}-ad", section.sec_name));
        section_sids.push(sec_sid);

        // When a chapter explicitly overrides `writing-mode` on `<body>` relative to the book's
        // document-level `$538` writing mode (e.g. a `writing-mode: horizontal-tb` appendix inside
        // a `vertical-rl` Japanese book), attach `$560` on BOTH the section `$141` page template
        // and a top-level `$270` wrapper container so KRF4 paginates and flows all headings and
        // paragraphs in the chapter's declared writing mode.
        let sec_wm_override_sid = if section.cover_dims.is_none()
            && let Some(sec_wm) = section.body_writing_mode_sid
            && sec_wm != doc_writing_mode_sid
        {
            let mut wm_style = StyleKey {
                font_size_milli: 1000,
                line_height_milli: 1000,
                ..Default::default()
            };
            {
                let r = wm_style.rich_mut();
                r.writing_mode_sid = Some(sec_wm);
                if sec_wm == 557 {
                    r.direction_sid = Some(376);
                }
            }
            let wm_style_sid = intern_style(&mut symtab, &wm_style);
            if !section.items.is_empty() {
                let inner_items = std::mem::take(&mut section.items);
                section.items = vec![StoryItem::Container {
                    eid: alloc_extra_eid(),
                    style: wm_style,
                    is_sidebar: false,
                    footnote_role: None,
                    items: inner_items,
                }];
            }
            Some(wm_style_sid)
        } else {
            None
        };

        // Section page templates ($141): cover, reflowable, or authentic Amazon Illustrated Layout
        // full-bleed `$270 ($156: $324, $157: s_il_N, $645) -> $146: [{ $159: $269, $176, $639..$642: 100 }]`.
        let mut cond_tpl_map: FxHashMap<i64, Vec<i64>> = FxHashMap::default();
        let mut initial_tpl_eids: Vec<i64> = Vec::new();

        let page_templates = if let Some((w, h)) = section.cover_dims {
            initial_tpl_eids.push(section.template_eid);
            vec![IonValue::Struct(vec![
                (155, IonValue::Int(section.template_eid as i128)),
                (176, IonValue::Symbol(story_sid)),
                (66, IonValue::Int(w as i128)),
                (67, IonValue::Int(h as i128)),
                (156, IonValue::Symbol(326)),
                (140, IonValue::Symbol(320)),
                (159, IonValue::Symbol(270)),
            ])]
        } else {
            let mut valid_trigs: Vec<(i64, u32)> = Vec::new();
            for t in &section.illustrated_triggers {
                if let Some(&res_sid) = res_sid_map.get(&t.res_name) {
                    if let Some(last) = valid_trigs.last_mut()
                        && last.0 == t.anchor_eid
                    {
                        last.1 = res_sid;
                    } else {
                        valid_trigs.push((t.anchor_eid, res_sid));
                    }
                }
            }
            if valid_trigs.is_empty() {
                initial_tpl_eids.push(section.template_eid);
                let mut tpl = build_plain_storyline_template(section.template_eid, story_sid, None);
                if let Some(wm_sid) = sec_wm_override_sid
                    && let IonValue::Struct(ref mut fields) = tpl
                {
                    fields.push((157, IonValue::Symbol(wm_sid)));
                }
                vec![tpl]
            } else {
                let il_body_style_sid = *illustrated_body_style_sid.get_or_insert_with(|| {
                    let sid = symtab.intern("s_il_body");
                    illustrated_style_defs.push((sid, build_illustrated_body_style(sid)));
                    sid
                });
                let mut intern_il_style = |res_sid: u32, symtab: &mut SymbolTable| -> u32 {
                    if let Some(&sid) = illustrated_style_by_res.get(&res_sid) {
                        return sid;
                    }
                    let idx = illustrated_style_by_res.len();
                    let sid = symtab.intern(&format!("s_il_{idx}"));
                    illustrated_style_defs
                        .push((sid, build_illustrated_template_style(sid, res_sid)));
                    illustrated_style_by_res.insert(res_sid, sid);
                    sid
                };
                let first_item_eid = section.items.first().map(StoryItem::eid);
                let starts_at_first = first_item_eid == Some(valid_trigs[0].0);

                if valid_trigs.len() == 1 && starts_at_first {
                    // Whole-section full-bleed backdrop: single unconditional `$141` template so
                    // every page (first, continuation, partial final) spans 100% height edge-to-edge
                    // with a proper `$157` body style (`s_il_body`) restoring user margins + top clearance.
                    let il_style_sid = intern_il_style(valid_trigs[0].1, &mut symtab);
                    let story_tpl_eid = alloc_extra_eid();
                    initial_tpl_eids.push(section.template_eid);
                    initial_tpl_eids.push(story_tpl_eid);
                    vec![build_illustrated_full_bleed_template(
                        section.template_eid,
                        story_tpl_eid,
                        il_style_sid,
                        il_body_style_sid,
                        story_sid,
                        None,
                    )]
                } else {
                    // Mid-section or multi-backdrop chapter: Amazon `$298` (`<`) range chain
                    // followed by the final unconditional full-bleed fallback template.
                    has_conditional_illustrated = true;
                    let mut anchor_sids: Vec<u32> = Vec::with_capacity(valid_trigs.len());
                    for &(anchor_eid, _) in &valid_trigs {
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
                                        IonValue::Int(anchor_eid as i128),
                                    )]),
                                ),
                            ]),
                        ));
                        anchor_sids.push(anc_sid);
                    }
                    let mut tpls: Vec<IonValue> = Vec::with_capacity(valid_trigs.len() + 1);
                    if !starts_at_first {
                        let pre_eid = alloc_extra_eid();
                        initial_tpl_eids.push(pre_eid);
                        tpls.push(build_plain_storyline_template(
                            pre_eid,
                            story_sid,
                            Some(build_illustrated_range_condition(anchor_sids[0])),
                        ));
                    }
                    for (idx, &(anchor_eid, res_sid)) in valid_trigs.iter().enumerate() {
                        let is_last = idx + 1 == valid_trigs.len();
                        let il_style_sid = intern_il_style(res_sid, &mut symtab);
                        let outer_eid = if is_last {
                            section.template_eid
                        } else {
                            alloc_extra_eid()
                        };
                        let inner_eid = alloc_extra_eid();
                        let cond = if is_last {
                            None
                        } else {
                            Some(build_illustrated_range_condition(anchor_sids[idx + 1]))
                        };
                        tpls.push(build_illustrated_full_bleed_template(
                            outer_eid,
                            inner_eid,
                            il_style_sid,
                            il_body_style_sid,
                            story_sid,
                            cond,
                        ));
                        if idx == 0 && starts_at_first {
                            initial_tpl_eids.push(outer_eid);
                            initial_tpl_eids.push(inner_eid);
                        } else {
                            let entry = cond_tpl_map.entry(anchor_eid).or_default();
                            entry.push(outer_eid);
                            entry.push(inner_eid);
                        }
                    }
                    tpls
                }
            }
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

        // Record initial page template PID(s); any conditional ($171) Illustrated Layout templates
        // starting later in the chapter are spliced right before their anchor EID during traversal.
        let sec_start_pid = cur_pid;
        let mut sec_eids: Vec<i64> = Vec::with_capacity(initial_tpl_eids.len() + 16);
        for &tpl_eid in &initial_tpl_eids {
            sec_eids.push(tpl_eid);
            pid_offsets.push(IonValue::Struct(vec![
                (184, IonValue::Int(cur_pid as i128)),
                (185, IonValue::Int(tpl_eid as i128)),
            ]));
            if section.cover_dims.is_none() && cur_pid >= next_loc_pid {
                location_entries.push(IonValue::Struct(vec![
                    (155, IonValue::Int(tpl_eid as i128)),
                    (143, IonValue::Int(0)),
                ]));
                next_loc_pid = cur_pid + 128;
            }
            cur_pid += 1;
        }

        // Build storyline content_list ($146) by moving text strings without cloning
        let mut story_nodes = Vec::with_capacity(section.items.len());
        serialize_story_items(
            section.items,
            &res_sid_map,
            path_bundle_sid,
            &mut symtab,
            &mut intern_style,
            &mut intern_anchor,
            &mut intern_content,
            ruby_frag_sid,
            ruby_text_style_sid,
            &mut ruby_entries,
            &mut alloc_extra_eid,
            &mut has_tables,
            &mut cond_tpl_map,
            &mut sec_eids,
            &mut pid_offsets,
            &mut location_entries,
            &mut next_loc_pid,
            &mut cur_pid,
            collect_pid_runs.then_some(&mut pid_runs),
            Some(&mut semantic_groups),
            &mut story_nodes,
        );

        max_section_pid_count = max_section_pid_count.max(cur_pid - sec_start_pid);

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
    for (sid, ion) in style_defs.into_iter().chain(illustrated_style_defs) {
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

    // Full Landmarks ($236 landmarks): cover, explicit EPUB3/guide landmarks, LOI/LOT & auto-srl.
    // Do NOT emit invalid `$408` ("End of Book") — `kfxlib` rejects `$408` and Kindle highlights
    // End instead of the chapter when reading the last chapter.
    let mut landmark_units: Vec<IonValue> = Vec::new();
    let mut emitted_landmark_kinds = FxHashSet::default();
    if let Some(cov_eid) = cover_template_eid {
        emitted_landmark_kinds.insert(LandmarkKind::Cover);
        landmark_units.push(make_landmark_unit(233, "cover-nav-unit", cov_eid));
    }
    for lm in landmarks {
        if lm.kind == LandmarkKind::EndOfContent || emitted_landmark_kinds.contains(&lm.kind) {
            continue;
        }
        if let Some(eid) = resolve_target_eid(&builder.targets, &lm.href) {
            emitted_landmark_kinds.insert(lm.kind);
            if let Some(sym) = lm.kind.kfx_symbol() {
                let extra_entries = match lm.kind {
                    LandmarkKind::ListOfIllustrations => std::mem::take(&mut loi_units),
                    LandmarkKind::ListOfTables => std::mem::take(&mut lot_units),
                    _ => Vec::new(),
                };
                landmark_units.push(make_landmark_unit_with_entries(
                    sym,
                    &lm.label,
                    eid,
                    extra_entries,
                ));
            } else {
                landmark_units.push(make_simple_nav_unit(&lm.label, eid));
            }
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
            landmark_units.push(make_landmark_unit_with_entries(
                400,
                "List of Illustrations",
                eid,
                loi_units,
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
            landmark_units.push(make_landmark_unit_with_entries(
                401,
                "List of Tables",
                eid,
                lot_units,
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
    let reflow_style_ver = if has_advanced_style { 14 } else { 10 };
    let mut features = vec![feature_entry(
        "com.amazon.yjconversion",
        "reflow-style",
        reflow_style_ver,
    )];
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
    if has_hdv_image {
        features.push(feature_entry("com.amazon.yjconversion", "yj_hdv", 1));
    }
    if has_jpeg_rst_marker {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_jpg_rst_marker_present",
            1,
        ));
    }
    if max_section_pid_count > 65_536 {
        let reflow_sec_ver = (((max_section_pid_count - 65_536) / (16 * 1024)) + 2).min(256);
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "reflow-section-size",
            reflow_sec_ver as i128,
        ));
    }
    if builder.has_illustrated_layout {
        features.push(illustrated_layout_feature_entry());
        if has_conditional_illustrated {
            features.push(conditional_structure_feature_entry());
        }
    }
    features.push(feature_entry(
        "SDK.Marker",
        "CanonicalFormat",
        if builder.has_illustrated_layout { 2 } else { 1 },
    ));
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
        kv("override_kindle_font", IonValue::Bool(has_embedded_fonts)),
        kv("title", IonValue::String(title.into())),
    ];
    if let Some(cov_res) = cover_res_name {
        title_entries.push(kv("cover_image", IonValue::String(cov_res.into())));
    }
    for name in author.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        title_entries.push(kv("author", IonValue::String(name.into())));
    }
    if let Some(ref pub_name) = rich_meta.publisher
        && !pub_name.trim().is_empty()
    {
        title_entries.push(kv("publisher", IonValue::String(pub_name.trim().into())));
    }
    if let Some(ref desc) = rich_meta.description
        && !desc.trim().is_empty()
    {
        title_entries.push(kv("description", IonValue::String(desc.trim().into())));
    }
    if let Some(ref date) = rich_meta.issue_date
        && !date.trim().is_empty()
    {
        title_entries.push(kv("issue_date", IonValue::String(date.trim().into())));
    }
    if let Some(ref ill) = rich_meta.illustrator {
        title_entries.push(kv("illustrator", IonValue::String(ill.clone())));
    }
    if let Some(ts) = title_sort.map(str::trim).filter(|s| !s.is_empty()) {
        title_entries.push(kv("title_pronunciation", IonValue::String(ts.into())));
    } else if let Some(ref tp) = rich_meta.title_pronunciation
        && !tp.trim().is_empty()
    {
        title_entries.push(kv(
            "title_pronunciation",
            IonValue::String(tp.trim().into()),
        ));
    }
    if let Some(asort) = author_sort.map(str::trim).filter(|s| !s.is_empty()) {
        title_entries.push(kv("author_pronunciation", IonValue::String(asort.into())));
    } else if let Some(ref ap) = rich_meta.author_pronunciation
        && !ap.trim().is_empty()
    {
        title_entries.push(kv(
            "author_pronunciation",
            IonValue::String(ap.trim().into()),
        ));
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
    if let Some(kt_cat) = crate::engine::kfx::build_kindle_thing_metadata_category(
        rich_meta.series_name.as_deref().unwrap_or(""),
        rich_meta.series_position.as_deref().unwrap_or(""),
        &rich_meta.tags,
    ) {
        categories.push(kt_cat);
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

    let container = KfxContainer {
        container_id,
        creator_app: "Kindle Thing".into(),
        creator_version: env!("CARGO_PKG_VERSION").into(),
        symtab,
        format_capabilities: IonValue::List(vec![IonValue::Struct(vec![
            (492, IonValue::String("kfxgen.textBlock".into())),
            (SID_VERSION, IonValue::Int(1)),
        ])]),
        entities,
    };
    (container, cur_pid, pid_runs)
}

fn advance_locations(
    location_entries: &mut Vec<IonValue>,
    next_loc_pid: &mut i64,
    cur_pid: i64,
    eid: i64,
    span_len: i64,
) {
    let end_pid = cur_pid + span_len.max(1);
    while *next_loc_pid < end_pid {
        let off = (*next_loc_pid - cur_pid).max(0);
        location_entries.push(IonValue::Struct(vec![
            (155, IonValue::Int(eid as i128)),
            (143, IonValue::Int(off as i128)),
        ]));
        *next_loc_pid += 128;
    }
}

fn splice_conditional_templates(
    anchor_eid: i64,
    cond_tpl_map: &mut FxHashMap<i64, Vec<i64>>,
    sec_eids: &mut Vec<i64>,
    pid_offsets: &mut Vec<IonValue>,
    location_entries: &mut Vec<IonValue>,
    next_loc_pid: &mut i64,
    cur_pid: &mut i64,
) {
    if let Some(tpl_eids) = cond_tpl_map.remove(&anchor_eid) {
        for tpl_eid in tpl_eids {
            sec_eids.push(tpl_eid);
            pid_offsets.push(IonValue::Struct(vec![
                (184, IonValue::Int(*cur_pid as i128)),
                (185, IonValue::Int(tpl_eid as i128)),
            ]));
            advance_locations(location_entries, next_loc_pid, *cur_pid, tpl_eid, 1);
            *cur_pid += 1;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn serialize_table_nodes<FS, FA, FC, FE>(
    eid: i64,
    caption: Option<Box<TextBlock>>,
    border_collapse: bool,
    metrics: TableMetrics,
    header_eid: Option<i64>,
    header_rows: Vec<TableRowData>,
    body_eid: Option<i64>,
    body_rows: Vec<TableRowData>,
    style: &StyleKey,
    symtab: &mut SymbolTable,
    intern_style: &mut FS,
    intern_anchor: &mut FA,
    intern_content: &mut FC,
    ruby_frag_sid: Option<u32>,
    ruby_text_style_sid: Option<u32>,
    ruby_entries: &mut Vec<IonValue>,
    alloc_extra_eid: &mut FE,
    has_tables: &mut bool,
    cond_tpl_map: &mut FxHashMap<i64, Vec<i64>>,
    sec_eids: &mut Vec<i64>,
    pid_offsets: &mut Vec<IonValue>,
    location_entries: &mut Vec<IonValue>,
    next_loc_pid: &mut i64,
    cur_pid: &mut i64,
    mut pid_runs: Option<&mut Vec<PidTextRun>>,
    out_nodes: &mut Vec<IonValue>,
) where
    FS: FnMut(&mut SymbolTable, &StyleKey) -> u32,
    FA: FnMut(&mut SymbolTable, &str) -> Option<u32>,
    FC: FnMut(&mut SymbolTable, String) -> IonValue,
    FE: FnMut() -> i64,
{
    *has_tables = true;
    // Emit table caption ($615: $453 caption) immediately above table if present
    if let Some(cap) = caption {
        let cap_style_sid = intern_style(symtab, &cap.style);
        let char_count = cap.text.chars().count().max(1) as i64;
        let sidecar_text = pid_runs.is_some().then(|| cap.text.clone());
        let cap_ref = intern_content(symtab, cap.text);
        let cap_events = build_style_events(
            &cap.spans,
            symtab,
            intern_style,
            intern_anchor,
            ruby_frag_sid,
            ruby_text_style_sid,
            ruby_entries,
            alloc_extra_eid,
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
        out_nodes.push(IonValue::Struct(cfields));

        splice_conditional_templates(
            cap.eid,
            cond_tpl_map,
            sec_eids,
            pid_offsets,
            location_entries,
            next_loc_pid,
            cur_pid,
        );
        if let (Some(runs), Some(text)) = (pid_runs.as_deref_mut(), sidecar_text) {
            runs.push(PidTextRun {
                start_pid: *cur_pid,
                text,
            });
        }
        sec_eids.push(cap.eid);
        pid_offsets.push(IonValue::Struct(vec![
            (184, IonValue::Int(*cur_pid as i128)),
            (185, IonValue::Int(cap.eid as i128)),
        ]));
        advance_locations(
            location_entries,
            next_loc_pid,
            *cur_pid,
            cap.eid,
            char_count,
        );
        *cur_pid += char_count;
    }

    let table_style_sid = intern_style(symtab, style);

    splice_conditional_templates(
        eid,
        cond_tpl_map,
        sec_eids,
        pid_offsets,
        location_entries,
        next_loc_pid,
        cur_pid,
    );
    sec_eids.push(eid);
    pid_offsets.push(IonValue::Struct(vec![
        (184, IonValue::Int(*cur_pid as i128)),
        (185, IonValue::Int(eid as i128)),
    ]));
    advance_locations(location_entries, next_loc_pid, *cur_pid, eid, 1);
    *cur_pid += 1;

    let mut table_parts = Vec::new();
    let groups: [(Option<i64>, u32, Vec<TableRowData>); 2] =
        [(header_eid, 151, header_rows), (body_eid, 454, body_rows)];
    for (group_eid_opt, group_type, rows) in groups {
        let Some(group_eid) = group_eid_opt else {
            continue;
        };
        splice_conditional_templates(
            group_eid,
            cond_tpl_map,
            sec_eids,
            pid_offsets,
            location_entries,
            next_loc_pid,
            cur_pid,
        );
        sec_eids.push(group_eid);
        pid_offsets.push(IonValue::Struct(vec![
            (184, IonValue::Int(*cur_pid as i128)),
            (185, IonValue::Int(group_eid as i128)),
        ]));
        *cur_pid += 1;

        let mut row_nodes = Vec::with_capacity(rows.len());
        for row in rows {
            splice_conditional_templates(
                row.row_eid,
                cond_tpl_map,
                sec_eids,
                pid_offsets,
                location_entries,
                next_loc_pid,
                cur_pid,
            );
            sec_eids.push(row.row_eid);
            pid_offsets.push(IonValue::Struct(vec![
                (184, IonValue::Int(*cur_pid as i128)),
                (185, IonValue::Int(row.row_eid as i128)),
            ]));
            *cur_pid += 1;

            let mut cell_nodes = Vec::with_capacity(row.cells.len());
            for cell in row.cells {
                let cell_box_sid = intern_style(symtab, &cell.cell_style);
                splice_conditional_templates(
                    cell.cell_eid,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                );
                sec_eids.push(cell.cell_eid);
                pid_offsets.push(IonValue::Struct(vec![
                    (184, IonValue::Int(*cur_pid as i128)),
                    (185, IonValue::Int(cell.cell_eid as i128)),
                ]));
                advance_locations(location_entries, next_loc_pid, *cur_pid, cell.cell_eid, 1);
                *cur_pid += 1;

                let mut inner_nodes = Vec::new();
                if !cell.block.text.is_empty() {
                    let txt_style_sid = intern_style(symtab, &cell.block.style);
                    let char_count = cell.block.text.chars().count().max(1) as i64;
                    let sidecar_text = pid_runs.is_some().then(|| cell.block.text.clone());
                    let content_ref = intern_content(symtab, cell.block.text);
                    let events = build_style_events(
                        &cell.block.spans,
                        symtab,
                        intern_style,
                        intern_anchor,
                        ruby_frag_sid,
                        ruby_text_style_sid,
                        ruby_entries,
                        alloc_extra_eid,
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

                    splice_conditional_templates(
                        cell.block.eid,
                        cond_tpl_map,
                        sec_eids,
                        pid_offsets,
                        location_entries,
                        next_loc_pid,
                        cur_pid,
                    );
                    if let (Some(runs), Some(text)) = (pid_runs.as_deref_mut(), sidecar_text) {
                        runs.push(PidTextRun {
                            start_pid: *cur_pid,
                            text,
                        });
                    }
                    sec_eids.push(cell.block.eid);
                    pid_offsets.push(IonValue::Struct(vec![
                        (184, IonValue::Int(*cur_pid as i128)),
                        (185, IonValue::Int(cell.block.eid as i128)),
                    ]));
                    advance_locations(
                        location_entries,
                        next_loc_pid,
                        *cur_pid,
                        cell.block.eid,
                        char_count,
                    );
                    *cur_pid += char_count;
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
    out_nodes.push(IonValue::Struct(tbl_fields));
}

#[allow(clippy::too_many_arguments)]
fn serialize_story_items<FS, FA, FC, FE>(
    items: Vec<StoryItem>,
    res_sid_map: &FxHashMap<String, u32>,
    path_bundle_sid: Option<u32>,
    symtab: &mut SymbolTable,
    intern_style: &mut FS,
    intern_anchor: &mut FA,
    intern_content: &mut FC,
    ruby_frag_sid: Option<u32>,
    ruby_text_style_sid: Option<u32>,
    ruby_entries: &mut Vec<IonValue>,
    alloc_extra_eid: &mut FE,
    has_tables: &mut bool,
    cond_tpl_map: &mut FxHashMap<i64, Vec<i64>>,
    sec_eids: &mut Vec<i64>,
    pid_offsets: &mut Vec<IonValue>,
    location_entries: &mut Vec<IonValue>,
    next_loc_pid: &mut i64,
    cur_pid: &mut i64,
    mut pid_runs: Option<&mut Vec<PidTextRun>>,
    mut semantic_groups: Option<&mut Vec<IonValue>>,
    out_nodes: &mut Vec<IonValue>,
) where
    FS: FnMut(&mut SymbolTable, &StyleKey) -> u32,
    FA: FnMut(&mut SymbolTable, &str) -> Option<u32>,
    FC: FnMut(&mut SymbolTable, String) -> IonValue,
    FE: FnMut() -> i64,
{
    for item in items {
        match item {
            StoryItem::Text(tb) => {
                let style_sid = intern_style(symtab, &tb.style);
                let char_count = tb.text.chars().count().max(1) as i64;
                let sidecar_text = pid_runs.is_some().then(|| tb.text.clone());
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
                out_nodes.push(IonValue::Struct(fields));

                // Accessibility semantic group ($855/$856/$857/$858/$859)
                if let Some(sg) = semantic_groups.as_deref_mut() {
                    let sem_gid = sg.len() as i128 + 1;
                    let sem_type = if tb.heading_level.is_some() { 859 } else { 858 };
                    sg.push(IonValue::Struct(vec![
                        (857, IonValue::Int(sem_gid)),
                        (159, IonValue::Symbol(sem_type)),
                        (155, IonValue::Int(tb.eid as i128)),
                    ]));
                }

                splice_conditional_templates(
                    tb.eid,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                );
                if let (Some(runs), Some(text)) = (pid_runs.as_deref_mut(), sidecar_text) {
                    runs.push(PidTextRun {
                        start_pid: *cur_pid,
                        text,
                    });
                }
                sec_eids.push(tb.eid);
                pid_offsets.push(IonValue::Struct(vec![
                    (184, IonValue::Int(*cur_pid as i128)),
                    (185, IonValue::Int(tb.eid as i128)),
                ]));
                advance_locations(location_entries, next_loc_pid, *cur_pid, tb.eid, char_count);
                *cur_pid += char_count;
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
                let style_sid = intern_style(symtab, &style);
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
                out_nodes.push(IonValue::Struct(fields));

                splice_conditional_templates(
                    eid,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                );
                sec_eids.push(eid);
                pid_offsets.push(IonValue::Struct(vec![
                    (184, IonValue::Int(*cur_pid as i128)),
                    (185, IonValue::Int(eid as i128)),
                ]));
                advance_locations(location_entries, next_loc_pid, *cur_pid, eid, 1);
                *cur_pid += 1;
            }
            StoryItem::Kvg {
                eid,
                drawing,
                style,
            } => {
                let Some(pb_sid) = path_bundle_sid else {
                    continue;
                };
                let style_sid = intern_style(symtab, &style);
                out_nodes.push(kvg_drawing_to_ion(eid, &drawing, pb_sid, Some(style_sid)));
                splice_conditional_templates(
                    eid,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                );
                sec_eids.push(eid);
                pid_offsets.push(IonValue::Struct(vec![
                    (184, IonValue::Int(*cur_pid as i128)),
                    (185, IonValue::Int(eid as i128)),
                ]));
                advance_locations(location_entries, next_loc_pid, *cur_pid, eid, 1);
                *cur_pid += 1;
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
                let outer_style_sid = intern_style(symtab, &style);
                let kvg_style_sid = intern_style(
                    symtab,
                    &StyleKey {
                        font_size_milli: 1000,
                        line_height_milli: 1000,
                        ..Default::default()
                    },
                );
                let alt_ref = intern_content(symtab, block.readable_alt.clone());
                let mathml_ref = intern_content(symtab, block.raw_mathml.clone());
                out_nodes.push(mathml_to_ion(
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
                splice_conditional_templates(
                    eid,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                );
                // Per Amazon Kindle Previewer 3.107.0 and `kfxlib/yj_position_location.py`
                // (lines 180-181, 344-347, 466), each of the 3 MathML EIDs (`$688` math,
                // `$689` mathsegment, `$272` KVG preview) occupies length 1 and advances
                // `cpi_pid_` by +1 (`advance=False` only suppresses parent-EID offset tracking).
                for meid in [eid, seg_eid, kvg_eid] {
                    sec_eids.push(meid);
                    pid_offsets.push(IonValue::Struct(vec![
                        (184, IonValue::Int(*cur_pid as i128)),
                        (185, IonValue::Int(meid as i128)),
                    ]));
                    advance_locations(location_entries, next_loc_pid, *cur_pid, meid, 1);
                    *cur_pid += 1;
                }
            }
            StoryItem::Hr { eid, style } => {
                let style_sid = intern_style(symtab, &style);
                out_nodes.push(IonValue::Struct(vec![
                    (155, IonValue::Int(eid as i128)),
                    (157, IonValue::Symbol(style_sid)),
                    (159, IonValue::Symbol(596)),
                ]));
                splice_conditional_templates(
                    eid,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                );
                sec_eids.push(eid);
                pid_offsets.push(IonValue::Struct(vec![
                    (184, IonValue::Int(*cur_pid as i128)),
                    (185, IonValue::Int(eid as i128)),
                ]));
                advance_locations(location_entries, next_loc_pid, *cur_pid, eid, 1);
                *cur_pid += 1;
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
                    res_sid_map,
                    path_bundle_sid,
                    symtab,
                    intern_style,
                    intern_anchor,
                    intern_content,
                    ruby_frag_sid,
                    ruby_text_style_sid,
                    ruby_entries,
                    alloc_extra_eid,
                    has_tables,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                    pid_runs.as_deref_mut(),
                );
                out_nodes.push(list_node);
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
                serialize_table_nodes(
                    eid,
                    caption,
                    border_collapse,
                    metrics,
                    header_eid,
                    header_rows,
                    body_eid,
                    body_rows,
                    &style,
                    symtab,
                    intern_style,
                    intern_anchor,
                    intern_content,
                    ruby_frag_sid,
                    ruby_text_style_sid,
                    ruby_entries,
                    alloc_extra_eid,
                    has_tables,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                    pid_runs.as_deref_mut(),
                    out_nodes,
                );
            }
            StoryItem::Container {
                eid,
                style,
                is_sidebar,
                footnote_role,
                items,
            } => {
                // Verified against Amazon KP3 3.107.0 `$265` and `kfxlib/yj_position_location.py:465-466`:
                // a `$270` container with `$146` children occupies length 1 PID BEFORE its children.
                let style_sid = intern_style(symtab, &style);
                splice_conditional_templates(
                    eid,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                );
                sec_eids.push(eid);
                pid_offsets.push(IonValue::Struct(vec![
                    (184, IonValue::Int(*cur_pid as i128)),
                    (185, IonValue::Int(eid as i128)),
                ]));
                advance_locations(location_entries, next_loc_pid, *cur_pid, eid, 1);
                *cur_pid += 1;

                let mut child_nodes = Vec::with_capacity(items.len());
                serialize_story_items(
                    items,
                    res_sid_map,
                    path_bundle_sid,
                    symtab,
                    intern_style,
                    intern_anchor,
                    intern_content,
                    ruby_frag_sid,
                    ruby_text_style_sid,
                    ruby_entries,
                    alloc_extra_eid,
                    has_tables,
                    cond_tpl_map,
                    sec_eids,
                    pid_offsets,
                    location_entries,
                    next_loc_pid,
                    cur_pid,
                    pid_runs.as_deref_mut(),
                    semantic_groups.as_deref_mut(),
                    &mut child_nodes,
                );

                let mut fields = vec![
                    (155, IonValue::Int(eid as i128)),
                    (156, IonValue::Symbol(323)), // vertical layout
                    (157, IonValue::Symbol(style_sid)),
                ];
                if style.rich.as_deref().is_some_and(|r| {
                    r.bg_cover == Some(true) && r.bg_image_res.is_some() && r.bg_gradient.is_none()
                }) {
                    let pct = |v: i128| {
                        IonValue::Struct(vec![
                            (307, IonValue::dec_int(v)),
                            (306, IonValue::Symbol(314)),
                        ])
                    };
                    // Official Amazon KP3 3.107.0 `$645 yj.max_crop` for `background-size: cover`
                    fields.push((
                        645,
                        IonValue::Struct(vec![
                            (58, pct(0)),
                            (59, pct(0)),
                            (60, pct(100)),
                            (61, pct(100)),
                        ]),
                    ));
                }
                if let Some(fn_role) = footnote_role {
                    fields.push((615, IonValue::Symbol(fn_role.classification_sid())));
                    fields.push((183, IonValue::Symbol(455))); // footer
                } else if is_sidebar {
                    fields.push((615, IonValue::Symbol(280))); // sidebar
                }
                fields.push((159, IonValue::Symbol(270))); // container
                fields.push((146, IonValue::List(child_nodes)));
                out_nodes.push(IonValue::Struct(fields));
            }
        }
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
    res_sid_map: &FxHashMap<String, u32>,
    path_bundle_sid: Option<u32>,
    symtab: &mut SymbolTable,
    intern_style: &mut FS,
    intern_anchor: &mut FA,
    intern_content: &mut FC,
    ruby_frag_sid: Option<u32>,
    ruby_text_style_sid: Option<u32>,
    ruby_entries: &mut Vec<IonValue>,
    alloc_extra_eid: &mut FE,
    has_tables: &mut bool,
    cond_tpl_map: &mut FxHashMap<i64, Vec<i64>>,
    sec_eids: &mut Vec<i64>,
    pid_offsets: &mut Vec<IonValue>,
    location_entries: &mut Vec<IonValue>,
    next_loc_pid: &mut i64,
    cur_pid: &mut i64,
    mut pid_runs: Option<&mut Vec<PidTextRun>>,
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
    splice_conditional_templates(
        eid,
        cond_tpl_map,
        sec_eids,
        pid_offsets,
        location_entries,
        next_loc_pid,
        cur_pid,
    );
    sec_eids.push(eid);
    pid_offsets.push(IonValue::Struct(vec![
        (184, IonValue::Int(*cur_pid as i128)),
        (185, IonValue::Int(eid as i128)),
    ]));
    advance_locations(location_entries, next_loc_pid, *cur_pid, eid, 1);
    *cur_pid += 1;

    let mut li_nodes = Vec::with_capacity(items.len());
    for mut li in items {
        if li.children.len() == 1 && matches!(li.children[0], StoryItem::Text(_)) {
            let StoryItem::Text(tb) = li.children.pop().unwrap() else {
                unreachable!()
            };
            let char_count = tb.text.chars().count().max(1) as i64;
            let tb_style_sid = intern_style(symtab, &tb.style);
            let sidecar_text = pid_runs.is_some().then(|| tb.text.clone());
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
            // Emit `tb.eid` directly so targets/headings/landmarks recorded on `tb.eid` stay valid.
            let mut fields = vec![
                (155, IonValue::Int(tb.eid as i128)),
                (157, IonValue::Symbol(tb_style_sid)),
                (159, IonValue::Symbol(277)),
            ];
            if !events.is_empty() {
                fields.push((142, IonValue::List(events)));
            }
            fields.push((145, content_ref));
            li_nodes.push(IonValue::Struct(fields));

            splice_conditional_templates(
                tb.eid,
                cond_tpl_map,
                sec_eids,
                pid_offsets,
                location_entries,
                next_loc_pid,
                cur_pid,
            );
            if let (Some(runs), Some(text)) = (pid_runs.as_deref_mut(), sidecar_text) {
                runs.push(PidTextRun {
                    start_pid: *cur_pid,
                    text,
                });
            }
            sec_eids.push(tb.eid);
            pid_offsets.push(IonValue::Struct(vec![
                (184, IonValue::Int(*cur_pid as i128)),
                (185, IonValue::Int(tb.eid as i128)),
            ]));
            advance_locations(location_entries, next_loc_pid, *cur_pid, tb.eid, char_count);
            *cur_pid += char_count;
            continue;
        }

        // Complex list item (e.g., text + nested list, styled containers, images, vectors, tables)
        splice_conditional_templates(
            li.eid,
            cond_tpl_map,
            sec_eids,
            pid_offsets,
            location_entries,
            next_loc_pid,
            cur_pid,
        );
        sec_eids.push(li.eid);
        pid_offsets.push(IonValue::Struct(vec![
            (184, IonValue::Int(*cur_pid as i128)),
            (185, IonValue::Int(li.eid as i128)),
        ]));
        advance_locations(location_entries, next_loc_pid, *cur_pid, li.eid, 1);
        *cur_pid += 1;

        let mut child_nodes = Vec::with_capacity(li.children.len());
        serialize_story_items(
            li.children,
            res_sid_map,
            path_bundle_sid,
            symtab,
            intern_style,
            intern_anchor,
            intern_content,
            ruby_frag_sid,
            ruby_text_style_sid,
            ruby_entries,
            alloc_extra_eid,
            has_tables,
            cond_tpl_map,
            sec_eids,
            pid_offsets,
            location_entries,
            next_loc_pid,
            cur_pid,
            pid_runs.as_deref_mut(),
            None,
            &mut child_nodes,
        );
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
    make_landmark_unit_with_entries(landmark_sid, label, eid, Vec::new())
}

fn make_landmark_unit_with_entries(
    landmark_sid: u32,
    label: &str,
    eid: i64,
    entries: Vec<IonValue>,
) -> IonValue {
    let mut fields = vec![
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
    ];
    if !entries.is_empty() {
        fields.push((247, IonValue::List(entries)));
    }
    IonValue::Annotated(vec![393], Box::new(IonValue::Struct(fields)))
}

fn build_nav_link_units(entries: &[NavLinkEntry], targets: &TargetMap) -> Vec<IonValue> {
    entries
        .iter()
        .filter_map(|e| {
            let eid = resolve_target_eid(targets, &e.href)?;
            Some(make_simple_nav_unit(&e.label, eid))
        })
        .collect()
}

fn resolve_target_eid(targets: &TargetMap, href: &str) -> Option<i64> {
    let (doc_path, frag) = match href.split_once('#') {
        Some((p, f)) if !f.is_empty() => (p, Some(f)),
        Some((p, _)) => (p, None),
        None => (href, None),
    };
    let direct = targets.get(doc_path);
    if let Some(f) = frag {
        if let Some((_, frags)) = direct
            && let Some(&eid) = frags.get(f)
        {
            return Some(eid);
        }
        if doc_path.contains('%') {
            let decoded_doc = percent_decode(doc_path);
            if let Some((dec_doc_eid, dec_frags)) = targets.get(&decoded_doc) {
                if let Some(&eid) = dec_frags.get(f) {
                    return Some(eid);
                }
                return direct.and_then(|(e, _)| *e).or(*dec_doc_eid);
            }
        }
    }
    if let Some((Some(eid), _)) = direct {
        return Some(*eid);
    }
    if doc_path.contains('%') {
        let decoded_doc = percent_decode(doc_path);
        return targets.get(&decoded_doc).and_then(|(e, _)| *e);
    }
    None
}

fn build_toc_units(entries: &[TocEntry], targets: &TargetMap) -> Vec<IonValue> {
    build_toc_units_depth(entries, targets, 0)
}

fn build_toc_units_depth(entries: &[TocEntry], targets: &TargetMap, depth: usize) -> Vec<IonValue> {
    if depth >= MAX_TOC_DEPTH {
        return Vec::new();
    }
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
        let children = build_toc_units_depth(&entry.children, targets, depth + 1);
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

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};
    use std::io::Write as _;

    #[test]
    fn boxed_rich_css_keeps_style_types_compact() {
        assert!(
            std::mem::size_of::<StyleKey>() <= 128,
            "StyleKey too large: {}",
            std::mem::size_of::<StyleKey>()
        );
        assert!(
            std::mem::size_of::<CssProps>() <= 128,
            "CssProps too large: {}",
            std::mem::size_of::<CssProps>()
        );
        assert!(
            std::mem::size_of::<InlineFormat>() <= 128,
            "InlineFormat too large: {}",
            std::mem::size_of::<InlineFormat>()
        );
    }

    #[test]
    fn inline_accum_collapses_whitespace_and_merges_spans_deterministically() {
        let mut acc = InlineAccum::new(false, false, false);
        let plain = Rc::new(InlineFormat::default());
        let bold = Rc::new(InlineFormat {
            bold: true,
            ..Default::default()
        });
        let italic = Rc::new(InlineFormat {
            italic: true,
            ..Default::default()
        });

        acc.push_str("  hello   world  ", &plain);
        acc.push_str("  café   naïve ", &bold);
        acc.push_str("end", &italic);
        assert_eq!(acc.text, "hello world café naïve end");
        assert_eq!(acc.char_len, acc.text.chars().count());
        assert_eq!(acc.spans.len(), 2);
        // "café naïve " (including trailing bold space before italic)
        assert_eq!(acc.spans[0].offset, 12);
        assert_eq!(acc.spans[0].len, 11);
        assert!(acc.spans[0].style.as_ref().unwrap().bold == 2);
        // "end"
        assert_eq!(acc.spans[1].offset, 23);
        assert_eq!(acc.spans[1].len, 3);
        assert!(acc.spans[1].style.as_ref().unwrap().italic);
    }

    #[test]
    fn unsafe_href_scheme_handles_obfuscation_and_unicode() {
        assert!(is_unsafe_href_scheme("  \tJaVa\nScRiPt:alert(1)"));
        assert!(is_unsafe_href_scheme("javascript:héllo"));
        assert!(is_unsafe_href_scheme("DATA:text/html,foo"));
        assert!(is_unsafe_href_scheme("vbscript:msgbox"));
        assert!(!is_unsafe_href_scheme("https://example.com"));
        assert!(!is_unsafe_href_scheme("éjavascript:foo"));
        assert!(!is_unsafe_href_scheme("#section-1"));
    }

    #[test]
    fn parallel_spine_and_image_transcoding_is_deterministic() {
        let dir = std::env::temp_dir().join(format!("kindle-epub-par-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let epub_path = dir.join("multi.epub");

        // Build two distinct PNG images so parallel non-baseline image transcoding runs!
        let mut png1 = Vec::new();
        let img1 = RgbaImage::from_pixel(48, 64, Rgba([220, 40, 40, 255]));
        image::DynamicImage::ImageRgba8(img1)
            .write_to(&mut Cursor::new(&mut png1), image::ImageFormat::Png)
            .unwrap();
        let mut png2 = Vec::new();
        let img2 = RgbaImage::from_pixel(64, 48, Rgba([40, 120, 220, 255]));
        image::DynamicImage::ImageRgba8(img2)
            .write_to(&mut Cursor::new(&mut png2), image::ImageFormat::Png)
            .unwrap();

        {
            let f = File::create(&epub_path).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default();
            z.start_file("META-INF/container.xml", opt).unwrap();
            z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
            z.start_file("OEBPS/style.css", opt).unwrap();
            z.write_all(
                b"p.lead { color: #223344; font-style: italic; } h1 { text-align: center; }",
            )
            .unwrap();
            z.start_file("OEBPS/nav.xhtml", opt).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="ch1.xhtml">Ch 1</a></li><li><a href="ch6.xhtml#end">Ch 6</a></li></ol></nav><nav epub:type="page-list"><ol><li><a href="ch1.xhtml">1</a></li></ol></nav></body></html>"#).unwrap();
            z.start_file("OEBPS/img1.png", opt).unwrap();
            z.write_all(&png1).unwrap();
            z.start_file("OEBPS/img2.png", opt).unwrap();
            z.write_all(&png2).unwrap();

            let mut manifest = String::from(
                r#"<item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
                   <item id="css" href="style.css" media-type="text/css"/>
                   <item id="i1" href="img1.png" media-type="image/png"/>
                   <item id="i2" href="img2.png" media-type="image/png"/>"#,
            );
            let mut spine = String::new();
            for i in 1..=6 {
                manifest.push_str(&format!(
                    r#"<item id="c{i}" href="ch{i}.xhtml" media-type="application/xhtml+xml"/>"#
                ));
                spine.push_str(&format!(r#"<itemref idref="c{i}"/>"#));
                z.start_file(format!("OEBPS/ch{i}.xhtml"), opt).unwrap();
                let img_tag = if i % 2 == 1 {
                    r#"<img src="img1.png" alt="One"/>"#
                } else {
                    r#"<img src="img2.png" alt="Two"/>"#
                };
                let extra_id = if i == 6 { r#" id="end""# } else { "" };
                let xhtml = format!(
                    r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><link rel="stylesheet" href="style.css"/></head><body><h1{extra_id}>Chapter {i}</h1><p class="lead">Paragraph {i} with <em>emphasis</em> and <a href="ch1.xhtml">backlink</a>.</p>{img_tag}<math><msup><mi>x</mi><mn>{i}</mn></msup><mo>=</mo><mn>1</mn></math></body></html>"#
                );
                z.write_all(xhtml.as_bytes()).unwrap();
            }
            z.start_file("OEBPS/content.opf", opt).unwrap();
            let opf = format!(
                r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0"><metadata><dc:title>Parallel Book</dc:title><dc:language>en</dc:language></metadata><manifest>{manifest}</manifest><spine>{spine}</spine></package>"#
            );
            z.write_all(opf.as_bytes()).unwrap();
            z.finish().unwrap();
        }

        let id = Uuid::new_v4().to_string();
        let out1 = dir.join("out1.kfx");
        let out2 = dir.join("out2.kfx");
        let (s1, _) = compile_epub_to_kfx_with_overrides(
            &epub_path,
            &out1,
            "Parallel Book",
            "Author",
            &id,
            None,
            &EpubCompileOverrides::default(),
            |_, _| {},
        )
        .unwrap();
        let (s2, _) = compile_epub_to_kfx_with_overrides(
            &epub_path,
            &out2,
            "Parallel Book",
            "Author",
            &id,
            None,
            &EpubCompileOverrides::default(),
            |_, _| {},
        )
        .unwrap();
        // Byte-for-byte deterministic KFX output across parallel runs!
        assert_eq!(s1.content_hash, s2.content_hash);
        assert_eq!(std::fs::read(&out1).unwrap(), std::fs::read(&out2).unwrap());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn wave2_style_shadows_use_symbol_498_color() {
        let rich = RichCssProps {
            box_shadow: Some(crate::engine::epub_rich::ShadowSpec {
                color: 0x8011_2233,
                offset_x_pt_x10: 25,
                offset_y_pt_x10: 50,
                blur_pt_x10: 35,
            }),
            text_shadow: Some(crate::engine::epub_rich::ShadowSpec {
                color: 0xFF44_5566,
                offset_x_pt_x10: 10,
                offset_y_pt_x10: 20,
                blur_pt_x10: 25,
            }),
            ..Default::default()
        };
        let key = StyleKey {
            rich: Some(Box::new(rich)),
            ..Default::default()
        };
        let ion = key.to_ion(1000, &FxHashMap::default(), &FxHashMap::default());

        // KP3 3.107.0 encodes $496 and $497 as single IonValue::Struct (NOT IonValue::List)
        let box_shadow = ion.field(496).unwrap();
        assert!(
            box_shadow.as_list().is_none(),
            "$496 must be Struct, not List"
        );
        assert_eq!(
            box_shadow.field(498).and_then(IonValue::as_i64),
            Some(0x8011_2233)
        );
        assert!(box_shadow.field(499).is_some());
        assert!(box_shadow.field(500).is_some());
        assert!(box_shadow.field(501).is_some());
        assert!(box_shadow.field(70).is_none());

        let text_shadow = ion.field(497).unwrap();
        assert!(
            text_shadow.as_list().is_none(),
            "$497 must be Struct, not List"
        );
        assert_eq!(
            text_shadow.field(498).and_then(IonValue::as_i64),
            Some(0xFF44_5566)
        );
        assert!(text_shadow.field(499).is_some());
        assert!(text_shadow.field(500).is_some());
        assert!(text_shadow.field(501).is_some());
        assert!(text_shadow.field(70).is_none());
    }

    fn find_feature_major(container: &KfxContainer, ns: &str, name: &str) -> Option<i64> {
        let ent = container.entities.iter().find(|e| e.ftype == 585)?;
        let EntityPayload::Ion(ion) = &ent.payload else {
            return None;
        };
        for feat in ion.field(590)?.as_list()? {
            if feat.field(586).and_then(IonValue::as_str) == Some(ns)
                && feat.field(492).and_then(IonValue::as_str) == Some(name)
            {
                return feat.field(589)?.field(SID_VERSION)?.field(587)?.as_i64();
            }
        }
        None
    }

    fn has_ion_type(node: &IonValue, target_type: u32) -> bool {
        if node.field(159).and_then(IonValue::as_symbol) == Some(target_type) {
            return true;
        }
        if let Some(children) = node.field(146).and_then(IonValue::as_list) {
            return children.iter().any(|c| has_ion_type(c, target_type));
        }
        false
    }

    #[test]
    fn wave2_reflowable_fonts_nested_tables_mathml_illustrated_and_metadata() {
        let dir = std::env::temp_dir().join(format!("kindle-epub-wave2-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let epub_path = dir.join("wave2.epub");

        let mut png1 = Vec::new();
        image::DynamicImage::ImageRgba8(RgbaImage::from_pixel(32, 32, Rgba([200, 60, 40, 255])))
            .write_to(&mut Cursor::new(&mut png1), image::ImageFormat::Png)
            .unwrap();
        let mut png2 = Vec::new();
        image::DynamicImage::ImageRgba8(RgbaImage::from_pixel(32, 32, Rgba([40, 100, 200, 255])))
            .write_to(&mut Cursor::new(&mut png2), image::ImageFormat::Png)
            .unwrap();
        let mut fake_ttf = vec![0x00, 0x01, 0x00, 0x00];
        fake_ttf.extend_from_slice(&[0u8; 32]);

        {
            let f = File::create(&epub_path).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default();
            z.start_file("META-INF/container.xml", opt).unwrap();
            z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
            z.start_file("OEBPS/style.css", opt).unwrap();
            z.write_all(
                br#"@font-face { font-family: "TestSerif"; src: url("fonts/test.ttf"); font-weight: bold; font-style: italic; }"#,
            )
            .unwrap();
            z.start_file("OEBPS/fonts/test.ttf", opt).unwrap();
            z.write_all(&fake_ttf).unwrap();
            z.start_file("OEBPS/bg1.png", opt).unwrap();
            z.write_all(&png1).unwrap();
            z.start_file("OEBPS/bg2.png", opt).unwrap();
            z.write_all(&png2).unwrap();
            z.start_file("OEBPS/nav.xhtml", opt).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="ch1.xhtml">Ch 1</a></li></ol></nav><nav epub:type="page-list"><ol><li><a href="ch1.xhtml#p1">1</a></li><li><a href="ch1.xhtml#p2">2</a></li></ol></nav></body></html>"#).unwrap();
            z.start_file("OEBPS/ch1.xhtml", opt).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><head><link rel="stylesheet" href="style.css"/></head><body>
                <p id="p1">Opening paragraph before any trigger.</p>
                <div data-kindle-bg="bg1.png"><p id="p2">First illustrated trigger paragraph.</p></div>
                <ul>
                  <li>
                    <p>Item intro</p>
                    <table><caption>Nested Table Cap</caption><thead><tr><th>Col</th></tr></thead><tbody><tr><td>Val</td></tr></tbody></table>
                    <math><msup><mi>a</mi><mn>2</mn></msup></math>
                  </li>
                </ul>
                <math><msup><mi>x</mi><mn>2</mn></msup><mo>+</mo><mn>1</mn></math>
                <div data-kindle-bg="bg2.png"><p id="p3">Second illustrated trigger paragraph.</p></div>
            </body></html>"#).unwrap();
            z.start_file("OEBPS/content.opf", opt).unwrap();
            z.write_all(br##"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
  <metadata>
    <dc:title id="t1">Wave Two Test</dc:title>
    <meta refines="#t1" property="file-as">Wave Two, Test</meta>
    <dc:creator id="c1">Ada Lovelace</dc:creator>
    <meta refines="#c1" property="file-as">Lovelace, Ada</meta>
    <dc:contributor id="ill1">Grace Hopper</dc:contributor>
    <meta refines="#ill1" property="role" scheme="marc:relators">ill</meta>
    <dc:publisher>Test Press</dc:publisher>
    <dc:description>Summary text</dc:description>
    <dc:date>2026-05-01</dc:date>
    <dc:subject>Fiction</dc:subject>
    <dc:language>en</dc:language>
    <meta property="belongs-to-collection" id="col1">Test Series</meta>
    <meta refines="#col1" property="group-position">2</meta>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="css" href="style.css" media-type="text/css"/>
    <item id="f1" href="fonts/test.ttf" media-type="font/ttf"/>
    <item id="b1" href="bg1.png" media-type="image/png"/>
    <item id="b2" href="bg2.png" media-type="image/png"/>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine><itemref idref="ch1"/></spine>
</package>"##).unwrap();
            z.finish().unwrap();
        }

        let out_path = dir.join("wave2.kfx");
        let id = Uuid::new_v4().to_string();
        compile_epub_to_kfx_with_overrides(
            &epub_path,
            &out_path,
            "Wave Two Test",
            "Ada Lovelace",
            &id,
            None,
            &EpubCompileOverrides::default(),
            |_, _| {},
        )
        .unwrap();

        let bytes = std::fs::read(&out_path).unwrap();
        let container = KfxContainer::deserialize(&bytes).unwrap();

        // C1: $262 embedded font schema & resource/font0.ttf location
        let font_ent = container
            .entities
            .iter()
            .find(|e| e.ftype == 262)
            .expect("expected $262 font entity");
        assert!(font_ent.fid.is_none());
        let EntityPayload::Ion(font_ion) = &font_ent.payload else {
            panic!("$262 payload must be Ion");
        };
        assert_eq!(
            font_ion.field(11).and_then(IonValue::as_str),
            Some("TestSerif")
        );
        assert_eq!(font_ion.field(12).and_then(IonValue::as_symbol), Some(382));
        assert_eq!(font_ion.field(13).and_then(IonValue::as_symbol), Some(362));
        assert_eq!(
            font_ion.field(165).and_then(IonValue::as_str),
            Some("resource/font0.ttf")
        );
        assert!(font_ion.field(160).is_none());
        assert!(font_ion.field(161).is_none());
        let raw_font_ent = container
            .entities
            .iter()
            .find(|e| e.ftype == SID_RAW_FONT)
            .expect("expected $418 raw font entity");
        assert_eq!(
            raw_font_ent.fid,
            container.symtab.lookup("resource/font0.ttf")
        );

        // C8: Nested <table> inside <li> emits $278 inside $277 + yj_table/yj_table_viewer in $585
        let story_ent = container
            .entities
            .iter()
            .find(|e| e.ftype == 259)
            .expect("expected $259 storyline");
        let EntityPayload::Ion(story_ion) = &story_ent.payload else {
            panic!("$259 must be Ion");
        };
        let list_node = story_ion
            .field(146)
            .and_then(IonValue::as_list)
            .unwrap()
            .iter()
            .find(|n| n.field(159).and_then(IonValue::as_symbol) == Some(276))
            .expect("expected $276 list node");
        assert!(
            has_ion_type(list_node, 278),
            "expected nested $278 table inside $276 list"
        );
        assert_eq!(
            find_feature_major(&container, "com.amazon.yjconversion", "yj_table"),
            Some(7)
        );
        assert_eq!(
            find_feature_major(&container, "com.amazon.yjconversion", "yj_table_viewer"),
            Some(1)
        );

        // C9: Illustrated Layout conditional templates FIRST, base template LAST + yj.conditional_structure + CanonicalFormat 2.0
        assert_eq!(
            find_feature_major(
                &container,
                "com.amazon.yjconversion",
                "yj.illustrated_layout"
            ),
            Some(1)
        );
        assert_eq!(
            find_feature_major(
                &container,
                "com.amazon.yjconversion",
                "yj.conditional_structure"
            ),
            Some(1)
        );
        assert_eq!(
            find_feature_major(&container, "SDK.Marker", "CanonicalFormat"),
            Some(2)
        );

        let sec_ent = container
            .entities
            .iter()
            .find(|e| e.ftype == 260)
            .expect("expected $260 section");
        let EntityPayload::Ion(sec_ion) = &sec_ent.payload else {
            panic!("$260 must be Ion");
        };
        let tpls = sec_ion.field(141).and_then(IonValue::as_list).unwrap();
        assert_eq!(
            tpls.len(),
            3,
            "1 pre-trigger plain template + 1 range illustrated template + 1 unconditional illustrated fallback"
        );
        // Template 0: plain `$269` storyline while `position < anc_0` (`$298`)
        assert_eq!(tpls[0].field(159).and_then(IonValue::as_symbol), Some(269));
        let pre_tpl_eid = tpls[0].field(155).and_then(IonValue::as_i64).unwrap();
        // Templates 1 & 2: Amazon full-bleed `$270 ($56: 100%, $57: 100%, $156: $324, $645) -> $146: [$269 with $157: s_il_body]`
        let il_body_sid = container
            .symtab
            .lookup("s_il_body")
            .expect("expected s_il_body style");
        let il_body_ion = container
            .entities
            .iter()
            .find(|e| e.ftype == 157 && e.fid == Some(il_body_sid))
            .and_then(|e| match &e.payload {
                EntityPayload::Ion(ion) => Some(ion),
                _ => None,
            })
            .expect("expected $157 entity for s_il_body");
        assert_eq!(il_body_ion.field(639), Some(&IonValue::dec_int(100)));
        assert!(il_body_ion.field(52).is_some());
        for tpl in &tpls[1..] {
            assert_eq!(tpl.field(159).and_then(IonValue::as_symbol), Some(270));
            assert_eq!(tpl.field(156).and_then(IonValue::as_symbol), Some(324));
            assert!(tpl.field(56).is_some());
            assert!(tpl.field(57).is_some());
            assert!(tpl.field(645).is_some());
            let inner = &tpl.field(146).and_then(IonValue::as_list).unwrap()[0];
            assert_eq!(inner.field(159).and_then(IonValue::as_symbol), Some(269));
            assert_eq!(
                inner.field(157).and_then(IonValue::as_symbol),
                Some(il_body_sid)
            );
            assert!(inner.field(639).is_none());
        }
        assert!(
            tpls[2].field(171).is_none(),
            "last template must be unconditional fallback"
        );

        let anchor_to_eid: FxHashMap<u32, i64> = container
            .entities
            .iter()
            .filter(|e| e.ftype == 266)
            .filter_map(|e| {
                let EntityPayload::Ion(ion) = &e.payload else {
                    return None;
                };
                let sid = ion.field(180)?.as_symbol()?;
                let eid = ion.field(183)?.field(155)?.as_i64()?;
                Some((sid, eid))
            })
            .collect();

        // Extract ($298 $183 ($266 anc_sid)) range anchors from conditional templates 0 and 1
        let mut range_anchor_eids = Vec::new();
        for tpl in &tpls[..2] {
            let IonValue::SExp(cond) = tpl.field(171).unwrap() else {
                panic!("expected SExp $171 condition");
            };
            assert_eq!(cond[0].as_symbol(), Some(298)); // LESS_THAN
            let IonValue::SExp(anc_expr) = &cond[2] else {
                panic!("expected nested ($266 anchor_sid) SExp");
            };
            let anc_sid = anc_expr[1].as_symbol().unwrap();
            range_anchor_eids.push(anchor_to_eid[&anc_sid]);
        }

        let pos_map_ent = container.entities.iter().find(|e| e.ftype == 264).unwrap();
        let EntityPayload::Ion(IonValue::List(pm_entries)) = &pos_map_ent.payload else {
            panic!("$264 must be list");
        };
        let sec_eids: Vec<i64> = pm_entries[0]
            .field(181)
            .and_then(IonValue::as_list)
            .unwrap()
            .iter()
            .map(|v| v.as_i64().unwrap())
            .collect();
        assert_eq!(sec_eids[0], pre_tpl_eid);

        let pid_ent = container.entities.iter().find(|e| e.ftype == 265).unwrap();
        let EntityPayload::Ion(IonValue::List(pid_entries)) = &pid_ent.payload else {
            panic!("$265 must be list");
        };
        let pid_pairs: Vec<(i64, i64)> = pid_entries
            .iter()
            .map(|e| {
                (
                    e.field(184).and_then(IonValue::as_i64).unwrap(),
                    e.field(185).and_then(IonValue::as_i64).unwrap(),
                )
            })
            .collect();

        // Templates 1 and 2 each splice [outer_eid, inner_eid] immediately before range_anchor_eids[0] and [1]
        for (tpl, anc_eid) in tpls[1..].iter().zip(range_anchor_eids) {
            let outer_eid = tpl.field(155).and_then(IonValue::as_i64).unwrap();
            let inner_eid = tpl.field(146).and_then(IonValue::as_list).unwrap()[0]
                .field(155)
                .and_then(IonValue::as_i64)
                .unwrap();
            let outer_idx = sec_eids.iter().position(|&e| e == outer_eid).unwrap();
            assert!(
                outer_idx > 1,
                "mid-section illustrated template {outer_eid} must not be clustered at section start"
            );
            assert_eq!(sec_eids[outer_idx + 1], inner_eid);
            assert_eq!(
                sec_eids[outer_idx + 2],
                anc_eid,
                "illustrated template [{outer_eid}, {inner_eid}] must splice immediately before anchor {anc_eid}"
            );
            let pid_idx = pid_pairs.iter().position(|&(_, e)| e == outer_eid).unwrap();
            assert_eq!(pid_pairs[pid_idx + 1].1, inner_eid);
            assert_eq!(pid_pairs[pid_idx + 2].1, anc_eid);
            assert_eq!(pid_pairs[pid_idx + 1].0 - pid_pairs[pid_idx].0, 1);
            assert_eq!(pid_pairs[pid_idx + 2].0 - pid_pairs[pid_idx + 1].0, 1);
        }

        // C2: Verify both MathML blocks (inside <li> and top-level) advance +1 per [eid, seg_eid, kvg_eid]
        fn collect_math_triples(node: &IonValue, out: &mut Vec<(i64, i64, i64)>) {
            if node.field(615).and_then(IonValue::as_symbol) == Some(688) {
                let m_eid = node.field(155).and_then(IonValue::as_i64).unwrap();
                let seg = &node.field(146).and_then(IonValue::as_list).unwrap()[0];
                let seg_eid = seg.field(155).and_then(IonValue::as_i64).unwrap();
                let kvg = &seg.field(146).and_then(IonValue::as_list).unwrap()[0];
                let kvg_eid = kvg.field(155).and_then(IonValue::as_i64).unwrap();
                out.push((m_eid, seg_eid, kvg_eid));
                return;
            }
            if let Some(children) = node.field(146).and_then(IonValue::as_list) {
                for c in children {
                    collect_math_triples(c, out);
                }
            }
        }
        let mut math_triples = Vec::new();
        collect_math_triples(story_ion, &mut math_triples);
        assert_eq!(
            math_triples.len(),
            2,
            "expected 2 math blocks (nested + top-level)"
        );
        for (m_eid, seg_eid, kvg_eid) in math_triples {
            let idx = pid_pairs.iter().position(|&(_, e)| e == m_eid).unwrap();
            assert_eq!(pid_pairs[idx + 1].1, seg_eid);
            assert_eq!(pid_pairs[idx + 2].1, kvg_eid);
            assert_eq!(pid_pairs[idx + 1].0 - pid_pairs[idx].0, 1);
            assert_eq!(pid_pairs[idx + 2].0 - pid_pairs[idx + 1].0, 1);
            assert_eq!(pid_pairs[idx + 3].0 - pid_pairs[idx + 2].0, 1);
        }

        // M6 & M7: $490 book_metadata category & key compliance
        let meta_ent = container.entities.iter().find(|e| e.ftype == 490).unwrap();
        let EntityPayload::Ion(meta_ion) = &meta_ent.payload else {
            panic!("$490 must be Ion");
        };
        let cats = meta_ion.field(491).and_then(IonValue::as_list).unwrap();
        assert!(
            !cats
                .iter()
                .any(|c| c.field(495).and_then(IonValue::as_str) == Some("book_navigation")),
            "M6: synthetic book_navigation category must not be emitted in $490"
        );
        let title_cat = cats
            .iter()
            .find(|c| c.field(495).and_then(IonValue::as_str) == Some("kindle_title_metadata"))
            .unwrap();
        let title_keys: Vec<&str> = title_cat
            .field(258)
            .and_then(IonValue::as_list)
            .unwrap()
            .iter()
            .filter_map(|e| e.field(492).and_then(IonValue::as_str))
            .collect();
        for forbidden in [
            "title_sort",
            "author_sort",
            "series_name",
            "series_position",
            "subject",
        ] {
            assert!(
                !title_keys.contains(&forbidden),
                "M7: non-standard key '{forbidden}' must not appear in kindle_title_metadata"
            );
        }
        for kept in [
            "title_pronunciation",
            "author_pronunciation",
            "illustrator",
            "publisher",
            "description",
            "issue_date",
        ] {
            assert!(
                title_keys.contains(&kept),
                "expected standard key '{kept}' in kindle_title_metadata"
            );
        }

        // Page list still exists in $389 book_navigation
        let nav_ent = container.entities.iter().find(|e| e.ftype == 389).unwrap();
        let EntityPayload::Ion(IonValue::List(nav_roots)) = &nav_ent.payload else {
            panic!("$389 must be list");
        };
        let nav_containers = nav_roots[0].field(392).and_then(IonValue::as_list).unwrap();
        assert!(
            nav_containers.iter().any(|c| {
                let inner = match c {
                    IonValue::Annotated(_, b) => b.as_ref(),
                    other => other,
                };
                inner.field(235).and_then(IonValue::as_symbol) == Some(237)
            }),
            "expected $237 page_list container in $389"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn wave2_content_features_hdv_jpeg_rst_large_section_and_jp_vertical() {
        let spool_dir = std::env::temp_dir().join(format!("kindle-epub-spool-{}", Uuid::new_v4()));
        let mut spool = MediaSpool::new(spool_dir.join("s1.bin"));
        let mut builder = EpubBuilder::new(&mut spool);
        // HDV image (>1920px) + JPEG with DRI + RST0 inside scan
        let jpeg_with_rst = vec![
            0xFF, 0xD8, // SOI
            0xFF, 0xDD, 0x00, 0x04, 0x00, 0x01, // DRI
            0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, // SOS
            0x12, 0x34, 0xFF, 0xD0, 0x56, // scan data with RST0
            0xFF, 0xD9, // EOI
        ];
        builder.images.push(ImageAsset {
            res_name: "e0".into(),
            raw_name: "resource/rsrc0".into(),
            format_sid: 285,
            width: 2400,
            height: 1600,
            has_rst_marker: jpeg_scan_has_restart_marker(&jpeg_with_rst),
            blob: MediaBlob::Memory(jpeg_with_rst),
        });
        builder.has_vertical_writing = true;
        // 90,000-character section => 90,001 PIDs (1 template + 90,000 chars)
        // Expected reflow-section-size = min(((90001 - 65536) / 16384) + 2, 256) = 3
        builder.sections.push(ChapterSection {
            sec_name: "c0".into(),
            story_name: "l0".into(),
            template_eid: 1000,
            cover_dims: None,
            items: vec![StoryItem::Text(TextBlock {
                eid: 1001,
                text: "あ".repeat(90_000),
                style: StyleKey::default(),
                heading_level: None,
                spans: Vec::new(),
                footnote_role: None,
                is_sidebar: false,
                is_caption: false,
            })],
            used_resources: BTreeSet::from(["e0".to_string()]),
            illustrated_triggers: Vec::new(),
            body_writing_mode_sid: None,
        });
        builder.next_eid = 1002;

        let (container, _, _) = build_reflowable_container(
            builder,
            &[],
            &[],
            &[],
            &[],
            &[],
            Vec::new(),
            &[],
            &RichEpubMetadata::default(),
            None,
            None,
            None,
            None,
            "Large JP Book",
            "Author",
            "ja-JP",
            true,
            &Uuid::new_v4().to_string(),
            None,
            false,
        );

        assert_eq!(
            find_feature_major(&container, "com.amazon.yjconversion", "yj_hdv"),
            Some(1)
        );
        assert_eq!(
            find_feature_major(
                &container,
                "com.amazon.yjconversion",
                "yj_jpg_rst_marker_present"
            ),
            Some(1)
        );
        assert_eq!(
            find_feature_major(&container, "com.amazon.yjconversion", "reflow-section-size"),
            Some(3)
        );
        assert_eq!(
            find_feature_major(&container, "SDK.Marker", "CanonicalFormat"),
            Some(1)
        );

        // JP vertical $538 keeps $560: $559 (vertical_rl) and $192: $376 (ltr)
        let doc_data = container.entities.iter().find(|e| e.ftype == 538).unwrap();
        let EntityPayload::Ion(dd_ion) = &doc_data.payload else {
            panic!("$538 must be Ion");
        };
        assert_eq!(dd_ion.field(560).and_then(IonValue::as_symbol), Some(559));
        assert_eq!(dd_ion.field(192).and_then(IonValue::as_symbol), Some(376));

        // Negative test: small image + EXIF-only 0xFF 0xD0 + small section emits none of the 3 features
        let mut spool2 = MediaSpool::new(spool_dir.join("s2.bin"));
        let mut builder2 = EpubBuilder::new(&mut spool2);
        let jpeg_exif_only = vec![
            0xFF, 0xD8, // SOI
            0xFF, 0xE1, 0x00, 0x06, 0xFF, 0xD0, 0x00, 0x00, // APP1 with fake 0xFF 0xD0
            0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, // SOS
            0x12, 0x34, 0x56, // clean scan data
            0xFF, 0xD9, // EOI
        ];
        builder2.images.push(ImageAsset {
            res_name: "e0".into(),
            raw_name: "resource/rsrc0".into(),
            format_sid: 285,
            width: 1920,
            height: 1080,
            has_rst_marker: jpeg_scan_has_restart_marker(&jpeg_exif_only),
            blob: MediaBlob::Memory(jpeg_exif_only),
        });
        builder2.sections.push(ChapterSection {
            sec_name: "c0".into(),
            story_name: "l0".into(),
            template_eid: 1000,
            cover_dims: None,
            items: vec![StoryItem::Text(TextBlock {
                eid: 1001,
                text: "Short chapter".into(),
                style: StyleKey::default(),
                heading_level: None,
                spans: Vec::new(),
                footnote_role: None,
                is_sidebar: false,
                is_caption: false,
            })],
            used_resources: BTreeSet::from(["e0".to_string()]),
            illustrated_triggers: Vec::new(),
            body_writing_mode_sid: None,
        });
        builder2.next_eid = 1002;

        let (container2, _, _) = build_reflowable_container(
            builder2,
            &[],
            &[],
            &[],
            &[],
            &[],
            Vec::new(),
            &[],
            &RichEpubMetadata::default(),
            None,
            None,
            None,
            None,
            "Small Book",
            "Author",
            "en",
            false,
            &Uuid::new_v4().to_string(),
            None,
            false,
        );
        assert!(find_feature_major(&container2, "com.amazon.yjconversion", "yj_hdv").is_none());
        assert!(
            find_feature_major(
                &container2,
                "com.amazon.yjconversion",
                "yj_jpg_rst_marker_present"
            )
            .is_none()
        );
        assert!(
            find_feature_major(
                &container2,
                "com.amazon.yjconversion",
                "reflow-section-size"
            )
            .is_none()
        );
        let _ = std::fs::remove_dir_all(spool_dir);
    }

    #[test]
    fn wave_hw2_styled_containers_gradients_shadows_and_illustrated_layout() {
        let dir = std::env::temp_dir().join(format!("kindle-epub-hw2-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let epub_path = dir.join("hw2.epub");

        let mut jpg_bg = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            64,
            64,
            image::Rgb([20, 40, 90]),
        ))
        .write_to(&mut Cursor::new(&mut jpg_bg), image::ImageFormat::Jpeg)
        .unwrap();

        {
            let f = File::create(&epub_path).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default();
            z.start_file("META-INF/container.xml", opt).unwrap();
            z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
            z.start_file("OEBPS/images/bg1.jpg", opt).unwrap();
            z.write_all(&jpg_bg).unwrap();
            z.start_file("OEBPS/style.css", opt).unwrap();
            z.write_all(
                br#"
                body { color: #111827; }
                .grad-linear {
                    background: linear-gradient(135deg, #1e3a8a 0%, #7c3aed 50%, #ec4899 100%);
                    color: #ffffff;
                    border-radius: 8pt;
                    padding: 10pt 14pt;
                    margin: 12pt 0;
                    box-shadow: 3pt 3pt 6pt rgba(15, 23, 42, 0.35);
                    text-shadow: 1pt 1pt 2pt rgba(0, 0, 0, 0.45);
                    break-inside: avoid;
                }
                .grad-dir {
                    background: linear-gradient(to bottom right, #ecfeff 0%, #bfdbfe 100%);
                    border-left: 4px solid #2563eb;
                    border-radius: 6pt;
                    padding: 10pt 12pt;
                }
                .grad-conic {
                    background: conic-gradient(45deg, #f59e0b 0%, #10b981 50%, #3b82f6 100%);
                    color: #ffffff;
                    border-radius: 8pt;
                    padding: 10pt 14pt;
                }
                .grad-radial {
                    background: radial-gradient(circle, #fde047 0%, #ea580c 100%);
                    background-color: #fed7aa;
                    border: 1.5pt solid #c2410c;
                    border-radius: 8pt;
                    padding: 10pt 14pt;
                }
                .callout-box {
                    background-color: rgba(37, 99, 235, 0.12);
                    border-left: 4px solid #2563eb;
                    border-radius: 6pt;
                    padding: 10pt 12pt;
                    box-shadow: 2pt 2pt 5pt rgba(0, 0, 0, 0.25);
                }
                .sidebar {
                    background-color: #f1f5f9;
                    border: 1pt solid #64748b;
                    border-radius: 5pt;
                    padding: 8pt 10pt;
                }
                .rtl-box {
                    direction: rtl;
                    unicode-bidi: isolate;
                    background-color: #fefce8;
                    border-right: 4px solid #ca8a04;
                    padding: 8pt 12pt;
                }
                .bg-url {
                    background-image: url("images/bg1.jpg");
                    padding: 8pt;
                }
            "#,
            )
            .unwrap();
            z.start_file("OEBPS/ch1.xhtml", opt).unwrap();
            z.write_all(
                br#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
                <head><link rel="stylesheet" href="style.css"/></head>
                <body>
                  <section id="c1" data-kindle-bg="images/bg1.jpg">
                    <h1>Chapter 1</h1>
                    <div class="grad-linear"><p>Linear card text</p></div>
                    <div class="grad-dir"><p>Dir card text</p></div>
                    <div class="grad-conic"><p>Conic card text</p></div>
                    <div class="grad-radial"><p>Radial card text</p></div>
                    <div class="callout-box"><p>Callout text</p></div>
                    <aside class="sidebar" epub:type="sidebar"><p>Sidebar text</p></aside>
                    <div dir="rtl" class="rtl-box"><p>RTL text</p></div>
                    <ul><li><div class="bg-url"><p>Box inside list item</p></div></li></ul>
                  </section>
                </body></html>"#,
            )
            .unwrap();
            z.start_file("OEBPS/content.opf", opt).unwrap();
            z.write_all(
                br#"<?xml version="1.0"?>
                <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
                  <metadata><dc:title>HW2 Test</dc:title><dc:language>en</dc:language></metadata>
                  <manifest>
                    <item id="css" href="style.css" media-type="text/css"/>
                    <item id="bg1" href="images/bg1.jpg" media-type="image/jpeg"/>
                    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
                  </manifest>
                  <spine><itemref idref="ch1"/></spine>
                </package>"#,
            )
            .unwrap();
            z.finish().unwrap();
        }

        let out_path = dir.join("hw2.kfx");
        let id = Uuid::new_v4().to_string();
        compile_epub_to_kfx_with_overrides(
            &epub_path,
            &out_path,
            "HW2 Test",
            "Author",
            &id,
            None,
            &EpubCompileOverrides::default(),
            |_, _| {},
        )
        .unwrap();

        let container = KfxContainer::deserialize(&std::fs::read(&out_path).unwrap()).unwrap();

        // $585 features: reflow-style v14 + yj.illustrated_layout v1 (whole-section unconditional
        // full-bleed page template does not need yj.conditional_structure).
        assert_eq!(
            find_feature_major(&container, "com.amazon.yjconversion", "reflow-style"),
            Some(14)
        );
        assert_eq!(
            find_feature_major(
                &container,
                "com.amazon.yjconversion",
                "yj.illustrated_layout"
            ),
            Some(1)
        );
        assert_eq!(
            find_feature_major(
                &container,
                "com.amazon.yjconversion",
                "yj.conditional_structure"
            ),
            None
        );

        let styles: FxHashMap<u32, &IonValue> = container
            .entities
            .iter()
            .filter(|e| e.ftype == 157)
            .filter_map(|e| match (&e.fid, &e.payload) {
                (Some(fid), EntityPayload::Ion(ion)) => Some((*fid, ion)),
                _ => None,
            })
            .collect();

        // Linear & radial gradients emit native KFX `$263 gradient` entities (`g_0..g_2`)
        // referenced via `$71 fill_gradient` on a single `$270` container alongside native
        // `$459..$462 border_radius_*`, borders, and `$496 box_shadow`. Only `conic-gradient`
        // falls back to opaque baseline JPEG `$479 background_image` (`e_grad_0`), and never
        // mixes `$70` or borders/radius/shadow on a `$479` style. `<section data-kindle-bg>`
        // lives on the `$141` full-bleed page template (`s_il_0` with `$639..$642: -100` +
        // `s_il_body` with `$639..$642: 100`), and plain `.bg-url` uses `100% auto` (no `$483`).
        assert!(container.symtab.lookup("s_il_body").is_some());
        for i in 0..3 {
            let gsid = container
                .symtab
                .lookup(&format!("g_{i}"))
                .unwrap_or_else(|| panic!("missing native $263 gradient g_{i}"));
            let grad_ent = container
                .entities
                .iter()
                .find(|e| e.ftype == 263 && e.fid == Some(gsid))
                .expect("missing $263 gradient entity");
            let EntityPayload::Ion(ion) = &grad_ent.payload else {
                panic!("$263 must be Ion");
            };
            assert_eq!(ion.field(177).and_then(IonValue::as_symbol), Some(gsid));
            let gtype = ion.field(109).and_then(IonValue::as_symbol).unwrap();
            assert!(
                matches!(gtype, 322 | 323 | 327),
                "native $263 gradient_type must be $322/$323/$327, got {gtype}"
            );
            let stops = ion.field(110).and_then(IonValue::as_list).unwrap();
            assert!(stops.len() >= 2);
        }
        let conic_gsid = container
            .symtab
            .lookup("e_grad_0")
            .expect("missing e_grad_0 conic fallback");
        assert!(
            container.symtab.lookup("e_grad_1").is_none(),
            "only conic-gradient should rasterize to $479 e_grad_*"
        );
        let conic_res = container
            .entities
            .iter()
            .find(|e| e.ftype == 164 && e.fid == Some(conic_gsid))
            .expect("missing $164 for conic gradient");
        let EntityPayload::Ion(conic_ion) = &conic_res.payload else {
            panic!("$164 must be Ion");
        };
        assert_eq!(
            conic_ion.field(161).and_then(IonValue::as_symbol),
            Some(285),
            "gradient $164 must be opaque baseline JPEG ($285), not PNG ($284)"
        );
        let native_grad_styles: Vec<&&IonValue> =
            styles.values().filter(|s| s.field(71).is_some()).collect();
        assert_eq!(
            native_grad_styles.len(),
            3,
            "expected 3 styles with native $71 fill_gradient (linear 135deg, dir, radial)"
        );
        for st in &native_grad_styles {
            assert!(
                st.field(70).is_none() && st.field(479).is_none(),
                "native $71 style must not mix $70 or $479"
            );
            assert!(
                st.field(459).is_some(),
                "native $71 style must preserve $459..$462 border-radius"
            );
        }
        assert!(
            native_grad_styles.iter().any(|s| s.field(496).is_some()),
            "linear-gradient card must keep $496 box_shadow on the same $157 style as $71"
        );
        for st in styles.values() {
            if st.field(479).is_some() {
                assert!(
                    st.field(70).is_none(),
                    "must NOT emit $70 alongside $479 on the same $157 style"
                );
                for forbidden in [83u32, 84, 85, 86, 87, 459, 460, 461, 462, 496] {
                    assert!(
                        st.field(forbidden).is_none(),
                        "frame property ${forbidden} must be split onto an outer $270 wrapper, not combined with $479"
                    );
                }
            }
        }
        let stretched_grad_styles: Vec<&&IonValue> = styles
            .values()
            .filter(|s| {
                s.field(479).is_some()
                    && s.field(480).is_none()
                    && s.field(481).is_none()
                    && s.field(482).is_some()
                    && s.field(483).is_some()
                    && s.field(484).and_then(IonValue::as_symbol) == Some(487)
            })
            .collect();
        assert_eq!(
            stretched_grad_styles.len(),
            1,
            "expected 1 stretched raster gradient style (conic fallback) with $479/$482/$483/$484, got {}",
            stretched_grad_styles.len()
        );
        let cover_bg_styles: Vec<&&IonValue> = styles
            .values()
            .filter(|s| {
                s.field(479).is_some()
                    && s.field(480).is_some()
                    && s.field(481).is_some()
                    && s.field(482).is_some()
                    && s.field(483).is_some()
                    && s.field(484).and_then(IonValue::as_symbol) == Some(487)
                    && s.field(639) == Some(&IonValue::dec_int(-100))
            })
            .collect();
        assert_eq!(
            cover_bg_styles.len(),
            1,
            "expected 1 full-bleed illustrated page-template style (`s_il_0`), got {}",
            cover_bg_styles.len()
        );
        let aspect_bg_styles: Vec<&&IonValue> = styles
            .values()
            .filter(|s| {
                s.field(479).is_some()
                    && s.field(482).is_some()
                    && s.field(483).is_none()
                    && s.field(484).and_then(IonValue::as_symbol) == Some(487)
            })
            .collect();
        assert_eq!(
            aspect_bg_styles.len(),
            1,
            "expected 1 aspect-preserving background-image style (.bg-url), got {}",
            aspect_bg_styles.len()
        );

        // Verify conic fallback JPEG $164 resource (`e_grad_0`) is in $419 dependencies
        // and native `$263 gradient` entities (`g_0..g_2`) are in `$419` `contains`.
        let ent_map = container
            .entities
            .iter()
            .find(|e| e.ftype == SID_ENTITY_MAP)
            .unwrap();
        let EntityPayload::Ion(em_ion) = &ent_map.payload else {
            panic!("$419 must be Ion");
        };
        let deps = em_ion.field(253).and_then(IonValue::as_list).unwrap();
        let sec_sid = container.symtab.lookup("c0").unwrap();
        let sec_dep = deps
            .iter()
            .find(|d| d.field(155).and_then(IonValue::as_symbol) == Some(sec_sid))
            .expect("expected section $419 dependency entry");
        let sec_dep_list: Vec<u32> = sec_dep
            .field(254)
            .and_then(IonValue::as_list)
            .unwrap()
            .iter()
            .filter_map(IonValue::as_symbol)
            .collect();
        assert!(
            sec_dep_list.contains(&conic_gsid),
            "section $419 deps missing rasterized conic gradient sid {conic_gsid}"
        );
        let em_contains: Vec<u32> = em_ion.field(252).and_then(IonValue::as_list).unwrap()[0]
            .field(181)
            .and_then(IonValue::as_list)
            .unwrap()
            .iter()
            .filter_map(IonValue::as_symbol)
            .collect();
        for i in 0..3 {
            let gsid = container.symtab.lookup(&format!("g_{i}")).unwrap();
            assert!(
                em_contains.contains(&gsid),
                "$419 contains missing native gradient sid g_{i} ({gsid})"
            );
        }

        // Verify $496 and $497 are single Structs with parsed rgba() color
        let shadow_styles: Vec<&&IonValue> =
            styles.values().filter(|s| s.field(496).is_some()).collect();
        assert!(shadow_styles.len() >= 2);
        for st in shadow_styles {
            let sh = st.field(496).unwrap();
            assert!(sh.as_list().is_none(), "$496 must be Struct");
            assert!(sh.field(498).and_then(IonValue::as_i64).is_some());
        }

        // Verify $270 containers exist in storyline (including sidebar $615: $280 not double-tagged on child <p>)
        let story = container.entities.iter().find(|e| e.ftype == 259).unwrap();
        let EntityPayload::Ion(story_ion) = &story.payload else {
            panic!("$259 must be Ion");
        };
        fn count_containers_and_sidebars(
            node: &IonValue,
            containers: &mut usize,
            sidebar_boxes: &mut usize,
            sidebar_texts: &mut usize,
        ) {
            let ty = node.field(159).and_then(IonValue::as_symbol);
            let cls = node.field(615).and_then(IonValue::as_symbol);
            if ty == Some(270) {
                *containers += 1;
                assert_eq!(node.field(156).and_then(IonValue::as_symbol), Some(323));
                if cls == Some(280) {
                    *sidebar_boxes += 1;
                }
            } else if ty == Some(269) && cls == Some(280) {
                *sidebar_texts += 1;
            }
            if let Some(children) = node.field(146).and_then(IonValue::as_list) {
                for ch in children {
                    count_containers_and_sidebars(ch, containers, sidebar_boxes, sidebar_texts);
                }
            }
        }
        let mut containers = 0;
        let mut sidebar_boxes = 0;
        let mut sidebar_texts = 0;
        count_containers_and_sidebars(
            story_ion,
            &mut containers,
            &mut sidebar_boxes,
            &mut sidebar_texts,
        );
        assert!(
            containers >= 8,
            "expected >= 8 $270 containers (7 styled boxes + li box; native $71 gradients stay single $270), got {containers}"
        );
        assert_eq!(sidebar_boxes, 1, "sidebar $270 box must carry $615: $280");
        assert_eq!(
            sidebar_texts, 0,
            "child <p> inside sidebar $270 box must not be double-tagged with $615: $280"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hw2_pre_code_blocks_emit_container_and_per_line_nodes_without_715_716() {
        let dir = std::env::temp_dir().join(format!("kt_hw2_pre_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let epub_path = dir.join("code.epub");
        {
            let f = std::fs::File::create(&epub_path).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default();
            z.start_file("META-INF/container.xml", opt).unwrap();
            z.write_all(
                br#"<?xml version="1.0"?>
                <container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
                  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
                </container>"#,
            )
            .unwrap();
            z.start_file("OEBPS/style.css", opt).unwrap();
            z.write_all(
                br#"
                pre { white-space: pre; }
                .nowrap { white-space: nowrap; }
                "#,
            )
            .unwrap();
            z.start_file("OEBPS/ch1.xhtml", opt).unwrap();
            z.write_all(
                br#"<html xmlns="http://www.w3.org/1999/xhtml">
                <head><link rel="stylesheet" href="style.css"/></head>
                <body>
                  <h1>Code Chapter</h1>
                  <pre id="code1"><code>def quadratic_roots(a, b, c):
    disc = b * b - 4 * a * c

    return   (-b + disc) / (2 * a)
</code></pre>
                  <p class="nowrap">Keep together</p>
                </body></html>"#,
            )
            .unwrap();
            z.start_file("OEBPS/content.opf", opt).unwrap();
            z.write_all(
                br#"<?xml version="1.0"?>
                <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
                  <metadata><dc:title>Code Test</dc:title><dc:language>en</dc:language></metadata>
                  <manifest>
                    <item id="css" href="style.css" media-type="text/css"/>
                    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
                  </manifest>
                  <spine><itemref idref="ch1"/></spine>
                </package>"#,
            )
            .unwrap();
            z.finish().unwrap();
        }

        let out_path = dir.join("code.kfx");
        let id = Uuid::new_v4().to_string();
        compile_epub_to_kfx_with_overrides(
            &epub_path,
            &out_path,
            "Code Test",
            "Author",
            &id,
            None,
            &EpubCompileOverrides::default(),
            |_, _| {},
        )
        .unwrap();

        let container = KfxContainer::deserialize(&std::fs::read(&out_path).unwrap()).unwrap();

        // Ensure invalid symbols $715 and $716 NEVER appear anywhere in any $157 style or $259 storyline
        fn assert_no_715_716(v: &IonValue) {
            match v {
                IonValue::Symbol(s) => {
                    assert!(*s != 715 && *s != 716, "unexpected invalid KFX symbol ${s}")
                }
                IonValue::Struct(fields) => {
                    for (k, val) in fields {
                        assert!(*k != 715 && *k != 716, "unexpected invalid KFX field ${k}");
                        assert_no_715_716(val);
                    }
                }
                IonValue::List(items) | IonValue::SExp(items) => {
                    for it in items {
                        assert_no_715_716(it);
                    }
                }
                IonValue::Annotated(anns, inner) => {
                    for a in anns {
                        assert!(*a != 715 && *a != 716);
                    }
                    assert_no_715_716(inner);
                }
                _ => {}
            }
        }
        for e in &container.entities {
            if let EntityPayload::Ion(ion) = &e.payload {
                assert_no_715_716(ion);
            }
        }

        // Verify .nowrap paragraph emits $45: true (no_break)
        let styles: FxHashMap<u32, &IonValue> = container
            .entities
            .iter()
            .filter(|e| e.ftype == 157)
            .filter_map(|e| match (&e.fid, &e.payload) {
                (Some(fid), EntityPayload::Ion(ion)) => Some((*fid, ion)),
                _ => None,
            })
            .collect();
        assert!(
            styles
                .values()
                .any(|s| s.field(45) == Some(&IonValue::Bool(true))),
            "white-space: nowrap should emit $45: true"
        );

        // Build content string lookup ($145)
        let mut content_lists: FxHashMap<u32, Vec<String>> = FxHashMap::default();
        for e in &container.entities {
            if e.ftype == 145
                && let (Some(fid), EntityPayload::Ion(ion)) = (e.fid, &e.payload)
                && let Some(list) = ion.field(146).and_then(IonValue::as_list)
            {
                let strs = list
                    .iter()
                    .filter_map(|v| match v {
                        IonValue::String(s) => Some(s.clone()),
                        _ => None,
                    })
                    .collect();
                content_lists.insert(fid, strs);
            }
        }

        // Find the $270 code container in $259 storyline
        let story = container.entities.iter().find(|e| e.ftype == 259).unwrap();
        let EntityPayload::Ion(story_ion) = &story.payload else {
            panic!("$259 must be Ion");
        };
        let top_nodes = story_ion.field(146).and_then(IonValue::as_list).unwrap();
        let code_box = top_nodes
            .iter()
            .find(|n| n.field(159).and_then(IonValue::as_symbol) == Some(270))
            .expect("expected $270 container for <pre><code>");
        assert_eq!(code_box.field(156).and_then(IonValue::as_symbol), Some(323));

        // Verify box style: fill #F4F4F4, border #CCCCCC solid 0.5pt, padding 6pt/8pt, margin 0.6lh
        let box_style_sid = code_box.field(157).and_then(IonValue::as_symbol).unwrap();
        let box_style = styles[&box_style_sid];
        assert_eq!(
            box_style.field(70).and_then(IonValue::as_i64),
            Some(0xFFF4_F4F4)
        );
        assert_eq!(
            box_style.field(83).and_then(IonValue::as_i64),
            Some(0xFFCC_CCCC)
        );
        assert_eq!(box_style.field(88).and_then(IonValue::as_symbol), Some(328));
        assert!(box_style.field(93).is_some());
        assert!(box_style.field(52).is_some() && box_style.field(53).is_some());
        assert!(box_style.field(47).is_some() && box_style.field(49).is_some());

        // Verify 4 code lines (trailing '\n' trimmed, blank line becomes "\u{00A0}",
        // leading/consecutive spaces become '\u{00A0}')
        let code_lines = code_box.field(146).and_then(IonValue::as_list).unwrap();
        assert_eq!(
            code_lines.len(),
            4,
            "expected 4 $269 lines inside <pre> $270"
        );
        let mut line_texts = Vec::new();
        let mut line_eids = Vec::new();
        for line_node in code_lines {
            assert_eq!(
                line_node.field(159).and_then(IonValue::as_symbol),
                Some(269)
            );
            let eid = line_node.field(155).and_then(IonValue::as_i64).unwrap();
            line_eids.push(eid);
            let lsid = line_node.field(157).and_then(IonValue::as_symbol).unwrap();
            let lstyle = styles[&lsid];
            assert_eq!(
                lstyle.field(11),
                Some(&IonValue::String("monospace".into())),
                "code line must use monospace font"
            );
            assert!(
                lstyle.field(16).is_some(),
                "code line must set font_size 0.85rem"
            );
            assert_eq!(
                lstyle.field(34).and_then(IonValue::as_symbol),
                Some(59),
                "code line must be left-aligned ($34: $59), NEVER justified"
            );
            assert!(
                lstyle.field(42).is_some(),
                "code line must set line_height 1.2lh"
            );
            assert!(
                lstyle.field(47).is_none() && lstyle.field(49).is_none(),
                "code lines must have NO top/bottom margins ($47/$49)"
            );
            let cref = line_node.field(145).unwrap();
            let c_name = cref.field(SID_NAME).and_then(IonValue::as_symbol).unwrap();
            let c_idx = cref.field(403).and_then(IonValue::as_i64).unwrap() as usize;
            line_texts.push(content_lists[&c_name][c_idx].clone());
        }
        assert_eq!(
            line_texts,
            vec![
                "def quadratic_roots(a, b, c):",
                "\u{00A0}\u{00A0}\u{00A0}\u{00A0}disc = b * b - 4 * a * c",
                "\u{00A0}",
                "\u{00A0}\u{00A0}\u{00A0}\u{00A0}return\u{00A0}\u{00A0}\u{00A0}(-b + disc) / (2 * a)",
            ]
        );

        // Verify PID accounting in $265: $270 container occupies +1 PID, followed immediately by line_eids[0]
        let box_eid = code_box.field(155).and_then(IonValue::as_i64).unwrap();
        let pid_ent = container.entities.iter().find(|e| e.ftype == 265).unwrap();
        let EntityPayload::Ion(pid_ion) = &pid_ent.payload else {
            panic!("$265 must be Ion");
        };
        let pid_entries = pid_ion.as_list().unwrap();
        let box_pid_idx = pid_entries
            .iter()
            .position(|e| e.field(185).and_then(IonValue::as_i64) == Some(box_eid))
            .expect("code $270 box must have a $265 PID entry");
        let box_pid = pid_entries[box_pid_idx]
            .field(184)
            .and_then(IonValue::as_i64)
            .unwrap();
        let first_line_pid = pid_entries[box_pid_idx + 1]
            .field(184)
            .and_then(IonValue::as_i64)
            .unwrap();
        let first_line_eid = pid_entries[box_pid_idx + 1]
            .field(185)
            .and_then(IonValue::as_i64)
            .unwrap();
        assert_eq!(first_line_eid, line_eids[0]);
        assert_eq!(
            first_line_pid,
            box_pid + 1,
            "$270 must occupy exactly +1 PID"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hw2_landmarks_never_emit_invalid_408_end_of_book() {
        let dir = std::env::temp_dir().join(format!("kt_hw2_lm_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let epub_path = dir.join("lm.epub");
        {
            let f = std::fs::File::create(&epub_path).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default();
            z.start_file("META-INF/container.xml", opt).unwrap();
            z.write_all(
                br#"<?xml version="1.0"?>
                <container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
                  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
                </container>"#,
            )
            .unwrap();
            z.start_file("OEBPS/nav.xhtml", opt).unwrap();
            z.write_all(
                br#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
                <body>
                  <nav epub:type="toc"><ol>
                    <li><a href="ch1.xhtml">Chapter 1</a></li>
                    <li><a href="ch2.xhtml">Chapter 2</a></li>
                  </ol></nav>
                  <nav epub:type="landmarks"><ol>
                    <li><a epub:type="bodymatter" href="ch1.xhtml">Start Reading</a></li>
                    <li><a epub:type="erl" href="ch2.xhtml">End of Book</a></li>
                  </ol></nav>
                </body></html>"#,
            )
            .unwrap();
            z.start_file("OEBPS/ch1.xhtml", opt).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter 1</h1><p>First chapter text.</p></body></html>"#).unwrap();
            z.start_file("OEBPS/ch2.xhtml", opt).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><body><h1>Chapter 2</h1><p>Last chapter text.</p></body></html>"#).unwrap();
            z.start_file("OEBPS/content.opf", opt).unwrap();
            z.write_all(
                br#"<?xml version="1.0"?>
                <package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0">
                  <metadata><dc:title>Landmark Test</dc:title><dc:language>en</dc:language></metadata>
                  <manifest>
                    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
                    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
                    <item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
                  </manifest>
                  <spine><itemref idref="ch1"/><itemref idref="ch2"/></spine>
                </package>"#,
            )
            .unwrap();
            z.finish().unwrap();
        }

        let out_path = dir.join("lm.kfx");
        let id = Uuid::new_v4().to_string();
        compile_epub_to_kfx_with_overrides(
            &epub_path,
            &out_path,
            "Landmark Test",
            "Author",
            &id,
            None,
            &EpubCompileOverrides::default(),
            |_, _| {},
        )
        .unwrap();

        let container = KfxContainer::deserialize(&std::fs::read(&out_path).unwrap()).unwrap();
        let nav_ent = container.entities.iter().find(|e| e.ftype == 389).unwrap();
        let EntityPayload::Ion(nav_ion) = &nav_ent.payload else {
            panic!("$389 must be Ion");
        };

        // Ensure $408 NEVER appears in $389 book_navigation, while valid $396 (bodymatter) is present
        fn collect_landmark_syms(v: &IonValue, out: &mut Vec<u32>) {
            match v {
                IonValue::Struct(fields) => {
                    for (k, val) in fields {
                        if *k == 238
                            && let Some(sym) = val.as_symbol()
                        {
                            out.push(sym);
                        }
                        collect_landmark_syms(val, out);
                    }
                }
                IonValue::List(items) | IonValue::SExp(items) => {
                    for it in items {
                        collect_landmark_syms(it, out);
                    }
                }
                IonValue::Annotated(_, inner) => collect_landmark_syms(inner, out),
                _ => {}
            }
        }
        let mut lm_syms = Vec::new();
        collect_landmark_syms(nav_ion, &mut lm_syms);
        assert!(
            !lm_syms.contains(&408),
            "invalid landmark $408 must never be emitted, found {:?}",
            lm_syms
        );
        assert!(
            lm_syms.contains(&396),
            "valid bodymatter landmark $396 must still be emitted, found {:?}",
            lm_syms
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hw2_real_fixtures_book32_and_markdown21_compile_cleanly() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let tmp_dir = std::env::temp_dir().join(format!("kt_hw2_fix_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let book32_src = root.join(
            "adversarial-fixtures/05-kfx-complete-features/32-kfx-css-nav-illustrated-max.epub",
        );
        if book32_src.exists() {
            let out32 = tmp_dir.join("book32_hw2.kfx");
            let id = Uuid::new_v4().to_string();
            compile_epub_to_kfx_with_overrides(
                &book32_src,
                &out32,
                "KFX CSS Nav Illustrated Max",
                "Fixture Suite",
                &id,
                None,
                &EpubCompileOverrides::default(),
                |_, _| {},
            )
            .unwrap();
            let c = KfxContainer::deserialize(&std::fs::read(&out32).unwrap()).unwrap();
            assert_eq!(
                find_feature_major(&c, "com.amazon.yjconversion", "reflow-style"),
                Some(14)
            );
            assert_eq!(
                find_feature_major(&c, "com.amazon.yjconversion", "yj.illustrated_layout"),
                Some(1)
            );
            // Book 32 uses whole-section backdrops -> unconditional full-bleed `$141` templates
            // (with `$56: 100%`, `$57: 100%`, `s_il_0`, `s_il_body`), native `$263`/`$71` linear
            // and radial gradients, and opaque JPEG `$479` fallback for conic gradients.
            assert!(c.symtab.lookup("e_grad_0").is_some());
            assert!(c.symtab.lookup("s_il_0").is_some());
            assert!(c.symtab.lookup("s_il_body").is_some());
            assert!(
                c.entities.iter().any(|e| e.ftype == 263),
                "Book 32 must emit native $263 gradient entities for linear/radial CSS gradients"
            );
            let mut saw_fill_gradient = false;
            for e in &c.entities {
                if e.ftype == 157
                    && let EntityPayload::Ion(ion) = &e.payload
                {
                    if ion.field(71).is_some() {
                        saw_fill_gradient = true;
                    }
                    assert!(ion.field(716).is_none(), "Book 32 style must not emit $716");
                    if ion.field(479).is_some() {
                        assert!(
                            ion.field(70).is_none(),
                            "Book 32 $479 style must not mix $70"
                        );
                        for forbidden in [83u32, 84, 85, 86, 87, 459, 460, 461, 462, 496] {
                            assert!(
                                ion.field(forbidden).is_none(),
                                "Book 32 $479 style must not carry frame prop ${forbidden}"
                            );
                        }
                    }
                }
            }
            assert!(
                saw_fill_gradient,
                "Book 32 must emit native $71 fill_gradient on $157 styles"
            );
        }

        let md21_src =
            root.join("adversarial-fixtures/03-ebooks-all-formats/21-markdown-math-code.md");
        if md21_src.exists() {
            let out21 = tmp_dir.join("book21_hw2.kfx");
            let id = Uuid::new_v4().to_string();
            crate::engine::doc_formats::compile_doc_to_kfx_with_overrides(
                &md21_src,
                &out21,
                "Markdown Math+Code",
                "Fixture Suite",
                &id,
                None,
                &EpubCompileOverrides::default(),
                |_, _| {},
            )
            .unwrap();
            let c = KfxContainer::deserialize(&std::fs::read(&out21).unwrap()).unwrap();
            let mut found_code_container = false;
            for e in &c.entities {
                if e.ftype == 157
                    && let EntityPayload::Ion(ion) = &e.payload
                {
                    assert!(ion.field(716).is_none(), "Book 21 style must not emit $716");
                }
                if e.ftype == 259
                    && let EntityPayload::Ion(ion) = &e.payload
                    && let Some(nodes) = ion.field(146).and_then(IonValue::as_list)
                    && nodes
                        .iter()
                        .any(|n| n.field(159).and_then(IonValue::as_symbol) == Some(270))
                {
                    found_code_container = true;
                }
            }
            assert!(
                found_code_container,
                "Book 21 must emit $270 containers for fenced <pre><code> blocks"
            );
        }

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn hw7_syntax_highlighting_latex_fixes_and_inline_table_mathml() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let tmp_dir = std::env::temp_dir().join(format!("kt_hw7_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();

        fn collect_content_and_styles(
            c: &KfxContainer,
        ) -> (FxHashMap<u32, Vec<String>>, FxHashMap<u32, &IonValue>) {
            let mut content_lists: FxHashMap<u32, Vec<String>> = FxHashMap::default();
            let mut styles: FxHashMap<u32, &IonValue> = FxHashMap::default();
            for e in &c.entities {
                if e.ftype == 145
                    && let (Some(fid), EntityPayload::Ion(ion)) = (e.fid, &e.payload)
                    && let Some(list) = ion.field(146).and_then(IonValue::as_list)
                {
                    let strs = list
                        .iter()
                        .filter_map(|v| match v {
                            IonValue::String(s) => Some(s.clone()),
                            _ => None,
                        })
                        .collect();
                    content_lists.insert(fid, strs);
                } else if e.ftype == 157
                    && let (Some(fid), EntityPayload::Ion(ion)) = (e.fid, &e.payload)
                {
                    styles.insert(fid, ion);
                }
            }
            (content_lists, styles)
        }

        fn resolve_text(
            node: &IonValue,
            content_lists: &FxHashMap<u32, Vec<String>>,
        ) -> Option<String> {
            let cref = node.field(145)?;
            let c_name = cref.field(SID_NAME).and_then(IonValue::as_symbol)?;
            let c_idx = cref.field(403).and_then(IonValue::as_i64)? as usize;
            content_lists.get(&c_name)?.get(c_idx).cloned()
        }

        // 1. Validate Book 21 (Markdown Math + Rust/Python syntax highlighting)
        let md21_src =
            root.join("adversarial-fixtures/03-ebooks-all-formats/21-markdown-math-code.md");
        if md21_src.exists() {
            let out21 = tmp_dir.join("book21_hw7.kfx");
            let id = Uuid::new_v4().to_string();
            crate::engine::doc_formats::compile_doc_to_kfx_with_overrides(
                &md21_src,
                &out21,
                "Markdown Math+Code",
                "Fixture Suite",
                &id,
                None,
                &EpubCompileOverrides::default(),
                |_, _| {},
            )
            .unwrap();
            let c = KfxContainer::deserialize(&std::fs::read(&out21).unwrap()).unwrap();
            let (content_lists, styles) = collect_content_and_styles(&c);
            let all_text: String = content_lists
                .values()
                .flat_map(|v| v.iter())
                .cloned()
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                all_text.contains("Inline LaTeX such as E = mc2 and"),
                "Book 21 inline math must be spliced directly into paragraph text"
            );
            // Verify syntax-highlighted $142 events with keyword #6B21A8 + bold $361, function #1D4ED8, type #0F766E, number #B45309
            let mut found_kw = false;
            let mut found_fn = false;
            let mut found_ty = false;
            let mut found_num = false;
            let mut found_display_math = false;
            fn scan_nodes(
                node: &IonValue,
                styles: &FxHashMap<u32, &IonValue>,
                found_kw: &mut bool,
                found_fn: &mut bool,
                found_ty: &mut bool,
                found_num: &mut bool,
                found_display_math: &mut bool,
            ) {
                if node.field(615).and_then(IonValue::as_symbol) == Some(688) {
                    *found_display_math = true;
                }
                if let Some(evts) = node.field(142).and_then(IonValue::as_list) {
                    for ev in evts {
                        if let Some(sid) = ev.field(157).and_then(IonValue::as_symbol)
                            && let Some(st) = styles.get(&sid)
                        {
                            let color = st.field(19).and_then(IonValue::as_i64);
                            let bold = st.field(13).and_then(IonValue::as_symbol);
                            if color == Some(0xFF6B_21A8) && bold == Some(361) {
                                *found_kw = true;
                            }
                            if color == Some(0xFF1D_4ED8) {
                                *found_fn = true;
                            }
                            if color == Some(0xFF0F_766E) {
                                *found_ty = true;
                            }
                            if color == Some(0xFFB4_5309) {
                                *found_num = true;
                            }
                        }
                    }
                }
                if let Some(children) = node.field(146).and_then(IonValue::as_list) {
                    for ch in children {
                        scan_nodes(
                            ch,
                            styles,
                            found_kw,
                            found_fn,
                            found_ty,
                            found_num,
                            found_display_math,
                        );
                    }
                }
            }
            for e in &c.entities {
                if e.ftype == 259
                    && let EntityPayload::Ion(ion) = &e.payload
                {
                    scan_nodes(
                        ion,
                        &styles,
                        &mut found_kw,
                        &mut found_fn,
                        &mut found_ty,
                        &mut found_num,
                        &mut found_display_math,
                    );
                }
            }
            assert!(
                found_kw,
                "Book 21 code must have bold purple Keyword $142 spans"
            );
            assert!(found_fn, "Book 21 code must have blue Function $142 spans");
            assert!(found_ty, "Book 21 code must have teal Type $142 spans");
            assert!(found_num, "Book 21 code must have amber Number $142 spans");
            assert!(
                found_display_math,
                "Book 21 must retain 2D KVG display math $688"
            );
        }

        // 2. Validate Book 25 (LaTeX thesis: accents, inline/table math, 2D KVG equations, lstlisting Rust)
        let tex25_src = root.join("adversarial-fixtures/03-ebooks-all-formats/25-latex-thesis.tex");
        if tex25_src.exists() {
            let out25 = tmp_dir.join("book25_hw7.kfx");
            let id = Uuid::new_v4().to_string();
            crate::engine::doc_formats::compile_doc_to_kfx_with_overrides(
                &tex25_src,
                &out25,
                "Spectral Methods",
                "Dr. Henrik Lindstrom",
                &id,
                None,
                &EpubCompileOverrides::default(),
                |_, _| {},
            )
            .unwrap();
            let c = KfxContainer::deserialize(&std::fs::read(&out25).unwrap()).unwrap();
            let (content_lists, styles) = collect_content_and_styles(&c);
            let all_strings: Vec<String> = content_lists
                .values()
                .flat_map(|v| v.iter())
                .cloned()
                .collect();
            let joined = all_strings.join("\n");

            assert!(joined.contains("moir\u{00E9}"), "Book 25 must decode moiré");
            assert!(!joined.contains("moir'e"), "Book 25 must not leak moir'e");
            assert!(
                !joined.contains("[language=Rust]"),
                "Book 25 must strip [language=Rust] from lstlisting"
            );
            assert!(
                joined.contains(
                    "luminance field L(x, y) sampled across a square tile of side N = 256."
                ),
                "Book 25 must inline L(x, y) and N = 256 seamlessly in prose"
            );
            assert!(
                joined.contains("Horizontal (0\u{00B0}) and vertical (90\u{00B0}) frequencies"),
                "Book 25 footnote must inline 0° and 90° seamlessly"
            );
            assert!(
                joined.contains("aligns along the 45\u{00B0} diagonal"),
                "Book 25 must inline 45° seamlessly"
            );
            assert!(
                joined.contains("bounded O(N2 log N) memory."),
                "Book 25 list item must inline O(N² log N) seamlessly"
            );
            // Table cells in Complexity column must all be populated
            assert!(all_strings.iter().any(|s| s == "O(N2 log N)"));
            assert!(all_strings.iter().any(|s| s == "O(W \u{22C5} H)"));
            assert!(all_strings.iter().any(|s| s == "O(P)"));

            // Verify 2D KVG math blocks ($688) and syntax highlight colors on Rust code block
            #[derive(Default)]
            struct Book25Stats {
                math_688_count: usize,
                found_rust_kw: bool,
                found_rust_ty: bool,
                found_rust_fn: bool,
                seq: Vec<String>,
            }
            fn walk_story(
                node: &IonValue,
                content_lists: &FxHashMap<u32, Vec<String>>,
                styles: &FxHashMap<u32, &IonValue>,
                stats: &mut Book25Stats,
            ) {
                if node.field(615).and_then(IonValue::as_symbol) == Some(688) {
                    stats.math_688_count += 1;
                    stats.seq.push("<MATH688>".into());
                    return;
                }
                if node.field(159).and_then(IonValue::as_symbol) == Some(269)
                    && let Some(t) = resolve_text(node, content_lists)
                {
                    stats.seq.push(t);
                }
                if let Some(evts) = node.field(142).and_then(IonValue::as_list) {
                    for ev in evts {
                        if let Some(sid) = ev.field(157).and_then(IonValue::as_symbol)
                            && let Some(st) = styles.get(&sid)
                        {
                            let color = st.field(19).and_then(IonValue::as_i64);
                            if color == Some(0xFF6B_21A8) {
                                stats.found_rust_kw = true;
                            }
                            if color == Some(0xFF0F_766E) {
                                stats.found_rust_ty = true;
                            }
                            if color == Some(0xFF1D_4ED8) {
                                stats.found_rust_fn = true;
                            }
                        }
                    }
                }
                if let Some(children) = node.field(146).and_then(IonValue::as_list) {
                    for ch in children {
                        walk_story(ch, content_lists, styles, stats);
                    }
                }
            }
            let mut stats = Book25Stats::default();
            for e in &c.entities {
                if e.ftype == 259
                    && let EntityPayload::Ion(ion) = &e.payload
                {
                    walk_story(ion, &content_lists, &styles, &mut stats);
                }
            }
            assert_eq!(
                stats.math_688_count, 2,
                "Book 25 should emit 2 KVG $688 blocks (Fourier equation + sqrt criterion)"
            );
            assert!(stats.found_rust_kw && stats.found_rust_ty && stats.found_rust_fn);
            // Verify the sqrt equation is emitted RIGHT between "When spatial frequency radius" and "aligns along..."
            let radius_idx = stats
                .seq
                .iter()
                .position(|s| s == "When spatial frequency radius")
                .expect("expected split prefix before sqrt");
            assert_eq!(stats.seq[radius_idx + 1], "<MATH688>");
            assert!(stats.seq[radius_idx + 2].starts_with("aligns along the 45\u{00B0}"));
        }

        // 3. Verify hintless <pre><code> auto-detection AND complex 2D MathML inside <td> fallback
        let synth_epub = tmp_dir.join("hw7_edge.epub");
        {
            let f = std::fs::File::create(&synth_epub).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default();
            z.start_file("META-INF/container.xml", opt).unwrap();
            z.write_all(
                br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            )
            .unwrap();
            z.start_file("OEBPS/ch1.xhtml", opt).unwrap();
            z.write_all(
                br#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
                <pre><code>pub fn auto_detect(x: u32) -> u32 {
    let mut y = x + 42;
    y
}</code></pre>
                <table><tr><th>Expr</th></tr><tr><td><math display="inline"><mfrac><mrow><mi>a</mi><mo>+</mo><mi>b</mi></mrow><mn>2</mn></mfrac></math></td></tr></table>
                </body></html>"#,
            )
            .unwrap();
            z.start_file("OEBPS/content.opf", opt).unwrap();
            z.write_all(
                br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0"><metadata><dc:title>HW7 Edge</dc:title><dc:language>en</dc:language></metadata><manifest><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="ch1"/></spine></package>"#,
            )
            .unwrap();
            z.finish().unwrap();
        }
        let synth_out = tmp_dir.join("hw7_edge.kfx");
        let id = Uuid::new_v4().to_string();
        compile_epub_to_kfx_with_overrides(
            &synth_epub,
            &synth_out,
            "HW7 Edge",
            "Author",
            &id,
            None,
            &EpubCompileOverrides::default(),
            |_, _| {},
        )
        .unwrap();
        let sc = KfxContainer::deserialize(&std::fs::read(&synth_out).unwrap()).unwrap();
        let (s_content, s_styles) = collect_content_and_styles(&sc);
        let s_all: Vec<String> = s_content.values().flat_map(|v| v.iter()).cloned().collect();
        assert!(
            s_all.iter().any(|s| s == "(a + b)/2"),
            "2D <mfrac> inside <td> must fall back to readable inline text, got {s_all:?}"
        );
        assert!(
            s_styles
                .values()
                .any(|st| st.field(19).and_then(IonValue::as_i64) == Some(0xFF6B_21A8)),
            "hintless Rust <pre><code> must auto-detect and emit Keyword color #6B21A8"
        );

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn mixed_writing_mode_body_override_and_dropcap_hygiene_guard() {
        let tmp_dir = std::env::temp_dir().join(format!("kindle-mixed-dc-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();

        // 1. Mixed writing-mode EPUB: ja-JP RTL book with Ch1 vertical-rl and Ch2 horizontal-tb
        let epub = tmp_dir.join("mixed.epub");
        {
            let f = std::fs::File::create(&epub).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default();
            z.start_file("META-INF/container.xml", opt).unwrap();
            z.write_all(br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#).unwrap();
            z.start_file("OEBPS/style.css", opt).unwrap();
            z.write_all(
                br#"
                body.v { writing-mode: vertical-rl; }
                body.h { writing-mode: horizontal-tb; }
                p.chapter-lead::first-letter { float: left; font-size: 2.8em; }
                p.cap { text-align: center; font-style: italic; }
                "#,
            )
            .unwrap();
            z.start_file("OEBPS/ch1.xhtml", opt).unwrap();
            z.write_all(r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><link rel="stylesheet" href="style.css"/></head><body class="v"><h1>第一章</h1><p>縦書きの本文です。</p></body></html>"#.as_bytes()).unwrap();
            z.start_file("OEBPS/ch2.xhtml", opt).unwrap();
            z.write_all(br#"<html xmlns="http://www.w3.org/1999/xhtml"><head><link rel="stylesheet" href="style.css"/></head><body class="h"><h1>Appendix</h1><p class="chapter-lead">Below is a short colon lead-in:</p><p class="chapter-lead cap">Figure 1: Centered italic caption.</p><p class="chapter-lead">Short two-line opener under 140 chars.</p><p class="chapter-lead">This substantial literary opening paragraph easily exceeds one hundred and forty characters so that Kindle Enhanced Typesetting can wrap three full body lines cleanly beside the decorative drop cap without spilling into the following element.</p></body></html>"#).unwrap();
            z.start_file("OEBPS/content.opf", opt).unwrap();
            z.write_all(br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" xmlns:dc="http://purl.org/dc/elements/1.1/" version="3.0" xml:lang="ja-JP"><metadata><dc:title>Mixed</dc:title><dc:language>ja-JP</dc:language></metadata><manifest><item id="css" href="style.css" media-type="text/css"/><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/><item id="c2" href="ch2.xhtml" media-type="application/xhtml+xml"/></manifest><spine page-progression-direction="rtl"><itemref idref="c1"/><itemref idref="c2"/></spine></package>"#).unwrap();
            z.finish().unwrap();
        }
        let out = tmp_dir.join("mixed.kfx");
        let id = Uuid::new_v4().to_string();
        compile_epub_to_kfx_with_overrides(
            &epub,
            &out,
            "Mixed",
            "Author",
            &id,
            None,
            &EpubCompileOverrides::default(),
            |_, _| {},
        )
        .unwrap();
        let c = KfxContainer::deserialize(&std::fs::read(&out).unwrap()).unwrap();
        // Document-level $538 is vertical_rl ($559)
        assert_eq!(
            c.root_ion(538)
                .unwrap()
                .field(560)
                .and_then(IonValue::as_symbol),
            Some(559)
        );
        // Style lookup map
        let mut styles: FxHashMap<u32, &IonValue> = FxHashMap::default();
        for e in &c.entities {
            if e.ftype == 157
                && let (Some(fid), EntityPayload::Ion(ion)) = (e.fid, &e.payload)
            {
                styles.insert(fid, ion);
            }
        }
        // Ch 2 section ($260) must carry a $157 style with $560: $557 (horizontal_tb) on its $141 page_template
        let mut found_horiz_template = false;
        for e in &c.entities {
            if e.ftype == 260
                && let EntityPayload::Ion(ion) = &e.payload
                && let Some(tpls) = ion.field(141).and_then(IonValue::as_list)
            {
                for tpl in tpls {
                    if let Some(sid) = tpl.field(157).and_then(IonValue::as_symbol)
                        && let Some(st) = styles.get(&sid)
                        && st.field(560).and_then(IonValue::as_symbol) == Some(557)
                    {
                        found_horiz_template = true;
                    }
                }
            }
        }
        assert!(
            found_horiz_template,
            "Chapter 2 with body.horizontal must attach $560:$557 on its $260/$141 page template"
        );
        // Only the long prose paragraph should receive a drop cap ($125), NOT the colon lead-in, caption, or short opener
        let mut dropcap_block_count = 0usize;
        fn count_dropcaps(node: &IonValue, styles: &FxHashMap<u32, &IonValue>, n: &mut usize) {
            if node.field(159).and_then(IonValue::as_symbol) == Some(269)
                && let Some(sid) = node.field(157).and_then(IonValue::as_symbol)
                && let Some(st) = styles.get(&sid)
                && st.field(125).is_some()
            {
                *n += 1;
            }
            if let Some(children) = node.field(146).and_then(IonValue::as_list) {
                for ch in children {
                    count_dropcaps(ch, styles, n);
                }
            }
        }
        for e in &c.entities {
            if e.ftype == 259
                && let EntityPayload::Ion(ion) = &e.payload
            {
                count_dropcaps(ion, &styles, &mut dropcap_block_count);
            }
        }
        assert_eq!(
            dropcap_block_count, 1,
            "only the long prose opener should receive a drop cap, got {dropcap_block_count}"
        );
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn preserves_loi_and_lot_entries_when_landmarks_also_reference_them() {
        let tmp_dir =
            std::env::temp_dir().join(format!("kt-loi-lot-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let epub_path = tmp_dir.join("nav.epub");
        let f = std::fs::File::create(&epub_path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        z.start_file("mimetype", opts).unwrap();
        z.write_all(b"application/epub+zip").unwrap();
        z.start_file("META-INF/container.xml", opts).unwrap();
        z.write_all(
            br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        )
        .unwrap();
        z.start_file("OEBPS/content.opf", opts).unwrap();
        z.write_all(
            br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Nav Test</dc:title><dc:creator>QA</dc:creator><dc:language>en</dc:language></metadata><manifest><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/><item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
        )
        .unwrap();
        z.start_file("OEBPS/nav.xhtml", opts).unwrap();
        z.write_all(
            br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="c1.xhtml#c1">Chapter 1</a></li></ol></nav><nav epub:type="landmarks"><ol><li><a epub:type="loi" href="c1.xhtml#fig1">List of Illustrations</a></li><li><a epub:type="lot" href="c1.xhtml#tbl1">List of Tables</a></li></ol></nav><nav epub:type="loi"><ol><li><a href="c1.xhtml#fig1">Figure 1: Alpha</a></li><li><a href="c1.xhtml#fig2">Figure 2: Beta</a></li></ol></nav><nav epub:type="lot"><ol><li><a href="c1.xhtml#tbl1">Table 1: Metrics</a></li></ol></nav></body></html>"#,
        )
        .unwrap();
        z.start_file("OEBPS/c1.xhtml", opts).unwrap();
        z.write_all(
            br#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><h1 id="c1">Chapter 1</h1><p id="fig1">Figure one placeholder.</p><p id="fig2">Figure two placeholder.</p><table id="tbl1"><tr><th>K</th><th>V</th></tr><tr><td>A</td><td>1</td></tr></table></body></html>"#,
        )
        .unwrap();
        z.finish().unwrap();

        let out_kfx = tmp_dir.join("out.kfx");
        let id = Uuid::new_v4().to_string();
        compile_epub_to_kfx_with_overrides(
            &epub_path,
            &out_kfx,
            "Nav Test",
            "QA",
            &id,
            None,
            &EpubCompileOverrides::default(),
            |_, _| {},
        )
        .unwrap();
        let bytes = std::fs::read(&out_kfx).unwrap();
        let c = crate::engine::kfx::KfxContainer::deserialize(&bytes).unwrap();
        fn unwrap_ann(v: &IonValue) -> &IonValue {
            match v {
                IonValue::Annotated(_, inner) => unwrap_ann(inner),
                other => other,
            }
        }
        let mut loi_children: Vec<String> = Vec::new();
        let mut lot_children: Vec<String> = Vec::new();
        for e in &c.entities {
            if e.ftype == 389
                && let EntityPayload::Ion(IonValue::List(ros)) = &e.payload
            {
                for ro in ros {
                    if let Some(ctrs) = ro.field(392).and_then(IonValue::as_list) {
                        for ctr in ctrs {
                            let inner = unwrap_ann(ctr);
                            if inner.field(235).and_then(IonValue::as_symbol) == Some(236)
                                && let Some(units) = inner.field(247).and_then(IonValue::as_list)
                            {
                                for u in units {
                                    let ui = unwrap_ann(u);
                                    let ltype = ui.field(238).and_then(IonValue::as_symbol);
                                    if let Some(kids) = ui.field(247).and_then(IonValue::as_list) {
                                        for k in kids {
                                            if let Some(lbl) = unwrap_ann(k)
                                                .field(241)
                                                .and_then(|r| r.field(244))
                                                .and_then(IonValue::as_str)
                                            {
                                                if ltype == Some(400) {
                                                    loi_children.push(lbl.to_owned());
                                                } else if ltype == Some(401) {
                                                    lot_children.push(lbl.to_owned());
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(loi_children, vec!["Figure 1: Alpha", "Figure 2: Beta"]);
        assert_eq!(lot_children, vec!["Table 1: Metrics"]);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
