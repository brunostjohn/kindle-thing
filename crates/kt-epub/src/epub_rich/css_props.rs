use super::{
    ascii::{
        contains_ascii_ignore_case, find_ascii_ignore_case, starts_with_ascii_ignore_case,
        strip_important, strip_suffix_ascii_ignore_case, with_ascii_lower,
    },
    css_apply::apply_rich_css_declaration,
};

// ============================================================================
// 5. Rich CSS Properties + ARGB Color Parser
// ============================================================================

pub fn parse_css_color_argb(raw: &str) -> Option<u32> {
    kt_kvg::parse_svg_color(raw).flatten()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BorderStyleSpec {
    pub color: Option<u32>,
    pub style_sid: u32, // 0 none, 328 solid, 329 double, 330 dashed, 331 dotted
    pub width_pt_x10: u16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ShadowSpec {
    pub color: u32,
    pub offset_x_pt_x10: i16,
    pub offset_y_pt_x10: i16,
    pub blur_pt_x10: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct RichCssProps {
    pub text_color: Option<u32>,
    pub bg_color: Option<u32>,
    pub bg_opacity_pct: Option<u8>,
    pub border_all: Option<BorderStyleSpec>,
    pub border_top: Option<BorderStyleSpec>,
    pub border_left: Option<BorderStyleSpec>,
    pub border_bottom: Option<BorderStyleSpec>,
    pub border_right: Option<BorderStyleSpec>,
    pub border_radius_pt_x10: Option<u16>,
    pub padding_pt_x10: Option<[u16; 4]>, // [top, right, bottom, left]
    pub box_shadow: Option<ShadowSpec>,
    pub text_shadow: Option<ShadowSpec>,
    pub font_family_custom: Option<String>,
    pub small_caps: Option<u8>, // 1 = small_caps ($369), 2 = all_small_caps ($561)
    pub text_transform_sid: Option<u32>, // $349 none, uppercase/lowercase/capitalize
    pub letterspacing_milli_em: Option<i32>,
    pub dropcap_lines: Option<u8>,
    pub dropcap_chars: Option<u8>,
    pub hang_punctuation: Option<bool>,
    pub hyphens: Option<bool>,
    pub ligatures: Option<bool>,
    pub kerning: Option<bool>,
    pub break_before: Option<u32>, // $352 always, $353 avoid, $383 auto
    pub break_after: Option<u32>,
    pub break_inside: Option<u32>,
    pub keep_lines_together: Option<bool>,
    pub float_sid: Option<u32>,        // $59 left, $61 right
    pub clear_sid: Option<u32>,        // $59 left, $61 right, $421 both
    pub writing_mode_sid: Option<u32>, // $557 horizontal_tb, $558 vertical_lr, $559 vertical_rl
    pub direction_sid: Option<u32>,    // $375 rtl, $376 ltr
    pub bidi_unicode_sid: Option<u32>, // $675..$679
    pub text_combine_upright: Option<bool>,
    pub text_emphasis_style_sid: Option<u32>, // $726..$735
    pub text_emphasis_color: Option<u32>,
    pub border_collapse: Option<bool>,
    pub vertical_align_sid: Option<u32>, // $58 top, $320 center, $60 bottom
    pub list_style_type: Option<crate::kfx_extras::ListStyleKind>,
    pub list_style_position_sid: Option<u32>, // $552 inside, $553 outside
    pub text_flow: crate::kfx_extras::TextFlowExtras,
    pub bg_gradient: Option<crate::kfx_extras::CssGradient>,
    pub bg_gradient_name: Option<String>,
    pub background_image_href: Option<String>,
    pub bg_image_res: Option<String>,
    pub bg_cover: Option<bool>,
    pub column_count: Option<u8>,
}

impl RichCssProps {
    pub fn is_default(&self) -> bool {
        self.text_color.is_none()
            && self.bg_color.is_none()
            && self.bg_opacity_pct.is_none()
            && self.border_all.is_none()
            && self.border_top.is_none()
            && self.border_left.is_none()
            && self.border_bottom.is_none()
            && self.border_right.is_none()
            && self.border_radius_pt_x10.is_none()
            && self.padding_pt_x10.is_none()
            && self.box_shadow.is_none()
            && self.text_shadow.is_none()
            && self.font_family_custom.is_none()
            && self.small_caps.is_none()
            && self.text_transform_sid.is_none()
            && self.letterspacing_milli_em.is_none()
            && self.dropcap_lines.is_none()
            && self.dropcap_chars.is_none()
            && self.hang_punctuation.is_none()
            && self.hyphens.is_none()
            && self.ligatures.is_none()
            && self.kerning.is_none()
            && self.break_before.is_none()
            && self.break_after.is_none()
            && self.break_inside.is_none()
            && self.keep_lines_together.is_none()
            && self.float_sid.is_none()
            && self.clear_sid.is_none()
            && self.writing_mode_sid.is_none()
            && self.direction_sid.is_none()
            && self.bidi_unicode_sid.is_none()
            && self.text_combine_upright.is_none()
            && self.text_emphasis_style_sid.is_none()
            && self.text_emphasis_color.is_none()
            && self.border_collapse.is_none()
            && self.vertical_align_sid.is_none()
            && self.list_style_type.is_none()
            && self.list_style_position_sid.is_none()
            && self.text_flow.is_empty()
            && self.bg_gradient.is_none()
            && self.bg_gradient_name.is_none()
            && self.background_image_href.is_none()
            && self.bg_image_res.is_none()
            && self.bg_cover.is_none()
            && self.column_count.is_none()
    }
}

pub(super) fn parse_pt_x10(val: &str) -> Option<u16> {
    let s = val.trim();
    if s == "0" {
        return Some(0);
    }
    let pt = if let Some(n) = strip_suffix_ascii_ignore_case(s, "pt") {
        n.trim().parse::<f64>().ok()?
    } else if let Some(n) = strip_suffix_ascii_ignore_case(s, "px") {
        n.trim().parse::<f64>().ok()? * 0.75
    } else if let Some(n) =
        strip_suffix_ascii_ignore_case(s, "rem").or_else(|| strip_suffix_ascii_ignore_case(s, "em"))
    {
        n.trim().parse::<f64>().ok()? * 12.0
    } else if s.eq_ignore_ascii_case("thin") {
        0.5
    } else if s.eq_ignore_ascii_case("medium") {
        1.0
    } else if s.eq_ignore_ascii_case("thick") {
        2.0
    } else {
        return None;
    };
    Some((pt.clamp(0.0, 200.0) * 10.0).round() as u16)
}

fn parse_signed_pt_x10(val: &str) -> Option<i16> {
    let s = val.trim();
    let neg = s.starts_with('-');
    let mag = parse_pt_x10(s.trim_start_matches(['-', '+']))?;
    let v = mag.min(i16::MAX as u16) as i16;
    Some(if neg { -v } else { v })
}

pub(super) fn split_css_tokens(val: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut tok_start: Option<usize> = None;
    for (idx, ch) in val.char_indices() {
        match ch {
            '(' => {
                if tok_start.is_none() {
                    tok_start = Some(idx);
                }
                depth += 1;
            }
            ')' => {
                depth = (depth - 1).max(0);
            }
            c if c.is_ascii_whitespace() && depth == 0 => {
                if let Some(s) = tok_start.take() {
                    out.push(&val[s..idx]);
                }
            }
            _ => {
                if tok_start.is_none() {
                    tok_start = Some(idx);
                }
            }
        }
    }
    if let Some(s) = tok_start {
        out.push(&val[s..]);
    }
    out
}

fn first_css_comma_segment(val: &str) -> &str {
    let mut depth = 0i32;
    for (idx, ch) in val.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = (depth - 1).max(0),
            ',' if depth == 0 => return val[..idx].trim(),
            _ => {}
        }
    }
    val.trim()
}

pub(super) fn extract_css_url(val: &str) -> Option<String> {
    let u = find_ascii_ignore_case(val.as_bytes(), b"url(")?;
    let after = &val[u + 4..];
    let end = after.find(')')?;
    let candidate = after[..end]
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    if candidate.is_empty()
        || starts_with_ascii_ignore_case(candidate, "data:")
        || starts_with_ascii_ignore_case(candidate, "http://")
        || starts_with_ascii_ignore_case(candidate, "https://")
    {
        return None;
    }
    Some(candidate.to_owned())
}

pub(super) fn parse_border_shorthand(val: &str) -> Option<BorderStyleSpec> {
    let mut spec = BorderStyleSpec {
        color: None,
        style_sid: 0,
        width_pt_x10: 10, // 1.0pt default
    };
    for tok in split_css_tokens(val) {
        if tok.eq_ignore_ascii_case("solid") {
            spec.style_sid = 328;
        } else if tok.eq_ignore_ascii_case("double") {
            spec.style_sid = 329;
        } else if tok.eq_ignore_ascii_case("dashed") {
            spec.style_sid = 330;
        } else if tok.eq_ignore_ascii_case("dotted") {
            spec.style_sid = 331;
        } else if tok.eq_ignore_ascii_case("none") || tok.eq_ignore_ascii_case("hidden") {
            spec.style_sid = 349;
            spec.width_pt_x10 = 0;
        } else if let Some(w) = parse_pt_x10(tok) {
            spec.width_pt_x10 = w;
        } else if let Some(c) = parse_css_color_argb(tok) {
            spec.color = Some(c);
        }
    }
    if spec.style_sid != 0 {
        Some(spec)
    } else {
        None
    }
}

pub(super) fn parse_shadow(val: &str) -> Option<ShadowSpec> {
    let first = first_css_comma_segment(val);
    if first.eq_ignore_ascii_case("none") {
        return None;
    }
    let mut nums = [0i16; 3];
    let mut num_count = 0usize;
    let mut color = 0x5500_0000u32;
    for tok in split_css_tokens(first) {
        if let Some(c) = parse_css_color_argb(tok) {
            color = c;
        } else if let Some(n) = parse_signed_pt_x10(tok)
            && num_count < 3
        {
            nums[num_count] = n;
            num_count += 1;
        }
    }
    if num_count >= 2 {
        Some(ShadowSpec {
            color,
            offset_x_pt_x10: nums[0],
            offset_y_pt_x10: nums[1],
            blur_pt_x10: if num_count >= 3 {
                nums[2].unsigned_abs()
            } else {
                20
            },
        })
    } else {
        None
    }
}

pub(super) fn parse_break_val(val: &str) -> Option<u32> {
    let v = val.trim();
    if v.eq_ignore_ascii_case("always")
        || v.eq_ignore_ascii_case("page")
        || v.eq_ignore_ascii_case("left")
        || v.eq_ignore_ascii_case("right")
    {
        Some(352)
    } else if v.eq_ignore_ascii_case("avoid")
        || v.eq_ignore_ascii_case("avoid-page")
        || v.eq_ignore_ascii_case("avoid-column")
    {
        Some(353)
    } else if v.eq_ignore_ascii_case("auto") {
        Some(383)
    } else {
        None
    }
}

pub(super) fn parse_emphasis_style(val: &str) -> Option<u32> {
    let s = val.trim();
    let open = contains_ascii_ignore_case(s, "open");
    if contains_ascii_ignore_case(s, "sesame") {
        Some(if open { 735 } else { 734 })
    } else if contains_ascii_ignore_case(s, "double-circle") {
        Some(if open { 731 } else { 730 })
    } else if contains_ascii_ignore_case(s, "circle") {
        Some(if open { 729 } else { 728 })
    } else if contains_ascii_ignore_case(s, "triangle") {
        Some(if open { 733 } else { 732 })
    } else if contains_ascii_ignore_case(s, "dot")
        || s.eq_ignore_ascii_case("filled")
        || s.eq_ignore_ascii_case("open")
    {
        Some(if open { 727 } else { 726 })
    } else {
        None
    }
}

#[allow(dead_code)]
pub fn parse_rich_css_declarations(decls: &str) -> RichCssProps {
    let mut rich: Option<Box<RichCssProps>> = None;
    for item in decls.split(';') {
        let Some((k, v)) = item.split_once(':') else {
            continue;
        };
        let raw_val = strip_important(v);
        with_ascii_lower(k.trim(), |key| {
            apply_rich_css_declaration(key, raw_val, &mut rich);
        });
    }
    rich.map(|b| *b).unwrap_or_default()
}

/// O(1) no-op when `src` is `None`; otherwise merges `src` into boxed `dst`.
#[inline]
pub fn merge_rich_css_opt(dst: &mut Option<Box<RichCssProps>>, src: Option<&RichCssProps>) {
    let Some(src) = src else {
        return;
    };
    if let Some(dst_box) = dst.as_deref_mut() {
        merge_rich_css(dst_box, src);
    } else {
        *dst = Some(Box::new(src.clone()));
    }
}

pub fn merge_rich_css(dst: &mut RichCssProps, src: &RichCssProps) {
    macro_rules! opt {
        ($field:ident) => {
            if src.$field.is_some() {
                dst.$field = src.$field.clone();
            }
        };
    }
    opt!(text_color);
    opt!(bg_color);
    opt!(bg_opacity_pct);
    opt!(border_all);
    opt!(border_top);
    opt!(border_left);
    opt!(border_bottom);
    opt!(border_right);
    opt!(border_radius_pt_x10);
    opt!(padding_pt_x10);
    opt!(box_shadow);
    opt!(text_shadow);
    opt!(font_family_custom);
    opt!(small_caps);
    opt!(text_transform_sid);
    opt!(letterspacing_milli_em);
    opt!(dropcap_lines);
    opt!(dropcap_chars);
    opt!(hang_punctuation);
    opt!(hyphens);
    opt!(ligatures);
    opt!(kerning);
    opt!(break_before);
    opt!(break_after);
    opt!(break_inside);
    opt!(keep_lines_together);
    opt!(float_sid);
    opt!(clear_sid);
    opt!(writing_mode_sid);
    opt!(direction_sid);
    opt!(bidi_unicode_sid);
    opt!(text_combine_upright);
    opt!(text_emphasis_style_sid);
    opt!(text_emphasis_color);
    opt!(border_collapse);
    opt!(vertical_align_sid);
    opt!(list_style_type);
    opt!(list_style_position_sid);
    opt!(bg_gradient);
    opt!(bg_gradient_name);
    opt!(background_image_href);
    opt!(bg_image_res);
    opt!(bg_cover);
    opt!(column_count);
    crate::kfx_extras::merge_text_flow(&mut dst.text_flow, &src.text_flow);
}
