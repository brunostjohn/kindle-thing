use kt_ion::IonValue;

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
    crate::epub_rich::with_ascii_lower(val.trim(), |s| match s {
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
    })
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
    let t = val.trim();
    if t.eq_ignore_ascii_case("inside") {
        Some(552)
    } else if t.eq_ignore_ascii_case("outside") {
        Some(553)
    } else {
        None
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
            if let Some(c) = kt_kvg::parse_svg_color(val).flatten() {
                out.overline_color = Some(c);
            }
        }
        "white-space" => {
            if val == "nowrap" {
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
        fields.push((45, IonValue::Bool(true))); // no_break (official KP3 3.107.0 nowrap symbol)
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
