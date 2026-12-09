use super::{
    ascii::{contains_ascii_ignore_case, strip_suffix_ascii_ignore_case, with_ascii_lower},
    css_props::{
        RichCssProps, extract_css_url, parse_border_shorthand, parse_break_val,
        parse_css_color_argb, parse_emphasis_style, parse_pt_x10, parse_shadow, split_css_tokens,
    },
};

/// Apply a single already-lowercased CSS declaration (`key_lower`, trimmed `!important`-stripped `raw_val`)
/// into a lazily-boxed `Option<Box<RichCssProps>>`, avoiding any heap allocation unless a rich property matches.
pub fn apply_rich_css_declaration(
    key_lower: &str,
    raw_val: &str,
    rich: &mut Option<Box<RichCssProps>>,
) {
    match key_lower {
        "text-decoration"
        | "text-decoration-line"
        | "text-decoration-color"
        | "white-space"
        | "word-break"
        | "text-overflow"
        | "line-break"
        | "-epub-line-break"
        | "-webkit-line-break" => {
            let mut tf = crate::kfx_extras::TextFlowExtras::default();
            with_ascii_lower(raw_val, |val_lower| {
                crate::kfx_extras::parse_text_flow_css(key_lower, val_lower, &mut tf);
            });
            if !tf.is_empty() {
                crate::kfx_extras::merge_text_flow(
                    &mut rich.get_or_insert_with(Default::default).text_flow,
                    &tf,
                );
            }
        }
        "color" => {
            if let Some(c) = parse_css_color_argb(raw_val) {
                rich.get_or_insert_with(Default::default).text_color = Some(c);
            }
        }
        "background-color" => {
            if let Some(c) = parse_css_color_argb(raw_val) {
                rich.get_or_insert_with(Default::default).bg_color = Some(c);
            }
        }
        "background-image" => {
            if let Some(grad) = crate::kfx_extras::parse_css_gradient(raw_val) {
                rich.get_or_insert_with(Default::default).bg_gradient = Some(grad);
            } else if let Some(href) = extract_css_url(raw_val) {
                rich.get_or_insert_with(Default::default)
                    .background_image_href = Some(href);
            }
        }
        "background-size" => {
            if raw_val.eq_ignore_ascii_case("cover") {
                rich.get_or_insert_with(Default::default).bg_cover = Some(true);
            } else if raw_val.eq_ignore_ascii_case("contain")
                || raw_val.eq_ignore_ascii_case("auto")
            {
                rich.get_or_insert_with(Default::default).bg_cover = Some(false);
            }
        }
        "background" => {
            if let Some(grad) = crate::kfx_extras::parse_css_gradient(raw_val) {
                rich.get_or_insert_with(Default::default).bg_gradient = Some(grad);
            }
            if let Some(href) = extract_css_url(raw_val) {
                rich.get_or_insert_with(Default::default)
                    .background_image_href = Some(href);
            }
            if let Some(c) = parse_css_color_argb(raw_val) {
                rich.get_or_insert_with(Default::default).bg_color = Some(c);
            } else {
                for tok in split_css_tokens(raw_val) {
                    if let Some(c) = parse_css_color_argb(tok) {
                        rich.get_or_insert_with(Default::default).bg_color = Some(c);
                        break;
                    }
                }
            }
        }
        "column-count" => {
            if let Ok(n) = raw_val.parse::<u8>()
                && n >= 2
            {
                rich.get_or_insert_with(Default::default).column_count = Some(n.min(6));
            }
        }
        "border" => {
            if let Some(b) = parse_border_shorthand(raw_val) {
                rich.get_or_insert_with(Default::default).border_all = Some(b);
            }
        }
        "border-top" => {
            if let Some(b) = parse_border_shorthand(raw_val) {
                rich.get_or_insert_with(Default::default).border_top = Some(b);
            } else if let Some(r) = rich.as_deref_mut() {
                r.border_top = None;
            }
        }
        "border-left" => {
            if let Some(b) = parse_border_shorthand(raw_val) {
                rich.get_or_insert_with(Default::default).border_left = Some(b);
            } else if let Some(r) = rich.as_deref_mut() {
                r.border_left = None;
            }
        }
        "border-bottom" => {
            if let Some(b) = parse_border_shorthand(raw_val) {
                rich.get_or_insert_with(Default::default).border_bottom = Some(b);
            } else if let Some(r) = rich.as_deref_mut() {
                r.border_bottom = None;
            }
        }
        "border-right" => {
            if let Some(b) = parse_border_shorthand(raw_val) {
                rich.get_or_insert_with(Default::default).border_right = Some(b);
            } else if let Some(r) = rich.as_deref_mut() {
                r.border_right = None;
            }
        }
        "border-radius" => {
            if let Some(first) = raw_val.split_whitespace().next()
                && let Some(r) = parse_pt_x10(first)
            {
                rich.get_or_insert_with(Default::default)
                    .border_radius_pt_x10 = Some(r);
            }
        }
        "padding" => {
            let mut parts = [0u16; 4];
            let mut count = 0usize;
            for tok in raw_val.split_whitespace() {
                if let Some(p) = parse_pt_x10(tok) {
                    if count < 4 {
                        parts[count] = p;
                    }
                    count += 1;
                }
            }
            let pad = match count {
                1 => Some([parts[0], parts[0], parts[0], parts[0]]),
                2 => Some([parts[0], parts[1], parts[0], parts[1]]),
                3 => Some([parts[0], parts[1], parts[2], parts[1]]),
                4.. => Some([parts[0], parts[1], parts[2], parts[3]]),
                _ => None,
            };
            if let Some(p) = pad {
                rich.get_or_insert_with(Default::default).padding_pt_x10 = Some(p);
            }
        }
        "padding-top" => {
            if let Some(p) = parse_pt_x10(raw_val) {
                let r = rich.get_or_insert_with(Default::default);
                let mut pad = r.padding_pt_x10.unwrap_or([0; 4]);
                pad[0] = p;
                r.padding_pt_x10 = Some(pad);
            }
        }
        "padding-right" => {
            if let Some(p) = parse_pt_x10(raw_val) {
                let r = rich.get_or_insert_with(Default::default);
                let mut pad = r.padding_pt_x10.unwrap_or([0; 4]);
                pad[1] = p;
                r.padding_pt_x10 = Some(pad);
            }
        }
        "padding-bottom" => {
            if let Some(p) = parse_pt_x10(raw_val) {
                let r = rich.get_or_insert_with(Default::default);
                let mut pad = r.padding_pt_x10.unwrap_or([0; 4]);
                pad[2] = p;
                r.padding_pt_x10 = Some(pad);
            }
        }
        "padding-left" => {
            if let Some(p) = parse_pt_x10(raw_val) {
                let r = rich.get_or_insert_with(Default::default);
                let mut pad = r.padding_pt_x10.unwrap_or([0; 4]);
                pad[3] = p;
                r.padding_pt_x10 = Some(pad);
            }
        }
        "box-shadow" => {
            if let Some(sh) = parse_shadow(raw_val) {
                rich.get_or_insert_with(Default::default).box_shadow = Some(sh);
            } else if let Some(r) = rich.as_deref_mut() {
                r.box_shadow = None;
            }
        }
        "text-shadow" => {
            if let Some(sh) = parse_shadow(raw_val) {
                rich.get_or_insert_with(Default::default).text_shadow = Some(sh);
            } else if let Some(r) = rich.as_deref_mut() {
                r.text_shadow = None;
            }
        }
        "font-family" => {
            let first = raw_val
                .split(',')
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches(|c| c == '"' || c == '\'');
            if !first.is_empty()
                && !first.eq_ignore_ascii_case("serif")
                && !first.eq_ignore_ascii_case("sans-serif")
                && !first.eq_ignore_ascii_case("monospace")
                && !first.eq_ignore_ascii_case("cursive")
                && !first.eq_ignore_ascii_case("fantasy")
                && !first.eq_ignore_ascii_case("inherit")
            {
                rich.get_or_insert_with(Default::default).font_family_custom =
                    Some(first.to_owned());
            }
        }
        "font-variant" | "font-variant-caps" => {
            if contains_ascii_ignore_case(raw_val, "all-small-caps") {
                rich.get_or_insert_with(Default::default).small_caps = Some(2);
            } else if contains_ascii_ignore_case(raw_val, "small-caps") {
                rich.get_or_insert_with(Default::default).small_caps = Some(1);
            } else if raw_val.eq_ignore_ascii_case("normal") {
                rich.get_or_insert_with(Default::default).small_caps = Some(0);
            }
        }
        "text-transform" => {
            let sid = if raw_val.eq_ignore_ascii_case("none") {
                Some(349)
            } else if raw_val.eq_ignore_ascii_case("uppercase") {
                Some(372)
            } else if raw_val.eq_ignore_ascii_case("lowercase") {
                Some(373)
            } else if raw_val.eq_ignore_ascii_case("capitalize") {
                Some(374)
            } else {
                None
            };
            if sid.is_some() {
                rich.get_or_insert_with(Default::default).text_transform_sid = sid;
            }
        }
        "letter-spacing" => {
            if raw_val.eq_ignore_ascii_case("normal") || raw_val == "0" {
                rich.get_or_insert_with(Default::default)
                    .letterspacing_milli_em = Some(0);
            } else if let Some(n) = strip_suffix_ascii_ignore_case(raw_val, "rem")
                .or_else(|| strip_suffix_ascii_ignore_case(raw_val, "em"))
            {
                if let Ok(v) = n.trim().parse::<f64>() {
                    rich.get_or_insert_with(Default::default)
                        .letterspacing_milli_em =
                        Some((v.clamp(-0.25, 1.5) * 1000.0).round() as i32);
                }
            } else if let Some(n) = strip_suffix_ascii_ignore_case(raw_val, "px")
                && let Ok(v) = n.trim().parse::<f64>()
            {
                rich.get_or_insert_with(Default::default)
                    .letterspacing_milli_em =
                    Some(((v / 16.0).clamp(-0.25, 1.5) * 1000.0).round() as i32);
            }
        }
        "hanging-punctuation" => {
            rich.get_or_insert_with(Default::default).hang_punctuation =
                Some(!raw_val.eq_ignore_ascii_case("none"));
        }
        "hyphens" | "-webkit-hyphens" | "adobe-hyphenate" => {
            if raw_val.eq_ignore_ascii_case("auto") {
                rich.get_or_insert_with(Default::default).hyphens = Some(true);
            } else if raw_val.eq_ignore_ascii_case("none") || raw_val.eq_ignore_ascii_case("manual")
            {
                rich.get_or_insert_with(Default::default).hyphens = Some(false);
            }
        }
        "font-variant-ligatures" => {
            rich.get_or_insert_with(Default::default).ligatures =
                Some(!contains_ascii_ignore_case(raw_val, "none"));
        }
        "font-kerning" => {
            rich.get_or_insert_with(Default::default).kerning =
                Some(!raw_val.eq_ignore_ascii_case("none"));
        }
        "page-break-before" | "break-before" => {
            if let Some(b) = parse_break_val(raw_val) {
                rich.get_or_insert_with(Default::default).break_before = Some(b);
            } else if let Some(r) = rich.as_deref_mut() {
                r.break_before = None;
            }
        }
        "page-break-after" | "break-after" => {
            if let Some(b) = parse_break_val(raw_val) {
                rich.get_or_insert_with(Default::default).break_after = Some(b);
            } else if let Some(r) = rich.as_deref_mut() {
                r.break_after = None;
            }
        }
        "page-break-inside" | "break-inside" => {
            if let Some(b) = parse_break_val(raw_val) {
                let r = rich.get_or_insert_with(Default::default);
                r.break_inside = Some(b);
                if b == 353 {
                    r.keep_lines_together = Some(true);
                }
            } else if let Some(r) = rich.as_deref_mut() {
                r.break_inside = None;
            }
        }
        "float" => {
            let sid = if raw_val.eq_ignore_ascii_case("left") {
                Some(59)
            } else if raw_val.eq_ignore_ascii_case("right") {
                Some(61)
            } else {
                None
            };
            if sid.is_some() {
                rich.get_or_insert_with(Default::default).float_sid = sid;
            } else if let Some(r) = rich.as_deref_mut() {
                r.float_sid = None;
            }
        }
        "clear" => {
            let sid = if raw_val.eq_ignore_ascii_case("left") {
                Some(59)
            } else if raw_val.eq_ignore_ascii_case("right") {
                Some(61)
            } else if raw_val.eq_ignore_ascii_case("both") {
                Some(421)
            } else {
                None
            };
            if sid.is_some() {
                rich.get_or_insert_with(Default::default).clear_sid = sid;
            } else if let Some(r) = rich.as_deref_mut() {
                r.clear_sid = None;
            }
        }
        "writing-mode" | "-epub-writing-mode" | "-webkit-writing-mode" => {
            let sid = if raw_val.eq_ignore_ascii_case("vertical-rl") {
                Some(559)
            } else if raw_val.eq_ignore_ascii_case("vertical-lr") {
                Some(558)
            } else if raw_val.eq_ignore_ascii_case("horizontal-tb") {
                Some(557)
            } else {
                None
            };
            if sid.is_some() {
                rich.get_or_insert_with(Default::default).writing_mode_sid = sid;
            }
        }
        "direction" => {
            let sid = if raw_val.eq_ignore_ascii_case("rtl") {
                Some(375)
            } else if raw_val.eq_ignore_ascii_case("ltr") {
                Some(376)
            } else {
                None
            };
            if sid.is_some() {
                rich.get_or_insert_with(Default::default).direction_sid = sid;
            }
        }
        "unicode-bidi" => {
            let sid = if raw_val.eq_ignore_ascii_case("embed") {
                Some(675)
            } else if raw_val.eq_ignore_ascii_case("isolate") {
                Some(676)
            } else if raw_val.eq_ignore_ascii_case("bidi-override")
                || raw_val.eq_ignore_ascii_case("override")
            {
                Some(677)
            } else if raw_val.eq_ignore_ascii_case("isolate-override") {
                Some(678)
            } else if raw_val.eq_ignore_ascii_case("plaintext") {
                Some(679)
            } else {
                None
            };
            if sid.is_some() {
                rich.get_or_insert_with(Default::default).bidi_unicode_sid = sid;
            }
        }
        "text-combine-upright" | "-epub-text-combine" | "-webkit-text-combine" => {
            rich.get_or_insert_with(Default::default)
                .text_combine_upright = Some(!raw_val.eq_ignore_ascii_case("none"));
        }
        "text-emphasis"
        | "text-emphasis-style"
        | "-epub-text-emphasis"
        | "-epub-text-emphasis-style"
        | "-webkit-text-emphasis"
        | "-webkit-text-emphasis-style" => {
            if let Some(s) = parse_emphasis_style(raw_val) {
                rich.get_or_insert_with(Default::default)
                    .text_emphasis_style_sid = Some(s);
            }
        }
        "text-emphasis-color" | "-epub-text-emphasis-color" | "-webkit-text-emphasis-color" => {
            if let Some(c) = parse_css_color_argb(raw_val) {
                rich.get_or_insert_with(Default::default)
                    .text_emphasis_color = Some(c);
            }
        }
        "border-collapse" => {
            rich.get_or_insert_with(Default::default).border_collapse =
                Some(raw_val.eq_ignore_ascii_case("collapse"));
        }
        "vertical-align" => {
            let sid = if raw_val.eq_ignore_ascii_case("top")
                || raw_val.eq_ignore_ascii_case("text-top")
            {
                Some(58)
            } else if raw_val.eq_ignore_ascii_case("middle") {
                Some(320)
            } else if raw_val.eq_ignore_ascii_case("bottom")
                || raw_val.eq_ignore_ascii_case("text-bottom")
            {
                Some(60)
            } else {
                None
            };
            if sid.is_some() {
                rich.get_or_insert_with(Default::default).vertical_align_sid = sid;
            }
        }
        "list-style-type" | "list-style" => {
            for tok in raw_val.split_whitespace() {
                if let Some(kind) = crate::kfx_extras::parse_css_list_style_type(tok) {
                    rich.get_or_insert_with(Default::default).list_style_type = Some(kind);
                }
                if let Some(pos) = crate::kfx_extras::parse_css_list_style_position(tok) {
                    rich.get_or_insert_with(Default::default)
                        .list_style_position_sid = Some(pos);
                }
            }
        }
        "list-style-position" => {
            if let Some(pos) = crate::kfx_extras::parse_css_list_style_position(raw_val) {
                rich.get_or_insert_with(Default::default)
                    .list_style_position_sid = Some(pos);
            } else if let Some(r) = rich.as_deref_mut() {
                r.list_style_position_sid = None;
            }
        }
        _ => {}
    }
}
