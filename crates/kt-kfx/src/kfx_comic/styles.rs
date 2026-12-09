use super::{ComicBuildCtx, GvStyleKey};
use crate::kfx::{EntityPayload, KfxEntity};
use kt_ion::IonValue;

/// Build a dimensioned pixel struct (`{ $307: v, $306: $319 px }`) matching Amazon
/// `com.amazon.adapter.common.n.a.s` & `com.amazon.adapter.common.l.a.V` (`UNIT_PIXEL`).
fn px(v: i128) -> IonValue {
    IonValue::Struct(vec![
        (307, IonValue::dec_int(v)),
        (306, IonValue::Symbol(319)),
    ])
}

/// Intern deduplicated Amazon Guided View & Text Popup `$157` style fragments (`s_gv_N`)
/// so positioning, clipping, and box fill properties live on top-level `$157` styles rather
/// than inline on storyline nodes.
pub(super) fn intern_gv_style(ctx: &mut ComicBuildCtx, key: GvStyleKey) -> u32 {
    if let Some(&sid) = ctx.gv_style_map.get(&key) {
        return sid;
    }
    let idx = ctx.gv_style_map.len();
    let sid = ctx.symtab.intern(&format!("s_gv_{idx}"));
    let mut style_fields = vec![(173, IonValue::Symbol(sid)), (183, IonValue::Symbol(324))];
    if key.clip {
        style_fields.push((476, IonValue::Bool(true)));
    }
    style_fields.push((58, px(key.top as i128)));
    style_fields.push((59, px(key.left as i128)));
    style_fields.push((56, px(key.width as i128)));
    style_fields.push((57, px(key.height as i128)));
    if let Some((fill_color, opacity_pct)) = key.fill {
        style_fields.push((70, IonValue::Int(fill_color as i128)));
        let opacity_val = if opacity_pct == 100 {
            IonValue::dec_int(1)
        } else {
            IonValue::dec_from_f64((opacity_pct as f64) / 100.0)
        };
        style_fields.push((72, opacity_val));
    }
    ctx.entities.push(KfxEntity {
        ftype: 157,
        fid: Some(sid),
        payload: EntityPayload::Ion(IonValue::Struct(style_fields)),
    });
    ctx.contains.push(IonValue::Symbol(sid));
    ctx.gv_style_map.insert(key, sid);
    sid
}

/// Intern a deduplicated top-level `$157` style fragment for Guided View / popup `$429 backdrop_style`.
/// Matches Amazon `com.amazon.adapter.common.n.a.s.a(b, String)`: opaque ARGB in `$70 fill_color`
/// and separate fractional opacity in `$72 fill_opacity`.
pub(super) fn intern_backdrop_style(ctx: &mut ComicBuildCtx, bg_argb: u32, opacity_pct: u8) -> u32 {
    let opaque_bg = bg_argb | 0xFF00_0000;
    let key = (opaque_bg, opacity_pct);
    if let Some(&sid) = ctx.backdrop_style_map.get(&key) {
        return sid;
    }
    let idx = ctx.backdrop_style_map.len();
    let sid = ctx.symtab.intern(&format!("s_backdrop_{idx}"));
    // Kindle `libYJR` treats `fill_opacity <= 0.0` as unset and falls back to its default 0.70
    // dimming mask; use `0.001` (`> 0.0`, rounds to alpha 0) when transparent (`opacity_pct == 0`).
    let opacity_f = if opacity_pct == 0 {
        0.001
    } else {
        (opacity_pct as f64) / 100.0
    };
    let style_fields = vec![
        (173, IonValue::Symbol(sid)),
        (70, IonValue::Int(opaque_bg as i128)),
        (72, IonValue::dec_from_f64(opacity_f)),
    ];
    ctx.entities.push(KfxEntity {
        ftype: 157,
        fid: Some(sid),
        payload: EntityPayload::Ion(IonValue::Struct(style_fields)),
    });
    ctx.contains.push(IonValue::Symbol(sid));
    ctx.backdrop_style_map.insert(key, sid);
    sid
}
