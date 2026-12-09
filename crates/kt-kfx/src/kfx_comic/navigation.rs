use super::ComicBuildCtx;
use crate::{
    dual_reading::SwitchMapping,
    kfx::{EntityPayload, KfxEntity},
};
use kt_ion::IonValue;
use kt_media::images::PreparedPage;

pub(super) struct NavInputs<'a> {
    pub(super) pages: &'a [PreparedPage],
    pub(super) nav_id: u32,
    pub(super) toc_nav_id: Option<u32>,
    pub(super) thumbs_nav_id: Option<u32>,
    pub(super) scrubbers_nav_id: Option<u32>,
    pub(super) thumb_res_ids: &'a [Option<u32>],
    pub(super) page_first_eids: &'a [i64],
    pub(super) section_first_eids: &'a [(usize, i64)],
    pub(super) page_list_targets: &'a [i64],
    pub(super) reflow_section_sids: &'a [u32],
    pub(super) switch_mappings: &'a [SwitchMapping],
}

/// Emit `$389 book_navigation` (TOC + `$237 page_list` + `$214 thumbnails` + `$213 scrubbers` + `$236 landmarks`).
pub(super) fn emit_book_navigation(ctx: &mut ComicBuildCtx, inputs: &NavInputs<'_>) {
    let total_pages = inputs.pages.len();
    let mut nav_containers = Vec::new();

    if let Some(toc_sid) = inputs.toc_nav_id {
        let toc_units: Vec<IonValue> = inputs
            .pages
            .iter()
            .enumerate()
            .filter_map(|(index, page)| {
                let label = page.chapter.as_ref()?;
                let eid = inputs.page_first_eids[index];
                Some(IonValue::Annotated(
                    vec![393],
                    Box::new(IonValue::Struct(vec![
                        (
                            241,
                            IonValue::Struct(vec![(244, IonValue::String(label.clone()))]),
                        ),
                        (
                            246,
                            IonValue::Struct(vec![
                                (155, IonValue::Int(eid as i128)),
                                (143, IonValue::Int(0)),
                            ]),
                        ),
                    ])),
                ))
            })
            .collect();
        if !toc_units.is_empty() {
            nav_containers.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(212)),
                    (239, IonValue::Symbol(toc_sid)),
                    (247, IonValue::List(toc_units)),
                ])),
            ));
        }
    }

    // Spec-compliant comic page numbers ($237 page_list) — 1 sequential entry per page
    // (including 2 consecutive entries for 2-child facing-page spreads).
    let page_list_units: Vec<IonValue> = inputs
        .page_list_targets
        .iter()
        .enumerate()
        .map(|(idx, &target_eid)| {
            IonValue::Annotated(
                vec![393],
                Box::new(IonValue::Struct(vec![
                    (
                        241,
                        IonValue::Struct(vec![(244, IonValue::String((idx + 1).to_string()))]),
                    ),
                    (
                        246,
                        IonValue::Struct(vec![
                            (155, IonValue::Int(target_eid as i128)),
                            (143, IonValue::Int(0)),
                        ]),
                    ),
                ])),
            )
        })
        .collect();
    if !page_list_units.is_empty() {
        let nav_pagelist_sid = ctx.symtab.intern("nav_page_list");
        nav_containers.push(IonValue::Annotated(
            vec![391],
            Box::new(IonValue::Struct(vec![
                (235, IonValue::Symbol(237)), // page_list
                (239, IonValue::Symbol(nav_pagelist_sid)),
                (247, IonValue::List(page_list_units)),
            ])),
        ));
    }

    // Feature 6: Thumbnail Scrubber Bar ($214 thumbnails & $213 scrubbers)
    // Per KFX `$393 nav_unit` schema, the thumbnail `$164` resource lives inside `$241 representation`
    // as `$245 icon`, not as a top-level `$175 resource_name` on `$393`.
    if let Some(th_nav_sid) = inputs.thumbs_nav_id {
        let thumb_units: Vec<IonValue> = (0..total_pages)
            .filter_map(|i| {
                let t_res = inputs.thumb_res_ids[i]?;
                let eid = inputs.page_first_eids[i];
                Some(IonValue::Annotated(
                    vec![393],
                    Box::new(IonValue::Struct(vec![
                        (
                            241,
                            IonValue::Struct(vec![
                                (244, IonValue::String(format!("Page {}", i + 1))),
                                (245, IonValue::Symbol(t_res)),
                            ]),
                        ),
                        (
                            246,
                            IonValue::Struct(vec![
                                (155, IonValue::Int(eid as i128)),
                                (143, IonValue::Int(0)),
                            ]),
                        ),
                    ])),
                ))
            })
            .collect();
        if !thumb_units.is_empty() {
            nav_containers.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(214)), // thumbnails
                    (239, IonValue::Symbol(th_nav_sid)),
                    (247, IonValue::List(thumb_units)),
                ])),
            ));
        }
    }
    if let Some(sc_nav_sid) = inputs.scrubbers_nav_id {
        let scrubber_units: Vec<IonValue> = inputs
            .section_first_eids
            .iter()
            .enumerate()
            .map(|(sec_i, &(page_i, eid))| {
                let mut rep_fields = vec![(244, IonValue::String(format!("{}", sec_i + 1)))];
                if let Some(t_res) = inputs.thumb_res_ids[page_i] {
                    rep_fields.push((245, IonValue::Symbol(t_res)));
                }
                let fields = vec![
                    (241, IonValue::Struct(rep_fields)),
                    (
                        246,
                        IonValue::Struct(vec![
                            (155, IonValue::Int(eid as i128)),
                            (143, IonValue::Int(0)),
                        ]),
                    ),
                ];
                IonValue::Annotated(vec![393], Box::new(IonValue::Struct(fields)))
            })
            .collect();
        if !scrubber_units.is_empty() {
            nav_containers.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(213)), // scrubbers
                    (239, IonValue::Symbol(sc_nav_sid)),
                    (247, IonValue::List(scrubber_units)),
                ])),
            ));
        }
    }

    // Landmarks ($236: cover_page + srl)
    let mut landmark_units = vec![IonValue::Annotated(
        vec![393],
        Box::new(IonValue::Struct(vec![
            (238, IonValue::Symbol(233)), // cover_page
            (
                241,
                IonValue::Struct(vec![(244, IonValue::String("cover-nav-unit".into()))]),
            ),
            (
                246,
                IonValue::Struct(vec![
                    (155, IonValue::Int(inputs.page_first_eids[0] as i128)),
                    (143, IonValue::Int(0)),
                ]),
            ),
        ])),
    )];
    let srl_eid = if total_pages > 1 {
        inputs.page_first_eids[1]
    } else {
        inputs.page_first_eids[0]
    };
    landmark_units.push(IonValue::Annotated(
        vec![393],
        Box::new(IonValue::Struct(vec![
            (238, IonValue::Symbol(396)), // srl
            (
                241,
                IonValue::Struct(vec![(244, IonValue::String("Start of Content".into()))]),
            ),
            (
                246,
                IonValue::Struct(vec![
                    (155, IonValue::Int(srl_eid as i128)),
                    (143, IonValue::Int(0)),
                ]),
            ),
        ])),
    ));
    nav_containers.push(IonValue::Annotated(
        vec![391],
        Box::new(IonValue::Struct(vec![
            (235, IonValue::Symbol(236)),
            (239, IonValue::Symbol(inputs.nav_id)),
            (247, IonValue::List(landmark_units)),
        ])),
    ));

    let book_nav_orders = if !inputs.reflow_section_sids.is_empty() {
        let mut reflow_nav = Vec::new();
        if let Some(first_reflow) = inputs.switch_mappings.first() {
            let reflow_nav_sid = ctx.symtab.intern("nav_reflow");
            reflow_nav.push(IonValue::Annotated(
                vec![391],
                Box::new(IonValue::Struct(vec![
                    (235, IonValue::Symbol(236)),
                    (239, IonValue::Symbol(reflow_nav_sid)),
                    (
                        247,
                        IonValue::List(vec![IonValue::Annotated(
                            vec![393],
                            Box::new(IonValue::Struct(vec![
                                (238, IonValue::Symbol(396)), // srl
                                (
                                    241,
                                    IonValue::Struct(vec![(
                                        244,
                                        IonValue::String("Start of Content".into()),
                                    )]),
                                ),
                                (
                                    246,
                                    IonValue::Struct(vec![
                                        (
                                            155,
                                            IonValue::Int(first_reflow.reflow_section_eid as i128),
                                        ),
                                        (143, IonValue::Int(0)),
                                    ]),
                                ),
                            ])),
                        )]),
                    ),
                ])),
            ));
        }
        vec![
            IonValue::Struct(vec![
                (178, IonValue::Symbol(351)),
                (392, IonValue::List(reflow_nav)),
            ]),
            IonValue::Struct(vec![
                (178, IonValue::Symbol(701)),
                (392, IonValue::List(nav_containers)),
            ]),
        ]
    } else {
        vec![IonValue::Struct(vec![
            (178, IonValue::Symbol(351)),
            (392, IonValue::List(nav_containers)),
        ])]
    };
    ctx.entities.push(KfxEntity {
        ftype: 389,
        fid: None,
        payload: EntityPayload::Ion(IonValue::List(book_nav_orders)),
    });
}
