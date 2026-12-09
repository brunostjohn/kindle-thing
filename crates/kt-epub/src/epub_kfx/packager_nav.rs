use super::TargetMap;
use super::toc::MAX_TOC_DEPTH;
use super::types::{HeadingEntry, TocEntry};
use crate::epub_rich::{LandmarkEntry, LandmarkKind, NavLinkEntry, infer_start_of_content_doc};
use kt_core::text::percent_decode;
use kt_ion::{IonValue, SymbolTable};
use rustc_hash::FxHashSet;

#[allow(clippy::too_many_arguments)]
pub(super) fn build_book_navigation_containers(
    symtab: &mut SymbolTable,
    headings: &[HeadingEntry],
    targets: &TargetMap,
    figure_entries: &[(String, i64)],
    table_entries: &[(String, i64)],
    toc_entries: &[TocEntry],
    page_list: &[NavLinkEntry],
    landmarks: &[LandmarkEntry],
    nav_loi: &[NavLinkEntry],
    nav_lot: &[NavLinkEntry],
    spine_files: &[String],
    cover_template_eid: Option<i64>,
) -> Vec<IonValue> {
    let mut nav_containers = Vec::new();

    if !headings.is_empty() {
        let h_sid = symtab.intern("nav_headings");
        let units: Vec<IonValue> = headings
            .iter()
            .map(|h| {
                let landmark_sid = match h.level {
                    1 => 799,
                    2 => 800,
                    3 => 801,
                    4 => 802,
                    5 => 803,
                    _ => 804,
                };
                IonValue::Annotated(
                    vec![393],
                    Box::new(IonValue::Struct(vec![
                        (238, IonValue::Symbol(landmark_sid)),
                        (
                            241,
                            IonValue::Struct(vec![(
                                244,
                                IonValue::String("heading-nav-unit".into()),
                            )]),
                        ),
                        (
                            246,
                            IonValue::Struct(vec![
                                (155, IonValue::Int(h.eid as i128)),
                                (143, IonValue::Int(0)),
                            ]),
                        ),
                    ])),
                )
            })
            .collect();
        nav_containers.push(IonValue::Annotated(
            vec![391],
            Box::new(IonValue::Struct(vec![
                (235, IonValue::Symbol(798)),
                (239, IonValue::Symbol(h_sid)),
                (247, IonValue::List(units)),
            ])),
        ));
    }

    let toc_units = build_toc_units(toc_entries, targets);
    if !toc_units.is_empty() {
        let toc_sid = symtab.intern("nav_toc");
        nav_containers.push(IonValue::Annotated(
            vec![391],
            Box::new(IonValue::Struct(vec![
                (235, IonValue::Symbol(212)),
                (239, IonValue::Symbol(toc_sid)),
                (247, IonValue::List(toc_units)),
            ])),
        ));
    }

    // Real Page Numbers ($237 page_list)
    let page_list_units = build_nav_link_units(page_list, targets);
    if !page_list_units.is_empty() {
        let pl_sid = symtab.intern("nav_page_list");
        nav_containers.push(IonValue::Annotated(
            vec![391],
            Box::new(IonValue::Struct(vec![
                (235, IonValue::Symbol(237)),
                (239, IonValue::Symbol(pl_sid)),
                (247, IonValue::List(page_list_units)),
            ])),
        ));
    }

    // List of Figures / Illustrations ($400 loi) & List of Tables ($401 lot)
    let mut loi_units = build_nav_link_units(nav_loi, targets);
    if loi_units.is_empty() && !figure_entries.is_empty() {
        loi_units = figure_entries
            .iter()
            .map(|(label, eid)| make_simple_nav_unit(label, *eid))
            .collect();
    }
    let mut lot_units = build_nav_link_units(nav_lot, targets);
    if lot_units.is_empty() && !table_entries.is_empty() {
        lot_units = table_entries
            .iter()
            .map(|(label, eid)| make_simple_nav_unit(label, *eid))
            .collect();
    }

    // Full Landmarks ($236 landmarks): cover, explicit EPUB3/guide landmarks, LOI/LOT & auto-srl.
    // Do NOT emit invalid `$408` ("End of Book").
    let mut landmark_units: Vec<IonValue> = Vec::new();
    let mut emitted_landmark_kinds = FxHashSet::default();
    if let Some(cov_eid) = cover_template_eid {
        emitted_landmark_kinds.insert(LandmarkKind::Cover);
        landmark_units.push(make_landmark_unit(233, "cover-nav-unit", cov_eid));
    }
    for lm in landmarks {
        if lm.kind == LandmarkKind::EndOfContent || emitted_landmark_kinds.contains(&lm.kind) {
            continue;
        }
        if let Some(eid) = resolve_target_eid(targets, &lm.href) {
            emitted_landmark_kinds.insert(lm.kind);
            if let Some(sym) = lm.kind.kfx_symbol() {
                let extra_entries = match lm.kind {
                    LandmarkKind::ListOfIllustrations => std::mem::take(&mut loi_units),
                    LandmarkKind::ListOfTables => std::mem::take(&mut lot_units),
                    _ => Vec::new(),
                };
                landmark_units.push(make_landmark_unit_with_entries(
                    sym,
                    &lm.label,
                    eid,
                    extra_entries,
                ));
            } else {
                landmark_units.push(make_simple_nav_unit(&lm.label, eid));
            }
        }
    }
    if !emitted_landmark_kinds.contains(&LandmarkKind::ListOfIllustrations) && !loi_units.is_empty()
    {
        let first_eid = figure_entries.first().map(|(_, e)| *e).or_else(|| {
            nav_loi
                .first()
                .and_then(|n| resolve_target_eid(targets, &n.href))
        });
        if let Some(eid) = first_eid {
            emitted_landmark_kinds.insert(LandmarkKind::ListOfIllustrations);
            landmark_units.push(make_landmark_unit_with_entries(
                400,
                "List of Illustrations",
                eid,
                loi_units,
            ));
        }
    }
    if !emitted_landmark_kinds.contains(&LandmarkKind::ListOfTables) && !lot_units.is_empty() {
        let first_eid = table_entries.first().map(|(_, e)| *e).or_else(|| {
            nav_lot
                .first()
                .and_then(|n| resolve_target_eid(targets, &n.href))
        });
        if let Some(eid) = first_eid {
            emitted_landmark_kinds.insert(LandmarkKind::ListOfTables);
            landmark_units.push(make_landmark_unit_with_entries(
                401,
                "List of Tables",
                eid,
                lot_units,
            ));
        }
    }
    if !emitted_landmark_kinds.contains(&LandmarkKind::StartOfContent)
        && let Some(start_doc) = infer_start_of_content_doc(spine_files)
        && let Some(eid) = resolve_target_eid(targets, &start_doc)
    {
        emitted_landmark_kinds.insert(LandmarkKind::StartOfContent);
        landmark_units.push(make_landmark_unit(396, "Start Reading", eid));
    }
    if !landmark_units.is_empty() {
        let lm_sid = symtab.intern("nav_landmarks");
        nav_containers.push(IonValue::Annotated(
            vec![391],
            Box::new(IonValue::Struct(vec![
                (235, IonValue::Symbol(236)),
                (239, IonValue::Symbol(lm_sid)),
                (247, IonValue::List(landmark_units)),
            ])),
        ));
    }

    nav_containers
}

fn make_simple_nav_unit(label: &str, eid: i64) -> IonValue {
    IonValue::Annotated(
        vec![393],
        Box::new(IonValue::Struct(vec![
            (
                241,
                IonValue::Struct(vec![(244, IonValue::String(label.to_owned()))]),
            ),
            (
                246,
                IonValue::Struct(vec![
                    (155, IonValue::Int(eid as i128)),
                    (143, IonValue::Int(0)),
                ]),
            ),
        ])),
    )
}

fn make_landmark_unit(landmark_sid: u32, label: &str, eid: i64) -> IonValue {
    make_landmark_unit_with_entries(landmark_sid, label, eid, Vec::new())
}

fn make_landmark_unit_with_entries(
    landmark_sid: u32,
    label: &str,
    eid: i64,
    entries: Vec<IonValue>,
) -> IonValue {
    let mut fields = vec![
        (238, IonValue::Symbol(landmark_sid)),
        (
            241,
            IonValue::Struct(vec![(244, IonValue::String(label.to_owned()))]),
        ),
        (
            246,
            IonValue::Struct(vec![
                (155, IonValue::Int(eid as i128)),
                (143, IonValue::Int(0)),
            ]),
        ),
    ];
    if !entries.is_empty() {
        fields.push((247, IonValue::List(entries)));
    }
    IonValue::Annotated(vec![393], Box::new(IonValue::Struct(fields)))
}

fn build_nav_link_units(entries: &[NavLinkEntry], targets: &TargetMap) -> Vec<IonValue> {
    entries
        .iter()
        .filter_map(|e| {
            let eid = resolve_target_eid(targets, &e.href)?;
            Some(make_simple_nav_unit(&e.label, eid))
        })
        .collect()
}

pub(super) fn resolve_target_eid(targets: &TargetMap, href: &str) -> Option<i64> {
    let (doc_path, frag) = match href.split_once('#') {
        Some((p, f)) if !f.is_empty() => (p, Some(f)),
        Some((p, _)) => (p, None),
        None => (href, None),
    };
    let direct = targets.get(doc_path);
    if let Some(f) = frag {
        if let Some((_, frags)) = direct
            && let Some(&eid) = frags.get(f)
        {
            return Some(eid);
        }
        if doc_path.contains('%') {
            let decoded_doc = percent_decode(doc_path);
            if let Some((dec_doc_eid, dec_frags)) = targets.get(&decoded_doc) {
                if let Some(&eid) = dec_frags.get(f) {
                    return Some(eid);
                }
                return direct.and_then(|(e, _)| *e).or(*dec_doc_eid);
            }
        }
    }
    if let Some((Some(eid), _)) = direct {
        return Some(*eid);
    }
    if doc_path.contains('%') {
        let decoded_doc = percent_decode(doc_path);
        return targets.get(&decoded_doc).and_then(|(e, _)| *e);
    }
    None
}

fn build_toc_units(entries: &[TocEntry], targets: &TargetMap) -> Vec<IonValue> {
    build_toc_units_depth(entries, targets, 0)
}

fn build_toc_units_depth(entries: &[TocEntry], targets: &TargetMap, depth: usize) -> Vec<IonValue> {
    if depth >= MAX_TOC_DEPTH {
        return Vec::new();
    }
    let mut out = Vec::new();
    for entry in entries {
        let Some(eid) = resolve_target_eid(targets, &entry.href) else {
            continue;
        };
        let mut fields = vec![
            (
                241,
                IonValue::Struct(vec![(244, IonValue::String(entry.label.clone()))]),
            ),
            (
                246,
                IonValue::Struct(vec![
                    (155, IonValue::Int(eid as i128)),
                    (143, IonValue::Int(0)),
                ]),
            ),
        ];
        let children = build_toc_units_depth(&entry.children, targets, depth + 1);
        if !children.is_empty() {
            fields.push((247, IonValue::List(children)));
        }
        out.push(IonValue::Annotated(
            vec![393],
            Box::new(IonValue::Struct(fields)),
        ));
    }
    out
}
