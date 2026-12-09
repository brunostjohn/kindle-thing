use super::*;
use kt_ion::IonValue;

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
fn parses_linear_conic_and_radial_gradients_and_rasterizes_jpegs() {
    let g = parse_css_gradient("linear-gradient(to bottom right, #eef0ff 0%, #335599 100%)")
        .expect("parsed linear gradient");
    assert_eq!(g.kind, GradientKind::Linear);
    assert!(!g.is_conic);
    assert_eq!(g.direction_sid, Some(813));
    assert_eq!(g.stops.len(), 2);
    let ion = gradient_to_ion(&g);
    assert_eq!(ion.field(109).and_then(IonValue::as_symbol), Some(820));
    assert!(ion.field(159).is_none());
    assert!(ion.field(146).is_none());
    assert_eq!(ion.field(806).and_then(IonValue::as_symbol), Some(813));
    let stops = ion.field(110).and_then(IonValue::as_list).unwrap();
    assert_eq!(stops.len(), 2);
    assert_eq!(
        stops[0].field(498).and_then(IonValue::as_i64),
        Some(0xFFEE_F0FF)
    );
    assert!(stops[0].field(70).is_none());
    assert_eq!(
        stops[1].field(498).and_then(IonValue::as_i64),
        Some(0xFF33_5599)
    );
    assert!(stops[1].field(70).is_none());

    let conic = parse_css_gradient("conic-gradient(45deg, #112233 0%, #abcdef 100%)")
        .expect("parsed conic gradient");
    assert_eq!(conic.kind, GradientKind::Conic);
    assert!(conic.is_conic);
    let conic_ion = gradient_to_ion(&conic);
    assert_eq!(
        conic_ion.field(109).and_then(IonValue::as_symbol),
        Some(819)
    );
    assert_eq!(
        conic_ion
            .field(805)
            .and_then(|a| a.field(306))
            .and_then(IonValue::as_symbol),
        Some(815)
    );

    let radial = parse_css_gradient("radial-gradient(circle, #fde047 0%, #ea580c 100%)")
        .expect("parsed radial gradient");
    assert_eq!(radial.kind, GradientKind::Radial);
    assert!(!radial.is_conic);
    assert_eq!(radial.stops.len(), 2);
    assert_eq!(radial.stops[0].color_argb, 0xFFFD_E047);
    assert_eq!(radial.stops[1].color_argb, 0xFFEA_580C);

    let linear3 =
        parse_css_gradient("linear-gradient(135deg, #1e3a8a 0%, #7c3aed 50%, #ec4899 100%)")
            .expect("parsed 3-stop linear gradient");
    assert_eq!(gradient_fallback_argb(&linear3), 0xFF7C_3AED);

    for grad in [&linear3, &g, &conic, &radial] {
        let jpg = rasterize_gradient_jpeg(grad, 256, 128).expect("rasterized JPEG");
        assert!(jpg.starts_with(&[0xFF, 0xD8]), "expected JPEG SOI");
        assert!(jpg.ends_with(&[0xFF, 0xD9]), "expected JPEG EOI");
        let dec = image::load_from_memory(&jpg)
            .expect("valid JPEG decode")
            .to_rgb8();
        assert_eq!(dec.dimensions(), (256, 128));
    }

    // Verify linear 135deg direction: top-left is close to #1e3a8a (blue), bottom-right to #ec4899 (pink)
    let lin_img = image::load_from_memory(&rasterize_gradient_jpeg(&linear3, 64, 64).unwrap())
        .unwrap()
        .to_rgb8();
    let tl = lin_img.get_pixel(1, 1).0;
    let br = lin_img.get_pixel(62, 62).0;
    assert!(tl[2] > tl[0], "top-left should be blue-dominant: {tl:?}");
    assert!(
        br[0] > br[1],
        "bottom-right should be pink-dominant: {br:?}"
    );

    // Verify radial gradient: center is yellow (#fde047), corner is orange (#ea580c)
    let rad_img = image::load_from_memory(&rasterize_gradient_jpeg(&radial, 64, 64).unwrap())
        .unwrap()
        .to_rgb8();
    let center = rad_img.get_pixel(32, 32).0;
    let corner = rad_img.get_pixel(0, 0).0;
    assert!(
        center[1] > corner[1] + 80,
        "radial center {center:?} should be much brighter yellow than corner {corner:?}"
    );

    // Verify native KFX `$263 gradient` mapping & Ion schema:
    assert_eq!(native_kfx_gradient_type(&g), Some((322, false)));
    assert_eq!(native_kfx_gradient_type(&linear3), Some((322, false)));
    assert_eq!(native_kfx_gradient_type(&radial), Some((327, false)));
    assert_eq!(native_kfx_gradient_type(&conic), None);
    let v_down = parse_css_gradient("linear-gradient(180deg, #111111, #eeeeee)").unwrap();
    assert_eq!(native_kfx_gradient_type(&v_down), Some((323, false)));
    let v_up = parse_css_gradient("linear-gradient(to top, #111111, #eeeeee)").unwrap();
    assert_eq!(native_kfx_gradient_type(&v_up), Some((323, true)));
    let h_left = parse_css_gradient("linear-gradient(270deg, #ff0000 20%, #0000ff 80%)").unwrap();
    assert_eq!(native_kfx_gradient_type(&h_left), Some((322, true)));
    let h_left_ion = native_gradient_to_ion(&h_left, 900).unwrap();
    assert_eq!(
        h_left_ion.field(177).and_then(IonValue::as_symbol),
        Some(900)
    );
    assert_eq!(
        h_left_ion.field(109).and_then(IonValue::as_symbol),
        Some(322)
    );
    let rev_stops = h_left_ion.field(110).and_then(IonValue::as_list).unwrap();
    assert_eq!(rev_stops.len(), 2);
    assert_eq!(
        rev_stops[0].field(70).and_then(IonValue::as_i64),
        Some(0xFF00_00FF)
    );
    assert_eq!(
        rev_stops[1].field(70).and_then(IonValue::as_i64),
        Some(0xFFFF_0000)
    );
    let alpha_g =
        parse_css_gradient("linear-gradient(to right, rgba(37, 99, 235, 0.5), #ffffff)").unwrap();
    let alpha_ion = native_gradient_to_ion(&alpha_g, 901).unwrap();
    let alpha_stops = alpha_ion.field(110).and_then(IonValue::as_list).unwrap();
    assert!(alpha_stops[0].field(72).is_some());
    assert!(alpha_stops[1].field(72).is_none());

    let mut tf = TextFlowExtras::default();
    parse_text_flow_css("text-decoration", "overline", &mut tf);
    parse_text_flow_css("white-space", "nowrap", &mut tf);
    parse_text_flow_css("word-break", "break-all", &mut tf);
    parse_text_flow_css("text-overflow", "ellipsis", &mut tf);
    parse_text_flow_css("line-break", "strict", &mut tf);
    let mut fields = Vec::new();
    append_text_flow_ion(&tf, &mut fields);
    assert!(fields.iter().any(|(k, _)| *k == 554));
    assert!(fields.iter().any(|(k, _)| *k == 45));
    assert!(
        fields.iter().all(|(k, _)| *k != 716 && *k != 715),
        "invalid symbols $715/$716 must never be emitted"
    );
    assert!(fields.iter().any(|(k, _)| *k == 569));
    assert!(fields.iter().any(|(k, _)| *k == 566));
    assert!(fields.iter().any(|(k, _)| *k == 780));

    // white-space: pre must NOT set white_space_nowrap
    let mut pre_tf = TextFlowExtras::default();
    parse_text_flow_css("white-space", "pre", &mut pre_tf);
    assert!(!pre_tf.white_space_nowrap);
}

#[test]
fn builds_illustrated_layout_full_bleed_templates_and_conditions() {
    let style = build_illustrated_template_style(800, 920);
    assert_eq!(style.field(173).and_then(IonValue::as_symbol), Some(800));
    assert_eq!(style.field(479).and_then(IonValue::as_symbol), Some(920));
    assert_eq!(style.field(484).and_then(IonValue::as_symbol), Some(487));
    for margin_sid in [639u32, 640, 641, 642] {
        assert_eq!(
            style.field(margin_sid),
            Some(&IonValue::dec_int(-100)),
            "outer illustrated style must bleed -100% on ${margin_sid}"
        );
    }

    let body_style = build_illustrated_body_style(801);
    assert_eq!(
        body_style.field(173).and_then(IonValue::as_symbol),
        Some(801)
    );
    assert!(body_style.field(52).is_some());
    for margin_sid in [639u32, 640, 641, 642] {
        assert_eq!(
            body_style.field(margin_sid),
            Some(&IonValue::dec_int(100)),
            "inner illustrated body style must restore +100% margin on ${margin_sid}"
        );
    }

    let cond = build_illustrated_range_condition(910);
    assert!(matches!(cond, IonValue::SExp(ref v) if v.len() == 3));
    let tpl = build_illustrated_full_bleed_template(1001, 1002, 800, 801, 900, Some(cond));
    assert!(tpl.field(171).is_some());
    assert_eq!(tpl.field(155).and_then(IonValue::as_i64), Some(1001));
    assert!(tpl.field(56).is_some());
    assert!(tpl.field(57).is_some());
    assert_eq!(tpl.field(156).and_then(IonValue::as_symbol), Some(324));
    assert_eq!(tpl.field(157).and_then(IonValue::as_symbol), Some(800));
    assert_eq!(tpl.field(159).and_then(IonValue::as_symbol), Some(270));
    assert!(tpl.field(645).is_some());
    let children = tpl.field(146).and_then(IonValue::as_list).unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(
        children[0].field(155).and_then(IonValue::as_i64),
        Some(1002)
    );
    assert_eq!(
        children[0].field(157).and_then(IonValue::as_symbol),
        Some(801)
    );
    assert_eq!(
        children[0].field(159).and_then(IonValue::as_symbol),
        Some(269)
    );
    assert_eq!(
        children[0].field(176).and_then(IonValue::as_symbol),
        Some(900)
    );
    for margin_sid in [639u32, 640, 641, 642] {
        assert!(
            children[0].field(margin_sid).is_none(),
            "user margins must live on $157 body_style, not inline on $269"
        );
    }

    let plain = build_plain_storyline_template(1000, 900, None);
    assert!(plain.field(171).is_none());
    assert_eq!(plain.field(155).and_then(IonValue::as_i64), Some(1000));
    assert_eq!(plain.field(176).and_then(IonValue::as_symbol), Some(900));
    assert_eq!(plain.field(159).and_then(IonValue::as_symbol), Some(269));

    let cond_feat = conditional_structure_feature_entry();
    assert_eq!(
        cond_feat.field(492).and_then(IonValue::as_str),
        Some("yj.conditional_structure")
    );
}
