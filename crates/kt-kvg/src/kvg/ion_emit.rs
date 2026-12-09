use super::{KvgDrawing, MathMlBlock};
use kt_ion::{IonValue, SID_NAME};

/// Serialize a `KvgDrawing` as an Amazon KFX `$272 kvg` Ion struct matching Kindle Previewer 3.107.0.
pub fn kvg_drawing_to_ion(
    eid: i64,
    drawing: &KvgDrawing,
    bundle_sid: u32,
    style_sid: Option<u32>,
) -> IonValue {
    let shape_list: Vec<IonValue> = drawing
        .shapes
        .iter()
        .map(|sh| {
            let mut fields = vec![
                (
                    249,
                    IonValue::Struct(vec![
                        (403, IonValue::Int(sh.path_index as i128)),
                        (SID_NAME, IonValue::Symbol(bundle_sid)),
                    ]),
                ),
                (
                    98,
                    IonValue::List(
                        sh.transform
                            .iter()
                            .map(|&v| IonValue::dec_from_f64(v))
                            .collect(),
                    ),
                ),
                (76, IonValue::dec_from_f64(sh.stroke_width)),
                (159, IonValue::Symbol(273)), // shape
            ];
            if let Some(fill) = sh.fill_color {
                fields.push((70, IonValue::Int(fill as i128)));
            }
            if let Some(op) = sh.fill_opacity {
                fields.push((72, IonValue::dec_from_f64(op)));
            }
            if sh.fill_rule_evenodd {
                fields.push((74, IonValue::Symbol(339))); // even_odd
            }
            if let Some(stroke) = sh.stroke_color {
                fields.push((75, IonValue::Int(stroke as i128)));
            }
            IonValue::Struct(fields)
        })
        .collect();

    let mut fields = vec![
        (155, IonValue::Int(eid as i128)),
        (
            66,
            IonValue::Int(drawing.view_width.round().max(1.0) as i128),
        ),
        (
            67,
            IonValue::Int(drawing.view_height.round().max(1.0) as i128),
        ),
        (
            56,
            IonValue::Struct(vec![
                (307, IonValue::dec_from_f64(drawing.width_em)),
                (306, IonValue::Symbol(308)), // em
            ]),
        ),
        (
            57,
            IonValue::Struct(vec![
                (307, IonValue::dec_from_f64(drawing.height_em)),
                (306, IonValue::Symbol(308)), // em
            ]),
        ),
        (250, IonValue::List(shape_list)),
        (
            686,
            IonValue::Symbol(if drawing.is_text_glyphs { 269 } else { 271 }),
        ),
        (159, IonValue::Symbol(272)), // kvg
    ];
    if let Some(st) = style_sid {
        fields.push((157, IonValue::Symbol(st)));
    }
    if !drawing.alt_text.is_empty() {
        fields.push((584, IonValue::String(drawing.alt_text.clone())));
    }
    if !drawing.is_text_glyphs && drawing.width_em >= 3.0 {
        fields.push((684, IonValue::Symbol(441))); // pan_zoom_viewer: enabled
    }
    IonValue::Struct(fields)
}

/// Emit official Amazon KFX MathML container matching Kindle Previewer 3.107.0:
/// `$270 ($615: $688 math, $684: $441 pan_zoom_viewer, $683 annotations: [alt_text, mathml])`
///   -> `$270 ($615: $689 mathsegment)`
///     -> `$272 kvg`
#[allow(clippy::too_many_arguments)]
pub fn mathml_to_ion(
    outer_eid: i64,
    seg_eid: i64,
    kvg_eid: i64,
    block: &MathMlBlock,
    bundle_sid: u32,
    alt_content_ref: IonValue,
    mathml_content_ref: IonValue,
    outer_style_sid: u32,
    kvg_style_sid: u32,
) -> IonValue {
    let kvg_node = kvg_drawing_to_ion(kvg_eid, &block.kvg_preview, bundle_sid, Some(kvg_style_sid));
    let seg_node = IonValue::Struct(vec![
        (155, IonValue::Int(seg_eid as i128)),
        (156, IonValue::Symbol(323)),
        (159, IonValue::Symbol(270)),
        (615, IonValue::Symbol(689)), // mathsegment
        (146, IonValue::List(vec![kvg_node])),
    ]);
    IonValue::Struct(vec![
        (155, IonValue::Int(outer_eid as i128)),
        (615, IonValue::Symbol(688)), // math
        (
            683,
            IonValue::List(vec![
                IonValue::Struct(vec![
                    (145, alt_content_ref),
                    (687, IonValue::Symbol(584)), // alt_text
                ]),
                IonValue::Struct(vec![
                    (145, mathml_content_ref),
                    (687, IonValue::Symbol(690)), // mathml
                ]),
            ]),
        ),
        (156, IonValue::Symbol(323)),
        (684, IonValue::Symbol(441)), // pan_zoom_viewer
        (157, IonValue::Symbol(outer_style_sid)),
        (159, IonValue::Symbol(270)),
        (146, IonValue::List(vec![seg_node])),
    ])
}
