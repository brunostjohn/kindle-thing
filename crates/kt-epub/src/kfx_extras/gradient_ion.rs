use super::gradients::{CssGradient, GradientKind};
use kt_ion::{IonValue, SID_VERSION};

/// Map a CSS gradient to Amazon's native KFX `$263 gradient` `$109 gradient_type` symbol
/// supported by Kindle `libYJR` `SkiaGradient` (`$322 horizontal`, `$323 vertical`, `$327 radial`),
/// plus whether stops must be reversed (for right-to-left or bottom-to-top CSS directions).
/// Returns `None` for `conic-gradient` (which has no native `SkiaGradient` mode and must keep
/// the raster `$479 background_image` fallback).
pub fn native_kfx_gradient_type(grad: &CssGradient) -> Option<(u32, bool)> {
    if grad.stops.len() < 2 {
        return None;
    }
    match grad.kind {
        GradientKind::Conic => None,
        GradientKind::Radial => Some((327, false)), // $327 radial
        GradientKind::Linear => {
            if grad.is_conic {
                return None;
            }
            let deg = grad
                .angle_deg
                .map(|d| d as f64)
                .or_else(|| {
                    grad.direction_sid.map(|sid| match sid {
                        809 => 0.0,   // to top
                        811 => 45.0,  // to top right
                        807 => 90.0,  // to right
                        813 => 135.0, // to bottom right
                        810 => 180.0, // to bottom
                        814 => 225.0, // to bottom left
                        808 => 270.0, // to left
                        812 => 315.0, // to top left
                        _ => 180.0,
                    })
                })
                .unwrap_or(180.0);
            let rad = deg.to_radians();
            let vx = rad.sin();
            let vy = -rad.cos();
            // Favor `$322 horizontal` for horizontal & 45°/135° diagonal gradients (landscape cards)
            // and `$323 vertical` for vertical-dominant directions.
            if vx.abs() + 1e-6 >= vy.abs() {
                Some((322, vx < 0.0)) // $322 horizontal (left->right; reverse if pointing left)
            } else {
                Some((323, vy < 0.0)) // $323 vertical (top->bottom; reverse if pointing up)
            }
        }
    }
}

/// Serialize a CSS linear or radial gradient into a native KFX `$263 gradient` entity payload:
/// `{ $177 gradient_name: grad_sid, $109 gradient_type: $322|$323|$327, $110 gradient_stops: [
///     { $111 gradient_stop: Decimal(0.0..=1.0), $70 fill_color: Int(argb), [$72 fill_opacity: Decimal] }, ...
/// ] }` matching Amazon `libYJSDK` `GradientParserHandler` / `Gradient::getStops` and `libYJR`
/// `SkiaGradient`, which natively clips to `$459..$462 border_radius_*` alongside borders & `$496`.
pub fn native_gradient_to_ion(grad: &CssGradient, grad_sid: u32) -> Option<IonValue> {
    let (grad_type_sid, reverse) = native_kfx_gradient_type(grad)?;
    let n = grad.stops.len();
    let mut positions: Vec<Option<f64>> = grad
        .stops
        .iter()
        .map(|s| s.position_pct.map(|p| (p as f64 / 100.0).clamp(0.0, 1.0)))
        .collect();
    if positions[0].is_none() {
        positions[0] = Some(0.0);
    }
    if n > 1 && positions[n - 1].is_none() {
        positions[n - 1] = Some(1.0);
    }
    let mut i = 0usize;
    while i < n {
        if positions[i].is_some() {
            i += 1;
            continue;
        }
        let start_idx = i - 1;
        let start_pos = positions[start_idx].unwrap_or(0.0);
        let mut end_idx = i;
        while end_idx < n && positions[end_idx].is_none() {
            end_idx += 1;
        }
        let end_pos = positions.get(end_idx).and_then(|p| *p).unwrap_or(1.0);
        let span = (end_idx - start_idx) as f64;
        for (k, slot) in positions[start_idx + 1..end_idx].iter_mut().enumerate() {
            *slot = Some(start_pos + (end_pos - start_pos) * ((k + 1) as f64 / span));
        }
        i = end_idx + 1;
    }

    let mut resolved: Vec<(f64, u32)> = Vec::with_capacity(n);
    let mut prev_pos = 0.0f64;
    for (stop, pos_opt) in grad.stops.iter().zip(positions) {
        let pos = pos_opt.unwrap_or(prev_pos).max(prev_pos).clamp(0.0, 1.0);
        prev_pos = pos;
        resolved.push((pos, stop.color_argb));
    }
    if reverse {
        resolved.reverse();
        let mut prev = 0.0f64;
        for (pos, _) in &mut resolved {
            *pos = (1.0 - *pos).max(prev).clamp(0.0, 1.0);
            prev = *pos;
        }
    }

    let stops_ion: Vec<IonValue> = resolved
        .into_iter()
        .map(|(pos, argb)| {
            let alpha = (argb >> 24) & 0xFF;
            let opaque_argb = argb | 0xFF00_0000;
            let mut st = vec![
                (111, IonValue::dec_from_f64((pos * 1000.0).round() / 1000.0)),
                (70, IonValue::Int(opaque_argb as i128)),
            ];
            if alpha < 0xFF {
                let op = ((alpha as f64 / 255.0) * 1000.0).round() / 1000.0;
                st.push((72, IonValue::dec_from_f64(op)));
            }
            IonValue::Struct(st)
        })
        .collect();

    Some(IonValue::Struct(vec![
        (177, IonValue::Symbol(grad_sid)),
        (109, IonValue::Symbol(grad_type_sid)),
        (110, IonValue::List(stops_ion)),
    ]))
}

#[allow(dead_code)]
pub fn gradient_to_ion(grad: &CssGradient) -> IonValue {
    let mut fields = vec![(
        109,
        IonValue::Symbol(if grad.is_conic || grad.kind == GradientKind::Conic {
            819
        } else {
            820
        }), // conic vs linear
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
                (498, IonValue::Int(st.color_argb as i128)),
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
    fields.push((110, IonValue::List(stops_ion)));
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

/// Build a top-level `$157` style for an Amazon Illustrated Layout full-bleed `$141` page template
/// (verified against Amazon `com.amazon.adapter.common.b.a.j` + `PageBleedTransformer`):
/// - `$479 background_image: res_sid` with centered `cover` sizing (`$480: 50%`, `$481: 50%`,
///   `$482: 100%`, `$483: 100%`, `$484: $487 no_repeat`)
/// - `$639..$642` (`yj.user_margin_*_percentage`) set to bare `Decimal(-100)` so the backdrop
///   bleeds edge-to-edge into all 4 user margins on every page (including continuation & final pages).
pub fn build_illustrated_template_style(style_sid: u32, res_sid: u32) -> IonValue {
    let pct = |v: i128| {
        IonValue::Struct(vec![
            (307, IonValue::dec_int(v)),
            (306, IonValue::Symbol(314)), // percent
        ])
    };
    IonValue::Struct(vec![
        (173, IonValue::Symbol(style_sid)),
        (479, IonValue::Symbol(res_sid)),
        (480, pct(50)),
        (481, pct(50)),
        (482, pct(100)),
        (483, pct(100)),
        (484, IonValue::Symbol(487)), // no_repeat
        (639, IonValue::dec_int(-100)),
        (640, IonValue::dec_int(-100)),
        (641, IonValue::dec_int(-100)),
        (642, IonValue::dec_int(-100)),
    ])
}

/// Build a top-level `$157` style (`s_il_body`) for the inner `$269` storyline container inside
/// an Amazon Illustrated Layout full-bleed `$141` page template (matching `com.amazon.adapter.common.b.a.k.a()`):
/// - `$639..$642` (`yj.user_margin_*_percentage`) set to bare `Decimal(100)` inside a proper `$157`
///   style entity so Kindle KRF4 restores all 4 reader user margins on EVERY page.
/// - `$52 padding_top: 3%` adds clean breathing room below decorative full-bleed backdrop top
///   banners so continuation-page lists and figures never collide with the header band.
pub fn build_illustrated_body_style(style_sid: u32) -> IonValue {
    let pct = |v: i128| {
        IonValue::Struct(vec![
            (307, IonValue::dec_int(v)),
            (306, IonValue::Symbol(314)), // percent
        ])
    };
    IonValue::Struct(vec![
        (173, IonValue::Symbol(style_sid)),
        (52, pct(3)),
        (639, IonValue::dec_int(100)),
        (640, IonValue::dec_int(100)),
        (641, IonValue::dec_int(100)),
        (642, IonValue::dec_int(100)),
    ])
}

/// Build an Amazon `$298` (`<`) range condition S-Exp for `$171`: `($298 $183 ($266 anchor_sid))`
/// (verified from `com.amazon.adapter.common.b.a.j` `LESS_THAN` and `kfxlib/yj_position_location.py:422`).
pub fn build_illustrated_range_condition(anchor_sid: u32) -> IonValue {
    IonValue::SExp(vec![
        IonValue::Symbol(298),
        IonValue::Symbol(183),
        IonValue::SExp(vec![IonValue::Symbol(266), IonValue::Symbol(anchor_sid)]),
    ])
}

/// Build an authentic Amazon Illustrated Layout full-bleed `$141` page template
/// (`com.amazon.adapter.common.b.a.k.b()` + `b.a.j`):
/// - Outer `$270` container (`$156: $324 fixed`, `$56 width: 100%`, `$57 height: 100%`,
///   `$157: style_sid`, `$645 yj.max_crop: {0%, 0%, 100%, 100%}`) so even short/partial pages
///   span 100% of screen height edge-to-edge and keep Kindle's progress footer pinned to the bottom.
/// - Child `$269` storyline container (`$176: story_sid`, `$157: body_style_sid` with
///   `$639..$642 = Decimal(100)` + `$52 padding_top: 3%`).
pub fn build_illustrated_full_bleed_template(
    outer_eid: i64,
    inner_eid: i64,
    style_sid: u32,
    body_style_sid: u32,
    story_sid: u32,
    condition: Option<IonValue>,
) -> IonValue {
    let pct = |v: i128| {
        IonValue::Struct(vec![
            (307, IonValue::dec_int(v)),
            (306, IonValue::Symbol(314)),
        ])
    };
    let mut fields = vec![(155, IonValue::Int(outer_eid as i128))];
    if let Some(cond) = condition {
        fields.push((171, cond));
    }
    fields.push((56, pct(100))); // width: 100%
    fields.push((57, pct(100))); // height: 100%
    fields.push((156, IonValue::Symbol(324))); // layout: fixed
    fields.push((157, IonValue::Symbol(style_sid)));
    fields.push((159, IonValue::Symbol(270))); // container
    fields.push((
        645,
        IonValue::Struct(vec![
            (58, pct(0)),
            (59, pct(0)),
            (60, pct(100)),
            (61, pct(100)),
        ]),
    ));
    fields.push((
        146,
        IonValue::List(vec![IonValue::Struct(vec![
            (155, IonValue::Int(inner_eid as i128)),
            (157, IonValue::Symbol(body_style_sid)),
            (159, IonValue::Symbol(269)), // storyline text
            (176, IonValue::Symbol(story_sid)),
        ])]),
    ));
    IonValue::Struct(fields)
}

/// Build a plain reflowable `$269` storyline page template (with optional `$171` range condition
/// when an illustrated backdrop starts mid-chapter).
pub fn build_plain_storyline_template(
    tpl_eid: i64,
    story_sid: u32,
    condition: Option<IonValue>,
) -> IonValue {
    let mut fields = vec![(155, IonValue::Int(tpl_eid as i128))];
    if let Some(cond) = condition {
        fields.push((171, cond));
    }
    fields.push((176, IonValue::Symbol(story_sid)));
    fields.push((159, IonValue::Symbol(269)));
    IonValue::Struct(fields)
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

pub fn conditional_structure_feature_entry() -> IonValue {
    IonValue::Struct(vec![
        (586, IonValue::String("com.amazon.yjconversion".into())),
        (492, IonValue::String("yj.conditional_structure".into())),
        (
            589,
            IonValue::Struct(vec![(
                SID_VERSION,
                IonValue::Struct(vec![(587, IonValue::Int(1)), (588, IonValue::Int(0))]),
            )]),
        ),
    ])
}
