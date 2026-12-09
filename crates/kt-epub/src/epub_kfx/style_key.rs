use crate::epub_rich::RichCssProps;
use crate::kfx_extras::{append_text_flow_ion, gradient_fallback_argb};
use kt_ion::IonValue;
use rustc_hash::FxHashMap;

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct StyleKey {
    pub(super) font_family_mono: bool,
    pub(super) italic: bool,
    pub(super) bold: u8, // 0 = none, 1 = heading ($361), 2 = strong ($362)
    pub(super) underline: bool,
    pub(super) strikethrough: bool,
    pub(super) baseline: u8, // 0 = none, 1 = super ($370), 2 = sub ($371)
    pub(super) align: u8, // 0 = none, 1 = left ($59), 2 = right ($61), 3 = center ($320), 4 = justify ($321)
    pub(super) font_size_milli: i32, // rem * 1000 (0 = omit, 1000 = 1.0rem)
    pub(super) line_height_milli: i32, // lh * 1000 (0 = omit, 1000 = 1.0lh)
    pub(super) text_indent_milli: Option<i32>, // em * 1000
    pub(super) margin_top_milli: i32, // lh * 1000
    pub(super) margin_bottom_milli: i32, // lh * 1000
    pub(super) margin_left_pct_x10: i32, // % * 10
    pub(super) margin_right_pct_x10: i32, // % * 10
    pub(super) width_pct: i32, // 0 = omit, 100 = 100%
    pub(super) keep_with_next: bool,
    pub(super) colspan: u16,
    pub(super) rowspan: u16,
    pub(super) first_line_small_caps: bool,
    pub(super) is_inline: bool,
    pub(super) rich: Option<Box<RichCssProps>>,
}

impl StyleKey {
    #[inline]
    pub(super) fn rich_mut(&mut self) -> &mut RichCssProps {
        self.rich.get_or_insert_with(Default::default)
    }

    pub(super) fn is_empty_inline(&self) -> bool {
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

    pub(super) fn has_advanced_box_style(&self) -> bool {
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

    pub(super) fn to_ion(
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
            emit_rich_borders_and_box(r, self.is_inline, res_sid_map, &mut fields);
        }
        // Table cell spans & alignment
        if self.colspan > 1 {
            fields.push((148, IonValue::Int(self.colspan as i128)));
        }
        if self.rowspan > 1 {
            fields.push((149, IonValue::Int(self.rowspan as i128)));
        }
        if let Some(r) = rich {
            emit_rich_shadows_and_caps(r, &mut fields);
        }
        // First-line styling ($622/$623)
        if self.first_line_small_caps {
            fields.push((
                622,
                IonValue::Struct(vec![(623, IonValue::Int(1)), (583, IonValue::Symbol(369))]),
            ));
        }
        if let Some(r) = rich {
            emit_rich_writing_and_flow(r, &mut fields);
        }
        if self.keep_with_next {
            fields.push((761, IonValue::List(vec![IonValue::Symbol(760)])));
        }
        fields.push((173, IonValue::Symbol(self_sid)));
        IonValue::Struct(fields)
    }
}

fn measure_pt_x10(p: u16) -> IonValue {
    IonValue::Struct(vec![
        (307, IonValue::dec_from_f64(p as f64 / 10.0)),
        (306, IonValue::Symbol(318)),
    ])
}

fn measure_signed_pt_x10(p: i16) -> IonValue {
    IonValue::Struct(vec![
        (307, IonValue::dec_from_f64(p as f64 / 10.0)),
        (306, IonValue::Symbol(318)),
    ])
}

fn emit_rich_borders_and_box(
    r: &RichCssProps,
    is_inline: bool,
    res_sid_map: &FxHashMap<String, u32>,
    fields: &mut Vec<(u32, IonValue)>,
) {
    // Borders ($83/$88/$93 all-sides + per-side $84-$97)
    if let Some(b) = r.border_all {
        if let Some(c) = b.color {
            fields.push((83, IonValue::Int(c as i128)));
        }
        if b.style_sid != 0 {
            fields.push((88, IonValue::Symbol(b.style_sid)));
        }
        if b.width_pt_x10 > 0 {
            fields.push((93, measure_pt_x10(b.width_pt_x10)));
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
                fields.push((w_sid, measure_pt_x10(b.width_pt_x10)));
            }
        }
    }
    let has_bg_image = !is_inline
        && r.bg_image_res
            .as_ref()
            .is_some_and(|bg_res| res_sid_map.contains_key(bg_res));
    if !has_bg_image
        && let Some(rad) = r.border_radius_pt_x10
        && rad > 0
    {
        for sid in [459u32, 460, 461, 462] {
            fields.push((sid, measure_pt_x10(rad)));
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

fn emit_rich_shadows_and_caps(r: &RichCssProps, fields: &mut Vec<(u32, IonValue)>) {
    if let Some(va) = r.vertical_align_sid {
        fields.push((633, IonValue::Symbol(va)));
    }
    // Shadows ($496 shadows / $497 text_shadows) — single IonValue::Struct matching KP3 3.107.0
    if let Some(sh) = r.box_shadow {
        fields.push((
            496,
            IonValue::Struct(vec![
                (498, IonValue::Int(sh.color as i128)),
                (499, measure_signed_pt_x10(sh.offset_x_pt_x10)),
                (500, measure_signed_pt_x10(sh.offset_y_pt_x10)),
                (501, measure_pt_x10(sh.blur_pt_x10)),
            ]),
        ));
    }
    if let Some(sh) = r.text_shadow {
        fields.push((
            497,
            IonValue::Struct(vec![
                (498, IonValue::Int(sh.color as i128)),
                (499, measure_signed_pt_x10(sh.offset_x_pt_x10)),
                (500, measure_signed_pt_x10(sh.offset_y_pt_x10)),
                (501, measure_pt_x10(sh.blur_pt_x10)),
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

fn emit_rich_writing_and_flow(r: &RichCssProps, fields: &mut Vec<(u32, IonValue)>) {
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
    append_text_flow_ion(&r.text_flow, fields);
}
