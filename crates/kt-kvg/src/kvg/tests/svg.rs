use super::super::*;
use kt_ion::IonValue;

#[test]
fn compiles_svg_primitives_paths_arcs_and_transforms_to_kvg() {
    let svg = r##"
        <svg viewBox="0 0 200 120" width="200" height="120" aria-label="Vector Diagram">
            <g transform="translate(10, 5) scale(2)" fill="#224488" stroke="crimson" stroke-width="2">
                <rect x="2" y="2" width="30" height="20" rx="4"/>
                <circle cx="50" cy="20" r="10"/>
                <ellipse cx="80" cy="20" rx="12" ry="6"/>
                <line x1="0" y1="0" x2="15" y2="15"/>
                <polyline points="0,30 10,40 20,30"/>
                <polygon points="30,30 40,40 30,50"/>
                <path d="M 10 10 L 30 10 H 40 V 25 Q 45 30 35 35 T 20 35 C 15 35 10 30 10 25 S 5 15 10 10 A 8 8 0 0 1 18 18 Z"/>
            </g>
        </svg>
    "##;
    let mut bundle = PathBundleBuilder::default();
    let drawing = compile_svg_xml(svg, &mut bundle).expect("compiled SVG");
    assert_eq!(drawing.alt_text, "Vector Diagram");
    assert_eq!(drawing.shapes.len(), 7);
    assert_eq!(bundle.paths.len(), 7);
    assert_eq!(drawing.shapes[0].fill_color, Some(0xFF22_4488));
    assert_eq!(drawing.shapes[0].stroke_color, Some(0xFFDC_143C));
    assert_eq!(drawing.shapes[0].transform, [2.0, 0.0, 0.0, 2.0, 10.0, 5.0]);

    let ion = kvg_drawing_to_ion(1001, &drawing, 900, None);
    assert_eq!(ion.field(159).and_then(IonValue::as_symbol), Some(272));
    assert_eq!(ion.field(686).and_then(IonValue::as_symbol), Some(271));
    assert_eq!(
        ion.field(250)
            .and_then(IonValue::as_list)
            .map(<[IonValue]>::len),
        Some(7)
    );

    let pb_ion = bundle.to_ion(900);
    assert_eq!(
        pb_ion
            .field(693)
            .and_then(IonValue::as_list)
            .map(<[IonValue]>::len),
        Some(7)
    );
}

#[test]
fn rejects_non_ascii_hex_colors_and_empty_mathml_without_panicking() {
    // 3-byte UTF-8 chars (`—`, `あ`) previously triggered a panic slicing `&hex[0..1]`
    assert_eq!(parse_svg_color("#—"), None);
    assert_eq!(parse_svg_color("#あ"), None);
    assert_eq!(parse_svg_color("#——"), None);
    assert_eq!(parse_svg_color("#f0a"), Some(Some(0xFFFF_00AA)));

    let mut bundle = PathBundleBuilder::default();
    assert!(compile_mathml_xml("<math>   </math>", &mut bundle).is_none());
    assert!(compile_mathml_xml("<math><mspace/></math>", &mut bundle).is_none());
}

#[test]
fn decomposes_svg_linear_and_radial_gradients_into_interpolated_kvg_shapes() {
    // Inline SVG matching Book 32 Figure 2.1: rounded rect filled with a multi-stop linearGradient
    // plus a stroke border, and a circle filled with a radialGradient using style="stop-color:..."
    let svg = r##"
        <svg viewBox="0 0 320 180" width="320" height="180" aria-label="Figure 2.1">
            <defs>
                <linearGradient id="g" x1="0%" y1="0%" x2="100%" y2="100%">
                    <stop offset="0%" stop-color="#1d4ed8"/>
                    <stop offset="50%" style="stop-color:#9333ea;stop-opacity:1"/>
                    <stop offset="100%" stop-color="#f97316"/>
                </linearGradient>
                <radialGradient id="rg" cx="50%" cy="50%" r="50%">
                    <stop offset="0%" style="stop-color:#fef08a;stop-opacity:1"/>
                    <stop offset="100%" stop-color="#dc2626" stop-opacity="0.85"/>
                </radialGradient>
            </defs>
            <rect x="12" y="16" width="180" height="110" rx="12" fill="url(#g)" stroke="#111827" stroke-width="2"/>
            <circle cx="255" cy="71" r="45" fill="url(#rg)"/>
        </svg>
    "##;

    let mut bundle = PathBundleBuilder::default();
    let drawing = compile_svg_xml(svg, &mut bundle).expect("compiled gradient SVG");
    assert_eq!(drawing.alt_text, "Figure 2.1");

    // Linear gradient rect emits ~32 clipped strips + 1 stroke-only overlay on top,
    // and radial gradient circle emits 20 concentric scaled rings sharing 1 canonical path.
    let stroke_overlays: Vec<&KvgShape> = drawing
        .shapes
        .iter()
        .filter(|s| s.fill_color.is_none() && s.stroke_color == Some(0xFF11_1827))
        .collect();
    assert_eq!(
        stroke_overlays.len(),
        1,
        "expected 1 stroke overlay on top of linear gradient"
    );

    let stroke_idx = drawing
        .shapes
        .iter()
        .position(|s| s.fill_color.is_none() && s.stroke_color == Some(0xFF11_1827))
        .unwrap();
    let linear_strips = &drawing.shapes[..stroke_idx];
    assert!(
        linear_strips.len() >= 28,
        "expected >= 28 clipped linear gradient strips, got {}",
        linear_strips.len()
    );
    let linear_colors: std::collections::HashSet<u32> =
        linear_strips.iter().filter_map(|s| s.fill_color).collect();
    assert!(
        linear_colors.len() >= 16,
        "expected >= 16 distinct interpolated linear gradient fill colors, got {}",
        linear_colors.len()
    );
    // Verify gradient progression starts near blue (#1d4ed8) and ends near orange (#f97316)
    let first_rgb = linear_strips.first().unwrap().fill_color.unwrap();
    let last_rgb = linear_strips.last().unwrap().fill_color.unwrap();
    assert!(
        (first_rgb & 0xFF) > ((first_rgb >> 16) & 0xFF),
        "start should be blue-dominant"
    );
    assert!(
        ((last_rgb >> 16) & 0xFF) > (last_rgb & 0xFF),
        "end should be orange/red-dominant"
    );

    // Radial gradient emits 20 concentric shapes sharing 1 canonical circle path in path_bundle
    let radial_rings = &drawing.shapes[stroke_idx + 1..];
    assert_eq!(radial_rings.len(), 20);
    let radial_path_ids: std::collections::HashSet<usize> =
        radial_rings.iter().map(|s| s.path_index).collect();
    assert_eq!(
        radial_path_ids.len(),
        1,
        "radial rings must share 1 deduplicated path"
    );
    let radial_colors: std::collections::HashSet<u32> =
        radial_rings.iter().filter_map(|s| s.fill_color).collect();
    assert!(
        radial_colors.len() >= 16,
        "expected >= 16 distinct interpolated radial gradient colors, got {}",
        radial_colors.len()
    );
    // Outer radial ring carries stop-opacity 0.85 while inner ring is opaque
    assert!(radial_rings.first().unwrap().fill_opacity.is_some());
    assert!(radial_rings.last().unwrap().fill_opacity.is_none());

    // Serializes cleanly to valid KVG `$272` Ion with deduplicated `$692` path_bundle
    let ion = kvg_drawing_to_ion(4000, &drawing, 960, None);
    assert_eq!(ion.field(159).and_then(IonValue::as_symbol), Some(272));
    assert_eq!(
        ion.field(250)
            .and_then(IonValue::as_list)
            .map(<[IonValue]>::len),
        Some(drawing.shapes.len())
    );

    // Also test userSpaceOnUse + gradientTransform + <path> + href inheritance
    let svg_user = r##"
        <svg viewBox="0 0 200 100" width="200" height="100">
            <defs>
                <linearGradient id="base">
                    <stop offset="0" stop-color="#000000"/>
                    <stop offset="1" stop-color="#ffffff"/>
                </linearGradient>
                <linearGradient id="derived" href="#base" gradientUnits="userSpaceOnUse" x1="20" y1="0" x2="180" y2="0" gradientTransform="rotate(15 100 50)"/>
            </defs>
            <path d="M 10 10 L 190 10 L 170 90 L 30 90 Z" fill="url(#derived)"/>
        </svg>
    "##;
    let mut bundle2 = PathBundleBuilder::default();
    let d2 = compile_svg_xml(svg_user, &mut bundle2).expect("compiled userSpaceOnUse gradient");
    let colors2: std::collections::HashSet<u32> =
        d2.shapes.iter().filter_map(|s| s.fill_color).collect();
    assert!(colors2.len() >= 16);
}
