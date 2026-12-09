use crate::epub_rich::{
    RichCssProps, apply_rich_css_declaration, contains_ascii_ignore_case, merge_rich_css_opt,
    strip_important, strip_suffix_ascii_ignore_case, with_ascii_lower,
};
use kt_core::zip_util::resolve_zip_relative;

#[derive(Clone, Debug, Default)]
pub(super) struct CssProps {
    pub(super) display_none: bool,
    pub(super) align: Option<u8>,
    pub(super) italic: Option<bool>,
    pub(super) bold: Option<bool>,
    pub(super) mono: Option<bool>,
    pub(super) underline: Option<bool>,
    pub(super) strike: Option<bool>,
    pub(super) baseline: Option<u8>,
    pub(super) text_indent_milli: Option<i32>,
    pub(super) margin_top_milli: Option<i32>,
    pub(super) margin_bottom_milli: Option<i32>,
    pub(super) margin_left_pct_x10: Option<i32>,
    pub(super) margin_right_pct_x10: Option<i32>,
    pub(super) font_size_milli: Option<i32>,
    pub(super) line_height_milli: Option<i32>,
    pub(super) first_line_small_caps: bool,
    pub(super) rich: Option<Box<RichCssProps>>,
}

impl CssProps {
    #[inline]
    pub(super) fn rich_mut(&mut self) -> &mut RichCssProps {
        self.rich.get_or_insert_with(Default::default)
    }

    pub(super) fn merge(&mut self, other: &CssProps) {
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

pub(super) fn parse_css_declarations_with_base(decl: &str, base_path: Option<&str>) -> CssProps {
    let mut props = parse_css_declarations(decl);
    if let Some(base) = base_path
        && let Some(r) = props.rich.as_deref_mut()
        && let Some(ref mut href) = r.background_image_href
    {
        *href = resolve_zip_relative(base, href);
    }
    props
}

pub(super) fn parse_css_declarations(decl: &str) -> CssProps {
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
