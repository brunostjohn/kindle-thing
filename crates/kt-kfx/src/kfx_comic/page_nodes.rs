use super::{
    ComicBuildCtx, ComicKfxOptions, ComicTextPopup, GvStyleKey, PageDerivedAssets, ResourceIds,
    styles::{intern_backdrop_style, intern_gv_style},
};
use kt_ion::IonValue;
use kt_media::{images::PreparedPage, panels::DetectedPanel};
use rustc_hash::FxHashMap;

pub(super) struct PageNodeInputs<'a> {
    pub(super) pages: &'a [PreparedPage],
    pub(super) derived: &'a [PageDerivedAssets],
    pub(super) options: &'a ComicKfxOptions,
    pub(super) res_ids: &'a ResourceIds,
    pub(super) panel_card_resources: &'a FxHashMap<(usize, usize), (u32, u32, u32)>,
    pub(super) popup_card_resources: &'a FxHashMap<(usize, usize), (u32, u32, u32)>,
    pub(super) has_text_popups: bool,
}

#[derive(Clone, Copy)]
enum PageActivationKind<'a> {
    Panel(&'a DetectedPanel),
    Popup {
        popup: &'a ComicTextPopup,
        card_res_sid: u32,
        card_w: u32,
        card_h: u32,
    },
}

struct PageActivation<'a> {
    ordinal: u32,
    kind_rank: u8,
    orig_idx: usize,
    kind: PageActivationKind<'a>,
}

/// Build a centered clipped card `$439 zoom_target` node shared by pre-cropped panel cards and
/// rasterized text-popup cards in `TEXT_POPUP_EXPERIENCE`.
#[allow(clippy::too_many_arguments)]
fn build_centered_card_target(
    ctx: &mut ComicBuildCtx,
    target_eid: i64,
    target_style_sid: u32,
    backdrop_child_opt: Option<IonValue>,
    clip_eid: i64,
    inner_img_eid: i64,
    card_res_sid: u32,
    card_w: u32,
    card_h: u32,
    w: i128,
    h: i128,
) -> IonValue {
    let max_disp_w = ((w as f64) * 0.90).round().clamp(240.0, w as f64);
    let max_disp_h = ((h as f64) * 0.85).round().clamp(180.0, h as f64);
    let aspect = (card_w.max(1) as f64) / (card_h.max(1) as f64);
    let (disp_w_f, disp_h_f) = if max_disp_w / aspect <= max_disp_h {
        (max_disp_w, max_disp_w / aspect)
    } else {
        (max_disp_h * aspect, max_disp_h)
    };
    let disp_w = disp_w_f.round().clamp(1.0, w as f64) as i64;
    let disp_h = disp_h_f.round().clamp(1.0, h as f64) as i64;
    let clip_left = (w as i64 - disp_w) / 2;
    let clip_top = (h as i64 - disp_h) / 2;

    let clip_style_sid = intern_gv_style(
        ctx,
        GvStyleKey {
            top: clip_top,
            left: clip_left,
            width: disp_w,
            height: disp_h,
            clip: true,
            fill: None,
        },
    );
    let card_img_style_sid = intern_gv_style(
        ctx,
        GvStyleKey {
            top: 0,
            left: 0,
            width: disp_w,
            height: disp_h,
            clip: false,
            fill: None,
        },
    );
    let mut children = Vec::with_capacity(2);
    if let Some(bg_child) = backdrop_child_opt {
        children.push(bg_child);
    }
    children.push(IonValue::Struct(vec![
        (155, IonValue::Int(clip_eid as i128)),
        (159, IonValue::Symbol(270)),
        (157, IonValue::Symbol(clip_style_sid)),
        (
            146,
            IonValue::List(vec![IonValue::Struct(vec![
                (155, IonValue::Int(inner_img_eid as i128)),
                (159, IonValue::Symbol(271)),
                (175, IonValue::Symbol(card_res_sid)),
                (157, IonValue::Symbol(card_img_style_sid)),
            ])]),
        ),
    ]));
    IonValue::Struct(vec![
        (155, IonValue::Int(target_eid as i128)),
        (159, IonValue::Symbol(439)), // zoom_target
        (157, IonValue::Symbol(target_style_sid)),
        (146, IonValue::List(children)),
    ])
}

/// Build one page's content nodes (base image box + Guided View or Text Popup activations/targets)
/// placed directly inside the page's `scale_fit` container (or `$259` storyline when PT is `scale_fit`).
pub(super) fn build_page_nodes(
    ctx: &mut ComicBuildCtx,
    inputs: &PageNodeInputs<'_>,
    page_idx: usize,
    sec_eid_lens: &mut Vec<(i64, i64)>,
    sec_res_deps: &mut Vec<IonValue>,
    sec_opt_deps: &mut Vec<IonValue>,
) -> Vec<IonValue> {
    let w = inputs.pages[page_idx].width as i128;
    let h = inputs.pages[page_idx].height as i128;
    let resource = inputs.res_ids.resource_ids[page_idx];
    sec_res_deps.push(IonValue::Symbol(resource));
    if let Some(t_res) = inputs.res_ids.thumb_res_ids[page_idx] {
        sec_res_deps.push(IonValue::Symbol(t_res));
    }
    if let Some(hd_res) = inputs.res_ids.hdv_res_ids[page_idx] {
        sec_opt_deps.push(IonValue::Symbol(hd_res));
    }

    let box_eid = ctx.alloc_eid();
    let img_eid = ctx.alloc_eid();
    sec_eid_lens.push((box_eid, 1));
    sec_eid_lens.push((img_eid, 1));

    let mut nodes = vec![IonValue::Struct(vec![
        (155, IonValue::Int(box_eid as i128)),
        (56, IonValue::Int(w)),
        (57, IonValue::Int(h)),
        (546, IonValue::Symbol(377)),
        (156, IonValue::Symbol(323)),
        (159, IonValue::Symbol(270)),
        (
            146,
            IonValue::List(vec![IonValue::Struct(vec![
                (155, IonValue::Int(img_eid as i128)),
                (56, IonValue::Int(w)),
                (57, IonValue::Int(h)),
                (175, IonValue::Symbol(resource)),
                (546, IonValue::Symbol(377)),
                (159, IonValue::Symbol(271)),
                (183, IonValue::Symbol(324)),
            ])]),
        ),
    ])];

    // Merge-sort all panel and rasterized text-popup activations by ordinal, emit ALL
    // activation `$270` boxes first, then ALL full-page 3-level `$439 zoom_target`
    // containers (`$439 -> [$270 backdrop ($429), $270 clip ($476: true) -> $271($175)]`),
    // allocating EIDs in exact `$146` tree traversal order so `$264` and `$265` stay
    // strictly ascending. Both `GUIDED_VIEW_EXPERIENCE` and `TEXT_POPUP_EXPERIENCE`
    // require this 3-level `$439` tree in KRF4's `OrdinalPageStateSet::parseRegion`.
    let page_panels = &inputs.derived[page_idx].panels;
    let page_popups: &[ComicTextPopup] = inputs
        .options
        .page_annotations
        .get(page_idx)
        .map(|a| a.popups.as_slice())
        .unwrap_or(&[]);

    let mut activations: Vec<PageActivation<'_>> =
        Vec::with_capacity(page_panels.len() + page_popups.len());
    for (orig_idx, panel) in page_panels.iter().enumerate() {
        activations.push(PageActivation {
            ordinal: panel.ordinal,
            kind_rank: 0,
            orig_idx,
            kind: PageActivationKind::Panel(panel),
        });
    }
    for (orig_idx, popup) in page_popups.iter().enumerate() {
        if let Some(&(card_res_sid, card_w, card_h)) =
            inputs.popup_card_resources.get(&(page_idx, orig_idx))
        {
            activations.push(PageActivation {
                ordinal: popup.ordinal,
                kind_rank: 1,
                orig_idx,
                kind: PageActivationKind::Popup {
                    popup,
                    card_res_sid,
                    card_w,
                    card_h,
                },
            });
        }
    }

    if activations.is_empty() {
        return nodes;
    }

    activations.sort_by_key(|a| (a.ordinal, a.kind_rank, a.orig_idx));
    let needs_renumber = activations.first().is_some_and(|a| a.ordinal == 0)
        || activations.windows(2).any(|w| w[0].ordinal == w[1].ordinal);
    if needs_renumber {
        for (idx, act) in activations.iter_mut().enumerate() {
            act.ordinal = (idx + 1) as u32;
        }
    }

    // Pass 1: allocate all activation box EIDs first (matching `$146` child order).
    let act_eids: Vec<i64> = (0..activations.len())
        .map(|_| {
            let eid = ctx.alloc_eid();
            sec_eid_lens.push((eid, 1));
            eid
        })
        .collect();

    // Pass 2: build all full-page 3-level `$439 zoom_target` nodes and allocate their
    // EIDs sequentially in exact `$146` traversal order.
    let bg_style_sid = if inputs.has_text_popups {
        None
    } else {
        Some(intern_backdrop_style(
            ctx,
            inputs.derived[page_idx].backdrop_argb,
            inputs.derived[page_idx].backdrop_opacity_pct,
        ))
    };
    let target_style_sid = intern_gv_style(
        ctx,
        GvStyleKey {
            top: 0,
            left: 0,
            width: w as i64,
            height: h as i64,
            clip: false,
            fill: None,
        },
    );
    let backdrop_frame_style_sid = intern_gv_style(
        ctx,
        GvStyleKey {
            top: 0,
            left: 0,
            width: if inputs.has_text_popups { 0 } else { w as i64 },
            height: if inputs.has_text_popups { 0 } else { h as i64 },
            clip: false,
            fill: if inputs.has_text_popups {
                None
            } else {
                Some((0, 100))
            },
        },
    );

    let mut target_eids: Vec<i64> = Vec::with_capacity(activations.len());
    let mut target_nodes: Vec<IonValue> = Vec::with_capacity(activations.len());

    for act in &activations {
        let target_eid = ctx.alloc_eid();
        target_eids.push(target_eid);
        sec_eid_lens.push((target_eid, 1));
        let backdrop_eid = ctx.alloc_eid();
        sec_eid_lens.push((backdrop_eid, 1));
        let mut backdrop_fields = vec![
            (155, IonValue::Int(backdrop_eid as i128)),
            (159, IonValue::Symbol(270)),
            (157, IonValue::Symbol(backdrop_frame_style_sid)),
        ];
        if let Some(bg_sid) = bg_style_sid {
            backdrop_fields.push((
                429,
                IonValue::Annotated(vec![157], Box::new(IonValue::Symbol(bg_sid))),
            ));
        }
        let backdrop_child_opt = Some(IonValue::Struct(backdrop_fields));

        match act.kind {
            PageActivationKind::Panel(panel) => {
                let clip_eid = ctx.alloc_eid();
                let inner_img_eid = ctx.alloc_eid();
                sec_eid_lens.push((clip_eid, 1));
                sec_eid_lens.push((inner_img_eid, 1));

                if let Some(&(card_res_sid, card_w, card_h)) =
                    inputs.panel_card_resources.get(&(page_idx, act.orig_idx))
                {
                    sec_res_deps.push(IonValue::Symbol(card_res_sid));
                    target_nodes.push(build_centered_card_target(
                        ctx,
                        target_eid,
                        target_style_sid,
                        backdrop_child_opt,
                        clip_eid,
                        inner_img_eid,
                        card_res_sid,
                        card_w,
                        card_h,
                        w,
                        h,
                    ));
                } else {
                    let zoom_x = (w as f64) / (panel.rect.width.max(1) as f64);
                    let zoom_y = (h as f64) / (panel.rect.height.max(1) as f64);
                    let zoom = zoom_x.min(zoom_y).clamp(1.0, 2.5);
                    let zoomed_w = ((panel.rect.width as f64) * zoom).round().min(w as f64) as i64;
                    let zoomed_h = ((panel.rect.height as f64) * zoom).round().min(h as f64) as i64;
                    let clip_left = (w as i64 - zoomed_w) / 2;
                    let clip_top = (h as i64 - zoomed_h) / 2;
                    let scaled_page_w = ((w as f64) * zoom).round() as i64;
                    let scaled_page_h = ((h as f64) * zoom).round() as i64;
                    let crop_left = -(((panel.rect.x as f64) * zoom).round() as i64);
                    let crop_top = -(((panel.rect.y as f64) * zoom).round() as i64);

                    let clip_style_sid = intern_gv_style(
                        ctx,
                        GvStyleKey {
                            top: clip_top,
                            left: clip_left,
                            width: zoomed_w,
                            height: zoomed_h,
                            clip: true,
                            fill: None,
                        },
                    );
                    let zoomed_img_style_sid = intern_gv_style(
                        ctx,
                        GvStyleKey {
                            top: crop_top,
                            left: crop_left,
                            width: scaled_page_w,
                            height: scaled_page_h,
                            clip: false,
                            fill: None,
                        },
                    );

                    let mut children = Vec::with_capacity(2);
                    if let Some(bg_child) = backdrop_child_opt {
                        children.push(bg_child);
                    }
                    children.push(IonValue::Struct(vec![
                        (155, IonValue::Int(clip_eid as i128)),
                        (159, IonValue::Symbol(270)),
                        (157, IonValue::Symbol(clip_style_sid)),
                        (
                            146,
                            IonValue::List(vec![IonValue::Struct(vec![
                                (155, IonValue::Int(inner_img_eid as i128)),
                                (159, IonValue::Symbol(271)),
                                (175, IonValue::Symbol(resource)),
                                (157, IonValue::Symbol(zoomed_img_style_sid)),
                            ])]),
                        ),
                    ]));
                    target_nodes.push(IonValue::Struct(vec![
                        (155, IonValue::Int(target_eid as i128)),
                        (159, IonValue::Symbol(439)), // zoom_target
                        (157, IonValue::Symbol(target_style_sid)),
                        (146, IonValue::List(children)),
                    ]));
                }
            }
            PageActivationKind::Popup {
                card_res_sid,
                card_w,
                card_h,
                ..
            } => {
                sec_res_deps.push(IonValue::Symbol(card_res_sid));
                let clip_eid = ctx.alloc_eid();
                let card_img_eid = ctx.alloc_eid();
                sec_eid_lens.push((clip_eid, 1));
                sec_eid_lens.push((card_img_eid, 1));
                target_nodes.push(build_centered_card_target(
                    ctx,
                    target_eid,
                    target_style_sid,
                    backdrop_child_opt,
                    clip_eid,
                    card_img_eid,
                    card_res_sid,
                    card_w,
                    card_h,
                    w,
                    h,
                ));
            }
        }
    }

    // Pass 3: emit all activation `$270` boxes first, followed by all `$439` target nodes.
    for (idx, act) in activations.iter().enumerate() {
        let act_eid = act_eids[idx];
        let target_eid = target_eids[idx];
        let rect = match act.kind {
            PageActivationKind::Panel(panel) => panel.rect,
            PageActivationKind::Popup { popup, .. } => popup.source_rect,
        };
        let act_style_sid = intern_gv_style(
            ctx,
            GvStyleKey {
                top: rect.y as i64,
                left: rect.x as i64,
                width: rect.width as i64,
                height: rect.height as i64,
                clip: false,
                fill: None,
            },
        );
        nodes.push(IonValue::Struct(vec![
            (155, IonValue::Int(act_eid as i128)),
            (159, IonValue::Symbol(270)),
            (427, IonValue::Int(act.ordinal as i128)),
            (
                426,
                IonValue::List(vec![IonValue::Struct(vec![
                    (428, IonValue::Symbol(468)), // zoom_in
                    (474, IonValue::Int(act_eid as i128)),
                    (163, IonValue::Int(target_eid as i128)),
                ])]),
            ),
            (157, IonValue::Symbol(act_style_sid)),
        ]));
    }
    nodes.extend(target_nodes);

    nodes
}
