use crate::engine::ion::{IonValue, SID_VERSION};

// ============================================================================
// 1. Rich List Numbering & Bullet Styles ($340-$347, $694-$695, $736-$748, $791-$796, $551-$553)
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ListStyleKind {
    Disc,
    Circle,
    Square,
    Decimal,
    LowerRoman,
    UpperRoman,
    LowerAlpha,
    UpperAlpha,
    DecimalLeadingZero,
    LowerGreek,
    UpperGreek,
    CjkIdeographic,
    Hiragana,
    Katakana,
    ArabicIndic,
    Persian,
    None,
}

pub fn parse_css_list_style_type(val: &str) -> Option<ListStyleKind> {
    match val.trim().to_ascii_lowercase().as_str() {
        "disc" => Some(ListStyleKind::Disc),
        "circle" => Some(ListStyleKind::Circle),
        "square" => Some(ListStyleKind::Square),
        "decimal" => Some(ListStyleKind::Decimal),
        "lower-roman" => Some(ListStyleKind::LowerRoman),
        "upper-roman" => Some(ListStyleKind::UpperRoman),
        "lower-alpha" | "lower-latin" => Some(ListStyleKind::LowerAlpha),
        "upper-alpha" | "upper-latin" => Some(ListStyleKind::UpperAlpha),
        "decimal-leading-zero" => Some(ListStyleKind::DecimalLeadingZero),
        "lower-greek" => Some(ListStyleKind::LowerGreek),
        "upper-greek" => Some(ListStyleKind::UpperGreek),
        "cjk-ideographic" | "trad-chinese-informal" | "simp-chinese-informal" => {
            Some(ListStyleKind::CjkIdeographic)
        }
        "hiragana" => Some(ListStyleKind::Hiragana),
        "katakana" => Some(ListStyleKind::Katakana),
        "arabic-indic" => Some(ListStyleKind::ArabicIndic),
        "persian" => Some(ListStyleKind::Persian),
        "none" => Some(ListStyleKind::None),
        _ => None,
    }
}

/// Map `ListStyleKind` to its verified official Amazon `YJ_symbols` v10 ID.
pub const fn list_style_kfx_symbol(kind: ListStyleKind) -> u32 {
    match kind {
        ListStyleKind::Disc => 340,
        ListStyleKind::Square => 341,
        ListStyleKind::Circle => 342,
        ListStyleKind::Decimal => 343,
        ListStyleKind::LowerRoman => 344,
        ListStyleKind::UpperRoman => 345,
        ListStyleKind::LowerAlpha => 346,
        ListStyleKind::UpperAlpha => 347,
        ListStyleKind::None => 349,
        ListStyleKind::ArabicIndic => 694,
        ListStyleKind::Persian => 695,
        ListStyleKind::CjkIdeographic => 736,
        ListStyleKind::Hiragana => 739,
        ListStyleKind::Katakana => 741,
        ListStyleKind::LowerGreek => 791,
        ListStyleKind::UpperGreek => 792,
        ListStyleKind::DecimalLeadingZero => 796,
    }
}

pub fn parse_css_list_style_position(val: &str) -> Option<u32> {
    match val.trim().to_ascii_lowercase().as_str() {
        "inside" => Some(552),
        "outside" => Some(553),
        _ => None,
    }
}

/// Map HTML `<ol type="a|A|i|I|1">` attribute to `ListStyleKind`.
pub fn list_style_from_html_type(attr: &str) -> Option<ListStyleKind> {
    match attr.trim() {
        "1" => Some(ListStyleKind::Decimal),
        "a" => Some(ListStyleKind::LowerAlpha),
        "A" => Some(ListStyleKind::UpperAlpha),
        "i" => Some(ListStyleKind::LowerRoman),
        "I" => Some(ListStyleKind::UpperRoman),
        _ => None,
    }
}

// ============================================================================
// 2. Table Complexity Metadata ($821-$825)
// ============================================================================

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TableMetrics {
    pub row_count: usize,
    pub col_count: usize,
    pub cell_count: usize,
    pub char_count: usize,
}

impl TableMetrics {
    pub const fn is_large_table(self) -> bool {
        self.col_count >= 4
            || self.row_count >= 12
            || self.cell_count >= 25
            || self.char_count >= 500
    }

    /// Encode `$821 table_metadata` struct:
    /// `{ $822 table_row_count, $823 table_column_count, $824 table_cell_count, $825 table_character_count }`.
    pub fn to_ion(self) -> IonValue {
        IonValue::Struct(vec![
            (822, IonValue::Int(self.row_count as i128)),
            (823, IonValue::Int(self.col_count as i128)),
            (824, IonValue::Int(self.cell_count as i128)),
            (825, IonValue::Int(self.char_count as i128)),
        ])
    }
}

// ============================================================================
// 3. Fine-Grained Line-Breaking, White-Space, Word-Break, Text-Overflow & Overlines
// ============================================================================

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextFlowExtras {
    pub overline: bool,
    pub overline_color: Option<u32>,
    pub white_space_nowrap: bool,
    pub word_break_all: bool,
    pub text_overflow_ellipsis: bool,
    pub line_break_sid: Option<u32>, // $781 loose, $782 strict, $783 anywhere, $350 normal
}

impl TextFlowExtras {
    pub fn is_empty(&self) -> bool {
        !self.overline
            && self.overline_color.is_none()
            && !self.white_space_nowrap
            && !self.word_break_all
            && !self.text_overflow_ellipsis
            && self.line_break_sid.is_none()
    }
}

pub fn parse_text_flow_css(key: &str, val: &str, out: &mut TextFlowExtras) {
    match key {
        "text-decoration" | "text-decoration-line" => {
            if val.contains("overline") {
                out.overline = true;
            }
        }
        "text-decoration-color" => {
            if let Some(c) = crate::engine::kvg::parse_svg_color(val).flatten() {
                out.overline_color = Some(c);
            }
        }
        "white-space" => {
            if val == "nowrap" || val == "pre" {
                out.white_space_nowrap = true;
            }
        }
        "word-break" => {
            if val == "break-all" {
                out.word_break_all = true;
            }
        }
        "text-overflow" => {
            if val == "ellipsis" {
                out.text_overflow_ellipsis = true;
            }
        }
        "line-break" | "-epub-line-break" | "-webkit-line-break" => {
            out.line_break_sid = match val {
                "loose" => Some(781),
                "strict" => Some(782),
                "anywhere" => Some(783),
                "normal" => Some(350),
                _ => out.line_break_sid,
            };
        }
        _ => {}
    }
}

pub fn merge_text_flow(dst: &mut TextFlowExtras, src: &TextFlowExtras) {
    if src.overline {
        dst.overline = true;
    }
    if src.overline_color.is_some() {
        dst.overline_color = src.overline_color;
    }
    if src.white_space_nowrap {
        dst.white_space_nowrap = true;
    }
    if src.word_break_all {
        dst.word_break_all = true;
    }
    if src.text_overflow_ellipsis {
        dst.text_overflow_ellipsis = true;
    }
    if src.line_break_sid.is_some() {
        dst.line_break_sid = src.line_break_sid;
    }
}

pub fn append_text_flow_ion(extras: &TextFlowExtras, fields: &mut Vec<(u32, IonValue)>) {
    if extras.overline {
        fields.push((554, IonValue::Symbol(328))); // overline: solid
        if let Some(c) = extras.overline_color {
            fields.push((555, IonValue::Int(c as i128))); // overline_color
        }
    }
    if extras.white_space_nowrap {
        fields.push((716, IonValue::Symbol(715))); // white_space: nowrap
    }
    if extras.word_break_all {
        fields.push((569, IonValue::Symbol(570))); // word_break: break_all
    }
    if extras.text_overflow_ellipsis {
        fields.push((566, IonValue::Symbol(567))); // text_overflow: ellipsis
    }
    if let Some(lb) = extras.line_break_sid {
        fields.push((780, IonValue::Symbol(lb))); // line_break
    }
}

// ============================================================================
// 4. Native CSS Linear & Conic Gradients ($71 fill_gradient, $805-$820)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GradientStop {
    pub color_argb: u32,
    pub position_pct: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CssGradient {
    pub is_conic: bool,
    pub angle_deg: Option<i16>,
    pub direction_sid: Option<u32>,
    pub stops: Vec<GradientStop>,
}

pub fn parse_css_gradient(raw: &str) -> Option<CssGradient> {
    let lower = raw.trim().to_ascii_lowercase();
    let (is_conic, prefix) = if let Some(idx) = lower.find("linear-gradient(") {
        (false, &raw[idx + "linear-gradient(".len()..])
    } else if let Some(idx) = lower.find("conic-gradient(") {
        (true, &raw[idx + "conic-gradient(".len()..])
    } else {
        return None;
    };
    // Extract balanced paren body
    let mut depth = 1i32;
    let mut end_idx = None;
    for (idx, ch) in prefix.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    end_idx = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let inner = &prefix[..end_idx?];

    // Split top-level comma arguments (respecting rgb(...) parens)
    let mut args = Vec::new();
    let mut start = 0usize;
    let mut pdepth = 0i32;
    for (idx, ch) in inner.char_indices() {
        match ch {
            '(' => pdepth += 1,
            ')' => pdepth -= 1,
            ',' if pdepth == 0 => {
                args.push(inner[start..idx].trim());
                start = idx + 1;
            }
            _ => {}
        }
    }
    args.push(inner[start..].trim());

    let mut angle_deg = None;
    let mut direction_sid = None;
    let mut stops = Vec::new();
    for (i, arg) in args.iter().enumerate() {
        let la = arg.to_ascii_lowercase();
        if i == 0 && la.starts_with("to ") {
            direction_sid = match la.as_str() {
                "to right" => Some(807),
                "to left" => Some(808),
                "to top" => Some(809),
                "to bottom" => Some(810),
                "to top right" | "to right top" => Some(811),
                "to top left" | "to left top" => Some(812),
                "to bottom right" | "to right bottom" => Some(813),
                "to bottom left" | "to left bottom" => Some(814),
                _ => None,
            };
            continue;
        }
        if i == 0
            && la.ends_with("deg")
            && let Ok(deg) = la.trim_end_matches("deg").trim().parse::<f64>()
        {
            angle_deg = Some(deg.round() as i16);
            continue;
        }
        // Parse stop: "<color> [pos%]"
        let mut color_opt = None;
        let mut pos_opt = None;
        if let Some(c) = crate::engine::kvg::parse_svg_color(arg).flatten() {
            color_opt = Some(c);
        } else {
            // Split last whitespace token if it ends with '%'
            let parts: Vec<&str> = arg.rsplitn(2, char::is_whitespace).collect();
            if parts.len() == 2
                && let Some(pct_s) = parts[0].strip_suffix('%')
                && let Ok(pct) = pct_s.parse::<f64>()
            {
                pos_opt = Some(pct.clamp(0.0, 100.0).round() as u8);
                color_opt = crate::engine::kvg::parse_svg_color(parts[1]).flatten();
            }
        }
        if let Some(color_argb) = color_opt {
            stops.push(GradientStop {
                color_argb,
                position_pct: pos_opt,
            });
        }
    }

    if stops.len() < 2 {
        return None;
    }
    Some(CssGradient {
        is_conic,
        angle_deg,
        direction_sid,
        stops,
    })
}

pub fn gradient_to_ion(grad: &CssGradient) -> IonValue {
    let mut fields = vec![(
        159,
        IonValue::Symbol(if grad.is_conic { 819 } else { 820 }), // conic vs linear
    )];
    if let Some(deg) = grad.angle_deg {
        fields.push((
            805,
            IonValue::Struct(vec![
                (307, IonValue::dec_int(deg as i128)),
                (306, IonValue::Symbol(815)), // deg
            ]),
        ));
    }
    if let Some(dir) = grad.direction_sid {
        fields.push((806, IonValue::Symbol(dir)));
    }
    let stops_ion: Vec<IonValue> = grad
        .stops
        .iter()
        .enumerate()
        .map(|(i, st)| {
            let pct = st.position_pct.unwrap_or_else(|| {
                if grad.stops.len() <= 1 {
                    0
                } else {
                    ((i * 100) / (grad.stops.len() - 1)) as u8
                }
            });
            IonValue::Struct(vec![
                (70, IonValue::Int(st.color_argb as i128)),
                (
                    183,
                    IonValue::Struct(vec![
                        (307, IonValue::dec_int(pct as i128)),
                        (306, IonValue::Symbol(314)), // percent
                    ]),
                ),
            ])
        })
        .collect();
    fields.push((146, IonValue::List(stops_ion)));
    IonValue::Struct(fields)
}

// ============================================================================
// 5. Illustrated Layout ("Kindle in Motion"-style, $660 yj.illustrated_layout)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IllustratedTrigger {
    pub anchor_eid: i64,
    pub res_name: String,
    pub width: u32,
    pub height: u32,
}

/// Build `$141 page_templates` for an Illustrated Layout section:
/// - Base reflowable text template (`$159: $269`)
/// - Conditional full-bleed background illustration templates triggered when the reader crosses
///   each anchor (`$171: ($294 $183 ($266 anchor_sid))` — exact S-Exp verified from `kfxlib`!).
pub fn build_illustrated_page_templates(
    base_template_eid: i64,
    story_sid: u32,
    triggers: &[(i64, u32, u32, u32, u32)], // (tpl_eid, anchor_sid, res_sid, width, height)
) -> Vec<IonValue> {
    let mut out = vec![IonValue::Struct(vec![
        (155, IonValue::Int(base_template_eid as i128)),
        (176, IonValue::Symbol(story_sid)),
        (159, IonValue::Symbol(269)),
    ])];
    for &(tpl_eid, anchor_sid, res_sid, w, h) in triggers {
        // ($294 $183 ($266 anchor_sid)) — matches kfxlib/yj_structure.py:1248 verbatim!
        let condition = IonValue::SExp(vec![
            IonValue::Symbol(294),
            IonValue::Symbol(183),
            IonValue::SExp(vec![IonValue::Symbol(266), IonValue::Symbol(anchor_sid)]),
        ]);
        out.push(IonValue::Struct(vec![
            (155, IonValue::Int(tpl_eid as i128)),
            (171, condition),
            (66, IonValue::Int(w as i128)),
            (67, IonValue::Int(h as i128)),
            (156, IonValue::Symbol(326)), // scale_fit
            (175, IonValue::Symbol(res_sid)),
            (159, IonValue::Symbol(271)), // image background overlay
        ]));
    }
    out
}

pub fn illustrated_layout_feature_entry() -> IonValue {
    IonValue::Struct(vec![
        (586, IonValue::String("com.amazon.yjconversion".into())),
        (492, IonValue::String("yj.illustrated_layout".into())),
        (
            589,
            IonValue::Struct(vec![(
                SID_VERSION,
                IonValue::Struct(vec![(587, IonValue::Int(1)), (588, IonValue::Int(0))]),
            )]),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_rich_list_styles_and_table_metrics() {
        assert_eq!(
            list_style_kfx_symbol(parse_css_list_style_type("upper-roman").unwrap()),
            345
        );
        assert_eq!(
            list_style_kfx_symbol(parse_css_list_style_type("hiragana").unwrap()),
            739
        );
        assert_eq!(
            list_style_kfx_symbol(parse_css_list_style_type("decimal-leading-zero").unwrap()),
            796
        );
        assert_eq!(parse_css_list_style_position("inside"), Some(552));

        let m = TableMetrics {
            row_count: 15,
            col_count: 5,
            cell_count: 75,
            char_count: 920,
        };
        assert!(m.is_large_table());
        let ion = m.to_ion();
        assert_eq!(ion.field(822).and_then(IonValue::as_i64), Some(15));
        assert_eq!(ion.field(823).and_then(IonValue::as_i64), Some(5));
        assert_eq!(ion.field(824).and_then(IonValue::as_i64), Some(75));
        assert_eq!(ion.field(825).and_then(IonValue::as_i64), Some(920));
    }

    #[test]
    fn parses_linear_and_conic_gradients_and_text_flow() {
        let g = parse_css_gradient("linear-gradient(to bottom right, #eef0ff 0%, #335599 100%)")
            .expect("parsed linear gradient");
        assert!(!g.is_conic);
        assert_eq!(g.direction_sid, Some(813));
        assert_eq!(g.stops.len(), 2);
        let ion = gradient_to_ion(&g);
        assert_eq!(ion.field(159).and_then(IonValue::as_symbol), Some(820));
        assert_eq!(ion.field(806).and_then(IonValue::as_symbol), Some(813));

        let mut tf = TextFlowExtras::default();
        parse_text_flow_css("text-decoration", "overline", &mut tf);
        parse_text_flow_css("white-space", "nowrap", &mut tf);
        parse_text_flow_css("word-break", "break-all", &mut tf);
        parse_text_flow_css("text-overflow", "ellipsis", &mut tf);
        parse_text_flow_css("line-break", "strict", &mut tf);
        let mut fields = Vec::new();
        append_text_flow_ion(&tf, &mut fields);
        assert!(fields.iter().any(|(k, _)| *k == 554));
        assert!(fields.iter().any(|(k, _)| *k == 716));
        assert!(fields.iter().any(|(k, _)| *k == 569));
        assert!(fields.iter().any(|(k, _)| *k == 566));
        assert!(fields.iter().any(|(k, _)| *k == 780));
    }

    #[test]
    fn builds_illustrated_layout_conditional_templates() {
        let tpls = build_illustrated_page_templates(1000, 900, &[(1001, 910, 920, 1200, 1800)]);
        assert_eq!(tpls.len(), 2);
        let cond = tpls[1].field(171).unwrap();
        assert!(matches!(cond, IonValue::SExp(v) if v.len() == 3));
    }
}
