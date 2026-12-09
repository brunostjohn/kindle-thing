use super::super::{
    math_chars::{MATH_VIEW_PAD, normalize_math_char},
    math_glyphs_ops_b::build_char_glyph_path,
    *,
};
use kt_ion::IonValue;

#[test]
fn compiles_mathml_to_kfx_math_and_kvg_ion() {
    let math = r#"<math display="block"><msup><mi>E</mi><mn>2</mn></msup><mo>=</mo><mfrac><mi>a</mi><mi>b</mi></mfrac><mo>+</mo><msqrt><mi>x</mi></msqrt></math>"#;
    let mut bundle = PathBundleBuilder::default();
    let block = compile_mathml_xml(math, &mut bundle).expect("compiled MathML");
    assert!(block.display_block);
    assert!(block.readable_alt.contains("E²"));
    assert!(block.readable_alt.contains("(a)/(b)"));
    assert!(block.readable_alt.contains("√(x)"));
    assert!(block.raw_mathml.contains("<mfrac>"));
    assert_eq!(block.kvg_preview.shapes.len(), 9);
    // Filled STIX Two Math glyphs use pure black fill (no stroke); structural rules/radicals use black stroke
    let mut filled_count = 0usize;
    let mut stroked_count = 0usize;
    for sh in &block.kvg_preview.shapes {
        if let Some(fill) = sh.fill_color {
            assert_eq!(fill, 0xFF00_0000);
            assert!(sh.stroke_color.is_none());
            filled_count += 1;
        } else {
            assert_eq!(sh.stroke_color, Some(0xFF00_0000));
            assert!(sh.stroke_width >= 0.85);
            stroked_count += 1;
        }
    }
    assert_eq!(filled_count, 7); // E, 2, =, a, b, +, x
    assert_eq!(stroked_count, 2); // fraction bar + radical surd
    // Single-char <mi>E</mi> uses native STIX italic outline (no synthetic skew); <mn>2</mn> is upright and scaled < 1.0
    assert_eq!(block.kvg_preview.shapes[0].transform[2], 0.0);
    assert_eq!(block.kvg_preview.shapes[1].transform[2], 0.0);
    assert!(block.kvg_preview.shapes[1].transform[0] < 1.0);
    assert!(block.kvg_preview.shapes[1].transform[5] < block.kvg_preview.shapes[0].transform[5]);
    // Exact aspect ratio preservation
    let em_ratio = block.kvg_preview.width_em / block.kvg_preview.height_em;
    let vb_ratio = block.kvg_preview.view_width / block.kvg_preview.view_height;
    assert!((em_ratio - vb_ratio).abs() < 1e-9);

    let ion = mathml_to_ion(
        2000,
        2001,
        2002,
        &block,
        901,
        IonValue::String("alt".into()),
        IonValue::String("mathml".into()),
        902,
        903,
    );
    assert_eq!(ion.field(615).and_then(IonValue::as_symbol), Some(688));
    assert_eq!(ion.field(684).and_then(IonValue::as_symbol), Some(441));
    assert!(ion.field(601).is_none());
    assert_eq!(
        ion.field(683)
            .and_then(IonValue::as_list)
            .map(<[IonValue]>::len),
        Some(2)
    );

    // Non-block <math> emitted via mathml_to_ion must also omit $601:$283 (render: inline)
    let inline_block =
        compile_mathml_xml("<math><mi>x</mi><mo>+</mo><mn>1</mn></math>", &mut bundle)
            .expect("compiled inline-display MathML");
    assert!(!inline_block.display_block);
    let inline_ion = mathml_to_ion(
        2010,
        2011,
        2012,
        &inline_block,
        901,
        IonValue::String("alt".into()),
        IonValue::String("mathml".into()),
        902,
        903,
    );
    assert!(inline_ion.field(601).is_none());

    // M3: fill-rule="evenodd" must emit $74: $339 (even_odd symbol), not Int(1)
    let mut svg_bundle = PathBundleBuilder::default();
    let svg = r##"<svg viewBox="0 0 100 100"><path d="M 0 0 L 10 0 L 10 10 Z" fill="#000" fill-rule="evenodd"/><path d="M 0 0 L 5 0 L 5 5 Z" fill="#000"/></svg>"##;
    let drawing = compile_svg_xml(svg, &mut svg_bundle).expect("compiled SVG");
    let kvg_ion = kvg_drawing_to_ion(3000, &drawing, 950, None);
    let shapes = kvg_ion.field(250).and_then(IonValue::as_list).unwrap();
    assert_eq!(shapes[0].field(74).and_then(IonValue::as_symbol), Some(339));
    assert!(shapes[1].field(74).is_none());
}

#[test]
fn deduplicates_mathml_canonical_glyph_paths_with_transforms_and_zero_alloc_colors() {
    let mut bundle = PathBundleBuilder::default();
    let math = r#"<math display="block"><msup><mi>a</mi><mn>2</mn></msup><mo>+</mo><msup><mi>b</mi><mn>2</mn></msup><mo>+</mo><msup><mi>a</mi><mn>2</mn></msup><mo>=</mo><mfrac><mrow><mi>a</mi><mo>+</mo><mi>b</mi></mrow><mn>2</mn></mfrac></math>"#;
    let b1 = compile_mathml_xml(math, &mut bundle).expect("first formula");
    let paths_after_1 = bundle.paths.len();
    // Repeated glyphs (`a`, `2`, `+`, `b`) share canonical path indices within the formula
    assert!(
        b1.kvg_preview.shapes.len() > paths_after_1,
        "expected intra-formula path reuse: {} shapes vs {} unique paths",
        b1.kvg_preview.shapes.len(),
        paths_after_1
    );
    // Distinct letters/digits/operators produce distinct vector paths (never tofu boxes)
    assert!(
        paths_after_1 >= 6,
        "expected distinct glyph outlines, got only {paths_after_1}"
    );
    // Second formula reuses the exact same canonical paths (zero path growth!)
    let b2 = compile_mathml_xml(math, &mut bundle).expect("second formula");
    assert_eq!(bundle.paths.len(), paths_after_1);
    assert_eq!(b1.kvg_preview.shapes[0].transform[4], MATH_VIEW_PAD);
    assert!(b2.kvg_preview.shapes[1].transform[4] > MATH_VIEW_PAD);

    // Zero-alloc parse_svg_color checks
    assert_eq!(parse_svg_color("  CRIMSON "), Some(Some(0xFFDC_143C)));
    assert_eq!(
        parse_svg_color("RGB(100%, 0%, 50%)"),
        Some(Some(0xFFFF_007F))
    );
    assert_eq!(
        parse_svg_color("RGBA(10, 20, 30, 0.5)"),
        Some(Some(0x800A_141E))
    );
    assert_eq!(parse_svg_color("None"), Some(None));
    assert_eq!(parse_svg_color("CurrentColor"), Some(Some(0xFF00_0000)));
}

/// Compute the transformed vertical Y bounds `(min_y, max_y)` of a shape in viewBox space.
fn shape_y_bounds(shape: &KvgShape, path: &KvgPath) -> (f64, f64) {
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let [a, b, c, d, _e, f] = shape.transform;
    let _ = (a, c);
    let mut i = 0usize;
    let data = &path.0;
    let mut visit = |lx: f64, ly: f64| {
        let y = b * lx + d * ly + f;
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    };
    while i < data.len() {
        match data[i] as i32 {
            0 | 1 => {
                visit(data[i + 1], data[i + 2]);
                i += 3;
            }
            2 => {
                visit(data[i + 1], data[i + 2]);
                visit(data[i + 3], data[i + 4]);
                i += 5;
            }
            3 => {
                visit(data[i + 1], data[i + 2]);
                visit(data[i + 3], data[i + 4]);
                visit(data[i + 5], data[i + 6]);
                i += 7;
            }
            4 => i += 1,
            _ => break,
        }
    }
    (min_y, max_y)
}

#[test]
fn typesets_book32_fourier_equation_in_true_2d_with_distinct_glyphs_and_dedup() {
    let eq = r#"<math display="block"><mrow><mi>F</mi><mo>(</mo><mi>ω</mi><mo>)</mo><mo>=</mo><mfrac><msqrt><msup><mi>a</mi><mn>2</mn></msup><mo>+</mo><msup><mi>b</mi><mn>2</mn></msup></msqrt><mrow><mn>2</mn><mi>π</mi><mi>i</mi></mrow></mfrac></mrow></math>"#;
    let mut bundle = PathBundleBuilder::default();
    let block = compile_mathml_xml(eq, &mut bundle).expect("compiled Book 32 equation");
    let drawing = &block.kvg_preview;

    // 15 placed shapes: F, (, ω, ), =, Radical, a, 2, +, b, 2, FracBar, 2, π, i
    assert_eq!(drawing.shapes.len(), 15);
    // 13 unique canonical paths (`2` appears 3 times and is deduplicated to 1 path!)
    let paths_after_first = bundle.paths.len();
    assert_eq!(paths_after_first, 13);

    // Identify shapes in emission order
    let sh_f = &drawing.shapes[0];
    let sh_lparen = &drawing.shapes[1];
    let sh_omega = &drawing.shapes[2];
    let sh_rparen = &drawing.shapes[3];
    let sh_eq = &drawing.shapes[4];
    let sh_rad = &drawing.shapes[5];
    let sh_a = &drawing.shapes[6];
    let sh_sup_2a = &drawing.shapes[7];
    let sh_plus = &drawing.shapes[8];
    let sh_b = &drawing.shapes[9];
    let sh_sup_2b = &drawing.shapes[10];
    let sh_bar = &drawing.shapes[11];
    let sh_den_2 = &drawing.shapes[12];
    let sh_pi = &drawing.shapes[13];
    let sh_i = &drawing.shapes[14];

    // Distinct glyph paths exist for every unique symbol + radical + fraction bar
    let unique_ids: std::collections::HashSet<usize> = [
        sh_f, sh_lparen, sh_omega, sh_rparen, sh_eq, sh_rad, sh_a, sh_sup_2a, sh_plus, sh_b,
        sh_bar, sh_pi, sh_i,
    ]
    .iter()
    .map(|s| s.path_index)
    .collect();
    assert_eq!(unique_ids.len(), 13);

    // Path deduplication: all three occurrences of `2` share the exact same canonical path!
    assert_eq!(sh_sup_2a.path_index, sh_sup_2b.path_index);
    assert_eq!(sh_sup_2a.path_index, sh_den_2.path_index);

    // Single-char Latin/Greek `<mi>` tokens use genuine STIX Two Math filled italic outlines
    // (no synthetic skew needed; filled black with distinct path from upright variants)
    for italic_sh in [sh_f, sh_omega, sh_a, sh_b, sh_pi, sh_i] {
        assert_eq!(italic_sh.fill_color, Some(0xFF00_0000));
        assert!(italic_sh.stroke_color.is_none());
        assert_eq!(italic_sh.transform[2], 0.0);
    }
    for upright_sh in [sh_lparen, sh_rparen, sh_eq, sh_sup_2a, sh_plus, sh_den_2] {
        assert_eq!(upright_sh.fill_color, Some(0xFF00_0000));
        assert_eq!(upright_sh.transform[2], 0.0);
    }

    // <mfrac>: numerator shapes sit STRICTLY ABOVE fraction bar, denominator STRICTLY BELOW
    let (bar_min_y, bar_max_y) = shape_y_bounds(sh_bar, &bundle.paths[sh_bar.path_index]);
    assert!(
        (bar_min_y - bar_max_y).abs() < 1e-6,
        "fraction bar must be horizontal"
    );
    let bar_y = bar_min_y;
    for (label, num_sh) in [
        ("radical", sh_rad),
        ("a", sh_a),
        ("2a", sh_sup_2a),
        ("+", sh_plus),
        ("b", sh_b),
        ("2b", sh_sup_2b),
    ] {
        let (_min_y, max_y) = shape_y_bounds(num_sh, &bundle.paths[num_sh.path_index]);
        assert!(
            max_y < bar_y - 1.0,
            "numerator shape `{label}` bottom ({max_y}) must be strictly above fraction bar ({bar_y})"
        );
    }
    for (label, den_sh) in [("2", sh_den_2), ("π", sh_pi), ("i", sh_i)] {
        let (min_y, _max_y) = shape_y_bounds(den_sh, &bundle.paths[den_sh.path_index]);
        assert!(
            min_y > bar_y + 1.0,
            "denominator shape `{label}` top ({min_y}) must be strictly below fraction bar ({bar_y})"
        );
    }

    // <msup>: superscript `2`s sit higher (smaller Y) than bases `a` and `b`, scaled < 1.0
    assert!(sh_sup_2a.transform[0] < 1.0 && sh_sup_2a.transform[0] > 0.5);
    assert!(sh_sup_2b.transform[0] < 1.0 && sh_sup_2b.transform[0] > 0.5);
    assert!(sh_sup_2a.transform[5] < sh_a.transform[5] - 4.0);
    assert!(sh_sup_2b.transform[5] < sh_b.transform[5] - 4.0);

    // Exact aspect ratio preservation: width_em / height_em == view_width / view_height
    let em_ratio = drawing.width_em / drawing.height_em;
    let vb_ratio = drawing.view_width / drawing.view_height;
    assert!(
        (em_ratio - vb_ratio).abs() < 1e-9,
        "aspect ratio mismatch: em_ratio={em_ratio} vs vb_ratio={vb_ratio}"
    );

    // Recompiling the same equation + another equation reusing `+`, `=`, `2`, `a` deduplicates paths
    let _block2 = compile_mathml_xml(eq, &mut bundle).expect("second compile");
    assert_eq!(bundle.paths.len(), paths_after_first);

    let eq2 =
        r#"<math><msup><mi>a</mi><mn>2</mn></msup><mo>+</mo><mi>a</mi><mo>=</mo><mn>2</mn></math>"#;
    let _block3 = compile_mathml_xml(eq2, &mut bundle).expect("third compile");
    assert_eq!(
        bundle.paths.len(),
        paths_after_first,
        "shared glyphs across formulas must not add duplicate paths"
    );
}

#[test]
fn lays_out_complex_2d_mathml_constructs_and_full_glyph_library() {
    // 1. Verify full glyph library coverage: every required character builds a non-empty,
    //    finite path and none collapse into an identical fallback rectangle.
    let required_chars = concat!(
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
        "abcdefghijklmnopqrstuvwxyz",
        "0123456789",
        "αβγδεζηθικλμνξοπρςστυφϕχψω",
        "ΓΔΘΛΞΠΣΦΨΩ",
        "+-−×·⋅÷=≠≈≡<>≤≥±∓∞∂∇∑∏∫∮√()[]{}|‖/\\,.:;!?′'″°",
        "→←↔⇒⇔∈∉⊂⊃⊆⊇∪∩∀∃¬∧∨⊥∥∠∝~^_*"
    );
    for ch in required_chars.chars() {
        let norm = normalize_math_char(ch);
        let path = build_char_glyph_path(norm.ch);
        assert!(
            !path.is_empty(),
            "empty glyph path for '{ch}' (norm '{}')",
            norm.ch
        );
        assert!(
            path.0.iter().all(|v| v.is_finite()),
            "non-finite coord in glyph '{ch}'"
        );
    }
    // Distinctness check across all 26 uppercase, 26 lowercase, 10 digits, and lowercase Greek
    let mut seen = std::collections::HashSet::new();
    for ch in "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789αβγδεζηθικλμνξπρςστυφϕχψωΓΔΘΛΞΠΣΦΨΩ"
        .chars()
    {
        let p = build_char_glyph_path(ch);
        let key: Vec<u64> = p.0.iter().map(|v| v.to_bits()).collect();
        assert!(seen.insert(key), "unexpected duplicate glyph outline for '{ch}'");
    }

    // 2. Test <munderover>, <msubsup>, <mroot>, <mover>, <munder>, <mfenced>, <mtable>,
    //    auto-stretching delimiters, <semantics>/<annotation>, and Math Alphanumeric Unicode
    let complex = r#"
        <math display="block">
            <semantics>
                <mrow>
                    <munderover>
                        <mo>∑</mo>
                        <mrow><mi>i</mi><mo>=</mo><mn>1</mn></mrow>
                        <mi>n</mi>
                    </munderover>
                    <msubsup><mi>𝑥</mi><mi>i</mi><mn>2</mn></msubsup>
                    <mo>=</mo>
                    <mroot><mi>y</mi><mn>3</mn></mroot>
                    <mo>+</mo>
                    <mover><mi>x</mi><mo>¯</mo></mover>
                    <mo>+</mo>
                    <munder><mi>lim</mi><mrow><mi>t</mi><mo>→</mo><mn>0</mn></mrow></munder>
                    <mo>(</mo>
                    <mfrac><mi>α</mi><mi>β</mi></mfrac>
                    <mo>)</mo>
                    <mfenced open="[" close="]">
                        <mtable>
                            <mtr><mtd><mn>1</mn></mtd><mtd><mn>0</mn></mtd></mtr>
                            <mtr><mtd><mn>0</mn></mtd><mtd><mn>1</mn></mtd></mtr>
                        </mtable>
                    </mfenced>
                </mrow>
                <annotation encoding="application/x-tex">\sum_{i=1}^n x_i^2</annotation>
            </semantics>
        </math>
    "#;
    let mut bundle = PathBundleBuilder::default();
    let block = compile_mathml_xml(complex, &mut bundle).expect("compiled complex MathML");
    let drawing = &block.kvg_preview;
    assert!(drawing.shapes.len() >= 20);
    // Aspect ratio holds even if clamped to 26em max width
    let em_ratio = drawing.width_em / drawing.height_em;
    let vb_ratio = drawing.view_width / drawing.view_height;
    assert!((em_ratio - vb_ratio).abs() < 1e-9);
    assert!(drawing.width_em <= 26.0 + 1e-9);
    assert!(drawing.height_em <= 12.0 + 1e-9);

    // 3. Verify very wide equation clamps width_em to 26.0 while preserving exact aspect ratio
    let mut wide_xml = String::from("<math display=\"block\"><mrow>");
    for i in 0..40 {
        if i > 0 {
            wide_xml.push_str("<mo>+</mo>");
        }
        wide_xml.push_str("<msub><mi>x</mi><mn>1</mn></msub>");
    }
    wide_xml.push_str("</mrow></math>");
    let wide_block = compile_mathml_xml(&wide_xml, &mut bundle).expect("compiled wide MathML");
    let wd = &wide_block.kvg_preview;
    assert!((wd.width_em - 26.0).abs() < 1e-9);
    assert!(((wd.width_em / wd.height_em) - (wd.view_width / wd.view_height)).abs() < 1e-9);
}

#[test]
fn canonicalizes_single_rect_math_glyphs_to_top_left_clockwise_for_krf4() {
    for ch in ['−', '-', '_', '|'] {
        let (glyph, _) = crate::kvg_math_font::lookup_math_glyph(ch, false).expect("STIX glyph");
        let p = glyph.to_kvg_path();
        assert_eq!(
            p.0.len(),
            13,
            "expected 4-vertex closed rect for {ch:?}, got len {}",
            p.0.len()
        );
        let (x0, y0) = (p.0[1], p.0[2]);
        let (x1, y1) = (p.0[4], p.0[5]);
        let (x2, y2) = (p.0[7], p.0[8]);
        let (x3, y3) = (p.0[10], p.0[11]);
        assert!(
            x1 > x0 && (y1 - y0).abs() < 1e-6,
            "{ch:?} must start at top-left going right: ({x0},{y0})->({x1},{y1})"
        );
        assert!(
            (x2 - x1).abs() < 1e-6 && y2 > y1,
            "{ch:?} must go down on right edge"
        );
        assert!(
            (x3 - x0).abs() < 1e-6 && (y3 - y2).abs() < 1e-6,
            "{ch:?} must close at bottom-left"
        );
    }
}
